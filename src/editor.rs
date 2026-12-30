use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Stylize,
    text::Line,
    widgets::Paragraph,
};
use seigyo::profiles::{Definition, PreparedSave, Profile, Registry, valid_skill_reference};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    input::{Input, terminal_text},
    view::Scroll,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Field {
    #[default]
    Name,
    Id,
    Parent,
    Skills,
    Instructions,
}

const FIELDS: [Field; 5] = [
    Field::Name,
    Field::Id,
    Field::Parent,
    Field::Skills,
    Field::Instructions,
];

enum Dialog {
    Form,
    Confirm(Box<PreparedSave>),
    Discard,
    Error(String, Scroll),
}

pub struct Editor {
    editing: bool,
    manual_id: bool,
    name: Input,
    slug: Input,
    parent: Option<String>,
    skills: Vec<String>,
    skill: usize,
    new_skill: Option<Input>,
    instructions: Input,
    original: (String, Definition),
    field: Field,
    dialog: Dialog,
    instruction_top: usize,
}

pub enum Outcome {
    Stay,
    Close,
    Save(Box<PreparedSave>),
}

impl Editor {
    pub fn new(parent: Option<&Profile>, edit: bool) -> Self {
        let initial = if edit {
            parent.expect("editable profile").local.clone()
        } else {
            Definition {
                name: String::new(),
                extends: parent.map(|profile| profile.id.clone()),
                skills: Vec::new(),
                instructions: String::new(),
            }
        };
        let slug = if edit {
            parent.expect("editable profile").id["user.".len()..].to_owned()
        } else {
            String::new()
        };
        Self {
            editing: edit,
            manual_id: edit,
            name: input(&initial.name),
            slug: input(&slug),
            parent: initial.extends.clone(),
            skills: initial.skills.clone(),
            skill: 0,
            new_skill: None,
            instructions: input(&initial.instructions),
            original: (slug, initial),
            field: Field::default(),
            dialog: Dialog::Form,
            instruction_top: 0,
        }
    }

    fn definition(&self) -> Definition {
        Definition {
            name: self.name.text.clone(),
            extends: self.parent.clone(),
            skills: self.skills.clone(),
            instructions: self.instructions.text.clone(),
        }
    }

    pub fn show_error(&mut self, message: String) {
        self.dialog = Dialog::Error(
            message,
            Scroll {
                top: Some(0),
                ..Default::default()
            },
        );
    }

    pub fn key(&mut self, key: KeyEvent, registry: &Registry) -> Outcome {
        use KeyCode::*;
        let code = key.code;
        let save = key.modifiers.contains(KeyModifiers::CONTROL) && matches!(code, Char('s' | 'S'));
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && !save
        {
            return Outcome::Stay;
        }
        match &mut self.dialog {
            Dialog::Confirm(_) => {
                match code {
                    Char('y' | 'Y') => {
                        let Dialog::Confirm(save) =
                            std::mem::replace(&mut self.dialog, Dialog::Form)
                        else {
                            unreachable!()
                        };
                        return Outcome::Save(save);
                    }
                    Char('x' | 'X') => {
                        self.editing = false;
                        self.manual_id = false;
                        self.name.edit(End);
                        self.name.insert(" variant");
                        self.slug = input(&auto_slug(self.name.text()));
                        self.field = Field::Name;
                    }
                    Esc | F(7) => {}
                    _ => return Outcome::Stay,
                }
                self.dialog = Dialog::Form;
                return Outcome::Stay;
            }
            Dialog::Discard => {
                match code {
                    Char('y' | 'Y') => return Outcome::Close,
                    Esc | F(7) => self.dialog = Dialog::Form,
                    _ => {}
                }
                return Outcome::Stay;
            }
            Dialog::Error(_, scroll) => {
                match code {
                    Esc | F(7) | Enter => self.dialog = Dialog::Form,
                    _ => scroll.key(code),
                }
                return Outcome::Stay;
            }
            Dialog::Form => {}
        }
        if matches!(code, Esc | F(7)) {
            if code == Esc && self.new_skill.take().is_some() {
                return Outcome::Stay;
            }
            if self
                .new_skill
                .as_ref()
                .is_some_and(|input| !input.text.is_empty())
                || self.slug.text != self.original.0
                || self.definition() != self.original.1
            {
                self.dialog = Dialog::Discard;
                return Outcome::Stay;
            }
            return Outcome::Close;
        }
        if save {
            if self.new_skill.is_some() && !self.add_skill(registry) {
                return Outcome::Stay;
            }
            match registry.prepare_save(
                &format!("user.{}", self.slug.text),
                self.definition(),
                self.editing,
            ) {
                Ok(save) if self.editing => self.dialog = Dialog::Confirm(Box::new(save)),
                Ok(save) => return Outcome::Save(Box::new(save)),
                Err(error) => self.show_error(error),
            }
            return Outcome::Stay;
        }
        match code {
            Tab | BackTab => {
                if self.new_skill.is_some() && !self.add_skill(registry) {
                    return Outcome::Stay;
                }
                let field = self.field as usize;
                self.field = FIELDS[(field
                    + if code == BackTab || key.modifiers.contains(KeyModifiers::SHIFT) {
                        4
                    } else {
                        1
                    })
                    % FIELDS.len()];
            }
            _ if self.field == Field::Parent => self.parent_key(code, registry),
            _ if self.field == Field::Skills => self.skill_key(code, registry),
            _ if self.field == Field::Instructions => self.instruction_key(code),
            _ if self.field == Field::Name => {
                self.name.edit(code);
                self.update_slug();
            }
            _ if !self.editing => {
                let prior = self.slug.text.clone();
                self.slug.edit(code);
                self.manual_id |= prior != self.slug.text;
            }
            _ => {}
        }
        Outcome::Stay
    }

