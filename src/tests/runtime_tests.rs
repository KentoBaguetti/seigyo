use super::*;

fn active(
    role: AgentRole,
) -> (
    Runtime,
    mpsc::Sender<AgentEvent>,
    mpsc::Receiver<AgentCommand>,
) {
    let (tx, events) = mpsc::channel(4);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(std::future::pending());
    let active = Some(ActiveAgent {
        role,
        commands,
        events,
        task,
    });
    (
        Runtime {
            active,
            setup: None,
            queue_store: None,
            queue_owner: None,
        },
        tx,
        rx,
    )
}

#[tokio::test]
async fn cancel_keeps_the_session_active_until_confirmation() {
    let (mut runtime, tx, mut commands) = active(AgentRole::Coder);
    runtime.execute(Effect::CancelAgent);
    assert!(matches!(commands.try_recv(), Ok(AgentCommand::Cancel)));
    assert!(runtime.next_action().is_none());
    tx.try_send(AgentEvent::Cancelled).unwrap();
    assert!(matches!(
        runtime.next_action(),
        Some(Action::Agent(AgentRole::Coder, AgentEvent::Cancelled))
    ));
    assert!(runtime.active.is_none());
}

#[tokio::test]
async fn queued_review_precedes_completion_even_after_sender_closes() {
    let (mut runtime, tx, _commands) = active(AgentRole::Reviewer);
    tx.try_send(AgentEvent::ReviewReady("review".into()))
        .unwrap();
    tx.try_send(AgentEvent::Completed).unwrap();
    drop(tx);
    assert!(matches!(
        runtime.next_action(),
        Some(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(_)
        ))
    ));
    assert!(matches!(
        runtime.next_action(),
        Some(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed))
    ));
    assert!(runtime.next_action().is_none());
}

#[tokio::test]
async fn unexpected_disconnect_reports_one_unconfirmed_stop_for_the_active_role() {
    let (mut runtime, tx, _commands) = active(AgentRole::Reviewer);
    drop(tx);
    assert!(matches!(
        runtime.next_action(),
        Some(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::UnconfirmedStop(_)
        ))
    ));
    assert!(runtime.next_action().is_none());
    assert!(runtime.active.is_none());
}
