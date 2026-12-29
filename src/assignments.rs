use std::io;

use crate::profiles::{CODER, Profile, REVIEWER, Registry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Coder,
    Reviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Session,
    Project,
    Builtin,
}

#[derive(Default)]
pub struct RoleAssignment {
    project_default: Option<String>,
    session_override: Option<String>,
}

impl RoleAssignment {
    pub fn project_default(&self) -> Option<&str> {
        self.project_default.as_deref()
    }

    pub fn session_override(&self) -> Option<&str> {
        self.session_override.as_deref()
    }
}

#[derive(Default)]
pub struct Assignments {
    registry: Registry,
    coder: RoleAssignment,
    reviewer: RoleAssignment,
}

impl Assignments {
    pub fn new(registry: Registry, coder: Option<String>, reviewer: Option<String>) -> Self {
        Self {
            registry,
            coder: RoleAssignment {
                project_default: coder,
                ..Default::default()
            },
            reviewer: RoleAssignment {
                project_default: reviewer,
                ..Default::default()
            },
        }
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut Registry {
        &mut self.registry
    }

    pub fn role(&self, role: AgentRole) -> &RoleAssignment {
        match role {
            AgentRole::Coder => &self.coder,
            AgentRole::Reviewer => &self.reviewer,
        }
    }

    fn role_mut(&mut self, role: AgentRole) -> &mut RoleAssignment {
        match role {
            AgentRole::Coder => &mut self.coder,
            AgentRole::Reviewer => &mut self.reviewer,
        }
    }

    pub fn selected(&self, role: AgentRole) -> (&Profile, Source) {
        let choice = self.role(role);
        for (id, source) in [
            (choice.session_override(), Source::Session),
            (choice.project_default(), Source::Project),
        ] {
            if let Some(profile) = id.and_then(|id| self.registry.get(id)) {
                return (profile, source);
            }
        }
        let builtin = match role {
            AgentRole::Coder => CODER,
            AgentRole::Reviewer => REVIEWER,
        };
        (
            self.registry.get(builtin).expect("embedded profile"),
            Source::Builtin,
        )
    }

    pub fn use_for_session(&mut self, role: AgentRole, id: &str) -> Result<(), String> {
        self.validate(id)?;
        self.role_mut(role).session_override = Some(id.to_owned());
        Ok(())
    }

    pub fn clear_override(&mut self, role: AgentRole) {
        self.role_mut(role).session_override = None;
    }

    pub(crate) fn set_project_default(
        &mut self,
        role: AgentRole,
        id: &str,
        save: impl FnOnce(AgentRole, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        self.validate(id).map_err(io::Error::other)?;
        save(role, id)?;
        self.apply_saved_default(role, id.to_owned());
        Ok(())
    }

    pub fn apply_saved_default(&mut self, role: AgentRole, id: String) {
        *self.role_mut(role) = RoleAssignment {
            project_default: Some(id),
            session_override: None,
        };
    }

    fn validate(&self, id: &str) -> Result<(), String> {
        self.registry
            .get(id)
            .map(|_| ())
            .ok_or_else(|| format!("Unknown or invalid profile {id:?}"))
    }
}

#[cfg(test)]
#[path = "tests/assignment_tests.rs"]
mod tests;
