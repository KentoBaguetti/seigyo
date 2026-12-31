use seigyo::{
    assignments::{AgentRole, Assignments},
    profiles::{Profile, Registry},
};
use std::{collections::BTreeMap, error::Error, fmt, sync::Arc};

pub type Choices = BTreeMap<String, Option<String>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingProfile {
    pub role: AgentRole,
    pub id: String,
}

impl fmt::Display for MissingProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = match self.role {
            AgentRole::Coder => "Coder",
            AgentRole::Reviewer => "Reviewer",
        };
        write!(f, "Missing {role} profile {:?}", self.id)
    }
}

impl Error for MissingProfile {}

#[derive(Debug, PartialEq, Eq)]
pub struct LaunchProfile {
    pub id: String,
    pub instructions: String,
    pub skills: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct TaskProfiles {
    coder: Arc<LaunchProfile>,
    reviewer: Arc<LaunchProfile>,
}

impl TaskProfiles {
    pub fn capture(assignments: &Assignments, choices: &Choices) -> Self {
        Self {
            coder: capture_profile(assignments.selected(AgentRole::Coder).0, choices),
            reviewer: capture_profile(assignments.selected(AgentRole::Reviewer).0, choices),
        }
    }

    pub fn capture_ids(
        registry: &Registry,
        coder_id: &str,
        reviewer_id: &str,
        choices: &Choices,
    ) -> Result<Self, MissingProfile> {
        let coder = registry.get(coder_id).ok_or_else(|| MissingProfile {
            role: AgentRole::Coder,
            id: coder_id.to_owned(),
        })?;
        let reviewer = registry.get(reviewer_id).ok_or_else(|| MissingProfile {
            role: AgentRole::Reviewer,
            id: reviewer_id.to_owned(),
        })?;
        Ok(Self {
            coder: capture_profile(coder, choices),
            reviewer: capture_profile(reviewer, choices),
        })
    }

    pub fn id(&self, role: AgentRole) -> &str {
        match role {
            AgentRole::Coder => &self.coder.id,
            AgentRole::Reviewer => &self.reviewer.id,
        }
    }

    pub fn get(&self, role: AgentRole) -> Arc<LaunchProfile> {
        match role {
            AgentRole::Coder => self.coder.clone(),
            AgentRole::Reviewer => self.reviewer.clone(),
        }
    }
}

fn capture_profile(profile: &Profile, choices: &Choices) -> Arc<LaunchProfile> {
    Arc::new(LaunchProfile {
        id: profile.id.clone(),
        instructions: profile.instructions.clone(),
        skills: profile
            .skills
            .iter()
            .filter_map(|name| {
                let path = choices.get(name)?.as_ref()?;
                Some((name.clone(), path.clone()))
            })
            .collect(),
    })
}
