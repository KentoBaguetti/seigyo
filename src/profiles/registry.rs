use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io,
    path::{Path, PathBuf},
};

use super::{
    Definition, Diagnostic, Profile,
    loader::{self, Source, Sources},
    resolver,
};

pub struct Registry {
    directory: Option<PathBuf>,
    sources: Sources,
    profiles: BTreeMap<String, Profile>,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PreparedSave {
    id: String,
    source: Source,
    original: Option<Vec<u8>>,
    resolved: BTreeMap<String, Profile>,
}

#[derive(Debug)]
pub struct SavedProfile(PreparedSave);

impl PreparedSave {
    pub fn write(self) -> io::Result<SavedProfile> {
        loader::save(&self.source, self.original.as_deref(), |directory| {
            let sources = Sources::load_for_save(directory)?;
            let current = resolve_family(&self.id, &self.source, &sources.files, |_| None)
                .map_err(|error| {
                    io::Error::other(format!("Profile validation on disk failed: {error}"))
                })?;
            if current.keys().ne(self.resolved.keys()) {
                return Err(io::Error::other(
                    "Profile descendants changed on disk. Restart to reload.",
                ));
            }
            for (id, profile) in &current {
                let prepared = &self.resolved[id];
                if profile.instructions != prepared.instructions
                    || profile.skills != prepared.skills
                {
                    return Err(io::Error::other(format!(
                        "Effective instructions or skills for {id} changed on disk. Restart to reload."
                    )));
                }
            }
            Ok(())
        })?;
        Ok(SavedProfile(self))
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::resolve(Sources::builtins())
    }
}

impl Registry {
    pub fn load(directory: &Path) -> Self {
        let mut registry = Self::resolve(Sources::load(directory));
        registry.directory = Some(directory.to_owned());
        registry
    }

    pub(super) fn resolve(mut sources: Sources) -> Self {
        let mut diagnostics = std::mem::take(&mut sources.errors);
        let mut profiles = BTreeMap::new();
        for id in sources.files.keys() {
            if let Err(error) =
                resolver::resolve(id, |id| sources.files.get(id), |_| None, &mut profiles)
            {
                diagnostics.push(error);
            }
        }
        Self {
            directory: None,
            sources,
            profiles,
            diagnostics,
        }
    }

    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.profiles.get(id)
    }

    pub fn profiles(&self) -> impl Iterator<Item = &Profile> {
        self.profiles.values()
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    pub fn prepare_save(
        &self,
        id: &str,
        draft: Definition,
        edit: bool,
    ) -> Result<PreparedSave, String> {
        let slug = id
            .strip_prefix("user.")
            .filter(|slug| {
                loader::valid_slug(slug) && !slug.bytes().any(|c| c.is_ascii_uppercase())
            })
            .ok_or("Use user. followed by lowercase letters, digits, '-' or '_'.")?;
        let directory = self
            .directory
            .as_ref()
            .ok_or("Profile directory unavailable.")?;
        let (path, original) = if edit {
            let original = self
                .sources
                .files
                .get(id)
                .filter(|_| self.get(id).is_some())
                .ok_or("Select a valid personal profile to edit.")?;
            (original.path.clone(), Some(original.bytes.clone()))
        } else {
            if self.sources.files.contains_key(id) {
                return Err(format!("Profile ID {id} already exists."));
            }
            (directory.join(format!("{slug}.md")), None)
        };
        let source = loader::encode(path, draft)?;
        let resolved = resolve_family(id, &source, &self.sources.files, |key| self.get(key))
            .map_err(|error| error.to_string())?;
        Ok(PreparedSave {
            id: id.into(),
            source,
            original,
            resolved,
        })
    }

    pub fn apply_save(&mut self, SavedProfile(save): SavedProfile) -> String {
        let paths: HashSet<_> = save
            .resolved
            .values()
            .map(|profile| &profile.path)
            .collect();
        self.diagnostics
            .retain(|diagnostic| !paths.contains(&diagnostic.path));
        self.sources.files.insert(save.id.clone(), save.source);
        self.profiles.extend(save.resolved);
        save.id
    }
}

fn resolve_family<'a>(
    id: &str,
    source: &'a Source,
    files: &'a BTreeMap<String, Source>,
    cached: impl Fn(&str) -> Option<&'a Profile>,
) -> Result<BTreeMap<String, Profile>, Diagnostic> {
    let affected = family(id, files);
    let mut resolved = BTreeMap::new();
    for member in &affected {
        resolver::resolve(
            member,
            |key| {
                if key == id {
                    Some(source)
                } else {
                    files.get(key)
                }
            },
            |key| {
                if affected.contains(key) {
                    None
                } else {
                    cached(key)
                }
            },
            &mut resolved,
        )?;
    }
    resolved.retain(|id, _| affected.contains(id.as_str()));
    Ok(resolved)
}

fn family<'a>(id: &'a str, files: &'a BTreeMap<String, Source>) -> BTreeSet<&'a str> {
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    for (id, source) in files {
        if let Ok(definition) = &source.definition
            && let Some(parent) = definition.extends.as_deref()
        {
            children.entry(parent).or_default().push(id);
        }
    }
    let mut family = BTreeSet::from([id]);
    let mut pending = vec![id];
    while let Some(parent) = pending.pop() {
        if let Some(children) = children.get(parent) {
            pending.extend(
                children
                    .iter()
                    .copied()
                    .filter(|child| family.insert(child)),
            );
        }
    }
    family
}
