use seigyo::{
    queue::TaskQueue,
    queue_store::{
        ActiveRun, QueueOwner, QueueStore, QueueStoreError, RunOutcome, WorkerStoppedConfirmation,
    },
};
use std::{thread, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

use crate::{
    agent,
    app::{Action, Effect, QueueEffect, QueueResult},
    event::{AgentCommand, AgentEvent, AgentRequest, PlannerRequest, ProcessRole},
    process_group::{GroupGuard, ProcessGroup, StopRule},
    watchdog::WatchdogHandle,
};

const FINISH_RETRY_ATTEMPTS: usize = 5;
const FINISH_RETRY_DELAY: Duration = Duration::from_millis(20);
const WATCHDOG_EXIT_LIMIT: Duration = Duration::from_millis(500);
const INTERRUPTED: &str = "Interrupted when Seigyo exited";

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
    planner: Option<ActiveAgent>,
    planner_cleanup: Option<Cleanup>,
    /// Worker stops without confirmation. They block the queue update at shutdown.
    worker_cleanups: Vec<Cleanup>,
    poll_planner_first: bool,
    setup: Option<Setup>,
    queue_store: Option<QueueStore>,
    queue_owner: Option<QueueOwner>,
    /// A finished run whose save failed. Shutdown must not replace its real outcome.
    unsaved_outcome: Option<(ActiveRun, RunOutcome)>,
    watchdog: WatchdogHandle,
}

struct Setup {
    report: tokio::sync::oneshot::Receiver<crate::skills::Report>,
    task: JoinHandle<()>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ActiveAgent {
    role: ProcessRole,
    commands: mpsc::Sender<AgentCommand>,
    events: mpsc::Receiver<AgentEvent>,
    task: JoinHandle<()>,
    group: GroupGuard,
}

/// Retries an unconfirmed stop. Its task is the only owner that signals the old process group.
/// A Planner cleanup blocks new Planner turns, never the worker or queue.
struct Cleanup {
    group: ProcessGroup,
    rule: StopRule,
    task: JoinHandle<()>,
}

impl Cleanup {
    fn start(group: ProcessGroup, rule: StopRule) -> Self {
        let owned = group.clone();
        let task = tokio::spawn(async move { owned.clean_up(rule).await });
        Self { group, rule, task }
    }

