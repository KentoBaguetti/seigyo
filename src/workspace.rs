use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let result = Command::new("git").args(args).output().ok()?;
    result.status.success().then(|| {
        String::from_utf8_lossy(&result.stdout)
            .trim_end()
            .to_owned()
    })
}

pub fn baseline() -> Option<String> {
    git(&["rev-parse", "--verify", "HEAD"])
}

#[derive(Default)]
pub struct Workspace {
    pub project: String,
    pub changes: String,
}

fn summary(stats: &str, untracked: usize) -> String {
    let (mut files, mut added, mut removed) = (0, 0u64, 0u64);
    for row in stats.split_terminator('\0') {
        let mut cols = row.splitn(3, '\t');
        let (Some(a), Some(d), Some(_)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        files += 1;
        added += a.parse::<u64>().unwrap_or_default();
        removed += d.parse::<u64>().unwrap_or_default();
    }
    if files == 0 && untracked == 0 {
        return "Clean".into();
    }
    let mut label = format!("{} tracked +{added} −{removed}", files);
    if untracked > 0 {
        label.push_str(&format!(" · {untracked} new"));
    }
    label
}

fn read() -> Workspace {
    let root = git(&["rev-parse", "--show-toplevel"]);
    let path = root
        .as_deref()
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if root.is_none() {
        return Workspace {
            project: name.into_owned(),
            changes: "No Git repository".into(),
        };
    }
    let branch = git(&["symbolic-ref", "--short", "HEAD"])
        .or_else(|| git(&["rev-parse", "--short", "HEAD"]))
        .unwrap_or_else(|| "HEAD".into());
    let stats = git(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--numstat",
        "-z",
        "HEAD",
        "--",
    ]);
    let new = git(&[
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        ":/",
    ]);
    let changes = match (stats, new) {
        (Some(stats), Some(new)) => summary(&stats, new.matches('\0').count()),
        _ => "Git stats unavailable".into(),
    };
    Workspace {
        project: format!("{name} / {branch}"),
        changes,
    }
}

/// Keep Git I/O off the terminal loop. One pending update at most.
pub fn watch() -> tokio::sync::mpsc::Receiver<Workspace> {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        while let Ok(snapshot) = tokio::task::spawn_blocking(read).await {
            if tx.send(snapshot).await.is_err() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        }
    });
    rx
}

#[test]
fn binary_and_multiline_names_count_once() {
    assert_eq!(
        summary("1\t2\ta\nb\0-\t-\tpic\0", 3),
        "2 tracked +1 −2 · 3 new"
    );
    assert_eq!(summary("", 0), "Clean");
}
