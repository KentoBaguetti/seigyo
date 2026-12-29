use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::Stylize,
    text::{Line, Span},
    widgets::Paragraph,
};
use seigyo::{
    assignments::Source,
    profiles::{Profile, Registry},
};

use crate::{
    app::{Action, App},
    event::AgentRole::{self, *},
    view::Scroll,
};

#[derive(Debug)]
pub enum Assignment {
    Use(String),
    Save(String),
    Clear,
}

pub struct Picker {
    role: AgentRole,
    selected: usize,
    preview: bool,
    scroll: Scroll,
    show_message: bool,
}

impl Picker {
    pub fn new(role: AgentRole, app: &App) -> Self {
        let mut picker = Self {
            role,
            selected: 0,
            preview: false,
            scroll: Scroll::default(),
            show_message: false,
        };
        picker.select_current(app);
        picker
    }

    fn select_current(&mut self, app: &App) {
        let (profile, _) = app.assignments.selected(self.role);
        self.selected = app
            .assignments
            .registry()
            .profiles()
            .position(|p| p.id == profile.id)
            .unwrap_or_default();
        self.preview = false;
        self.show_message = false;
    }

    fn selected<'a>(&self, registry: &'a Registry) -> &'a Profile {
        registry.profiles().nth(self.selected).expect("profile row")
    }

    pub fn key(&mut self, key: KeyEvent, app: &App) -> Option<Action> {
        use KeyCode::*;
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        let registry = app.assignments.registry();
        let choice = match key.code {
            Tab | BackTab => {
                self.role = if self.role == Coder { Reviewer } else { Coder };
                self.select_current(app);
                return None;
            }
            Enter => {
                self.preview = !self.preview;
                self.scroll.top = Some(0);
                self.show_message = false;
                return None;
            }
            Char('u' | 'U') if self.preview => Assignment::Use(self.selected(registry).id.clone()),
            Char('s' | 'S') if self.preview => Assignment::Save(self.selected(registry).id.clone()),
            Char('c' | 'C') => Assignment::Clear,
            code if self.preview => {
                self.scroll.key(code);
                return None;
            }
            Up => {
                self.selected = self.selected.saturating_sub(1);
                self.show_message = false;
                return None;
            }
            Down => {
                self.selected = (self.selected + 1).min(registry.profiles().count() - 1);
                self.show_message = false;
                return None;
            }
            _ => return None,
        };
        self.show_message = true;
        Some(Action::Profile(self.role, choice))
    }

    pub fn draw(&mut self, frame: &mut Frame, app: &App) {
        let registry = app.assignments.registry();
        let role = match self.role {
            Coder => "Coder",
            Reviewer => "Reviewer",
        };
        let (next, source) = app.assignments.selected(self.role);
        let source = match source {
            Source::Session => "session",
            Source::Project => "project",
            Source::Builtin => "built-in",
        };
        let current = app.task_profile_id(self.role).unwrap_or("—");
        let saved = app.assignments.role(self.role).project_default();
        let default = saved.map_or_else(
            || "—".into(),
            |id| match registry.get(id) {
                Some(profile) => profile.local.name.clone(),
                None => format!("[missing] {id}"),
            },
        );
        let header = vec![
            Line::from(format!(" Profiles · {role}")).cyan().bold(),
            Line::from(format!(
                " Current: {}",
                registry.get(current).map_or(current, |p| &p.local.name)
            )),
            Line::from(format!(" Next [{source}]: {}", next.local.name)),
            Line::from(format!(" Default: {default}")),
        ];

        let area = frame.area();
        let controls = "Tab Role  C Clear  Esc Back";
        let footer = if self.preview {
            vec![
                Line::from("↑↓ Scroll  Enter List"),
                Line::from("U Use session  S Save"),
                Line::from(controls),
            ]
        } else {
            vec![Line::from("↑↓ Browse  Enter Preview"), Line::from(controls)]
        };
        let message = self
            .show_message
            .then(|| Line::from(app.profile_message.as_str()).yellow());
        let [top, body, notice, bottom] = Layout::vertical([
            Length(header.len() as u16),
            Min(1),
            Length(u16::from(message.is_some())),
            Length(footer.len() as u16),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(header), top);
        frame.render_widget(Paragraph::new(footer).dark_gray(), bottom);
        if let Some(message) = message {
            frame.render_widget(Paragraph::new(message), notice);
        }

        if self.preview {
            let profile = self.selected(registry);
            let text = preview(profile, registry);
            let rows = crate::ui::wrap(&text, body.width, usize::MAX).0;
            self.scroll.page = body.height as usize;
            self.scroll.max = rows.len().saturating_sub(self.scroll.page);
            let start = self
                .scroll
                .top
                .unwrap_or(self.scroll.max)
                .min(self.scroll.max);
            frame.render_widget(
                Paragraph::new(
                    rows.into_iter()
                        .skip(start)
                        .take(self.scroll.page)
                        .map(Line::from)
                        .collect::<Vec<_>>(),
                ),
                body,
            );
        } else {
            let start = (self.selected + 1).saturating_sub(body.height as usize);
            let rows = registry
                .profiles()
                .enumerate()
                .skip(start)
                .take(body.height as usize)
                .map(|(i, profile)| {
                    let item = Span::from(format!(" {} ({})", profile.local.name, profile.id));
                    Line::from(if i == self.selected {
                        item.black().on_cyan()
                    } else {
                        item
                    })
                })
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(rows), body);
        }
    }
}

fn preview(profile: &Profile, registry: &Registry) -> String {
    let mut text = format!("{} ({})\n", profile.local.name, profile.id);
    if let Some(parent) = profile
        .local
        .extends
        .as_deref()
        .and_then(|id| registry.get(id))
    {
        text.push_str(&format!(
            "\nInherited from {} ({})\nSkills: {}\n{}\n",
            parent.local.name,
            parent.id,
            skill_names(&parent.skills),
            parent.instructions
        ));
    }
    text.push_str(&format!(
        "\nLocal\nSkills: {}\n{}",
        skill_names(&profile.local.skills),
        profile.local.instructions
    ));
    text
}

fn skill_names(skills: &[String]) -> String {
    if skills.is_empty() {
        "None".into()
    } else {
        skills.join(", ")
    }
}

#[cfg(test)]
#[path = "tests/picker_tests.rs"]
mod tests;
