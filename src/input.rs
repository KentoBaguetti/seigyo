#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Insert(char),
    Backspace,
}

#[derive(Debug, Default)]
pub struct Input {
    draft: String,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.draft
    }

    pub fn update(&mut self, edit: Edit) {
        match edit {
            Edit::Insert(c) => self.draft.push(c),
            Edit::Backspace => {
                self.draft.pop();
            }
        }
    }

    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.draft)
    }
}

#[cfg(test)]
#[path = "tests/input_tests.rs"]
mod tests;
