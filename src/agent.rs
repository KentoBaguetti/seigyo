use std::{
    io,
    process::Stdio,
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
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

pub async fn run_agent(tx: Events, rx: Receiver<AgentCommand>, request: AgentRequest) {
    let mut command = Command::new("codex");
    command.args(codex::args(request.role, request.prompt, request.thread_id));
    run_process(command, tx, rx, request.role).await;
}

async fn run_process(
    mut command: Command,
    tx: Events,
    rx: Receiver<AgentCommand>,
    role: AgentRole,
) {
    command
        .stdin(Stdio::null())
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

    let _ = tx.send(AgentEvent::Started).await;
    let pid = child.id().expect("new child has a process ID");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    // Keep both readers and the sampler scoped to this task. They stop before
    // the terminal event, even if the runtime cancels the whole task.
    let result = tokio::select! {
        () = sample_loop(&tx, pid) => return,
        result = async {
            tokio::try_join!(
                async { child.wait().await.map_err(failed) },
                read_stdout(stdout, &tx, rx),
                read_stderr(stderr, &tx),
            )
        } => result,
    };

    let event = match result {
        Ok((status, decoder, ())) if status.success() => {
            if let Some(review) = decoder.review(role) {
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
    mut rx: Receiver<AgentCommand>,
) -> Result<codex::Decoder, AgentEvent> {
    let mut lines = BufReader::new(stdout).lines();
    let mut decoder = codex::Decoder::default();
    // As before, cancellation is accepted only while Codex stdout is open.
    loop {
        let line = tokio::select! {
            Some(AgentCommand::Cancel) = rx.recv() => return Err(AgentEvent::Cancelled),
            line = lines.next_line() => line.map_err(failed)?,
        };
        let Some(line) = line else { return Ok(decoder) };
        if tx.send(AgentEvent::Raw(line.clone())).await.is_err() {
            return Ok(decoder);
        }
        for event in decoder.decode(&line) {
            if tx.send(event).await.is_err() {
                return Ok(decoder);
            }
        }
    }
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

/// Sample the agent's process tree until the receiver closes or the process ends.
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
