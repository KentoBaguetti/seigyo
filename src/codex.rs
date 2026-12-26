use serde_json::Value;

use crate::{
    event::{AgentEvent, AgentRole},
    usage::{TokenUsage, new_tokens},
};

pub(super) fn args(role: AgentRole, prompt: String, thread_id: Option<String>) -> Vec<String> {
    let sandbox = match role {
        AgentRole::Coder => "workspace-write",
        AgentRole::Reviewer => "read-only",
    };
    let mut args = vec![
        "exec".into(),
        "--json".into(),
        "--model".into(),
        "gpt-6.1-terra".into(),
        "--sandbox".into(),
        sandbox.into(),
        "--skip-git-repo-check".into(),
    ];
    if let Some(id) = thread_id {
        args.extend(["resume".into(), id]);
    }
    args.push(prompt);
    args
}

/// Each Codex process starts its own cumulative token report, even on resume.
#[derive(Default)]
pub(super) struct Decoder {
    reported: TokenUsage,
    latest_message: Option<String>,
}

impl Decoder {
    pub(super) fn decode(&mut self, line: &str) -> Vec<AgentEvent> {
        let Ok(json) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let mut events = Vec::with_capacity(2);
        match json["type"].as_str() {
            Some("thread.started") => {
                if let Some(id) = json["thread_id"].as_str() {
                    events.push(AgentEvent::ThreadStarted(id.to_owned()));
                }
            }
            Some("turn.completed") => {
                if let Some(usage) = parse_turn_usage(&json) {
                    events.push(AgentEvent::TokensUsed(new_tokens(
                        &mut self.reported,
                        usage,
                    )));
                }
            }
            Some("item.completed") if json["item"]["type"] == "agent_message" => {
                if let Some(text) = json["item"]["text"].as_str() {
                    self.latest_message = Some(text.to_owned());
                }
            }
            _ => {}
        }
        if let Some(msg) = describe_event(&json) {
            events.push(AgentEvent::Activity(msg));
        }
        events
    }

    /// Publish a verdict only after a successful reviewer exit.
    pub(super) fn review(self, role: AgentRole) -> Option<AgentEvent> {
        match role {
            AgentRole::Reviewer => self.latest_message.map(AgentEvent::ReviewReady),
            AgentRole::Coder => None,
        }
    }
}

/// Reads the token usage from a Codex `turn.completed` event. Missing fields count as zero.
///
/// Parameters:
///   - json: &Value, the parsed JSON event
///
/// Returns:
///   - Option<TokenUsage>: the usage, or None when the event has no `usage` object
fn parse_turn_usage(json: &Value) -> Option<TokenUsage> {
    let usage = json.get("usage")?.as_object()?;
    let field = |name| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
    Some(TokenUsage {
        input: field("input_tokens"),
        cached_input: field("cached_input_tokens"),
        output: field("output_tokens"),
    })
}

fn describe_event(json: &Value) -> Option<String> {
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
                match serde_json::from_str::<crate::workflow::Review>(text) {
                    Ok(review) if review.verdict == "PASS" => {
                        "Review submitted · awaiting exit".into()
                    }
                    Ok(review) if review.verdict == "CHANGES_REQUESTED" => {
                        format!("! {}", review.findings)
                    }
                    _ => text.to_owned(),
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
        assert_eq!(describe_event(&command).unwrap(), "! Exit 1 · cargo test");
        let review = json!({"type":"item.completed","item":{"type":"agent_message","text":r#"{"verdict":"CHANGES_REQUESTED","findings":"Fix parser"}"#}});
        assert_eq!(describe_event(&review).unwrap(), "! Fix parser");
        assert_eq!(
            describe_event(&json!({"type":"turn.completed"})).as_deref(),
            Some("Agent turn completed")
        );
    }
}

#[cfg(test)]
#[path = "tests/codex_tests.rs"]
mod tests;
