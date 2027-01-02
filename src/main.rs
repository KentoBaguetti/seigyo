mod agent;
mod app;
mod codex;
mod consts;
mod defunct;
mod editor;
mod event;
mod input;
mod keybindings;
mod launch;
mod picker;
mod planner;
mod planner_ui;
mod process_group;
mod queue_ui;
mod runtime;
mod session;
mod skills;
mod ui;
mod usage;
mod view;
mod watchdog;
mod workflow;
mod workspace;
use view::View;

use crate::app::{Action, App, QueueOwnershipState};
use crate::runtime::Runtime;
use crate::watchdog::WatchdogHandle;
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, Event},
    execute,
};
use seigyo::{
    assignments::Assignments, profiles::Registry, queue::TaskQueue, queue_store::QueueStore,
    settings::ProjectSettings,
};
use std::{
    env, io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

// Codex gets one second to stop cleanly. Then confirmation retries for about two seconds.
const STOP_LIMIT: Duration = Duration::from_secs(4);

fn main() -> io::Result<()> {
    // The watchdog must never touch the terminal.
    if env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == watchdog::INTERNAL_ARG)
    {
        return watchdog::run();
    }
    run_tui()
}

#[tokio::main]
async fn run_tui() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = match execute!(io::stdout(), EnableBracketedPaste) {
        Ok(()) => run(&mut terminal).await,
        Err(error) => Err(error),
    };
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    // These can fail only if the terminal is gone. Both `ratatui::restore` and a dropped
    // `Terminal` then print the error to that same terminal, which panics.
    if ratatui::try_restore().is_err() {
        std::mem::forget(terminal);
    }
    result
}

fn startup(home: Option<&Path>, cwd: &Path) -> (App, Option<QueueStore>) {
    let Some(home) = home.filter(|dir| dir.is_absolute()) else {
        let mut app = App::with_assignments(Assignments::default());
        app.coder
            .log("! Cannot locate home directory. Using built-in profiles.");
        return (app, None);
    };
    let config = home.join(".config/seigyo");
    let registry = Registry::load(&config.join("agents"));
    let (assignments, settings, warning) = match ProjectSettings::discover(&config, cwd) {
        Ok(settings) => {
            let (assignments, warning) = settings.load(registry);
            (assignments, Some(settings), warning)
        }
        Err(error) => (
            Assignments::new(registry, None, None),
            None,
            Some(error.to_string()),
        ),
    };
    let (queue, ownership, queue_store, queue_warning) = match QueueStore::discover(&config, cwd) {
        Ok(store) => {
            let exists = store.path().exists();
            match store.inspect() {
                Ok(snapshot) => {
                    let ownership = if !exists {
                        QueueOwnershipState::Unclaimed
                    } else {
                        QueueOwnershipState::ReadOnly {
                            active_run: snapshot.active_run,
                            recovery_required: snapshot.recovery_required,
                        }
                    };
                    (snapshot.queue, ownership, Some(store), None)
                }
                Err(error) => {
                    let message = format!("{}: {error}", store.path().display());
                    (
                        TaskQueue::new(),
                        QueueOwnershipState::ReadOnly {
                            active_run: None,
                            recovery_required: false,
                        },
                        Some(store),
                        Some(message),
                    )
                }
            }
        }
        Err(error) => (
            TaskQueue::new(),
            QueueOwnershipState::MemoryOnly,
            None,
            Some(error.to_string()),
        ),
    };
    let mut app = App::with_queue(assignments, queue, ownership);
    app.project_settings = settings;
    app.skills.directory = Some(home.join(".agents/skills"));
    if let Some(message) = warning {
        app.coder
            .log(&format!("! Cannot load project defaults: {message}"));
    }
    if let Some(message) = queue_warning {
        app.coder
            .log(&format!("! Cannot load task queue: {message}"));
    }
    if let QueueOwnershipState::ReadOnly {
        active_run: Some(run),
        recovery_required,
    } = &app.queue_ownership
    {
        if *recovery_required {
            app.coder.log(&format!(
                "! Task #{} has an unresolved run. Open F8 Queue to confirm worker exit and recover.",
                run.task_id
            ));
        } else {
            app.coder.log(&format!(
                "! Another session is running task #{}. Queue is read-only.",
                run.task_id
            ));
        }
    }
    (app, queue_store)
}

async fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let (mut app, queue_store) = startup(env::home_dir().as_deref(), Path::new("."));
    let terminate = termination_flag()?;
    let watchdog = env::current_exe().and_then(|path| WatchdogHandle::spawn(&path));
    let watchdog = watchdog.unwrap_or_else(|error| {
        app.coder.log(&format!(
            "! Cannot start the process watchdog: {error}. Codex can keep running if Seigyo is killed."
        ));
        WatchdogHandle::default()
    });
    let mut runtime = Runtime::with_queue_store(queue_store).with_watchdog(watchdog);
    let result = event_loop(terminal, &mut app, &mut runtime, &terminate);
    runtime.stop_all(STOP_LIMIT).await;
    result
}

/// Returns a flag that a termination signal sets. In raw mode, Ctrl+C is a key and not a signal.
fn termination_flag() -> io::Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        for kind in [
            SignalKind::hangup(),
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::quit(),
        ] {
            let mut signals = signal(kind)?;
            let flag = flag.clone();
            tokio::spawn(async move {
                signals.recv().await;
                flag.store(true, Ordering::Relaxed);
            });
        }
    }
    Ok(flag)
}

/// Reads the terminal on its own thread. After a terminal closes, crossterm retries the failed
/// read forever, so the main loop must never wait inside crossterm.
fn terminal_events() -> mpsc::Receiver<io::Result<Event>> {
    let (tx, rx) = mpsc::sync_channel(64);
    thread::spawn(move || {
        loop {
            let event = crossterm::event::read();
            let failed = event.is_err();
            if tx.send(event).is_err() || failed {
                break;
            }
        }
    });
    rx
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    runtime: &mut Runtime,
    terminate: &AtomicBool,
) -> io::Result<()> {
    let events = terminal_events();
    let mut view = View::default();
    let mut workspace = workspace::watch();

    dispatch(
        app,
        runtime,
        Action::Skills(skills::Action::Check),
        terminate,
    );
    while !app.should_quit && !terminate.load(Ordering::Relaxed) {
        while !terminate.load(Ordering::Relaxed)
            && let Some(action) = runtime.next_action()
        {
            dispatch(app, runtime, action, terminate);
        }
        if let Ok(snapshot) = workspace.try_recv() {
            view.workspace = snapshot;
        }
        terminal.draw(|frame| ui::draw(frame, app, &mut view))?;
        let event = match events.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => event?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("The terminal input reader stopped."));
            }
        };
        if terminate.load(Ordering::Relaxed) {
            break;
        }
        if let Some(action) = view.event(event, app, terminal.size()?) {
            dispatch(app, runtime, action, terminate);
        }
    }
    Ok(())
}

fn dispatch(app: &mut App, runtime: &mut Runtime, mut action: Action, terminate: &AtomicBool) {
    while let Some(effect) = app.update(action) {
        // A finished run can still save its result, but nothing new can start.
        if terminate.load(Ordering::Relaxed) && effect.starts_work() {
            break;
        }
        let Some(next) = runtime.execute(effect) else {
            break;
        };
        action = next;
    }
}

#[cfg(test)]
#[path = "tests/dispatch_tests.rs"]
mod tests;