    /// Returns false if the group stopped but one of its commands can still run.
    fn is_confirmed(&self) -> bool {
        self.task.is_finished() && self.group.stop_is_proven(self.rule)
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ActiveAgent {
    /// Set `lost` if the agent task ended without a final event.
    fn start_cleanup(&mut self, lost: bool) -> Cleanup {
        let group = self.group.hand_over();
        if lost {
            group.ended_without_evidence();
        }
        Cleanup::start(group, agent::stop_rule(self.role))
    }
}

impl Drop for ActiveAgent {
    fn drop(&mut self) {
        // The aborted task kills Codex at once, so give Codex its time to stop first.
        self.group.stop_now();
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

    pub fn with_watchdog(mut self, watchdog: WatchdogHandle) -> Self {
        self.watchdog = watchdog;
        self
    }

    pub fn execute(&mut self, effect: Effect) -> Option<Action> {
        match effect {
            Effect::Skills(job) => {
                self.setup = None;
                if job == crate::skills::Job::Cancel {
                    return Some(Action::ResumeQueue);
                }
                let (tx, report) = tokio::sync::oneshot::channel();
                let watchdog = self.watchdog.clone();
                let task = tokio::spawn(async move {
                    let _ = tx.send(crate::skills::execute(job, &watchdog).await);
                });
                self.setup = Some(Setup { report, task });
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
                let result = if self.active.is_some() {
                    Err(std::io::Error::other("Worker process is still active.").into())
                } else {
                    self.finish_run(&run, &outcome)
                };
                self.unsaved_outcome = result.is_err().then_some((run, outcome));
                QueueResult::RunFinished(result)
            }
            QueueEffect::RecoverRun(run) => QueueResult::RunRecovered(
                store.try_recover_interrupted_run(&run, WorkerStoppedConfirmation::confirmed()),
            ),
        }
    }

    /// Call it only after the worker stopped.
    fn finish_run(
        &mut self,
        run: &ActiveRun,
        outcome: &RunOutcome,
    ) -> Result<TaskQueue, QueueStoreError> {
        let mut result = Err(QueueStoreError::OwnershipLost);
        for attempt in 0..FINISH_RETRY_ATTEMPTS {
            result = match self.queue_owner.as_mut() {
                Some(owner) => owner.try_finish_run(
                    run,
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
        result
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
        let group = ProcessGroup::new(self.watchdog.clone());
        let task = tokio::spawn(agent::run_agent(tx, rx, request, profile, group.clone()));
        self.active = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
            group: GroupGuard::with_grace(group),
        });
    }

    fn start_planner(&mut self, request: PlannerRequest) {
        debug_assert!(self.planner.is_none() && self.planner_cleanup.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let group = ProcessGroup::new(self.watchdog.clone());
        let task = tokio::spawn(agent::run_planner(tx, rx, request, group.clone()));
        self.planner = Some(ActiveAgent {
            role: ProcessRole::Planner,
            commands,
            events,
            task,
            group: GroupGuard::with_grace(group),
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
        let group = ProcessGroup::new(self.watchdog.clone());
        let task = tokio::spawn(agent::run_tracked(
            command,
            tx,
            rx,
            role,
            group.clone(),
            None,
        ));
        *slot = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
            group: GroupGuard::with_grace(group),
        });
    }

    /// Stops every process group before Seigyo exits, then records the interrupted queue run.
    /// The watchdog stops any group that outlives the limit.
    pub async fn stop_all(&mut self, limit: Duration) {
        cancel(&self.active);
        cancel(&self.planner);
        let worker = self.active.take();
        let mut planner = self.planner.take();
        if self.planner_cleanup.is_some()
            && let Some(mut planner) = planner.take()
        {
            // Never signal again for an existing cleanup. The system can reuse its group ID.
            planner.group.hand_over();
        }
        let mut setup = self.setup.take();
        let watchdog = self.watchdog.clone();
        let (worker_stopped, ..) = tokio::join!(
            timeout(
                limit,
                stop(worker, std::mem::take(&mut self.worker_cleanups))
            ),
            timeout(limit, stop(planner, self.planner_cleanup.take())),
            timeout(limit, async {
                if let Some(setup) = &mut setup {
                    // The dropped task kills its group, and its guard confirms the stop.
                    setup.task.abort();
                    let _ = (&mut setup.task).await;
                }
                while !watchdog.is_idle() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }),
        );
        // Without confirmation the run stays active, so F8 asks for recovery at the next start.
        if worker_stopped == Ok(true) {
            self.finish_interrupted_run();
        }
        self.watchdog.close(WATCHDOG_EXIT_LIMIT).await;
    }

    fn finish_interrupted_run(&mut self) {
        let Some(run) = self.queue_owner.as_ref().and_then(|o| o.active_run()) else {
            return;
        };
        let run = run.clone();
        let outcome = match self.unsaved_outcome.take() {
            Some((finished, outcome)) if finished == run => outcome,
            _ => RunOutcome::NeedsAttention(Some(INTERRUPTED.into())),
        };
        // If the save fails, the run stays active and F8 recovery covers it.
        let _ = self.finish_run(&run, &outcome);
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.active.is_none() && self.planner.is_none() && self.setup.is_none()
    }

    pub fn next_action(&mut self) -> Option<Action> {
        if let Some(setup) = &mut self.setup {
            use tokio::sync::oneshot::error::TryRecvError;
            match setup.report.try_recv() {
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
            self.poll_planner().or_else(|| self.poll_worker())
        } else {
            self.poll_worker().or_else(|| self.poll_planner())
        }
    }

    fn poll_worker(&mut self) -> Option<Action> {
        self.worker_cleanups.retain(|c| !c.is_confirmed());
        let (action, cleanup) = poll(&mut self.active)?;
        self.worker_cleanups.extend(cleanup);
        Some(action)
    }

    fn poll_planner(&mut self) -> Option<Action> {
        if let Some(cleanup) = &self.planner_cleanup {
            if !cleanup.task.is_finished() {
                return None;
            }
            self.planner_cleanup = None;
            return Some(Action::Planner(AgentEvent::StopConfirmed));
        }
        let (action, cleanup) = poll(&mut self.planner)?;
        self.planner_cleanup = cleanup;
        Some(action)
    }
}

/// Returns true after a confirmed stop, and false if no proof is possible. The caller sets the
/// time limit.
async fn stop(agent: Option<ActiveAgent>, cleanups: impl IntoIterator<Item = Cleanup>) -> bool {
    let mut cleanups: Vec<_> = cleanups.into_iter().collect();
    if let Some(mut agent) = agent {
        // Keep receiving so that a full channel cannot block the final event.
        loop {
            match agent.events.recv().await {
                event @ (Some(AgentEvent::UnconfirmedStop(_)) | None) => {
                    cleanups.push(agent.start_cleanup(event.is_none()));
                    break;
                }
                Some(event) if is_final(&event) => {
                    agent.group.hand_over();
                    break;
                }
                Some(_) => {}
            }
        }
    }
    for cleanup in &mut cleanups {
        let _ = (&mut cleanup.task).await;
    }
    cleanups.iter().all(Cleanup::is_confirmed)
}

fn cancel(slot: &Option<ActiveAgent>) {
    if let Some(active) = slot {
        // A full queue already contains a cancellation request.
        let _ = active.commands.try_send(AgentCommand::Cancel);
    }
}

/// Also returns a cleanup if the process stopped without confirmation.
fn poll(slot: &mut Option<ActiveAgent>) -> Option<(Action, Option<Cleanup>)> {
    let active = slot.as_mut()?;
    let role = active.role;
    let mut lost = false;
    let event = match active.events.try_recv() {
        Ok(event) => event,
        Err(mpsc::error::TryRecvError::Empty) => return None,
        Err(mpsc::error::TryRecvError::Disconnected) => {
            lost = true;
            AgentEvent::UnconfirmedStop("Agent task stopped without a final event".into())
        }
    };
    let mut cleanup = None;
    if matches!(event, AgentEvent::UnconfirmedStop(_)) {
        cleanup = Some(active.start_cleanup(lost));
    }
    if is_final(&event) {
        active.group.hand_over();
        *slot = None;
    }
    let action = match role {
        ProcessRole::Worker(role) => Action::Agent(role, event),
        ProcessRole::Planner => Action::Planner(event),
    };
    Some((action, cleanup))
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
