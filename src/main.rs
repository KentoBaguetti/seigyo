mod agent;
mod consts;
mod event;
mod ui;
mod usage;
mod workflow;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use event::{AgentCommand, AgentEvent, AgentRole, App};
use std::{io, time::Duration};
use tokio::sync::mpsc;
use workflow::Launch;

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run(&mut terminal);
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
        terminal.draw(|frame| ui::draw(frame, &app))?;
        if !crossterm::event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = crossterm::event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let Some(run) = &active else {
                    return Ok(());
                };
                let _ = run.commands.try_send(AgentCommand::Cancel);
            }
            KeyCode::Char(c) => app.input.push(c),
            KeyCode::Backspace => {
                app.input.pop();
            }
            _ if app.busy() => {}
            KeyCode::Enter if !app.input.trim().is_empty() => {
                let prompt = std::mem::take(&mut app.input);
                let baseline = std::process::Command::new("git")
                    .args(["rev-parse", "--verify", "HEAD"])
                    .output()
                    .ok()
                    .filter(|out| out.status.success())
                    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
                active = Some(Active::start(app.submit(prompt, baseline)));
            }
            KeyCode::F(2) => active = Some(Active::start(app.review())),
            KeyCode::F(3) => active = app.revise().map(Active::start),
            _ => {}
        }
    }
}
