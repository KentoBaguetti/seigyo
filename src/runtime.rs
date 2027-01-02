use seigyo::queue_store::{QueueOwner, QueueStore, QueueStoreError, WorkerStoppedConfirmation};
use std::{thread, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

use crate::{
    agent::{self, ProcessGroup},
    app::{Action, Effect, QueueEffect, QueueResult},
    event::{AgentCommand, AgentEvent, AgentRequest, PlannerRequest, ProcessRole},
};

const FINISH_RETRY_ATTEMPTS: usize = 5;
const FINISH_RETRY_DELAY: Duration = Duration::from_millis(20);

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
    planner: Option<ActiveAgent>,
    planner_cleanup: Option<PlannerCleanup>,
    poll_planner_first: bool,
    setup: Option<(
        tokio::sync::oneshot::Receiver<crate::skills::Report>,
        JoinHandle<()>,
    )>,
    queue_store: Option<QueueStore>,
    queue_owner: Option<QueueOwner>,
}

struct ActiveAgent {
    role: ProcessRole,
    commands: mpsc::Sender<AgentCommand>,
    events: mpsc::Receiver<AgentEvent>,
    task: JoinHandle<()>,
    pgid: ProcessGroup,
}

/// Retries an unconfirmed Planner stop. It blocks new Planner turns, never the worker or queue.
/// Its task is the only owner that signals the old process group.
struct PlannerCleanup {
    task: JoinHandle<()>,
}

impl PlannerCleanup {
    fn start(pgid: Option<u32>) -> Self {
        let task = tokio::spawn(async move {
            // No ID means that no process started.
            if let Some(pgid) = pgid {
                agent::clean_up_planner_group(pgid).await;
            }
        });
        Self { task }
    }
}

impl Drop for PlannerCleanup {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Drop for ActiveAgent {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Runtime {
    pub fn with_queue_store(queue_store: Option<QueueStore>) -> Self {
        Self {
            queue_store,
            ..Self::default()
        }
    }

    pub fn execute(&mut self, effect: Effect) -> Option<Action> {
        match effect {
            Effect::Skills(job) => {
                if let Some((_, task)) = self.setup.take() {
                    task.abort();
                }
                if job == crate::skills::Job::Cancel {
                    return Some(Action::ResumeQueue);
                }
                let (tx, rx) = tokio::sync::oneshot::channel();
                let task = tokio::spawn(async move {
                    let _ = tx.send(crate::skills::execute(job).await);
                });
                self.setup = Some((rx, task));
            }
            Effect::SaveProjectDefault(settings, role, id) => {
                let result = settings.try_write_default(role, &id);
                return Some(Action::ProjectDefaultSaved(role, id, result));
            }
            Effect::SaveProfile(save) => return Some(Action::ProfileSaved(save.write())),
            Effect::Queue(effect) => return Some(Action::QueueResult(self.execute_queue(effect))),
            Effect::CaptureBaseline => return Some(Action::BaselineCaptured(git_head())),
            Effect::StartAgent { request, profile } => self.start(request, profile),
            Effect::CancelAgent => cancel(&self.active),
            Effect::StartPlanner(request) => self.start_planner(request),
            Effect::CancelPlanner => cancel(&self.planner),
        }
        None
    }

