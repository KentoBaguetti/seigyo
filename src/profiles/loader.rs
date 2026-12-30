use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::storage;

use super::{CODER, Definition, Diagnostic, MAX_SOURCE_BYTES, REVIEWER};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    extends: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub path: PathBuf,
    pub definition: Result<Definition, String>,
    pub bytes: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Sources {
    pub files: BTreeMap<String, Source>,
    pub errors: Vec<Diagnostic>,
}

impl Sources {
    pub fn builtins() -> Self {
        let mut sources = Self::default();
        for (id, path, text) in [
            (
                CODER,
                "profiles/coder.md",
                include_str!("../../profiles/coder.md"),
            ),
            (
                REVIEWER,
                "profiles/reviewer.md",
                include_str!("../../profiles/reviewer.md"),
            ),
        ] {
            sources.insert(id.into(), path.into(), Ok(text.as_bytes().to_vec()));
        }
        sources
    }

    pub fn load(directory: &Path) -> Self {
        Self::load_directory(directory, false).expect("startup reports directory errors")
    }

    pub fn load_for_save(directory: &Path) -> io::Result<Self> {
        Self::load_directory(directory, true)
    }

    fn load_directory(directory: &Path, require_readable: bool) -> io::Result<Self> {
        let mut sources = Self::builtins();
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) if require_readable => return Err(e),
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    sources.error(directory, e);
                }
                return Ok(sources);
            }
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if require_readable => return Err(e),
                Err(e) => {
                    sources.error(directory, e);
                    continue;
                }
            };
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_file() => paths.push(path),
                Ok(_) => continue,
                Err(e) if require_readable => return Err(e),
                Err(e) => sources.error(&path, e),
            }
        }
        paths.sort();
        for path in paths {
            sources.personal(path, require_readable)?;
        }
        Ok(sources)
    }

    fn error(&mut self, path: &Path, error: impl ToString) {
        self.errors.push(Diagnostic {
            path: path.to_owned(),
            chain: Vec::new(),
            message: error.to_string(),
        });
    }

    pub(super) fn personal(&mut self, path: PathBuf, require_readable: bool) -> io::Result<()> {
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| valid_slug(s))
        else {
            self.error(
                &path,
                "expected a profile filename with letters, digits, '-' or '_'",
            );
            return Ok(());
        };
        let id = format!("user.{}", stem.to_ascii_lowercase());
        let bytes = match read_source(&path) {
            Ok(bytes) => Ok(bytes),
            Err(e) if require_readable => return Err(e),
            Err(e) => Err(e.to_string()),
        };
        self.insert(id, path, bytes);
        Ok(())
    }

    fn insert(&mut self, id: String, path: PathBuf, bytes: Result<Vec<u8>, String>) {
        use std::collections::btree_map::Entry;
        match self.files.entry(id) {
            Entry::Vacant(entry) => {
                let (bytes, definition) = match bytes {
                    Ok(bytes) => {
                        let definition = parse_bytes(&bytes);
                        (bytes, definition)
                    }
                    Err(error) => (Vec::new(), Err(error)),
                };
                entry.insert(Source {
                    path,
                    definition,
                    bytes,
                });
            }
            Entry::Occupied(mut entry) => {
                let original = &entry.get().path;
                self.errors.push(Diagnostic {
                    path: path.clone(),
                    chain: vec![entry.key().clone()],
                    message: format!(
                        "duplicate profile ID, first defined in {}",
                        original.display()
                    ),
                });
                entry.get_mut().definition = Err(format!(
                    "duplicate profile ID, also defined in {}",
                    path.display()
                ));
            }
        }
    }
}

pub(super) fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn read_source(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn parse_bytes(bytes: &[u8]) -> Result<Definition, String> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(format!("profile exceeds {MAX_SOURCE_BYTES} source bytes"));
    }
    parse(std::str::from_utf8(bytes).map_err(|e| e.to_string())?)
}

pub(super) fn encode(path: PathBuf, draft: Definition) -> Result<Source, String> {
    if draft.name.contains('\0')
        || draft.skills.iter().any(|s| s.contains('\0'))
        || draft.extends.as_ref().is_some_and(|s| s.contains('\0'))
        || draft.instructions.contains('\0')
    {
        return Err("profile contains a NUL byte".into());
    }
    let header = Header {
        name: draft.name,
        extends: draft.extends,
        skills: draft.skills,
    };
    let json = serde_json::to_string_pretty(&header).map_err(|e| e.to_string())?;
    let bytes = format!("---\n{json}\n---\n{}\n", draft.instructions).into_bytes();
    let definition = Ok(parse_bytes(&bytes)?);
    Ok(Source {
        path,
        definition,
        bytes,
    })
}

pub(super) fn save(
    source: &Source,
    original: Option<&[u8]>,
    validate_graph: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let path = &source.path;
    let directory = path.parent().expect("personal profile directory");
    let _lock = storage::lock(&directory.join(".profiles.lock"), true)?;
    let filename = path.file_name().expect("personal profile filename");
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().eq_ignore_ascii_case(filename)
            && (original.is_none() || entry.path() != *path)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Profile ID already exists at {}", entry.path().display()),
            ));
        }
    }
    validate_graph(directory)?;
    storage::write_atomic(path, &source.bytes, original.is_some(), || {
        let Some(original) = original else {
            return Ok(());
        };
        let changed =
            || io::Error::other("Profile changed or was deleted on disk. Restart to reload.");
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(changed()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(changed()),
            Err(error) => return Err(error),
        }
        match read_source(path) {
            Ok(bytes) if bytes == original => Ok(()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Err(changed()),
        }
    })
}

fn parse(text: &str) -> Result<Definition, String> {
    if text.contains('\0') {
        return Err("profile contains a NUL byte".into());
    }
    let text = text.replace("\r\n", "\n");
    let mut lines = text.split_inclusive('\n');
    if lines.next() != Some("---\n") {
        return Err("expected --- before the JSON header".into());
    }
    let mut json = String::new();
    loop {
        let line = lines.next().ok_or("expected --- after the JSON header")?;
        if line.trim_end() == "---" {
            break;
        }
        json.push_str(line);
    }
    if !json.trim_start().starts_with('{') {
        return Err("expected a JSON object in the header".into());
    }
    let header: Header =
        serde_json::from_str(&json).map_err(|e| format!("invalid JSON header: {e}"))?;
    if header.name.trim().is_empty() || header.name.chars().any(char::is_control) {
        return Err("expected a nonempty, single-line profile name".into());
    }
    if let Some(parent) = &header.extends {
        let valid = parent.split_once('.').is_some_and(|(namespace, slug)| {
            matches!(namespace, "user" | "builtin")
                && valid_slug(slug)
                && !slug.bytes().any(|b| b.is_ascii_uppercase())
        });
        if !valid {
            return Err(format!("invalid parent ID {parent:?}"));
        }
    }
    for skill in &header.skills {
        if !super::valid_skill_reference(skill) {
            return Err(format!("invalid skill reference {skill:?}"));
        }
    }
    Ok(Definition {
        name: header.name.trim().to_owned(),
        extends: header.extends,
        skills: header.skills,
        instructions: lines.collect::<String>().trim_matches('\n').to_owned(),
    })
}
