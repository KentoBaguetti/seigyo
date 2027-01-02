use super::*;

#[test]
fn launch_reserves_only_the_selected_session_and_resumes_its_thread() {
    for role in [AgentRole::Coder, AgentRole::Reviewer] {
        let mut app = App::new();
        app.coder.thread_id = Some("coder".into());
        app.reviewer.thread_id = Some("reviewer".into());
        let request = app.prepare(role, "task".into());
        assert_eq!(request.role, role);
        assert_eq!(request.prompt, "task");
        assert_eq!(
            request.thread_id.as_deref(),
            Some(if role == AgentRole::Coder {
                "coder"
            } else {
                "reviewer"
            })
        );
        assert_eq!(app.coder.is_running(), role == AgentRole::Coder);
        assert_eq!(app.reviewer.is_running(), role == AgentRole::Reviewer);
    }
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(app.update(Action::Edit(Edit::Insert(c))), None);
    }
}

fn launch(role: AgentRole, prompt: &str, thread: Option<&str>) -> Option<Effect> {
    Some(Effect::StartAgent {
        profile: App::new().profiles.get(role),
        request: AgentRequest {
            role,
            prompt: prompt.into(),
            thread_id: thread.map(str::to_owned),
        },
    })
}

fn manual_review_prompt() -> String {
    let (_, format) = crate::consts::REVIEW_INSTRUCTIONS
        .split_once("## Response format")
        .unwrap();
    assert!(format.contains("CHANGES_REQUESTED") && format.contains("PASS"));
    format!("Review the latest git diff. Do not edit files.\n{format}")
}

fn assert_busy(app: &mut App) {
    for action in [Action::ManualReview, Action::ManualRevision] {
        assert_eq!(app.update(action), None);
    }
}

#[test]
fn submission_waits_for_git_and_enqueues_next_task_while_busy() {
    let mut app = App::new();
    type_text(&mut app, " ");
    assert_eq!(app.update(Action::PromptSubmitted), None);
    type_text(&mut app, "fix ");
    app.coder.tokens.input = 1;
    app.reviewer.tokens.output = 2;
    app.workflow.revision_count = 1;
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    assert_eq!(app.coder.tokens.input, 0);
    assert_eq!(app.reviewer.tokens.output, 0);
    assert_eq!(app.workflow.revision_count, 0);
    assert!(!app.coder.is_running());
    type_text(&mut app, "next");
    assert_busy(&mut app);
    assert_eq!(
        app.update(Action::BaselineCaptured(None)),
        launch(AgentRole::Coder, " fix ", None)
    );
    assert!(app.coder.is_running());
    assert_busy(&mut app);
    assert_eq!(app.update(Action::BaselineCaptured(None)), None);
    assert_eq!(app.input.text(), "next");
    // Submitting while busy in Direct Queue enqueues Task 2 without interrupting Task 1.
    assert_eq!(app.update(Action::PromptSubmitted), None);
    assert_eq!(app.queue.len(), 2);
    assert_eq!(app.queue.tasks()[1].goal, "next");
    assert_eq!(app.queue.tasks()[1].status, TaskStatus::Queued);
}

#[test]
fn quit_keys_exit_while_idle_and_escape_always_exits() {
    for action in [Action::CancelOrQuit(CancelTarget::Worker), Action::Quit] {
        let mut app = App::new();
        assert_eq!(app.update(action), None);
        assert!(app.should_quit);
    }
    let mut app = App::new();
    assert_eq!(
        app.update(Action::ManualReview),
        launch(AgentRole::Reviewer, &manual_review_prompt(), None)
    );
    assert_eq!(
        app.update(Action::CancelOrQuit(CancelTarget::Worker)),
        Some(Effect::CancelAgent)
    );
    assert!(!app.should_quit);
    assert!(app.reviewer.is_running());
    assert_eq!(app.update(Action::Quit), None);
    assert!(app.should_quit);
}

use crate::{
    consts::CODER_REVIEW_INSTRUCTIONS,
    event::AgentRole::{Coder, Reviewer},
    workflow::WorkflowStatus::*,
};

const PASS: &str = r#"{"verdict":"PASS","findings":""}"#;
const CHANGES: &str = r#"{"verdict":"CHANGES_REQUESTED","findings":"  add test  "}"#;

