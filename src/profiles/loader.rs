use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{CODER, Definition, Diagnostic, MAX_SOURCE_BYTES, REVIEWER};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    name: String,
    extends: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
}

pub(super) struct Source {
    pub path: PathBuf,
    pub definition: Result<Definition, String>,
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
            sources.insert(id.into(), path.into(), parse(text));
        }
        sources
    }

    pub fn load(directory: &Path) -> Self {
        let mut sources = Self::builtins();
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    sources.error(directory, e);
                }
                return sources;
            }
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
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
                Err(e) => sources.error(&path, e),
            }
        }
        paths.sort();
        for path in paths {
            sources.personal(path);
        }
        sources
    }

    fn error(&mut self, path: &Path, error: impl ToString) {
        self.errors.push(Diagnostic {
            path: path.to_owned(),
            chain: Vec::new(),
            message: error.to_string(),
        });
    }

    pub(super) fn personal(&mut self, path: PathBuf) {
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| valid_slug(s))
        else {
            self.error(
                &path,
                "expected a profile filename with letters, digits, '-' or '_'",
            );
            return;
        };
        let id = format!("user.{}", stem.to_ascii_lowercase());
        let mut bytes = Vec::new();
        let definition = fs::File::open(&path)
            .and_then(|file| {
                file.take(MAX_SOURCE_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(|e| e.to_string())
            .and_then(|len| {
                if len > MAX_SOURCE_BYTES {
                    return Err(format!("profile exceeds {MAX_SOURCE_BYTES} source bytes"));
                }
                parse(std::str::from_utf8(&bytes).map_err(|e| e.to_string())?)
            });
        self.insert(id, path, definition);
    }

    fn insert(&mut self, id: String, path: PathBuf, definition: Result<Definition, String>) {
        use std::collections::btree_map::Entry;
        match self.files.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(Source { path, definition });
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

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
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
        if !skill.split([':', '.']).all(valid_slug) {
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
