use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

mod tokens;
pub use tokens::{TokenUsage, new_tokens};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessUsage {
    pub cpu_percent: f32,
    pub rss_kib: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    /// The first letter of the system's process state.
    pub state: char,
    pub cpu_time: Duration,
    pub rss_kib: u64,
}

#[derive(Debug, Default)]
pub struct CpuSampler {
    prev: HashMap<u32, Duration>,
    prev_at: Option<Instant>,
}

impl CpuSampler {
    pub fn sample(&mut self, rows: &[ProcRow], root: u32, now: Instant) -> Option<ProcessUsage> {
        let members = tree_members(rows, root)?;
        let rss_kib = members.iter().map(|row| row.rss_kib).sum();
        let current = members.iter().map(|row| (row.pid, row.cpu_time)).collect();
        let prev = std::mem::replace(&mut self.prev, current);
        let prev_at = self.prev_at.replace(now)?;

        // A process can start and exit between samples, so CPU usage is a lower bound.
        let busy: Duration = members
            .iter()
            .map(|row| {
                row.cpu_time
                    .saturating_sub(prev.get(&row.pid).copied().unwrap_or_default())
            })
            .sum();
        let elapsed = now.saturating_duration_since(prev_at).as_secs_f32();
        Some(ProcessUsage {
            cpu_percent: busy.as_secs_f32() / elapsed * 100.0,
            rss_kib,
        })
    }
}

/// Returns every process group below `root`, or `None` if `root` is not listed.
pub fn descendant_groups(rows: &[ProcRow], root: u32) -> Option<BTreeSet<u32>> {
    let members = tree_members(rows, root)?;
    Some(members.iter().map(|row| row.pgid).collect())
}

/// Returns true if the group leader is suspended and no other member can run.
pub fn group_is_suspended(rows: &[ProcRow], group: u32) -> bool {
    let suspended = |row: &ProcRow| matches!(row.state, 'T' | 't');
    rows.iter().any(|row| row.pid == group && suspended(row))
        && rows
            .iter()
            .filter(|row| row.pgid == group)
            .all(|row| suspended(row) || matches!(row.state, 'Z' | 'X'))
}

fn tree_members(rows: &[ProcRow], root: u32) -> Option<Vec<&ProcRow>> {
    if !rows.iter().any(|row| row.pid == root) {
        return None;
    }

    let mut tree = vec![root];
    let mut next = 0;
    while let Some(&parent) = tree.get(next) {
        tree.extend(
            rows.iter()
                .filter(|row| row.ppid == parent && row.pid != parent)
                .map(|row| row.pid),
        );
        next += 1;
    }

    // Daemonized children can keep the process group after reparenting.
    Some(
        rows.iter()
            .filter(|row| tree.contains(&row.pid) || row.pgid == root)
            .collect(),
    )
}

#[cfg(any(not(target_os = "linux"), test))]
fn parse_ps_row(line: &str) -> Option<ProcRow> {
    let mut fields = line.split_whitespace();
    let row = ProcRow {
        pid: fields.next()?.parse().ok()?,
        ppid: fields.next()?.parse().ok()?,
        pgid: fields.next()?.parse().ok()?,
        state: fields.next()?.chars().next()?,
        cpu_time: parse_cpu_time(fields.next()?)?,
        rss_kib: fields.next()?.parse().ok()?,
    };
    fields.next().is_none().then_some(row)
}

#[cfg(any(not(target_os = "linux"), test))]
fn parse_cpu_time(field: &str) -> Option<Duration> {
    // The ps TIME field has the form [[dd-]hh:]mm:ss[.ff].
    let (days, clock) = match field.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, field),
    };
    let mut parts = clock.rsplit(':');
    let mut seconds: f64 = parts.next()?.parse().ok()?;
    for unit in [60, 3600] {
        if let Some(part) = parts.next() {
            seconds += (part.parse::<u64>().ok()? * unit) as f64;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Duration::try_from_secs_f64(seconds + (days * 86_400) as f64).ok()
}

#[cfg(not(target_os = "linux"))]
pub async fn snapshot() -> Option<Vec<ProcRow>> {
    let output = tokio::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,time=,rss="])
        .env("LC_ALL", "C")
        .output()
        .await
        .ok()?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(parse_ps_row)
            .collect(),
    )
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(line: &str, page_kib: u64) -> Option<ProcRow> {
    // The command name in /proc/<pid>/stat can contain spaces and parentheses.
    let (head, tail) = line.rsplit_once(')')?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
    let ticks = field(14)? + field(15)?;
    Some(ProcRow {
        pid: head.split_once('(')?.0.trim().parse().ok()?,
        ppid: field(4)?.try_into().ok()?,
        pgid: field(5)?.try_into().ok()?,
        state: fields.first()?.chars().next()?,
        cpu_time: Duration::from_millis(ticks * 10),
        rss_kib: field(24)? * page_kib,
    })
}

#[cfg(target_os = "linux")]
pub async fn snapshot() -> Option<Vec<ProcRow>> {
    use std::sync::OnceLock;

    static PAGE_KIB: OnceLock<u64> = OnceLock::new();
    tokio::task::spawn_blocking(|| {
        let page_kib = *PAGE_KIB.get_or_init(|| {
            std::process::Command::new("getconf")
                .arg("PAGESIZE")
                .output()
                .ok()
                .and_then(|output| {
                    String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(4096)
                / 1024
        });
        let rows = std::fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
            .filter_map(|stat| parse_stat(&stat, page_kib))
            .collect();
        Some(rows)
    })
    .await
    .ok()?
}

#[cfg(test)]
#[path = "tests/usage_tests.rs"]
mod tests;
