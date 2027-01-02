use super::*;

fn member(pgid: u32, defunct: bool) -> Member {
    Member { pgid, defunct }
}

#[test]
fn a_group_is_defunct_only_if_every_listed_member_is() {
    let others = [member(1, false), member(2, true)];
    assert!(!all_defunct(&others, 7));
    assert!(all_defunct(&[member(1, false), member(7, true)], 7));
    assert!(all_defunct(&[member(7, true), member(7, true)], 7));
    assert!(!all_defunct(&[member(7, true), member(7, false)], 7));
    assert!(!all_defunct(&[member(7, false), member(7, true)], 7));
}

#[test]
fn process_rows_report_the_group_and_defunct_state() {
    assert_eq!(parse_ps_row("  812 Z+"), Some(member(812, true)));
    assert_eq!(parse_ps_row("  812 Ss"), Some(member(812, false)));
    assert_eq!(parse_ps_row("  812"), None);

    let stat = |state: &str, threads: u32| {
        format!("90 (a) Z (b)) {state} 1 812 812 0 -1 0 0 0 0 0 0 0 0 0 20 0 {threads} 0 100 0 0 0")
    };
    assert_eq!(parse_stat(&stat("Z", 1)), Some(member(812, true)));
    assert_eq!(parse_stat(&stat("S", 1)), Some(member(812, false)));
    assert_eq!(parse_stat(&stat("Z", 2)), Some(member(812, false)));
    assert_eq!(parse_stat("90 (codex) Z 1"), None);
}
