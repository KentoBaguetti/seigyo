use super::*;

#[test]
fn usage_accumulates_tokens_and_drops_process_when_done() {
    let mut session = AgentSession::new();
    session.handle_event(AgentEvent::Started);
    session.handle_event(AgentEvent::TokensUsed(TokenUsage {
        input: 1000,
        cached_input: 600,
        output: 200,
    }));
    session.handle_event(AgentEvent::ProcessSampled(ProcessUsage {
        cpu_percent: 12.5,
        rss_kib: 4096,
    }));
    session.handle_event(AgentEvent::TokensUsed(TokenUsage {
        input: 500,
        cached_input: 100,
        output: 50,
    }));

    assert_eq!(
        session.tokens,
        TokenUsage {
            input: 1500,
            cached_input: 700,
            output: 250
        }
    );
    assert_eq!(
        session.process,
        Some(ProcessUsage {
            cpu_percent: 12.5,
            rss_kib: 4096
        })
    );
    assert_eq!(session.activity, "Codex started");
    assert!(matches!(session.logs.as_slice(), [LogEntry::Text(text)] if text == "Agent started"));

    session.handle_event(AgentEvent::Completed);

    assert_eq!(session.process, None);
    assert_eq!(
        session.tokens,
        TokenUsage {
            input: 1500,
            cached_input: 700,
            output: 250
        }
    );
}

#[test]
fn keeps_the_last_hundred_log_entries() {
    let mut session = AgentSession::new();
    for i in 0..104 {
        session.handle_event(AgentEvent::Activity(i.to_string()));
    }
    assert_eq!(session.logs.len(), 100);
    assert!(matches!(&session.logs[0], LogEntry::Text(text) if text == "4"));
    assert!(matches!(&session.logs[99], LogEntry::Text(text) if text == "103"));
}

#[test]
fn failure_and_cancellation_clear_only_live_readings() {
    for event in [AgentEvent::Failed("error".into()), AgentEvent::Cancelled] {
        let mut session = AgentSession::new();
        session.handle_event(AgentEvent::ThreadStarted("thread".into()));
        session.handle_event(AgentEvent::TokensUsed(TokenUsage {
            input: 8,
            ..Default::default()
        }));
        session.handle_event(AgentEvent::ProcessSampled(ProcessUsage {
            cpu_percent: 2.0,
            rss_kib: 32,
        }));
        session.handle_event(event);
        assert!(!session.is_running());
        assert_eq!(session.thread_id.as_deref(), Some("thread"));
        assert_eq!(session.tokens.input, 8);
        assert_eq!(session.process, None);
    }
}
