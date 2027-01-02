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
    queue::TaskId,
};

use crate::{
    app::{Action, App, QueueAction},
    editor::{Editor, Outcome},
    event::AgentRole::{self, *},
    input::terminal_text,
    view::Scroll,
};

#[derive(Debug)]
pub enum Assignment {
    Use(String),
    Save(String),
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTarget {
    Global,
    Task(TaskId),
    PlannerDraft,
}

pub struct Picker {
    target: PickerTarget,
    role: AgentRole,
    selected: usize,
    preview: bool,
    scroll: Scroll,
    show_message: bool,
    editor: Option<Editor>,
    saving: bool,
    read_only_notice: bool,
}

impl Picker {
    pub fn new(role: AgentRole, app: &App) -> Self {
        Self::for_target(PickerTarget::Global, role, app)
    }

    pub fn for_task(task_id: TaskId, role: AgentRole, app: &App) -> Self {
        Self::for_target(PickerTarget::Task(task_id), role, app)
    }

    pub fn for_draft(app: &App) -> Self {
        Self::for_target(PickerTarget::PlannerDraft, Coder, app)
    }

    fn for_target(target: PickerTarget, role: AgentRole, app: &App) -> Self {
        let mut picker = Self {
            target,
            role,
            selected: 0,
            preview: false,
            scroll: Scroll::default(),
            show_message: false,
            editor: None,
            saving: false,
            read_only_notice: false,
        };
        picker.select_current(app);
        picker
    }

