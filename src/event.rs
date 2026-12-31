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
    Cancelled,
    UnconfirmedStop(String),
    TokensUsed(TokenUsage),
    ProcessSampled(ProcessUsage),
}

#[derive(Debug, Clone)]
pub enum AgentCommand {
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AgentRequest {
    pub role: AgentRole,
    pub prompt: String,
    pub thread_id: Option<String>,
}
