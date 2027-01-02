use crate::launch::LaunchProfile;
use std::{
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default, Debug, Clone)]
pub struct Timer {
    started: Option<Instant>,
    elapsed: Duration,
}

impl Timer {
    pub fn start(&mut self) {
        self.started.get_or_insert_with(Instant::now);
    }
    pub fn stop(&mut self) {
        if let Some(start) = self.started.take() {
            self.elapsed += start.elapsed();
        }
    }
    pub fn elapsed(&self) -> Duration {
        self.elapsed + self.started.map_or(Duration::ZERO, |start| start.elapsed())
    }
    pub fn label(&self) -> String {
        let secs = self.elapsed().as_secs();
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

use crate::{
    event::AgentEvent,
    usage::{ProcessUsage, TokenUsage},
    workflow::ReviewRecord,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub enum LogEntry {
    Text(String),
    Review(Rc<ReviewRecord>),
}

#[derive(Debug, Clone)]
pub struct AgentSession {
    pub state: AgentState,
    pub thread_id: Option<String>,
    profile: Option<Arc<LaunchProfile>>,
    fresh: bool,
    pub activity: String,
    pub timer: Timer,
    pub raw: Vec<String>,
    pub logs: Vec<LogEntry>,
    pub first_log: usize,
    pub first_raw: usize,
    pub tokens: TokenUsage,
    pub process: Option<ProcessUsage>,
}

impl AgentSession {
    pub fn new() -> Self {
        Self {
            state: AgentState::Idle,
            thread_id: None,
            profile: None,
            fresh: false,
            activity: "Waiting for a task".to_string(),
            timer: Timer::default(),
            raw: vec![],
            logs: Vec::new(),
            first_log: 0,
            first_raw: 0,
            tokens: TokenUsage::default(),
            process: None,
        }
    }

    pub fn select_profile(&mut self, profile: Arc<LaunchProfile>) {
        if self.profile.as_ref().is_some_and(|old| old != &profile) {
            self.thread_id = None;
        }
        self.profile = Some(profile);
    }

    pub fn profile_id(&self) -> Option<&str> {
        self.profile.as_deref().map(|profile| profile.id.as_str())
    }

    pub fn begin_turn(&mut self) {
        self.fresh = self.thread_id.is_none();
        self.timer.start();
        self.activity = "Starting Codex…".into();
        self.state = AgentState::Running;
    }

    pub fn is_running(&self) -> bool {
        self.state == AgentState::Running
    }
    pub fn reset_request(&mut self) {
        self.state = AgentState::Idle;
        self.timer = Timer::default();
        self.tokens = TokenUsage::default();
        self.activity = "Waiting for coder".into();
        self.log("── New request ──");
    }

    pub fn log(&mut self, text: &str) {
        let entry = if self.timer.started.is_some() {
            format!("{}  {text}", self.timer.label())
        } else {
            text.to_owned()
        };
        self.append_log(LogEntry::Text(entry));
    }

    pub fn append_log(&mut self, entry: LogEntry) {
        Self::append(&mut self.logs, &mut self.first_log, entry);
    }

    fn append<T>(entries: &mut Vec<T>, first: &mut usize, entry: T) {
        if entries.len() == 100 {
            entries.remove(0);
            *first += 1;
        }
        entries.push(entry);
    }

    pub fn handle_event(&mut self, event: AgentEvent) {
        if self.fresh
            && matches!(
                event,
                AgentEvent::Failed(_) | AgentEvent::Cancelled | AgentEvent::UnconfirmedStop(_)
            )
        {
            self.thread_id = None;
        }
        match event {
            AgentEvent::Started => {
                self.state = AgentState::Running;
                self.activity = "Codex started".to_string();
                self.append_log(LogEntry::Text("Agent started".into()));
            }

            AgentEvent::Raw(mut line) => {
                if line.len() > 16384 {
                    line.truncate(line.floor_char_boundary(16384));
                    line.push('…');
                }
                Self::append(&mut self.raw, &mut self.first_raw, line);
            }
            AgentEvent::Activity(msg) => {
                if matches!(msg.as_str(), "Thread started" | "Agent turn completed") {
                    return;
                }
                self.activity = msg.clone();
                self.log(&msg);
            }

            AgentEvent::Completed => {
                self.fresh = false;
                self.state = AgentState::Completed;
                self.process = None;
                if self.activity == "Codex started" {
                    self.activity = "Finished without a summary".into();
                }
                self.log("Agent completed");
            }

            AgentEvent::Failed(err) | AgentEvent::UnconfirmedStop(err) => {
                self.state = AgentState::Failed;
                self.process = None;
                self.activity = err.clone();
                self.log(&format!("! {err}"));
            }

            AgentEvent::ThreadStarted(id) => {
                self.state = AgentState::Running;
                self.thread_id = Some(id);
            }

            AgentEvent::Cancelled => {
                self.state = AgentState::Cancelled;
                self.activity = "Stopped by user".into();
                self.process = None;
                self.log("Cancelled by user");
            }

            AgentEvent::ReviewReady(_)
            | AgentEvent::PlannerReply(_)
            | AgentEvent::StopConfirmed => {}

            AgentEvent::TokensUsed(usage) => {
                self.tokens += usage;
            }

            AgentEvent::ProcessSampled(usage) => {
                self.process = Some(usage);
            }
        }
        if self.state != AgentState::Running {
            self.timer.stop();
        }
    }
}

#[cfg(test)]
#[path = "tests/session_tests.rs"]
mod tests;
