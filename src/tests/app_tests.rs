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
