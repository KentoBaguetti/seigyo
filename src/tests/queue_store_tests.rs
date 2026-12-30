use super::*;
use crate::{
    profiles::{CODER, REVIEWER},
    queue::{INTERRUPTED_NOTE, QueueMode, TaskId, TaskSpec, TaskStatus},
    settings::ProjectSettings,
};
use std::{
    fs::{self, File},
    path::PathBuf,
    process::Command,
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

    let queue = store.load().unwrap();
    assert!(queue.is_empty());
    assert_eq!(queue.mode(), QueueMode::Paused);
    assert_eq!(queue.next_id(), 1);
    assert!(!config.exists());
    assert!(!store.path().exists());
}

#[test]
fn save_and_load_round_trip_schema_and_recover_running_tasks() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    let mut queue = TaskQueue::new();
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

    store.try_save(&queue).unwrap();

    // Check serialized JSON structure matches the plan schema.
    let raw = fs::read(store.path()).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            store.key(): {
                "version": 1,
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

    // Reload converts Running -> NeedsAttention with note and forces QueueMode::Paused.
    let reloaded = store.load().unwrap();
    assert_eq!(reloaded.mode(), QueueMode::Paused);
    assert_eq!(reloaded.next_id(), 4);
    assert_eq!(reloaded.len(), 3);
    let task1 = reloaded.get(TaskId(1)).unwrap();
    assert_eq!(task1.status, TaskStatus::NeedsAttention);
    assert_eq!(task1.note.as_deref(), Some(INTERRUPTED_NOTE));
    assert_eq!(reloaded.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
    assert_eq!(reloaded.get(TaskId(3)).unwrap().status, TaskStatus::Skipped);
}

#[test]
fn unknown_version_unknown_fields_mismatched_key_or_corrupt_files_error_and_never_overwrite() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let key = serde_json::to_string(store.key()).unwrap();

    let mut fresh = TaskQueue::new();
    fresh
        .enqueue(TaskSpec::new("New", "Goal", vec![]), CODER, REVIEWER)
        .unwrap();

    let valid_task = r#"{"id":1,"title":"T","goal":"G","acceptance_criteria":[],"coder_profile":"builtin.coder","reviewer_profile":"builtin.reviewer","status":"Queued","note":null}"#;

    let cases = [
        "{".to_owned(),
        "{}".to_owned(),
        // Unknown schema version
        format!(r#"{{{key}:{{"version":2,"next_id":1,"tasks":[]}}}}"#),
        format!(r#"{{{key}:{{"version":0,"next_id":1,"tasks":[]}}}}"#),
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
        format!(r#"{{{key}:[1,1,[]]}}"#),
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
            store.try_save(&fresh).is_err(),
            "try_save should refuse to overwrite: {data}"
        );
        assert!(
            store.save(&fresh).is_err(),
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

    let queue = TaskQueue::new();
    let err = store.load().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(store.try_save(&queue).is_err());
    assert!(store.path().is_dir());
}

#[test]
fn simultaneous_try_save_calls_lock_cleanly_without_corrupt_json_or_stray_tmp_files() {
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
                    let mut queue = TaskQueue::new();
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
                    match store.try_save(&queue) {
                        Ok(()) => {
                            successes.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                        Err(err) => panic!("unexpected try_save error: {err}"),
                    }
                }
            });
        }
    });

    assert!(successes.load(Ordering::Relaxed) > 0);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), 1);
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

    let mut initial = TaskQueue::new();
    initial
        .enqueue(TaskSpec::new("Initial", "Keep me", vec![]), CODER, REVIEWER)
        .unwrap();
    store.try_save(&initial).unwrap();
    let saved_bytes = fs::read(store.path()).unwrap();

    let lock_file = File::open(store.path().with_added_extension("lock")).unwrap();
    lock_file.lock().unwrap();

    let mut updated = initial.clone();
    updated
        .enqueue(TaskSpec::new("Blocked", "Wait", vec![]), CODER, REVIEWER)
        .unwrap();
    let err = store.try_save(&updated).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fs::read(store.path()).unwrap(), saved_bytes);

    drop(lock_file);
    store.try_save(&updated).unwrap();
    assert_eq!(store.load().unwrap().len(), 2);
}

#[test]
fn simultaneous_blocking_save_calls_all_succeed_cleanly() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let store = QueueStore::discover(&config, &dir.0).unwrap();

    std::thread::scope(|scope| {
        for i in 0..8usize {
            let store = &store;
            scope.spawn(move || {
                let mut queue = TaskQueue::new();
                queue
                    .enqueue(
                        TaskSpec::new(format!("Task {i}"), "Blocking save", vec![]),
                        CODER,
                        REVIEWER,
                    )
                    .unwrap();
                store.save(&queue).unwrap();
            });
        }
    });

    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), 1);
    let queues_dir = store.path().parent().unwrap();
    for entry in fs::read_dir(queues_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "stray temp file found: {name}");
    }
}
