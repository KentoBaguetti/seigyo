use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};

use crate::{
    queue::{QueuedTask, TaskQueue},
    settings,
};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueuePayload {
    version: u32,
    next_id: u64,
    #[serde(deserialize_with = "deserialize_task_objects")]
    tasks: Vec<QueuedTask>,
}

#[derive(Serialize)]
struct QueuePayloadRef<'a> {
    version: u32,
    next_id: u64,
    tasks: &'a [QueuedTask],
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

    pub fn load(&self) -> io::Result<TaskQueue> {
        let Some(mut queue) = self.read()? else {
            return Ok(TaskQueue::new());
        };
        queue.recover_on_load();
        Ok(queue)
    }

    pub fn save(&self, queue: &TaskQueue) -> io::Result<()> {
        self.write(queue, false)
    }

    pub fn try_save(&self, queue: &TaskQueue) -> io::Result<()> {
        self.write(queue, true)
    }

    fn read(&self) -> io::Result<Option<TaskQueue>> {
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
        let queue = TaskQueue::from_persisted(payload.next_id, payload.tasks)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        Ok(Some(queue))
    }

    fn write(&self, queue: &TaskQueue, nonblocking: bool) -> io::Result<()> {
        settings::update_file(&self.file, nonblocking, || {
            let _ = self.read()?;
            let payload = QueuePayloadRef {
                version: SCHEMA_VERSION,
                next_id: queue.next_id(),
                tasks: queue.tasks(),
            };
            let projects = BTreeMap::from([(&self.key, payload)]);
            Ok(serde_json::to_vec_pretty(&projects)?)
        })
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
