//! Starts, tracks, and stops the process groups that Seigyo creates.

use std::{
    collections::BTreeSet,
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::{
    process::{Child, Command},
    time::timeout,
};

use crate::{
    defunct::only_defunct_members_remain,
    usage::{self, ProcRow},
    watchdog::WatchdogHandle,
};

/// The time that Codex gets to stop its own commands before SIGKILL. It runs each command in a
/// separate process group, so only Codex can stop them. Codex 0.180.0 needs about 200 ms.
const GRACE: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(25);

/// The evidence that proves a process group stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRule {
    /// No process remains, not even a defunct one. After an early end, no command that Codex
    /// started in another group can run either.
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
    commands: Mutex<Commands>,
    watchdog: WatchdogHandle,
}

/// Codex runs each shell command in a separate process group, which can outlive Codex. Seigyo
/// watches these groups and never signals them.
#[derive(Default)]
struct Commands {
    groups: BTreeSet<u32>,
    /// Codex ended early, so it possibly left a command behind.
    required: bool,
    /// The process list was not readable, so a command can be missing from `groups`.
    unknown: bool,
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

    /// Records the command groups that run now and forgets those that ended.
    pub fn observe(&self, rows: &[ProcRow]) -> bool {
        let Some(id) = self.running_id() else {
            return false;
        };
        let Some(mut current) = usage::descendant_groups(rows, id) else {
            return false;
        };
        current.remove(&id);
        self.commands(|commands| {
            let listed = |group: &u32| rows.iter().any(|row| row.pgid == *group);
            commands.groups.retain(listed);
            commands.groups.append(&mut current);
        });
        true
    }

    /// Records that Codex ended early. A later confirmation then also covers its commands.
    pub fn require_commands_stopped(&self) {
        self.commands(|commands| commands.required = true);
    }

    /// Asks the group to stop, and kills it after the grace period. A stop still needs
    /// confirmation after this, because helpers and commands can remain.
    pub async fn stop_leader(&self, child: &mut Child) {
        self.require_commands_stopped();
        if let Some(id) = self.running_id() {
            self.list_commands().await;
            signal("TERM", id).await;
            if timeout(GRACE, child.wait()).await.is_err() {
                // A suspended Codex cannot start a command between the list and the kill.
                signal("STOP", id).await;
                self.list_commands().await;
                signal("KILL", id).await;
            }
        }
        let _ = child.kill().await;
    }

    async fn list_commands(&self) {
        let seen = usage::snapshot().await.is_some_and(|r| self.observe(&r));
        self.commands(|commands| commands.unknown = !seen);
    }

    /// Ends all use of a stopped group's ID, because the system can reuse it.
    fn retire(&self, id: u32) {
        self.0.stopped.store(true, Ordering::Release);
        self.0.watchdog.unregister(id);
    }

    fn commands<T>(&self, use_commands: impl FnOnce(&mut Commands) -> T) -> T {
        let mut commands = self.0.commands.lock();
        use_commands(
            commands
                .as_mut()
                .unwrap_or_else(|e| PoisonError::get_mut(e)),
        )
    }

    async fn commands_stopped(&self) -> bool {
        let groups = self.commands(|commands| match commands {
            Commands {
                required: false, ..
            } => Some(BTreeSet::new()),
            Commands { unknown: true, .. } => None,
            Commands { groups, .. } => Some(groups.clone()),
        });
        let Some(groups) = groups else { return false };
        for group in groups {
            let mut attempts = 20;
            while !nothing_can_run(group).await {
                attempts -= 1;
                if attempts == 0 {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // The system can reuse the ID now, so do not check it again.
            self.commands(|commands| commands.groups.remove(&group));
        }
        true
    }

    /// Kills the group and waits about two seconds for proof that it stopped.
    pub async fn confirm_stopped(&self, rule: StopRule) -> bool {
        // No ID means that no process started.
        if let Some(id) = self.running_id() {
            self.0.forced.store(true, Ordering::Release);
            if !confirm_stopped(id, rule).await {
                return false;
            }
            self.retire(id);
        }
        rule == StopRule::NothingCanRun || self.commands_stopped().await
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
            while start.elapsed() < self.grace {
                if is_gone_now(id) {
                    self.group.retire(id);
                    return;
                }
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

/// Blocks for the short time that `kill` needs, because `Drop` cannot await.
#[cfg(unix)]
fn signal_now(name: &str, id: u32) {
    let _ = std::process::Command::new("/bin/kill")
        .args(kill_args(name, id))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn signal_now(_name: &str, _id: u32) {}

/// The blocking form of `is_gone`.
#[cfg(unix)]
fn is_gone_now(id: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .env("LC_ALL", "C")
        .args(kill_args("0", id))
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|output| reports_no_group(&output))
}

#[cfg(not(unix))]
fn is_gone_now(_id: u32) -> bool {
    true
}

/// A probe can fail for other reasons, so only this message confirms that the group is gone.
#[cfg(unix)]
fn reports_no_group(output: &std::process::Output) -> bool {
    !output.status.success() && String::from_utf8_lossy(&output.stderr).contains("No such process")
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
        if nothing_can_run(id).await {
            return true;
        }
        tokio::time::sleep(POLL).await;
    }
    confirm_stopped(id, StopRule::NothingCanRun).await
}

#[cfg(unix)]
pub async fn is_gone(id: u32) -> bool {
    Command::new("/bin/kill")
        .env("LC_ALL", "C")
        .args(kill_args("0", id))
        .stdin(Stdio::null())
        .output()
        .await
        .is_ok_and(|output| reports_no_group(&output))
}

#[cfg(not(unix))]
pub async fn is_gone(_id: u32) -> bool {
    true
}

/// A parent that does not collect its processes can leave defunct ones in a stopped group.
pub async fn nothing_can_run(id: u32) -> bool {
    is_gone(id).await
        || only_defunct_members_remain(id).await
        // The last defunct process can go between the first two checks.
        || is_gone(id).await
}

pub async fn confirm_stopped(id: u32, rule: StopRule) -> bool {
    if is_gone(id).await {
        return true;
    }
    for _ in 0..80 {
        signal("KILL", id).await;
        tokio::time::sleep(POLL).await;
        if is_gone(id).await || (rule == StopRule::NothingCanRun && nothing_can_run(id).await) {
            return true;
        }
    }
    false
}

#[cfg(all(test, unix))]
#[path = "tests/process_group_tests.rs"]
mod tests;
