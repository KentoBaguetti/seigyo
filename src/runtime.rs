use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    agent,
    app::{Action, Effect},
    event::{AgentCommand, AgentEvent, AgentRequest, AgentRole},
};

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
    setup: Option<(
        tokio::sync::oneshot::Receiver<crate::skills::Report>,
        JoinHandle<()>,
    )>,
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
    pub fn execute(&mut self, effect: Effect) -> Option<Action> {
        match effect {
            Effect::Skills(job) => {
                if let Some((_, task)) = self.setup.take() {
                    task.abort();
                }
                if job != crate::skills::Job::Cancel {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let task = tokio::spawn(async move {
                        let _ = tx.send(crate::skills::execute(job).await);
                    });
                    self.setup = Some((rx, task));
                }
            }
            Effect::SaveProjectDefault(settings, role, id) => {
                let result = settings.try_write_default(role, &id);
                return Some(Action::ProjectDefaultSaved(role, id, result));
            }
            Effect::SaveProfile(save) => return Some(Action::ProfileSaved(save.write())),
            Effect::CaptureBaseline => return Some(Action::BaselineCaptured(git_head())),
            Effect::StartAgent { request, profile } => self.start(request, profile),
            Effect::CancelAgent => self.cancel(),
        }
        None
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

    fn cancel(&self) {
        if let Some(active) = &self.active {
            // A full queue already contains a cancellation request.
            let _ = active.commands.try_send(AgentCommand::Cancel);
        }
    }

    pub fn next_action(&mut self) -> Option<Action> {
        if let Some((rx, _)) = &mut self.setup {
            use tokio::sync::oneshot::error::TryRecvError;
            let result = match rx.try_recv() {
                Ok(report) => report,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Closed) => crate::skills::Report::interrupted(),
            };
            self.setup = None;
            return Some(Action::Skills(crate::skills::Action::Report(result)));
        }
        let active = self.active.as_mut()?;
        let role = active.role;
        let event = match active.events.try_recv() {
            Ok(event) => event,
            Err(mpsc::error::TryRecvError::Empty) => return None,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                AgentEvent::Failed("Agent task stopped without a final event".into())
            }
        };
        if matches!(
            event,
            AgentEvent::Completed | AgentEvent::Cancelled | AgentEvent::Failed(_)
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
