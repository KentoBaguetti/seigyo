use crate::app::{Action, Effect};
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    agent,
    event::{AgentCommand, AgentEvent, AgentRequest, AgentRole},
};

#[derive(Default)]
pub struct Runtime {
    active: Option<ActiveAgent>,
}

struct ActiveAgent {
    commands: mpsc::Sender<AgentCommand>,
    events: mpsc::Receiver<(AgentRole, AgentEvent)>,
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
            Effect::StartAgent(request) => self.start(request),
            Effect::CancelAgent => self.cancel(),
        }
        None
    }

    fn start(&mut self, request: AgentRequest) {
        debug_assert!(self.active.is_none());
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(10);
        let task = tokio::spawn(agent::run_agent(
            tx,
            rx,
            request.role,
            request.prompt,
            request.thread_id,
        ));
        self.active = Some(ActiveAgent {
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
        let (role, event) = self.active.as_mut()?.events.try_recv().ok()?;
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
