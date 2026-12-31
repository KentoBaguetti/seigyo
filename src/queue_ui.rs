use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Stylize},
    text::Line,
    widgets::{Block, Paragraph},
};
use seigyo::{
    profiles::Registry,
    queue::{QueueMode, QueuedTask, TaskId, TaskSpec, TaskStatus},
    queue_store::ActiveRun,
};

use crate::{
    app::{Action, App, QueueAction},
    input::{Edit, Input},
};

const ACCENT: Color = Color::Cyan;
const MUTED: Color = Color::DarkGray;
const WARN: Color = Color::Yellow;

pub enum QueueKeyOutcome {
    Stay,
    Close,
    OpenProfilePicker(TaskId),
    Action(Box<Action>),
}

#[derive(Default)]
pub struct QueueView {
    pub page: usize,
    pub selected: usize,
    pub page_size: usize,
    editor: Option<TaskEditor>,
    saving_edit: bool,
    confirm_recover: Option<ActiveRun>,
    notice: Option<String>,
}

impl QueueView {
    pub fn modal_open(&self) -> bool {
        self.editor.is_some() || self.confirm_recover.is_some()
    }

    pub fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    pub fn paste(&mut self, text: String, app: &App) {
        self.finish_edit_save(app);
        if let Some(editor) = &mut self.editor {
            editor.paste(text);
        }
    }

    fn finish_edit_save(&mut self, app: &App) {
        if !self.saving_edit {
            return;
        }
        let Some(result) = &app.queue_edit_result else {
            return;
        };
        self.saving_edit = false;
        match result {
            Ok(()) => {
                self.editor = None;
                self.notice = None;
            }
            Err(error) => {
                if let Some(editor) = &mut self.editor {
                    editor.error = Some(error.clone());
                }
            }
        }
    }

    fn effective_page_size(&self) -> usize {
        self.page_size.max(1)
    }

    #[cfg(test)]
    pub fn total_pages(&self, len: usize) -> usize {
        len.div_ceil(self.effective_page_size()).max(1)
    }

    fn clamp(&mut self, len: usize) -> (usize, usize, usize) {
        let page_size = self.effective_page_size();
        let total_pages = len.div_ceil(page_size).max(1);
        self.page = self.page.min(total_pages - 1);
        let start = self.page * page_size;
        let end = (start + page_size).min(len);
        let count = end.saturating_sub(start);
        self.selected = if count == 0 {
            0
        } else {
            self.selected.min(count - 1)
        };
        (start, end, total_pages)
    }

