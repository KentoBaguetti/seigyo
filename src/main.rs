mod agent;
mod app;
mod codex;
mod consts;
mod editor;
mod event;
mod input;
mod keybindings;
mod launch;
mod picker;
mod runtime;
mod session;
mod skills;
mod ui;
mod usage;
mod view;
mod workflow;
mod workspace;
use view::View;

use crate::app::{Action, App};
use crate::runtime::Runtime;
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute,
};
use seigyo::{assignments::Assignments, profiles::Registry, settings::ProjectSettings};
use std::{env, io, path::Path, time::Duration};

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = execute!(io::stdout(), EnableBracketedPaste).and_then(|_| run(&mut terminal));
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

fn startup(home: Option<&Path>, cwd: &Path) -> App {
    let Some(home) = home.filter(|dir| dir.is_absolute()) else {
        let mut app = App::with_assignments(Assignments::default());
        app.coder
            .log("! Cannot locate home directory. Using built-in profiles.");
        return app;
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
    let mut app = App::with_assignments(assignments);
    app.project_settings = settings;
    app.skills.directory = Some(home.join(".agents/skills"));
    if let Some(message) = warning {
        app.coder
            .log(&format!("! Cannot load project defaults: {message}"));
    }
    app
}

fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut runtime = Runtime::default();
    let mut app = startup(env::home_dir().as_deref(), Path::new("."));
    let mut view = View::default();
    let mut workspace = workspace::watch();

    dispatch(
        &mut app,
        &mut runtime,
        Action::Skills(skills::Action::Check),
    );
    while !app.should_quit {
        while let Some(action) = runtime.next_action() {
            dispatch(&mut app, &mut runtime, action);
        }
        if let Ok(snapshot) = workspace.try_recv() {
            view.workspace = snapshot;
        }
        terminal.draw(|frame| ui::draw(frame, &app, &mut view))?;
        if !crossterm::event::poll(Duration::from_millis(100))? {
            continue;
        }
        let event = crossterm::event::read()?;
        if let Some(action) = view.event(event, &app, terminal.size()?) {
            dispatch(&mut app, &mut runtime, action);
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
