use std::{
    collections::BTreeMap,
    fmt, fs, io,
    marker::PhantomData,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    assignments::{AgentRole, Assignments},
    profiles::Registry,
    storage,
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{
        DeserializeOwned, DeserializeSeed, Error, IgnoredAny, MapAccess, Visitor,
        value::MapAccessDeserializer,
    },
};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Defaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    coder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSettings {
    key: String,
    file: PathBuf,
}

impl ProjectSettings {
    pub fn discover(config: &Path, cwd: &Path) -> io::Result<Self> {
        let key = project_key(cwd)?;
        let file = project_file(config, "projects", &key);
        Ok(Self { key, file })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    fn read(&self) -> io::Result<Defaults> {
        Ok(read_project_json(&self.file, &self.key, "settings")?.unwrap_or_default())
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
            self.write_default(role, id, nonblocking)
        })
    }

    pub fn try_write_default(&self, role: AgentRole, id: &str) -> io::Result<()> {
        self.write_default(role, id, true)
    }

    fn write_default(&self, role: AgentRole, id: &str, nonblocking: bool) -> io::Result<()> {
        update_file(&self.file, nonblocking, || {
            let mut defaults = self.read()?;
            match role {
                AgentRole::Coder => defaults.coder = Some(id.to_owned()),
                AgentRole::Reviewer => defaults.reviewer = Some(id.to_owned()),
            }
            let projects = BTreeMap::from([(&self.key, defaults)]);
            Ok(serde_json::to_vec_pretty(&projects)?)
        })
    }
}

pub(crate) fn read_project_json<T: DeserializeOwned>(
    path: &Path,
    key: &str,
    label: &str,
) -> io::Result<Option<T>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected a regular {label} file"),
            ));
        }
        Ok(_) => {}
    }
    let data = fs::read(path)?;
    let mut json = serde_json::Deserializer::from_slice(&data);
    let value = json.deserialize_map(ProjectEntry {
        key,
        _marker: PhantomData::<T>,
    })?;
    json.end()?;
    Ok(Some(value))
}

struct ProjectEntry<'a, T> {
    key: &'a str,
    _marker: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> Visitor<'de> for ProjectEntry<'_, T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("exactly one matching project entry")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<T, M::Error> {
        if map.next_key::<String>()?.as_deref() != Some(self.key) {
            return Err(M::Error::custom("project path mismatch"));
        }
        let value = map.next_value_seed(MapObject::<T>(PhantomData))?;
        if map.next_key::<IgnoredAny>()?.is_some() {
            return Err(M::Error::custom("expected a single project entry"));
        }
        Ok(value)
    }
}

struct MapObject<T>(PhantomData<T>);

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for MapObject<T> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for MapObject<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
        T::deserialize(MapAccessDeserializer::new(map))
    }
}

pub(crate) fn project_key(cwd: &Path) -> io::Result<String> {
    let project = project_directory(cwd)?;
    project
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "project path is not UTF-8"))
}

pub(crate) fn project_file(config: &Path, subdir: &str, key: &str) -> PathBuf {
    config
        .join(subdir)
        .join(format!("{:016x}.json", fnv1a(key)))
}

pub(crate) fn fnv1a(key: &str) -> u64 {
    key.bytes().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

#[cfg(test)]
fn test_git_ceiling() -> std::ffi::OsString {
    let raw = std::env::temp_dir();
    let mut dirs = vec![raw.clone()];
    if let Ok(canonical) = raw.canonicalize()
        && canonical != raw
    {
        dirs.push(canonical);
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| raw.into_os_string())
}

pub(crate) fn git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd);
    #[cfg(test)]
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CEILING_DIRECTORIES", test_git_ceiling());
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

pub(crate) fn update_file(
    path: &Path,
    nonblocking: bool,
    update: impl FnOnce() -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let _lock = storage::lock(&path.with_added_extension("lock"), nonblocking)?;
    storage::write_atomic(path, &update()?, true, || Ok(()))
}

#[cfg(test)]
#[path = "tests/settings_tests.rs"]
mod tests;
