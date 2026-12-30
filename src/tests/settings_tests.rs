use super::*;
use crate::{
    assignments::{AgentRole::*, Source},
    profiles::{CODER, REVIEWER},
};
use std::{
    fs::File,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "seigyo-settings-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn concurrent_updates_read_the_latest_file_under_the_lock() {
    let dir = Directory::new();
    let path = dir.0.join("config/settings.json");
    update_file(&path, false, || Ok(Vec::new())).unwrap();
    std::thread::scope(|s| {
        for i in 0..8 {
            let path = &path;
            s.spawn(move || {
                update_file(path, false, || {
                    let mut data = fs::read(path)?;
                    data.push(i);
                    Ok(data)
                })
                .unwrap();
            });
        }
    });
    let mut data = fs::read(path).unwrap();
    data.sort();
    assert_eq!(data, (0..8).collect::<Vec<_>>());
}

#[test]
fn failed_write_preserves_both_files_and_the_live_choices() {
    let dir = Directory::new();
    let settings = ProjectSettings::discover(&dir.0, &dir.0).unwrap();
    let mut choices = Assignments::default();
    settings.save(&mut choices, Coder, CODER).unwrap();
    choices.use_for_session(Coder, REVIEWER).unwrap();
    let old = fs::read(&settings.file).unwrap();
    let temporary = settings
        .file
        .with_added_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, b"unrelated").unwrap();
    let error = settings.save(&mut choices, Coder, REVIEWER).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&settings.file).unwrap(), old);
    assert_eq!(fs::read(temporary).unwrap(), b"unrelated");
    assert_eq!(choices.role(Coder).project_default(), Some(CODER));
    assert_eq!(choices.role(Coder).session_override(), Some(REVIEWER));
}

#[test]
fn project_filename_hash_is_stable() {
    assert_eq!(fnv1a("hello"), 0xa430d84680aabd0b);
}

fn git(cwd: &Path, args: &[&str]) -> Vec<u8> {
    let result = git_command(cwd)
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
    result.stdout
}

#[test]
fn worktree_fixture_leaves_callers_head_and_index_unchanged() {
    let caller = Directory::new();
    let root = caller.0.canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "--allow-empty", "-m", "caller"]);
    fs::write(root.join("marker"), "staged in caller").unwrap();
    git(&root, &["add", "marker"]);
    let head = git(&root, &["rev-parse", "HEAD"]);
    let staged = git(&root, &["ls-files", "--stage"]);
    let output = Command::new(std::env::current_exe().unwrap())
        .env("GIT_DIR", root.join(".git"))
        .env("GIT_WORK_TREE", &root)
        .env("GIT_INDEX_FILE", root.join(".git/index"))
        .args([
            "--exact",
            "settings::tests::branches_subdirectories_and_linked_worktrees_share_settings",
        ])
        .output()
        .unwrap();
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&root, &["ls-files", "--stage"]), staged);
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}"
    );
}

#[test]
fn branches_subdirectories_and_linked_worktrees_share_settings() {
    let dir = Directory::new();
    let root = dir.0.join("one/project");
    let other = dir.0.join("two/project");
    let config = dir.0.join("config");
    for path in [&root, &other] {
        fs::create_dir_all(path).unwrap();
        git(path, &["init", "-q"]);
    }
    git(&root, &["commit", "--allow-empty", "-m", "initial"]);
    let project = ProjectSettings::discover(&config, &root).unwrap();
    assert_eq!(
        Path::new(&project.key),
        root.join(".git").canonicalize().unwrap()
    );
    project
        .save(&mut Assignments::default(), Coder, REVIEWER)
        .unwrap();
    git(&root, &["checkout", "-b", "new-branch"]);
    git(&root, &["worktree", "add", "--detach", "../linked"]);
    fs::create_dir(root.join("sub dir")).unwrap();
    for path in [root.clone(), root.join("sub dir"), dir.0.join("one/linked")] {
        let settings = ProjectSettings::discover(&config, &path).unwrap();
        assert_eq!(settings.file, project.file);
        assert_eq!(settings.read().unwrap().coder.as_deref(), Some(REVIEWER));
    }
    let separate = ProjectSettings::discover(&config, &other).unwrap();
    assert_ne!(project.file, separate.file);
    assert!(separate.read().unwrap().coder.is_none());
    separate
        .save(&mut Assignments::default(), Coder, CODER)
        .unwrap();
    fs::write(&separate.file, "broken").unwrap();
    assert!(separate.read().is_err());
    assert_eq!(project.read().unwrap().coder.as_deref(), Some(REVIEWER));
}

