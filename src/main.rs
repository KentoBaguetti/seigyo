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
mod workflow;

use crate::app::{Action, App};
use crate::runtime::Runtime;
use crossterm::event::Event;
use std::{io, time::Duration};

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run(&mut terminal);
    ratatui::restore();
    result
}

fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut runtime = Runtime::default();
    let mut app = App::new();

    while !app.should_quit {
        while let Some(action) = runtime.next_action() {
            dispatch(&mut app, &mut runtime, action);
        }
        terminal.draw(|frame| ui::draw(frame, &app))?;

        if crossterm::event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = crossterm::event::read()?
            && let Some(action) = keybindings::action(key)
        {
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
