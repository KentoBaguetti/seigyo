use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    assignments::{AgentRole, Assignments},
    profiles::Registry,
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeSeed, Error, IgnoredAny, MapAccess, Visitor, value::MapAccessDeserializer},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Defaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    coder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewer: Option<String>,
}

pub struct ProjectSettings {
    key: String,
    file: PathBuf,
}

impl ProjectSettings {
    pub fn discover(config: &Path, cwd: &Path) -> io::Result<Self> {
        let project = project_directory(cwd)?;
        let key = project
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "project path is not UTF-8"))?;
        let file = config
            .join("projects")
            .join(format!("{:016x}.json", fnv1a(&key)));
        Ok(Self { key, file })
    }

    fn read(&self) -> io::Result<Defaults> {
        match self.file.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Defaults::default()),
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected a regular settings file",
                ));
            }
            Ok(_) => {}
        }
        let data = fs::read(&self.file)?;
        let mut json = serde_json::Deserializer::from_slice(&data);
        let defaults = json.deserialize_map(ProjectEntry(&self.key))?;
        json.end()?;
        Ok(defaults)
    }

    pub fn load(&self, registry: Registry) -> (Assignments, Option<String>) {
        match self.read() {
            Ok(saved) => (
                Assignments::new(registry, saved.coder, saved.reviewer),
                None,
            ),
            Err(e) => (
                Assignments::new(registry, None, None),
                Some(format!("{}: {e}", self.file.display())),
            ),
        }
    }

    pub fn save(&self, assignments: &mut Assignments, role: AgentRole, id: &str) -> io::Result<()> {
        self.save_default(assignments, role, id, false)
    }

    pub fn try_save(
        &self,
        assignments: &mut Assignments,
        role: AgentRole,
        id: &str,
    ) -> io::Result<()> {
        self.save_default(assignments, role, id, true)
    }

    fn save_default(
        &self,
        assignments: &mut Assignments,
        role: AgentRole,
        id: &str,
        nonblocking: bool,
    ) -> io::Result<()> {
        assignments.set_project_default(role, id, |role, id| {
            update_file(&self.file, nonblocking, || {
                let mut defaults = self.read()?;
                match role {
                    AgentRole::Coder => defaults.coder = Some(id.to_owned()),
                    AgentRole::Reviewer => defaults.reviewer = Some(id.to_owned()),
                }
                let projects = BTreeMap::from([(&self.key, defaults)]);
                Ok(serde_json::to_vec_pretty(&projects)?)
            })
        })
    }
}

struct ProjectEntry<'a>(&'a str);

impl<'de> Visitor<'de> for ProjectEntry<'_> {
    type Value = Defaults;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("exactly one matching project entry")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Defaults, M::Error> {
        if map.next_key::<String>()?.as_deref() != Some(self.0) {
            return Err(M::Error::custom("project path mismatch"));
        }
        let defaults = map.next_value_seed(DefaultsObject)?;
        if map.next_key::<IgnoredAny>()?.is_some() {
            return Err(M::Error::custom("expected a single project entry"));
        }
        Ok(defaults)
    }
}

struct DefaultsObject;

impl<'de> DeserializeSeed<'de> for DefaultsObject {
    type Value = Defaults;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Defaults, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for DefaultsObject {
    type Value = Defaults;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object with optional coder and reviewer IDs")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Defaults, M::Error> {
        Defaults::deserialize(MapAccessDeserializer::new(map))
    }
}

fn fnv1a(key: &str) -> u64 {
    key.bytes().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd);
    #[cfg(test)]
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    command
}

fn project_directory(cwd: &Path) -> io::Result<PathBuf> {
    let git = git_command(cwd)
        .env("LC_ALL", "C")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()?;
    if git.status.success() {
        let path = String::from_utf8(git.stdout)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let root = Path::new(path.strip_suffix('\n').unwrap_or(&path));
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected absolute Git directory",
            ));
        }
        return root.canonicalize();
    }
    let message = String::from_utf8_lossy(&git.stderr);
    if message.starts_with("fatal: not a git repository") {
        return cwd.canonicalize();
    }
    Err(io::Error::other(message.trim().to_owned()))
}

fn update_file(
    path: &Path,
    nonblocking: bool,
    update: impl FnOnce() -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_added_extension("lock"))?;
    if nonblocking {
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another save is in progress. Try again.",
            ),
            fs::TryLockError::Error(error) => error,
        })?;
    } else {
        lock.lock()?;
    }
    let contents = update()?;
    let temporary = path.with_added_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = (|| {
        file.write_all(&contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
#[path = "tests/settings_tests.rs"]
mod tests;
