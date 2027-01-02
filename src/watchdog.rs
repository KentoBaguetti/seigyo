//! Stops leftover process groups when Seigyo dies without a chance to clean up.
//!
//! Seigyo starts a second copy of itself as the watchdog and keeps the only write end of its
//! stdin pipe. The system closes that pipe when Seigyo ends for any reason, including SIGKILL.

use std::{
    collections::BTreeSet,
    io::{self, BufRead, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use crate::process_group::{StopRule, confirm_stopped};

pub const INTERNAL_ARG: &str = "--internal-process-watchdog";

/// Records every live process group and mirrors the record to the watchdog process, if it runs.
#[derive(Clone, Default)]
pub struct WatchdogHandle(Arc<Mutex<Client>>);

#[derive(Default)]
struct Client {
    groups: BTreeSet<u32>,
    process: Option<Child>,
}

impl WatchdogHandle {
    /// Starts the watchdog. Call it before other launches, while the executable still exists.
    pub fn spawn(executable: &Path) -> io::Result<Self> {
        let mut command = Command::new(executable);
        command
            .arg(INTERNAL_ARG)
            // Do not keep the project directory or the terminal in use.
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // A signal to Seigyo's own group must not stop the watchdog.
            command.process_group(0);
        }
        Ok(Self(Arc::new(Mutex::new(Client {
            groups: BTreeSet::new(),
            process: Some(command.spawn()?),
        }))))
    }

    pub fn register(&self, group: u32) {
        let mut client = self.lock();
        if client.groups.insert(group) {
            client.send('+', group);
        }
    }

    /// Call it only after a confirmed stop.
    pub fn unregister(&self, group: u32) {
        let mut client = self.lock();
        if client.groups.remove(&group) {
            client.send('-', group);
        }
    }

    /// Returns true if no registered group still needs a confirmed stop.
    pub fn is_idle(&self) -> bool {
        self.lock().groups.is_empty()
    }

    #[cfg(test)]
    pub fn groups(&self) -> Vec<u32> {
        self.lock().groups.iter().copied().collect()
    }

    /// Closes the pipe, so that the watchdog stops any group that remains. An idle watchdog
    /// exits at once, so wait for it. A busy one continues after Seigyo exits.
    pub async fn close(&self, limit: Duration) {
        let (process, idle) = {
            let mut client = self.lock();
            (client.process.take(), client.groups.is_empty())
        };
        let Some(mut process) = process else { return };
        drop(process.stdin.take());
        let start = Instant::now();
        while idle && start.elapsed() < limit && matches!(process.try_wait(), Ok(None)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Client> {
        // Cleanup must still work while a panic unwinds.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Client {
    fn send(&mut self, operation: char, group: u32) {
        if let Some(pipe) = self.process.as_mut().and_then(|p| p.stdin.as_mut()) {
            // If the watchdog died, normal cleanup still works. One short write cannot be split.
            let _ = pipe.write_all(format!("{operation}{group}\n").as_bytes());
        }
    }
}

/// Runs the watchdog process until Seigyo closes the pipe.
#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
pub async fn run() -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    // A handler replaces the default action, so these signals no longer end this process.
    let _handlers = [
        signal(SignalKind::hangup())?,
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
        signal(SignalKind::quit())?,
    ];
    let groups = read_groups(io::stdin().lock());
    let tasks: Vec<_> = groups
        .into_iter()
        .map(|group| tokio::spawn(confirm_stopped(group, StopRule::NothingCanRun)))
        .collect();
    for task in tasks {
        let _ = task.await;
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run() -> io::Result<()> {
    Ok(())
}

/// Returns the groups that remain registered when the pipe closes.
fn read_groups(mut input: impl BufRead) -> BTreeSet<u32> {
    let mut groups = BTreeSet::new();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        match parse(&line) {
            Some((b'+', group)) => {
                groups.insert(group);
            }
            Some((_, group)) => {
                groups.remove(&group);
            }
            None => {}
        }
        line.clear();
    }
    groups
}

/// Rejects anything unclear, because a wrong ID kills unrelated processes. `kill` reads group 1
/// as every process and group 0 as its own group. A line without an end can be incomplete.
fn parse(line: &[u8]) -> Option<(u8, u32)> {
    let (&operation, digits) = line.strip_suffix(b"\n")?.split_first()?;
    if !matches!(operation, b'+' | b'-') || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let group = std::str::from_utf8(digits).ok()?.parse().ok()?;
    (group > 1).then_some((operation, group))
}

#[cfg(all(test, unix))]
#[path = "tests/watchdog_tests.rs"]
mod tests;
