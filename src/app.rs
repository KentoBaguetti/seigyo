use crate::{
    event::{AgentEvent, AgentRequest, AgentRole},
    input::{Edit, Input},
    session::{AgentSession, AgentState},
    workflow::Workflow,
};

#[derive(Debug)]
pub enum Action {
    Edit(Edit),
    Agent(AgentRole, AgentEvent),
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
        let (role, prompt) = match action {
            Action::Edit(edit) => {
                self.input.update(edit);
                return None;
            }
            Action::CancelOrQuit if busy => return Some(Effect::CancelAgent),
            Action::CancelOrQuit | Action::Quit => {
                self.should_quit = true;
                return None;
            }
            Action::Agent(role, event) => self.agent_event(role, event)?,
            Action::BaselineCaptured(commit) => {
                (AgentRole::Coder, self.workflow.baseline_captured(commit)?)
            }
            Action::PromptSubmitted | Action::ManualReview | Action::ManualRevision if busy => {
                return None;
            }
            Action::PromptSubmitted => {
                if !self.workflow.submit(&mut self.input) {
                    return None;
                }
                self.coder.reset_tokens();
                self.reviewer.reset_tokens();
                return Some(Effect::CaptureBaseline);
            }
            Action::ManualReview => (AgentRole::Reviewer, self.workflow.manual_review()),
            Action::ManualRevision => (
                AgentRole::Coder,
                self.workflow.manual_revision(&self.coder)?,
            ),
        };
        Some(Effect::StartAgent(self.prepare(role, prompt)))
    }

    fn agent_event(&mut self, role: AgentRole, event: AgentEvent) -> Option<(AgentRole, String)> {
        match event {
            AgentEvent::ReviewReady(message) if role == AgentRole::Reviewer => {
                self.workflow.save_review(message);
                return None;
            }
            AgentEvent::Failed(_) => self.workflow.failed(),
            AgentEvent::Cancelled => self.workflow.cancelled(role),
            _ => {}
        }
        let completed = matches!(event, AgentEvent::Completed);
        self.session(role).handle_event(event);
        if !completed {
            return None;
        }
        match role {
            AgentRole::Coder => match self.workflow.automatic_review() {
                Ok(prompt) => Some((AgentRole::Reviewer, prompt?)),
                Err(reason) => {
                    self.reviewer
                        .handle_event(AgentEvent::Activity(reason.into()));
                    None
                }
            },
            AgentRole::Reviewer => {
                let prompt = self.workflow.reviewer_completed(&self.coder)?;
                Some((AgentRole::Coder, prompt))
            }
        }
    }

    fn session(&mut self, role: AgentRole) -> &mut AgentSession {
        match role {
            AgentRole::Coder => &mut self.coder,
            AgentRole::Reviewer => &mut self.reviewer,
        }
    }

    fn prepare(&mut self, role: AgentRole, prompt: String) -> AgentRequest {
        let session = self.session(role);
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
