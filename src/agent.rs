use std::{
    io,
    process::Stdio,
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, ChildStdout, Command},
    sync::mpsc::{Receiver, Sender},
    time::{MissedTickBehavior, interval},
};

use crate::{
    codex,
    event::{AgentCommand, AgentEvent, AgentRequest, AgentRole},
    usage::{CpuSampler, snapshot},
};

type Events = Sender<AgentEvent>;

fn launch_args(request: AgentRequest, profile: &crate::launch::LaunchProfile) -> Vec<String> {
    let mut prompt = String::new();
    if request.thread_id.is_none() {
        if !profile.instructions.is_empty() {
            prompt.push_str("Profile instructions:\n");
            prompt.push_str(&profile.instructions);
            prompt.push_str("\n\n");
        }
        for (name, path) in &profile.skills {
            prompt.push_str(&format!("Use [${name}]({path}).\n"));
        }
        if !prompt.is_empty() {
            prompt.push_str("Request:\n");
        }
    }
    prompt.push_str(&request.prompt);
    codex::args(request.role, prompt, request.thread_id)
}

pub async fn run_agent(
    tx: Events,
    rx: Receiver<AgentCommand>,
    request: AgentRequest,
    profile: std::sync::Arc<crate::launch::LaunchProfile>,
) {
    let mut command = Command::new("codex");
    let role = request.role;
    command.args(launch_args(request, &profile));
    run_process(command, tx, rx, role).await;
}

async fn run_process(
    mut command: Command,
    tx: Events,
    mut rx: Receiver<AgentCommand>,
    role: AgentRole,
) {
    let lone_hyphen = command
        .as_std()
        .get_args()
        .last()
        .is_some_and(|arg| arg == "-");
    command
        .stdin(if lone_hyphen {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = tx.send(AgentEvent::Failed(err.to_string())).await;
            return;
        }
    };

    if let Some(mut input) = child.stdin.take()
        && let Err(error) = input.write_all(b"-").await
    {
        let _ = tx.send(failed(error)).await;
        return;
    }
    let _ = tx.send(AgentEvent::Started).await;
    let pid = child.id().expect("new child has a process ID");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let result = tokio::select! {
        // The child can close stdout before exiting.
        Some(AgentCommand::Cancel) = rx.recv() => Err(AgentEvent::Cancelled),
        () = sample_loop(&tx, pid) => return,
        result = async {
            tokio::try_join!(
                async { child.wait().await.map_err(failed) },
                read_stdout(stdout, &tx, role),
                read_stderr(stderr, &tx),
            )
        } => result,
    };

    let event = match result {
        Ok((status, decoder, ())) if status.success() && !decoder.turn_completed => {
            AgentEvent::Failed("Codex exited before a successful turn".into())
        }
        Ok((status, decoder, ())) if status.success() => {
            if let Some(review) = decoder.review() {
                let _ = tx.send(review).await;
            }
            AgentEvent::Completed
        }
        Ok((status, ..)) => AgentEvent::Failed(format!("Codex exited with status: {status}")),
        Err(AgentEvent::Cancelled) => {
            let _ = child.kill().await;
            AgentEvent::Cancelled
        }
        Err(event) => event,
    };
    let _ = tx.send(event).await;
}

fn failed(error: io::Error) -> AgentEvent {
    AgentEvent::Failed(error.to_string())
}

async fn read_stdout(
    stdout: ChildStdout,
    tx: &Events,
    role: AgentRole,
) -> Result<codex::Decoder, AgentEvent> {
    let mut lines = BufReader::new(stdout).lines();
    let mut decoder = codex::Decoder::new(role);
    while let Some(line) = lines.next_line().await.map_err(failed)? {
        if tx.send(AgentEvent::Raw(line.clone())).await.is_err() {
            return Ok(decoder);
        }
        for event in decoder.decode(&line) {
            if tx.send(event).await.is_err() {
                return Ok(decoder);
            }
        }
    }
    Ok(decoder)
}

async fn read_stderr(stderr: ChildStderr, tx: &Events) -> Result<(), AgentEvent> {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let event = AgentEvent::Activity(format!("stderr: {line}"));
        if tx.send(event).await.is_err() {
            break;
        }
    }
    Ok(())
}

async fn sample_loop(tx: &Events, pid: u32) {
    let mut sampler = CpuSampler::default();
    let mut ticks = interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        if let Some(rows) = snapshot().await
            && let Some(usage) = sampler.sample(&rows, pid, Instant::now())
            && tx.send(AgentEvent::ProcessSampled(usage)).await.is_err()
        {
            return;
        }
    }
}

#[cfg(all(test, unix))]
#[path = "tests/agent_tests.rs"]
mod tests;
