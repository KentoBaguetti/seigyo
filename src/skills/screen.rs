use super::{Action, Screen, Setup};
use crossterm::event::{Event, KeyCode::*, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::Stylize,
    text::Line,
    widgets::Paragraph,
};

pub fn input(setup: &Setup, event: Event) -> Option<Action> {
    let source = matches!(setup.screen, Screen::Source(_));
    let key = match event {
        Event::Paste(s) if source => return Some(Action::Type(s)),
        Event::Key(k) if k.kind == KeyEventKind::Press => k,
        _ => return None,
    };
    Some(match key.code {
        Esc => Action::Cancel,
        Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Action::Cancel,
        Char(c) if source => Action::Type(c.into()),
        Backspace if source => Action::Backspace,
        PageUp => Action::Scroll(false),
        PageDown => Action::Scroll(true),
        Up => Action::Move(false),
        Down => Action::Move(true),
        Enter => Action::Select,
        Char('y' | 'Y') => Action::Confirm,
        Char('l' | 'L') => Action::Source(false),
        Char('g' | 'G') => Action::Source(true),
        Char('r' | 'R') => Action::Retry,
        Char('c' | 'C') => Action::Continue,
        _ => return None,
    })
}

pub fn draw(frame: &mut Frame, setup: &Setup) {
    let area = frame.area();
    let width = area.width - 2;
    let mut lines = Vec::new();
    let mut highlight = None;
    let mut add = |text: String, selected: bool| {
        let start = lines.len();
        for line in crate::ui::wrap(&text, width, usize::MAX).0 {
            let row = Line::from(format!(" {line}"));
            lines.push(if selected { row.black().on_cyan() } else { row });
        }
        if selected {
            highlight = Some(start);
        }
    };
    let help = match &setup.screen {
        Screen::Closed => return,
        Screen::Checking => {
            add("Checking enabled skills with Codex…".into(), false);
            "Esc Cancel"
        }
        Screen::Installing(plan) => {
            add(
                format!("Installing {} and checking availability…", plan.name),
                false,
            );
            "Waiting for verification"
        }
        Screen::Failed(error) => {
            add(format!("Cannot verify skills. {error}"), false);
            add(
                "Continuing omits all skills for this session. Profile instructions stay active."
                    .into(),
                false,
            );
            "R Retry · C Continue without skills · Esc Cancel"
        }
        Screen::Choose => {
            if !setup.message.is_empty() {
                add(setup.message.clone(), false);
            }
            for (i, row) in setup.rows.iter().enumerate() {
                let selected = i == setup.selected;
                let disabled = !row.copies.is_empty() && !row.copies.iter().any(|s| s.enabled);
                let label = if row.copies.is_empty() {
                    "Missing"
                } else if disabled {
                    "Disabled"
                } else {
                    "Choose one"
                };
                add(
                    format!("{} · {} · {label}", row.name, row.roles),
                    selected && (disabled || row.copies.is_empty()),
                );
                let mut j = 0;
                for skill in &row.copies {
                    let active = selected && skill.enabled && setup.copy == j;
                    let source = skill.plugin.as_deref().unwrap_or("file");
                    let status = if skill.enabled {
                        j += 1;
                        ""
                    } else {
                        "disabled · "
                    };
                    add(
                        format!("  {status}{source} · {} · {}", skill.scope, skill.path),
                        active,
                    );
                }
            }
            if setup
                .rows
                .iter()
                .any(|r| r.copies.iter().any(|s| s.enabled))
            {
                "↑↓ Browse · Enter Choose · L Local · G Git · R Retry · Esc Cancel"
            } else {
                "↑↓ Select · L Install local · G Install Git · R Retry · C Continue without these skills · Esc Cancel"
            }
        }
        Screen::Source(plan) => {
            add(
                format!(
                    "Install {} from {}",
                    plan.name,
                    if plan.git {
                        "Git (HTTPS URL or absolute repo path, optional #subdirectory)"
                    } else {
                        "a local skill directory"
                    }
                ),
                false,
            );
            add(format!("> {}▏", plan.source), true);
            "Enter Preview · Esc Back"
        }
        Screen::Confirm(plan) => {
            add(format!("Install {} for this user?", plan.name), false);
            add(
                format!(
                    "{} source: {}",
                    if plan.git { "Git" } else { "Local" },
                    plan.source
                ),
                false,
            );
            add(
                format!("Destination: {}", plan.destination.display()),
                false,
            );
            add("Only install skills you trust.".into(), false);
            "Y Confirm install · Esc Back"
        }
    };
    let help = crate::ui::wrap(help, width, usize::MAX).0;
    let [title, body, footer] =
        Layout::vertical([Length(1), Min(2), Length(help.len() as u16)]).areas(area);
    let max = lines.len().saturating_sub(body.height as usize);
    let start = if matches!(setup.screen, Screen::Source(_)) {
        max
    } else if !setup.message.is_empty() || setup.selected == 0 && setup.copy == 0 {
        0
    } else {
        highlight.unwrap_or(0).saturating_sub(1)
    };
    let offset = start.saturating_add(setup.scroll).min(max);
    let heading = if max > 0 {
        " Skill setup · PgUp/PgDn"
    } else {
        " Skill setup"
    };
    frame.render_widget(Line::from(heading).cyan().bold(), title);
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>()),
        body,
    );
    frame.render_widget(
        Paragraph::new(
            help.into_iter()
                .map(|s| Line::from(format!(" {s}")).yellow())
                .collect::<Vec<_>>(),
        ),
        footer,
    );
}
