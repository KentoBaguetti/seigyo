//! Ends the real program in different ways while fake Codex processes run.
#![cfg(unix)]

use std::{
    fs::{self, File},
    io::Write,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const WATCHDOG_ARG: &str = "--internal-process-watchdog";
const LIMIT: Duration = Duration::from_secs(10);

/// Like Codex, runs a command in a separate process group and stops it only after SIGTERM.
/// Records its own ID, the command, and a helper in its own group.
const FAKE_CODEX: &str = r#"#!/bin/bash
set -m
sleep 300 </dev/null >/dev/null 2>&1 &
command=$!
set +m
sleep 300 </dev/null >/dev/null 2>&1 &
echo "$$ $command $!" >> "$HOME/pids"
trap 'kill "$command"; exit 1' TERM
while :; do wait; done
"#;

mod pty {
    use std::{
        ffi::{CStr, OsStr, c_char, c_int},
        fs::{File, OpenOptions},
        os::{
            fd::AsRawFd,
            unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        },
        path::PathBuf,
    };

    #[cfg(target_os = "linux")]
    pub const O_NOCTTY: i32 = 0o400;
    #[cfg(not(target_os = "linux"))]
    pub const O_NOCTTY: i32 = 0x20000;

    // The standard library already links these, so the tests need no new crate.
    unsafe extern "C" {
        fn grantpt(fd: c_int) -> c_int;
        fn unlockpt(fd: c_int) -> c_int;
        fn ptsname(fd: c_int) -> *mut c_char;
    }

    pub fn open() -> (File, PathBuf) {
        // `ptsname` returns shared memory.
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let master = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open("/dev/ptmx")
            .unwrap();
        let fd = master.as_raw_fd();
        // SAFETY: `fd` is an open pty master, and the lock protects the name until it is copied.
        let name = unsafe {
            assert_eq!(grantpt(fd), 0);
            assert_eq!(unlockpt(fd), 0);
            let name = ptsname(fd);
            assert!(!name.is_null());
            CStr::from_ptr(name).to_bytes().to_vec()
        };
        (master, OsStr::from_bytes(&name).into())
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < LIMIT, "timed out: {what}");
        sleep(Duration::from_millis(20));
    }
}