    #[cfg(test)]
    pub fn selected_task<'a>(&mut self, app: &'a App) -> Option<&'a QueuedTask> {
        let tasks = app.queue.tasks();
        let (start, end, _) = self.clamp(tasks.len());
        if start >= end {
            return None;
        }
        tasks.get(start + self.selected)
    }

    fn focus_index(&mut self, index: usize, len: usize) {
        let page_size = self.effective_page_size();
        let total_pages = len.div_ceil(page_size).max(1);
        self.page = (index / page_size).min(total_pages - 1);
        self.selected = index % page_size;
    }

    pub fn key(&mut self, key: KeyEvent, app: &App) -> QueueKeyOutcome {
        use KeyCode::*;
        self.finish_edit_save(app);
        if let Some(run) = self.confirm_recover.clone() {
            return match key.code {
                Char('y' | 'Y') => {
                    self.confirm_recover = None;
                    self.notice = None;
                    QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::RecoverRun(run))))
                }
                Esc | Char('n' | 'N') => {
                    self.confirm_recover = None;
                    QueueKeyOutcome::Stay
                }
                _ => QueueKeyOutcome::Stay,
            };
        }

        if let Some(editor) = &mut self.editor {
            return match editor.key(key, app.assignments.registry()) {
                EditorOutcome::Stay => QueueKeyOutcome::Stay,
                EditorOutcome::Close => {
                    self.editor = None;
                    self.saving_edit = false;
                    QueueKeyOutcome::Stay
                }
                EditorOutcome::Save(action) => {
                    self.saving_edit = true;
                    self.notice = None;
                    QueueKeyOutcome::Action(Box::new(Action::Queue(action)))
                }
            };
        }

        self.notice = None;
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return QueueKeyOutcome::Stay;
        }

        let tasks = app.queue.tasks();
        let (start, end, total_pages) = self.clamp(tasks.len());
        let page_count = end.saturating_sub(start);
        let selected_index = (page_count > 0).then_some(start + self.selected);
        let selected_task = selected_index.and_then(|idx| tasks.get(idx)).cloned();

        match key.code {
            Esc | F(8) => QueueKeyOutcome::Close,
            Left | PageUp => {
                let prev = self.page;
                self.page = self.page.saturating_sub(1);
                if self.page != prev {
                    self.selected = 0;
                }
                self.clamp(tasks.len());
                QueueKeyOutcome::Stay
            }
            Right | PageDown => {
                let prev = self.page;
                self.page = (self.page + 1).min(total_pages - 1);
                if self.page != prev {
                    self.selected = 0;
                }
                self.clamp(tasks.len());
                QueueKeyOutcome::Stay
            }
            Up => {
                self.selected = self.selected.saturating_sub(1);
                QueueKeyOutcome::Stay
            }
            Down => {
                if page_count > 0 {
                    self.selected = (self.selected + 1).min(page_count - 1);
                }
                QueueKeyOutcome::Stay
            }
            Char('p' | 'P') => {
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::ToggleMode)))
            }
            Char('t' | 'T') => {
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::TakeOwnership)))
            }
            Char('R') => {
                if let Some(run) = app.queue_ownership.recovery_run() {
                    self.confirm_recover = Some(run.clone());
                } else {
                    self.notice = Some("No interrupted run needs recovery.".into());
                }
                QueueKeyOutcome::Stay
            }
            Char('S') if app.pending_run_completion.is_some() => {
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::RetryCompletion)))
            }
            Char('e' | 'E') => {
                if !app.queue_ownership.can_mutate() {
                    self.notice = Some("Queue is read-only. Press t to take ownership.".into());
                    return QueueKeyOutcome::Stay;
                }
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                if !task.status.is_editable() {
                    self.notice = Some(format!(
                        "Task #{} cannot be edited while {:?}.",
                        task.id, task.status
                    ));
                    return QueueKeyOutcome::Stay;
                }
                self.editor = Some(TaskEditor::from_task(&task, app.assignments.registry()));
                QueueKeyOutcome::Stay
            }
            F(7) => {
                let Some(task) = selected_task else {
                    self.notice = Some("Select a Queued or Needs attention task first.".into());
                    return QueueKeyOutcome::Stay;
                };
                if !task.status.is_editable() {
                    self.notice = Some(format!(
                        "Profiles lock once task #{} is {:?}.",
                        task.id, task.status
                    ));
                    return QueueKeyOutcome::Stay;
                }
                QueueKeyOutcome::OpenProfilePicker(task.id)
            }
            Char('K' | '[') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                if let Some(idx) = selected_index
                    && idx > 0
                    && task.status == TaskStatus::Queued
                    && tasks[idx - 1].status != TaskStatus::Running
                    && app.queue_ownership.can_mutate()
                {
                    self.focus_index(idx - 1, tasks.len());
                }
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::MoveUp(task.id))))
            }
            Char('J' | ']') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                if let Some(idx) = selected_index
                    && idx + 1 < tasks.len()
                    && task.status == TaskStatus::Queued
                    && tasks[idx + 1].status != TaskStatus::Running
                    && app.queue_ownership.can_mutate()
                {
                    self.focus_index(idx + 1, tasks.len());
                }
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::MoveDown(task.id))))
            }
            Char('r') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::Retry(task.id))))
            }
            Char('s') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::Skip(task.id))))
            }
            Char('S') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::Skip(task.id))))
            }
            Char('d' | 'D') => {
                let Some(task) = selected_task else {
                    return QueueKeyOutcome::Stay;
                };
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::Delete(task.id))))
            }
            Char('c' | 'C') => {
                QueueKeyOutcome::Action(Box::new(Action::Queue(QueueAction::ClearCompleted)))
            }
            _ => QueueKeyOutcome::Stay,
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, app: &App, area: Rect) {
        self.finish_edit_save(app);
        if let Some(editor) = &mut self.editor {
            editor.draw(frame, app.assignments.registry(), area);
            return;
        }
        if let Some(run) = &self.confirm_recover {
            draw_recover_dialog(frame, run, area);
            return;
        }

        let mode_label = match app.queue.mode() {
            QueueMode::Auto => "Auto",
            QueueMode::Paused => "Paused",
        };
        let owner_label = app.queue_ownership.label();
        let notice_rows = u16::from(self.notice.is_some() || app.queue_message.is_some());
        let detail_rows = u16::from(area.height >= 9);
        let footer_rows = if area.height >= 7 { 2 } else { 1 };
        let [header, body, detail, notice, footer] = Layout::vertical([
            Length(1),
            Min(1),
            Length(detail_rows),
            Length(notice_rows),
            Length(footer_rows),
        ])
        .areas(area);

        self.page_size = (body.height as usize).max(1);
        let tasks = app.queue.tasks();
        let (start, end, total_pages) = self.clamp(tasks.len());
        let page_num = self.page + 1;
        let notice_text = self.notice.as_deref().or(app.queue_message.as_deref());

        let header_line = Line::from(vec![
            " Queue ".black().on_cyan().bold(),
            format!(
                " [{mode_label} · {owner_label}] · {} tasks · Page {page_num}/{total_pages}",
                tasks.len()
            )
            .cyan(),
        ]);
        frame.render_widget(header_line, header);

        if tasks.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    Line::from(" No queued tasks. Submit in Direct Queue to add one.").dark_gray(),
                ),
                body,
            );
        } else {
            let mut rows = Vec::with_capacity(end - start);
            for (offset, task) in tasks[start..end].iter().enumerate() {
                let selected = offset == self.selected;
                let (icon, status_label, color) = status_badge(task.status);
                let marker = if selected { "▶" } else { " " };
                let text = format!(
                    "{marker} #{:<3} {icon} {:<9} {}",
                    task.id, status_label, task.title
                );
                let clipped = crate::ui::clip(&text, body.width);
                let line = if selected {
                    Line::from(clipped).black().on_cyan()
                } else {
                    Line::from(clipped).fg(color)
                };
                rows.push(line);
            }
            frame.render_widget(Paragraph::new(rows), body);
        }

        if detail_rows > 0
            && let Some(task) = tasks.get(start + self.selected)
        {
            let mut info = format!(
                " #{} · Coder: {} · Reviewer: {}",
                task.id, task.coder_profile, task.reviewer_profile
            );
            if let Some(note) = &task.note {
                info.push_str(&format!(" · Note: {note}"));
            }
            frame.render_widget(
                Line::from(crate::ui::clip(&info, detail.width)).dark_gray(),
                detail,
            );
        }

        if let Some(text) = notice_text {
            frame.render_widget(
                Line::from(crate::ui::clip(&format!(" ! {text}"), notice.width)).fg(WARN),
                notice,
            );
        }

        let mut controls = vec![Line::from(crate::ui::clip(
            " ↑↓ Select  ←→/PgUp/Dn Page  p Pause/Auto  e Edit  F7 Profiles",
            footer.width,
        ))];
        if footer_rows >= 2 {
            let second = if app.pending_run_completion.is_some() {
                " S Retry completion save  Esc/F8 Back"
            } else if app.queue_ownership.recovery_run().is_some() {
                " R Recover run  t Take ownership  r Retry  s Skip  d Delete  c Clear  Esc Back"
            } else if app.queue_ownership.is_read_only() {
                " t Take ownership  Esc/F8 Back"
            } else {
                " K/J Reorder  r Retry  s Skip  d Delete  c Clear completed  Esc/F8 Back"
            };
            controls.push(Line::from(crate::ui::clip(second, footer.width)));
        }
        frame.render_widget(Paragraph::new(controls).dark_gray(), footer);
    }
}

