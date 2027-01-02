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
mod queue_ui;
mod runtime;
mod session;
mod skills;
mod ui;
mod usage;
mod view;
mod workflow;
mod workspace;
use view::View;

use crate::app::{Action, App, QueueOwnershipState};
use crate::runtime::Runtime;
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute,
};
use seigyo::{
    assignments::Assignments, profiles::Registry, queue::TaskQueue, queue_store::QueueStore,
    settings::ProjectSettings,
};
use std::{env, io, path::Path, time::Duration};

// Process-group confirmation retries for about two seconds before it gives up.
const PLANNER_STOP_LIMIT: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = match execute!(io::stdout(), EnableBracketedPaste) {
        Ok(()) => run(&mut terminal).await,
        Err(error) => Err(error),
    };
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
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
    let mut runtime = Runtime::with_queue_store(queue_store);
    let result = event_loop(terminal, &mut app, &mut runtime);
    runtime.stop_planner(PLANNER_STOP_LIMIT).await;
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    runtime: &mut Runtime,
) -> io::Result<()> {
    let mut view = View::default();
    let mut workspace = workspace::watch();

    dispatch(app, runtime, Action::Skills(skills::Action::Check));
    while !app.should_quit {
        while let Some(action) = runtime.next_action() {
            dispatch(app, runtime, action);
        }
        if let Ok(snapshot) = workspace.try_recv() {
            view.workspace = snapshot;
        }
        terminal.draw(|frame| ui::draw(frame, app, &mut view))?;
        if !crossterm::event::poll(Duration::from_millis(100))? {
            continue;
        }
        let event = crossterm::event::read()?;
        if let Some(action) = view.event(event, app, terminal.size()?) {
            dispatch(app, runtime, action);
        }
    }
    Ok(())
}

fn dispatch(app: &mut App, runtime: &mut Runtime, mut action: Action) {
    while let Some(effect) = app.update(action) {
        let Some(next) = runtime.execute(effect) else {
            break;
        };
        action = next;
    }
}