/// A defunct process cannot run, and only its parent can remove it.
fn can_run(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

fn kill(signal: &str, pid: u32) {
    let status = Command::new("/bin/kill")
        .args(["-s", signal, "--", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

struct Session {
    dir: PathBuf,
    app: Child,
    /// The open terminal window: this handle and a process that reads the screen.
    terminal: Option<(File, Child)>,
    watchdog: u32,
}

impl Session {
    fn start(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("seigyo-exit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for child in ["bin", "project"] {
            fs::create_dir_all(dir.join(child)).unwrap();
        }
        let codex = dir.join("bin/codex");
        fs::write(&codex, FAKE_CODEX).unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();

        let (master, slave) = pty::open();
        let slave = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(pty::O_NOCTTY)
            .open(slave)
            .unwrap();
        let tty = || Stdio::from(slave.try_clone().unwrap());
        let sized = Command::new("stty")
            .args(["rows", "40", "cols", "120"])
            .stdin(tty())
            .status();
        assert!(sized.unwrap().success());
        let screen = Command::new("cat")
            .stdin(master.try_clone().unwrap())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let app = Command::new(env!("CARGO_BIN_EXE_seigyo"))
            .current_dir(dir.join("project"))
            .env_clear()
            .env("HOME", &dir)
            .env("TERM", "xterm-256color")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", dir.join("bin").display()),
            )
            .stdin(tty())
            .stdout(tty())
            .stderr(tty())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut session = Self {
            dir,
            app,
            terminal: Some((master, screen)),
            watchdog: 0,
        };
        until("watchdog start", || {
            session.watchdog = session.find_watchdog().unwrap_or(0);
            session.watchdog != 0
        });
        session
    }

    fn find_watchdog(&self) -> Option<u32> {
        let output = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,args="])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains(WATCHDOG_ARG))
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse().ok()?;
                (fields.next()? == self.app.id().to_string()).then_some(pid)
            })
    }

    fn keys(&mut self, keys: &str) {
        let (master, _) = self.terminal.as_mut().unwrap();
        master.write_all(keys.as_bytes()).unwrap();
        sleep(Duration::from_millis(150));
    }

    /// Each launch records three processes.
    fn pids(&self) -> Vec<u32> {
        fs::read_to_string(self.dir.join("pids"))
            .unwrap_or_default()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect()
    }

    /// Starts a Planner turn and a queued Coder task.
    fn start_work(&mut self) {
        self.keys("plan\r");
        until("Planner start", || self.pids().len() == 3);
        // Ctrl+T selects Direct Queue.
        self.keys("\x14");
        self.keys("task\r");
        // A new queue starts paused. F8 opens it, and `p` resumes it.
        self.keys("\x1b[19~");
        self.keys("p");
        until("Coder start", || self.pids().len() == 6);
        assert!(self.pids().into_iter().all(can_run));
        assert!(self.running(), "{}", self.queue());
    }

    fn running(&self) -> bool {
        self.queue().contains("Running") || self.queue().contains("running")
    }

    fn queue(&self) -> String {
        fn find(dir: &Path) -> Option<PathBuf> {
            fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    find(&path)
                } else {
                    (path.extension()? == "json").then_some(path)
                }
            })
        }
        find(&self.dir.join(".config")).map_or_else(String::new, |p| fs::read_to_string(p).unwrap())
    }

    fn close_terminal(&mut self) {
        let (master, mut screen) = self.terminal.take().unwrap();
        drop(master);
        screen.kill().unwrap();
        screen.wait().unwrap();
    }

    fn wait(&mut self) -> ExitStatus {
        let mut status = None;
        until("Seigyo exit", || {
            status = self.app.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }

    fn assert_nothing_runs(&self) {
        until("Codex, helper, and watchdog exit", || {
            !self.pids().into_iter().any(can_run) && !can_run(self.watchdog)
        });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.app.kill();
        let _ = self.app.wait();
        if let Some((_, screen)) = &mut self.terminal {
            let _ = screen.kill();
            let _ = screen.wait();
        }
        for pid in self.pids() {
            // A panic here would hide the failed assertion.
            let _ = Command::new("/bin/kill")
                .args(["-s", "KILL", "--", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn termination_signals_stop_everything_and_mark_the_task() {
    for signal in ["TERM", "HUP", "INT", "QUIT"] {
        let mut session = Session::start(signal);
        session.start_work();
        kill(signal, session.app.id());
        assert!(session.wait().success(), "{signal}");
        // Seigyo itself confirmed the stop, so nothing remains for the watchdog.
        assert!(!session.pids().into_iter().any(can_run), "{signal}");
        session.assert_nothing_runs();
        let queue = session.queue();
        assert!(queue.contains("Interrupted when Seigyo exited"), "{queue}");
    }
}

#[test]
fn a_closed_terminal_stops_everything_with_or_without_a_signal() {
    for signal in [Some("HUP"), None] {
        let mut session = Session::start(&format!("closed-{}", signal.is_some()));
        session.start_work();
        session.close_terminal();
        if let Some(signal) = signal {
            kill(signal, session.app.id());
        }
        // A second panic during cleanup would abort the process.
        assert_eq!(session.wait().signal(), None);
        session.assert_nothing_runs();
        let queue = session.queue();
        assert!(queue.contains("Interrupted when Seigyo exited"), "{queue}");
    }
}

#[test]
fn the_watchdog_stops_everything_after_sigkill() {
    let mut session = Session::start("kill");
    session.start_work();
    // The watchdog must outlive signals while Seigyo runs.
    for signal in ["HUP", "TERM", "INT", "QUIT"] {
        kill(signal, session.watchdog);
    }
    sleep(Duration::from_millis(100));
    assert!(can_run(session.watchdog));
    kill("KILL", session.app.id());
    assert_eq!(session.wait().signal(), Some(9));
    session.assert_nothing_runs();
    // Nothing confirmed the stop to the queue, so F8 recovery must still apply.
    let queue = session.queue();
    assert!(
        session.running() && !queue.contains("Interrupted"),
        "{queue}"
    );
}
