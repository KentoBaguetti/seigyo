mod agent;
mod consts;
mod editor;
mod event;
mod ui;
mod usage;
mod view;
mod workflow;
mod workspace;

use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind},
    execute,
};
use event::{AgentCommand, AgentEvent, AgentRole, App};
use std::{io, time::Duration};
use tokio::sync::mpsc;
use view::{Action, View};
use workflow::Launch;

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = execute!(io::stdout(), EnableBracketedPaste).and_then(|_| run(&mut terminal));
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

// A launch owns both channels so late events cannot affect the next run.
struct Active {
    role: AgentRole,
    events: mpsc::Receiver<(AgentRole, AgentEvent)>,
    commands: mpsc::Sender<AgentCommand>,
}

impl Active {
    fn start(request: Launch) -> Self {
        let (tx, events) = mpsc::channel(100);
        let (commands, rx) = mpsc::channel(1);
        tokio::spawn(agent::run_agent(
            tx,
            rx,
            request.role,
            request.prompt,
            request.thread,
        ));
        Self {
            role: request.role,
            events,
            commands,
        }
    }
}

fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut app = App::new();
    let mut view = View::default();
    let mut workspace = workspace::watch();
    let mut active: Option<Active> = None;
    loop {
        while let Some(run) = &mut active {
            let (role, event) = match run.events.try_recv() {
                Ok(pair) => pair,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    (run.role, AgentEvent::Failed("Agent disconnected".into()))
                }
            };
            if let Some(request) = app.on_event(role, event) {
                active = Some(Active::start(request));
            } else if !app.busy() {
                active = None;
            }
        }
        if let Ok(snapshot) = workspace.try_recv() {
            view.workspace = snapshot;
        }
        terminal.draw(|frame| ui::draw(frame, &app, &mut view))?;
        if !crossterm::event::poll(Duration::from_millis(100))? {
            continue;
        }
        let action = match crossterm::event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => view.key(key, &app),
            Event::Paste(text)
                if view.mode == view::Mode::Dashboard && view.focus == view::Focus::Prompt =>
            {
                let mut paste = text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\t', "    ");
                paste.retain(|c| c == '\n' || !c.is_control());
                view.editor.insert(&paste);
                None
            }
            _ => None,
        };
        let request = match action {
            Some(Action::Quit) => return Ok(()),
            Some(Action::Cancel) => {
                if let Some(run) = &active {
                    let _ = run.commands.try_send(AgentCommand::Cancel);
                }
                continue;
            }
            Some(Action::Submit(prompt)) => app.submit(prompt, workspace::baseline()),
            Some(Action::Review) => app.review(),
            Some(Action::Revise) => app.revise().expect("available revision"),
            None => continue,
        };
        active = Some(Active::start(request));
    }
}
