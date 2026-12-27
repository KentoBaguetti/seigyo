use super::Install;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

struct Checkout(PathBuf);
impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn run(plan: Install) -> Result<String, String> {
    let mut checkout = None;
    let source = if plan.git {
        let (url, subdir) = plan.source.split_once('#').unwrap_or((&plan.source, ""));
        if !(url.starts_with("https://") || Path::new(url).is_absolute())
            || !Path::new(subdir)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err("Use an HTTPS URL or absolute repository path, optionally followed by #subdirectory.".into());
        }
        let temp = std::env::temp_dir().join(format!("seigyo-skill-{}", std::process::id()));
        fs::create_dir(&temp).map_err(|e| e.to_string())?;
        checkout = Some(Checkout(temp.clone()));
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
        .arg(&temp)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "https:file")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        let status = timeout(Duration::from_secs(60), git.status())
            .await
            .map_err(|_| "Git timed out")?
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("Git clone failed ({status})"));
        }
        let source = temp
            .join(subdir)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !source.starts_with(temp.canonicalize().map_err(|e| e.to_string())?) {
            return Err("Source leaves the repository".into());
        }
        source
    } else {
        PathBuf::from(&plan.source)
    };
    tokio::task::spawn_blocking(move || {
        let _checkout = checkout;
        copy_skill(&source, &plan).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn copy_skill(source: &Path, plan: &Install) -> io::Result<String> {
    let source = source.canonicalize()?;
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
    let parent = plan.destination.parent().unwrap();
    fs::create_dir_all(parent)?;
    let dest = parent.canonicalize()?.join(&plan.name);
    if dest.starts_with(&source) {
        return Err(io::Error::other("Destination is inside the source"));
    }
    fs::create_dir(&dest)?;
    let result = copy_tree(&source, &dest);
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