fn submit(app: &mut App, thread: Option<&str>) {
    type_text(app, "fix");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    assert_eq!(
        app.update(Action::BaselineCaptured(Some("abc".into()))),
        launch(Coder, "fix", thread)
    );
    assert_eq!(
        app.update(Action::Agent(Coder, AgentEvent::ThreadStarted("c".into()))),
        None
    );
}

fn finish(app: &mut App, role: AgentRole) -> Option<Effect> {
    app.update(Action::Agent(role, AgentEvent::Completed))
}

fn report(app: &mut App, message: &str) {
    assert_eq!(
        app.update(Action::Agent(
            Reviewer,
            AgentEvent::ReviewReady(message.into())
        )),
        None
    );
    assert!(app.reviewer.is_running());
}

#[test]
fn first_pass_waits_for_successful_exit_and_keeps_threads_for_next_request() {
    let mut app = App::new();
    submit(&mut app, None);
    assert!(finish(&mut app, Coder).is_some());
    assert_eq!(
        app.update(Action::Agent(
            Reviewer,
            AgentEvent::ThreadStarted("r".into())
        )),
        None
    );
    report(&mut app, PASS);
    assert_eq!(app.workflow.status, Running);
    assert_eq!(finish(&mut app, Reviewer), None);
    assert_eq!(app.workflow.status, Passed);
    submit(&mut app, Some("c"));
    assert_eq!(app.update(Action::ManualRevision), None);
    assert!(
        matches!(finish(&mut app, Coder), Some(Effect::StartAgent{request:req,..}) if req.role == Reviewer && req.thread_id.as_deref() == Some("r"))
    );
    assert_eq!(finish(&mut app, Reviewer), None);
    assert_eq!(app.workflow.status, NeedsManualAttention);
}

#[test]
fn one_revision_uses_original_baseline_and_stops_at_the_second_verdict() {
    for (verdict, status) in [(PASS, Passed), (CHANGES, ChangesStillRequested)] {
        let mut app = App::new();
        submit(&mut app, None);
        type_text(&mut app, "next");
        let review = finish(&mut app, Coder);
        assert!(
            matches!(&review, Some(Effect::StartAgent{request:req,..}) if req.role == Reviewer
            && req.thread_id.is_none() && req.prompt.contains("Original coding request: fix")
            && req.prompt.contains("Baseline git commit hash: abc"))
        );
        report(&mut app, CHANGES);
        assert_busy(&mut app);
        assert_eq!(
            finish(&mut app, Reviewer),
            launch(
                Coder,
                &format!("{CODER_REVIEW_INSTRUCTIONS}add test"),
                Some("c")
            )
        );
        assert_eq!(app.workflow.revision_count, 1);
        assert_eq!(app.workflow.status, Revising);
        assert_eq!(finish(&mut app, Coder), review);
        report(&mut app, verdict);
        assert_eq!(finish(&mut app, Reviewer), None);
        assert_eq!(app.workflow.status, status);
        assert_eq!(app.workflow.revision_count, 1);
        assert_eq!(app.input.text(), "next");
    }
}

#[test]
fn unusable_reviews_and_missing_thread_stop_automation() {
    for message in [
        "bad",
        r#"{"verdict":"PASS"}"#,
        r#"{"verdict":"OTHER","findings":"test"}"#,
        r#"{"verdict":"CHANGES_REQUESTED","findings":" "}"#,
        CHANGES,
    ] {
        let mut app = App::new();
        submit(&mut app, None);
        if message == CHANGES {
            app.coder.thread_id = None;
        }
        assert!(finish(&mut app, Coder).is_some());
        report(&mut app, message);
        assert_eq!(finish(&mut app, Reviewer), None);
        assert_eq!(app.workflow.status, NeedsManualAttention);
        assert_eq!(app.workflow.revision_count, 0);
    }
}

#[test]
fn missing_baseline_skips_review_after_coding() {
    let mut app = App::new();
    type_text(&mut app, "fix");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    assert_eq!(
        app.update(Action::BaselineCaptured(None)),
        launch(Coder, "fix", None)
    );
    assert_eq!(finish(&mut app, Coder), None);
    assert_eq!(app.workflow.status, NeedsManualAttention);
    assert_eq!(
        app.reviewer.activity,
        "Automatic review skipped: No Git starting commit."
    );
}

