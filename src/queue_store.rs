use std::{
    collections::{BTreeMap, hash_map::RandomState},
    error::Error,
    fmt,
    hash::{BuildHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};

use crate::{
    queue::{QueuedTask, TaskId, TaskQueue, TaskStatus},
    settings, storage,
};

pub const SCHEMA_VERSION: u32 = 1;
pub const OWNERSHIP_LOST_MESSAGE: &str =
    "Another session took ownership. Take ownership to make changes.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveRun {
    pub task_id: TaskId,
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSnapshot {
    pub queue: TaskQueue,
    pub active_run: Option<ActiveRun>,
    pub recovery_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerStoppedConfirmation {
    _private: (),
}

impl WorkerStoppedConfirmation {
    /// Attest that the worker and any child processes that can modify the checkout have stopped.
    pub const fn confirmed() -> Self {
        Self { _private: () }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Passed,
    NeedsAttention(Option<String>),
}

#[derive(Debug)]
pub enum QueueStoreError {
    OwnershipLost,
    TakeoverBlocked(ActiveRun),
    RecoveryRequired(ActiveRun),
    ActiveRunInProgress(ActiveRun),
    StaleSnapshot {
        provided_next_id: u64,
        persisted_next_id: u64,
    },
    StaleRun {
        expected: ActiveRun,
        current: Option<ActiveRun>,
    },
    Io(io::Error),
}

impl QueueStoreError {
    pub fn is_ownership_lost(&self) -> bool {
        matches!(self, Self::OwnershipLost)
    }

    pub fn is_takeover_blocked(&self) -> bool {
        matches!(self, Self::TakeoverBlocked(_))
    }

    pub fn is_recovery_required(&self) -> bool {
        matches!(self, Self::RecoveryRequired(_))
    }

    pub fn is_active_run_in_progress(&self) -> bool {
        matches!(self, Self::ActiveRunInProgress(_))
    }

    pub fn is_stale_snapshot(&self) -> bool {
        matches!(self, Self::StaleSnapshot { .. })
    }

    pub fn is_stale_run(&self) -> bool {
        matches!(self, Self::StaleRun { .. })
    }

    pub fn is_would_block(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::WouldBlock)
    }

    pub fn active_run(&self) -> Option<&ActiveRun> {
        match self {
            Self::TakeoverBlocked(run)
            | Self::RecoveryRequired(run)
            | Self::ActiveRunInProgress(run) => Some(run),
            Self::OwnershipLost
            | Self::StaleSnapshot { .. }
            | Self::StaleRun { .. }
            | Self::Io(_) => None,
        }
    }

    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io(error) => Some(error),
            Self::OwnershipLost
            | Self::TakeoverBlocked(_)
            | Self::RecoveryRequired(_)
            | Self::ActiveRunInProgress(_)
            | Self::StaleSnapshot { .. }
            | Self::StaleRun { .. } => None,
        }
    }
}

impl fmt::Display for QueueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnershipLost => f.write_str(OWNERSHIP_LOST_MESSAGE),
            Self::TakeoverBlocked(run) => write!(
                f,
                "Cannot take ownership while task #{} (run {}) is running.",
                run.task_id, run.run_id
            ),
            Self::RecoveryRequired(run) => write!(
                f,
                "Task #{} (run {}) requires recovery. Confirm the worker stopped and recover this run before taking ownership.",
                run.task_id, run.run_id
            ),
            Self::ActiveRunInProgress(run) => write!(
                f,
                "Cannot clear or replace active run {} for task #{} with an ordinary save. Finish the run after confirming the worker stopped.",
                run.run_id, run.task_id
            ),
            Self::StaleSnapshot {
                provided_next_id,
                persisted_next_id,
            } => write!(
                f,
                "Cannot save a stale queue snapshot (next_id {provided_next_id} is behind persisted {persisted_next_id})."
            ),
            Self::StaleRun { expected, .. } => write!(
                f,
                "Run {} for task #{} is no longer the active persisted run.",
                expected.run_id, expected.task_id
            ),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl Error for QueueStoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::OwnershipLost
            | Self::TakeoverBlocked(_)
            | Self::RecoveryRequired(_)
            | Self::ActiveRunInProgress(_)
            | Self::StaleSnapshot { .. }
            | Self::StaleRun { .. } => None,
        }
    }
}

impl From<io::Error> for QueueStoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueuePayload {
    version: u32,
    #[serde(default)]
    owner_token: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_active_run")]
    active_run: Option<ActiveRun>,
    next_id: u64,
    #[serde(deserialize_with = "deserialize_task_objects")]
    tasks: Vec<QueuedTask>,
}

#[derive(Serialize)]
struct QueuePayloadRef<'a> {
    version: u32,
    owner_token: Option<&'a str>,
    active_run: Option<&'a ActiveRun>,
    next_id: u64,
    tasks: &'a [QueuedTask],
}

