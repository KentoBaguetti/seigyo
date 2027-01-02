use crate::launch::{Choices, LaunchProfile, TaskProfiles};
use seigyo::{
    assignments::Assignments,
    profiles::{PreparedSave, SavedProfile},
    queue::{QueueMode, TaskId, TaskQueue, TaskSpec, TaskStatus},
    queue_store::{ActiveRun, OWNERSHIP_LOST_MESSAGE, QueueStoreError, RunOutcome},
    settings::ProjectSettings,
};
use std::sync::Arc;

use crate::{
    event::{AgentEvent, AgentRequest, AgentRole, PlannerRequest},
    input::{Edit, Input},
    planner::PlannerSession,
    session::{AgentSession, AgentState, LogEntry, Timer},
    usage::TokenUsage,
    workflow::{ReviewScope, Workflow, WorkflowStatus},
};

pub const PLANNER_BUSY_NOTICE: &str = "Planner is still working. Your text is kept.";
pub const PLANNER_CLEANUP_NOTICE: &str = "Waiting for old Planner processes to stop.";
pub const PLANNER_TOO_LONG_NOTICE: &str = "Message and draft are too long. Your text is kept.";
const DRAFT_NOT_QUEUED: &str = "Draft not queued: ";

/// A full reason, and a short form that fits the smallest terminal.
type Reason = (&'static str, &'static str);
const RESULT_UNSAVED: Reason = (
    "Save the completed task result first. Press F8 then S.",
    "Save result: F8, then S.",
);
const QUEUE_READ_ONLY: Reason = (
    "Queue is read-only. Press F8 then t to take ownership.",
    "Read-only: F8, then t.",
);
const PLANNER_WORKING: Reason = (
    "the Planner is working. Press Ctrl+E again after it replies.",
    "Busy. Ctrl+E after reply.",
);
const NEW_IDEA_PENDING: Reason = (
    "a new idea will replace it when old processes stop.",
    "New idea pending. Wait.",
);
const NO_DRAFT: Reason = (
    "describe an idea to the Planner first.",
    "No draft. Ask Planner.",
);
const SETUP_CANCELLED: Reason = (
    "skill setup was cancelled. Press Ctrl+E to try again.",
    "Not queued: setup closed.",
);
const SAVE_FAILED: &str = "Not saved. F8 for details.";

/// The process that Ctrl+C stops first. The other one is the fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelTarget {
    Planner,
    Worker,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    #[default]
    Planner,
    DirectQueue,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QueueOwnershipState {
    #[default]
    MemoryOnly,
    Unclaimed,
    ReadOnly {
        active_run: Option<ActiveRun>,
        recovery_required: bool,
    },
    Owned {
        active_run: Option<ActiveRun>,
    },
}

impl QueueOwnershipState {
    pub fn can_mutate(&self) -> bool {
        matches!(
            self,
            Self::MemoryOnly | Self::Unclaimed | Self::Owned { .. }
        )
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly { .. })
    }

    pub fn recovery_run(&self) -> Option<&ActiveRun> {
        match self {
            Self::ReadOnly {
                active_run: Some(run),
                recovery_required: true,
            } => Some(run),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::MemoryOnly | Self::Owned { .. } => "Owned",
            Self::Unclaimed => "Ready",
            Self::ReadOnly {
                recovery_required: true,
                ..
            } => "Recovery needed",
            Self::ReadOnly { .. } => "Read-only",
        }
    }
}

