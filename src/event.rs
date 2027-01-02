use crate::usage::{ProcessUsage, TokenUsage};
pub use seigyo::assignments::AgentRole;

#[derive(Debug, Clone)]
pub enum AgentEvent {
    Started,
    Activity(String),
    Raw(String),
    Completed,
    Failed(String),
    ThreadStarted(String),
    ReviewReady(String),
    PlannerReply(String),
    Cancelled,
    UnconfirmedStop(String),
    /// A later cleanup pass confirmed that an unconfirmed Planner process group is gone.
    StopConfirmed,
    TokensUsed(TokenUsage),
    ProcessSampled(ProcessUsage),
}

#[derive(Debug, Clone)]
pub enum AgentCommand {
    Cancel,
}

/// A Codex process role. Profiles and queued tasks use only the two `AgentRole` workers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessRole {
    Worker(AgentRole),
    Planner,
}

impl From<AgentRole> for ProcessRole {
    fn from(role: AgentRole) -> Self {
        Self::Worker(role)
    }
}

/// A complete Planner turn. Each turn replays the conversation because Codex does not store it.
#[derive(Debug, PartialEq, Eq)]
pub struct PlannerRequest {
    pub prompt: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AgentRequest {
    pub role: AgentRole,
    pub prompt: String,
    pub thread_id: Option<String>,
}
