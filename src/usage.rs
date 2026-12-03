use std::ops::AddAssign;

use serde_json::Value;
use tokio::process::Command;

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

struct PsRow {
    pid: u32,
    ppid: u32,
    usage: ProcessUsage,
}

fn parse_ps_row(line: &str) -> Option<PsRow> {
    let mut fields = line.split_whitespace();
    let row = PsRow {
        pid: fields.next()?.parse().ok()?,
        ppid: fields.next()?.parse().ok()?,
        usage: ProcessUsage {
            cpu_percent: fields.next()?.parse().ok()?,
            rss_kib: fields.next()?.parse().ok()?,
        },
    };
    fields.next().is_none().then_some(row)
}

pub fn tree_usage(ps_output: &str, root_pid: u32) -> Option<ProcessUsage> {
    let rows: Vec<PsRow> = ps_output.lines().filter_map(parse_ps_row).collect();
    if !rows.iter().any(|row| row.pid == root_pid) {
        return None;
    }

    let mut tree = vec![root_pid];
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
            .filter(|row| tree.contains(&row.pid))
            .fold(ProcessUsage { cpu_percent: 0.0, rss_kib: 0 }, |total, row| ProcessUsage {
                cpu_percent: total.cpu_percent + row.usage.cpu_percent,
                rss_kib: total.rss_kib + row.usage.rss_kib,
            }),
    )
}

pub async fn sample_tree(root_pid: u32) -> Option<ProcessUsage> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,%cpu=,rss="])
        .output()
        .await
        .ok()?;
    tree_usage(&String::from_utf8_lossy(&output.stdout), root_pid)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const PS_OUTPUT: &str = "    1     0   0.5   1024
  100     1  10.0  20000
  200   100  25.5  30000
  300   200   4.5  40000
  400     1  99.0  99999
";

    #[test]
    fn tree_usage_sums_root_and_descendants_only() {
        assert_eq!(
            tree_usage(PS_OUTPUT, 100),
            Some(ProcessUsage { cpu_percent: 40.0, rss_kib: 90000 })
        );
    }

    #[test]
    fn tree_usage_of_leaf_is_just_the_leaf() {
        assert_eq!(
            tree_usage(PS_OUTPUT, 300),
            Some(ProcessUsage { cpu_percent: 4.5, rss_kib: 40000 })
        );
    }

    #[test]
    fn tree_usage_is_none_when_root_is_absent() {
        assert_eq!(tree_usage(PS_OUTPUT, 999), None);
        assert_eq!(tree_usage("", 100), None);
    }

    #[test]
    fn tree_usage_skips_blank_and_garbage_lines() {
        let output = "\n  PID  PPID  %CPU   RSS\nnot a process\n  100     1  10.0  20000\n\n  200   100  abc  30000\n  300   100   2.0  5000 extra\n  400   100   1.0  4000\n";
        assert_eq!(
            tree_usage(output, 100),
            Some(ProcessUsage { cpu_percent: 11.0, rss_kib: 24000 })
        );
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