    fn execute_queue(&mut self, effect: QueueEffect) -> QueueResult {
        let Some(store) = self.queue_store.as_ref() else {
            let error = std::io::Error::other("Task queue store unavailable.");
            return match effect {
                QueueEffect::TakeOwnership => QueueResult::OwnershipTaken(Err(error.into())),
                QueueEffect::ClaimAndSave(_) => QueueResult::ClaimedAndSaved(Err(error.into())),
                QueueEffect::Save(_) => QueueResult::Saved(Err(error.into())),
                QueueEffect::SaveRunning(_) => QueueResult::RunSaved(Err(error.into())),
                QueueEffect::FinishRun(..) => QueueResult::RunFinished(Err(error.into())),
                QueueEffect::RecoverRun(_) => QueueResult::RunRecovered(Err(error.into())),
            };
        };

        match effect {
            QueueEffect::TakeOwnership => match store.try_take_ownership() {
                Ok((owner, queue)) => {
                    self.queue_owner = Some(owner);
                    QueueResult::OwnershipTaken(Ok(queue))
                }
                Err(error) => QueueResult::OwnershipTaken(Err(error)),
            },
            QueueEffect::ClaimAndSave(queue) => match store.try_claim_new(&queue) {
                Ok(owner) => {
                    self.queue_owner = Some(owner);
                    QueueResult::ClaimedAndSaved(Ok(()))
                }
                Err(error) => QueueResult::ClaimedAndSaved(Err(error)),
            },
            QueueEffect::Save(queue) => {
                let result = match self.queue_owner.as_mut() {
                    Some(owner) => owner.try_save(&queue),
                    None => Err(QueueStoreError::OwnershipLost),
                };
                if matches!(&result, Err(error) if error.is_ownership_lost()) {
                    self.queue_owner = None;
                }
                QueueResult::Saved(result)
            }
            QueueEffect::SaveRunning(queue) => {
                let result = match self.queue_owner.as_mut() {
                    Some(owner) => owner.try_save(&queue).map(|()| {
                        owner
                            .active_run()
                            .cloned()
                            .expect("saving a running task records active_run")
                    }),
                    None => Err(QueueStoreError::OwnershipLost),
                };
                if matches!(&result, Err(error) if error.is_ownership_lost()) {
                    self.queue_owner = None;
                }
                QueueResult::RunSaved(result)
            }
            QueueEffect::FinishRun(run, outcome) => {
                if self.active.is_some() {
                    return QueueResult::RunFinished(Err(std::io::Error::other(
                        "Worker process is still active.",
                    )
                    .into()));
                }
                let mut result = Err(QueueStoreError::OwnershipLost);
                for attempt in 0..FINISH_RETRY_ATTEMPTS {
                    result = match self.queue_owner.as_mut() {
                        Some(owner) => owner.try_finish_run(
                            &run,
                            outcome.clone(),
                            WorkerStoppedConfirmation::confirmed(),
                        ),
                        None => Err(QueueStoreError::OwnershipLost),
                    };
                    if !matches!(&result, Err(error) if error.is_would_block())
                        || attempt + 1 == FINISH_RETRY_ATTEMPTS
                    {
                        break;
                    }
                    thread::sleep(FINISH_RETRY_DELAY);
                }
                if matches!(&result, Err(error) if error.is_ownership_lost()) {
                    self.queue_owner = None;
                }
                QueueResult::RunFinished(result)
            }
            QueueEffect::RecoverRun(run) => QueueResult::RunRecovered(
                store.try_recover_interrupted_run(&run, WorkerStoppedConfirmation::confirmed()),
            ),
        }
    }

    fn start(
        &mut self,
        request: AgentRequest,
        profile: std::sync::Arc<crate::launch::LaunchProfile>,
    ) {
        debug_assert!(self.active.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let role = request.role.into();
        let task = tokio::spawn(agent::run_agent(tx, rx, request, profile));
        self.active = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
            pgid: ProcessGroup::default(),
        });
    }

    fn start_planner(&mut self, request: PlannerRequest) {
        debug_assert!(self.planner.is_none() && self.planner_cleanup.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let pgid = ProcessGroup::default();
        let task = tokio::spawn(agent::run_planner(tx, rx, request, pgid.clone()));
        self.planner = Some(ActiveAgent {
            role: ProcessRole::Planner,
            commands,
            events,
            task,
            pgid,
        });
    }

    #[cfg(test)]
    pub(crate) fn start_process(
        &mut self,
        role: impl Into<ProcessRole>,
        command: tokio::process::Command,
    ) {
        let role = role.into();
        let slot = match role {
            ProcessRole::Worker(_) => &mut self.active,
            ProcessRole::Planner => &mut self.planner,
        };
        debug_assert!(slot.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let pgid = ProcessGroup::default();
        let task = tokio::spawn(agent::run_tracked(
            command,
            tx,
            rx,
            role,
            pgid.clone(),
            None,
        ));
        *slot = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
            pgid,
        });
    }