struct StoredQueue {
    owner_token: Option<String>,
    active_run: Option<ActiveRun>,
    queue: TaskQueue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueStore {
    key: String,
    file: PathBuf,
}

impl QueueStore {
    pub fn discover(config: &Path, cwd: &Path) -> io::Result<Self> {
        let key = settings::project_key(cwd)?;
        let file = settings::project_file(config, "queues", &key);
        Ok(Self { key, file })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    pub fn load(&self) -> Result<TaskQueue, QueueStoreError> {
        Ok(self.inspect()?.queue)
    }

    pub fn inspect(&self) -> Result<QueueSnapshot, QueueStoreError> {
        if matches!(
            self.file.symlink_metadata(),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            return Ok(QueueSnapshot {
                queue: TaskQueue::new(),
                active_run: None,
                recovery_required: false,
            });
        }
        let _lock = storage::lock_shared_if_exists(&self.lock_path())?;
        let Some(stored) = self.read_stored()? else {
            return Ok(QueueSnapshot {
                queue: TaskQueue::new(),
                active_run: None,
                recovery_required: false,
            });
        };
        let recovery_required =
            stored.active_run.is_some() && !storage::is_locked(&self.running_lock_path())?;
        Ok(QueueSnapshot {
            queue: stored.queue,
            active_run: stored.active_run,
            recovery_required,
        })
    }

    pub fn take_ownership(&self) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        self.acquire_ownership(false)
    }

    pub fn try_take_ownership(&self) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        self.acquire_ownership(true)
    }

    pub fn claim_new(&self, queue: &TaskQueue) -> Result<QueueOwner, QueueStoreError> {
        self.acquire_new(queue, false)
    }

    pub fn try_claim_new(&self, queue: &TaskQueue) -> Result<QueueOwner, QueueStoreError> {
        self.acquire_new(queue, true)
    }

    fn acquire_new(
        &self,
        queue: &TaskQueue,
        nonblocking: bool,
    ) -> Result<QueueOwner, QueueStoreError> {
        let _lock = storage::lock(&self.lock_path(), nonblocking)?;
        match self.file.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(QueueStoreError::OwnershipLost),
        }
        if queue.running().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot claim a new queue with a running task",
            )
            .into());
        }
        let token = generate_token();
        let bytes = self.serialize(Some(&token), None, queue)?;
        storage::write_atomic(&self.file, &bytes, false, || Ok(()))?;
        Ok(QueueOwner {
            store: self.clone(),
            token,
            active_run: None,
            running_lock: None,
        })
    }

    pub fn recover_interrupted_run(
        &self,
        run: &ActiveRun,
        confirmation: WorkerStoppedConfirmation,
    ) -> Result<TaskQueue, QueueStoreError> {
        self.recover_run(run, confirmation, false)
    }

    pub fn try_recover_interrupted_run(
        &self,
        run: &ActiveRun,
        confirmation: WorkerStoppedConfirmation,
    ) -> Result<TaskQueue, QueueStoreError> {
        self.recover_run(run, confirmation, true)
    }

    fn acquire_ownership(
        &self,
        nonblocking: bool,
    ) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        let _lock = storage::lock(&self.lock_path(), nonblocking)?;
        let queue = match self.read_stored()? {
            Some(stored) => {
                if let Some(active_run) = stored.active_run {
                    if storage::is_locked(&self.running_lock_path())? {
                        return Err(QueueStoreError::TakeoverBlocked(active_run));
                    }
                    return Err(QueueStoreError::RecoveryRequired(active_run));
                }
                stored.queue
            }
            None => TaskQueue::new(),
        };
        let token = generate_token();
        let bytes = self.serialize(Some(&token), None, &queue)?;
        storage::write_atomic(&self.file, &bytes, true, || Ok(()))?;
        let owner = QueueOwner {
            store: self.clone(),
            token,
            active_run: None,
            running_lock: None,
        };
        Ok((owner, queue))
    }

    fn recover_run(
        &self,
        expected: &ActiveRun,
        _confirmation: WorkerStoppedConfirmation,
        nonblocking: bool,
    ) -> Result<TaskQueue, QueueStoreError> {
        let _lock = storage::lock(&self.lock_path(), nonblocking)?;
        let Some(mut stored) = self.read_stored()? else {
            return Err(QueueStoreError::StaleRun {
                expected: expected.clone(),
                current: None,
            });
        };
        if stored.active_run.as_ref() != Some(expected) {
            return Err(QueueStoreError::StaleRun {
                expected: expected.clone(),
                current: stored.active_run,
            });
        }
        if storage::is_locked(&self.running_lock_path())? {
            return Err(QueueStoreError::TakeoverBlocked(expected.clone()));
        }
        stored
            .queue
            .recover_running(expected.task_id, None)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let bytes = self.serialize(None, None, &stored.queue)?;
        storage::write_atomic(&self.file, &bytes, true, || Ok(()))?;
        Ok(stored.queue)
    }

    fn read_stored(&self) -> io::Result<Option<StoredQueue>> {
        let Some(payload) =
            settings::read_project_json::<QueuePayload>(&self.file, &self.key, "queue")?
        else {
            return Ok(None);
        };
        if payload.version != SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported queue schema version {}", payload.version),
            ));
        }
        if let Some(token) = &payload.owner_token
            && token.trim().is_empty()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "owner_token must not be empty",
            ));
        }
        let queue = TaskQueue::from_persisted(payload.next_id, payload.tasks)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        validate_active_run(&queue, payload.active_run.as_ref())?;
        Ok(Some(StoredQueue {
            owner_token: payload.owner_token,
            active_run: payload.active_run,
            queue,
        }))
    }

    fn serialize(
        &self,
        owner_token: Option<&str>,
        active_run: Option<&ActiveRun>,
        queue: &TaskQueue,
    ) -> io::Result<Vec<u8>> {
        let payload = QueuePayloadRef {
            version: SCHEMA_VERSION,
            owner_token,
            active_run,
            next_id: queue.next_id(),
            tasks: queue.tasks(),
        };
        let projects = BTreeMap::from([(&self.key, payload)]);
        Ok(serde_json::to_vec_pretty(&projects)?)
    }

    fn lock_path(&self) -> PathBuf {
        self.file.with_added_extension("lock")
    }

    fn running_lock_path(&self) -> PathBuf {
        self.file.with_added_extension("running.lock")
    }
}

