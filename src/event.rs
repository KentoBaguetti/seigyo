use serde::Deserialize;
use std::time::{Duration, Instant};

#[derive(Default, Debug, Clone)]
pub struct Timer {
    started: Option<Instant>,
    elapsed: Duration,
}

impl Timer {
    pub fn start(&mut self) {
        self.started.get_or_insert_with(Instant::now);
    }
    pub fn stop(&mut self) {
        if let Some(start) = self.started.take() {
            self.elapsed += start.elapsed();
        }
    }
    pub fn elapsed(&self) -> Duration {
        self.elapsed + self.started.map_or(Duration::ZERO, |start| start.elapsed())
    }
    pub fn label(&self) -> String {
        let secs = self.elapsed().as_secs();
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

use crate::usage::{ProcessUsage, TokenUsage};

/// Event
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
    TokensUsed(TokenUsage),
    ProcessSampled(ProcessUsage),
}

/// Current state of the agent
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Coder,
    Reviewer,
}

#[derive(Debug, Clone)]
pub struct AgentSession {
    pub state: AgentState,
    pub thread_id: Option<String>,
    pub activity: String,
    pub timer: Timer,
    pub raw: Vec<String>,
    pub logs: Vec<String>,
    pub tokens: TokenUsage,
    pub process: Option<ProcessUsage>,
}

impl AgentSession {
    pub fn new() -> Self {
        Self {
            state: AgentState::Idle,
            thread_id: None,
            activity: "Waiting for a task".to_string(),
            timer: Timer::default(),
            raw: vec![],
            logs: Vec::new(),
            tokens: TokenUsage::default(),
            process: None,
        }
    }

    pub fn reset_request(&mut self) {
        self.state = AgentState::Idle;
        self.timer = Timer::default();
        self.tokens = TokenUsage::default();
        self.activity = "Waiting for coder".into();
        self.log("── New request ──");
    }

    pub fn log(&mut self, text: &str) {
        self.logs.push(format!("{}  {text}", self.timer.label()));
        if self.logs.len() > 100 {
            self.logs.remove(0);
        }
    }

    pub fn handle_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Started => {
                self.state = AgentState::Running;
                self.activity = "Codex started".to_string();
                self.logs.push("Agent started".to_string());
            }

            AgentEvent::Raw(mut line) => {
                if line.len() > 16384 {
                    line.truncate(line.floor_char_boundary(16384));
                    line.push_str("…");
                }
                self.raw.push(line);
                if self.raw.len() > 100 {
                    self.raw.remove(0);
                }
            }
            AgentEvent::Activity(msg) => {
                self.activity = msg.clone();
                self.log(&msg);
            }

            AgentEvent::Completed => {
                self.state = AgentState::Completed;
                self.process = None;
                if self.activity == "Codex started" {
                    self.activity = "Finished without a summary".into();
                }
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
                self.activity = "Stopped by user".into();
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
        if self.state != AgentState::Running {
            self.timer.stop();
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
    pub latest_review: Option<ReviewJson>,
    pub notice: Option<String>,
    pub timer: Timer,
    pub session_tokens: TokenUsage,
    pub revision_count: u8,
    pub baseline_git_commit: Option<String>,
    pub workflow_status: WorkflowStatus,
}

impl App {
    pub fn new() -> Self {
        Self {
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            input: "".to_string(),
            previous_input: None,
            latest_review: None,
            notice: None,
            timer: Timer::default(),
            session_tokens: TokenUsage::default(),
            revision_count: 0,
            baseline_git_commit: None,
            workflow_status: WorkflowStatus::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowStatus {
    Idle,
    Running,
    Revising,
    Passed,
    ChangesStillRequested,
    Cancelled,
    NeedsManualAttention,
}

#[derive(Debug, Clone)]
pub enum AgentCommand {
    Cancel,
}

// ========================= JSON structs =========================
#[derive(Deserialize, Debug, Clone)]
pub struct ReviewJson {
    pub verdict: String,
    pub findings: String,
}

#[cfg(test)]
#[path = "tests/event_tests.rs"]
mod tests;
