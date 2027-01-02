use crate::{
    app::{Action, App, CancelTarget, PromptMode},
    event::AgentRole,
    input::{Edit, terminal_text},
    keybindings,
    queue_ui::{QueueKeyOutcome, QueueView},
    session::AgentState,
    workspace::Workspace,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{layout::Size, text::Line};

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
pub enum Focus {
    #[default]
    Prompt,
    Planner,
    Queue,
    Log(AgentRole),
}

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
pub enum Mode {
    #[default]
    Dashboard,
    Expanded,
    Tree,
    Details,
    Help,
    Queue,
    Planner,
}

#[derive(Default)]
pub struct Scroll {
    pub top: Option<usize>,
    pub max: usize,
    pub page: usize,
}

impl Scroll {
    pub fn key(&mut self, key: KeyCode) {
        use KeyCode::*;
        let current = self.top.unwrap_or(self.max).min(self.max);
        let next = match key {
            Up => current.saturating_sub(1),
            Down => current + 1,
            PageUp => current.saturating_sub(self.page),
            PageDown => current + self.page,
            Home => 0,
            End => self.max,
            _ => return,
        };
        self.top = (next < self.max).then_some(next);
    }
}

#[derive(Default)]
pub struct LogView {
    pub open: bool,
    pub scroll: Scroll,
    pub width: u16,
    pub raw: bool,
    pub first: usize,
    pub starts: Vec<usize>,
    anchor: Option<(usize, usize)>,
    pub rows: Vec<Line<'static>>,
}

impl LogView {
    fn key(&mut self, key: KeyCode) {
        self.scroll.key(key);
        self.anchor = self.scroll.top.and_then(|top| self.position(top));
    }

    fn position(&self, top: usize) -> Option<(usize, usize)> {
        let index = self
            .starts
            .partition_point(|&start| start <= top)
            .checked_sub(1)?;
        Some((self.first + index, top - self.starts[index]))
    }

    pub fn reset(&mut self) {
        *self = Self {
            open: self.open,
            ..Self::default()
        };
    }

    pub fn restore(&mut self) {
        let Some((entry, offset)) = self.anchor else {
            return;
        };
        self.scroll.top = Some(match entry.checked_sub(self.first) {
            Some(i) if i < self.starts.len() => {
                let end = self.starts.get(i + 1).copied().unwrap_or(self.rows.len());
                (self.starts[i] + offset).min(end - 1)
            }
            _ => 0,
        });
    }
}

#[derive(Default)]
pub struct View {
    pub resize_warning: bool,
    pub focus: Focus,
    pub mode: Mode,
    pub picker: Option<crate::picker::Picker>,
    pub queue: QueueView,
    pub raw: bool,
    pub coder: LogView,
    pub reviewer: LogView,
    pub planner: LogView,
    pub details: Scroll,
    pub workspace: Workspace,
}

impl View {
    pub fn role(&self, app: &App) -> AgentRole {
        match self.focus {
            Focus::Log(role) => role,
            Focus::Prompt | Focus::Planner | Focus::Queue if app.reviewer.is_running() => {
                AgentRole::Reviewer
            }
            Focus::Prompt | Focus::Planner | Focus::Queue if app.coder.is_running() => {
                AgentRole::Coder
            }
            Focus::Prompt | Focus::Planner | Focus::Queue
                if app.reviewer.state != AgentState::Idle
                    && app.coder.state != AgentState::Failed =>
            {
                AgentRole::Reviewer
            }
            _ => AgentRole::Coder,
        }
    }

    /// The input that receives text, recall and Enter. The full-size chat always uses the Planner's.
    pub fn input_mode(&self, app: &App) -> PromptMode {
        if self.mode == Mode::Planner {
            PromptMode::Planner
        } else {
            app.prompt_mode
        }
    }

    pub fn cancel_target(&self) -> CancelTarget {
        let planning = match self.mode {
            Mode::Planner => true,
            Mode::Dashboard => matches!(self.focus, Focus::Prompt | Focus::Planner),
            _ => false,
        };
        if planning && self.picker.is_none() && !self.resize_warning {
            CancelTarget::Planner
        } else {
            CancelTarget::Worker
        }
    }

    pub fn log(&self, role: AgentRole) -> &LogView {
        match role {
            AgentRole::Coder => &self.coder,
            AgentRole::Reviewer => &self.reviewer,
        }
    }

    pub fn log_mut(&mut self, role: AgentRole) -> &mut LogView {
        match role {
            AgentRole::Coder => &mut self.coder,
            AgentRole::Reviewer => &mut self.reviewer,
        }
    }

    pub fn fits(width: u16, height: u16) -> bool {
        width >= 28 && height >= 10
    }

    pub fn event(&mut self, event: Event, app: &App, size: Size) -> Option<Action> {
        if app.skills.open() {
            if (self.resize_warning || !Self::fits(size.width, size.height))
                && !matches!(event, Event::Key(k) if k.code == KeyCode::Esc || (k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL)))
            {
                return None;
            }
            return crate::skills::screen::input(&app.skills, event).map(Action::Skills);
        }
        if let Some(picker) = &mut self.picker {
            let fits = !self.resize_warning && Self::fits(size.width, size.height);
            return match event {
                Event::Paste(text) if fits => {
                    picker.paste(text, app);
                    None
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && (fits
                            || (!picker.editor_open()
                                && matches!(key.code, KeyCode::Esc | KeyCode::F(7)))
                            || (key.code == KeyCode::Char('c')
                                && key.modifiers.contains(KeyModifiers::CONTROL))) =>
                {
                    self.key(key, app)
                }
                _ => None,
            };
        }
        if self.mode == Mode::Queue {
            let fits = !self.resize_warning && Self::fits(size.width, size.height);
            return match event {
                Event::Paste(text) if fits && self.queue.editor_open() => {
                    self.queue.paste(text, app);
                    None
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && (fits
                            || (!self.queue.modal_open()
                                && matches!(key.code, KeyCode::Esc | KeyCode::F(8)))
                            || (key.code == KeyCode::Char('c')
                                && key.modifiers.contains(KeyModifiers::CONTROL))) =>
                {
                    self.key(key, app)
                }
                _ => None,
            };
        }
        // A resize can occur between drawing the frame and reading the key.
        if self.resize_warning || !Self::fits(size.width, size.height) {
            return match event {
                Event::Key(key) => keybindings::action(key)
                    .filter(|action| matches!(action, Action::Quit | Action::CancelOrQuit(_))),
                _ => None,
            };
        }
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.key(key, app),
            Event::Paste(text)
                if self.mode == Mode::Planner
                    || (self.mode == Mode::Dashboard && self.focus == Focus::Prompt) =>
            {
                Some(edit_action(
                    self.input_mode(app),
                    Edit::Paste(terminal_text(&text)),
                ))
            }
            _ => None,
        }
    }

    pub fn key(&mut self, key: KeyEvent, app: &App) -> Option<Action> {
        use AgentRole::*;
        use Focus::*;
        use KeyCode::*;
        use Mode::*;
        let code = key.code;
        if key.modifiers.contains(KeyModifiers::CONTROL) && code == Char('c') {
            return Some(Action::CancelOrQuit(self.cancel_target()));
        }
        if let Some(picker) = &mut self.picker {
            if matches!(code, Esc | F(7)) {
                if picker.close(key, app) {
                    self.picker = None;
                }
                return None;
            }
            return picker.key(key, app);
        }
        if self.mode == Mode::Queue {
            return match self.queue.key(key, app) {
                QueueKeyOutcome::Stay => None,
                QueueKeyOutcome::Close => {
                    self.mode = Dashboard;
                    None
                }
                QueueKeyOutcome::OpenProfilePicker(task_id) => {
                    self.picker = Some(crate::picker::Picker::for_task(task_id, Coder, app));
                    None
                }
                QueueKeyOutcome::Action(action) => Some(*action),
            };
        }
        if code == F(7) {
            let planning = self.mode == Mode::Planner
                || (self.mode == Dashboard && self.focus == Focus::Planner);
            self.picker = Some(if planning && app.planner.draft.is_some() {
                crate::picker::Picker::for_draft(app)
            } else {
                crate::picker::Picker::new(self.role(app), app)
            });
            return None;
        }
        if code == F(8) {
            self.mode = Mode::Queue;
            return None;
        }
        if code == Esc {
            if self.mode != Dashboard {
                self.mode = Dashboard;
            } else if self.focus != Prompt {
                self.focus = Prompt;
            } else {
                return Some(Action::Quit);
            }
            return None;
        }
        let typing = self.mode == Mode::Planner || (self.mode == Dashboard && self.focus == Prompt);
        if code == F(1) || (code == Char('?') && !typing) {
            self.mode = if self.mode == Help { Dashboard } else { Help };
            self.details.top = Some(0);
            return None;
        }
        if self.mode == Help {
            self.details.key(code);
            return None;
        }
        let planning = typing || (self.mode == Dashboard && self.focus == Focus::Planner);
        if planning && key.modifiers.contains(KeyModifiers::CONTROL) {
            match code {
                Char('n' | 'N') => return Some(Action::NewIdea),
                Char('e' | 'E') => return Some(Action::EnqueueDraft),
                _ => {}
            }
        }
        if self.mode == Mode::Planner && !matches!(code, F(_)) {
            return match code {
                PageUp | PageDown => {
                    self.planner.key(code);
                    None
                }
                Enter => {
                    if !app.planner.is_running() {
                        self.planner.key(End);
                    }
                    Some(Action::PlannerSubmitted)
                }
                _ => prompt_edit(key, PromptMode::Planner),
            };
        }
        let role = self.role(app);
        match code {
            Char('t' | 'T')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && self.mode == Dashboard
                    && self.focus == Prompt =>
            {
                return Some(Action::TogglePromptMode);
            }
            F(2) if !app.busy() => return keybindings::action(key),
            F(3) if app.can_revise() => return keybindings::action(key),
            F(6) => {
                self.mode = if self.mode == Details {
                    Dashboard
                } else {
                    Details
                };
                self.details.top = Some(0);
            }
            F(4) => {
                if self.mode == Details {
                    self.mode = Expanded;
                    self.focus = Log(Reviewer);
                    self.raw = true;
                } else {
                    self.raw = !self.raw;
                }
                self.coder.key(End);
                self.reviewer.key(End);
            }
            _ if self.mode == Details => self.details.key(code),
            F(5) => {
                self.mode = if self.mode == Tree { Dashboard } else { Tree };
                self.focus = Log(role);
            }
            Tab | BackTab if self.mode == Dashboard => {
                self.focus = match (self.focus, code == BackTab) {
                    (Prompt, false) | (Focus::Queue, true) => Focus::Planner,
                    (Focus::Planner, false) | (Log(Coder), true) => Focus::Queue,
                    (Focus::Queue, false) | (Log(Reviewer), true) => Log(Coder),
                    (Log(Coder), false) | (Prompt, true) => Log(Reviewer),
                    _ => Prompt,
                };
            }
            Tab | BackTab | Up | Down if self.mode == Tree || matches!(code, Tab | BackTab) => {
                self.focus = Log(if role == Coder { Reviewer } else { Coder });
            }
            Enter if self.mode == Dashboard && self.focus == Focus::Queue => {
                self.mode = Mode::Queue;
            }
            Enter if self.mode == Dashboard && self.focus == Focus::Planner => {
                self.mode = Mode::Planner;
            }
            Up | Down | PageUp | PageDown | Home | End
                if self.mode == Dashboard && self.focus == Focus::Planner =>
            {
                self.planner.key(code);
            }
            Char(' ') | Left | Right if self.mode == Dashboard && matches!(self.focus, Log(_)) => {
                let log = self.log_mut(role);
                log.open = match code {
                    Left => false,
                    Right => true,
                    _ => !log.open,
                };
            }
            Enter if matches!(self.focus, Log(_)) => {
                self.mode = if self.mode == Expanded {
                    Dashboard
                } else {
                    Expanded
                };
            }
            Up | Down | PageUp | PageDown | Home | End if matches!(self.focus, Log(_)) => {
                if self.mode != Dashboard || self.log(role).open {
                    self.log_mut(role).key(code);
                }
            }
            _ if self.focus != Prompt => {}
            Enter => {
                if app.input_for(app.prompt_mode).text().trim().is_empty() {
                    return None;
                }
                if app.prompt_mode == PromptMode::Planner {
                    if !app.planner.is_running() {
                        self.planner.key(End);
                    }
                } else if !app.busy() {
                    self.coder.key(End);
                    self.reviewer.key(End);
                }
                return keybindings::action(key);
            }
            _ => return prompt_edit(key, app.prompt_mode),
        }
        None
    }
}

fn edit_action(mode: PromptMode, edit: Edit) -> Action {
    match mode {
        PromptMode::DirectQueue => Action::Edit(edit),
        PromptMode::Planner => Action::PlannerEdit(edit),
    }
}

fn prompt_edit(key: KeyEvent, mode: PromptMode) -> Option<Action> {
    use KeyCode::*;
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    let edit = match key.code {
        Left | Right | Up | Down | Home | End | Delete => Edit::Navigate(key.code),
        Char(c) => Edit::Insert(c),
        Backspace => Edit::Backspace,
        _ => return None,
    };
    Some(edit_action(mode, edit))
}
