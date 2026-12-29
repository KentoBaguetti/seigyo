#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Insert(char),
    Backspace,
    Navigate(KeyCode),
    Paste(String),
}

use crossterm::event::KeyCode;
use unicode_segmentation::UnicodeSegmentation;

pub fn terminal_text(text: &str) -> String {
    let mut text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    text.retain(|c| c == '\n' || !c.is_control());
    text
}

#[derive(Default)]
pub struct Input {
    pub text: String,
    pub cursor: usize,
    history: Vec<String>,
    position: Option<usize>,
    draft: String,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn update(&mut self, edit: Edit) {
        match edit {
            Edit::Insert(c) => self.edit(KeyCode::Char(c)),
            Edit::Backspace => self.edit(KeyCode::Backspace),
            Edit::Navigate(code) => self.edit(code),
            Edit::Paste(s) => self.insert(&s),
        }
    }
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(self.cursor, |s| self.cursor + s.len())
    }

    pub fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        let end = self.cursor + s.len();
        self.cursor = self
            .text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .find(|i| *i >= end)
            .unwrap_or(self.text.len());
    }

    pub fn edit(&mut self, key: KeyCode) {
        use KeyCode::*;
        match key {
            Char(c) if !c.is_control() => self.insert(&c.to_string()),
            Left => self.cursor = self.previous(),
            Right => self.cursor = self.next(),
            Home => self.cursor = 0,
            End => self.cursor = self.text.len(),
            Delete => {
                self.text.drain(self.cursor..self.next());
            }
            Backspace => {
                let prev = self.previous();
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            Up | Down => {
                let n = self.history.len();
                if self.position.is_none() {
                    self.draft = self.text.clone();
                }
                let current = self.position.unwrap_or(n);
                let pos = if key == Up {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(n)
                };
                self.position = (pos < n).then_some(pos);
                self.text = self.history.get(pos).unwrap_or(&self.draft).clone();
                self.cursor = self.text.len();
            }
            _ => {}
        }
    }

    pub fn take(&mut self) -> String {
        let prompt = std::mem::take(&mut self.text);
        if self.history.last() != Some(&prompt) {
            self.history.push(prompt.clone());
            if self.history.len() > 100 {
                self.history.remove(0);
            }
        }
        self.position = None;
        self.draft.clear();
        self.cursor = 0;
        prompt
    }
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use KeyCode::*;

    #[test]
    fn editing_respects_clusters_and_history_preserves_draft() {
        let mut e = Input::default();
        e.insert("a猫e\u{301}🧑‍💻");
        e.edit(Left);
        e.edit(Backspace);
        e.edit(Delete);
        e.edit(Home);
        e.edit(Right);
        e.edit(Char('?'));
        assert_eq!(e.take(), "a?猫");
        e.insert("draft");
        e.edit(Up);
        assert_eq!(e.text, "a?猫");
        e.edit(Down);
        assert_eq!(e.text, "draft");
    }
}
#[cfg(test)]
#[path = "tests/input_tests.rs"]
mod tests;
