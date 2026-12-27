use super::Skill;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

pub(super) async fn discover() -> Result<Vec<Skill>, String> {
    timeout(Duration::from_secs(15), query(Command::new("codex")))
        .await
        .map_err(|_| "Codex skill discovery timed out".to_owned())?
}

async fn query(mut command: Command) -> Result<Vec<Skill>, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut child = command
        .arg("app-server")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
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
        assert!(query(cmd).await.is_err());
    }
}