    fn update_slug(&mut self) {
        if !self.manual_id {
            self.slug = input(&auto_slug(self.name.text()));
        }
    }

    fn parent_key(&mut self, code: KeyCode, registry: &Registry) {
        if !matches!(code, KeyCode::Left | KeyCode::Right) {
            return;
        }
        let own_id = format!("user.{}", self.slug.text);
        let options: Vec<_> = std::iter::once(None)
            .chain(
                registry
                    .profiles()
                    .filter(|p| p.id != own_id)
                    .map(|p| Some(p.id.as_str())),
            )
            .collect();
        let current = options
            .iter()
            .position(|id| *id == self.parent.as_deref())
            .unwrap_or(0);
        let step = if code == KeyCode::Right {
            1
        } else {
            options.len() - 1
        };
        self.parent = options[(current + step) % options.len()].map(str::to_owned);
    }

    fn inherited<'a>(&self, registry: &'a Registry) -> &'a [String] {
        self.parent
            .as_deref()
            .and_then(|id| registry.get(id))
            .map_or(&[], |profile| &profile.skills)
    }

    fn add_skill(&mut self, registry: &Registry) -> bool {
        let name = self.new_skill.as_ref().expect("skill input").text.trim();
        if !valid_skill_reference(name) {
            self.show_error("Enter a valid skill name, such as asd-ste100.".into());
            return false;
        }
        if self
            .skills
            .iter()
            .chain(self.inherited(registry))
            .any(|skill| skill == name)
        {
            self.show_error(format!("Skill {name} is already listed."));
            return false;
        }
        self.skills.push(name.to_owned());
        self.skill = self.skills.len() - 1;
        self.new_skill = None;
        true
    }

    fn skill_key(&mut self, code: KeyCode, registry: &Registry) {
        use KeyCode::*;
        if let Some(input) = &mut self.new_skill {
            if code == Enter {
                self.add_skill(registry);
            } else {
                input.edit(code);
            }
            return;
        }
        let total = self.skills.len() + self.inherited(registry).len();
        match code {
            Char('a' | 'A') | Enter => self.new_skill = Some(Input::default()),
            Up => self.skill = self.skill.saturating_sub(1),
            Down => self.skill = (self.skill + 1).min(total.saturating_sub(1)),
            Delete | Backspace if self.skill < self.skills.len() => {
                self.skills.remove(self.skill);
                self.skill = self.skill.min(total.saturating_sub(2));
            }
            _ => {}
        }
    }

    fn instruction_key(&mut self, code: KeyCode) {
        use KeyCode::*;
        let text = &mut self.instructions;
        let (row, column) = line_position(text);
        match code {
            Enter => text.insert("\n"),
            Home | End => {
                let before = &text.text[..text.cursor];
                let after = &text.text[text.cursor..];
                text.cursor = if code == Home {
                    before.rfind('\n').map_or(0, |start| start + 1)
                } else {
                    text.cursor + after.find('\n').unwrap_or(after.len())
                };
            }
            Up | Down | PageUp | PageDown => {
                let lines: Vec<_> = text.text.split('\n').collect();
                let next = match code {
                    Up => row.saturating_sub(1),
                    PageUp => row.saturating_sub(5),
                    PageDown => (row + 5).min(lines.len() - 1),
                    _ => (row + 1).min(lines.len() - 1),
                };
                let start: usize = lines[..next].iter().map(|line| line.len() + 1).sum();
                text.cursor = start
                    + lines[next]
                        .grapheme_indices(true)
                        .nth(column)
                        .map_or(lines[next].len(), |(index, _)| index);
            }
            _ => text.edit(code),
        }
    }

    pub fn paste(&mut self, text: String) {
        if !matches!(self.dialog, Dialog::Form) {
            return;
        }
        let text = terminal_text(&text);
        if self.field == Field::Instructions {
            self.instructions.insert(&text);
            return;
        }
        let single = text.replace('\n', " ");
        match self.field {
            Field::Name => {
                self.name.insert(&single);
                self.update_slug();
            }
            Field::Id if !self.editing => {
                let slug = if self.slug.text.is_empty() {
                    single.strip_prefix("user.").unwrap_or(&single)
                } else {
                    &single
                };
                self.slug.insert(slug);
                self.manual_id = true;
            }
            Field::Skills => {
                self.new_skill
                    .get_or_insert_with(Input::default)
                    .insert(&single);
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, registry: &Registry) {
        let area = frame.area();
        match &mut self.dialog {
            Dialog::Confirm(_) => {
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::from(" Save shared profile").cyan().bold(),
                        Line::raw(""),
                        Line::raw("Changes apply to all"),
                        Line::raw("projects using this profile."),
                        Line::raw(""),
                        Line::raw("Y Save   X Save as variant"),
                        Line::raw("Esc Cancel"),
                    ]),
                    area,
                );
                return;
            }
            Dialog::Discard => {
                frame.render_widget(
                    Paragraph::new("Discard unsaved changes?\n\nY Discard   Esc Keep editing"),
                    area,
                );
                return;
            }
            Dialog::Error(message, scroll) => {
                let [top, body, bottom] =
                    Layout::vertical([Length(1), Min(1), Length(1)]).areas(area);
                frame.render_widget(Paragraph::new(" Profile save or input error").yellow(), top);
                let rows = crate::ui::wrap(&terminal_text(message), body.width, usize::MAX).0;
                scroll.page = body.height as usize;
                scroll.max = rows.len().saturating_sub(scroll.page);
                let start = scroll.top.unwrap_or(scroll.max).min(scroll.max);
                frame.render_widget(
                    Paragraph::new(
                        rows.into_iter()
                            .skip(start)
                            .take(scroll.page)
                            .map(Line::raw)
                            .collect::<Vec<_>>(),
                    ),
                    body,
                );
                frame.render_widget(Paragraph::new("↑↓ Scroll   Esc Edit"), bottom);
                return;
            }
            Dialog::Form => {}
        }
        let [title, name, id, parent, skills, instructions, body, footer] = Layout::vertical([
            Length(1),
            Length(1),
            Length(1),
            Length(1),
            Length(1),
            Length(1),
            Min(2),
            Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(if self.editing {
                " Edit profile"
            } else {
                " New profile"
            })
            .cyan()
            .bold(),
            title,
        );
        text_field(frame, name, "Name ", &self.name, self.field == Field::Name);
        if self.editing {
            label(
                frame,
                id,
                format!("ID (locked) user.{}", self.slug.text),
                self.field == Field::Id,
            );
        } else {
            text_field(frame, id, "ID user.", &self.slug, self.field == Field::Id);
        }
        label(
            frame,
            parent,
            format!("Extends {}", self.parent.as_deref().unwrap_or("None")),
            self.field == Field::Parent,
        );
        let inherited = self.inherited(registry);
        label(
            frame,
            skills,
            format!(
                "Skills {} local · {} inherited",
                self.skills.len(),
                inherited.len()
            ),
            self.field == Field::Skills,
        );
        label(
            frame,
            instructions,
            "Instructions",
            self.field == Field::Instructions,
        );
        let hint = match self.field {
            Field::Parent => "← → Choose parent",
            Field::Skills if self.new_skill.is_some() => "Enter Add · Esc Cancel",
            Field::Skills => "↑↓ Select · A Add · Del",
            Field::Instructions => "Enter New line · ↑↓ Move",
            _ => "Tab / Shift+Tab Move",
        };
        frame.render_widget(
            Paragraph::new(format!("{hint}\nCtrl+S Save   Esc Back")).dark_gray(),
            footer,
        );
        if self.field == Field::Skills {
            self.draw_skills(frame, body, inherited);
        } else {
            self.draw_instructions(frame, body);
        }
    }

    fn draw_skills(&self, frame: &mut Frame, area: Rect, inherited: &[String]) {
        let list_height = if self.new_skill.is_some() {
            area.height - 1
        } else {
            area.height
        };
        let total = self.skills.len() + inherited.len();
        let selected = self.skill.min(total.saturating_sub(1));
        let start = (selected + 1).saturating_sub(list_height as usize);
        let rows = self
            .skills
            .iter()
            .map(|name| ("Local", name))
            .chain(inherited.iter().map(|name| ("Inherited", name)))
            .enumerate()
            .skip(start)
            .take(list_height as usize)
            .map(|(i, (source, name))| {
                let line = Line::raw(format!("{source}: {name}"));
                if i == selected && self.new_skill.is_none() {
                    line.black().on_cyan()
                } else {
                    line
                }
            })
            .collect::<Vec<_>>();
        let rows = if rows.is_empty() {
            vec![Line::raw("No skills")]
        } else {
            rows
        };
        frame.render_widget(
            Paragraph::new(rows),
            Rect {
                height: list_height,
                ..area
            },
        );
        if let Some(input) = &self.new_skill {
            text_field(
                frame,
                Rect {
                    y: area.y + list_height,
                    height: 1,
                    ..area
                },
                "Add ",
                input,
                true,
            );
        }
    }

    fn draw_instructions(&mut self, frame: &mut Frame, area: Rect) {
        let (row, column) = line_position(&self.instructions);
        let height = area.height as usize;
        self.instruction_top = self
            .instruction_top
            .min(row)
            .max((row + 1).saturating_sub(height));
        for (line_row, line) in self
            .instructions
            .text
            .split('\n')
            .enumerate()
            .skip(self.instruction_top)
            .take(height)
        {
            let cursor = (self.field == Field::Instructions && line_row == row).then_some(column);
            draw_text(
                frame,
                Rect {
                    y: area.y + (line_row - self.instruction_top) as u16,
                    height: 1,
                    ..area
                },
                "",
                line,
                cursor,
            );
        }
    }
}