    /// Stops the Planner process group before Seigyo exits. Dropping the slot alone would kill
    /// only the direct child.
    pub async fn stop_planner(&mut self, limit: Duration) {
        cancel(&self.planner);
        let planner = self.planner.take();
        let mut cleanup = self.planner_cleanup.take();
        let _ = timeout(limit, async {
            // Never signal again for an existing cleanup. The system can reuse its group ID.
            if cleanup.is_none()
                && let Some(mut planner) = planner
            {
                // Keep receiving so that a full channel cannot block the final event.
                loop {
                    match planner.events.recv().await {
                        Some(AgentEvent::UnconfirmedStop(_)) | None => {
                            let pgid = planner.pgid.get().copied();
                            cleanup = Some(PlannerCleanup::start(pgid));
                            break;
                        }
                        Some(event) if is_final(&event) => break,
                        Some(_) => {}
                    }
                }
            }
            if let Some(cleanup) = &mut cleanup {
                let _ = (&mut cleanup.task).await;
            }
        })
        .await;
    }

    pub fn next_action(&mut self) -> Option<Action> {
        if let Some((rx, _)) = &mut self.setup {
            use tokio::sync::oneshot::error::TryRecvError;
            match rx.try_recv() {
                Ok(report) => {
                    self.setup = None;
                    return Some(Action::Skills(crate::skills::Action::Report(report)));
                }
                Err(TryRecvError::Closed) => {
                    self.setup = None;
                    return Some(Action::Skills(crate::skills::Action::Report(
                        crate::skills::Report::interrupted(),
                    )));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        // Alternate the first slot so that a busy process cannot delay the other one.
        self.poll_planner_first = !self.poll_planner_first;
        if self.poll_planner_first {
            self.poll_planner().or_else(|| poll(&mut self.active))
        } else {
            poll(&mut self.active).or_else(|| self.poll_planner())
        }
    }

    fn poll_planner(&mut self) -> Option<Action> {
        if let Some(cleanup) = &self.planner_cleanup {
            if !cleanup.task.is_finished() {
                return None;
            }
            self.planner_cleanup = None;
            return Some(Action::Planner(AgentEvent::StopConfirmed));
        }
        let pgid = self.planner.as_ref()?.pgid.clone();
        let action = poll(&mut self.planner)?;
        if matches!(action, Action::Planner(AgentEvent::UnconfirmedStop(_))) {
            self.planner_cleanup = Some(PlannerCleanup::start(pgid.get().copied()));
        }
        Some(action)
    }
}

fn cancel(slot: &Option<ActiveAgent>) {
    if let Some(active) = slot {
        // A full queue already contains a cancellation request.
        let _ = active.commands.try_send(AgentCommand::Cancel);
    }
}

fn poll(slot: &mut Option<ActiveAgent>) -> Option<Action> {
    let active = slot.as_mut()?;
    let role = active.role;
    let event = match active.events.try_recv() {
        Ok(event) => event,
        Err(mpsc::error::TryRecvError::Empty) => return None,
        Err(mpsc::error::TryRecvError::Disconnected) => {
            AgentEvent::UnconfirmedStop("Agent task stopped without a final event".into())
        }
    };
    if is_final(&event) {
        *slot = None;
    }
    Some(match role {
        ProcessRole::Worker(role) => Action::Agent(role, event),
        ProcessRole::Planner => Action::Planner(event),
    })
}

fn is_final(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::Completed
            | AgentEvent::Cancelled
            | AgentEvent::Failed(_)
            | AgentEvent::UnconfirmedStop(_)
    )
}

fn git_head() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
#[path = "tests/runtime_tests.rs"]
mod tests;
