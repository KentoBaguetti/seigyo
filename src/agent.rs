use std::{
    process::Stdio,
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{mpsc::Receiver, mpsc::Sender},
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};

use crate::{
    event::AgentCommand,
    event::AgentEvent,
    event::AgentRole,
    usage::{CpuSampler, TokenUsage, new_tokens, parse_turn_usage, snapshot},
};

pub async fn run_agent(
    tx: Sender<(AgentRole, AgentEvent)>,
    mut rx: Receiver<AgentCommand>,
    role: AgentRole,
    prompt: String,
    thread_id: Option<String>,
) {
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--model".to_string(),
        "gpt-6.1-terra".to_string(), // use cheap agents for testing
        "--sandbox".to_string(),
    ];

    args.push(
        match role {
            AgentRole::Coder => "workspace-write",
            AgentRole::Reviewer => "read-only",
        }
        .into(),
    );
    args.push("--skip-git-repo-check".into());

    match thread_id {
        Some(id) => {
            let mut resume_args = vec!["resume".to_string(), id, prompt];
            args.append(&mut resume_args);
        }

        None => {
            args.push(prompt);
        }
    }

    let mut command = Command::new("codex");
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = tx.send((role, AgentEvent::Failed(err.to_string()))).await;
            return;
        }
    };

    let sampler = child
        .id()
        .map(|pid| tokio::spawn(sample_loop(tx.clone(), role, pid)));
    let _ = tx.send((role, AgentEvent::Started)).await;

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let err_tx = tx.clone();

    // Spawn task to read for errors/warnings
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();

        while let Ok(Some(line)) = lines.next_line().await {
            if err_tx
                .send((role, AgentEvent::Activity(format!("stderr: {line}"))))
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut latest_agent_message: Option<String> = None;
    let mut run_reported = TokenUsage::default();

    // Main loop to read codex output
    loop {
        let next_line = tokio::select! {
            Some(AgentCommand::Cancel) = rx.recv() => {
                let _ = child.kill().await;
                stderr_task.abort();
                stop(sampler).await;
                let _ = tx.send((role, AgentEvent::Cancelled)).await;
                return;
            }
            line = lines.next_line() => line,
        };

        match next_line {
            Ok(Some(line)) => {
                if tx
                    .send((role, AgentEvent::Raw(line.clone())))
                    .await
                    .is_err()
                {
                    return;
                }
                let Ok(json) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };

                if json["type"] == "thread.started" {
                    if let Some(thread_id) = json["thread_id"].as_str() {
                        let _ = tx
                            .send((role, AgentEvent::ThreadStarted(thread_id.to_string())))
                            .await;
                    }
                }

                if json["type"] == "turn.completed"
                    && let Some(reported) = parse_turn_usage(&json)
                {
                    let used = new_tokens(&mut run_reported, reported);
                    let _ = tx.send((role, AgentEvent::TokensUsed(used))).await;
                }

                if json["type"] == "item.completed"
                    && json["item"]["type"] == "agent_message"
                    && let Some(text) = json["item"]["text"].as_str()
                {
                    latest_agent_message = Some(text.to_owned());
                }

                let Some(msg) = describe_event(&json) else {
                    continue;
                };

                if tx.send((role, AgentEvent::Activity(msg))).await.is_err() {
                    break;
                }
            }

            Ok(None) => break,

            Err(err) => {
                stop(sampler).await;
                let _ = tx.send((role, AgentEvent::Failed(err.to_string()))).await;
                return;
            }
        }
    }

    let result = child.wait().await;
    let _ = stderr_task.await;
    stop(sampler).await;

    match result {
        Ok(status) if status.success() => {
            if matches!(role, AgentRole::Reviewer)
                && let Some(review_message) = latest_agent_message
            {
                let _ = tx
                    .send((role, AgentEvent::ReviewReady(review_message)))
                    .await;
            }

            let _ = tx.send((role, AgentEvent::Completed)).await;
        }

        Ok(status) => {
            let _ = tx
                .send((
                    role,
                    AgentEvent::Failed(format!("Codex exited with status: {status}")),
                ))
                .await;
        }

        Err(err) => {
            let _ = tx.send((role, AgentEvent::Failed(err.to_string()))).await;
        }
    }
}

/// Samples the agent's process tree once a second and sends each reading to the app.
/// Runs until the receiver is dropped or the task is aborted.
///
/// Parameters:
///   - tx: Sender<(AgentRole, AgentEvent)>, the channel to the app
///   - role: AgentRole, which agent the readings belong to
///   - pid: u32, the pid of the Codex process
async fn sample_loop(tx: Sender<(AgentRole, AgentEvent)>, role: AgentRole, pid: u32) {
    let mut sampler = CpuSampler::default();
    let mut ticks = interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        if let Some(rows) = snapshot().await
            && let Some(usage) = sampler.sample(&rows, pid, Instant::now())
            && tx
                .send((role, AgentEvent::ProcessSampled(usage)))
                .await
                .is_err()
        {
            return;
        }
    }
}

/// Aborts a background task, if there is one, and waits for it to finish.
///
/// Parameters:
///   - task: Option<JoinHandle<()>>, the task to stop
async fn stop(task: Option<JoinHandle<()>>) {
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

fn describe_event(json: &Value) -> Option<String> {
    let item = &json["item"];
    let kind = json["type"].as_str()?;
    let completed = kind == "item.completed";
    let detail = match kind {
        "turn.started" => "Working…".into(),
        "turn.failed" => "! Turn failed".into(),
        "error" => format!("! {}", json["message"].as_str().unwrap_or("Codex error")),
        "item.started" | "item.updated" | "item.completed" => match item["type"].as_str()? {
            "command_execution" => {
                let cmd = item["command"].as_str().unwrap_or("command");
                match (completed, item["exit_code"].as_i64()) {
                    (false, _) => format!("› Running {cmd}"),
                    (true, Some(0)) => format!("✓ {cmd}"),
                    (true, Some(code)) => format!("! Exit {code} · {cmd}"),
                    _ => format!("Finished {cmd}"),
                }
            }
            "agent_message" if completed => {
                let text = item["text"].as_str()?;
                match serde_json::from_str::<crate::event::ReviewJson>(text) {
                    Ok(review) if review.verdict == "PASS" => "✓ Review passed".into(),
                    Ok(review) if review.verdict == "CHANGES_REQUESTED" => {
                        format!("! {}", review.findings)
                    }
                    _ => text.to_owned(),
                }
            }
            "file_change" => {
                let paths = item["changes"]
                    .as_array()?
                    .iter()
                    .filter_map(|file| file["path"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let verb = if !completed {
                    "Editing"
                } else if item["status"] == "failed" {
                    "! Failed to edit"
                } else {
                    "Edited"
                };
                format!("{verb} {paths}")
            }
            "agent_message" => return None,
            name => format!(
                "{} {}",
                if completed { "Finished" } else { "Started" },
                name.replace('_', " ")
            ),
        },
        _ => return None,
    };
    Some(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_failure_and_review_messages_are_readable() {
        let command = json!({"type":"item.completed","item":{"type":"command_execution","command":"cargo test","exit_code":1}});
        assert_eq!(describe_event(&command).unwrap(), "! Exit 1 · cargo test");
        let review = json!({"type":"item.completed","item":{"type":"agent_message","text":r#"{"verdict":"CHANGES_REQUESTED","findings":"Fix parser"}"#}});
        assert_eq!(describe_event(&review).unwrap(), "! Fix parser");
        assert_eq!(describe_event(&json!({"type":"turn.completed"})), None);
    }
}
