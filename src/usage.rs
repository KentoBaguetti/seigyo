use std::{
    collections::HashMap,
    ops::AddAssign,
    time::{Duration, Instant},
};

use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenUsage {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.cached_input += other.cached_input;
        self.output += other.output;
    }
}

impl TokenUsage {
    /// Subtracts another usage field by field, clamping each field at zero.
    ///
    /// Parameters:
    ///   - other: TokenUsage, the usage to subtract
    ///
    /// Returns:
    ///   - TokenUsage: the per-field difference, never below zero
    fn saturating_sub(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_sub(other.input),
            cached_input: self.cached_input.saturating_sub(other.cached_input),
            output: self.output.saturating_sub(other.output),
        }
    }
}

/// Converts a cumulative token report into the tokens used since the previous report.
/// Codex reports usage cumulative per process, starting from zero in each new process, resumes included.
///
/// Parameters:
///   - run_reported: &mut TokenUsage, the last cumulative report for this process; updated to `reported`
///   - reported: TokenUsage, the latest cumulative report
///
/// Returns:
///   - TokenUsage: the tokens used since the previous report
pub fn new_tokens(run_reported: &mut TokenUsage, reported: TokenUsage) -> TokenUsage {
    let delta = reported.saturating_sub(*run_reported);
    *run_reported = reported;
    delta
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessUsage {
    pub cpu_percent: f32,
    pub rss_kib: u64,
}

/// Reads the token usage from a Codex `turn.completed` event. Missing fields count as zero.
///
/// Parameters:
///   - json: &Value, the parsed JSON event
///
/// Returns:
///   - Option<TokenUsage>: the usage, or None when the event has no `usage` object
pub fn parse_turn_usage(json: &Value) -> Option<TokenUsage> {
    let usage = json.get("usage")?.as_object()?;
    let field = |name| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
    Some(TokenUsage {
        input: field("input_tokens"),
        cached_input: field("cached_input_tokens"),
        output: field("output_tokens"),
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub cpu_time: Duration,
    pub rss_kib: u64,
}

#[derive(Debug, Default)]
pub struct CpuSampler {
    prev: HashMap<u32, Duration>,
    prev_at: Option<Instant>,
}

impl CpuSampler {
    /// Measures CPU and memory for a process and its descendants since the previous sample.
    ///
    /// CPU is the growth in CPU time of the processes alive at both samples, so the figure is a
    /// lower bound: a process that starts and exits between two samples is never seen, and a
    /// process that exits loses the CPU time it used after the previous sample.
    ///
    /// Parameters:
    ///   - rows: &[ProcRow], a snapshot of every process on the system
    ///   - root: u32, the pid at the top of the tree to measure
    ///   - now: Instant, when the snapshot was taken
    ///
    /// Returns:
    ///   - Option<ProcessUsage>: CPU percent over the window and current resident memory, or None
    ///     on the first sample or when `root` is not running
    pub fn sample(&mut self, rows: &[ProcRow], root: u32, now: Instant) -> Option<ProcessUsage> {
        let members = tree_members(rows, root)?;
        let rss_kib = members.iter().map(|row| row.rss_kib).sum();
        let current = members.iter().map(|row| (row.pid, row.cpu_time)).collect();
        let prev = std::mem::replace(&mut self.prev, current);
        let prev_at = self.prev_at.replace(now)?;

        let busy: Duration = members
            .iter()
            .map(|row| row.cpu_time.saturating_sub(prev.get(&row.pid).copied().unwrap_or_default()))
            .sum();
        let elapsed = now.saturating_duration_since(prev_at).as_secs_f32();
        Some(ProcessUsage { cpu_percent: busy.as_secs_f32() / elapsed * 100.0, rss_kib })
    }
}

/// Finds the root process, its descendants, and any process in the root's process group,
/// which catches children that daemonized and were reparented away from the tree.
///
/// Parameters:
///   - rows: &[ProcRow], a snapshot of every process on the system
///   - root: u32, the pid at the top of the tree
///
/// Returns:
///   - Option<Vec<&ProcRow>>: the matching rows, or None when `root` is not in `rows`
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

    Some(
        rows.iter()
            .filter(|row| tree.contains(&row.pid) || row.pgid == root)
            .collect(),
    )
}

/// Parses one line of `ps -o pid=,ppid=,pgid=,time=,rss=` output.
///
/// Parameters:
///   - line: &str, one line of `ps` output
///
/// Returns:
///   - Option<ProcRow>: the parsed row, or None for headers, blank lines, or malformed lines
#[cfg(any(not(target_os = "linux"), test))]
fn parse_ps_row(line: &str) -> Option<ProcRow> {
    let mut fields = line.split_whitespace();
    let row = ProcRow {
        pid: fields.next()?.parse().ok()?,
        ppid: fields.next()?.parse().ok()?,
        pgid: fields.next()?.parse().ok()?,
        cpu_time: parse_cpu_time(fields.next()?)?,
        rss_kib: fields.next()?.parse().ok()?,
    };
    fields.next().is_none().then_some(row)
}

/// Parses a `ps` CPU time in the form `[[dd-]hh:]mm:ss[.ff]`.
///
/// Parameters:
///   - field: &str, the TIME column from `ps`
///
/// Returns:
///   - Option<Duration>: the CPU time, or None when the field is malformed
#[cfg(any(not(target_os = "linux"), test))]
fn parse_cpu_time(field: &str) -> Option<Duration> {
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

/// Lists every process on the system by running `ps`.
///
/// Returns:
///   - Option<Vec<ProcRow>>: one row per process, or None when `ps` could not be run
#[cfg(not(target_os = "linux"))]
pub async fn snapshot() -> Option<Vec<ProcRow>> {
    let output = tokio::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,time=,rss="])
        .env("LC_ALL", "C")
        .output()
        .await
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).lines().filter_map(parse_ps_row).collect())
}

/// Parses the contents of `/proc/<pid>/stat`. Fields are read after the last `)` because the
/// command name may itself contain spaces and parentheses.
///
/// Parameters:
///   - line: &str, the contents of the stat file
///   - page_kib: u64, the memory page size in KiB, used to convert the RSS page count
///
/// Returns:
///   - Option<ProcRow>: the parsed row, or None when the line is malformed
#[cfg(any(target_os = "linux", test))]
fn parse_stat(line: &str, page_kib: u64) -> Option<ProcRow> {
    let (head, tail) = line.rsplit_once(')')?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
    let ticks = field(14)? + field(15)?;
    Some(ProcRow {
        pid: head.split_once('(')?.0.trim().parse().ok()?,
        ppid: field(4)?.try_into().ok()?,
        pgid: field(5)?.try_into().ok()?,
        cpu_time: Duration::from_millis(ticks * 10),
        rss_kib: field(24)? * page_kib,
    })
}

/// Lists every process on the system by reading `/proc`.
///
/// Returns:
///   - Option<Vec<ProcRow>>: one row per readable process, or None when `/proc` could not be read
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
                .and_then(|output| String::from_utf8_lossy(&output.stdout).trim().parse::<u64>().ok())
                .unwrap_or(4096)
                / 1024
        });
        let rows = std::fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit())))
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
