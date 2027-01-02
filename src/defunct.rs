//! Tells a process group that can still run from one that holds only defunct processes.

#[derive(Debug, PartialEq, Eq)]
struct Member {
    pgid: u32,
    defunct: bool,
}

/// Returns true only if the system lists the group and each member is defunct. `kill` cannot
/// tell, because it still finds a process that exited until the parent collects it.
///
/// Send SIGKILL to the group first, so that no member can fork during the listing.
pub async fn only_defunct_members_remain(pgid: u32) -> bool {
    members()
        .await
        .is_some_and(|members| all_defunct(&members, pgid))
}

fn all_defunct(members: &[Member], pgid: u32) -> bool {
    let mut group = members.iter().filter(|member| member.pgid == pgid);
    // An empty group contradicts `kill`, so it confirms nothing.
    group.next().is_some_and(|member| member.defunct) && group.all(|member| member.defunct)
}

/// Returns `None` if any process is unreadable, because it could be a live member.
#[cfg(not(target_os = "linux"))]
async fn members() -> Option<Vec<Member>> {
    let output = tokio::process::Command::new("ps")
        .args(["-A", "-o", "pgid=,stat="])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(parse_ps_row)
        .collect()
}

#[cfg(target_os = "linux")]
async fn members() -> Option<Vec<Member>> {
    tokio::task::spawn_blocking(|| {
        const ESRCH: i32 = 3;
        let mut members = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|name| name.parse::<u32>().is_ok())
            {
                continue;
            }
            match std::fs::read(entry.path().join("stat")) {
                Ok(stat) => members.push(parse_stat(&String::from_utf8_lossy(&stat))?),
                // The process ended after the directory was listed.
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(ESRCH) => {}
                Err(_) => return None,
            }
        }
        Some(members)
    })
    .await
    .ok()?
}

#[cfg(any(not(target_os = "linux"), test))]
fn parse_ps_row(line: &str) -> Option<Member> {
    let mut fields = line.split_whitespace();
    Some(Member {
        pgid: fields.next()?.parse().ok()?,
        defunct: fields.next()?.starts_with('Z'),
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat(line: &str) -> Option<Member> {
    // The command name in /proc/<pid>/stat can contain spaces and parentheses.
    let (_, tail) = line.rsplit_once(')')?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3).copied();
    // A process whose first thread exited also shows `Z` while its other threads run.
    let threads: u32 = field(20)?.parse().ok()?;
    Some(Member {
        pgid: field(5)?.parse().ok()?,
        defunct: matches!(field(3)?, "Z" | "X") && threads <= 1,
    })
}

#[cfg(test)]
#[path = "tests/defunct_tests.rs"]
mod tests;
