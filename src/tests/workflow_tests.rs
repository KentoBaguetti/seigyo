use super::*;
use crate::{
    app::{Action, App, Effect},
    event::{AgentEvent, AgentRequest, AgentRole},
};
use AgentEvent::*;
use AgentRole::*;

fn finish(app: &mut App, verdict: &str) -> Option<AgentRequest> {
    send(app, Reviewer, ReviewReady(verdict.into()));
    send(app, Reviewer, Completed)
}
const CHANGES: &str = r#"{"verdict":"CHANGES_REQUESTED","findings":"Missing test"}"#;
const PASS: &str = r#"{"verdict":"PASS","findings":""}"#;

#[test]
fn empty_manual_review_never_reuses_a_verdict() {
    for old in [PASS, CHANGES] {
        let mut app = App::new();
        app.update(Action::ManualReview);
        finish(&mut app, old);
        app.update(Action::ManualReview);
        assert_eq!(app.workflow.status, WorkflowStatus::Running);
        assert!(send(&mut app, Reviewer, Completed).is_none());
        assert_eq!(app.workflow.status, WorkflowStatus::NeedsManualAttention);
        assert!(!app.can_revise());
        assert!(app.workflow.notice.unwrap().contains("No valid"));
    }
}

fn coding() -> App {
    let mut app = App::new();
    app.input.insert("fix parser");
    app.update(Action::PromptSubmitted);
    app.update(Action::BaselineCaptured(Some("abc".into())));
    send(&mut app, Coder, ThreadStarted("same".into()));
    assert_eq!(send(&mut app, Coder, Completed).unwrap().role, Reviewer);
    app
}

#[test]
fn cancellation_on_either_review_stops_the_workflow() {
    for second in [false, true] {
        let mut app = coding();
        if second {
            finish(&mut app, CHANGES);
            send(&mut app, Coder, Completed);
        }
        send(&mut app, Reviewer, Cancelled);
        assert_eq!(app.workflow.status, WorkflowStatus::Idle);
        assert_eq!(app.reviewer.state, AgentState::Cancelled);
        assert!(!app.busy() && !app.can_revise());
        assert!(app.workflow.notice.is_none());
    }
}

#[test]
fn one_automatic_revision_then_manual_revision_and_pass() {
    let mut app = coding();
    let launch = finish(&mut app, CHANGES).unwrap();
    assert_eq!(launch.thread_id.as_deref(), Some("same"));
    assert!(launch.prompt.contains("Missing test"));
    assert_eq!(app.workflow.notice.as_deref(), Some("Missing test"));
    send(&mut app, Coder, Completed);
    assert!(finish(&mut app, CHANGES).is_none());
    assert_eq!(app.workflow.status, WorkflowStatus::ChangesStillRequested);
    assert!(app.update(Action::ManualRevision).is_some());
    assert_eq!(app.workflow.revision_count, 1);
    send(&mut app, Coder, Completed);
    finish(&mut app, PASS);
    assert!(app.workflow.notice.is_none() && !app.can_revise());
    assert_eq!(app.workflow.status, WorkflowStatus::Passed);
}

fn send(app: &mut App, role: AgentRole, event: AgentEvent) -> Option<AgentRequest> {
    match app.update(Action::Agent(role, event)) {
        Some(Effect::StartAgent { request: req, .. }) => Some(req),
        None => None,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn f2_retries_unusable_task_reviews_with_the_original_scope() {
    let mut app = coding();
    for response in ["not JSON", r#"{"verdict":"UNKNOWN","findings":""}"#] {
        assert!(finish(&mut app, response).is_none());
        let Some(Effect::StartAgent { request: retry, .. }) = app.update(Action::ManualReview)
        else {
            panic!("expected a reviewer")
        };
        assert_eq!(retry.role, Reviewer);
        assert!(retry.prompt.contains("Original coding request: fix parser"));
        assert!(retry.prompt.contains("Baseline git commit hash: abc"));
    }
    finish(&mut app, PASS);
    assert_eq!(app.workflow.status, WorkflowStatus::Passed);
}

#[test]
fn diff_review_cannot_approve_or_automatically_resume_an_unreviewable_task() {
    for event in [Failed("Build failed".into()), Cancelled, Completed] {
        let mut app = App::new();
        app.input.insert("Implement export");
        app.update(Action::PromptSubmitted);
        app.update(Action::BaselineCaptured(None));
        send(&mut app, Coder, ThreadStarted("coder".into()));
        let reusable = matches!(event, Completed);
        send(&mut app, Coder, event);
        for result in [PASS, CHANGES] {
            app.update(Action::ManualReview);
            assert!(finish(&mut app, result).is_none());
            assert_ne!(app.workflow.status, WorkflowStatus::Passed);
            assert_eq!(app.workflow.revision_count, 0);
            assert_eq!(app.can_revise(), reusable && result == CHANGES);
        }
    }
}

#[test]
fn review_history_survives_revision_and_resets_on_new_request() {
    let mut app = coding();
    send(&mut app, Reviewer, ReviewReady(CHANGES.into()));
    assert!(app.workflow.history.is_empty());
    assert_eq!(send(&mut app, Reviewer, Completed).unwrap().role, Coder);
    send(&mut app, Coder, Completed);
    finish(&mut app, PASS);
    let history = &app.workflow.history;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].number, 1);
    assert_eq!(history[0].scope, ReviewScope::Task);
    assert_eq!(history[0].result.as_ref().unwrap().findings, "Missing test");
    assert_eq!(history[1].number, 2);
    assert_eq!(history[1].result.as_ref().unwrap().verdict, "PASS");
    app.input.insert("another request");
    app.update(Action::PromptSubmitted);
    assert!(app.workflow.history.is_empty());
}

