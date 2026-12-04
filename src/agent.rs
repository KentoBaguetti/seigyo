use std::{process::Stdio, time::{Duration, Instant}};

use serde_json::{Value};
use tokio::{
    io::{AsyncBufReadExt, BufReader}, process::Command, sync::{mpsc::Sender, mpsc::Receiver},
    task::JoinHandle, time::{interval, MissedTickBehavior},
};

use crate::{event::AgentEvent, event::AgentRole, event::AgentCommand, usage::{new_tokens, parse_turn_usage, snapshot, CpuSampler, TokenUsage}};

pub async fn run_agent(
        tx: Sender<(AgentRole, AgentEvent)>,
        mut rx: Receiver<AgentCommand>,
        role: AgentRole,
        prompt: String,
        thread_id: Option<String>
    ) {

    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--model".to_string(),
        "gpt-6.1-terra".to_string(), // use cheap agents for testing
        "--sandbox".to_string()
    ];

    let mut agent_role_args: Vec<String> = vec![];
    match role {
        AgentRole::Coder => {
            agent_role_args = vec!["workspace-write".to_string(), "--skip-git-repo-check".to_string()];
        }

        AgentRole::Reviewer => {
            agent_role_args = vec!["read-only".to_string(), "--skip-git-repo-check".to_string()];
        }
    }
    args.append(&mut agent_role_args);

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
            let _ = tx
                .send((role, AgentEvent::Failed(err.to_string())))
                .await;
            return;
        }
    };

    let sampler = child.id().map(|pid| tokio::spawn(sample_loop(tx.clone(), role, pid)));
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

                if json["type"] == "turn.completed" && let Some(reported) = parse_turn_usage(&json) {
                    let used = new_tokens(&mut run_reported, reported);
                    let _ = tx.send((role, AgentEvent::TokensUsed(used))).await;
                }

                if json["type"] == "item.completed"
                    && json["item"]["type"] == "agent_message"
                    && let Some(text) = json["item"]["text"].as_str()
                {
                    latest_agent_message = Some(text.to_owned());
                }

                let msg = describe_event(&json);

                if tx.send((role, AgentEvent::Activity(msg))).await.is_err() {
                    break;
                }
            }

            Ok(None) => break,

            Err(err) => {
                stop(sampler).await;
                let _ = tx
                    .send((role, AgentEvent::Failed(err.to_string())))
                    .await;
                return;
            }
        }
    }

    let result = child.wait().await;
    let _ = stderr_task.await;
    stop(sampler).await;

    match result {
        Ok(status) if status.success() => {
            if matches!(role, AgentRole::Reviewer) && let Some(review_message) = latest_agent_message {
                let _ = tx.send((role, AgentEvent::ReviewReady(review_message))).await;
            }

            let _ = tx.send((role, AgentEvent::Completed)).await;
        }

        Ok(status) => {
            let _ = tx
                .send((role, AgentEvent::Failed(format!("Codex exited with status: {status}"))))
                .await;
        }

        Err(err) => {
            let _ = tx
                .send((role, AgentEvent::Failed(err.to_string())))
                .await;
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
            && tx.send((role, AgentEvent::ProcessSampled(usage))).await.is_err()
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

// Take the JSON line and return it as a string
fn describe_event(json: &Value) -> String {
    let event_type = json["type"]
        .as_str()
        .unwrap_or("unknown");

    match event_type {
        "thread.started" => "Thread started".to_string(),

        "turn.started" => "Agent is working...".to_string(),

        "turn.completed" => "Agent turn completed".to_string(),

        "turn.failed" => "Agent turn failed".to_string(),

        "item.started" | "item.updated" | "item.completed" => {
            let item_type = json["item"]["type"]
                .as_str()
                .unwrap_or("unknown");

            let detail = json["item"]["command"]
                .as_str()
                .or_else(|| json["item"]["text"].as_str())
                .unwrap_or("");

            let description = if detail.is_empty() {
                item_type.to_string()
            } else {
                format!("{item_type}: {detail}")
            };

            return format!("{event_type} - {description}");
        }

        "error" => {
            let message = json["message"]
                .as_str()
                .unwrap_or("Unknown error");

            return format!("Codex error: {message}");
        }

        _ => event_type.to_string(),
    }
}
