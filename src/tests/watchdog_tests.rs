use super::*;

#[test]
fn only_groups_without_a_confirmed_stop_remain() {
    let groups = read_groups(&b"+20\n+30\n-20\n+40\n-99\n"[..]);
    assert_eq!(groups, BTreeSet::from([30, 40]));
    assert!(read_groups(&b""[..]).is_empty());
}

#[test]
fn unclear_lines_never_select_a_group() {
    // `kill -- -1` signals every process, and `-0` signals the watchdog's own group.
    let unclear = b"+0\n+1\n-1\n+\n\n20\n++20\n+-20\n+ 20\n+2x\n+99999999999\n\xff\n+77\n+123";
    assert_eq!(read_groups(&unclear[..]), BTreeSet::from([77]));
}

#[test]
fn a_dead_watchdog_does_not_stop_group_tracking() {
    let handle = WatchdogHandle::spawn(Path::new("/usr/bin/true")).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    handle.register(4242);
    assert_eq!(handle.groups(), [4242]);
    handle.unregister(4242);
    assert!(handle.is_idle());
    assert!(WatchdogHandle::spawn(Path::new("/missing/seigyo")).is_err());
}