pub fn status_badge(status: TaskStatus) -> (&'static str, &'static str, Color) {
    match status {
        TaskStatus::Queued => ("○", "Queued", Color::Reset),
        TaskStatus::Running => ("▶", "Running", ACCENT),
        TaskStatus::Passed => ("✓", "Passed", Color::Green),
        TaskStatus::NeedsAttention => ("!", "Attention", WARN),
        TaskStatus::Skipped => ("–", "Skipped", MUTED),
    }
}

fn draw_recover_dialog(frame: &mut Frame, run: &ActiveRun, area: Rect) {
    let block = Block::bordered()
        .title(" Recover interrupted run ")
        .border_style(WARN);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines = vec![
        Line::from(format!(
            "Task #{} (run {}) is still marked Running.",
            run.task_id, run.run_id
        )),
        Line::from("Confirm the worker and any child processes stopped."),
        Line::default(),
        Line::from("Y Confirm stopped and recover   Esc Cancel")
            .fg(WARN)
            .bold(),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorField {
    Title,
    Goal,
    Criteria,
    CoderProfile,
    ReviewerProfile,
}

impl EditorField {
    const ALL: [Self; 5] = [
        Self::Title,
        Self::Goal,
        Self::Criteria,
        Self::CoderProfile,
        Self::ReviewerProfile,
    ];

    fn step(self, back: bool) -> Self {
        let index = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        let next = if back {
            (index + Self::ALL.len() - 1) % Self::ALL.len()
        } else {
            (index + 1) % Self::ALL.len()
        };
        Self::ALL[next]
    }
}

enum EditorOutcome {
    Stay,
    Close,
    Save(QueueAction),
}

struct TaskEditor {
    task_id: TaskId,
    field: EditorField,
    title: Input,
    goal: Input,
    criteria: Input,
    coder_profile: String,
    reviewer_profile: String,
    original: (String, String, String, String, String),
    confirm_discard: bool,
    error: Option<String>,
}

impl TaskEditor {
    fn from_task(task: &QueuedTask, _registry: &Registry) -> Self {
        let mut title = Input::default();
        title.insert(&task.title);
        let mut goal = Input::default();
        goal.insert(&task.goal);
        let criteria_text = task.acceptance_criteria.join("\n");
        let mut criteria = Input::default();
        criteria.insert(&criteria_text);
        let original = (
            task.title.clone(),
            task.goal.clone(),
            criteria_text,
            task.coder_profile.clone(),
            task.reviewer_profile.clone(),
        );
        Self {
            task_id: task.id,
            field: EditorField::Title,
            title,
            goal,
            criteria,
            coder_profile: task.coder_profile.clone(),
            reviewer_profile: task.reviewer_profile.clone(),
            original,
            confirm_discard: false,
            error: None,
        }
    }

    fn dirty(&self) -> bool {
        (
            self.title.text(),
            self.goal.text(),
            self.criteria.text(),
            self.coder_profile.as_str(),
            self.reviewer_profile.as_str(),
        ) != (
            self.original.0.as_str(),
            self.original.1.as_str(),
            self.original.2.as_str(),
            self.original.3.as_str(),
            self.original.4.as_str(),
        )
    }

    fn paste(&mut self, text: String) {
        if self.confirm_discard {
            return;
        }
        self.error = None;
        let single_line = self.field == EditorField::Title;
        let clean = sanitize_paste(&text, single_line);
        match self.field {
            EditorField::Title => self.title.update(Edit::Paste(clean)),
            EditorField::Goal => self.goal.update(Edit::Paste(clean)),
            EditorField::Criteria => self.criteria.update(Edit::Paste(clean)),
            EditorField::CoderProfile | EditorField::ReviewerProfile => {}
        }
    }

    fn key(&mut self, key: KeyEvent, registry: &Registry) -> EditorOutcome {
        use KeyCode::*;
        if self.confirm_discard {
            return match key.code {
                Char('y' | 'Y') => EditorOutcome::Close,
                Esc | Char('n' | 'N') => {
                    self.confirm_discard = false;
                    EditorOutcome::Stay
                }
                _ => EditorOutcome::Stay,
            };
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, Char('s' | 'S')) {
            return self.try_save(registry);
        }

        self.error = None;
        match key.code {
            Esc => {
                if self.dirty() {
                    self.confirm_discard = true;
                    EditorOutcome::Stay
                } else {
                    EditorOutcome::Close
                }
            }
            Tab => {
                self.field = self.field.step(false);
                EditorOutcome::Stay
            }
            BackTab => {
                self.field = self.field.step(true);
                EditorOutcome::Stay
            }
            Left | Right
                if matches!(
                    self.field,
                    EditorField::CoderProfile | EditorField::ReviewerProfile
                ) =>
            {
                let ids: Vec<&str> = registry.profiles().map(|p| p.id.as_str()).collect();
                if !ids.is_empty() {
                    let current = if self.field == EditorField::CoderProfile {
                        &mut self.coder_profile
                    } else {
                        &mut self.reviewer_profile
                    };
                    let idx = ids.iter().position(|&id| id == current.as_str());
                    let next = match (idx, key.code == Right) {
                        (Some(i), true) => (i + 1) % ids.len(),
                        (Some(i), false) => (i + ids.len() - 1) % ids.len(),
                        (None, _) => 0,
                    };
                    *current = ids[next].to_owned();
                }
                EditorOutcome::Stay
            }
            Enter if matches!(self.field, EditorField::Goal | EditorField::Criteria) => {
                self.active_input_mut().update(Edit::Insert('\n'));
                EditorOutcome::Stay
            }
            Backspace
                if matches!(
                    self.field,
                    EditorField::Title | EditorField::Goal | EditorField::Criteria
                ) =>
            {
                self.active_input_mut().update(Edit::Backspace);
                EditorOutcome::Stay
            }
            Left | Right | Home | End | Delete
                if matches!(
                    self.field,
                    EditorField::Title | EditorField::Goal | EditorField::Criteria
                ) =>
            {
                self.active_input_mut().update(Edit::Navigate(key.code));
                EditorOutcome::Stay
            }
            Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && matches!(
                        self.field,
                        EditorField::Title | EditorField::Goal | EditorField::Criteria
                    ) =>
            {
                self.active_input_mut().update(Edit::Insert(c));
                EditorOutcome::Stay
            }
            _ => EditorOutcome::Stay,
        }
    }

    fn active_input_mut(&mut self) -> &mut Input {
        match self.field {
            EditorField::Title => &mut self.title,
            EditorField::Goal => &mut self.goal,
            EditorField::Criteria => &mut self.criteria,
            EditorField::CoderProfile | EditorField::ReviewerProfile => unreachable!(),
        }
    }

    fn try_save(&mut self, registry: &Registry) -> EditorOutcome {
        let title = self.title.text().trim().to_owned();
        if title.is_empty() {
            self.error = Some("Title must not be empty.".into());
            return EditorOutcome::Stay;
        }
        let goal = self.goal.text().trim().to_owned();
        if goal.is_empty() {
            self.error = Some("Goal must not be empty.".into());
            return EditorOutcome::Stay;
        }
        if registry.get(&self.coder_profile).is_none() {
            self.error = Some(format!(
                "Select a valid Coder profile ({:?} missing).",
                self.coder_profile
            ));
            return EditorOutcome::Stay;
        }
        if registry.get(&self.reviewer_profile).is_none() {
            self.error = Some(format!(
                "Select a valid Reviewer profile ({:?} missing).",
                self.reviewer_profile
            ));
            return EditorOutcome::Stay;
        }
        let criteria = self
            .criteria
            .text()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        EditorOutcome::Save(QueueAction::EditTask {
            id: self.task_id,
            spec: TaskSpec::new(title, goal, criteria),
            coder_profile: self.coder_profile.clone(),
            reviewer_profile: self.reviewer_profile.clone(),
        })
    }

    fn draw(&self, frame: &mut Frame, registry: &Registry, area: Rect) {
        if self.confirm_discard {
            let block = Block::bordered()
                .title(format!(" Discard edits to task #{}? ", self.task_id))
                .border_style(WARN);
            let inner = block.inner(area);
            frame.render_widget(block, area);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from("Unsaved changes will be lost."),
                    Line::from("Y Discard   Esc Keep editing").fg(WARN).bold(),
                ]),
                inner,
            );
            return;
        }

        let error_rows = u16::from(self.error.is_some());
        let [header, body, err_area, footer] =
            Layout::vertical([Length(1), Min(1), Length(error_rows), Length(1)]).areas(area);
        frame.render_widget(
            Line::from(format!(" Edit Task #{} ", self.task_id))
                .black()
                .on_cyan()
                .bold(),
            header,
        );

        let profile_label = |id: &str| match registry.get(id) {
            Some(profile) => format!("{} ({})", profile.local.name, profile.id),
            None => format!("[missing] {id}"),
        };

        let mut lines = Vec::new();
        let field_line = |active: bool, label: &str, value: &str| {
            let prefix = if active { "▶ " } else { "  " };
            let span = format!("{prefix}{label}: {value}");
            if active {
                Line::from(crate::ui::clip(&span, body.width))
                    .fg(ACCENT)
                    .bold()
            } else {
                Line::from(crate::ui::clip(&span, body.width))
            }
        };
        lines.push(field_line(
            self.field == EditorField::Title,
            "Title",
            self.title.text(),
        ));
        lines.push(field_line(
            self.field == EditorField::Goal,
            "Goal",
            &self.goal.text().replace('\n', " ↵ "),
        ));
        lines.push(field_line(
            self.field == EditorField::Criteria,
            "Criteria (1/line)",
            &self.criteria.text().replace('\n', " · "),
        ));
        lines.push(field_line(
            self.field == EditorField::CoderProfile,
            "Coder [←→]",
            &profile_label(&self.coder_profile),
        ));
        lines.push(field_line(
            self.field == EditorField::ReviewerProfile,
            "Reviewer [←→]",
            &profile_label(&self.reviewer_profile),
        ));

        let active_idx = EditorField::ALL
            .iter()
            .position(|&f| f == self.field)
            .unwrap_or(0);
        let height = body.height as usize;
        let skip = (active_idx + 1).saturating_sub(height);
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(skip)
                    .take(height)
                    .collect::<Vec<_>>(),
            ),
            body,
        );

        if let Some(error) = &self.error {
            frame.render_widget(
                Line::from(crate::ui::clip(&format!(" ! {error}"), err_area.width)).fg(WARN),
                err_area,
            );
        }
        frame.render_widget(
            Line::from(crate::ui::clip(
                " Tab Field  ←→ Profile  Ctrl+S Save  Esc Cancel",
                footer.width,
            ))
            .dark_gray(),
            footer,
        );
    }
}

fn sanitize_paste(text: &str, single_line: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("    "),
            '\n' if single_line => out.push(' '),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
#[path = "tests/queue_integration_tests.rs"]
mod tests;