fn label(frame: &mut Frame, area: Rect, text: impl Into<String>, active: bool) {
    let line = Line::raw(text.into());
    frame.render_widget(
        Paragraph::new(if active { line.cyan().bold() } else { line }),
        area,
    );
}

fn input(text: &str) -> Input {
    let mut field = Input::default();
    field.insert(text);
    field
}

fn auto_slug(name: &str) -> String {
    name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase()
}

fn line_position(input: &Input) -> (usize, usize) {
    let before = &input.text[..input.cursor];
    (
        before.bytes().filter(|b| *b == b'\n').count(),
        before
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .graphemes(true)
            .count(),
    )
}

fn text_field(frame: &mut Frame, area: Rect, prefix: &str, input: &Input, active: bool) {
    let cursor = active.then(|| input.text[..input.cursor].graphemes(true).count());
    draw_text(frame, area, prefix, input.text(), cursor);
}

fn draw_text(frame: &mut Frame, area: Rect, prefix: &str, text: &str, cursor: Option<usize>) {
    let graphemes: Vec<_> = text.graphemes(true).collect();
    fn visible(items: &[&str]) -> String {
        let mut display = String::new();
        for c in items.iter().flat_map(|item| item.chars()) {
            match c {
                '\t' => display.push_str("    "),
                c if c.is_control() => display.push('�'),
                c => display.push(c),
            }
        }
        display
    }
    let width = area.width as usize - prefix.len();
    let (start, offset) = cursor.map_or((0, 0), |cursor| {
        let mut start = cursor;
        let mut offset = 0;
        for item in graphemes[..cursor].iter().rev() {
            let span = Line::raw(visible(&[item])).width();
            if offset + span >= width {
                break;
            }
            start -= 1;
            offset += span;
        }
        (start, offset)
    });
    label(
        frame,
        area,
        format!("{prefix}{}", visible(&graphemes[start..])),
        cursor.is_some(),
    );
    if cursor.is_some() {
        frame.set_cursor_position((area.x + (prefix.len() + offset) as u16, area.y));
    }
}
