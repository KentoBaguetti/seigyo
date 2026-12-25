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
    Some(Effect::StartAgent(AgentRequest {
        role,
        prompt: prompt.into(),
        thread_id: thread.map(str::to_owned),
    }))
}

fn assert_busy(app: &mut App) {
    for action in [
        Action::PromptSubmitted,
        Action::ManualReview,
        Action::ManualRevision,
    ] {
        assert_eq!(app.update(action), None);
    }
}

#[test]
fn submission_waits_for_git_and_keeps_the_next_draft() {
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
}

#[test]
fn quit_keys_exit_while_idle_and_escape_always_exits() {
    for action in [Action::CancelOrQuit, Action::Quit] {
        let mut app = App::new();
        assert_eq!(app.update(action), None);
        assert!(app.should_quit);
    }
    let mut app = App::new();
    assert_eq!(
        app.update(Action::ManualReview),
        launch(AgentRole::Reviewer, "Review the latest git diff", None)
    );
    assert_eq!(app.update(Action::CancelOrQuit), Some(Effect::CancelAgent));
    assert!(!app.should_quit);
    assert!(app.reviewer.is_running());
    assert_eq!(app.update(Action::Quit), None);
    assert!(app.should_quit);
}
