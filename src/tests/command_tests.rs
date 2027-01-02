use super::*;
use crate::usage::ProcRow;

fn listing(pids: &[u32], complete: bool) -> Listing {
    let row = |&pid: &u32| ProcRow {
        pid,
        ppid: if pid == 100 { 1 } else { 100 },
        pgid: pid,
        state: 'S',
        cpu_time: Duration::ZERO,
        rss_kib: 0,
    };
    Listing {
        rows: pids.iter().map(row).collect(),
        complete,
    }
}

#[test]
fn an_incomplete_listing_never_forgets_a_command() {
    let group = ProcessGroup::default();
    group.started(100);
    let known = || group.commands(|c| c.groups.iter().copied().collect::<Vec<_>>());
    assert!(group.observe(&listing(&[100, 200], true)));
    assert!(group.observe(&listing(&[100, 300], false)));
    assert_eq!(known(), [200, 300]);
    assert!(group.observe(&listing(&[100, 300], true)));
    assert_eq!(known(), [300]);
}