#[test]
fn session_choices_never_create_files_and_only_saved_ids_survive_restart() {
    let dir = Directory::new();
    let config = dir.0.join("config");
    let settings = ProjectSettings::discover(&config, &dir.0).unwrap();
    assert_eq!(Path::new(&settings.key), dir.0.canonicalize().unwrap());
    let (mut choices, warning) = settings.load(Registry::default());
    assert!(warning.is_none());
    choices.use_for_session(Coder, REVIEWER).unwrap();
    choices.use_for_session(Reviewer, CODER).unwrap();
    assert!(settings.save(&mut choices, Coder, "user.invalid").is_err());
    assert!(!config.exists());
    settings.save(&mut choices, Coder, REVIEWER).unwrap();
    assert_eq!(choices.selected(Coder).1, Source::Project);
    assert_eq!(choices.selected(Reviewer).1, Source::Session);
    let original = fs::read(&settings.file).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(
        json,
        serde_json::json!({settings.key.clone(): {"coder": REVIEWER}})
    );
    choices.use_for_session(Coder, CODER).unwrap();
    choices.clear_override(Reviewer);
    assert_eq!(fs::read(&settings.file).unwrap(), original);
    let (restart, warning) = settings.load(Registry::default());
    assert!(warning.is_none());
    assert_eq!(restart.selected(Coder).0.id, REVIEWER);
    assert_eq!(restart.selected(Reviewer).1, Source::Builtin);
}

#[test]
fn stale_sessions_preserve_other_roles_and_unavailable_ids() {
    let dir = Directory::new();
    let settings = ProjectSettings::discover(&dir.0, &dir.0).unwrap();
    let mut stale = Assignments::default();
    let agents = dir.0.join("agents");
    fs::create_dir(&agents).unwrap();
    let profile = agents.join("rust.md");
    fs::write(&profile, "---\n{\"name\":\"Rust\"}\n---\nTest").unwrap();
    let (mut current, _) = settings.load(Registry::load(&agents));
    settings.save(&mut current, Coder, "user.rust").unwrap();
    fs::remove_file(&profile).unwrap();
    settings.save(&mut stale, Reviewer, CODER).unwrap();
    let (restart, _) = settings.load(Registry::load(&agents));
    assert_eq!(restart.selected(Coder).1, Source::Builtin);
    assert_eq!(restart.role(Coder).project_default(), Some("user.rust"));
    assert_eq!(restart.selected(Reviewer).0.id, CODER);
}

#[test]
fn corrupt_or_mismatched_files_are_not_overwritten() {
    let dir = Directory::new();
    let settings = ProjectSettings::discover(&dir.0, &dir.0).unwrap();
    fs::create_dir_all(settings.file.parent().unwrap()).unwrap();
    let key = serde_json::to_string(&settings.key).unwrap();
    for example in [
        "{",
        "{}",
        r#"{"/other":{"coder":"builtin.reviewer"}}"#,
        r#"{KEY:{"reviewer":"builtin.reviewer"},KEY:{"coder":"builtin.coder"}}"#,
        r#"{KEY:["builtin.reviewer","builtin.coder"]}"#,
        r#"{KEY:{"coder":"builtin.coder","coder":"user.other"}}"#,
        r#"{KEY:{"coder":"builtin.coder"},"/other":{}}"#,
        r#"{KEY:{"coder":"builtin.coder"}} {}"#,
    ] {
        let data = example.replace("KEY", &key);
        fs::write(&settings.file, &data).unwrap();
        let (mut choices, warning) = settings.load(Registry::default());
        assert!(warning.is_some_and(|msg| msg.contains(".json")), "{data}");
        assert_eq!(choices.selected(Coder).1, Source::Builtin);
        choices.use_for_session(Coder, REVIEWER).unwrap();
        assert!(settings.save(&mut choices, Coder, CODER).is_err());
        assert_eq!(choices.role(Coder).session_override(), Some(REVIEWER));
        assert_eq!(choices.selected(Coder).1, Source::Session);
        assert_eq!(fs::read(&settings.file).unwrap(), data.as_bytes());
    }
}

#[test]
fn picker_save_reports_lock_contention_and_keeps_the_override() {
    let dir = Directory::new();
    let settings = ProjectSettings::discover(&dir.0.join("config"), &dir.0).unwrap();
    let mut assignments = Assignments::default();
    settings.save(&mut assignments, Coder, CODER).unwrap();
    assignments.use_for_session(Coder, REVIEWER).unwrap();
    let lock = File::open(settings.file.with_added_extension("lock")).unwrap();
    lock.lock().unwrap();
    let error = settings
        .try_save(&mut assignments, Coder, REVIEWER)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(assignments.role(Coder).session_override(), Some(REVIEWER));
    assert_eq!(assignments.role(Coder).project_default(), Some(CODER));
    drop(lock);
    settings
        .try_save(&mut assignments, Coder, REVIEWER)
        .unwrap();
    assert_eq!(assignments.role(Coder).session_override(), None);
    assert_eq!(assignments.role(Coder).project_default(), Some(REVIEWER));
}
