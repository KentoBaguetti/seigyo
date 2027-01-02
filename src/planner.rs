use crate::{
    consts::PLANNER_INSTRUCTIONS,
    event::{AgentEvent, PlannerRequest},
    session::{AgentSession, Timer},
};
use seigyo::queue::TaskSpec;
use serde_json::{Value, json};

const MAX_STDERR_LINES: usize = 5;

/// Bounds the replayed messages so that a long chat cannot fill the model context.
const MAX_HISTORY_BYTES: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEntry {
    User(String),
    Planner(String),
    Draft(TaskSpec),
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub spec: TaskSpec,
    pub coder_profile: String,
    pub reviewer_profile: String,
}

/// One planning conversation. It exists only in memory, and each turn replays it to Codex.
pub struct PlannerSession {
    pub agent: AgentSession,
    pub chat: Vec<ChatEntry>,
    pub draft: Option<Draft>,
    /// Changes when a new idea replaces the chat, so views can discard cached rows.
    pub generation: usize,
    replied: bool,
    /// Codex also writes routine warnings here, so the chat shows these lines only on failure.
    stderr: Vec<String>,
    reset_when_stopped: bool,
    cleanup_pending: bool,
    history_trimmed: bool,
}

impl PlannerSession {
    pub fn new() -> Self {
        let mut agent = AgentSession::new();
        agent.activity.clear();
        Self {
            agent,
            chat: Vec::new(),
            draft: None,
            generation: 0,
            replied: false,
            stderr: Vec::new(),
            reset_when_stopped: false,
            cleanup_pending: false,
            history_trimmed: false,
        }
    }

    pub fn is_running(&self) -> bool {
        self.agent.is_running()
    }

    /// Processes from the last turn can remain. No new turn starts until they are gone.
    pub fn cleanup_pending(&self) -> bool {
        self.cleanup_pending
    }

    pub fn start_turn(&mut self, message: String) -> PlannerRequest {
        self.agent.timer = Timer::default();
        self.agent.begin_turn();
        self.replied = false;
        self.stderr.clear();
        let (messages, omitted) = self.history();
        if omitted > 0 && !self.history_trimmed {
            self.history_trimmed = true;
            self.notice(
                "This chat is long. The Planner no longer sees the oldest messages.".into(),
            );
        }
        let conversation = json!({
            "messages": messages,
            "omitted_messages": omitted,
            "current_draft": self.draft.as_ref().map(|draft| &draft.spec),
            "message": message,
        });
        self.chat.push(ChatEntry::User(message));
        PlannerRequest {
            prompt: format!("{PLANNER_INSTRUCTIONS}\nConversation:\n{conversation}"),
        }
    }

