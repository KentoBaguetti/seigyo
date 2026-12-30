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
    queue::{QueuedTask, TaskQueue},
    settings, storage,
};

pub const SCHEMA_VERSION: u32 = 1;
pub const OWNERSHIP_LOST_MESSAGE: &str =
    "Another session took ownership. Take ownership to make changes.";
pub const TAKEOVER_BLOCKED_MESSAGE: &str =
    "Cannot take ownership while another session has a running task.";

#[derive(Debug)]
pub enum QueueStoreError {
    OwnershipLost,
    TakeoverBlocked,
    Io(io::Error),
}

impl QueueStoreError {
    pub fn is_ownership_lost(&self) -> bool {
        matches!(self, Self::OwnershipLost)
    }

    pub fn is_takeover_blocked(&self) -> bool {
        matches!(self, Self::TakeoverBlocked)
    }

    pub fn is_would_block(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::WouldBlock)
    }

    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io(error) => Some(error),
            Self::OwnershipLost | Self::TakeoverBlocked => None,
        }
    }
}

impl fmt::Display for QueueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnershipLost => f.write_str(OWNERSHIP_LOST_MESSAGE),
            Self::TakeoverBlocked => f.write_str(TAKEOVER_BLOCKED_MESSAGE),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl Error for QueueStoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::OwnershipLost | Self::TakeoverBlocked => None,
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
    next_id: u64,
    #[serde(deserialize_with = "deserialize_task_objects")]
    tasks: Vec<QueuedTask>,
}

#[derive(Serialize)]
struct QueuePayloadRef<'a> {
    version: u32,
    owner_token: &'a str,
    next_id: u64,
    tasks: &'a [QueuedTask],
}

struct StoredQueue {
    owner_token: Option<String>,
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
        if matches!(
            self.file.symlink_metadata(),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            return Ok(TaskQueue::new());
        }
        let _lock = storage::lock_shared_if_exists(&self.lock_path())?;
        let Some(mut stored) = self.read_stored()? else {
            return Ok(TaskQueue::new());
        };
        if stored.queue.running().is_some() && !storage::is_locked(&self.running_lock_path())? {
            stored.queue.recover_on_load();
        }
        Ok(stored.queue)
    }

    pub fn take_ownership(&self) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        self.acquire_ownership(false)
    }

    pub fn try_take_ownership(&self) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        self.acquire_ownership(true)
    }

    fn acquire_ownership(
        &self,
        nonblocking: bool,
    ) -> Result<(QueueOwner, TaskQueue), QueueStoreError> {
        let _lock = storage::lock(&self.lock_path(), nonblocking)?;
        let mut queue = match self.read_stored()? {
            Some(stored) => stored.queue,
            None => TaskQueue::new(),
        };
        if queue.running().is_some() {
            if storage::is_locked(&self.running_lock_path())? {
                return Err(QueueStoreError::TakeoverBlocked);
            }
            queue.recover_on_load();
        }
        let token = generate_owner_token();
        let bytes = self.serialize(&token, &queue)?;
        storage::write_atomic(&self.file, &bytes, true, || Ok(()))?;
        let owner = QueueOwner {
            store: self.clone(),
            token,
            running_lock: None,
        };
        Ok((owner, queue))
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
        Ok(Some(StoredQueue {
            owner_token: payload.owner_token,
            queue,
        }))
    }

    fn serialize(&self, owner_token: &str, queue: &TaskQueue) -> io::Result<Vec<u8>> {
        let payload = QueuePayloadRef {
            version: SCHEMA_VERSION,
            owner_token,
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
    running_lock: Option<storage::Lock>,
}

impl fmt::Debug for QueueOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueOwner")
            .field("store", &self.store)
            .field("token", &self.token)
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

    pub fn save(&mut self, queue: &TaskQueue) -> Result<(), QueueStoreError> {
        self.write(queue, false)
    }

    pub fn try_save(&mut self, queue: &TaskQueue) -> Result<(), QueueStoreError> {
        self.write(queue, true)
    }

    fn write(&mut self, queue: &TaskQueue, nonblocking: bool) -> Result<(), QueueStoreError> {
        let _lock = storage::lock(&self.store.lock_path(), nonblocking)?;
        let Some(stored) = self.store.read_stored()? else {
            self.running_lock = None;
            return Err(QueueStoreError::OwnershipLost);
        };
        if stored.owner_token.as_deref() != Some(self.token.as_str()) {
            self.running_lock = None;
            return Err(QueueStoreError::OwnershipLost);
        }

        let has_running = queue.running().is_some();
        let acquired_running_lock = if has_running && self.running_lock.is_none() {
            Some(storage::lock(&self.store.running_lock_path(), true)?)
        } else {
            None
        };

        let bytes = self.store.serialize(&self.token, queue)?;
        if let Err(error) = storage::write_atomic(&self.store.file, &bytes, true, || Ok(())) {
            drop(acquired_running_lock);
            return Err(error.into());
        }

        if has_running {
            if let Some(lock) = acquired_running_lock {
                self.running_lock = Some(lock);
            }
        } else {
            self.running_lock = None;
        }
        Ok(())
    }
}

fn generate_owner_token() -> String {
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
