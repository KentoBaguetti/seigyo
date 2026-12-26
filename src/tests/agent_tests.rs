use super::*;
use tokio::{sync::mpsc, time::timeout};

async fn reviewer(script: &str, cancel: bool) -> Vec<AgentEvent> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    let (tx, mut events) = mpsc::channel(10);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(run_process(command, tx, rx, AgentRole::Reviewer));
    timeout(Duration::from_secs(5), async {
        let mut received = Vec::new();
        // The channel must close after the terminal event. A detached sampler
        // or stderr reader retaining a sender would keep this loop alive.
        while let Some(event) = events.recv().await {
            if cancel && matches!(event, AgentEvent::Started) {
                commands.send(AgentCommand::Cancel).await.unwrap();
            }
            if !matches!(event, AgentEvent::ProcessSampled(_)) {
                received.push(event);
            }
        }
        task.await.unwrap();
        received
    })
    .await
    .expect("agent and sampler did not stop")
}

#[tokio::test]
async fn successful_reviewer_publishes_message_before_completion() {
    let events = reviewer(
        r#"echo '{"type":"item.completed","item":{"type":"agent_message","text":"verdict"}}'"#,
        false,
    )
    .await;
    assert!(matches!(events.as_slice(), [
        AgentEvent::Started, AgentEvent::Raw(line), AgentEvent::Activity(_), AgentEvent::ReviewReady(message), AgentEvent::Completed
    ] if line.contains("agent_message") && message == "verdict"));
}

#[tokio::test]
async fn failing_reviewer_forwards_stderr_and_withholds_message() {
    let events = reviewer(
        r#"
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"verdict"}}'
        echo 'error' >&2
        exit 1
    "#,
        false,
    )
    .await;
    assert!(matches!(events.last(), Some(AgentEvent::Failed(_))));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Activity(text) if text == "stderr: error"))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ReviewReady(_) | AgentEvent::Completed))
    );
}

#[tokio::test]
async fn cancellation_stops_process_and_sampler() {
    let events = reviewer("exec sleep 30", true).await;
    assert!(matches!(
        events.as_slice(),
        [AgentEvent::Started, AgentEvent::Cancelled]
    ));
}

#[tokio::test]
async fn cancellation_remains_available_after_stdout_closes() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "exec 1>&-; echo closed >&2; exec sleep 30"]);
    let (tx, mut events) = mpsc::channel(10);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(run_process(command, tx, rx, AgentRole::Reviewer));
    timeout(Duration::from_secs(3), async {
        while let Some(event) = events.recv().await {
            if matches!(event,AgentEvent::Activity(ref msg) if msg=="stderr: closed") {
                // Let the reader observe EOF before requesting cancellation.
                tokio::time::sleep(Duration::from_millis(50)).await;
                commands
                    .send(AgentCommand::Cancel)
                    .await
                    .expect("cancel channel closed at EOF");
                break;
            }
        }
        let mut cancelled = false;
        while let Some(event) = events.recv().await {
            assert!(!matches!(
                event,
                AgentEvent::Completed | AgentEvent::ReviewReady(_) | AgentEvent::Failed(_)
            ));
            cancelled |= matches!(event, AgentEvent::Cancelled);
        }
        assert!(cancelled);
        task.await.unwrap();
    })
    .await
    .expect("agent kept running after cancellation");
}
