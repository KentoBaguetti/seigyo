use std::{collections::BTreeMap, path::Path};

use super::{Diagnostic, Profile, loader::Sources, resolver};

pub struct Registry {
    profiles: BTreeMap<String, Profile>,
    diagnostics: Vec<Diagnostic>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::resolve(Sources::builtins())
    }
}

impl Registry {
    pub fn load(directory: &Path) -> Self {
        Self::resolve(Sources::load(directory))
    }

    pub(super) fn resolve(sources: Sources) -> Self {
        let Sources { files, mut errors } = sources;
        let mut profiles = BTreeMap::new();
        for id in files.keys() {
            if let Err(error) = resolver::resolve(id, &files, &mut profiles) {
                errors.push(error);
            }
        }
        Self {
            profiles,
            diagnostics: errors,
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
}
