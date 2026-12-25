use crate::input::Edit;
use crate::{input::Input, session::AgentSession};
use serde::Deserialize;

#[derive(Debug, PartialEq)]
pub enum Action {
    Edit(Edit),
    PromptSubmitted,
    ManualReview,
    ManualRevision,
    CancelOrQuit,
    Quit,
}

pub struct App {
    pub coder: AgentSession,
    pub reviewer: AgentSession,
    pub input: Input,
    pub previous_input: Option<String>,
    pub latest_review: Option<String>,
    pub revision_count: u8,
    pub baseline_git_commit: Option<String>,
    pub workflow_status: WorkflowStatus,
}

impl App {
    pub fn new() -> Self {
        Self {
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            input: Input::default(),
            previous_input: None,
            latest_review: None,
            revision_count: 0,
            baseline_git_commit: None,
            workflow_status: WorkflowStatus::Idle,
        }
    }
}

pub enum WorkflowStatus {
    Idle,
    Running,
    Revising,
    Passed,
    ChangesStillRequested,
    NeedsManualAttention,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ReviewJson {
    pub verdict: String,
    pub findings: String,
}