#[test]
fn only_successful_reviewer_exits_record_results_and_invalid_responses_have_reasons() {
    let mut app = App::new();
    for event in [Failed("exit 1".into()), Cancelled] {
        app.update(Action::ManualReview);
        send(&mut app, Reviewer, ReviewReady(PASS.into()));
        send(&mut app, Reviewer, event);
        assert!(app.workflow.history.is_empty());
    }
    for (raw, reason) in [
        ("", "Empty reviewer response"),
        ("{", "Invalid JSON response"),
        ("{}", "Expected string fields"),
        (r#"["PASS",""]"#, "Expected a JSON object"),
        (
            r#"{"verdict":"OTHER","findings":""}"#,
            "Unknown review verdict",
        ),
        (
            r#"{"verdict":"CHANGES_REQUESTED","findings":" "}"#,
            "Missing findings",
        ),
    ] {
        app.update(Action::ManualReview);
        assert!(finish(&mut app, raw).is_none());
        let record = app.workflow.history.last().unwrap();
        assert_eq!(record.scope, ReviewScope::Diff);
        assert!(record.result.as_ref().unwrap_err().contains(reason));
        assert!(app.workflow.visible_notice().unwrap().contains(reason));
        assert!(!app.can_revise());
    }
}

#[test]
fn manual_revision_sends_only_the_review_fields_visible_in_details() {
    let raw = r#"{"notes":"HIDDEN_MARKER","findings":"Add \"parser\" test\nCheck input","verdict":"CHANGES_REQUESTED"}"#;
    for scope in [ReviewScope::Task, ReviewScope::Diff] {
        let mut app = if scope == ReviewScope::Task {
            let mut app = coding();
            let automatic = finish(&mut app, raw).unwrap();
            assert!(
                automatic
                    .prompt
                    .contains("Add \"parser\" test\nCheck input")
            );
            assert!(!automatic.prompt.contains("HIDDEN_MARKER"));
            send(&mut app, Coder, Completed);
            app
        } else {
            let mut app = coding();
            finish(&mut app, PASS);
            app.input.insert("fix parser");
            app.update(Action::PromptSubmitted);
            app.update(Action::BaselineCaptured(Some("abc".into())));
            send(&mut app, Coder, ThreadStarted("same".into()));
            send(&mut app, Coder, Failed("Build failed".into()));
            app.update(Action::ManualReview);
            app
        };
        assert!(finish(&mut app, raw).is_none());
        let record = app.workflow.history.last().unwrap();
        assert_eq!(record.scope, scope);
        let shown = serde_json::to_value(record.result.as_ref().unwrap()).unwrap();
        assert_eq!(
            shown,
            serde_json::json!({
                "verdict":"CHANGES_REQUESTED", "findings":"Add \"parser\" test\nCheck input"
            })
        );
        let Some(Effect::StartAgent { request, .. }) = app.update(Action::ManualRevision) else {
            panic!("F3 did not start the coder");
        };
        assert_eq!(request.role, Coder);
        assert!(!request.prompt.contains("HIDDEN_MARKER"));
        let (_, payload) = request.prompt.split_once("\n\n").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(payload).unwrap(),
            shown
        );
        assert!(!app.workflow.has_findings());
    }
}
