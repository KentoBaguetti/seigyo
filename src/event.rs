use serde::Deserialize;

use crate::usage::{ProcessUsage, TokenUsage};

/// Event
#[derive(Debug, Clone)]
pub enum AgentEvent {
    Started,
    Activity(String),
    Completed,
    Failed(String),
    ThreadStarted(String),
    ReviewReady(String),
    Cancelled,
    TokensUsed(TokenUsage),
    ProcessSampled(ProcessUsage)
}

/// Current state of the agent
#[derive(Debug, Clone)]
pub enum AgentState {
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled
}

#[derive(Debug, Clone, Copy)]
pub enum AgentRole {
    Coder,
    Reviewer,
}

#[derive(Debug, Clone)]
pub struct AgentSession {
    pub state: AgentState,
    pub thread_id: Option<String>,
    pub activity: String,
    pub logs: Vec<String>,
    pub tokens: TokenUsage,
    pub process: Option<ProcessUsage>
}

impl AgentSession {
    pub fn new() -> Self {
        Self {
            state: AgentState::Idle,
            thread_id: None,
            activity: "Waiting for agent...".to_string(),
            logs: Vec::new(),
            tokens: TokenUsage::default(),
            process: None
        }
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
                self.logs.push("Agent has been cancelled by user".to_string());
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

pub struct App {
    pub coder: AgentSession,
    pub reviewer: AgentSession,
    pub input: String,
    pub previous_input: Option<String>,
    pub latest_review: Option<String>,
    pub revision_count: u8,
    pub baseline_git_commit: Option<String>,
    pub workflow_status: WorkflowStatus
}

impl App {
    pub fn new() -> Self {
        Self {
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            input: "".to_string(),
            previous_input: None,
            latest_review: None,
            revision_count: 0,
            baseline_git_commit: None,
            workflow_status: WorkflowStatus::Idle
        }
    }
}

pub enum WorkflowStatus {
    Idle,
    Running,
    Revising,
    Passed,
    ChangesStillRequested,
    NeedsManualAttention
}

#[derive(Debug, Clone)]
pub enum AgentCommand {
    Cancel
}

// ========================= JSON structs =========================
#[derive(Deserialize, Debug, Clone)]
pub struct ReviewJson {
    pub verdict: String,
    pub findings: String
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_accumulates_tokens_and_drops_process_when_done() {
        let mut session = AgentSession::new();
        session.handle_event(AgentEvent::Started);
        session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 1000, cached_input: 600, output: 200 }));
        session.handle_event(AgentEvent::ProcessSampled(ProcessUsage { cpu_percent: 12.5, rss_kib: 4096 }));
        session.handle_event(AgentEvent::TokensUsed(TokenUsage { input: 500, cached_input: 100, output: 50 }));

        assert_eq!(session.tokens, TokenUsage { input: 1500, cached_input: 700, output: 250 });
        assert_eq!(session.process, Some(ProcessUsage { cpu_percent: 12.5, rss_kib: 4096 }));
        assert_eq!(session.activity, "Codex started");
        assert_eq!(session.logs, vec!["Agent started".to_string()]);

        session.handle_event(AgentEvent::Completed);

        assert_eq!(session.process, None);
        assert_eq!(session.tokens, TokenUsage { input: 1500, cached_input: 700, output: 250 });
    }
}
