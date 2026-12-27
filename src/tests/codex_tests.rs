use super::*;
use serde_json::json;

#[test]
fn parse_turn_usage_reads_all_fields() {
    let event = json!({
        "type": "turn.completed",
        "usage": { "input_tokens": 1200, "cached_input_tokens": 800, "output_tokens": 300 }
    });
    assert_eq!(
        parse_turn_usage(&event),
        Some(TokenUsage {
            input: 1200,
            cached_input: 800,
            output: 300
        })
    );
}

#[test]
fn parse_turn_usage_defaults_missing_fields_to_zero() {
    let event = json!({ "type": "turn.completed", "usage": { "output_tokens": 42 } });
    assert_eq!(
        parse_turn_usage(&event),
        Some(TokenUsage {
            input: 0,
            cached_input: 0,
            output: 42
        })
    );
}

#[test]
fn parse_turn_usage_is_none_without_usage() {
    assert_eq!(parse_turn_usage(&json!({ "type": "turn.completed" })), None);
    assert_eq!(
        parse_turn_usage(&json!({ "type": "turn.completed", "usage": 5 })),
        None
    );
}

#[test]
fn sandbox_and_resume_arguments_follow_the_role_and_thread() {
    for (role, sandbox) in [
        (AgentRole::Coder, "workspace-write"),
        (AgentRole::Reviewer, "read-only"),
    ] {
        let mut expected = vec![
            "exec",
            "--json",
            "--model",
            "gpt-6.1-terra",
            "--sandbox",
            sandbox,
            "--skip-git-repo-check",
        ];
        expected.push("new prompt");
        assert_eq!(args(role, "new prompt".into(), None), expected);
        expected.pop();
        expected.extend(["resume", "thread-id", "follow-up"]);
        assert_eq!(
            args(role, "follow-up".into(), Some("thread-id".into())),
            expected
        );
    }
}

#[test]
fn decoder_preserves_event_order_and_delta_per_process() {
    let mut decoder = Decoder::new(AgentRole::Reviewer);
    assert!(decoder.decode("invalid JSON").is_empty());
    assert!(matches!(
        decoder.decode(r#"{"type":"thread.started","thread_id":"abc"}"#).as_slice(),
        [AgentEvent::ThreadStarted(id), AgentEvent::Activity(msg)]
            if id == "abc" && msg == "Thread started"
    ));

    let line = r#"{"type":"turn.completed","usage":{"input_tokens":12}}"#;
    assert!(matches!(
        decoder.decode(line).as_slice(),
        [AgentEvent::TokensUsed(usage), AgentEvent::Activity(msg)]
            if usage.input == 12 && msg == "Agent turn completed"
    ));
    assert!(matches!(
        decoder.decode(line).first(),
        Some(AgentEvent::TokensUsed(usage)) if usage.input == 0
    ));
    assert!(matches!(
        Decoder::new(AgentRole::Reviewer).decode(line).first(),
        Some(AgentEvent::TokensUsed(usage)) if usage.input == 12
    ));
}

#[test]
fn only_completed_agent_messages_can_become_a_review() {
    let mut decoder = Decoder::new(AgentRole::Reviewer);
    for line in [
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"first"}}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"last"}}"#,
        r#"{"type":"item.updated","item":{"type":"agent_message","text":"draft"}}"#,
        r#"{"type":"item.completed","item":{"type":"command_execution","command":"ls"}}"#,
    ] {
        decoder.decode(line);
    }
    assert!(matches!(decoder.review(), Some(AgentEvent::ReviewReady(msg)) if msg == "last"));

    let mut coder = Decoder::new(AgentRole::Coder);
    coder.decode(r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#);
    assert!(coder.review().is_none());
    assert!(Decoder::new(AgentRole::Reviewer).review().is_none());
}

#[test]
fn malformed_final_message_cannot_reuse_a_previous_result() {
    let mut decoder = Decoder::new(AgentRole::Reviewer);
    let proposal = json!({"type":"item.completed","item":{"type":"agent_message","text":r#"{"verdict":"PASS","findings":""}"#}});
    decoder.decode(&proposal.to_string());
    decoder.decode(r#"{"type":"item.completed","item":{"type":"agent_message","text":null}}"#);
    assert!(decoder.review().is_none());
}

#[test]
fn option_like_prompts_are_literal_on_fresh_and_resumed_threads() {
    for thread in [None, Some("thread".into())] {
        for prompt in ["--help", "-V", "--sandbox danger-full-access"] {
            let argv = args(AgentRole::Coder, prompt.into(), thread.clone());
            assert!(argv.ends_with(&["--".into(), prompt.into()]));
        }
    }
}
