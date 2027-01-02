use super::Install;
use crate::{
    process_group::{GroupGuard, ProcessGroup, StopRule},
    watchdog::WatchdogHandle,
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

struct Staging(PathBuf);

impl Staging {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "seigyo-skill-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn run(
    plan: Install,
    watchdog: &WatchdogHandle,
    validate: impl AsyncFnOnce(&Path, &str) -> Result<(), String>,
) -> Result<String, String> {
    let staging = Staging::new().map_err(|e| e.to_string())?;
    let source = if plan.git {
        let (url, subdir) = plan.source.split_once('#').unwrap_or((&plan.source, ""));
        if !(url.starts_with("https://") || Path::new(url).is_absolute())
            || !Path::new(subdir)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err("Use an HTTPS URL or absolute repository path, optionally followed by #subdirectory.".into());
        }
        let repo = staging.0.join("repository");
        let mut git = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("GIT_") {
                git.env_remove(key);
            }
        }
        git.args([
            "-c",
            "core.hooksPath=/dev/null",
            "clone",
            "--depth=1",
            "--no-local",
            "--template=",
            "--",
            url,
        ])
        .arg(&repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "https:file")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        #[cfg(unix)]
        git.process_group(0);
        let mut child = git.spawn().map_err(|e| e.to_string())?;
        let group = ProcessGroup::new(watchdog.clone());
        group.started(child.id().expect("new child has a process ID"));
        // Kills the group after a timeout, an error, or a cancelled install.
        let _guard = GroupGuard::new(group.clone());
        let status = timeout(Duration::from_secs(60), child.wait())
            .await
            .map_err(|_| "Git timed out")?
            .map_err(|e| e.to_string())?;
        group.confirm_stopped(StopRule::NothingCanRun).await;
        if !status.success() {
            return Err(format!("Git clone failed ({status})"));
        }
        let mut source = repo;
        for component in Path::new(subdir).components() {
            source.push(component);
            check_directory(&source).map_err(|e| e.to_string())?;
        }
        source
    } else {
        Path::new(&plan.source).components().collect()
    };
    let home = staging.0.join("home");
    let staged = home.join(".agents/skills").join(&plan.name);
    let (staging, staged, source, plan) = tokio::task::spawn_blocking(move || {
        let source = stage(&source, &staged, &plan)?;
        Ok::<_, io::Error>((staging, staged, source, plan))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    validate(&home, &plan.name).await?;
    tokio::task::spawn_blocking(move || {
        let _staging = staging;
        publish(&staged, &source, &plan).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn check_directory(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(
            "Expected a directory, links are not supported",
        ));
    }
    Ok(())
}

fn stage(source: &Path, staged: &Path, plan: &Install) -> io::Result<PathBuf> {
    check_directory(source)?;
    let source = source.canonicalize()?;
    if staged.starts_with(&source) {
        return Err(io::Error::other("Staging directory is inside the source"));
    }
    let manifest = source.join("SKILL.md");
    if !manifest.symlink_metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular SKILL.md"));
    }
    let text = fs::read_to_string(&manifest)?;
    let text = text.replace("\r\n", "\n");
    let header = text
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---"))
        .ok_or_else(|| io::Error::other("Expected SKILL.md front matter"))?
        .0;
    let mut names = header
        .lines()
        .filter_map(|line| line.strip_prefix("name:"))
        .map(|s| s.trim().trim_matches(['\'', '"']));
    if names.next() != Some(&plan.name) || names.next().is_some() {
        return Err(io::Error::other("SKILL.md must name the requested skill"));
    }
    fs::create_dir_all(staged)?;
    copy_tree(&source, staged)?;
    Ok(source)
}

fn publish(staged: &Path, source: &Path, plan: &Install) -> io::Result<String> {
    let parent = plan.destination.parent().unwrap();
    fs::create_dir_all(parent)?;
    let dest = parent.canonicalize()?.join(&plan.name);
    if dest.starts_with(source) {
        return Err(io::Error::other("Destination is inside the source"));
    }
    fs::create_dir(&dest)?;
    let result = copy_tree(staged, &dest);
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&dest);
        return Err(error);
    }
    Ok(dest.join("SKILL.md").to_string_lossy().into_owned())
}

fn copy_tree(source: &Path, dest: &Path) -> io::Result<()> {
    let mut entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name() == "SKILL.md");
    for entry in entries {
        if entry.file_name() == ".git" {
            continue;
        }
        let target = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            return Err(io::Error::other(
                "Links and special files are not supported",
            ));
        }
    }
    Ok(())
}