#[derive(Debug)]
pub enum QueueAction {
    ToggleMode,
    TakeOwnership,
    RecoverRun(ActiveRun),
    RetryCompletion,
    EditTask {
        id: TaskId,
        spec: TaskSpec,
        coder_profile: String,
        reviewer_profile: String,
    },
    SetProfile {
        id: TaskId,
        role: AgentRole,
        profile_id: String,
    },
    MoveUp(TaskId),
    MoveDown(TaskId),
    Retry(TaskId),
    Skip(TaskId),
    Delete(TaskId),
    ClearCompleted,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueEffect {
    TakeOwnership,
    ClaimAndSave(TaskQueue),
    Save(TaskQueue),
    SaveRunning(TaskQueue),
    FinishRun(ActiveRun, RunOutcome),
    RecoverRun(ActiveRun),
}

#[derive(Debug)]
pub enum QueueResult {
    OwnershipTaken(Result<TaskQueue, QueueStoreError>),
    ClaimedAndSaved(Result<(), QueueStoreError>),
    Saved(Result<(), QueueStoreError>),
    RunSaved(Result<ActiveRun, QueueStoreError>),
    RunFinished(Result<TaskQueue, QueueStoreError>),
    RunRecovered(Result<TaskQueue, QueueStoreError>),
}

#[derive(Debug)]
pub enum Action {
    Skills(crate::skills::Action),
    Profile(AgentRole, crate::picker::Assignment),
    ProjectDefaultSaved(AgentRole, String, std::io::Result<()>),
    SaveProfile(Box<PreparedSave>),
    ProfileSaved(std::io::Result<SavedProfile>),
    Queue(QueueAction),
    QueueResult(QueueResult),
    ResumeQueue,
    TogglePromptMode,
    Edit(Edit),
    PlannerEdit(Edit),
    Agent(AgentRole, AgentEvent),
    Planner(AgentEvent),
    PlannerSubmitted,
    EnqueueDraft,
    DraftProfile(AgentRole, String),
    NewIdea,
    PromptSubmitted,
    BaselineCaptured(Option<String>),
    ManualReview,
    ManualRevision,
    CancelOrQuit(CancelTarget),
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Skills(crate::skills::Job),
    CaptureBaseline,
    SaveProjectDefault(ProjectSettings, AgentRole, String),
    SaveProfile(Box<PreparedSave>),
    Queue(QueueEffect),
    StartAgent {
        request: AgentRequest,
        profile: Arc<LaunchProfile>,
    },
    CancelAgent,
    StartPlanner(PlannerRequest),
    CancelPlanner,
}

impl Effect {
    /// Returns true if the effect starts a process or records that a task starts.
    pub fn starts_work(&self) -> bool {
        match self {
            Self::Skills(job) => *job != crate::skills::Job::Cancel,
            Self::StartAgent { .. }
            | Self::StartPlanner(_)
            | Self::Queue(QueueEffect::SaveRunning(_)) => true,
            Self::CaptureBaseline
            | Self::SaveProjectDefault(..)
            | Self::SaveProfile(_)
            | Self::Queue(_)
            | Self::CancelAgent
            | Self::CancelPlanner => false,
        }
    }
}

enum PendingQueueAction {
    Dequeue(TaskId),
    EnqueueDraft,
}

/// The source of a new task. It changes only after the queue saves the task.
enum PendingEnqueue {
    Direct(String),
    Draft,
}

enum PendingManualAction {
    TaskReview,
    Revision,
}

enum PendingLaunch {
    Queued {
        task_id: TaskId,
        profiles: TaskProfiles,
        request: String,
    },
    Manual {
        action: PendingManualAction,
    },
}

pub struct App {
    pub assignments: Assignments,
    pub project_settings: Option<ProjectSettings>,
    pub profile_message: String,
    pub profile_save: Option<Result<String, String>>,
    profiles: TaskProfiles,
    pub skills: crate::skills::Setup,
    pub queue: TaskQueue,
    pub queue_ownership: QueueOwnershipState,
    pub queue_message: Option<String>,
    pub queue_edit_result: Option<Result<(), String>>,
    pub prompt_mode: PromptMode,
    pub prompt_notice: Option<String>,
    pub pending_run_completion: Option<(ActiveRun, RunOutcome)>,
    active_queue_task: Option<TaskId>,
    pending_queue_action: Option<PendingQueueAction>,
    pending_save_rollback: Option<TaskQueue>,
    pending_enqueue: Option<PendingEnqueue>,
    pending_edit_save: bool,
    pending_launch: Option<PendingLaunch>,
    dequeue_after_save: bool,
    verified_dequeue_task: Option<TaskId>,
    worker_stop_unconfirmed: bool,
    pub coder: AgentSession,
    pub reviewer: AgentSession,
    pub planner: PlannerSession,
    /// The Direct Queue text. The Planner has its own, so neither can submit the other's text.
    pub input: Input,
    pub planner_input: Input,
    pub workflow: Workflow,
    pub session_tokens: TokenUsage,
    pub timer: Timer,
    pub should_quit: bool,
}

impl App {
    #[cfg(test)]
    pub fn new() -> Self {
        let mut app = Self::with_assignments(Assignments::default());
        app.queue.resume();
        app.prompt_mode = PromptMode::DirectQueue;
        app
    }

    pub fn with_assignments(assignments: Assignments) -> Self {
        Self::with_queue(
            assignments,
            TaskQueue::new(),
            QueueOwnershipState::MemoryOnly,
        )
    }

