use crate::{
    event::AgentEvent,
    usage::{ProcessUsage, TokenUsage},
};
/// Current state of the agent
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct AgentSession {
    pub state: AgentState,
    pub thread_id: Option<String>,
    pub activity: String,
    pub logs: Vec<String>,
    pub tokens: TokenUsage,
    pub process: Option<ProcessUsage>,
}

impl AgentSession {
    pub fn new() -> Self {
        Self {
            state: AgentState::Idle,
            thread_id: None,
            activity: "Waiting for agent...".to_string(),
            logs: Vec::new(),
            tokens: TokenUsage::default(),
            process: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.state == AgentState::Running
    }

    pub fn reset_tokens(&mut self) {
        self.tokens = TokenUsage::default();
    }

    pub fn handle_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Started => {
                self.state = AgentState::Running;
                self.activity = "Codex started".to_string();
                self.logs.push("Agent started".to_string());
            }

            AgentEvent::Activity(msg) => {
                self.activity = msg.clone();
                self.logs.push(msg);
            }

            AgentEvent::Completed => {
                self.state = AgentState::Completed;
                self.process = None;
                self.activity = "Agent completed".to_string();
                self.logs.push("Agent completed".to_string());
            }

            AgentEvent::Failed(err) => {
                self.state = AgentState::Failed;
                self.process = None;
                self.activity = err.clone();
                self.logs.push(format!("ERROR: {err}"));
            }

            AgentEvent::ThreadStarted(id) => {
                self.state = AgentState::Running;
                self.thread_id = Some(id);
            }

            AgentEvent::Cancelled => {
                self.state = AgentState::Cancelled;
                self.process = None;
                self.logs
                    .push("Agent has been cancelled by user".to_string());
            }

            AgentEvent::ReviewReady(_) => {}

            AgentEvent::TokensUsed(usage) => {
                self.tokens += usage;
            }

            AgentEvent::ProcessSampled(usage) => {
                self.process = Some(usage);
            }
        }
        // keep track of the latest 100 logs
        if self.logs.len() > 100 {
            self.logs.remove(0);
        }
    }
}

#[cfg(test)]
#[path = "tests/session_tests.rs"]
mod tests;