pub struct QueueOwner {
    store: QueueStore,
    token: String,
    active_run: Option<ActiveRun>,
    running_lock: Option<storage::Lock>,
}

impl fmt::Debug for QueueOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueOwner")
            .field("store", &self.store)
            .field("token", &self.token)
            .field("active_run", &self.active_run)
            .field("has_running_lock", &self.running_lock.is_some())
            .finish()
    }
}

impl QueueOwner {
    pub fn store(&self) -> &QueueStore {
        &self.store
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn active_run(&self) -> Option<&ActiveRun> {
        self.active_run.as_ref()
    }

    pub fn save(&mut self, queue: &TaskQueue) -> Result<(), QueueStoreError> {
        self.write(queue, false)
    }

    pub fn try_save(&mut self, queue: &TaskQueue) -> Result<(), QueueStoreError> {
        self.write(queue, true)
    }

    pub fn finish_run(
        &mut self,
        run: &ActiveRun,
        outcome: RunOutcome,
        confirmation: WorkerStoppedConfirmation,
    ) -> Result<TaskQueue, QueueStoreError> {
        self.complete_run(run, outcome, confirmation, false)
    }

    pub fn try_finish_run(
        &mut self,
        run: &ActiveRun,
        outcome: RunOutcome,
        confirmation: WorkerStoppedConfirmation,
    ) -> Result<TaskQueue, QueueStoreError> {
        self.complete_run(run, outcome, confirmation, true)
    }

    fn write(&mut self, queue: &TaskQueue, nonblocking: bool) -> Result<(), QueueStoreError> {
        let _lock = storage::lock(&self.store.lock_path(), nonblocking)?;
        let Some(stored) = self.store.read_stored()? else {
            self.running_lock = None;
            self.active_run = None;
            return Err(QueueStoreError::OwnershipLost);
        };
        if stored.owner_token.as_deref() != Some(self.token.as_str()) {
            self.running_lock = None;
            self.active_run = None;
            return Err(QueueStoreError::OwnershipLost);
        }

        let (next_active_run, acquired_running_lock) = match stored.active_run {
            Some(persisted) => {
                // Ordinary saves must preserve the persisted active run and cannot clear or swap it.
                if self.active_run.as_ref() != Some(&persisted)
                    || self.running_lock.is_none()
                    || queue.running().map(|task| task.id) != Some(persisted.task_id)
                {
                    return Err(QueueStoreError::ActiveRunInProgress(persisted));
                }
                (Some(persisted), None)
            }
            None => match queue.running() {
                Some(running) => {
                    let run = ActiveRun {
                        task_id: running.id,
                        run_id: generate_token(),
                    };
                    let lock = if self.running_lock.is_none() {
                        Some(storage::lock(&self.store.running_lock_path(), true)?)
                    } else {
                        None
                    };
                    (Some(run), lock)
                }
                None => (None, None),
            },
        };

        if queue.next_id() < stored.queue.next_id() {
            drop(acquired_running_lock);
            return Err(QueueStoreError::StaleSnapshot {
                provided_next_id: queue.next_id(),
                persisted_next_id: stored.queue.next_id(),
            });
        }

        let bytes = self
            .store
            .serialize(Some(&self.token), next_active_run.as_ref(), queue)?;
        if let Err(error) = storage::write_atomic(&self.store.file, &bytes, true, || Ok(())) {
            drop(acquired_running_lock);
            return Err(error.into());
        }

        if let Some(run) = next_active_run {
            self.active_run = Some(run);
            if let Some(lock) = acquired_running_lock {
                self.running_lock = Some(lock);
            }
        }
        Ok(())
    }

    fn complete_run(
        &mut self,
        expected: &ActiveRun,
        outcome: RunOutcome,
        _confirmation: WorkerStoppedConfirmation,
        nonblocking: bool,
    ) -> Result<TaskQueue, QueueStoreError> {
        let _lock = storage::lock(&self.store.lock_path(), nonblocking)?;
        let Some(mut stored) = self.store.read_stored()? else {
            self.running_lock = None;
            self.active_run = None;
            return Err(QueueStoreError::OwnershipLost);
        };
        if stored.owner_token.as_deref() != Some(self.token.as_str()) {
            self.running_lock = None;
            self.active_run = None;
            return Err(QueueStoreError::OwnershipLost);
        }
        if stored.active_run.as_ref() != Some(expected)
            || self.active_run.as_ref() != Some(expected)
        {
            return Err(QueueStoreError::StaleRun {
                expected: expected.clone(),
                current: stored.active_run,
            });
        }

        // Apply only this run's outcome to the latest persisted queue under the lock
        // so concurrent enqueues or edits saved while the task ran are preserved.
        let (passed, note) = match outcome {
            RunOutcome::Passed => (true, None),
            RunOutcome::NeedsAttention(note) => (false, note),
        };
        stored
            .queue
            .finish_running(passed, note)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;

        let bytes = self
            .store
            .serialize(Some(&self.token), None, &stored.queue)?;
        storage::write_atomic(&self.store.file, &bytes, true, || Ok(()))?;
        self.active_run = None;
        self.running_lock = None;
        Ok(stored.queue)
    }
}

fn validate_active_run(queue: &TaskQueue, active_run: Option<&ActiveRun>) -> io::Result<()> {
    let mut running_tasks = queue
        .tasks()
        .iter()
        .filter(|task| task.status == TaskStatus::Running);
    let first = running_tasks.next();
    if running_tasks.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "at most one task may be running",
        ));
    }
    match (first, active_run) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "active_run requires a matching running task",
        )),
        (Some(_), None) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "running task requires a matching active_run",
        )),
        (Some(task), Some(run)) => {
            if run.task_id != task.id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "active_run task_id does not match running task",
                ));
            }
            if run.run_id.trim().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "active_run run_id must not be empty",
                ));
            }
            Ok(())
        }
    }
}

