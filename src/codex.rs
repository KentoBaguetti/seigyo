use serde_json::Value;

use crate::{
    event::{AgentEvent, AgentRole, ProcessRole},
    usage::{TokenUsage, new_tokens},
};

const MODEL: &str = "gpt-6.1-terra";

/// The Planner prompt arrives on stdin. `--ephemeral` keeps Codex from saving the conversation.
pub(super) fn planner_args() -> [&'static str; 9] {
    [
        "exec",
        "--ephemeral",
        "--json",
        "--model",
        MODEL,
        "--sandbox",
        "read-only",
        "--skip-git-repo-check",
        "-",
    ]
}

pub(super) fn args(role: AgentRole, prompt: String, thread_id: Option<String>) -> Vec<String> {
    let sandbox = match role {
        AgentRole::Coder => "workspace-write",
        AgentRole::Reviewer => "read-only",
    };
    let mut args = vec![
        "exec".into(),
        "--json".into(),
        "--model".into(),
        MODEL.into(),
        "--sandbox".into(),
        sandbox.into(),
        "--skip-git-repo-check".into(),
    ];
    if let Some(id) = thread_id {
        args.extend(["resume".into(), id]);
    }
    if prompt.starts_with('-') {
        args.push("--".into());
    }
    args.push(prompt);
    args
}

pub(super) struct Decoder {
    role: ProcessRole,
    reported: TokenUsage,
    latest_message: Option<String>,
    pub turn_completed: bool,
    /// Codex reported the end of its turn, as a success or a failure.
    pub turn_ended: bool,
}

impl Decoder {
    pub(super) fn new(role: impl Into<ProcessRole>) -> Self {
        Self {
            role: role.into(),
            reported: TokenUsage::default(),
            latest_message: None,
            turn_completed: false,
            turn_ended: false,
        }
    }

    pub(super) fn decode(&mut self, line: &str) -> Vec<AgentEvent> {
        let Ok(json) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut events = Vec::with_capacity(2);
        match json["type"].as_str() {
            Some("thread.started") => {
                self.turn_completed = false;
                self.turn_ended = false;
                if let Some(id) = json["thread_id"].as_str() {
                    events.push(AgentEvent::ThreadStarted(id.to_owned()));
                }
            }
            Some(event @ ("turn.started" | "turn.failed")) => {
                self.turn_completed = false;
                self.turn_ended = event == "turn.failed";
            }
            Some("turn.completed") => {
                self.turn_completed = true;
                self.turn_ended = true;
                if let Some(usage) = parse_turn_usage(&json) {
                    events.push(AgentEvent::TokensUsed(new_tokens(
                        &mut self.reported,
                        usage,
                    )));
                }
            }
            Some("item.completed")
                if self.role != AgentRole::Coder.into()
                    && json["item"]["type"] == "agent_message" =>
            {
                self.latest_message = json["item"]["text"].as_str().map(str::to_owned);
            }
            _ => {}
        }
        if let Some(msg) = describe_event(&json, self.role) {
            events.push(AgentEvent::Activity(msg));
        }
        events
    }

    /// The Reviewer verdict or Planner reply, published only after a successful exit.
    pub(super) fn final_message(self) -> Option<AgentEvent> {
        let message = self.latest_message?;
        match self.role {
            ProcessRole::Worker(AgentRole::Coder) => None,
            ProcessRole::Worker(AgentRole::Reviewer) => Some(AgentEvent::ReviewReady(message)),
            ProcessRole::Planner => Some(AgentEvent::PlannerReply(message)),
        }
    }
}

fn parse_turn_usage(json: &Value) -> Option<TokenUsage> {
    let usage = json.get("usage")?.as_object()?;
    let field = |name| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
    Some(TokenUsage {
        input: field("input_tokens"),
        cached_input: field("cached_input_tokens"),
        output: field("output_tokens"),
    })
}

fn describe_event(json: &Value, role: impl Into<ProcessRole>) -> Option<String> {
    let role = role.into();
    let item = &json["item"];
    let kind = json["type"].as_str()?;
    let completed = kind == "item.completed";
    let detail = match kind {
        "thread.started" => "Thread started".into(),
        "turn.completed" => "Agent turn completed".into(),
        "turn.started" => "Working…".into(),
        "turn.failed" => "! Turn failed".into(),
        "error" => format!("! {}", json["message"].as_str().unwrap_or("Codex error")),
        "item.started" | "item.updated" | "item.completed" => match item["type"].as_str()? {
            "command_execution" => {
                let cmd = item["command"].as_str().unwrap_or("command");
                match (completed, item["exit_code"].as_i64()) {
                    (false, _) => format!("› Running {cmd}"),
                    (true, Some(0)) => format!("✓ {cmd}"),
                    (true, Some(code)) => format!("! Exit {code} · {cmd}"),
                    _ => format!("Finished {cmd}"),
                }
            }
            "agent_message" if completed => {
                let text = item["text"].as_str()?;
                if role == ProcessRole::Planner {
                    if text.trim_start().starts_with('{') {
                        "Reply ready · awaiting exit".into()
                    } else {
                        text.to_owned()
                    }
                } else if role == AgentRole::Coder.into() {
                    text.to_owned()
                } else if text.trim_start().starts_with('{')
                    || text.contains("\"verdict\"")
                    || matches!(text.trim(), "PASS" | "CHANGES_REQUESTED")
                {
                    "Review submitted · awaiting exit".into()
                } else {
                    text.lines()
                        .map(|line| format!("Unconfirmed · {line}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "file_change" => {
                let paths = item["changes"]
                    .as_array()?
                    .iter()
                    .filter_map(|file| file["path"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let verb = if !completed {
                    "Editing"
                } else if item["status"] == "failed" {
                    "! Failed to edit"
                } else {
                    "Edited"
                };
                format!("{verb} {paths}")
            }
            "agent_message" => return None,
            name => format!(
                "{} {}",
                if completed { "Finished" } else { "Started" },
                name.replace('_', " ")
            ),
        },
        _ => return None,
    };
    Some(detail)
}

#[cfg(test)]
mod description_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_failure_and_review_messages_are_readable() {
        let command = json!({"type":"item.completed","item":{"type":"command_execution","command":"cargo test","exit_code":1}});
        assert_eq!(
            describe_event(&command, AgentRole::Coder).unwrap(),
            "! Exit 1 · cargo test"
        );
        let review = json!({"type":"item.completed","item":{"type":"agent_message","text":r#"{"verdict":"CHANGES_REQUESTED","findings":"Fix parser"}"#}});
        assert_eq!(
            describe_event(&review, AgentRole::Coder).unwrap(),
            review["item"]["text"].as_str().unwrap()
        );
        assert_eq!(
            describe_event(&review, AgentRole::Reviewer).unwrap(),
            "Review submitted · awaiting exit"
        );
        assert_eq!(
            describe_event(&json!({"type":"turn.completed"}), AgentRole::Reviewer).as_deref(),
            Some("Agent turn completed")
        );
    }
}

#[cfg(test)]
#[path = "tests/codex_tests.rs"]
mod tests;
