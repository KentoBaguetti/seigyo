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
        events.push(AgentEvent::Activity(describe_event(&json)));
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

fn describe_event(json: &Value) -> String {
    let event_type = json["type"].as_str().unwrap_or("unknown");

    match event_type {
        "thread.started" => "Thread started".to_string(),

        "turn.started" => "Agent is working...".to_string(),

        "turn.completed" => "Agent turn completed".to_string(),

        "turn.failed" => "Agent turn failed".to_string(),

        "item.started" | "item.updated" | "item.completed" => {
            let item_type = json["item"]["type"].as_str().unwrap_or("unknown");

            let detail = json["item"]["command"]
                .as_str()
                .or_else(|| json["item"]["text"].as_str())
                .unwrap_or("");

            let description = if detail.is_empty() {
                item_type.to_string()
            } else {
                format!("{item_type}: {detail}")
            };

            format!("{event_type} - {description}")
        }

        "error" => {
            let message = json["message"].as_str().unwrap_or("Unknown error");

            format!("Codex error: {message}")
        }

        _ => event_type.to_string(),
    }
}

#[cfg(test)]
#[path = "tests/codex_tests.rs"]
mod tests;
