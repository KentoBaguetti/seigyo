use super::*;
use AgentEvent::*;
use AgentRole::*;

fn finish(app: &mut App, verdict: &str) -> Option<Launch> {
    app.on_event(Reviewer, ReviewReady(verdict.into()));
    app.on_event(Reviewer, Completed)
}
const CHANGES: &str = r#"{"verdict":"CHANGES_REQUESTED","findings":"Missing test"}"#;
const PASS: &str = r#"{"verdict":"PASS","findings":""}"#;

#[test]
fn empty_manual_review_never_reuses_a_verdict() {
    for old in [PASS, CHANGES] {
        let mut app = App::new();
        app.review();
        finish(&mut app, old);
        app.review();
        assert_eq!(app.workflow_status, WorkflowStatus::Running);
        assert!(app.on_event(Reviewer, Completed).is_none());
        assert_eq!(app.workflow_status, WorkflowStatus::NeedsManualAttention);
        assert!(!app.can_revise());
        assert!(app.notice.unwrap().contains("No valid"));
    }
}

fn coding() -> App {
    let mut app = App::new();
    app.submit("fix parser".into(), Some("abc".into()));
    app.on_event(Coder, ThreadStarted("same".into()));
    assert_eq!(app.on_event(Coder, Completed).unwrap().role, Reviewer);
    app
}

#[test]
fn cancellation_on_either_review_stops_the_workflow() {
    for second in [false, true] {
        let mut app = coding();
        if second {
            finish(&mut app, CHANGES);
            app.on_event(Coder, Completed);
        }
        app.on_event(Reviewer, Cancelled);
        assert_eq!(app.workflow_status, WorkflowStatus::Cancelled);
        assert!(!app.busy() && !app.can_revise());
        assert!(app.notice.is_none());
    }
}

#[test]
fn one_automatic_revision_then_manual_revision_and_pass() {
    let mut app = coding();
    let launch = finish(&mut app, CHANGES).unwrap();
    assert_eq!(launch.thread.as_deref(), Some("same"));
    assert!(launch.prompt.contains("Missing test"));
    assert_eq!(app.notice.as_deref(), Some("Missing test"));
    app.on_event(Coder, Completed);
    assert!(finish(&mut app, CHANGES).is_none());
    assert_eq!(app.workflow_status, WorkflowStatus::ChangesStillRequested);
    assert!(app.revise().is_some());
    assert_eq!(app.revision_count, 1);
    app.on_event(Coder, Completed);
    finish(&mut app, PASS);
    assert!(app.notice.is_none() && !app.can_revise());
    assert_eq!(app.workflow_status, WorkflowStatus::Passed);
}
