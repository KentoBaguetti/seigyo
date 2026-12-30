mod loader;
mod registry;
mod resolver;

use std::{fmt, path::PathBuf};

pub use registry::{PreparedSave, Registry, SavedProfile};

pub fn valid_skill_reference(name: &str) -> bool {
    name.split([':', '.']).all(loader::valid_slug)
}

pub const MAX_SOURCE_BYTES: usize = 32 * 1024;
pub const MAX_INSTRUCTION_BYTES: usize = 64 * 1024;

pub const CODER: &str = "builtin.coder";
pub const REVIEWER: &str = "builtin.reviewer";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub name: String,
    pub extends: Option<String>,
    pub instructions: String,
    pub skills: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub path: PathBuf,
    pub local: Definition,
    pub instructions: String,
    pub skills: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub chain: Vec<String>,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.path.display())?;
        if !self.chain.is_empty() {
            write!(f, "{}: ", self.chain.join(" -> "))?;
        }
        f.write_str(&self.message)
    }
}

#[cfg(test)]
#[path = "../tests/profile_tests.rs"]
mod tests;
