use seigyo::queue_store::{QueueOwner, QueueStore, QueueStoreError, WorkerStoppedConfirmation};
use std::{thread, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    agent,
    app::{Action, Effect, QueueEffect, QueueResult},
    event::{AgentCommand, AgentEvent, AgentRequest, AgentRole},
};

const FINISH_RETRY_ATTEMPTS: usize = 5;
const FINISH_RETRY_DELAY: Duration = Duration::from_millis(20);

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
    setup: Option<(
        tokio::sync::oneshot::Receiver<crate::skills::Report>,
        JoinHandle<()>,
    )>,
    queue_store: Option<QueueStore>,
    queue_owner: Option<QueueOwner>,
}

struct ActiveAgent {
    role: AgentRole,
    commands: mpsc::Sender<AgentCommand>,
    events: mpsc::Receiver<AgentEvent>,
    task: JoinHandle<()>,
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
            Effect::CancelAgent => self.cancel(),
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
        let role = request.role;
        let task = tokio::spawn(agent::run_agent(tx, rx, request, profile));
        self.active = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
        });
    }

    #[cfg(test)]
    pub(crate) fn start_process(&mut self, role: AgentRole, command: tokio::process::Command) {
        debug_assert!(self.active.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let task = tokio::spawn(agent::run_process(command, tx, rx, role));
        self.active = Some(ActiveAgent {
            role,
            commands,
            events,
            task,
        });
    }

    fn cancel(&self) {
        if let Some(active) = &self.active {
            // A full queue already contains a cancellation request.
            let _ = active.commands.try_send(AgentCommand::Cancel);
        }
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
        let active = self.active.as_mut()?;
        let role = active.role;
        let event = match active.events.try_recv() {
            Ok(event) => event,
            Err(mpsc::error::TryRecvError::Empty) => return None,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                AgentEvent::UnconfirmedStop("Agent task stopped without a final event".into())
            }
        };
        if matches!(
            event,
            AgentEvent::Completed
                | AgentEvent::Cancelled
                | AgentEvent::Failed(_)
                | AgentEvent::UnconfirmedStop(_)
        ) {
            self.active = None;
        }
        Some(Action::Agent(role, event))
    }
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
