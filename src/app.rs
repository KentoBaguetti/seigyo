use crate::launch::{Choices, LaunchProfile, TaskProfiles};
use seigyo::{
    assignments::Assignments,
    profiles::{PreparedSave, SavedProfile},
    settings::ProjectSettings,
};
use std::sync::Arc;

use crate::{
    event::{AgentEvent, AgentRequest, AgentRole},
    input::{Edit, Input},
    session::{AgentSession, LogEntry, Timer},
    usage::TokenUsage,
    workflow::{ReviewScope, Workflow},
};

#[derive(Debug)]
pub enum Action {
    Skills(crate::skills::Action),
    Profile(AgentRole, crate::picker::Assignment),
    ProjectDefaultSaved(AgentRole, String, std::io::Result<()>),
    SaveProfile(Box<PreparedSave>),
    ProfileSaved(std::io::Result<SavedProfile>),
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
    Skills(crate::skills::Job),
    CaptureBaseline,
    SaveProjectDefault(ProjectSettings, AgentRole, String),
    SaveProfile(Box<PreparedSave>),
    StartAgent {
        request: AgentRequest,
        profile: Arc<LaunchProfile>,
    },
    CancelAgent,
}

pub struct App {
    pub assignments: Assignments,
    pub project_settings: Option<ProjectSettings>,
    pub profile_message: String,
    pub profile_save: Option<Result<String, String>>,
    profiles: TaskProfiles,
    pub skills: crate::skills::Setup,
    pub coder: AgentSession,
    pub reviewer: AgentSession,
    pub input: Input,
    pub workflow: Workflow,
    pub session_tokens: TokenUsage,
    pub timer: Timer,
    pub should_quit: bool,
}