    pub fn with_queue(
        assignments: Assignments,
        queue: TaskQueue,
        queue_ownership: QueueOwnershipState,
    ) -> Self {
        let mut app = Self {
            profiles: TaskProfiles::capture(&assignments, &Choices::new()),
            skills: Default::default(),
            assignments,
            project_settings: None,
            profile_message: String::new(),
            profile_save: None,
            queue,
            queue_ownership,
            queue_message: None,
            queue_edit_result: None,
            prompt_mode: PromptMode::default(),
            prompt_notice: None,
            pending_run_completion: None,
            active_queue_task: None,
            pending_queue_action: None,
            pending_save_rollback: None,
            pending_enqueue: None,
            pending_edit_save: false,
            pending_launch: None,
            dequeue_after_save: false,
            verified_dequeue_task: None,
            worker_stop_unconfirmed: false,
            coder: AgentSession::new(),
            reviewer: AgentSession::new(),
            planner: PlannerSession::new(),
            input: Input::default(),
            planner_input: Input::default(),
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

    /// Reports worker activity only. The Planner never blocks the queue or a review.
    pub fn busy(&self) -> bool {
        self.coder.is_running()
            || self.reviewer.is_running()
            || self.workflow.awaiting_baseline
            || self.pending_launch.is_some()
    }

    pub fn cancel_choice(&self, preferred: CancelTarget) -> Option<CancelTarget> {
        match (preferred, self.planner.is_running(), self.busy()) {
            (_, false, false) => None,
            (_, true, false) => Some(CancelTarget::Planner),
            (_, false, true) => Some(CancelTarget::Worker),
            (_, true, true) => Some(preferred),
        }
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

    #[cfg(test)]
    pub fn active_queue_task(&self) -> Option<TaskId> {
        self.active_queue_task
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
            // Always deliver background agent and persistence callbacks even while skill setup is open.
            Action::Agent(role, event) => {
                let next = self.agent_event(role, event);
                if next.is_none() && !self.busy() {
                    self.timer.stop();
                    return self.on_workflow_finished();
                }
                next?
            }
            Action::Planner(event) => {
                self.planner_event(event);
                return None;
            }
            Action::QueueResult(result) => return self.handle_queue_result(result),
            Action::ResumeQueue => return self.try_dequeue(),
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
            Action::Skills(crate::skills::Action::Check) if busy => return None,
            Action::Skills(crate::skills::Action::Check) => {
                return self.skills.check(&self.assignments).map(Effect::Skills);
            }
            Action::Skills(input) => {
                return self.handle_skills_action(input);
            }
            _ if self.skills.open() => return None,
            Action::Profile(role, choice) => {
                return self.assign_profile(role, choice);
            }
            Action::SaveProfile(save) => {
                self.profile_save = None;
                return Some(Effect::SaveProfile(save));
            }
            Action::Queue(action) => return self.handle_queue_action(action),
            Action::TogglePromptMode => {
                self.prompt_mode = match self.prompt_mode {
                    PromptMode::DirectQueue => PromptMode::Planner,
                    PromptMode::Planner => PromptMode::DirectQueue,
                };
                self.prompt_notice = None;
                return None;
            }
            Action::Edit(edit) => {
                self.prompt_notice = None;
                self.input.update(edit);
                return None;
            }
            Action::PlannerEdit(edit) => {
                self.prompt_notice = None;
                self.planner_input.update(edit);
                return None;
            }
            Action::CancelOrQuit(target) => match self.cancel_choice(target) {
                Some(CancelTarget::Planner) => return Some(Effect::CancelPlanner),
                Some(CancelTarget::Worker) => return Some(Effect::CancelAgent),
                None => {
                    self.should_quit = true;
                    return None;
                }
            },
            Action::Quit => {
                self.should_quit = true;
                return None;
            }
            Action::BaselineCaptured(commit) => {
                (AgentRole::Coder, self.workflow.baseline_captured(commit)?)
            }
            Action::ManualReview | Action::ManualRevision if busy => {
                return None;
            }
            Action::PlannerSubmitted => return self.submit_to_planner(),
            Action::EnqueueDraft => return self.enqueue_draft(true),
            Action::DraftProfile(role, id) => {
                self.set_draft_profile(role, id);
                return None;
            }
            Action::NewIdea => {
                self.clear_planner_notice();
                let cancel = self.planner.new_idea();
                if self.planner.cleanup_pending() {
                    self.prompt_notice = Some(PLANNER_CLEANUP_NOTICE.into());
                }
                return cancel.then_some(Effect::CancelPlanner);
            }
            Action::PromptSubmitted => {
                return self.handle_prompt_submitted();
            }
            Action::ManualReview => return self.handle_manual_review(),
            Action::ManualRevision => return self.handle_manual_revision(),
        };
        Some(Effect::StartAgent {
            request: self.prepare(role, prompt),
            profile: self.profiles.get(role),
        })
    }

    fn handle_manual_review(&mut self) -> Option<Effect> {
        if self.worker_stop_unconfirmed {
            let message = "Previous worker stop is unconfirmed. Restart and recover the run first.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        if self.workflow.request.is_none() {
            if let Some(job) = self.skills.check(&self.assignments) {
                return Some(Effect::Skills(job));
            }
            self.profiles = TaskProfiles::capture(&self.assignments, &self.skills.choices);
            self.reviewer
                .select_profile(self.profiles.get(AgentRole::Reviewer));
            let prompt = self.workflow.manual_review(&self.coder);
            return Some(Effect::StartAgent {
                request: self.prepare(AgentRole::Reviewer, prompt),
                profile: self.profiles.get(AgentRole::Reviewer),
            });
        }
        if self.workflow.can_review_task(&self.coder) {
            if self.pending_run_completion.is_some() {
                let message = "Save the completed task result before reviewing.";
                self.queue_message = Some(message.into());
                self.prompt_notice = Some(message.into());
                return None;
            }
            if let Some(task_id) = self.active_queue_task
                && self.queue.get(task_id).is_some_and(|task| {
                    matches!(task.status, TaskStatus::NeedsAttention | TaskStatus::Passed)
                })
            {
                return self.begin_manual_queue_recovery(task_id, PendingManualAction::TaskReview);
            }
        }
        let prompt = self.workflow.manual_review(&self.coder);
        Some(Effect::StartAgent {
            request: self.prepare(AgentRole::Reviewer, prompt),
            profile: self.profiles.get(AgentRole::Reviewer),
        })
    }

    fn handle_manual_revision(&mut self) -> Option<Effect> {
        if self.worker_stop_unconfirmed {
            let message = "Previous worker stop is unconfirmed. Restart and recover the run first.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        if !self.can_revise() {
            return None;
        }
        if self.pending_run_completion.is_some() {
            let message = "Save the completed task result before revising.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        if !self.queue_ownership.can_mutate() {
            let message = "Queue is read-only. Press F8 then t to take ownership.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        if let Some(task_id) = self.active_queue_task
            && self.queue.get(task_id).is_some_and(|task| {
                matches!(task.status, TaskStatus::NeedsAttention | TaskStatus::Passed)
            })
        {
            return self.begin_manual_queue_recovery(task_id, PendingManualAction::Revision);
        }
        if !matches!(self.queue_ownership, QueueOwnershipState::MemoryOnly) {
            let message = "Active task is no longer recoverable in the queue.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        let prompt = self.workflow.manual_revision(&self.coder)?;
        Some(Effect::StartAgent {
            request: self.prepare(AgentRole::Coder, prompt),
            profile: self.profiles.get(AgentRole::Coder),
        })
    }

    fn begin_manual_queue_recovery(
        &mut self,
        task_id: TaskId,
        action: PendingManualAction,
    ) -> Option<Effect> {
        if self.pending_run_completion.is_some() {
            let message = "Save the completed task result before starting recovery.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        if !self.queue_ownership.can_mutate() {
            let message = "Queue is read-only. Press F8 then t to take ownership.";
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        let prev = self.queue.clone();
        if let Err(error) = self.queue.start_manual_recovery(task_id) {
            self.queue_message = Some(error.to_string());
            return None;
        }
        if matches!(self.queue_ownership, QueueOwnershipState::Owned { .. }) {
            self.pending_save_rollback = Some(prev);
            self.pending_launch = Some(PendingLaunch::Manual { action });
            return Some(Effect::Queue(QueueEffect::SaveRunning(self.queue.clone())));
        }
        self.launch_manual_action(action)
    }

    fn launch_manual_action(&mut self, action: PendingManualAction) -> Option<Effect> {
        self.worker_stop_unconfirmed = false;
        let (role, prompt) = match action {
            PendingManualAction::TaskReview => (
                AgentRole::Reviewer,
                self.workflow.manual_review(&self.coder),
            ),
            PendingManualAction::Revision => (
                AgentRole::Coder,
                self.workflow.manual_revision(&self.coder)?,
            ),
        };
        Some(Effect::StartAgent {
            request: self.prepare(role, prompt),
            profile: self.profiles.get(role),
        })
    }

    fn handle_skills_action(&mut self, input: crate::skills::Action) -> Option<Effect> {
        let cancelled = matches!(input, crate::skills::Action::Cancel);
        if cancelled
            && matches!(
                self.pending_queue_action,
                Some(PendingQueueAction::Dequeue(_))
            )
        {
            self.queue.pause();
            self.pending_queue_action = None;
        }
        let job = self.skills.update(input, &self.assignments);
        // Cancel can also return to an earlier setup screen, which keeps the draft waiting.
        if cancelled
            && !self.skills.open()
            && let Some(PendingQueueAction::EnqueueDraft) = self.pending_queue_action.take()
        {
            self.draft_not_queued(SETUP_CANCELLED.0);
        }
        if self.skills.needs_user_input()
            && matches!(
                self.pending_queue_action,
                Some(PendingQueueAction::Dequeue(_))
            )
        {
            self.queue.pause();
            self.pending_queue_action = None;
            self.queue_message =
                Some("Queue paused: resolve task skills before coding starts.".into());
        }
        if let Some(job) = job {
            return Some(Effect::Skills(job));
        }
        if !self.skills.open() {
            match self.pending_queue_action.take() {
                Some(PendingQueueAction::Dequeue(id)) => self.verified_dequeue_task = Some(id),
                Some(PendingQueueAction::EnqueueDraft) => {
                    if let Some(effect) = self.enqueue_draft(false) {
                        return Some(effect);
                    }
                }
                None => {}
            }
            // A task can finish while setup is open, so closing it must restart an Auto queue.
            return self.try_dequeue();
        }
        None
    }

    fn handle_prompt_submitted(&mut self) -> Option<Effect> {
        if self.prompt_mode == PromptMode::Planner {
            return self.submit_to_planner();
        }
        self.prompt_notice = None;
        if self.input.text().trim().is_empty() {
            return None;
        }
        if let Some((message, _)) = self.enqueue_blocked() {
            self.queue_message = Some(message.into());
            self.prompt_notice = Some(message.into());
            return None;
        }
        let coder_id = self.assignments.selected(AgentRole::Coder).0.id.clone();
        let reviewer_id = self.assignments.selected(AgentRole::Reviewer).0.id.clone();
        if let Some(job) =
            self.skills
                .check_profiles(self.assignments.registry(), &coder_id, &reviewer_id, false)
        {
            return Some(Effect::Skills(job));
        }
        self.finish_direct_enqueue(coder_id, reviewer_id)
    }

    fn submit_to_planner(&mut self) -> Option<Effect> {
        self.prompt_notice = None;
        if self.planner_input.text().trim().is_empty() {
            return None;
        }
        let blocked = if self.planner.is_running() {
            Some(PLANNER_BUSY_NOTICE)
        } else if self.planner.cleanup_pending() {
            Some(PLANNER_CLEANUP_NOTICE)
        } else {
            None
        };
        if let Some(notice) = blocked {
            self.prompt_notice = Some(notice.into());
            return None;
        }
        let Some(request) = self.planner.start_turn(self.planner_input.text()) else {
            self.prompt_notice = Some(PLANNER_TOO_LONG_NOTICE.into());
            return None;
        };
        self.planner_input.take();
        Some(Effect::StartPlanner(request))
    }

    /// Planner events must not change the workflow, the queue, or the worker stop guard.
    fn planner_event(&mut self, event: AgentEvent) {
        if let AgentEvent::TokensUsed(usage) = event {
            self.session_tokens += usage;
        }
        let coder = &self.assignments.selected(AgentRole::Coder).0.id;
        let reviewer = &self.assignments.selected(AgentRole::Reviewer).0.id;
        self.planner.handle_event(event, (coder, reviewer));
        if !self.planner.is_running() && !self.planner.cleanup_pending() {
            self.clear_planner_notice();
        }
    }

    fn clear_planner_notice(&mut self) {
        if self.has_planner_notice() {
            self.prompt_notice = None;
        }
    }

    pub fn has_planner_notice(&self) -> bool {
        matches!(
            self.prompt_notice.as_deref(),
            Some(PLANNER_BUSY_NOTICE | PLANNER_CLEANUP_NOTICE | PLANNER_TOO_LONG_NOTICE)
        ) || self
            .prompt_notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with(DRAFT_NOT_QUEUED))
    }

    /// Returns the Planner notice, or its short form if the full text does not fit.
    pub fn planner_notice(&self, width: u16) -> Option<&str> {
        let notice = self.prompt_notice.as_deref()?;
        if !self.has_planner_notice() {
            return None;
        }
        let Some(reason) = notice.strip_prefix(DRAFT_NOT_QUEUED) else {
            return Some(notice);
        };
        if notice.chars().count() <= width.into() {
            return Some(notice);
        }
        let known = [
            RESULT_UNSAVED,
            QUEUE_READ_ONLY,
            PLANNER_WORKING,
            NEW_IDEA_PENDING,
            NO_DRAFT,
            SETUP_CANCELLED,
        ];
        let short = known.iter().find(|(full, _)| *full == reason);
        Some(short.map_or(SAVE_FAILED, |(_, short)| short))
    }

    pub fn input_for(&self, mode: PromptMode) -> &Input {
        match mode {
            PromptMode::DirectQueue => &self.input,
            PromptMode::Planner => &self.planner_input,
        }
    }

    fn enqueue_blocked(&self) -> Option<Reason> {
        if self.pending_run_completion.is_some() {
            Some(RESULT_UNSAVED)
        } else if !self.queue_ownership.can_mutate() {
            Some(QUEUE_READ_ONLY)
        } else {
            None
        }
    }

    fn finish_direct_enqueue(&mut self, coder_id: String, reviewer_id: String) -> Option<Effect> {
        if self.input.text().trim().is_empty() {
            return None;
        }
        let goal = self.input.take();
        let spec = TaskSpec::new(derive_title(&goal), goal.clone(), vec![]);
        self.enqueue(spec, coder_id, reviewer_id, PendingEnqueue::Direct(goal))
    }

    /// Skill setup can open before the task joins the queue. It calls this again with
    /// `check_skills` off, because a skipped skill must not open setup twice.
    fn enqueue_draft(&mut self, check_skills: bool) -> Option<Effect> {
        self.prompt_notice = None;
        let blocked = if self.planner.is_running() {
            Some(PLANNER_WORKING)
        } else if self.planner.reset_pending() {
            Some(NEW_IDEA_PENDING)
        } else if self.planner.draft.is_none() {
            Some(NO_DRAFT)
        } else {
            self.enqueue_blocked()
        };
        if let Some((reason, _)) = blocked {
            self.draft_not_queued(reason);
            return None;
        }
        let draft = self.planner.draft.clone()?;
        if check_skills
            && let Some(job) = self.skills.check_profiles(
                self.assignments.registry(),
                &draft.coder_profile,
                &draft.reviewer_profile,
                false,
            )
        {
            self.pending_queue_action = Some(PendingQueueAction::EnqueueDraft);
            return Some(Effect::Skills(job));
        }
        self.enqueue(
            draft.spec,
            draft.coder_profile,
            draft.reviewer_profile,
            PendingEnqueue::Draft,
        )
    }

    fn draft_not_queued(&mut self, reason: &str) {
        self.prompt_notice = Some(format!("{DRAFT_NOT_QUEUED}{reason}"));
    }

    fn set_draft_profile(&mut self, role: AgentRole, id: String) {
        self.profile_message = if self.assignments.registry().get(&id).is_none() {
            format!("Unknown or invalid profile {id:?}")
        } else if let Some(draft) = &mut self.planner.draft {
            match role {
                AgentRole::Coder => draft.coder_profile = id,
                AgentRole::Reviewer => draft.reviewer_profile = id,
            }
            "Draft profile updated.".into()
        } else {
            "The draft is gone.".into()
        };
    }

    fn enqueue(
        &mut self,
        spec: TaskSpec,
        coder_id: String,
        reviewer_id: String,
        source: PendingEnqueue,
    ) -> Option<Effect> {
        let prev = self.queue.clone();
        self.pending_enqueue = Some(source);
        let id = match self.queue.enqueue(spec, coder_id, reviewer_id) {
            Ok(task) => task.id,
            Err(error) => {
                self.queue_message = Some(error.to_string());
                self.enqueue_failed();
                return None;
            }
        };
        if !self.busy() && self.queue.mode() == QueueMode::Auto {
            self.verified_dequeue_task = Some(id);
        }
        self.queue_message = None;
        self.dequeue_after_save = true;
        if let Some(effect) = self.commit_queue_save(prev) {
            return Some(effect);
        }
        self.dequeue_after_save = false;
        self.enqueue_saved();
        self.try_dequeue()
    }

    fn enqueue_saved(&mut self) {
        // The queue adds each new task at the end.
        if let Some(PendingEnqueue::Draft) = self.pending_enqueue.take()
            && let Some(task) = self.queue.tasks().last()
        {
            self.planner.draft_queued(task.id);
        }
    }

    /// Returns the text to its editor. Call this after `queue_message` holds the reason.
    fn enqueue_failed(&mut self) {
        match self.pending_enqueue.take() {
            Some(PendingEnqueue::Direct(text)) if self.input.text().is_empty() => {
                self.input.insert(&text);
            }
            Some(PendingEnqueue::Draft) => {
                let reason = self.queue_message.clone().unwrap_or_default();
                self.draft_not_queued(&reason);
            }
            _ => {}
        }
    }

    fn handle_queue_action(&mut self, action: QueueAction) -> Option<Effect> {
        use QueueAction::*;
        self.queue_message = None;
        match action {
            TakeOwnership => {
                if matches!(self.queue_ownership, QueueOwnershipState::MemoryOnly) {
                    return None;
                }
                if matches!(self.queue_ownership, QueueOwnershipState::Owned { .. }) {
                    self.queue_message = Some("This session already owns the queue.".into());
                    return None;
                }
                return Some(Effect::Queue(QueueEffect::TakeOwnership));
            }
            RecoverRun(run) => {
                if matches!(self.queue_ownership, QueueOwnershipState::MemoryOnly) {
                    return None;
                }
                return Some(Effect::Queue(QueueEffect::RecoverRun(run)));
            }
            RetryCompletion => {
                let (run, outcome) = self.pending_run_completion.clone()?;
                return Some(Effect::Queue(QueueEffect::FinishRun(run, outcome)));
            }
            ToggleMode => {
                if let Some((run, outcome)) = self.pending_run_completion.clone() {
                    return Some(Effect::Queue(QueueEffect::FinishRun(run, outcome)));
                }
                if !self.queue_ownership.can_mutate() {
                    self.queue_message =
                        Some("Queue is read-only. Press t to take ownership.".into());
                    return None;
                }
                let mode = self.queue.toggle_mode();
                if mode == QueueMode::Auto {
                    return self.try_dequeue();
                }
                return None;
            }
            _ => {}
        }

        let is_set_profile = matches!(action, SetProfile { .. });
        let is_edit_task = matches!(action, EditTask { .. });
        if is_edit_task {
            self.queue_edit_result = None;
        }
        if self.pending_run_completion.is_some() {
            let msg = "Save the completed task result before changing the queue.";
            self.queue_message = Some(msg.into());
            if is_set_profile {
                self.profile_message = msg.into();
            }
            if is_edit_task {
                self.queue_edit_result = Some(Err(msg.into()));
            }
            return None;
        }
        if !self.queue_ownership.can_mutate() {
            let msg = "Queue is read-only. Press t to take ownership.";
            self.queue_message = Some(msg.into());
            if is_set_profile {
                self.profile_message = msg.into();
            }
            if is_edit_task {
                self.queue_edit_result = Some(Err(msg.into()));
            }
            return None;
        }

        let prev = self.queue.clone();
        let mut maybe_dequeue = false;
        let result: Result<bool, String> = match action {
            EditTask {
                id,
                spec,
                coder_profile,
                reviewer_profile,
            } => {
                if self.assignments.registry().get(&coder_profile).is_none() {
                    Err(format!(
                        "Unknown or invalid Coder profile {coder_profile:?}"
                    ))
                } else if self.assignments.registry().get(&reviewer_profile).is_none() {
                    Err(format!(
                        "Unknown or invalid Reviewer profile {reviewer_profile:?}"
                    ))
                } else {
                    match self.queue.edit(id, spec) {
                        Ok(_) => self
                            .queue
                            .set_profiles(id, coder_profile, reviewer_profile)
                            .map(|_| true)
                            .map_err(|error| error.to_string()),
                        Err(error) => Err(error.to_string()),
                    }
                }
            }
            SetProfile {
                id,
                role,
                profile_id,
            } => {
                if self.assignments.registry().get(&profile_id).is_none() {
                    Err(format!("Unknown or invalid profile {profile_id:?}"))
                } else if let Some(task) = self.queue.get(id) {
                    let (coder, reviewer) = match role {
                        AgentRole::Coder => (profile_id, task.reviewer_profile.clone()),
                        AgentRole::Reviewer => (task.coder_profile.clone(), profile_id),
                    };
                    self.queue
                        .set_profiles(id, coder, reviewer)
                        .map(|_| true)
                        .map_err(|error| error.to_string())
                } else {
                    Err(format!("Task #{id} not found"))
                }
            }
            MoveUp(id) => self.queue.move_up(id).map_err(|error| error.to_string()),
            MoveDown(id) => self.queue.move_down(id).map_err(|error| error.to_string()),
            Retry(id) => self
                .queue
                .retry(id)
                .map(|_| true)
                .map_err(|error| error.to_string()),
            Skip(id) => {
                maybe_dequeue = true;
                self.queue
                    .skip(id)
                    .map(|_| true)
                    .map_err(|error| error.to_string())
            }
            Delete(id) => self
                .queue
                .delete(id)
                .map(|_| {
                    if self.active_queue_task == Some(id) {
                        self.active_queue_task = None;
                    }
                    true
                })
                .map_err(|error| error.to_string()),
            ClearCompleted => {
                let removed = self.queue.clear_completed();
                if let Some(id) = self.active_queue_task
                    && self.queue.get(id).is_none()
                {
                    self.active_queue_task = None;
                }
                Ok(removed > 0)
            }
            TakeOwnership | RecoverRun(_) | RetryCompletion | ToggleMode => unreachable!(),
        };

        match result {
            Ok(false) => None,
            Ok(true) => {
                if is_set_profile {
                    self.profile_message = "Task profile updated.".into();
                }
                self.dequeue_after_save = maybe_dequeue;
                if let Some(effect) = self.commit_queue_save(prev) {
                    self.pending_edit_save = is_edit_task;
                    return Some(effect);
                }
                if is_edit_task {
                    self.queue_edit_result = Some(Ok(()));
                }
                self.dequeue_after_save = false;
                if maybe_dequeue {
                    return self.try_dequeue();
                }
                None
            }
            Err(error) => {
                self.queue = prev;
                self.queue_message = Some(error.clone());
                if is_set_profile {
                    self.profile_message = error.clone();
                }
                if is_edit_task {
                    self.queue_edit_result = Some(Err(error));
                }
                None
            }
        }
    }

    fn handle_queue_result(&mut self, result: QueueResult) -> Option<Effect> {
        match result {
            QueueResult::OwnershipTaken(Ok(reloaded)) => {
                self.queue = reloaded;
                self.queue_ownership = QueueOwnershipState::Owned { active_run: None };
                self.queue_message = Some("Ownership taken. Queue reloaded (Paused).".into());
                None
            }
            QueueResult::OwnershipTaken(Err(error)) => {
                self.apply_store_error(&error, false);
                None
            }
            QueueResult::ClaimedAndSaved(Ok(())) => {
                self.pending_save_rollback = None;
                self.enqueue_saved();
                if std::mem::take(&mut self.pending_edit_save) {
                    self.queue_edit_result = Some(Ok(()));
                }
                self.queue_ownership = QueueOwnershipState::Owned { active_run: None };
                if std::mem::take(&mut self.dequeue_after_save) {
                    return self.try_dequeue();
                }
                None
            }
            QueueResult::Saved(Ok(())) => {
                self.pending_save_rollback = None;
                self.enqueue_saved();
                if std::mem::take(&mut self.pending_edit_save) {
                    self.queue_edit_result = Some(Ok(()));
                }
                if std::mem::take(&mut self.dequeue_after_save) {
                    return self.try_dequeue();
                }
                None
            }
            QueueResult::ClaimedAndSaved(Err(error)) | QueueResult::Saved(Err(error)) => {
                self.dequeue_after_save = false;
                if let Some(prev) = self.pending_save_rollback.take() {
                    self.queue = prev;
                }
                self.apply_store_error(&error, true);
                let was_draft = matches!(self.pending_enqueue, Some(PendingEnqueue::Draft));
                self.enqueue_failed();
                if std::mem::take(&mut self.pending_edit_save) {
                    self.queue_edit_result = Some(Err(self
                        .queue_message
                        .clone()
                        .unwrap_or_else(|| error.to_string())));
                }
                // A task can finish during the skill setup for a draft. The Auto queue must go on.
                if was_draft { self.try_dequeue() } else { None }
            }
            QueueResult::RunSaved(Ok(active_run)) => {
                self.pending_save_rollback = None;
                self.queue_ownership = QueueOwnershipState::Owned {
                    active_run: Some(active_run),
                };
                match self.pending_launch.take()? {
                    PendingLaunch::Queued {
                        task_id,
                        profiles,
                        request,
                    } => Some(self.begin_queued_launch(task_id, profiles, request)),
                    PendingLaunch::Manual { action } => self.launch_manual_action(action),
                }
            }
            QueueResult::RunSaved(Err(error)) => {
                self.pending_launch = None;
                if let Some(prev) = self.pending_save_rollback.take() {
                    self.queue = prev;
                }
                self.queue.pause();
                self.apply_store_error(&error, true);
                None
            }
            QueueResult::RunFinished(Ok(persisted)) => {
                let mode = self.queue.mode();
                let passed = matches!(
                    self.pending_run_completion.take(),
                    Some((_, RunOutcome::Passed))
                );
                self.queue = persisted;
                self.queue.set_mode(mode);
                self.queue_ownership = QueueOwnershipState::Owned { active_run: None };
                if passed {
                    return self.try_dequeue();
                }
                None
            }
            QueueResult::RunFinished(Err(error)) => {
                self.queue.pause();
                self.apply_store_error(&error, true);
                if !error.is_ownership_lost() {
                    let message =
                        format!("Cannot save run completion: {error}. Press F8 then S to retry.");
                    self.coder.log(&format!("! {message}"));
                    self.queue_message = Some(message);
                }
                None
            }
            QueueResult::RunRecovered(Ok(recovered)) => {
                self.queue = recovered;
                self.queue_ownership = QueueOwnershipState::ReadOnly {
                    active_run: None,
                    recovery_required: false,
                };
                self.queue_message =
                    Some("Run recovered as Needs attention. Press t to take ownership.".into());
                None
            }
            QueueResult::RunRecovered(Err(error)) => {
                self.apply_store_error(&error, false);
                None
            }
        }
    }

    fn apply_store_error(&mut self, error: &QueueStoreError, log_to_coder: bool) {
        let message = if error.is_ownership_lost() {
            self.queue_ownership = QueueOwnershipState::ReadOnly {
                active_run: None,
                recovery_required: false,
            };
            OWNERSHIP_LOST_MESSAGE.to_owned()
        } else if let Some(run) = error.active_run() {
            if !matches!(self.queue_ownership, QueueOwnershipState::Owned { .. }) {
                if error.is_recovery_required() {
                    self.queue_ownership = QueueOwnershipState::ReadOnly {
                        active_run: Some(run.clone()),
                        recovery_required: true,
                    };
                } else if error.is_takeover_blocked() {
                    self.queue_ownership = QueueOwnershipState::ReadOnly {
                        active_run: Some(run.clone()),
                        recovery_required: false,
                    };
                }
            }
            error.to_string()
        } else if error.is_would_block() {
            "Queue save busy. Try again.".to_owned()
        } else {
            format!("Queue error: {error}")
        };
        if log_to_coder {
            self.coder.log(&format!("! {message}"));
        }
        self.queue_message = Some(message);
    }

    fn commit_queue_save(&mut self, previous: TaskQueue) -> Option<Effect> {
        match &self.queue_ownership {
            QueueOwnershipState::MemoryOnly => None,
            QueueOwnershipState::Unclaimed => {
                self.pending_save_rollback = Some(previous);
                Some(Effect::Queue(QueueEffect::ClaimAndSave(self.queue.clone())))
            }
            QueueOwnershipState::Owned { .. } => {
                self.pending_save_rollback = Some(previous);
                Some(Effect::Queue(QueueEffect::Save(self.queue.clone())))
            }
            QueueOwnershipState::ReadOnly { .. } => None,
        }
    }

    fn try_dequeue(&mut self) -> Option<Effect> {
        if self.queue.mode() != QueueMode::Auto
            || self.busy()
            || self.skills.open()
            || self.pending_run_completion.is_some()
            || self.queue.running().is_some()
        {
            return None;
        }
        if !matches!(
            self.queue_ownership,
            QueueOwnershipState::MemoryOnly | QueueOwnershipState::Owned { active_run: None }
        ) {
            return None;
        }
        let next = self.queue.next_queued()?.clone();
        let profiles = match TaskProfiles::capture_ids(
            self.assignments.registry(),
            &next.coder_profile,
            &next.reviewer_profile,
            &self.skills.choices,
        ) {
            Ok(profiles) => profiles,
            Err(missing) => {
                let prev = self.queue.clone();
                let reason = missing.to_string();
                let _ = self
                    .queue
                    .mark_needs_attention(next.id, Some(reason.clone()));
                let notice = format!("Task #{}: {reason}", next.id);
                self.coder.log(&format!("! {notice}"));
                self.queue_message = Some(notice);
                return self.commit_queue_save(prev);
            }
        };

        if self.verified_dequeue_task != Some(next.id)
            && let Some(job) = self.skills.check_profiles(
                self.assignments.registry(),
                &next.coder_profile,
                &next.reviewer_profile,
                true,
            )
        {
            self.pending_queue_action = Some(PendingQueueAction::Dequeue(next.id));
            return Some(Effect::Skills(job));
        }
        self.verified_dequeue_task = None;

        let prev = self.queue.clone();
        let running = self.queue.dequeue_next()?.clone();
        debug_assert_eq!(running.id, next.id);
        let request = running.format_request();
        if matches!(self.queue_ownership, QueueOwnershipState::Owned { .. }) {
            self.pending_save_rollback = Some(prev);
            self.pending_launch = Some(PendingLaunch::Queued {
                task_id: running.id,
                profiles,
                request,
            });
            return Some(Effect::Queue(QueueEffect::SaveRunning(self.queue.clone())));
        }
        Some(self.begin_queued_launch(running.id, profiles, request))
    }

    fn begin_queued_launch(
        &mut self,
        task_id: TaskId,
        profiles: TaskProfiles,
        request: String,
    ) -> Effect {
        self.worker_stop_unconfirmed = false;
        self.active_queue_task = Some(task_id);
        self.profiles = profiles;
        self.workflow.start_request(request);
        self.coder
            .select_profile(self.profiles.get(AgentRole::Coder));
        self.reviewer
            .select_profile(self.profiles.get(AgentRole::Reviewer));
        self.timer = Timer::default();
        self.coder.reset_request();
        self.reviewer.reset_request();
        Effect::CaptureBaseline
    }

    fn on_workflow_finished(&mut self) -> Option<Effect> {
        if self.worker_stop_unconfirmed {
            // Never release the queue run guard when the worker process group could not be confirmed stopped.
            self.queue.pause();
            return None;
        }
        let task_id = self.active_queue_task?;
        let task_status = self.queue.get(task_id)?.status;
        match task_status {
            TaskStatus::Running => {
                let outcome = if self.workflow.status == WorkflowStatus::Passed
                    && self.workflow.diff.is_none()
                {
                    RunOutcome::Passed
                } else {
                    let note = if self.workflow.status == WorkflowStatus::Idle
                        && (self.coder.state == AgentState::Cancelled
                            || self.reviewer.state == AgentState::Cancelled)
                    {
                        Some("Cancelled by user.".into())
                    } else if let Some(notice) = self.workflow.notice.clone() {
                        Some(notice)
                    } else if self.workflow.status == WorkflowStatus::ChangesStillRequested {
                        Some("Changes still requested.".into())
                    } else {
                        Some("Needs manual attention.".into())
                    };
                    RunOutcome::NeedsAttention(note)
                };
                let (passed, note) = match &outcome {
                    RunOutcome::Passed => (true, None),
                    RunOutcome::NeedsAttention(note) => (false, note.clone()),
                };
                let _ = self.queue.finish_running(passed, note);
                if let QueueOwnershipState::Owned {
                    active_run: Some(run),
                } = &self.queue_ownership
                {
                    let run = run.clone();
                    self.pending_run_completion = Some((run.clone(), outcome.clone()));
                    return Some(Effect::Queue(QueueEffect::FinishRun(run, outcome)));
                }
                if passed {
                    return self.try_dequeue();
                }
                None
            }
            TaskStatus::NeedsAttention
                if self.workflow.status == WorkflowStatus::Passed
                    && self.workflow.diff.is_none() =>
            {
                let prev = self.queue.clone();
                if self.queue.mark_passed(task_id).is_ok() {
                    // Keep the queue paused after manual F2/F3 recovery until explicitly resumed.
                    self.queue.pause();
                    self.dequeue_after_save = false;
                    return self.commit_queue_save(prev);
                }
                None
            }
            _ => None,
        }
    }

    fn agent_event(&mut self, role: AgentRole, event: AgentEvent) -> Option<(AgentRole, String)> {
        match event {
            AgentEvent::ReviewReady(message) if role == AgentRole::Reviewer => {
                self.workflow.save_review(message);
                return None;
            }
            AgentEvent::UnconfirmedStop(reason) => {
                self.worker_stop_unconfirmed = true;
                self.workflow.failed(reason.clone());
                self.queue.pause();
                let notice = format!("{reason} Queue guard kept active.");
                self.queue_message = Some(notice.clone());
                self.session(role)
                    .handle_event(AgentEvent::UnconfirmedStop(notice));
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
                let allow_auto_revision = self.allows_auto_revision();
                let (record, prompt) = self.workflow.reviewer_completed(
                    &self.coder,
                    self.timer.label(),
                    allow_auto_revision,
                );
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

    fn allows_auto_revision(&self) -> bool {
        match &self.queue_ownership {
            QueueOwnershipState::MemoryOnly => true,
            QueueOwnershipState::Owned {
                active_run: Some(_),
            } => self.queue.running().is_some(),
            QueueOwnershipState::Unclaimed
            | QueueOwnershipState::ReadOnly { .. }
            | QueueOwnershipState::Owned { active_run: None } => false,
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

fn derive_title(goal: &str) -> String {
    let line = goal
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Task");
    let mut title = String::new();
    for (count, ch) in line.chars().enumerate() {
        if count == 60 {
            title.push('…');
            break;
        }
        title.push(ch);
    }
    title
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
