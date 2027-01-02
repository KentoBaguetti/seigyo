use super::*;
use crate::{event::AgentRole, process_group};

impl ActiveAgent {
    fn group_id(&self) -> u32 {
        self.group.group().running_id().unwrap()
    }

    fn set_group(&self, id: u32) {
        self.group.group().started(id);
    }
}

fn group(id: u32) -> ProcessGroup {
    let group = ProcessGroup::default();
    group.started(id);
    group
}

fn cleanup(id: u32) -> Cleanup {
    Cleanup::start(group(id), StopRule::NothingCanRun)
}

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
        role: role.into(),
        commands,
        events,
        task,
        group: GroupGuard::new(ProcessGroup::default()),
    });
    (
        Runtime {
            active,
            ..Runtime::default()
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

#[tokio::test]
async fn planner_and_worker_events_alternate_and_cancel_separately() {
    let (mut runtime, worker, mut worker_commands) = active(AgentRole::Coder);
    let (mut other, planner, mut planner_commands) = active(AgentRole::Coder);
    let mut slot = other.active.take().unwrap();
    slot.role = ProcessRole::Planner;
    runtime.planner = Some(slot);
    for i in 0..4 {
        worker.try_send(AgentEvent::Raw(format!("w{i}"))).unwrap();
        planner.try_send(AgentEvent::Raw(format!("p{i}"))).unwrap();
    }
    let mut order = vec![];
    while let Some(action) = runtime.next_action() {
        match action {
            Action::Agent(AgentRole::Coder, AgentEvent::Raw(line))
            | Action::Planner(AgentEvent::Raw(line)) => order.push(line),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(order.len(), 8);
    for pair in order.chunks(2) {
        assert_ne!(pair[0].as_bytes()[0], pair[1].as_bytes()[0], "{order:?}");
    }

    runtime.execute(Effect::CancelPlanner);
    assert!(planner_commands.try_recv().is_ok() && worker_commands.try_recv().is_err());
    planner.try_send(AgentEvent::Cancelled).unwrap();
    while runtime.next_action().is_some() {}
    assert!(runtime.planner.is_none() && runtime.active.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_the_planner_kills_its_helpers_even_with_a_full_event_channel() {
    let mut command = tokio::process::Command::new("/bin/sh");
    // The helper holds the process group. The loop fills the undrained event channel.
    command.args([
        "-c",
        "sleep 30 >/dev/null 2>&1 & echo HELPER=$!; while :; do echo noise; done",
    ]);
    let mut runtime = Runtime::default();
    runtime.start_process(ProcessRole::Planner, command);
    timeout(Duration::from_secs(5), async {
        let mut helper_started = false;
        while !helper_started {
            if let Some(Action::Planner(AgentEvent::Raw(line))) = runtime.next_action() {
                helper_started = line.starts_with("HELPER=");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let events = &runtime.planner.as_ref().unwrap().events;
        while events.len() < events.max_capacity() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let pgid = runtime.planner.as_ref().unwrap().group_id();
    assert!(!process_group::nothing_can_run(pgid).await);

    timeout(
        Duration::from_secs(5),
        runtime.stop_all(Duration::from_secs(3)),
    )
    .await
    .unwrap();
    assert!(runtime.planner.is_none());
    assert!(
        process_group::nothing_can_run(pgid).await,
        "planner helper survived"
    );
}

/// Starts a helper whose group leader has already exited, as after an unconfirmed stop.
#[cfg(unix)]
async fn orphaned_group() -> u32 {
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .args(["-c", "sleep 30 >/dev/null 2>&1 &"])
        .process_group(0);
    let mut leader = command.spawn().unwrap();
    let pgid = leader.id().unwrap();
    leader.wait().await.unwrap();
    assert!(!process_group::nothing_can_run(pgid).await);
    pgid
}

#[cfg(unix)]
#[tokio::test]
async fn unconfirmed_planner_stop_retries_cleanup_then_confirms_once() {
    // `None` also covers a Planner task that ends without a final event.
    for event in [Some(AgentEvent::UnconfirmedStop("lost".into())), None] {
        let pgid = orphaned_group().await;
        let (mut other, planner, _commands) = active(AgentRole::Coder);
        let (mut runtime, worker, _worker_commands) = active(AgentRole::Coder);
        let mut slot = other.active.take().unwrap();
        slot.role = ProcessRole::Planner;
        slot.set_group(pgid);
        runtime.planner = Some(slot);
        if let Some(event) = event {
            planner.try_send(event).unwrap();
        }
        drop(planner);
        assert!(matches!(
            runtime.next_action(),
            Some(Action::Planner(AgentEvent::UnconfirmedStop(_)))
        ));
        assert!(runtime.planner_cleanup.is_some());
        worker.try_send(AgentEvent::Started).unwrap();
        timeout(Duration::from_secs(5), async {
            let mut worker_ran = false;
            loop {
                match runtime.next_action() {
                    Some(Action::Agent(AgentRole::Coder, AgentEvent::Started)) => worker_ran = true,
                    Some(Action::Planner(AgentEvent::StopConfirmed)) => break,
                    Some(other) => panic!("unexpected {other:?}"),
                    None => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
            assert!(worker_ran || runtime.next_action().is_some());
        })
        .await
        .unwrap();
        assert!(process_group::nothing_can_run(pgid).await);
        assert!(runtime.planner_cleanup.is_none() && runtime.active.is_some());
        assert!(runtime.next_action().is_none());
    }
}

#[cfg(unix)]
const LIVE_HELPER: &str = "sleep 30 >/dev/null 2>&1 & exit 0";

/// Returns a group whose leader exited but stays defunct until the caller waits for it.
#[cfg(unix)]
async fn group_with_defunct_leader(script: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let leader = std::process::Command::new("/bin/sh")
        .args(["-c", script])
        .process_group(0)
        .spawn()
        .unwrap();
    // Without a helper the group becomes defunct. With one, give the leader time to exit.
    tokio::time::sleep(Duration::from_millis(300)).await;
    leader
}

#[cfg(unix)]
#[tokio::test]
async fn planner_cleanup_ends_when_only_defunct_processes_remain() {
    use crate::defunct::only_defunct_members_remain;
    for (script, live_helper) in [("exit 0", false), (LIVE_HELPER, true)] {
        let mut leader = group_with_defunct_leader(script).await;
        let pgid = leader.id();
        assert!(!process_group::is_gone(pgid).await);
        assert_eq!(only_defunct_members_remain(pgid).await, !live_helper);

        let mut runtime = Runtime {
            planner_cleanup: Some(cleanup(pgid)),
            ..Runtime::default()
        };
        assert!(runtime.next_action().is_none());
        let action = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(action) = runtime.next_action() {
                    break action;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(action, Action::Planner(AgentEvent::StopConfirmed)));
        // The leader is still uncollected, and no helper can run.
        assert!(only_defunct_members_remain(pgid).await);
        leader.wait().unwrap();
    }
}

/// Covers a group that can disappear and one that keeps its defunct leader past the assertion.
#[cfg(unix)]
async fn assert_shutdown_stops_helpers(runtime_for: impl Fn(u32) -> Runtime) {
    for hold_leader in [false, true] {
        let (pgid, leader) = if hold_leader {
            let leader = group_with_defunct_leader(LIVE_HELPER).await;
            (leader.id(), Some(leader))
        } else {
            (orphaned_group().await, None)
        };
        assert!(!process_group::nothing_can_run(pgid).await);
        runtime_for(pgid).stop_all(Duration::from_secs(3)).await;
        assert!(process_group::nothing_can_run(pgid).await);
        if let Some(mut leader) = leader {
            assert!(!process_group::is_gone(pgid).await);
            leader.wait().unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_waits_for_a_running_planner_cleanup() {
    assert_shutdown_stops_helpers(|pgid| Runtime {
        planner_cleanup: Some(cleanup(pgid)),
        ..Runtime::default()
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_never_signals_again_when_a_cleanup_owns_the_stop() {
    // The live group stands for an unrelated one that received the old ID.
    let unrelated = orphaned_group().await;
    for finished in [true, false] {
        let (mut runtime, events, _commands) = active(AgentRole::Coder);
        let slot = runtime.active.take().unwrap();
        slot.set_group(unrelated);
        runtime.planner = Some(slot);
        drop(events);
        let task = if finished {
            tokio::spawn(async {})
        } else {
            tokio::spawn(std::future::pending())
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(task.is_finished(), finished);
        runtime.planner_cleanup = Some(Cleanup {
            group: ProcessGroup::default(),
            rule: StopRule::NothingCanRun,
            task,
        });

        let start = std::time::Instant::now();
        runtime.stop_all(Duration::from_millis(200)).await;
        let elapsed = start.elapsed();
        assert_eq!(elapsed < Duration::from_millis(150), finished);
        assert!(elapsed < Duration::from_secs(2));
        assert!(!process_group::nothing_can_run(unrelated).await);
    }
    assert!(process_group::confirm_stopped(unrelated, StopRule::NothingCanRun).await);
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_starts_cleanup_for_an_active_planner_that_cannot_confirm_its_stop() {
    assert_shutdown_stops_helpers(|pgid| {
        let (mut runtime, events, _commands) = active(AgentRole::Coder);
        let mut slot = runtime.active.take().unwrap();
        slot.role = ProcessRole::Planner;
        slot.set_group(pgid);
        runtime.planner = Some(slot);
        events
            .try_send(AgentEvent::UnconfirmedStop("lost".into()))
            .unwrap();
        runtime
    })
    .await;
}

const HELPER: &str = "sleep 30 >/dev/null 2>&1 & echo ready; wait";

#[cfg(unix)]
async fn start_helper(runtime: &mut Runtime, role: ProcessRole) -> u32 {
    let mut command = tokio::process::Command::new("/bin/sh");
    command.args(["-c", HELPER]);
    runtime.start_process(role, command);
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(
                Action::Agent(_, AgentEvent::Raw(_)) | Action::Planner(AgentEvent::Raw(_)),
            ) = runtime.next_action()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let slot = match role {
        ProcessRole::Worker(_) => &runtime.active,
        ProcessRole::Planner => &runtime.planner,
    };
    slot.as_ref().unwrap().group_id()
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_stops_the_worker_and_planner_together() {
    let mut runtime = Runtime::default();
    let worker = start_helper(&mut runtime, AgentRole::Coder.into()).await;
    let planner = start_helper(&mut runtime, ProcessRole::Planner).await;
    assert_eq!(runtime.watchdog.groups().len(), 2);
    runtime.stop_all(Duration::from_secs(3)).await;
    assert!(
        process_group::nothing_can_run(worker).await
            && process_group::nothing_can_run(planner).await
    );
    assert!(runtime.watchdog.is_idle());
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_stops_a_running_skill_check() {
    let id = orphaned_group().await;
    let mut runtime = Runtime::default();
    let group = ProcessGroup::new(runtime.watchdog.clone());
    group.started(id);
    let guard = GroupGuard::new(group);
    let (_tx, report) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _guard = guard;
        std::future::pending().await
    });
    runtime.setup = Some(Setup { report, task });
    runtime.stop_all(Duration::from_secs(3)).await;
    assert!(runtime.watchdog.is_idle());
    assert!(process_group::nothing_can_run(id).await);
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_runtime_kills_unconfirmed_groups_only() {
    let mut runtime = Runtime::default();
    let worker = start_helper(&mut runtime, AgentRole::Coder.into()).await;
    let watchdog = runtime.watchdog.clone();
    drop(runtime);
    timeout(Duration::from_secs(5), async {
        while !watchdog.is_idle() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(process_group::nothing_can_run(worker).await);

    // The live group stands for an unrelated one that received the old ID.
    let unrelated = orphaned_group().await;
    let (mut runtime, events, _commands) = active(AgentRole::Coder);
    runtime.active.as_ref().unwrap().set_group(unrelated);
    events.try_send(AgentEvent::Completed).unwrap();
    assert!(runtime.next_action().is_some() && runtime.active.is_none());
    drop(runtime);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!process_group::nothing_can_run(unrelated).await);
    assert!(process_group::confirm_stopped(unrelated, StopRule::NothingCanRun).await);
}

struct QueueDir(std::path::PathBuf);

impl Drop for QueueDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Returns a runtime that owns a queue with one running task.
fn with_running_task(name: &str) -> (QueueDir, QueueStore, Runtime, ActiveRun) {
    use seigyo::queue::TaskSpec;
    let dir = QueueDir(std::env::temp_dir().join(format!("seigyo-{name}-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let store = QueueStore::discover(&dir.0.join("config"), &dir.0).unwrap();
    let mut queue = TaskQueue::new();
    queue
        .enqueue(
            TaskSpec::new("task", "goal", vec![]),
            seigyo::profiles::CODER,
            seigyo::profiles::REVIEWER,
        )
        .unwrap();
    let mut owner = store.try_claim_new(&queue).unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();
    owner.try_save(&queue).unwrap();
    let run = owner.active_run().unwrap().clone();
    let runtime = Runtime {
        queue_store: Some(store.clone()),
        queue_owner: Some(owner),
        ..Runtime::default()
    };
    (dir, store, runtime, run)
}

fn saved_task(store: &QueueStore) -> (seigyo::queue::TaskStatus, Option<String>) {
    let task = store.inspect().unwrap().queue.tasks()[0].clone();
    (task.status, task.note)
}

#[cfg(unix)]
#[tokio::test]
async fn confirmed_shutdown_marks_the_running_task_as_interrupted() {
    use seigyo::queue::TaskStatus;
    let (_dir, store, mut runtime, _) = with_running_task("interrupted");
    start_helper(&mut runtime, AgentRole::Coder.into()).await;
    runtime.stop_all(Duration::from_secs(3)).await;
    assert_eq!(
        saved_task(&store),
        (TaskStatus::NeedsAttention, Some(INTERRUPTED.into()))
    );
}

#[tokio::test]
async fn shutdown_saves_the_real_outcome_after_a_failed_save() {
    use seigyo::queue::TaskStatus;
    let (_dir, store, mut runtime, run) = with_running_task("unsaved");
    // The save fails because the runtime still holds the worker slot.
    let (mut other, events, _commands) = active(AgentRole::Reviewer);
    runtime.active = other.active.take();
    let result = runtime.execute(Effect::Queue(QueueEffect::FinishRun(
        run,
        RunOutcome::Passed,
    )));
    assert!(matches!(
        result,
        Some(Action::QueueResult(QueueResult::RunFinished(Err(_))))
    ));
    events.try_send(AgentEvent::Completed).unwrap();
    runtime.stop_all(Duration::from_secs(3)).await;
    assert_eq!(saved_task(&store), (TaskStatus::Passed, None));
}

#[tokio::test]
async fn unconfirmed_worker_stop_keeps_the_task_running_for_recovery() {
    use seigyo::queue::TaskStatus;
    for reported in [false, true] {
        let (_dir, store, mut runtime, _) = with_running_task(&format!("unconfirmed-{reported}"));
        if reported {
            // The worker slot is already empty, but its old group can still run.
            runtime.worker_cleanups.push(Cleanup {
                group: ProcessGroup::default(),
                rule: StopRule::Gone,
                task: tokio::spawn(std::future::pending()),
            });
        } else {
            let (mut other, _events, _commands) = active(AgentRole::Coder);
            runtime.active = other.active.take();
            std::mem::forget(_events);
        }
        runtime.stop_all(Duration::from_millis(100)).await;
        assert_eq!(saved_task(&store), (TaskStatus::Running, None));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_unconfirmed_worker_stop_starts_a_cleanup_that_ends_when_the_group_is_gone() {
    let group = orphaned_group().await;
    let (mut runtime, events, _commands) = active(AgentRole::Coder);
    runtime.active.as_ref().unwrap().set_group(group);
    events
        .try_send(AgentEvent::UnconfirmedStop("lost".into()))
        .unwrap();
    assert!(runtime.next_action().is_some());
    assert_eq!(runtime.worker_cleanups.len(), 1);
    timeout(Duration::from_secs(5), async {
        while !runtime.worker_cleanups.is_empty() {
            assert!(runtime.next_action().is_none());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(process_group::is_gone(group).await);
}

/// A panic drops the runtime without `stop_all`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_runtime_lets_codex_stop_commands_in_other_process_groups() {
    let mut command = tokio::process::Command::new("/bin/bash");
    command.args(["-c", agent::tests::SEPARATE_COMMAND]);
    let mut runtime = Runtime::default();
    runtime.start_process(AgentRole::Coder, command);
    timeout(Duration::from_secs(8), async {
        let id = loop {
            if let Some(Action::Agent(_, AgentEvent::Raw(line))) = runtime.next_action() {
                break line.strip_prefix("COMMAND=").unwrap().parse().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        drop(runtime);
        while !process_group::nothing_can_run(id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command survived");
}

/// Starts a worker that, like Codex, runs a command in a separate process group. The worker
/// never stops the command.
#[cfg(unix)]
async fn start_separate_command(runtime: &mut Runtime) -> u32 {
    let mut command = tokio::process::Command::new("/bin/bash");
    let script = "set -m; sleep 30 >/dev/null 2>&1 & echo $!; while :; do wait; done";
    command.args(["-c", script]);
    runtime.start_process(AgentRole::Coder, command);
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Action::Agent(_, AgentEvent::Raw(line))) = runtime.next_action() {
                break line.parse().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_keeps_the_run_active_while_a_codex_command_can_write() {
    use seigyo::queue::TaskStatus;
    let (_dir, store, mut runtime, run) = with_running_task("command");
    let command = start_separate_command(&mut runtime).await;
    let worker = runtime.active.as_ref().unwrap().group_id();
    assert_ne!(command, worker);
    runtime.stop_all(Duration::from_secs(4)).await;
    assert!(process_group::nothing_can_run(worker).await);
    assert!(!process_group::nothing_can_run(command).await);
    assert_eq!(saved_task(&store), (TaskStatus::Running, None));
    drop(runtime);
    let snapshot = store.inspect().unwrap();
    assert!(snapshot.recovery_required && snapshot.active_run == Some(run));
    assert!(process_group::confirm_stopped(command, StopRule::NothingCanRun).await);
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_is_unconfirmed_until_the_codex_command_ends() {
    let mut runtime = Runtime::default();
    let command = start_separate_command(&mut runtime).await;
    runtime.execute(Effect::CancelAgent);
    timeout(Duration::from_secs(8), async {
        loop {
            match runtime.next_action() {
                Some(Action::Agent(_, AgentEvent::UnconfirmedStop(_))) => break,
                Some(Action::Agent(_, AgentEvent::Cancelled)) => panic!("confirmed too early"),
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
        assert!(!process_group::nothing_can_run(command).await);
        assert_eq!(runtime.worker_cleanups.len(), 1);
        assert!(process_group::confirm_stopped(command, StopRule::NothingCanRun).await);
        while !runtime.worker_cleanups.is_empty() {
            runtime.next_action();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// Starts a command in a separate group, closes its pipes, and exits before a list can show it.
#[cfg(unix)]
fn fast_exit(dir: &std::path::Path, last_event: &str, code: u8) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("/bin/bash");
    let script = r#"set -m
sleep 30 </dev/null >/dev/null 2>&1 &
echo $! > "$0/command"
[ -z "$1" ] || echo "$1"
exit "$2""#;
    command
        .args(["-c", script])
        .arg(dir)
        .args([last_event, &code.to_string()]);
    command
}

#[cfg(unix)]
#[tokio::test]
async fn a_fast_codex_exit_without_a_turn_end_keeps_the_run_recoverable() {
    use seigyo::queue::TaskStatus;
    for (code, polled) in [(0, false), (0, true), (1, false), (1, true)] {
        let (dir, store, mut runtime, run) = with_running_task(&format!("fast-{code}-{polled}"));
        runtime.start_process(AgentRole::Coder, fast_exit(&dir.0, "", code));
        timeout(Duration::from_secs(5), async {
            if polled {
                loop {
                    match runtime.next_action() {
                        Some(Action::Agent(_, AgentEvent::UnconfirmedStop(text))) => {
                            assert!(text.starts_with("Codex exited"), "{text}");
                            break;
                        }
                        Some(Action::Agent(_, AgentEvent::Failed(_))) => panic!("confirmed"),
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            } else {
                while !dir.0.join("command").exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            runtime.stop_all(Duration::from_secs(4)).await;
        })
        .await
        .unwrap();
        let command = std::fs::read_to_string(dir.0.join("command")).unwrap();
        let command = command.trim().parse().unwrap();
        assert!(!process_group::nothing_can_run(command).await);
        assert_eq!(saved_task(&store), (TaskStatus::Running, None));
        drop(runtime);
        let snapshot = store.inspect().unwrap();
        assert!(snapshot.recovery_required && snapshot.active_run == Some(run));
        assert!(process_group::confirm_stopped(command, StopRule::NothingCanRun).await);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_reported_turn_failure_is_an_ordinary_failure() {
    let mut runtime = Runtime::default();
    let mut command = tokio::process::Command::new("/bin/sh");
    command.args(["-c", r#"echo '{"type":"turn.failed"}'; exit 1"#]);
    runtime.start_process(AgentRole::Coder, command);
    timeout(Duration::from_secs(5), async {
        loop {
            match runtime.next_action() {
                Some(Action::Agent(_, AgentEvent::Failed(_))) => break,
                Some(Action::Agent(_, AgentEvent::UnconfirmedStop(text))) => panic!("{text}"),
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .unwrap();
}

/// The system no longer links the command to a Codex that exited just before the stop.
#[cfg(unix)]
#[tokio::test]
async fn a_codex_that_exits_just_before_the_stop_gives_no_evidence() {
    let dir = QueueDir(std::env::temp_dir().join(format!("seigyo-late-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let group = ProcessGroup::default();
    let mut child = fast_exit(&dir.0, "", 1).process_group(0).spawn().unwrap();
    group.started(child.id().unwrap());
    // Nobody collects the child yet, so the process list still shows it.
    std::thread::sleep(Duration::from_millis(300));
    group.stop_leader(&mut child).await;
    assert!(!group.confirm_stopped(StopRule::Gone).await);
    assert!(!group.stop_is_proven(StopRule::Gone));
    let command = std::fs::read_to_string(dir.0.join("command")).unwrap();
    let command = command.trim().parse().unwrap();
    assert!(process_group::confirm_stopped(command, StopRule::NothingCanRun).await);
}

/// Codex crashes during the grace period, after it started another command.
#[cfg(unix)]
#[tokio::test]
async fn a_crash_during_the_grace_period_keeps_the_run_recoverable() {
    use seigyo::queue::TaskStatus;
    for (name, crash) in [("panic", "exit 101"), ("signal", "kill -ABRT $$")] {
        let (dir, store, mut runtime, _) = with_running_task(&format!("grace-{name}"));
        let mut command = tokio::process::Command::new("/bin/bash");
        let script = format!(
            r#"ulimit -c 0
crash() {{
    set -m
    sleep 30 </dev/null >/dev/null 2>&1 &
    echo $! > "$0/command"
    {crash}
}}
trap crash TERM
echo ready
while :; do sleep 0.01; done"#
        );
        command.args(["-c", &script]).arg(&dir.0);
        runtime.start_process(AgentRole::Coder, command);
        timeout(Duration::from_secs(8), async {
            while !matches!(
                runtime.next_action(),
                Some(Action::Agent(_, AgentEvent::Raw(_)))
            ) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            runtime.stop_all(Duration::from_secs(4)).await;
        })
        .await
        .unwrap();
        assert_eq!(saved_task(&store), (TaskStatus::Running, None), "{name}");
        let command = std::fs::read_to_string(dir.0.join("command")).unwrap();
        let command = command.trim().parse().unwrap();
        assert!(!process_group::nothing_can_run(command).await);
        assert!(process_group::confirm_stopped(command, StopRule::NothingCanRun).await);
    }
}

#[cfg(unix)]
#[test]
fn only_a_deliberate_exit_counts_as_a_shutdown() {
    use std::os::unix::process::ExitStatusExt;
    let code = |code: i32| std::process::ExitStatus::from_raw(code << 8);
    let signal = std::process::ExitStatus::from_raw;
    for status in [code(0), code(1), code(143), signal(15)] {
        assert!(process_group::is_shutdown(status), "{status}");
    }
    for status in [code(101), code(2), signal(6), signal(9), signal(11)] {
        assert!(!process_group::is_shutdown(status), "{status}");
    }
}
