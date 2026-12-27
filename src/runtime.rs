use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    agent,
    app::{Action, Effect},
    event::{AgentCommand, AgentEvent, AgentRequest, AgentRole},
};

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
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