#[test]
fn manual_revision_needs_a_review_and_a_thread_and_does_not_spend_the_budget() {
    let mut app = App::new();
    app.coder.thread_id = Some("c".into());
    assert_eq!(app.update(Action::ManualRevision), None);
    app.coder.thread_id = None;
    assert_eq!(
        app.update(Action::ManualReview),
        launch(Reviewer, &manual_review_prompt(), None)
    );
    report(&mut app, CHANGES);
    assert_eq!(finish(&mut app, Reviewer), None);
    assert_eq!(app.update(Action::ManualRevision), None);
    app.coder.thread_id = Some("c".into());
    assert_eq!(
        app.update(Action::ManualRevision),
        launch(
            Coder,
            &format!("Address the applicable findings from this review:\n\n{CHANGES}"),
            Some("c")
        )
    );
    assert_eq!(app.workflow.revision_count, 0);
    assert_eq!(app.workflow.status, Revising);
    assert_eq!(finish(&mut app, Coder), None);
    assert_eq!(app.update(Action::ManualRevision), None);
}

#[test]
fn cancellation_waits_for_confirmation_and_failures_stop_both_roles() {
    for role in [Coder, Reviewer] {
        for failed in [false, true] {
            let mut app = App::new();
            submit(&mut app, None);
            if role == Reviewer {
                assert!(finish(&mut app, Coder).is_some());
                report(&mut app, PASS);
            }
            let event = if failed {
                AgentEvent::Failed("exit 1".into())
            } else {
                assert_eq!(
                    app.update(Action::CancelOrQuit(CancelTarget::Worker)),
                    Some(Effect::CancelAgent)
                );
                assert!(app.session(role).is_running());
                AgentEvent::Cancelled
            };
            assert_eq!(app.update(Action::Agent(role, event)), None);
            assert!(!app.session(role).is_running());
            if failed {
                assert_eq!(app.workflow.status, NeedsManualAttention);
            } else if role == Coder {
                assert_eq!(app.workflow.status, Idle);
            }
            assert_eq!(app.queue.mode(), QueueMode::Paused);
            app.queue.resume();
            submit(&mut app, (role == Reviewer).then_some("c"));
        }
    }
}

#[test]
fn startup_warns_the_affected_role_and_keeps_the_unavailable_id() {
    let app = App::with_assignments(Assignments::new(
        Default::default(),
        Some("builtin.coder".into()),
        Some("user.gone".into()),
    ));
    assert!(app.coder.logs.is_empty());
    assert!(matches!(&app.reviewer.logs[..], [LogEntry::Text(message)]
        if message.contains("user.gone") && message.contains("builtin.reviewer")));
    assert_eq!(
        app.assignments.role(AgentRole::Reviewer).project_default(),
        Some("user.gone")
    );
}

#[test]
fn only_successful_first_turns_allow_thread_reuse() {
    for role in [Coder, Reviewer] {
        for failure in [AgentEvent::Cancelled, AgentEvent::Failed("failed".into())] {
            for reported in [false, true] {
                let mut app = App::new();
                let launch = |app: &mut App| {
                    let effect = if role == Coder {
                        app.input.insert("new task");
                        assert_eq!(
                            app.update(Action::PromptSubmitted),
                            Some(Effect::CaptureBaseline)
                        );
                        app.update(Action::BaselineCaptured(None))
                    } else {
                        app.update(Action::ManualReview)
                    };
                    let Some(Effect::StartAgent { request, .. }) = effect else {
                        panic!()
                    };
                    request.thread_id
                };
                assert_eq!(launch(&mut app), None);
                if reported {
                    app.update(Action::Agent(role, AgentEvent::ThreadStarted("bad".into())));
                }
                assert_eq!(app.update(Action::Agent(role, failure.clone())), None);
                assert!(app.agent(role).thread_id.is_none());
                app.queue.resume();
                assert_eq!(launch(&mut app), None);
                app.update(Action::Agent(
                    role,
                    AgentEvent::ThreadStarted("good".into()),
                ));
                finish(&mut app, role);
                app.queue.resume();
                assert_eq!(launch(&mut app).as_deref(), Some("good"));
                app.update(Action::Agent(role, failure.clone()));
                app.queue.resume();
                assert_eq!(launch(&mut app).as_deref(), Some("good"));
            }
        }
    }
}
