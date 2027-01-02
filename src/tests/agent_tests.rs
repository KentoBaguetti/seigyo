use super::*;
use crate::event::AgentRole;
use tokio::{sync::mpsc, time::timeout};

async fn run_process(
    command: Command,
    tx: Events,
    rx: Receiver<AgentCommand>,
    role: impl Into<ProcessRole>,
) {
    run_tracked(command, tx, rx, role.into(), ProcessGroup::default(), None).await;
}

async fn reviewer(script: &str, cancel: bool) -> Vec<AgentEvent> {
    agent(AgentRole::Reviewer, script, cancel).await
}

async fn agent(role: AgentRole, script: &str, cancel: bool) -> Vec<AgentEvent> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    collect_events(command, role, cancel).await
}

async fn collect_events(command: Command, role: AgentRole, cancel: bool) -> Vec<AgentEvent> {
    let (tx, mut events) = mpsc::channel(10);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(run_process(command, tx, rx, role));
    timeout(Duration::from_secs(5), async {
        let mut received = Vec::new();
        // A detached sampler or stderr reader retaining a sender would keep this loop alive.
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

/// Codex never reported the end of its turn, so it possibly left a command behind.
fn assert_unconfirmed_exit(events: &[AgentEvent]) {
    assert!(
        matches!(events.last(), Some(AgentEvent::UnconfirmedStop(text))
            if text.starts_with("Codex exited")),
        "{events:?}"
    );
}

#[tokio::test]
async fn successful_reviewer_publishes_message_before_completion() {
    let events = reviewer(
        r#"echo '{"type":"item.completed","item":{"type":"agent_message","text":"verdict"}}'
        echo '{"type":"turn.completed"}'"#,
        false,
    )
    .await;
    assert!(matches!(events.as_slice(), [
        AgentEvent::Started, AgentEvent::Raw(line), AgentEvent::Activity(_),
        AgentEvent::Raw(done), AgentEvent::Activity(_), AgentEvent::ReviewReady(message), AgentEvent::Completed
    ] if line.contains("agent_message") && done.contains("turn.completed") && message == "verdict"));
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
    assert_unconfirmed_exit(&events);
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
async fn cancellation_kills_entire_process_group_including_grandchild_helpers() {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "sleep 30 >/dev/null 2>&1 & child=$!; echo HELPER=$child; wait",
    ]);
    let (tx, mut events) = mpsc::channel(16);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(run_process(command, tx, rx, AgentRole::Coder));

    let helper_pid = timeout(Duration::from_secs(5), async {
        let mut helper_pid = None;
        let mut cancelled = false;
        while let Some(event) = events.recv().await {
            match event {
                AgentEvent::Raw(line) if line.starts_with("HELPER=") => {
                    helper_pid = line
                        .strip_prefix("HELPER=")
                        .and_then(|value| value.trim().parse::<u32>().ok());
                    commands.send(AgentCommand::Cancel).await.unwrap();
                }
                AgentEvent::Cancelled => {
                    cancelled = true;
                    // Helper must already be gone before Cancelled is delivered.
                    let pid = helper_pid.expect("helper pid reported before cancel");
                    let alive = Command::new("/bin/kill")
                        .args(["-s", "0", "--", &pid.to_string()])
                        .output()
                        .await
                        .unwrap()
                        .status
                        .success();
                    assert!(!alive, "grandchild helper {pid} survived cancellation");
                }
                _ => {}
            }
        }
        task.await.unwrap();
        assert!(cancelled, "expected Cancelled event");
        helper_pid.unwrap()
    })
    .await
    .expect("timed out waiting for process group cancellation");

    assert!(helper_pid > 0);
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

#[tokio::test]
async fn simulated_codex_receives_the_exact_copy_only_on_a_fresh_thread() {
    for (role, sandbox) in [
        (AgentRole::Coder, "workspace-write"),
        (AgentRole::Reviewer, "read-only"),
    ] {
        for path in ["/one/SKILL.md", "/two copies/SKILL.md"] {
            for resume in [false, true] {
                let profile = crate::launch::LaunchProfile {
                    id: "user.test".into(),
                    instructions: "MY RULE".into(),
                    skills: vec![("test".into(), path.into())],
                };
                let args = launch_args(
                    AgentRequest {
                        role,
                        prompt: "original task".into(),
                        thread_id: resume.then(|| "prior".into()),
                    },
                    &profile,
                );
                let output = Command::new("/bin/sh")
                    .args(["-c", r#"printf '%s\n' "$@""#, "codex"])
                    .args(args)
                    .output()
                    .await
                    .unwrap();
                let text = String::from_utf8(output.stdout).unwrap();
                assert!(text.contains(&format!("--sandbox\n{sandbox}\n")));
                assert_eq!(text.contains("resume\nprior\n"), resume);
                assert!(text.ends_with("original task\n"));
                assert_eq!(text.matches("MY RULE").count(), usize::from(!resume));
                assert_eq!(
                    text.matches(&format!("[$test]({path})")).count(),
                    usize::from(!resume)
                );
                assert_eq!(text.matches("SKILL.md").count(), usize::from(!resume));
            }
        }
    }
}

#[tokio::test]
async fn incomplete_first_turn_cannot_publish_a_review_even_on_exit_zero() {
    for last in ["turn.started", "turn.failed"] {
        let events = reviewer(
            &format!(
                r#"echo '{{"type":"thread.started","thread_id":"fresh"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"verdict"}}}}'
echo '{{"type":"{last}"}}'"#
            ),
            false,
        )
        .await;
        if last == "turn.failed" {
            // Codex ended this turn itself, so this is an ordinary failure.
            assert!(matches!(events.last(), Some(AgentEvent::Failed(_))));
        } else {
            assert_unconfirmed_exit(&events);
        }
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::ReviewReady(_) | AgentEvent::Completed))
        );
    }
}

#[tokio::test]
async fn zero_exit_without_a_completed_turn_cannot_advance_either_role() {
    for role in [AgentRole::Coder, AgentRole::Reviewer] {
        for script in [
            "exit 0",
            "echo 'Usage: codex exec'",
            r#"echo '{"type":"item.completed","item":{"type":"agent_message","text":"PASS"}}'"#,
            r#"echo '{"type":"turn.completed"}'; echo '{"type":"turn.started"}'"#,
        ] {
            let events = agent(role, script, false).await;
            assert_unconfirmed_exit(&events);
            assert!(
                !events.iter().any(|event| matches!(
                    event,
                    AgentEvent::ReviewReady(_) | AgentEvent::Completed
                ))
            );
        }
    }
}

#[tokio::test]
async fn lone_hyphen_is_literal_on_fresh_and_resumed_threads() {
    for (resume, instructions, prompt, expected) in [
        (false, "", "-", "-"),
        (true, "rule", "-", "-"),
        (false, "rule", "-", ""),
        (true, "rule", "--help", ""),
    ] {
        let profile = crate::launch::LaunchProfile {
            id: "user.test".into(),
            instructions: instructions.into(),
            skills: vec![],
        };
        let args = launch_args(
            AgentRequest {
                role: AgentRole::Coder,
                prompt: prompt.into(),
                thread_id: resume.then(|| "prior".into()),
            },
            &profile,
        );
        let mut command = Command::new("/bin/sh");
        let script = r#"
            test "$(cat; printf x)" = "${0}x" || exit 1
            echo '{"type":"turn.completed"}'
        "#;
        command.args(["-c", script, expected]).args(args);
        let events = collect_events(command, AgentRole::Coder, false).await;
        assert!(
            matches!(events.last(), Some(AgentEvent::Completed)),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn planner_input_larger_than_a_pipe_reaches_stdin_and_stays_cancellable() {
    let prompt = "p".repeat(1_500_000);
    for (script, completes) in [
        (
            "echo COUNT=$(wc -c); echo '{\"type\":\"turn.completed\"}'",
            true,
        ),
        // This child never reads, so the write cannot finish.
        ("exec sleep 30", false),
    ] {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let (tx, mut events) = mpsc::channel(16);
        let (commands, rx) = mpsc::channel(1);
        let task = tokio::spawn(run_tracked(
            command,
            tx,
            rx,
            ProcessRole::Planner,
            ProcessGroup::default(),
            Some(prompt.clone()),
        ));
        if !completes {
            commands.send(AgentCommand::Cancel).await.unwrap();
        }
        let received = timeout(Duration::from_secs(5), async {
            let mut received = vec![];
            while let Some(event) = events.recv().await {
                received.push(event);
            }
            received
        })
        .await
        .unwrap();
        task.await.unwrap();
        if completes {
            assert!(
                received
                    .iter()
                    .any(|event| matches!(event, AgentEvent::Raw(line)
                if line.replace(' ', "") == format!("COUNT={}", prompt.len())))
            );
            assert!(matches!(received.last(), Some(AgentEvent::Completed)));
        } else {
            assert!(matches!(received.last(), Some(AgentEvent::Cancelled)));
        }
    }
}

/// Codex runs each command in a separate process group and stops it after SIGTERM.
pub(crate) const SEPARATE_COMMAND: &str = r#"set -m
sleep 30 >/dev/null 2>&1 & command=$!
trap 'kill "$command"; exit 1' TERM
echo "COMMAND=$command"
while :; do wait; done"#;

async fn cancel_after_first_line(script: &str) -> (String, Duration) {
    let mut command = Command::new("/bin/bash");
    command.args(["-c", script]);
    let (tx, mut events) = mpsc::channel(16);
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::spawn(run_process(command, tx, rx, AgentRole::Coder));
    timeout(Duration::from_secs(8), async {
        let (mut line, mut start) = (String::new(), Instant::now());
        while let Some(event) = events.recv().await {
            match event {
                AgentEvent::Raw(text) => {
                    line = text;
                    start = Instant::now();
                    commands.send(AgentCommand::Cancel).await.unwrap();
                }
                AgentEvent::Cancelled => break,
                AgentEvent::Started | AgentEvent::ProcessSampled(_) | AgentEvent::Activity(_) => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        task.await.unwrap();
        (line, start.elapsed())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn cancellation_lets_codex_stop_commands_in_other_process_groups() {
    let (line, _) = cancel_after_first_line(SEPARATE_COMMAND).await;
    let id: u32 = line.strip_prefix("COMMAND=").unwrap().parse().unwrap();
    // The command leads its own group, so the group ID is its process ID.
    timeout(Duration::from_secs(2), async {
        while !crate::process_group::nothing_can_run(id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command survived");
}

#[tokio::test]
async fn cancellation_kills_a_process_that_ignores_the_first_signal() {
    let script = "trap '' TERM; echo $$; while :; do sleep 1; done";
    let (line, elapsed) = cancel_after_first_line(script).await;
    assert!(crate::process_group::is_gone(line.parse().unwrap()).await);
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
}

#[tokio::test]
async fn codex_can_write_while_it_stops_its_commands() {
    // The output is larger than a pipe buffer, so an unread pipe would block the trap.
    let script = r#"set -m
sleep 30 >/dev/null 2>&1 & command=$!
stop() {
    for i in 1 2 3; do printf '%0100000d\n' 0; printf '%0100000d\n' 0 >&2; done
    kill "$command"
    exit 1
}
trap stop TERM
echo "COMMAND=$command"
while :; do wait; done"#;
    let (line, _) = cancel_after_first_line(script).await;
    let id: u32 = line.strip_prefix("COMMAND=").unwrap().parse().unwrap();
    timeout(Duration::from_secs(2), async {
        while !crate::process_group::nothing_can_run(id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command survived");
}
