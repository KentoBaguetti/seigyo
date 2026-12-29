use seigyo::assignments::{AgentRole, Assignments};
use std::{collections::BTreeMap, sync::Arc};

pub type Choices = BTreeMap<String, Option<String>>;

#[derive(Debug, PartialEq, Eq)]
pub struct LaunchProfile {
    pub id: String,
    pub instructions: String,
    pub skills: Vec<(String, String)>,
}

pub struct TaskProfiles {
    coder: Arc<LaunchProfile>,
    reviewer: Arc<LaunchProfile>,
}

impl TaskProfiles {
    pub fn capture(assignments: &Assignments, choices: &Choices) -> Self {
        let capture = |role| {
            let profile = assignments.selected(role).0;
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
        };
        Self {
            coder: capture(AgentRole::Coder),
            reviewer: capture(AgentRole::Reviewer),
        }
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
