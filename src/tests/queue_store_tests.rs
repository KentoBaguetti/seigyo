use super::*;
use crate::{
    profiles::{CODER, REVIEWER},
    queue::{INTERRUPTED_NOTE, QueueMode, TaskId, TaskSpec, TaskStatus},
    settings::ProjectSettings,
};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "seigyo-queue-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn spawn_worker() -> Self {
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        Self(Some(child))
    }

    fn assert_alive(&mut self) {
        let child = self.0.as_mut().expect("child still tracked");
        assert!(
            child.try_wait().unwrap().is_none(),
            "expected worker child process to still be alive"
        );
    }

    fn stop_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop_and_wait();
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let result = settings::git_command(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn discover_matches_project_settings_across_worktrees_branches_same_name_and_outside_git() {
    let dir = Directory::new();
    let one = dir.0.join("one/project");
    let two = dir.0.join("two/project");
    let outside = dir.0.join("plain");
    let config = dir.0.join("config");
    for path in [&one, &two, &outside] {
        fs::create_dir_all(path).unwrap();
    }
    for repo in [&one, &two] {
        git(repo, &["init", "-q"]);
    }
    git(&one, &["commit", "--allow-empty", "-m", "initial"]);
    git(&one, &["checkout", "-b", "feature-branch"]);
    git(&one, &["worktree", "add", "--detach", "../linked"]);
    let sub = one.join("nested/sub dir");
    fs::create_dir_all(&sub).unwrap();
    let linked = dir.0.join("one/linked");

    let base_store = QueueStore::discover(&config, &one).unwrap();
    let base_settings = ProjectSettings::discover(&config, &one).unwrap();
    assert_eq!(base_store.key(), base_settings.key());
    assert_eq!(
        base_store.path(),
        config
            .join("queues")
            .join(format!("{:016x}.json", settings::fnv1a(base_store.key())))
    );

    // Branch switches, subdirectories, and linked worktrees all map to the same queue file.
    for path in [&one, &sub, &linked] {
        let store = QueueStore::discover(&config, path).unwrap();
        let proj = ProjectSettings::discover(&config, path).unwrap();
        assert_eq!(store.key(), proj.key());
        assert_eq!(store.path(), base_store.path());
    }

    // Same-name repo in another directory gets a distinct queue file.
    let other_store = QueueStore::discover(&config, &two).unwrap();
    let other_settings = ProjectSettings::discover(&config, &two).unwrap();
    assert_eq!(other_store.key(), other_settings.key());
    assert_ne!(other_store.path(), base_store.path());

    // Outside-Git directory uses its canonicalized directory path and matches ProjectSettings.
    let plain_store = QueueStore::discover(&config, &outside).unwrap();
    let plain_settings = ProjectSettings::discover(&config, &outside).unwrap();
    assert_eq!(plain_store.key(), plain_settings.key());
    assert_eq!(
        Path::new(plain_store.key()),
        outside.canonicalize().unwrap()
    );
    assert_ne!(plain_store.path(), base_store.path());
}

#[test]
fn outside_git_discover_is_isolated_when_tmpdir_is_inside_a_git_checkout() {
    let outer = Directory::new();
    let repo = outer.0.join("checkout");
    let nested_tmp = repo.join("tmp");
    fs::create_dir_all(&nested_tmp).unwrap();
    git(&repo, &["init", "-q"]);

    let output = Command::new(std::env::current_exe().unwrap())
        .env("TMPDIR", &nested_tmp)
        .args([
            "--exact",
            "queue_store::tests::discover_matches_project_settings_across_worktrees_branches_same_name_and_outside_git",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn missing_file_loads_empty_paused_queue_without_creating_files() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let snapshot = store.inspect().unwrap();
    assert!(snapshot.queue.is_empty());
    assert_eq!(snapshot.queue.mode(), QueueMode::Paused);
    assert_eq!(snapshot.queue.next_id(), 1);
    assert_eq!(snapshot.active_run, None);
    assert!(!snapshot.recovery_required);
    assert!(!config.exists());
    assert!(!store.path().exists());
}

#[test]
fn save_and_load_round_trip_schema_and_preserve_running_until_explicit_recovery() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner, mut queue) = store.take_ownership().unwrap();
    let token = owner.token().to_owned();
    queue
        .enqueue(
            TaskSpec::new(
                "Add CSV export",
                "Export run summaries to a CSV file path via --csv.",
                vec![
                    "Write RFC 4180 CSV with header row".into(),
                    "Add unit tests for commas and quotes".into(),
                ],
            ),
            "user.rust-engineer",
            REVIEWER,
        )
        .unwrap();
    queue
        .enqueue(
            TaskSpec::new("Second", "Follow-up", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    queue
        .enqueue(TaskSpec::new("Third", "Skip me", vec![]), CODER, REVIEWER)
        .unwrap();
    queue.skip(TaskId(3)).unwrap();
    queue.resume();
    queue.dequeue_next().unwrap(); // Task 1 is Running, queue is Auto.

    owner.try_save(&queue).unwrap();
    let active_run = owner.active_run().cloned().expect("active run recorded");
    assert_eq!(active_run.task_id, TaskId(1));

    // Check serialized JSON structure matches the schema with owner_token and active_run.
    let raw = fs::read(store.path()).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            store.key(): {
                "version": 1,
                "owner_token": token,
                "active_run": {
                    "task_id": 1,
                    "run_id": active_run.run_id
                },
                "next_id": 4,
                "tasks": [
                    {
                        "id": 1,
                        "title": "Add CSV export",
                        "goal": "Export run summaries to a CSV file path via --csv.",
                        "acceptance_criteria": [
                            "Write RFC 4180 CSV with header row",
                            "Add unit tests for commas and quotes"
                        ],
                        "coder_profile": "user.rust-engineer",
                        "reviewer_profile": REVIEWER,
                        "status": "Running",
                        "note": null
                    },
                    {
                        "id": 2,
                        "title": "Second",
                        "goal": "Follow-up",
                        "acceptance_criteria": [],
                        "coder_profile": CODER,
                        "reviewer_profile": REVIEWER,
                        "status": "Queued",
                        "note": null
                    },
                    {
                        "id": 3,
                        "title": "Third",
                        "goal": "Skip me",
                        "acceptance_criteria": [],
                        "coder_profile": CODER,
                        "reviewer_profile": REVIEWER,
                        "status": "Skipped",
                        "note": null
                    }
                ]
            }
        })
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // While owner holds the running guard, inspect reports live running (not recovery_required).
    let live_snapshot = store.inspect().unwrap();
    assert_eq!(live_snapshot.queue.mode(), QueueMode::Paused);
    assert_eq!(
        live_snapshot.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert_eq!(live_snapshot.active_run.as_ref(), Some(&active_run));
    assert!(!live_snapshot.recovery_required);

    // Explicit recovery is blocked while the owner still holds the live guard.
    assert!(
        store
            .try_recover_interrupted_run(&active_run, WorkerStoppedConfirmation::confirmed())
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Dropping the owner still preserves Running on read-only load and flags recovery_required.
    drop(owner);
    let bytes_before_load = fs::read(store.path()).unwrap();
    let dropped_snapshot = store.inspect().unwrap();
    assert_eq!(
        dropped_snapshot.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert_eq!(dropped_snapshot.active_run.as_ref(), Some(&active_run));
    assert!(dropped_snapshot.recovery_required);
    assert_eq!(fs::read(store.path()).unwrap(), bytes_before_load);

    // Normal takeover is rejected with RecoveryRequired until explicit recovery runs.
    let err = store.take_ownership().unwrap_err();
    assert!(err.is_recovery_required());
    assert_eq!(err.active_run(), Some(&active_run));

    // Explicit recovery converts the targeted run to NeedsAttention and keeps queue Paused.
    let recovered = store
        .recover_interrupted_run(&active_run, WorkerStoppedConfirmation::confirmed())
        .unwrap();
    assert_eq!(recovered.mode(), QueueMode::Paused);
    let task1 = recovered.get(TaskId(1)).unwrap();
    assert_eq!(task1.status, TaskStatus::NeedsAttention);
    assert_eq!(task1.note.as_deref(), Some(INTERRUPTED_NOTE));
    assert_eq!(recovered.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
    assert_eq!(
        recovered.get(TaskId(3)).unwrap().status,
        TaskStatus::Skipped
    );

    // Takeover now succeeds cleanly.
    let (new_owner, owned_queue) = store.take_ownership().unwrap();
    assert_ne!(new_owner.token(), token);
    assert_eq!(owned_queue.mode(), QueueMode::Paused);
    assert_eq!(
        owned_queue.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
}

#[test]
fn live_child_process_keeps_running_preserved_and_blocks_takeover_until_confirmed_exit() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner_a, mut queue_a) = store.take_ownership().unwrap();
    queue_a
        .enqueue(
            TaskSpec::new("Long build", "Run worker", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    queue_a.resume();
    queue_a.dequeue_next().unwrap();
    owner_a.try_save(&queue_a).unwrap();
    let first_run = owner_a.active_run().cloned().unwrap();

    // Launch a real child worker process and drop the owner handle while the child stays alive.
    let mut worker = ChildGuard::spawn_worker();
    drop(owner_a);
    worker.assert_alive();

    // Read-only load preserves Running; inspect flags recovery_required; takeover is rejected.
    let view = store.load().unwrap();
    assert_eq!(view.get(TaskId(1)).unwrap().status, TaskStatus::Running);
    assert_eq!(view.get(TaskId(1)).unwrap().note, None);

    let snapshot = store.inspect().unwrap();
    assert!(snapshot.recovery_required);
    assert_eq!(snapshot.active_run.as_ref(), Some(&first_run));

    let err = store.take_ownership().unwrap_err();
    assert!(err.is_recovery_required());
    assert_eq!(err.active_run(), Some(&first_run));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_recovery_required()
    );

    // Wrong run ID cannot recover the active run.
    let wrong_run = ActiveRun {
        task_id: TaskId(1),
        run_id: "wrong-run-id".to_owned(),
    };
    assert!(
        store
            .recover_interrupted_run(&wrong_run, WorkerStoppedConfirmation::confirmed())
            .unwrap_err()
            .is_stale_run()
    );

    // Confirm the child worker actually exited before applying explicit recovery.
    worker.stop_and_wait();

    let recovered = store
        .recover_interrupted_run(&first_run, WorkerStoppedConfirmation::confirmed())
        .unwrap();
    assert_eq!(recovered.mode(), QueueMode::Paused);
    assert_eq!(
        recovered.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
    assert_eq!(
        recovered.get(TaskId(1)).unwrap().note.as_deref(),
        Some(INTERRUPTED_NOTE)
    );

    // Takeover succeeds after recovery; starting a new run invalidates the old run ID.
    let (mut owner_b, mut queue_b) = store.take_ownership().unwrap();
    queue_b.retry(TaskId(1)).unwrap();
    queue_b.resume();
    queue_b.dequeue_next().unwrap();
    owner_b.try_save(&queue_b).unwrap();
    let second_run = owner_b.active_run().cloned().unwrap();
    assert_ne!(second_run.run_id, first_run.run_id);

    // Replaying stale recovery for first_run cannot affect second_run.
    assert!(
        store
            .recover_interrupted_run(&first_run, WorkerStoppedConfirmation::confirmed())
            .unwrap_err()
            .is_stale_run()
    );
    assert_eq!(
        store.load().unwrap().get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
}

#[test]
fn terminated_owner_subprocess_with_live_child_blocks_takeover_until_confirmed_exit() {
    if let (Ok(config), Ok(project)) = (
        std::env::var("SEIGYO_OWNER_HELPER_CONFIG"),
        std::env::var("SEIGYO_OWNER_HELPER_PROJECT"),
    ) {
        let store = QueueStore::discover(Path::new(&config), Path::new(&project)).unwrap();
        let (mut owner, mut queue) = store.take_ownership().unwrap();
        queue
            .enqueue(
                TaskSpec::new("Subprocess task", "Run in helper", vec![]),
                CODER,
                REVIEWER,
            )
            .unwrap();
        queue.resume();
        queue.dequeue_next().unwrap();
        owner.try_save(&queue).unwrap();
        // Exit without finishing the task to simulate a terminated owner process.
        return;
    }

    let dir = Directory::new();
    let config = dir.0.join("config");
    let project = dir.0.join("project");
    fs::create_dir_all(&project).unwrap();
    let store = QueueStore::discover(&config, &project).unwrap();

    let mut worker = ChildGuard::spawn_worker();
    let output = Command::new(std::env::current_exe().unwrap())
        .env("SEIGYO_OWNER_HELPER_CONFIG", &config)
        .env("SEIGYO_OWNER_HELPER_PROJECT", &project)
        .args([
            "--exact",
            "queue_store::tests::terminated_owner_subprocess_with_live_child_blocks_takeover_until_confirmed_exit",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "helper failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Owner process exited while the worker child is still alive.
    worker.assert_alive();
    let snapshot = store.inspect().unwrap();
    assert_eq!(
        snapshot.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert!(snapshot.recovery_required);
    let run = snapshot.active_run.expect("active run persisted");

    // Takeover stays blocked while the child process is still alive.
    let err = store.take_ownership().unwrap_err();
    assert!(err.is_recovery_required());
    assert_eq!(err.active_run(), Some(&run));

    // After confirming the child stopped, recovery and takeover succeed.
    worker.stop_and_wait();
    let recovered = store
        .recover_interrupted_run(&run, WorkerStoppedConfirmation::confirmed())
        .unwrap();
    assert_eq!(
        recovered.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
    let (_owner, queue) = store.take_ownership().unwrap();
    assert_eq!(queue.mode(), QueueMode::Paused);
    assert_eq!(
        queue.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
}

#[test]
fn ownership_transfer_prevents_lost_tasks_and_duplicate_dequeues() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    // Session A takes ownership and saves Task 1.
    let (mut owner_a, mut queue_a) = store.take_ownership().unwrap();
    queue_a
        .enqueue(
            TaskSpec::new("Task 1", "Initial task", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner_a.try_save(&queue_a).unwrap();

    // Session B takes ownership and receives the latest queue (Task 1).
    let (mut owner_b, mut queue_b) = store.take_ownership().unwrap();
    assert_ne!(owner_a.token(), owner_b.token());
    assert_eq!(queue_b.len(), 1);
    assert_eq!(queue_b.get(TaskId(1)).unwrap().title, "Task 1");

    // Session B enqueues Task 2 (ID 2) and saves.
    queue_b
        .enqueue(
            TaskSpec::new("Task 2 from B", "Owned by B", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner_b.try_save(&queue_b).unwrap();

    // Former owner A tries to enqueue a conflicting Task 2 (same ID 2) and save -> rejected.
    queue_a
        .enqueue(
            TaskSpec::new("Conflicting task from A", "Stale write", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    let err = owner_a.try_save(&queue_a).unwrap_err();
    assert!(err.is_ownership_lost());
    assert_eq!(err.to_string(), OWNERSHIP_LOST_MESSAGE);

    // Also reject a stale dequeue attempt from former owner A.
    queue_a.resume();
    queue_a.dequeue_next().unwrap();
    let dequeue_err = owner_a.try_save(&queue_a).unwrap_err();
    assert!(dequeue_err.is_ownership_lost());
    assert_eq!(dequeue_err.to_string(), OWNERSHIP_LOST_MESSAGE);

    // Verify Task 2 from B was not lost and Task 1 was not dequeued by A.
    let view = store.load().unwrap();
    assert_eq!(view.len(), 2);
    assert_eq!(view.get(TaskId(1)).unwrap().status, TaskStatus::Queued);
    assert_eq!(view.get(TaskId(2)).unwrap().title, "Task 2 from B");

    // Session A must take ownership again to reload the latest queue before writing.
    let (mut owner_a2, mut reloaded_a) = store.take_ownership().unwrap();
    assert_eq!(reloaded_a.len(), 2);
    assert_eq!(reloaded_a.next_id(), 3);
    reloaded_a
        .enqueue(
            TaskSpec::new("Task 3 from A", "After reload", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner_a2.try_save(&reloaded_a).unwrap();

    // Session B is now the former owner and cannot write without taking ownership again.
    let err_b = owner_b.try_save(&queue_b).unwrap_err();
    assert!(err_b.is_ownership_lost());
    assert_eq!(err_b.to_string(), OWNERSHIP_LOST_MESSAGE);

    let final_queue = store.load().unwrap();
    assert_eq!(
        final_queue
            .tasks()
            .iter()
            .map(|task| (task.id, task.title.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (TaskId(1), "Task 1"),
            (TaskId(2), "Task 2 from B"),
            (TaskId(3), "Task 3 from A"),
        ]
    );
}

#[test]
fn takeover_is_blocked_while_a_task_is_running_and_allowed_once_finished_or_cancelled() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner_a, mut queue_a) = store.take_ownership().unwrap();
    queue_a
        .enqueue(TaskSpec::new("Build", "Compile", vec![]), CODER, REVIEWER)
        .unwrap();
    queue_a.resume();
    queue_a.dequeue_next().unwrap();
    owner_a.try_save(&queue_a).unwrap();
    let first_run = owner_a.active_run().cloned().unwrap();
    let running_snapshot = fs::read(store.path()).unwrap();

    // Both blocking and nonblocking takeover are rejected while Task 1 is running.
    let err = store.take_ownership().unwrap_err();
    assert!(err.is_takeover_blocked());
    assert_eq!(err.active_run(), Some(&first_run));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    assert_eq!(fs::read(store.path()).unwrap(), running_snapshot);

    // Read-only session still sees Task 1 as Running.
    let view = store.load().unwrap();
    assert_eq!(view.get(TaskId(1)).unwrap().status, TaskStatus::Running);

    // Owner A can still enqueue another task while Task 1 runs, keeping the same run_id.
    queue_a
        .enqueue(TaskSpec::new("Test", "Run tests", vec![]), CODER, REVIEWER)
        .unwrap();
    owner_a.try_save(&queue_a).unwrap();
    assert_eq!(owner_a.active_run(), Some(&first_run));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Owner A cancels / stops Task 1: ordinary save cannot clear active_run; finish_run does.
    queue_a
        .finish_running(false, Some("Cancelled by user".into()))
        .unwrap();
    assert!(
        owner_a
            .try_save(&queue_a)
            .unwrap_err()
            .is_active_run_in_progress()
    );
    let finished_a = owner_a
        .try_finish_run(
            &first_run,
            RunOutcome::NeedsAttention(Some("Cancelled by user".into())),
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap();
    assert_eq!(owner_a.active_run(), None);
    assert_eq!(
        finished_a.get(TaskId(1)).unwrap().note.as_deref(),
        Some("Cancelled by user")
    );

    // Now Session B can take ownership and sees both tasks.
    let (mut owner_b, mut queue_b) = store.take_ownership().unwrap();
    assert_eq!(queue_b.len(), 2);
    assert_eq!(
        queue_b.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
    assert_eq!(queue_b.get(TaskId(2)).unwrap().status, TaskStatus::Queued);

    // Session B starts Task 2 -> blocks Session A from taking ownership back until Task 2 passes.
    queue_b.resume();
    assert_eq!(queue_b.dequeue_next().unwrap().id, TaskId(2));
    owner_b.try_save(&queue_b).unwrap();
    let second_run = owner_b.active_run().cloned().unwrap();
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    let finished_b = owner_b
        .try_finish_run(
            &second_run,
            RunOutcome::Passed,
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap();
    assert_eq!(
        finished_b.get(TaskId(2)).unwrap().status,
        TaskStatus::Passed
    );

    let (_owner_a2, queue_a2) = store.take_ownership().unwrap();
    assert_eq!(queue_a2.get(TaskId(2)).unwrap().status, TaskStatus::Passed);
}

#[test]
fn ordinary_save_with_older_snapshot_cannot_clear_active_run_while_child_runs() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner_a, mut queue_a) = store.take_ownership().unwrap();
    queue_a
        .enqueue(
            TaskSpec::new("Task 1", "Primary work", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner_a.try_save(&queue_a).unwrap();

    // Capture an older snapshot from before Task 1 was dequeued.
    let mut older_snapshot = queue_a.clone();

    // Dequeue Task 1, persist the active run, and start a real child worker.
    queue_a.resume();
    queue_a.dequeue_next().unwrap();
    owner_a.try_save(&queue_a).unwrap();
    let active_run = owner_a.active_run().cloned().unwrap();
    let persisted_before = fs::read(store.path()).unwrap();
    let mut worker = ChildGuard::spawn_worker();

    // A routine enqueue on the older snapshot (without the Running task) must be rejected.
    older_snapshot
        .enqueue(
            TaskSpec::new("Task 2", "Routine enqueue", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    let err = owner_a.try_save(&older_snapshot).unwrap_err();
    assert!(err.is_active_run_in_progress());
    assert_eq!(err.active_run(), Some(&active_run));
    assert!(
        owner_a
            .save(&older_snapshot)
            .unwrap_err()
            .is_active_run_in_progress()
    );

    // The worker is still alive, the persisted run and lock stay intact, and takeover stays blocked.
    worker.assert_alive();
    assert_eq!(fs::read(store.path()).unwrap(), persisted_before);
    assert_eq!(owner_a.active_run(), Some(&active_run));
    assert!(storage::is_locked(&store.running_lock_path()).unwrap());
    assert!(store.take_ownership().unwrap_err().is_takeover_blocked());
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Ordinary save also rejects switching to a different running task without finishing run 1.
    let mut swapped_running = queue_a.clone();
    swapped_running
        .enqueue(TaskSpec::new("Task 2", "Next", vec![]), CODER, REVIEWER)
        .unwrap();
    swapped_running.finish_running(true, None).unwrap();
    swapped_running.dequeue_next().unwrap();
    assert_eq!(swapped_running.running().map(|t| t.id), Some(TaskId(2)));
    assert!(
        owner_a
            .try_save(&swapped_running)
            .unwrap_err()
            .is_active_run_in_progress()
    );

    // finish_run rejects wrong run IDs.
    let wrong_run = ActiveRun {
        task_id: TaskId(1),
        run_id: "wrong-run-id".to_owned(),
    };
    assert!(
        owner_a
            .try_finish_run(
                &wrong_run,
                RunOutcome::Passed,
                WorkerStoppedConfirmation::confirmed()
            )
            .unwrap_err()
            .is_stale_run()
    );

    // After confirming the child worker exited, finish_run clears the active run and releases the guard.
    worker.stop_and_wait();
    queue_a.finish_running(true, None).unwrap();
    assert!(
        owner_a
            .try_save(&queue_a)
            .unwrap_err()
            .is_active_run_in_progress()
    );
    let finished = owner_a
        .try_finish_run(
            &active_run,
            RunOutcome::Passed,
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap();
    assert_eq!(finished.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(owner_a.active_run(), None);
    assert!(!storage::is_locked(&store.running_lock_path()).unwrap());

    let (_owner_b, queue_b) = store.take_ownership().unwrap();
    assert_eq!(queue_b.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
}

#[test]
fn finish_run_preserves_tasks_enqueued_while_running_and_ordinary_save_rejects_stale_next_id() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner, mut queue) = store.take_ownership().unwrap();
    queue
        .enqueue(
            TaskSpec::new("Task 1", "Active task", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();
    owner.try_save(&queue).unwrap();
    let active_run = owner.active_run().cloned().unwrap();

    // Capture a stale snapshot that still has Task 1 Running and next_id == 2.
    let stale_running_snapshot = queue.clone();

    // Enqueue and save Task 2 while Task 1 is active (next_id advances to 3).
    queue
        .enqueue(
            TaskSpec::new("Task 2", "Added during run", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner.try_save(&queue).unwrap();

    // An ordinary save with the stale snapshot (next_id 2 < persisted 3) is rejected.
    let stale_err = owner.try_save(&stale_running_snapshot).unwrap_err();
    assert!(stale_err.is_stale_snapshot());
    assert_eq!(store.load().unwrap().len(), 2);
    assert_eq!(store.load().unwrap().next_id(), 3);

    // Completing Task 1 applies only Task 1's result under the lock, preserving Task 2 and next_id == 3.
    let completed = owner
        .try_finish_run(
            &active_run,
            RunOutcome::Passed,
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap();
    assert_eq!(completed.len(), 2);
    assert_eq!(completed.next_id(), 3);
    assert_eq!(completed.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(completed.get(TaskId(2)).unwrap().title, "Task 2");
    assert_eq!(completed.get(TaskId(2)).unwrap().status, TaskStatus::Queued);

    let reloaded = store.load().unwrap();
    assert_eq!(reloaded.len(), 2);
    assert_eq!(reloaded.next_id(), 3);
    assert_eq!(reloaded.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(reloaded.get(TaskId(2)).unwrap().title, "Task 2");
}

#[test]
fn unknown_version_unknown_fields_mismatched_key_or_corrupt_files_error_and_never_overwrite() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();
    let (mut owner, mut fresh) = store.take_ownership().unwrap();
    fresh
        .enqueue(TaskSpec::new("New", "Goal", vec![]), CODER, REVIEWER)
        .unwrap();

    let key = serde_json::to_string(store.key()).unwrap();
    let valid_task = r#"{"id":1,"title":"T","goal":"G","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Queued","note":null}"#;
    let running_task = r#"{"id":1,"title":"T","goal":"G","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Running","note":null}"#;
    let running_task_2 = r#"{"id":2,"title":"T2","goal":"G2","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Running","note":null}"#;

    let cases = [
        "{".to_owned(),
        "{}".to_owned(),
        // Unknown schema version
        format!(r#"{{{key}:{{"version":2,"next_id":1,"tasks":[]}}}}"#),
        format!(r#"{{{key}:{{"version":0,"next_id":1,"tasks":[]}}}}"#),
        // Empty owner_token
        format!(r#"{{{key}:{{"version":1,"owner_token":"  ","next_id":1,"tasks":[]}}}}"#),
        // Invalid active_run invariants
        format!(r#"{{{key}:{{"version":1,"next_id":2,"tasks":[{running_task}]}}}}"#),
        format!(
            r#"{{{key}:{{"version":1,"active_run":{{"task_id":1,"run_id":"r1"}},"next_id":1,"tasks":[]}}}}"#
        ),
        format!(
            r#"{{{key}:{{"version":1,"active_run":{{"task_id":2,"run_id":"r1"}},"next_id":2,"tasks":[{running_task}]}}}}"#
        ),
        format!(
            r#"{{{key}:{{"version":1,"active_run":{{"task_id":1,"run_id":"  "}},"next_id":2,"tasks":[{running_task}]}}}}"#
        ),
        format!(
            r#"{{{key}:{{"version":1,"active_run":[1,"r1"],"next_id":2,"tasks":[{running_task}]}}}}"#
        ),
        format!(
            r#"{{{key}:{{"version":1,"active_run":{{"task_id":1,"run_id":"r1"}},"next_id":3,"tasks":[{running_task},{running_task_2}]}}}}"#
        ),
        // Unknown fields at payload and task levels
        format!(r#"{{{key}:{{"version":1,"next_id":1,"tasks":[],"extra":true}}}}"#),
        format!(
            r#"{{{key}:{{"version":1,"next_id":2,"tasks":[{{"id":1,"title":"T","goal":"G","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Queued","note":null,"unknown":1}}]}}}}"#
        ),
        // Mismatched or duplicate project keys
        r#"{"/other/project":{"version":1,"next_id":1,"tasks":[]}}"#.to_owned(),
        format!(
            r#"{{{key}:{{"version":1,"next_id":1,"tasks":[]}},"/other":{{"version":1,"next_id":1,"tasks":[]}}}}"#
        ),
        format!(
            r#"{{{key}:{{"version":1,"next_id":1,"tasks":[]}},{key}:{{"version":1,"next_id":1,"tasks":[]}}}}"#
        ),
        // Trailing JSON or array representations
        format!(r#"{{{key}:{{"version":1,"next_id":1,"tasks":[]}}}} {{}}"#),
        format!(r#"{{{key}:[1,null,null,1,[]]}}"#),
        format!(
            r#"{{{key}:{{"version":1,"next_id":2,"tasks":[[1,"T","G",[],"builtin.coder","builtin.reviewer","Queued",null]]}}}}"#
        ),
        // Broken ID invariants
        format!(r#"{{{key}:{{"version":1,"next_id":0,"tasks":[]}}}}"#),
        format!(r#"{{{key}:{{"version":1,"next_id":1,"tasks":[{valid_task}]}}}}"#),
        format!(r#"{{{key}:{{"version":1,"next_id":3,"tasks":[{valid_task},{valid_task}]}}}}"#),
        format!(
            r#"{{{key}:{{"version":1,"next_id":2,"tasks":[{{"id":0,"title":"T","goal":"G","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Queued","note":null}}]}}}}"#
        ),
    ];

    for data in cases {
        fs::write(store.path(), &data).unwrap();
        assert!(store.load().is_err(), "load should fail for: {data}");
        assert!(
            store.take_ownership().is_err(),
            "take_ownership should refuse to overwrite: {data}"
        );
        assert!(
            store.try_take_ownership().is_err(),
            "try_take_ownership should refuse to overwrite: {data}"
        );
        assert!(
            owner.try_save(&fresh).is_err(),
            "try_save should refuse to overwrite: {data}"
        );
        assert!(
            owner.save(&fresh).is_err(),
            "save should refuse to overwrite: {data}"
        );
        assert_eq!(
            fs::read(store.path()).unwrap(),
            data.as_bytes(),
            "file must remain untouched for: {data}"
        );
    }
}

#[test]
fn non_regular_queue_path_errors_and_is_not_overwritten() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();
    fs::create_dir_all(store.path()).unwrap();

    let err = store.load().unwrap_err();
    assert_eq!(
        err.io_error().map(io::Error::kind),
        Some(io::ErrorKind::InvalidData)
    );
    assert!(store.try_take_ownership().is_err());
    assert!(store.path().is_dir());
}

#[test]
fn simultaneous_try_save_and_take_ownership_lock_cleanly_without_corrupt_json_or_stray_tmp_files() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let successes = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for thread_id in 0..8usize {
            let store = &store;
            let successes = &successes;
            scope.spawn(move || {
                for iter in 0..10usize {
                    let (mut owner, mut queue) = match store.try_take_ownership() {
                        Ok(pair) => pair,
                        Err(err) if err.is_would_block() => continue,
                        Err(err) => panic!("unexpected try_take_ownership error: {err}"),
                    };
                    queue
                        .enqueue(
                            TaskSpec::new(
                                format!("Thread {thread_id} iter {iter}"),
                                "Concurrent save test",
                                vec!["No corruption".into()],
                            ),
                            CODER,
                            REVIEWER,
                        )
                        .unwrap();
                    match owner.try_save(&queue) {
                        Ok(()) => {
                            successes.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(err) if err.is_would_block() || err.is_ownership_lost() => {}
                        Err(err) => panic!("unexpected try_save error: {err}"),
                    }
                }
            });
        }
    });

    assert!(successes.load(Ordering::Relaxed) > 0);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), successes.load(Ordering::Relaxed));
    assert_eq!(loaded.mode(), QueueMode::Paused);

    // Ensure no stray .tmp files were left behind.
    let queues_dir = store.path().parent().unwrap();
    for entry in fs::read_dir(queues_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "stray temp file found: {name}");
    }
}

#[test]
fn lock_contention_returns_would_block_and_preserves_existing_queue() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner, mut initial) = store.take_ownership().unwrap();
    initial
        .enqueue(TaskSpec::new("Initial", "Keep me", vec![]), CODER, REVIEWER)
        .unwrap();
    owner.try_save(&initial).unwrap();
    let saved_bytes = fs::read(store.path()).unwrap();

    let lock_file = storage::lock(&store.lock_path(), false).unwrap();

    let mut updated = initial.clone();
    updated
        .enqueue(TaskSpec::new("Blocked", "Wait", vec![]), CODER, REVIEWER)
        .unwrap();
    let err = owner.try_save(&updated).unwrap_err();
    assert!(err.is_would_block());
    assert!(store.try_take_ownership().unwrap_err().is_would_block());
    assert_eq!(fs::read(store.path()).unwrap(), saved_bytes);

    drop(lock_file);
    owner.try_save(&updated).unwrap();
    assert_eq!(store.load().unwrap().len(), 2);
}

#[test]
fn simultaneous_blocking_takeover_and_save_never_loses_accepted_tasks() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let saved = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for i in 0..8usize {
            let store = &store;
            let saved = &saved;
            scope.spawn(move || {
                loop {
                    let (mut owner, mut queue) = store.take_ownership().unwrap();
                    queue
                        .enqueue(
                            TaskSpec::new(format!("Task {i}"), "Blocking save", vec![]),
                            CODER,
                            REVIEWER,
                        )
                        .unwrap();
                    match owner.save(&queue) {
                        Ok(()) => {
                            saved.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Err(err) if err.is_ownership_lost() => continue,
                        Err(err) => panic!("unexpected save error: {err}"),
                    }
                }
            });
        }
    });

    assert_eq!(saved.load(Ordering::Relaxed), 8);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), 8);
    assert_eq!(loaded.next_id(), 9);
    let queues_dir = store.path().parent().unwrap();
    for entry in fs::read_dir(queues_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "stray temp file found: {name}");
    }
}

#[test]
fn failed_running_transitions_keep_running_lock_consistent_with_disk() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let (mut owner, mut queue) = store.take_ownership().unwrap();
    queue
        .enqueue(TaskSpec::new("Task 1", "Run", vec![]), CODER, REVIEWER)
        .unwrap();
    owner.try_save(&queue).unwrap();

    let temp_blocker = store
        .path()
        .with_added_extension(format!("{}.tmp", std::process::id()));

    // Fail Idle -> Running write: running lock and active_run must NOT remain held.
    fs::write(&temp_blocker, b"unrelated").unwrap();
    let mut running_queue = queue.clone();
    running_queue.resume();
    running_queue.dequeue_next().unwrap();
    let err = owner.try_save(&running_queue).unwrap_err();
    assert_eq!(
        err.io_error().map(io::Error::kind),
        Some(io::ErrorKind::AlreadyExists)
    );
    fs::remove_file(&temp_blocker).unwrap();
    assert_eq!(owner.active_run(), None);
    assert!(!storage::is_locked(&store.running_lock_path()).unwrap());

    // Now persist Running cleanly.
    owner.try_save(&running_queue).unwrap();
    let active_run = owner.active_run().cloned().unwrap();
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Fail Running -> Passed finish_run: running lock and active_run MUST stay held while disk still shows Running.
    fs::write(&temp_blocker, b"unrelated").unwrap();
    let err = owner
        .try_finish_run(
            &active_run,
            RunOutcome::Passed,
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap_err();
    assert_eq!(
        err.io_error().map(io::Error::kind),
        Some(io::ErrorKind::AlreadyExists)
    );
    fs::remove_file(&temp_blocker).unwrap();
    assert_eq!(owner.active_run(), Some(&active_run));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    assert!(
        store
            .try_recover_interrupted_run(&active_run, WorkerStoppedConfirmation::confirmed())
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Once finish_run succeeds, takeover is allowed again.
    let finished = owner
        .try_finish_run(
            &active_run,
            RunOutcome::Passed,
            WorkerStoppedConfirmation::confirmed(),
        )
        .unwrap();
    assert_eq!(finished.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(owner.active_run(), None);
    let (_new_owner, reloaded) = store.take_ownership().unwrap();
    assert_eq!(reloaded.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
}

#[test]
fn simultaneous_try_claim_new_allows_only_one_owner_without_replacing_token() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let mut q1 = TaskQueue::new();
    q1.enqueue(TaskSpec::new("First", "Winner", vec![]), CODER, REVIEWER)
        .unwrap();
    let mut q2 = TaskQueue::new();
    q2.enqueue(TaskSpec::new("Second", "Loser", vec![]), CODER, REVIEWER)
        .unwrap();

    let (r1, r2) = std::thread::scope(|scope| {
        let s1 = &store;
        let s2 = &store;
        let t1 = scope.spawn(move || s1.claim_new(&q1));
        let t2 = scope.spawn(move || s2.claim_new(&q2));
        (t1.join().unwrap(), t2.join().unwrap())
    });

    match (r1, r2) {
        (Ok(mut winner), Err(loser)) | (Err(loser), Ok(mut winner)) => {
            assert!(loser.is_ownership_lost());
            let loaded = store.load().unwrap();
            assert_eq!(loaded.len(), 1);
            // Winner's token is still valid and was never replaced by the loser.
            winner.try_save(&loaded).unwrap();
        }
        other => panic!("expected exactly one claim_new winner, got {other:?}"),
    }
}
