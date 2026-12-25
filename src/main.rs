mod agent;
mod app;
mod codex;
mod consts;
mod event;
mod input;
mod keybindings;
mod runtime;
mod session;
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
use std::{io, time::Duration};

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = execute!(io::stdout(), EnableBracketedPaste).and_then(|_| run(&mut terminal));
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut runtime = Runtime::default();
    let mut app = App::new();
    let mut view = View::default();
    let mut workspace = workspace::watch();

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
    // Finish the baseline lookup before reading another key.
    while let Some(effect) = app.update(action) {
        let Some(next) = runtime.execute(effect) else {
            break;
        };
        action = next;
    }
}
