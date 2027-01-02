//! Starts, tracks, and stops the process groups that Seigyo creates.

use std::{
    collections::BTreeSet,
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::process::{Child, Command};

use crate::{
    defunct::only_defunct_members_remain,
    usage::{self, Listing},
    watchdog::WatchdogHandle,
};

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
    stopped: AtomicBool,
    commands: Mutex<Commands>,
    watchdog: WatchdogHandle,
}

/// Codex runs each shell command in a separate process group, which can outlive Codex. Seigyo
/// watches these groups and never signals them.
#[derive(Default)]
struct Commands {
    groups: BTreeSet<u32>,
    evidence: Evidence,
}

/// Shows if `Commands::groups` can prove that no command remains.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Evidence {
    /// Codex did not end early, so nobody needs the proof.
    #[default]
    NotNeeded,
    /// The list is complete.
    Complete,
    /// Codex ended before a complete list. The system no longer links its commands to it.
    Missing,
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

    /// Records the command groups that run now. Only a complete listing proves that one ended.
    pub fn observe(&self, listing: &Listing) -> bool {
        let rows = &listing.rows;
        let Some(id) = self.running_id() else {
            return false;
        };
        let Some(mut current) = usage::descendant_groups(rows, id) else {
            return false;
        };
        current.remove(&id);
        self.commands(|commands| {
            let listed = |group: &u32| rows.iter().any(|row| row.pgid == *group);
            if listing.complete {
                commands.groups.retain(listed);
            }
            commands.groups.append(&mut current);
        });
        true
    }

    /// Records that the observed commands are complete.
    pub fn commands_are_listed(&self) {
        self.commands(|commands| commands.evidence = Evidence::Complete);
    }

    /// Records that Codex ended with no sign that it stopped its commands. A fast exit can hide a
    /// command from every list, so an empty list proves nothing.
    pub fn ended_without_evidence(&self) {
        self.commands(|commands| commands.evidence = Evidence::Missing);
    }

    /// Returns false if the rule covers commands and no later check can prove that they stopped.
    pub fn stop_is_proven(&self, rule: StopRule) -> bool {
        rule == StopRule::NothingCanRun
            || self.commands(|commands| commands.evidence != Evidence::Missing)
    }

    /// Kills the group and its leader. A stop still needs confirmation after this.
    pub async fn stop_leader(&self, child: &mut Child) {
        if let Some(id) = self.running_id() {
            self.list_commands(id).await;
            signal("KILL", id).await;
        }
        let _ = child.kill().await;
    }

    /// Lists the commands while Codex is suspended, so that it cannot start one during the list.
    async fn list_commands(&self, id: u32) {
        self.ended_without_evidence();
        for _ in 0..20 {
            // A process that still starts can lose the signal, so send it each time.
            signal("STOP", id).await;
            let Some(listing) = usage::snapshot().await else {
                continue;
            };
            if !usage::group_is_suspended(&listing, id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            // The first list can predate the suspension in part. Only a second one is complete.
            if let Some(listing) = usage::snapshot().await
                && usage::group_is_suspended(&listing, id)
                && self.observe(&listing)
            {
                self.commands_are_listed();
            }
            return;
        }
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
        let groups = self.commands(|commands| match commands.evidence {
            Evidence::NotNeeded => Some(BTreeSet::new()),
            Evidence::Complete => Some(commands.groups.clone()),
            Evidence::Missing => None,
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
            if !confirm_stopped(id, rule).await {
                return false;
            }
            self.0.stopped.store(true, Ordering::Release);
            self.0.watchdog.unregister(id);
        }
        rule == StopRule::NothingCanRun || self.commands_stopped().await
    }

    /// Retries until the group stops. The caller sets any time limit, and must also check
    /// `stop_is_proven`.
    pub async fn clean_up(&self, rule: StopRule) {
        while !self.confirm_stopped(rule).await {
            if self.running_id().is_none() && !self.stop_is_proven(rule) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// Kills the process group if its owner goes away early, such as after a timeout or a panic.
pub struct GroupGuard {
    group: ProcessGroup,
    armed: bool,
}

impl GroupGuard {
    pub fn new(group: ProcessGroup) -> Self {
        Self { group, armed: true }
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
        let Some(id) = self.group.running_id().filter(|_| self.armed) else {
            return;
        };
        kill_now(id);
        // The watchdog keeps the group until this confirms the stop.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let group = self.group.clone();
            runtime.spawn(async move { group.clean_up(StopRule::NothingCanRun).await });
        }
    }
}

#[cfg(unix)]
fn kill_args(signal: &str, id: u32) -> [String; 4] {
    ["-s".into(), signal.into(), "--".into(), format!("-{id}")]
}

/// Blocks for the short time that `kill` needs, because `Drop` cannot await.
#[cfg(unix)]
fn kill_now(id: u32) {
    let _ = std::process::Command::new("/bin/kill")
        .args(kill_args("KILL", id))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_now(_id: u32) {}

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
        tokio::time::sleep(Duration::from_millis(25)).await;
        if is_gone(id).await || (rule == StopRule::NothingCanRun && nothing_can_run(id).await) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "tests/command_tests.rs"]
mod command_tests;
