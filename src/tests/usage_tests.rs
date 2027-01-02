use super::*;

fn row(pid: u32, ppid: u32, cpu_ms: u64, rss_kib: u64) -> ProcRow {
    ProcRow {
        pid,
        ppid,
        pgid: pid,
        state: 'S',
        cpu_time: Duration::from_millis(cpu_ms),
        rss_kib,
    }
}

#[test]
fn sampler_reports_cpu_load_over_the_window() {
    let start = Instant::now();
    let mut sampler = CpuSampler::default();
    let before = [
        row(1, 0, 0, 1),
        row(100, 1, 5_000, 1000),
        row(200, 100, 2_000, 2000),
        row(300, 100, 1_000, 3000),
        row(999, 1, 0, 9999),
    ];
    assert_eq!(sampler.sample(&before, 100, start), None);

    let after = [
        row(1, 0, 0, 1),
        row(100, 1, 5_500, 1000),
        row(200, 100, 2_000, 2500),
        row(400, 200, 300, 500),
        row(999, 1, 9_000, 9999),
    ];
    let usage = sampler
        .sample(&after, 100, start + Duration::from_secs(2))
        .unwrap();
    assert_eq!(usage.rss_kib, 4000);
    assert!((usage.cpu_percent - 40.0).abs() < 1e-3, "{usage:?}");
}

#[test]
fn sampler_includes_reparented_members_of_the_root_process_group() {
    let start = Instant::now();
    let mut sampler = CpuSampler::default();
    let daemon = ProcRow {
        pgid: 100,
        ..row(500, 1, 0, 700)
    };
    let stranger = ProcRow {
        pgid: 600,
        ..row(600, 1, 0, 9000)
    };
    sampler.sample(&[row(100, 1, 0, 1000), daemon, stranger], 100, start);

    let daemon = ProcRow {
        cpu_time: Duration::from_millis(1_000),
        ..daemon
    };
    let stranger = ProcRow {
        cpu_time: Duration::from_millis(1_000),
        ..stranger
    };
    let usage = sampler
        .sample(
            &[row(100, 1, 0, 1000), daemon, stranger],
            100,
            start + Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(usage.rss_kib, 1700);
    assert!((usage.cpu_percent - 100.0).abs() < 1e-3, "{usage:?}");
}

#[test]
fn sampler_is_none_when_root_is_absent() {
    let start = Instant::now();
    let mut sampler = CpuSampler::default();
    let rows = [row(100, 1, 0, 1000)];
    sampler.sample(&rows, 100, start);
    assert_eq!(
        sampler.sample(&rows, 999, start + Duration::from_secs(1)),
        None
    );
    assert_eq!(
        sampler.sample(&[], 100, start + Duration::from_secs(2)),
        None
    );
}

#[test]
fn ps_rows_parse_cpu_time_formats_and_skip_garbage() {
    let output = "\n  PID  PPID  PGID  STAT  TIME  RSS\nnot a process\n  100     1   100  Ss  0:00.03  20000\n  200   100   100  S+  12:34.56  30000\n  300   100   300  T  1:02:03.45  5000\n  400   100   400  S  2-01:00:00  4000\n  500   100   100  S  abc  1000\n  600   100   100  S  0:01.00  1000 extra\n";
    let rows: Vec<ProcRow> = output.lines().filter_map(parse_ps_row).collect();
    assert_eq!(
        rows,
        vec![
            ProcRow {
                pgid: 100,
                ..row(100, 1, 30, 20000)
            },
            ProcRow {
                pgid: 100,
                ..row(200, 100, 754_560, 30000)
            },
            ProcRow {
                state: 'T',
                ..row(300, 100, 3_723_450, 5000)
            },
            row(400, 100, 176_400_000, 4000),
        ]
    );
}

#[test]
fn proc_stat_line_parses_fields_after_the_last_paren() {
    let line = "4242 (codex (worker) x) S 4200 4100 4242 0 -1 4194304 100 0 0 0 150 50 0 0 20 0 8 0 12345 104857600 300 18446744073709551615";
    assert_eq!(
        parse_stat(line, 4),
        Some(ProcRow {
            pgid: 4100,
            ..row(4242, 4200, 2_000, 1200)
        })
    );
}

#[test]
fn new_tokens_counts_only_growth_since_last_report() {
    let mut run_reported = TokenUsage::default();
    let first = TokenUsage {
        input: 10_000,
        cached_input: 6_000,
        output: 1_000,
    };
    let second = TokenUsage {
        input: 15_000,
        cached_input: 9_000,
        output: 1_500,
    };

    assert_eq!(new_tokens(&mut run_reported, first), first);
    assert_eq!(
        new_tokens(&mut run_reported, second),
        TokenUsage {
            input: 5_000,
            cached_input: 3_000,
            output: 500
        }
    );
}

#[test]
fn a_group_is_suspended_only_if_no_member_can_run() {
    let member = |pid, state| ProcRow {
        pgid: 100,
        state,
        ..row(pid, 1, 0, 0)
    };
    let suspended = |rows: &[ProcRow]| group_is_suspended(rows, 100);
    let other = row(900, 1, 0, 0);
    assert!(suspended(&[member(100, 'T'), member(200, 'T'), other]));
    assert!(suspended(&[member(100, 'T'), member(200, 'Z')]));
    assert!(!suspended(&[member(100, 'S')]));
    assert!(!suspended(&[member(100, 'T'), member(200, 'R')]));
    // An exited leader no longer links its commands to the group.
    assert!(!suspended(&[member(100, 'Z'), member(200, 'T')]));
    assert!(!suspended(&[member(200, 'T')]) && !suspended(&[]));
}