    /// Returns the newest messages that fit, oldest first, and the number left out.
    fn history(&self) -> (Vec<Value>, usize) {
        let all = self
            .chat
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::User(text) => Some(("developer", text)),
                ChatEntry::Planner(text) => Some(("planner", text)),
                ChatEntry::Draft(_) | ChatEntry::Notice(_) => None,
            })
            .collect::<Vec<_>>();
        let mut bytes = 0;
        let mut kept = all
            .iter()
            .rev()
            .take_while(|(_, text)| {
                bytes += text.len();
                bytes <= MAX_HISTORY_BYTES
            })
            .map(|(role, text)| json!({"role": role, "text": text}))
            .collect::<Vec<_>>();
        kept.reverse();
        let omitted = all.len() - kept.len();
        (kept, omitted)
    }

    /// Starts a new idea. Returns true if the caller must cancel the running turn first.
    /// The reset also waits for a pending cleanup.
    pub fn new_idea(&mut self) -> bool {
        if self.is_running() {
            self.reset_when_stopped = true;
            self.agent.activity = "Stopping before a new idea…".into();
            return true;
        }
        if self.cleanup_pending {
            self.reset_when_stopped = true;
            return false;
        }
        self.reset();
        false
    }

    fn reset(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Self::new()
        };
    }

    /// `profiles` holds the Coder and Reviewer IDs that a first draft inherits.
    pub fn handle_event(&mut self, event: AgentEvent, profiles: (&str, &str)) {
        if matches!(event, AgentEvent::StopConfirmed) {
            self.cleanup_pending = false;
            if self.reset_when_stopped {
                self.reset();
            } else {
                self.notice("Planner processes stopped. You can send a message.".into());
            }
            return;
        }
        if matches!(event, AgentEvent::UnconfirmedStop(_)) {
            self.cleanup_pending = true;
        }
        if self.reset_when_stopped && !self.cleanup_pending {
            if matches!(
                event,
                AgentEvent::Completed | AgentEvent::Cancelled | AgentEvent::Failed(_)
            ) {
                self.reset();
            }
            return;
        }
        if let AgentEvent::Activity(text) = &event
            && let Some(line) = text.strip_prefix("stderr: ")
        {
            if self.stderr.len() == MAX_STDERR_LINES {
                self.stderr.remove(0);
            }
            self.stderr.push(line.to_owned());
            return;
        }
        if matches!(
            event,
            AgentEvent::Failed(_) | AgentEvent::UnconfirmedStop(_)
        ) {
            for line in std::mem::take(&mut self.stderr) {
                self.notice(format!("stderr: {line}"));
            }
        }
        let notice = match &event {
            AgentEvent::PlannerReply(message) => {
                self.receive(message, profiles);
                None
            }
            AgentEvent::Activity(text) if is_error(text) => Some(text.clone()),
            AgentEvent::Failed(reason) => Some(reason.clone()),
            AgentEvent::UnconfirmedStop(reason) => {
                Some(format!("{reason} Seigyo keeps trying to stop it."))
            }
            AgentEvent::Cancelled => Some("Planner cancelled.".into()),
            AgentEvent::Completed if !self.replied => {
                Some("Planner finished without a reply; draft unchanged.".into())
            }
            _ => None,
        };
        self.agent.handle_event(event);
        if let Some(text) = notice {
            self.notice(text);
        }
    }

    fn receive(&mut self, message: &str, (coder, reviewer): (&str, &str)) {
        self.replied = true;
        let (reply, draft) = parse_planner_json(message);
        self.chat.push(ChatEntry::Planner(reply));
        match draft {
            DraftUpdate::Unchanged => {}
            DraftUpdate::Invalid(reason) => self.notice(reason.into()),
            DraftUpdate::Set(spec) => {
                if self.draft.as_ref().is_some_and(|draft| draft.spec == spec) {
                    return;
                }
                self.chat.push(ChatEntry::Draft(spec.clone()));
                match &mut self.draft {
                    // Keep the profiles that belong to this idea.
                    Some(draft) => draft.spec = spec,
                    None => {
                        self.draft = Some(Draft {
                            spec,
                            coder_profile: coder.to_owned(),
                            reviewer_profile: reviewer.to_owned(),
                        })
                    }
                }
            }
        }
    }

    fn notice(&mut self, text: String) {
        let text = text.trim_start_matches("! ").to_owned();
        let entry = ChatEntry::Notice(text);
        if self.chat.last() != Some(&entry) {
            self.chat.push(entry);
        }
    }
}

/// A failed search command is normal research, so its exit code stays out of the chat.
fn is_error(activity: &str) -> bool {
    activity.starts_with("! ") && !activity.starts_with("! Exit ")
}

#[derive(Debug, PartialEq, Eq)]
pub enum DraftUpdate {
    Unchanged,
    Set(TaskSpec),
    Invalid(&'static str),
}

pub fn parse_planner_json(message: &str) -> (String, DraftUpdate) {
    const MALFORMED: &str = "Planner reply was not valid JSON; draft unchanged.";
    const OMITTED: &str = "Planner reply omitted draft_spec; draft unchanged.";
    const INCOMPLETE: &str = "Planner draft was incomplete or invalid; draft unchanged.";
    let parsed = serde_json::from_str::<Value>(message).ok();
    let Some((json, reply)) = parsed.as_ref().and_then(|json| {
        let reply = json["reply"].as_str()?;
        (!reply.trim().is_empty()).then_some((json, reply))
    }) else {
        return (message.to_owned(), DraftUpdate::Invalid(MALFORMED));
    };
    let draft = match json.get("draft_spec") {
        None => DraftUpdate::Invalid(OMITTED),
        Some(Value::Null) => DraftUpdate::Unchanged,
        Some(value) => clean_spec(value).map_or(DraftUpdate::Invalid(INCOMPLETE), DraftUpdate::Set),
    };
    (reply.trim().to_owned(), draft)
}

fn clean_spec(value: &Value) -> Option<TaskSpec> {
    let spec = serde_json::from_value::<TaskSpec>(value.clone()).ok()?;
    let title = spec.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let goal = spec.goal.trim().to_owned();
    let criteria = spec
        .acceptance_criteria
        .iter()
        .map(|item| item.trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();
    // A NUL byte cannot reach Codex as a command argument.
    let has_nul = [&title, &goal]
        .into_iter()
        .chain(&criteria)
        .any(|text| text.contains('\0'));
    (!title.is_empty() && !goal.is_empty() && !has_nul)
        .then(|| TaskSpec::new(title, goal, criteria))
}

#[cfg(test)]
#[path = "tests/planner_tests.rs"]
mod tests;
