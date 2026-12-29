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
        loader::save(&self.source, self.original.as_deref())?;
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
        let affected = self.family(id);
        let mut resolved = BTreeMap::new();
        for member in &affected {
            resolver::resolve(
                member,
                |key| {
                    if key == id {
                        Some(&source)
                    } else {
                        self.sources.files.get(key)
                    }
                },
                |key| {
                    if affected.contains(key) {
                        None
                    } else {
                        self.get(key)
                    }
                },
                &mut resolved,
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(PreparedSave {
            id: id.into(),
            source,
            original,
            resolved,
        })
    }

    fn family<'a>(&'a self, id: &'a str) -> BTreeSet<&'a str> {
        let mut children = BTreeMap::<&str, Vec<&str>>::new();
        for (id, source) in &self.sources.files {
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
