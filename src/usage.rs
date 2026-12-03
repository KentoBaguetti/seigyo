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
    fn saturating_sub(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_sub(other.input),
            cached_input: self.cached_input.saturating_sub(other.cached_input),
            output: self.output.saturating_sub(other.output),
        }
    }
}

/// Codex reports usage cumulative per process, starting from zero in each new process, resumes included.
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
mod tests {
    use serde_json::json;

    use super::*;

    fn row(pid: u32, ppid: u32, cpu_ms: u64, rss_kib: u64) -> ProcRow {
        ProcRow { pid, ppid, pgid: pid, cpu_time: Duration::from_millis(cpu_ms), rss_kib }
    }

    #[test]
    fn sampler_reports_cpu_load_over_the_window() {
        let start = Instant::now();
        let mut sampler = CpuSampler::default();
        let before = [row(1, 0, 0, 1), row(100, 1, 5_000, 1000), row(200, 100, 2_000, 2000), row(300, 100, 1_000, 3000), row(999, 1, 0, 9999)];
        assert_eq!(sampler.sample(&before, 100, start), None);

        let after = [row(1, 0, 0, 1), row(100, 1, 5_500, 1000), row(200, 100, 2_000, 2500), row(400, 200, 300, 500), row(999, 1, 9_000, 9999)];
        let usage = sampler.sample(&after, 100, start + Duration::from_secs(2)).unwrap();
        assert_eq!(usage.rss_kib, 4000);
        assert!((usage.cpu_percent - 40.0).abs() < 1e-3, "{usage:?}");
    }

    #[test]
    fn sampler_includes_reparented_members_of_the_root_process_group() {
        let start = Instant::now();
        let mut sampler = CpuSampler::default();
        let daemon = ProcRow { pgid: 100, ..row(500, 1, 0, 700) };
        let stranger = ProcRow { pgid: 600, ..row(600, 1, 0, 9000) };
        sampler.sample(&[row(100, 1, 0, 1000), daemon, stranger], 100, start);

        let daemon = ProcRow { cpu_time: Duration::from_millis(1_000), ..daemon };
        let stranger = ProcRow { cpu_time: Duration::from_millis(1_000), ..stranger };
        let usage = sampler.sample(&[row(100, 1, 0, 1000), daemon, stranger], 100, start + Duration::from_secs(1)).unwrap();
        assert_eq!(usage.rss_kib, 1700);
        assert!((usage.cpu_percent - 100.0).abs() < 1e-3, "{usage:?}");
    }

    #[test]
    fn sampler_is_none_when_root_is_absent() {
        let start = Instant::now();
        let mut sampler = CpuSampler::default();
        let rows = [row(100, 1, 0, 1000)];
        sampler.sample(&rows, 100, start);
        assert_eq!(sampler.sample(&rows, 999, start + Duration::from_secs(1)), None);
        assert_eq!(sampler.sample(&[], 100, start + Duration::from_secs(2)), None);
    }

    #[test]
    fn ps_rows_parse_cpu_time_formats_and_skip_garbage() {
        let output = "\n  PID  PPID  PGID  TIME  RSS\nnot a process\n  100     1   100   0:00.03  20000\n  200   100   100  12:34.56  30000\n  300   100   300  1:02:03.45  5000\n  400   100   400  2-01:00:00  4000\n  500   100   100  abc  1000\n  600   100   100  0:01.00  1000 extra\n";
        let rows: Vec<ProcRow> = output.lines().filter_map(parse_ps_row).collect();
        assert_eq!(
            rows,
            vec![
                ProcRow { pgid: 100, ..row(100, 1, 30, 20000) },
                ProcRow { pgid: 100, ..row(200, 100, 754_560, 30000) },
                row(300, 100, 3_723_450, 5000),
                row(400, 100, 176_400_000, 4000),
            ]
        );
    }

    #[test]
    fn proc_stat_line_parses_fields_after_the_last_paren() {
        let line = "4242 (codex (worker) x) S 4200 4100 4242 0 -1 4194304 100 0 0 0 150 50 0 0 20 0 8 0 12345 104857600 300 18446744073709551615";
        assert_eq!(parse_stat(line, 4), Some(ProcRow { pgid: 4100, ..row(4242, 4200, 2_000, 1200) }));
    }

    #[test]
    fn new_tokens_counts_only_growth_since_last_report() {
        let mut run_reported = TokenUsage::default();
        let first = TokenUsage { input: 10_000, cached_input: 6_000, output: 1_000 };
        let second = TokenUsage { input: 15_000, cached_input: 9_000, output: 1_500 };

        assert_eq!(new_tokens(&mut run_reported, first), first);
        assert_eq!(
            new_tokens(&mut run_reported, second),
            TokenUsage { input: 5_000, cached_input: 3_000, output: 500 }
        );
    }

    #[test]
    fn parse_turn_usage_reads_all_fields() {
        let event = json!({
            "type": "turn.completed",
            "usage": { "input_tokens": 1200, "cached_input_tokens": 800, "output_tokens": 300 }
        });
        assert_eq!(
            parse_turn_usage(&event),
            Some(TokenUsage { input: 1200, cached_input: 800, output: 300 })
        );
    }

    #[test]
    fn parse_turn_usage_defaults_missing_fields_to_zero() {
        let event = json!({ "type": "turn.completed", "usage": { "output_tokens": 42 } });
        assert_eq!(
            parse_turn_usage(&event),
            Some(TokenUsage { input: 0, cached_input: 0, output: 42 })
        );
    }

    #[test]
    fn parse_turn_usage_is_none_without_usage() {
        assert_eq!(parse_turn_usage(&json!({ "type": "turn.completed" })), None);
        assert_eq!(parse_turn_usage(&json!({ "type": "turn.completed", "usage": 5 })), None);
    }
}
