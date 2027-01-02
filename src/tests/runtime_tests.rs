use super::*;
use crate::event::AgentRole;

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
        pgid: ProcessGroup::default(),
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
    let pgid = *runtime.planner.as_ref().unwrap().pgid.get().unwrap();
    assert!(!no_helper_can_run(pgid).await);

    timeout(
        Duration::from_secs(5),
        runtime.stop_planner(Duration::from_secs(3)),
    )
    .await
    .unwrap();
    assert!(runtime.planner.is_none());
    assert!(no_helper_can_run(pgid).await, "planner helper survived");
}

/// A parent that does not collect its processes can leave defunct ones in a stopped group.
#[cfg(unix)]
async fn no_helper_can_run(pgid: u32) -> bool {
    agent::process_group_is_gone(pgid).await
        || crate::defunct::only_defunct_members_remain(pgid).await
        // The last defunct process can go between the first two checks.
        || agent::process_group_is_gone(pgid).await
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
    assert!(!no_helper_can_run(pgid).await);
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
        slot.pgid.set(pgid).unwrap();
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
        assert!(no_helper_can_run(pgid).await);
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
        assert!(!agent::process_group_is_gone(pgid).await);
        assert_eq!(only_defunct_members_remain(pgid).await, !live_helper);

        let mut runtime = Runtime {
            planner_cleanup: Some(PlannerCleanup::start(Some(pgid))),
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
        assert!(!no_helper_can_run(pgid).await);
        runtime_for(pgid).stop_planner(Duration::from_secs(3)).await;
        assert!(no_helper_can_run(pgid).await);
        if let Some(mut leader) = leader {
            assert!(!agent::process_group_is_gone(pgid).await);
            leader.wait().unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_waits_for_a_running_planner_cleanup() {
    assert_shutdown_stops_helpers(|pgid| Runtime {
        planner_cleanup: Some(PlannerCleanup::start(Some(pgid))),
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
        slot.pgid.set(unrelated).unwrap();
        runtime.planner = Some(slot);
        drop(events);
        let task = if finished {
            tokio::spawn(async {})
        } else {
            tokio::spawn(std::future::pending())
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(task.is_finished(), finished);
        runtime.planner_cleanup = Some(PlannerCleanup { task });

        let start = std::time::Instant::now();
        runtime.stop_planner(Duration::from_millis(200)).await;
        let elapsed = start.elapsed();
        assert_eq!(elapsed < Duration::from_millis(150), finished);
        assert!(elapsed < Duration::from_secs(2));
        assert!(!no_helper_can_run(unrelated).await);
    }
    agent::clean_up_planner_group(unrelated).await;
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_starts_cleanup_for_an_active_planner_that_cannot_confirm_its_stop() {
    assert_shutdown_stops_helpers(|pgid| {
        let (mut runtime, events, _commands) = active(AgentRole::Coder);
        let slot = runtime.active.take().unwrap();
        slot.pgid.set(pgid).unwrap();
        runtime.planner = Some(slot);
        events
            .try_send(AgentEvent::UnconfirmedStop("lost".into()))
            .unwrap();
        runtime
    })
    .await;
}
