use super::*;
use crate::{
    app::PromptMode,
    event::{AgentEvent, AgentRole},
};

/// Returns an app whose first queued task runs in the Coder.
fn app_with_running_coder() -> App {
    let mut app = App::new();
    app.queue.resume();
    app.input.insert("task");
    let effect = app.update(Action::PromptSubmitted);
    assert_eq!(effect, Some(app::Effect::CaptureBaseline));
    let effect = app.update(Action::BaselineCaptured(None));
    assert!(matches!(effect, Some(app::Effect::StartAgent { .. })));
    app
}

#[tokio::test]
async fn nothing_starts_after_a_termination_signal() {
    let terminate = AtomicBool::new(true);
    for mode in [PromptMode::Planner, PromptMode::DirectQueue] {
        let mut app = App::new();
        app.prompt_mode = mode;
        app.queue.resume();
        app.input.insert("text");
        app.planner_input.insert("text");
        let mut runtime = Runtime::default();
        dispatch(&mut app, &mut runtime, Action::PromptSubmitted, &terminate);
        assert!(runtime.is_idle(), "{mode:?}");
    }
    // A finished Coder normally starts the Reviewer.
    let mut app = app_with_running_coder();
    let mut runtime = Runtime::default();
    let done = Action::Agent(AgentRole::Coder, AgentEvent::Completed);
    dispatch(&mut app, &mut runtime, done, &terminate);
    assert!(runtime.is_idle());
}
