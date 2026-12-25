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
    pub fn start(&mut self, request: AgentRequest) {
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

    pub fn cancel(&self) {
        if let Some(active) = &self.active {
            // A full queue already contains a cancellation request.
            let _ = active.commands.try_send(AgentCommand::Cancel);
        }
    }

    pub fn next_event(&mut self) -> Option<(AgentRole, AgentEvent)> {
        let event = self.active.as_mut()?.events.try_recv().ok()?;
        if matches!(
            event.1,
            AgentEvent::Completed | AgentEvent::Cancelled | AgentEvent::Failed(_)
        ) {
            self.active = None;
        }
        Some(event)
    }
}