fn generate_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut hasher = RandomState::new().build_hasher();
    pid.hash(&mut hasher);
    seq.hash(&mut hasher);
    nanos.hash(&mut hasher);
    let entropy = hasher.finish();
    format!("{pid:x}-{seq:x}-{nanos:x}-{entropy:016x}")
}

fn deserialize_optional_active_run<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ActiveRun>, D::Error> {
    struct OptionalActiveRunVisitor;

    impl<'de> Visitor<'de> for OptionalActiveRunVisitor {
        type Value = Option<ActiveRun>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("null or an active_run JSON object")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            deserializer.deserialize_map(ActiveRunObject).map(Some)
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            ActiveRun::deserialize(MapAccessDeserializer::new(map)).map(Some)
        }
    }

    deserializer.deserialize_option(OptionalActiveRunVisitor)
}

struct ActiveRunObject;

impl<'de> Visitor<'de> for ActiveRunObject {
    type Value = ActiveRun;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an active_run JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<ActiveRun, M::Error> {
        ActiveRun::deserialize(MapAccessDeserializer::new(map))
    }
}

fn deserialize_task_objects<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<QueuedTask>, D::Error> {
    struct TasksVisitor;

    impl<'de> Visitor<'de> for TasksVisitor {
        type Value = Vec<QueuedTask>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list of task objects")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut tasks = Vec::new();
            while let Some(task) = seq.next_element_seed(TaskObject)? {
                tasks.push(task);
            }
            Ok(tasks)
        }
    }

    deserializer.deserialize_seq(TasksVisitor)
}

struct TaskObject;

impl<'de> DeserializeSeed<'de> for TaskObject {
    type Value = QueuedTask;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<QueuedTask, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for TaskObject {
    type Value = QueuedTask;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a task JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<QueuedTask, M::Error> {
        QueuedTask::deserialize(MapAccessDeserializer::new(map))
    }
}

#[cfg(test)]
#[path = "tests/queue_store_tests.rs"]
mod tests;
