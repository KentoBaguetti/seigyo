use std::{
    io,
    process::Stdio,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, ChildStdin, ChildStdout, Command},
    sync::mpsc::{Receiver, Sender},
    time::{MissedTickBehavior, interval},
};

use crate::{
    codex,
    defunct::only_defunct_members_remain,
    event::{AgentCommand, AgentEvent, AgentRequest, PlannerRequest, ProcessRole},
    usage::{CpuSampler, snapshot},
};

type Events = Sender<AgentEvent>;

/// Holds the process group ID after a launch, so the runtime can retry a failed cleanup.
pub type ProcessGroup = Arc<OnceLock<u32>>;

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

pub async fn run_planner(
    tx: Events,
    rx: Receiver<AgentCommand>,
    request: PlannerRequest,
    pgid: ProcessGroup,
) {
    let mut command = Command::new("codex");
    command.args(codex::planner_args());
    let input = Some(request.prompt);
    run_tracked(command, tx, rx, ProcessRole::Planner, pgid, input).await;
}

pub(crate) async fn run_process(
    command: Command,
    tx: Events,
    rx: Receiver<AgentCommand>,
    role: impl Into<ProcessRole>,
) {
    run_tracked(command, tx, rx, role.into(), ProcessGroup::default(), None).await;
}

pub(crate) async fn run_tracked(
    mut command: Command,
    tx: Events,
    mut rx: Receiver<AgentCommand>,
    role: ProcessRole,
    pgid: ProcessGroup,
    input: Option<String>,
) {
    let lone_hyphen = command
        .as_std()
        .get_args()
        .last()
        .is_some_and(|arg| arg == "-");
    command
        .stdin(if lone_hyphen || input.is_some() {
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

    let pid = child.id().expect("new child has a process ID");
    let _ = pgid.set(pid);
    let mut stdin = child.stdin.take();
    // A worker prompt of `-` alone must reach Codex as text.
    if input.is_none()
        && let Some(mut stdin) = stdin.take()
        && let Err(error) = stdin.write_all(b"-").await
    {
        signal_process_group_kill(pid).await;
        let _ = child.kill().await;
        let event = if confirm_process_group_stopped(pid, role).await {
            failed(error)
        } else {
            unconfirmed_stop(role, pid)
        };
        let _ = tx.send(event).await;
        return;
    }
    let _ = tx.send(AgentEvent::Started).await;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let result = tokio::select! {
        // The child can close stdout before exiting.
        Some(AgentCommand::Cancel) = rx.recv() => Err(AgentEvent::Cancelled),
        () = sample_loop(&tx, pid) => {
            signal_process_group_kill(pid).await;
            let _ = child.kill().await;
            return;
        }
        result = async {
            tokio::try_join!(
                async { child.wait().await.map_err(failed) },
                write_input(stdin, input),
                read_stdout(stdout, &tx, role),
                read_stderr(stderr, &tx),
            )
        } => result,
    };

    let (message, event) = match result {
        Ok((status, (), decoder, ())) if status.success() && !decoder.turn_completed => (
            None,
            AgentEvent::Failed("Codex exited before a successful turn".into()),
        ),
        Ok((status, (), decoder, ())) if status.success() => {
            (decoder.final_message(), AgentEvent::Completed)
        }
        Ok((status, ..)) => (
            None,
            AgentEvent::Failed(format!("Codex exited with status: {status}")),
        ),
        Err(AgentEvent::Cancelled) => {
            signal_process_group_kill(pid).await;
            let _ = child.kill().await;
            (None, AgentEvent::Cancelled)
        }
        Err(event) => {
            signal_process_group_kill(pid).await;
            let _ = child.kill().await;
            (None, event)
        }
    };
    let event = if confirm_process_group_stopped(pid, role).await {
        if let Some(message) = message {
            let _ = tx.send(message).await;
        }
        event
    } else {
        unconfirmed_stop(role, pid)
    };
    let _ = tx.send(event).await;
}

#[cfg(unix)]
async fn signal_process_group_kill(pgid: u32) {
    let _ = Command::new("/bin/kill")
        .env("LC_ALL", "C")
        .args(["-s", "KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[cfg(not(unix))]
async fn signal_process_group_kill(_pgid: u32) {}

#[cfg(unix)]
pub(crate) async fn process_group_is_gone(pgid: u32) -> bool {
    let Ok(output) = Command::new("/bin/kill")
        .env("LC_ALL", "C")
        .args(["-s", "0", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
    else {
        return false;
    };
    if output.status.success() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.contains("No such process")
}

#[cfg(not(unix))]
pub(crate) async fn process_group_is_gone(_pgid: u32) -> bool {
    true
}

/// Retries until no process in the Planner group can run. The caller sets any time limit.
pub async fn clean_up_planner_group(pgid: u32) {
    while !confirm_process_group_stopped(pgid, ProcessRole::Planner).await {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// A worker group must be gone. A Planner group can also hold defunct processes, because they
/// cannot run and only their parent can remove them.
async fn confirm_process_group_stopped(pgid: u32, role: ProcessRole) -> bool {
    if process_group_is_gone(pgid).await {
        return true;
    }
    for _ in 0..80 {
        signal_process_group_kill(pgid).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        if process_group_is_gone(pgid).await
            || (role == ProcessRole::Planner && only_defunct_members_remain(pgid).await)
        {
            return true;
        }
    }
    false
}

fn unconfirmed_stop(role: ProcessRole, pgid: u32) -> AgentEvent {
    let name = match role {
        ProcessRole::Worker(_) => "Worker",
        ProcessRole::Planner => "Planner",
    };
    AgentEvent::UnconfirmedStop(format!(
        "{name} process group {pgid} could not be confirmed stopped."
    ))
}

fn failed(error: io::Error) -> AgentEvent {
    AgentEvent::Failed(error.to_string())
}

/// Runs beside the output readers, so a long prompt cannot block output or cancellation.
async fn write_input(stdin: Option<ChildStdin>, input: Option<String>) -> Result<(), AgentEvent> {
    if let (Some(mut stdin), Some(input)) = (stdin, input) {
        // If Codex exits early, its exit status and stderr explain the failure better.
        let _ = stdin.write_all(input.as_bytes()).await;
    }
    Ok(())
}

async fn read_stdout(
    stdout: ChildStdout,
    tx: &Events,
    role: ProcessRole,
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
