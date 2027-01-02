use super::*;

/// Starts a process that ends on SIGTERM and is collected at once.
async fn start(script: &str) -> (ProcessGroup, WatchdogHandle, u32) {
    let watchdog = WatchdogHandle::default();
    let group = ProcessGroup::new(watchdog.clone());
    let mut command = Command::new("/bin/bash");
    command.args(["-c", script]).process_group(0);
    let mut child = command.spawn().unwrap();
    let id = child.id().unwrap();
    group.started(id);
    tokio::spawn(async move { child.wait().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    (group, watchdog, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_that_ends_during_the_grace_period_is_never_signaled_again() {
    let (group, watchdog, id) = start("sleep 30").await;
    let mut guard = GroupGuard::with_grace(group.clone());
    guard.stop_now();
    // There is no await between the stop and these checks, so no retry task confirmed it.
    assert_eq!(group.running_id(), None);
    assert!(watchdog.is_idle());
    assert!(!group.0.forced.load(Ordering::Acquire));
    drop(guard);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!group.0.forced.load(Ordering::Acquire), "a retry task ran");
    assert!(is_gone(id).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_that_outlives_the_grace_period_is_killed_and_confirmed() {
    let (group, watchdog, id) = start("trap '' TERM; while :; do sleep 1; done").await;
    drop(GroupGuard::with_grace(group));
    timeout(Duration::from_secs(5), async {
        while !watchdog.is_idle() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(nothing_can_run(id).await);
}

#[test]
fn only_a_missing_group_counts_as_gone() {
    let output = |script: &str| {
        std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .unwrap()
    };
    assert!(reports_no_group(&output(
        "echo 'No such process' >&2; exit 1"
    )));
    assert!(!reports_no_group(&output(
        "echo 'Operation not permitted' >&2; exit 1"
    )));
    assert!(!reports_no_group(&output("exit 0")));
}