impl App {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_assignments(Assignments::default())
    }

    pub fn with_assignments(assignments: Assignments) -> Self {
        let mut app = Self {
            profiles: TaskProfiles::capture(&assignments, &Choices::new()),
            skills: Default::default(),
            assignments,
            project_settings: None,
            profile_message: String::new(),
            profile_save: None,
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            input: Input::default(),
            workflow: Workflow::default(),
            session_tokens: TokenUsage::default(),
            timer: Timer::default(),
            should_quit: false,
        };
        for diagnostic in app.assignments.registry().diagnostics() {
            app.coder.log(&format!("! Profile: {diagnostic}"));
        }
        for role in [AgentRole::Coder, AgentRole::Reviewer] {
            if let Some(id) = app.missing_default(role) {
                let fallback = &app.assignments.selected(role).0.id;
                let warning = format!("! Saved profile {id:?} is unavailable. Using {fallback}.");
                app.session(role).log(&warning);
            }
        }
        app
    }

    pub fn missing_default(&self, role: AgentRole) -> Option<&str> {
        self.assignments
            .role(role)
            .project_default()
            .filter(|id| self.assignments.registry().get(id).is_none())
    }

    pub fn busy(&self) -> bool {
        self.coder.is_running() || self.reviewer.is_running() || self.workflow.awaiting_baseline
    }
    pub fn can_revise(&self) -> bool {
        !self.busy() && self.coder.thread_id.is_some() && self.workflow.has_findings()
    }
    pub fn agent(&self, role: AgentRole) -> &AgentSession {
        match role {
            AgentRole::Coder => &self.coder,
            AgentRole::Reviewer => &self.reviewer,
        }
    }
    pub fn task_profile_id(&self, role: AgentRole) -> Option<&str> {
        if self.workflow.request.is_some() {
            return Some(self.profiles.id(role));
        }
        // A standalone F2 review has no request. Its Reviewer keeps the captured profile.
        let agent = self.agent(role);
        agent.is_running().then(|| agent.profile_id()).flatten()
    }

    fn assign_profile(
        &mut self,
        role: AgentRole,
        action: crate::picker::Assignment,
    ) -> Option<Effect> {
        use crate::picker::Assignment::*;
        self.profile_message = match action {
            Use(id) => match self.assignments.use_for_session(role, &id) {
                Ok(()) => "Session choice set.".into(),
                Err(error) => error,
            },
            Clear => {
                self.assignments.clear_override(role);
                "Session choice cleared.".into()
            }
            Save(id) => match &self.project_settings {
                Some(settings) if self.assignments.registry().get(&id).is_some() => {
                    return Some(Effect::SaveProjectDefault(settings.clone(), role, id));
                }
                Some(_) => format!("Unknown or invalid profile {id:?}"),
                None => "Cannot save: project settings unavailable.".into(),
            },
        };
        None
    }

    pub fn update(&mut self, action: Action) -> Option<Effect> {
        let busy = self.busy();
        let (role, prompt) = match action {
            Action::Skills(_) if busy => return None,
            Action::Skills(crate::skills::Action::Check) => {
                return self.skills.check(&self.assignments).map(Effect::Skills);
            }
            Action::Skills(input) => {
                return self
                    .skills
                    .update(input, &self.assignments)
                    .map(Effect::Skills);
            }
            _ if self.skills.open() => return None,
            Action::Profile(role, choice) => {
                return self.assign_profile(role, choice);
            }
            Action::ProjectDefaultSaved(role, id, result) => {
                self.profile_message = match result {
                    Ok(()) => {
                        self.assignments.apply_saved_default(role, id);
                        "Project default saved.".into()
                    }
                    Err(error) => save_error(error),
                };
                return None;
            }
            Action::SaveProfile(save) => {
                self.profile_save = None;
                return Some(Effect::SaveProfile(save));
            }
            Action::ProfileSaved(result) => {
                self.profile_save = Some(match result {
                    Ok(saved) => {
                        self.profile_message = "Profile saved.".into();
                        Ok(self.assignments.registry_mut().apply_save(saved))
                    }
                    Err(error) => Err(save_error(error)),
                });
                return None;
            }
            Action::Edit(edit) => {
                self.input.update(edit);
                return None;
            }
            Action::CancelOrQuit if busy => return Some(Effect::CancelAgent),
            Action::CancelOrQuit | Action::Quit => {
                self.should_quit = true;
                return None;
            }
            Action::Agent(role, event) => {
                let next = self.agent_event(role, event);
                if next.is_none() && !self.busy() {
                    self.timer.stop();
                }
                next?
            }
            Action::BaselineCaptured(commit) => {
                (AgentRole::Coder, self.workflow.baseline_captured(commit)?)
            }
            Action::PromptSubmitted | Action::ManualReview | Action::ManualRevision if busy => {
                return None;
            }
            Action::PromptSubmitted => {
                if !self.input.text().trim().is_empty()
                    && let Some(job) = self.skills.check(&self.assignments)
                {
                    return Some(Effect::Skills(job));
                }
                if !self.workflow.submit(&mut self.input) {
                    return None;
                }
                self.profiles = TaskProfiles::capture(&self.assignments, &self.skills.choices);
                self.coder
                    .select_profile(self.profiles.get(AgentRole::Coder));
                self.reviewer
                    .select_profile(self.profiles.get(AgentRole::Reviewer));
                self.timer = Timer::default();
                self.coder.reset_request();
                self.reviewer.reset_request();
                return Some(Effect::CaptureBaseline);
            }
            Action::ManualReview => {
                if self.workflow.request.is_none() {
                    if let Some(job) = self.skills.check(&self.assignments) {
                        return Some(Effect::Skills(job));
                    }
                    self.profiles = TaskProfiles::capture(&self.assignments, &self.skills.choices);
                    self.reviewer
                        .select_profile(self.profiles.get(AgentRole::Reviewer));
                }
                (
                    AgentRole::Reviewer,
                    self.workflow.manual_review(&self.coder),
                )
            }
            Action::ManualRevision => (
                AgentRole::Coder,
                self.workflow.manual_revision(&self.coder)?,
            ),
        };
        Some(Effect::StartAgent {
            request: self.prepare(role, prompt),
            profile: self.profiles.get(role),
        })
    }

    fn agent_event(&mut self, role: AgentRole, event: AgentEvent) -> Option<(AgentRole, String)> {
        match event {
            AgentEvent::ReviewReady(message) if role == AgentRole::Reviewer => {
                self.workflow.save_review(message);
                return None;
            }
            AgentEvent::Failed(ref err) => self.workflow.failed(err.clone()),
            AgentEvent::TokensUsed(usage) => self.session_tokens += usage,
            AgentEvent::Cancelled => self.workflow.cancelled(),
            _ => {}
        }
        let completed = matches!(event, AgentEvent::Completed);
        self.session(role).handle_event(event);
        if !completed {
            return None;
        }
        match role {
            AgentRole::Coder => match self.workflow.automatic_review() {
                Ok(prompt) => {
                    let prompt = prompt?;
                    self.coder.log("→ Sent to reviewer");
                    Some((AgentRole::Reviewer, prompt))
                }
                Err(reason) => {
                    self.workflow.notice = Some(reason.into());
                    self.reviewer
                        .handle_event(AgentEvent::Activity(reason.into()));
                    None
                }
            },
            AgentRole::Reviewer => {
                let (record, prompt) = self
                    .workflow
                    .reviewer_completed(&self.coder, self.timer.label());
                self.reviewer.activity = match &record.result {
                    Ok(review) if review.verdict == "PASS" => {
                        if record.scope == ReviewScope::Diff {
                            "Diff passed"
                        } else {
                            "Review passed"
                        }
                    }
                    Ok(_) => "Changes requested",
                    Err(_) => "No valid verdict",
                }
                .into();
                self.reviewer.append_log(LogEntry::Review(record));
                let prompt = prompt?;
                self.reviewer.log("↩ Returned to coder");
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
        self.timer.start();
        let session = self.session(role);
        session.begin_turn();
        AgentRequest {
            role,
            prompt,
            thread_id: session.thread_id.clone(),
        }
    }
}

fn save_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        "Save busy. Try again.".into()
    } else {
        format!("Cannot save: {error}")
    }
}

#[cfg(test)]
#[path = "tests/app_tests.rs"]
mod tests;
