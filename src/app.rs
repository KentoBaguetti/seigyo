use crate::{
    event::{AgentRequest, AgentRole},
    input::{Edit, Input},
    session::{AgentSession, AgentState},
    workflow::Workflow,
};

#[derive(Debug)]
pub enum Action {
    Edit(Edit),
    PromptSubmitted,
    BaselineCaptured(Option<String>),
    ManualReview,
    ManualRevision,
    CancelOrQuit,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    CaptureBaseline,
    StartAgent(AgentRequest),
    CancelAgent,
}

pub struct App {
    pub coder: AgentSession,
    pub reviewer: AgentSession,
    pub input: Input,
    pub workflow: Workflow,
    pub should_quit: bool,
}

impl App {
    pub fn new() -> Self {
        Self {
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            input: Input::default(),
            workflow: Workflow::default(),
            should_quit: false,
        }
    }

    pub fn update(&mut self, action: Action) -> Option<Effect> {
        let busy = self.coder.is_running()
            || self.reviewer.is_running()
            || self.workflow.awaiting_baseline;
        match action {
            Action::Edit(edit) => self.input.update(edit),
            Action::CancelOrQuit if busy => return Some(Effect::CancelAgent),
            Action::CancelOrQuit | Action::Quit => self.should_quit = true,
            Action::BaselineCaptured(commit) => {
                let prompt = self.workflow.baseline_captured(commit)?;
                return Some(Effect::StartAgent(self.prepare(AgentRole::Coder, prompt)));
            }
            Action::PromptSubmitted if !busy && self.workflow.submit(&mut self.input) => {
                self.coder.reset_tokens();
                self.reviewer.reset_tokens();
                return Some(Effect::CaptureBaseline);
            }
            Action::ManualReview if !busy => {
                let prompt = "Review the latest git diff".into();
                return Some(Effect::StartAgent(
                    self.prepare(AgentRole::Reviewer, prompt),
                ));
            }
            Action::ManualRevision if !busy && self.coder.thread_id.is_some() => {
                let prompt = self.workflow.manual_revision()?;
                return Some(Effect::StartAgent(self.prepare(AgentRole::Coder, prompt)));
            }
            Action::PromptSubmitted | Action::ManualReview | Action::ManualRevision => {}
        }
        None
    }

    pub fn prepare(&mut self, role: AgentRole, prompt: String) -> AgentRequest {
        let session = match role {
            AgentRole::Coder => &mut self.coder,
            AgentRole::Reviewer => &mut self.reviewer,
        };
        session.state = AgentState::Running;
        AgentRequest {
            role,
            prompt,
            thread_id: session.thread_id.clone(),
        }
    }
}

#[cfg(test)]
#[path = "tests/app_tests.rs"]
mod tests;
