use super::Skill;
use crate::{
    process_group::{self, GroupGuard, ProcessGroup, StopRule},
    watchdog::WatchdogHandle,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(15);

pub(super) async fn discover(watchdog: &WatchdogHandle) -> Result<Vec<Skill>, String> {
    query(Command::new("codex"), watchdog, LIMIT).await
}

pub(super) async fn validate(
    home: &Path,
    name: &str,
    watchdog: &WatchdogHandle,
) -> Result<(), String> {
    let codex_home = home.join(".codex");
    std::fs::create_dir(&codex_home).map_err(|e| e.to_string())?;
    let mut command = Command::new("codex");
    command
        .current_dir(home)
        .env("HOME", home)
        .env("CODEX_HOME", codex_home);
    let skills = query(command, watchdog, LIMIT).await?;
    let manifest = home.join(".agents/skills").join(name).join("SKILL.md");
    if !skills
        .iter()
        .any(|s| s.enabled && s.name == name && Path::new(&s.path) == manifest)
    {
        return Err(format!("Codex did not recognize the staged copy of {name}"));
    }
    Ok(())
}

async fn query(
    mut command: Command,
    watchdog: &WatchdogHandle,
    limit: Duration,
) -> Result<Vec<Skill>, String> {
    let cwd = match command.as_std().get_current_dir() {
        Some(path) => path.to_owned(),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    command
        .arg("app-server")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let group = ProcessGroup::new(watchdog.clone());
    let id = child.id().expect("new child has a process ID");
    group.started(id);
    let _guard = GroupGuard::new(group.clone());

    let result = timeout(limit, exchange(&mut child, cwd))
        .await
        .unwrap_or_else(|_| Err("Codex skill discovery timed out".into()));
    process_group::signal("KILL", id).await;
    let _ = child.kill().await;
    // If this fails, the guard keeps trying.
    group.confirm_stopped(StopRule::NothingCanRun).await;
    result
}

async fn exchange(child: &mut Child, cwd: PathBuf) -> Result<Vec<Skill>, String> {
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    for request in [
        json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"seigyo","version":env!("CARGO_PKG_VERSION")}}}),
        json!({"method":"initialized","params":{}}),
        json!({"id":2,"method":"skills/list","params":{"cwds":[cwd],"forceReload":true}}),
    ] {
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        if request.get("id").is_none() {
            continue;
        }
        loop {
            let line = lines
                .next_line()
                .await
                .map_err(|e| e.to_string())?
                .ok_or("Codex closed the inventory connection")?;
            let response: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            if response["id"] != request["id"] {
                continue;
            }
            if let Some(error) = response.get("error") {
                return Err(error.to_string());
            }
            if request["id"] == 2 {
                let item = &response["result"]["data"][0];
                if item["cwd"] != json!(cwd) {
                    return Err("Missing skill inventory for this directory".into());
                }
                let errors = item["errors"].as_array().ok_or("Invalid skill inventory")?;
                if let Some(error) = errors.first() {
                    return Err(format!("Skill inventory incomplete: {error}"));
                }
                let skills: Vec<Skill> =
                    serde_json::from_value(item["skills"].clone()).map_err(|e| e.to_string())?;
                return Ok(skills);
            }
            break;
        }
    }
    Err("No inventory response".into())
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn protocol_errors_never_become_an_empty_inventory() {
    for response in [
        r#"{"id":2,"error":{"message":"offline"}}"#,
        r#"{"id":2,"result":{"data":[]}}"#,
        r#"{"id":2,"result":{"data":[{"cwd":"other","skills":[],"errors":[]}]}}"#,
    ] {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c",r#"read -r init; echo '{"id":1,"result":{}}'; read -r ready; read -r request; printf '%s\n' "$RESPONSE""#]).env("RESPONSE",response);
        assert!(query(cmd, &WatchdogHandle::default(), LIMIT).await.is_err());
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn every_exit_path_stops_the_server_and_its_helpers() {
    const HANG: &str = "sleep 30 >/dev/null 2>&1 & while read -r line; do :; done; wait";
    const CLOSE: &str = "sleep 30 >/dev/null 2>&1 & read -r line; exit 0";
    for (script, limit, abort) in [
        (HANG, LIMIT, true),
        (HANG, Duration::from_millis(300), false),
        (CLOSE, LIMIT, false),
    ] {
        let watchdog = WatchdogHandle::default();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let handle = watchdog.clone();
        let task = tokio::spawn(async move { query(command, &handle, limit).await });
        timeout(Duration::from_secs(8), async {
            while watchdog.is_idle() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let group = watchdog.groups()[0];
            if abort {
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert!(!process_group::is_gone(group).await);
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                assert!(task.await.unwrap().is_err());
            }
            while !watchdog.is_idle() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                process_group::is_gone(group).await
                    || crate::defunct::only_defunct_members_remain(group).await
                    || process_group::is_gone(group).await
            );
        })
        .await
        .unwrap();
    }
}
