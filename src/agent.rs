use std::{
    io,
    process::Stdio,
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
    event::{AgentCommand, AgentEvent, AgentRequest, PlannerRequest, ProcessRole},
    process_group::{ProcessGroup, StopRule},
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
    group: ProcessGroup,
) {
    let mut command = Command::new("codex");
    let role = request.role;
    command.args(launch_args(request, &profile));
    run_tracked(command, tx, rx, role.into(), group, None).await;
}

pub async fn run_planner(
    tx: Events,
    rx: Receiver<AgentCommand>,
    request: PlannerRequest,
    group: ProcessGroup,
) {
    let mut command = Command::new("codex");
    command.args(codex::planner_args());
    let input = Some(request.prompt);
    run_tracked(command, tx, rx, ProcessRole::Planner, group, input).await;
}

pub(crate) async fn run_tracked(
    mut command: Command,
    tx: Events,
    mut rx: Receiver<AgentCommand>,
    role: ProcessRole,
    group: ProcessGroup,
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
    group.started(pid);
    let mut stdin = child.stdin.take();
    // A worker prompt of `-` alone must reach Codex as text.
    if input.is_none()
        && let Some(mut stdin) = stdin.take()
        && let Err(error) = stdin.write_all(b"-").await
    {
        group.stop_leader(&mut child).await;
        let mut event = failed(error);
        if !group.confirm_stopped(stop_rule(role)).await {
            event = unconfirmed_stop(role, pid, &event);
        }
        let _ = tx.send(event).await;
        return;
    }
    let _ = tx.send(AgentEvent::Started).await;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let result = tokio::select! {
        // The child can close stdout before exiting.
        Some(AgentCommand::Cancel) = rx.recv() => Err(AgentEvent::Cancelled),
        // The runtime dropped its receiver. Nobody reads the result, but the group must stop.
        () = sample_loop(&tx, pid, &group) => Err(AgentEvent::Cancelled),
        result = async {
            tokio::try_join!(
                async { child.wait().await.map_err(failed) },
                write_input(stdin, input),
                read_stdout(&mut stdout, &tx, role),
                read_stderr(&mut stderr, &tx),
            )
        } => result,
    };

    let (message, event) = match result {
        Ok((status, (), decoder, ())) if status.success() && !decoder.turn_completed => {
            record_early_exit(&group, &decoder);
            (
                None,
                AgentEvent::Failed("Codex exited before a successful turn".into()),
            )
        }
        Ok((status, (), decoder, ())) if status.success() => {
            (decoder.final_message(), AgentEvent::Completed)
        }
        Ok((status, (), decoder, ())) => {
            record_early_exit(&group, &decoder);
            (
                None,
                AgentEvent::Failed(format!("Codex exited with status: {status}")),
            )
        }
        Err(event) => {
            tokio::select! {
                () = group.stop_leader(&mut child) => {}
                () = discard_output(&mut stdout, &mut stderr) => {}
            }
            (None, event)
        }
    };
    let event = if group.confirm_stopped(stop_rule(role)).await {
        if let Some(message) = message {
            let _ = tx.send(message).await;
        }
        event
    } else {
        unconfirmed_stop(role, pid, &event)
    };
    let _ = tx.send(event).await;
}

/// The queue can start another task after a worker stops, so its group must be gone.
pub fn stop_rule(role: ProcessRole) -> StopRule {
    match role {
        ProcessRole::Worker(_) => StopRule::Gone,
        ProcessRole::Planner => StopRule::NothingCanRun,
    }
}

/// Codex reports the end of a failed turn, such as after a service error. Without that report, a
/// crash can leave a command that Seigyo never saw.
fn record_early_exit(group: &ProcessGroup, decoder: &codex::Decoder) {
    if decoder.turn_ended {
        group.commands_are_listed();
    } else {
        group.ended_without_evidence();
    }
}

fn unconfirmed_stop(role: ProcessRole, pgid: u32, cause: &AgentEvent) -> AgentEvent {
    let name = match role {
        ProcessRole::Worker(_) => "Worker",
        ProcessRole::Planner => "Planner",
    };
    let cause = match cause {
        AgentEvent::Failed(cause) => format!("{cause}. "),
        _ => String::new(),
    };
    AgentEvent::UnconfirmedStop(format!(
        "{cause}{name} process group {pgid} or one of its commands could not be confirmed stopped."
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
    stdout: &mut ChildStdout,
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

async fn read_stderr(stderr: &mut ChildStderr, tx: &Events) -> Result<(), AgentEvent> {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let event = AgentEvent::Activity(format!("stderr: {line}"));
        if tx.send(event).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// Keeps the pipes open and empty while Codex stops. A write to a closed or full pipe could end
/// or block Codex before it stops its commands. This never returns.
async fn discard_output(stdout: &mut ChildStdout, stderr: &mut ChildStderr) {
    let (mut out, mut err) = (tokio::io::sink(), tokio::io::sink());
    let _ = tokio::join!(
        tokio::io::copy(stdout, &mut out),
        tokio::io::copy(stderr, &mut err),
    );
    std::future::pending().await
}

async fn sample_loop(tx: &Events, pid: u32, group: &ProcessGroup) {
    let mut sampler = CpuSampler::default();
    let mut ticks = interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(listing) = snapshot().await else {
            continue;
        };
        group.observe(&listing);
        if let Some(usage) = sampler.sample(&listing.rows, pid, Instant::now())
            && tx.send(AgentEvent::ProcessSampled(usage)).await.is_err()
        {
            return;
        }
    }
}

#[cfg(all(test, unix))]
#[path = "tests/agent_tests.rs"]
pub(crate) mod tests;