    fn current_target_id<'a>(&self, app: &'a App) -> Option<&'a str> {
        match self.target {
            PickerTarget::Global => Some(&app.assignments.selected(self.role).0.id),
            PickerTarget::Task(id) => app.queue.get(id).map(|task| match self.role {
                Coder => task.coder_profile.as_str(),
                Reviewer => task.reviewer_profile.as_str(),
            }),
            PickerTarget::PlannerDraft => app.planner.draft.as_ref().map(|draft| match self.role {
                Coder => draft.coder_profile.as_str(),
                Reviewer => draft.reviewer_profile.as_str(),
            }),
        }
    }

    fn select_current(&mut self, app: &App) {
        let target_id = self.current_target_id(app);
        self.selected = target_id
            .and_then(|id| {
                app.assignments
                    .registry()
                    .profiles()
                    .position(|p| p.id == id)
            })
            .unwrap_or_default();
        self.preview = false;
        self.show_message = false;
        self.read_only_notice = false;
    }

    fn selected<'a>(&self, registry: &'a Registry) -> &'a Profile {
        registry.profiles().nth(self.selected).expect("profile row")
    }

    pub fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    pub fn close(&mut self, key: KeyEvent, app: &App) -> bool {
        self.finish_save(app);
        if self.editor.is_none() {
            return true;
        }
        self.key(key, app);
        false
    }

    pub fn paste(&mut self, text: String, app: &App) {
        self.finish_save(app);
        if let Some(editor) = &mut self.editor {
            editor.paste(text);
        }
    }

    fn finish_save(&mut self, app: &App) {
        if !self.saving {
            return;
        }
        let Some(result) = &app.profile_save else {
            return;
        };
        self.saving = false;
        match result {
            Ok(id) => {
                self.editor = None;
                self.preview = true;
                self.scroll.top = Some(0);
                self.selected = app
                    .assignments
                    .registry()
                    .profiles()
                    .position(|profile| profile.id == *id)
                    .expect("saved profile");
                self.show_message = true;
            }
            Err(error) => {
                if let Some(editor) = &mut self.editor {
                    editor.show_error(error.clone());
                }
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent, app: &App) -> Option<Action> {
        use KeyCode::*;
        self.finish_save(app);
        let registry = app.assignments.registry();
        if let Some(editor) = &mut self.editor {
            return match editor.key(key, registry) {
                Outcome::Stay => None,
                Outcome::Close => {
                    self.editor = None;
                    None
                }
                Outcome::Save(save) => {
                    self.saving = true;
                    Some(Action::SaveProfile(save))
                }
            };
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        self.read_only_notice = false;
        match key.code {
            Tab | BackTab => {
                self.role = if self.role == Coder { Reviewer } else { Coder };
                self.select_current(app);
                None
            }
            Enter => {
                self.preview = !self.preview;
                self.scroll.top = Some(0);
                self.show_message = false;
                None
            }
            Char('n' | 'N' | 'x' | 'X' | 'e' | 'E') => {
                let profile = self.selected(registry);
                let edit = matches!(key.code, Char('e' | 'E'));
                if edit && !profile.id.starts_with("user.") {
                    self.read_only_notice = true;
                    return None;
                }
                let parent = (!matches!(key.code, Char('n' | 'N'))).then_some(profile);
                self.editor = Some(Editor::new(parent, edit));
                self.show_message = false;
                None
            }
            Char('u' | 'U') if self.preview => {
                let id = self.selected(registry).id.clone();
                self.show_message = true;
                match self.target {
                    PickerTarget::Global => Some(Action::Profile(self.role, Assignment::Use(id))),
                    PickerTarget::Task(task_id) => Some(Action::Queue(QueueAction::SetProfile {
                        id: task_id,
                        role: self.role,
                        profile_id: id,
                    })),
                    PickerTarget::PlannerDraft => Some(Action::DraftProfile(self.role, id)),
                }
            }
            Char('s' | 'S') if self.preview && self.target == PickerTarget::Global => {
                self.show_message = true;
                Some(Action::Profile(
                    self.role,
                    Assignment::Save(self.selected(registry).id.clone()),
                ))
            }
            Char('c' | 'C') if self.target == PickerTarget::Global => {
                self.show_message = true;
                Some(Action::Profile(self.role, Assignment::Clear))
            }
            code if self.preview => {
                self.scroll.key(code);
                None
            }
            Up => {
                self.selected = self.selected.saturating_sub(1);
                self.show_message = false;
                None
            }
            Down => {
                self.selected = (self.selected + 1).min(registry.profiles().count() - 1);
                self.show_message = false;
                None
            }
            _ => None,
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, app: &App) {
        self.finish_save(app);
        let registry = app.assignments.registry();
        if let Some(editor) = &mut self.editor {
            editor.draw(frame, registry);
            return;
        }
        let role = match self.role {
            Coder => "Coder",
            Reviewer => "Reviewer",
        };
        let header = match self.target {
            PickerTarget::Global => {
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
                vec![
                    Line::from(format!(" Profiles · {role}")).cyan().bold(),
                    Line::from(format!(
                        " Current: {}",
                        registry.get(current).map_or(current, |p| &p.local.name)
                    )),
                    Line::from(format!(" Next [{source}]: {}", next.local.name)),
                    Line::from(format!(" Default: {default}")),
                ]
            }
            PickerTarget::Task(_) | PickerTarget::PlannerDraft => {
                let task_profile = self.current_target_id(app).map_or_else(
                    || "—".into(),
                    |id| match registry.get(id) {
                        Some(profile) => format!("{} ({})", profile.local.name, profile.id),
                        None => format!("[missing] {id}"),
                    },
                );
                let (target, title) = match self.target {
                    PickerTarget::Task(id) => (
                        format!("Task #{id}"),
                        app.queue
                            .get(id)
                            .map_or("Task removed", |task| task.title.as_str()),
                    ),
                    _ => (
                        "Draft".into(),
                        app.planner
                            .draft
                            .as_ref()
                            .map_or("Draft removed", |draft| draft.spec.title.as_str()),
                    ),
                };
                vec![
                    Line::from(format!(" Profiles · {target} · {role}"))
                        .cyan()
                        .bold(),
                    Line::from(format!(" Task: {title}")),
                    Line::from(format!(" Assigned: {task_profile}")),
                ]
            }
        };

        let area = frame.area();
        let controls = match self.target {
            PickerTarget::Global => "Tab Role  C Clear  Esc Back",
            PickerTarget::Task(_) | PickerTarget::PlannerDraft => "Tab Role  Esc Back",
        };
        let mut footer = if self.preview {
            let assign_hint = match self.target {
                PickerTarget::Global => "U Use session  S Save",
                PickerTarget::Task(_) => "U Assign to task",
                PickerTarget::PlannerDraft => "U Assign to draft",
            };
            vec![
                Line::from("↑↓ Scroll  Enter List"),
                Line::from(assign_hint),
                Line::from(controls),
            ]
        } else {
            vec![Line::from("↑↓ Browse  Enter Preview"), Line::from(controls)]
        };
        footer.push(Line::from(
            if self.selected(registry).id.starts_with("user.") {
                "N New   X Extend   E Edit"
            } else {
                "N New   X Extend"
            },
        ));
        let message = if self.read_only_notice {
            Some(Line::from("Built-in. Use X to extend.").yellow())
        } else {
            self.show_message
                .then(|| Line::from(app.profile_message.as_str()).yellow())
        };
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
            let text = terminal_text(&preview(profile, registry));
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
