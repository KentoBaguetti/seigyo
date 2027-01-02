//! Starts, tracks, and stops the process groups that Seigyo creates.

use std::{
    process::Stdio,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::{
    process::{Child, Command},
    time::timeout,
};

use crate::{defunct::only_defunct_members_remain, watchdog::WatchdogHandle};

/// The time that Codex gets to stop its own commands before SIGKILL. It runs each command in a
/// separate process group, so only Codex can stop them. Codex 0.180.0 needs about 200 ms.
const GRACE: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(25);

/// The evidence that proves a process group stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRule {
    /// No process remains, not even a defunct one.
    Gone,
    /// Defunct processes can remain, because only their parent can remove them.
    NothingCanRun,
}

/// One process group, shared by the task that runs it and the code that stops it.
#[derive(Clone, Default)]
pub struct ProcessGroup(Arc<State>);

#[derive(Default)]
struct State {
    id: OnceLock<u32>,
    /// The group had its time to stop cleanly.
    forced: AtomicBool,
    stopped: AtomicBool,
    watchdog: WatchdogHandle,
}

impl ProcessGroup {
    pub fn new(watchdog: WatchdogHandle) -> Self {
        Self(Arc::new(State {
            watchdog,
            ..State::default()
        }))
    }

    /// Records the new group. Call it immediately after the launch, with no await between them.
    pub fn started(&self, id: u32) {
        if self.0.id.set(id).is_ok() {
            self.0.watchdog.register(id);
        }
    }

    /// Returns the group ID until a stop is confirmed. After that, the system can reuse the ID.
    pub fn running_id(&self) -> Option<u32> {
        let id = self.0.id.get().copied()?;
        (!self.0.stopped.load(Ordering::Acquire)).then_some(id)
    }

    /// Asks the group to stop, and kills its leader after the grace period. A stop still needs
    /// confirmation after this, because helpers can remain.
    pub async fn stop_leader(&self, child: &mut Child) {
        if let Some(id) = self.running_id() {
            signal("TERM", id).await;
            let _ = timeout(GRACE, child.wait()).await;
        }
        let _ = child.kill().await;
    }

    /// Kills the group and waits about two seconds for proof that it stopped.
    pub async fn confirm_stopped(&self, rule: StopRule) -> bool {
        // No ID means that no process started.
        let Some(id) = self.running_id() else {
            return true;
        };
        self.0.forced.store(true, Ordering::Release);
        if !confirm_stopped(id, rule).await {
            return false;
        }
        self.0.stopped.store(true, Ordering::Release);
        self.0.watchdog.unregister(id);
        true
    }

    /// Retries until the group stops. The caller sets any time limit.
    pub async fn clean_up(&self, rule: StopRule) {
        while !self.confirm_stopped(rule).await {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// Kills the process group if its owner goes away early, such as after a timeout or a panic.
pub struct GroupGuard {
    group: ProcessGroup,
    armed: bool,
    grace: Duration,
}

impl GroupGuard {
    pub fn new(group: ProcessGroup) -> Self {
        Self {
            group,
            armed: true,
            grace: Duration::ZERO,
        }
    }

    /// Like `new`, but lets Codex stop its own commands first. The drop can block for that time.
    pub fn with_grace(group: ProcessGroup) -> Self {
        let mut guard = Self::new(group);
        guard.grace = GRACE;
        guard
    }

    /// Stops the group from code that cannot await, if this guard still owns the stop.
    pub fn stop_now(&mut self) {
        let Some(id) = self.group.running_id().filter(|_| self.armed) else {
            return;
        };
        self.armed = false;
        if !self.grace.is_zero() && !self.group.0.forced.load(Ordering::Acquire) {
            signal_now("TERM", id);
            let start = Instant::now();
            while start.elapsed() < self.grace && signal_now("0", id) {
                std::thread::sleep(POLL);
            }
        }
        signal_now("KILL", id);
        // The watchdog keeps the group until this confirms the stop.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let group = self.group.clone();
            runtime.spawn(async move { group.clean_up(StopRule::NothingCanRun).await });
        }
    }

    #[cfg(test)]
    pub fn group(&self) -> &ProcessGroup {
        &self.group
    }

    /// Gives the stop to another owner. This guard never signals the group after that.
    pub fn hand_over(&mut self) -> ProcessGroup {
        self.armed = false;
        self.group.clone()
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.stop_now();
    }
}

#[cfg(unix)]
fn kill_args(signal: &str, id: u32) -> [String; 4] {
    ["-s".into(), signal.into(), "--".into(), format!("-{id}")]
}

/// Blocks for the short time that `kill` needs, because `Drop` cannot await. Returns false if
/// the group is gone.
#[cfg(unix)]
fn signal_now(name: &str, id: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(kill_args(name, id))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(unix))]
fn signal_now(_name: &str, _id: u32) -> bool {
    false
}

#[cfg(unix)]
pub async fn signal(name: &str, id: u32) {
    let _ = Command::new("/bin/kill")
        .args(kill_args(name, id))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[cfg(not(unix))]
pub async fn signal(_name: &str, _id: u32) {}

/// Stops a group that is not a child of this process.
pub async fn stop_unowned(id: u32) -> bool {
    if is_gone(id).await {
        return true;
    }
    signal("TERM", id).await;
    let start = Instant::now();
    while start.elapsed() < GRACE {
        if is_gone(id).await || only_defunct_members_remain(id).await {
            return true;
        }
        tokio::time::sleep(POLL).await;
    }
    confirm_stopped(id, StopRule::NothingCanRun).await
}

#[cfg(unix)]
pub async fn is_gone(id: u32) -> bool {
    let Ok(output) = Command::new("/bin/kill")
        .env("LC_ALL", "C")
        .args(kill_args("0", id))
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
    String::from_utf8_lossy(&output.stderr).contains("No such process")
}

#[cfg(not(unix))]
pub async fn is_gone(_id: u32) -> bool {
    true
}

pub async fn confirm_stopped(id: u32, rule: StopRule) -> bool {
    if is_gone(id).await {
        return true;
    }
    for _ in 0..80 {
        signal("KILL", id).await;
        tokio::time::sleep(POLL).await;
        if is_gone(id).await
            || (rule == StopRule::NothingCanRun && only_defunct_members_remain(id).await)
        {
            return true;
        }
    }
    false
}
