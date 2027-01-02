use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::{
    app::{Action, CancelTarget},
    input::Edit,
};

pub fn action(key: KeyEvent) -> Option<Action> {
    if key.kind != KeyEventKind::Press {
        return None;
    }

    Some(match key.code {
        KeyCode::Esc => Action::Quit,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Action::CancelOrQuit(CancelTarget::Worker)
        }
        KeyCode::Char(c) => Action::Edit(Edit::Insert(c)),
        KeyCode::Backspace => Action::Edit(Edit::Backspace),
        KeyCode::Enter => Action::PromptSubmitted,
        KeyCode::F(2) => Action::ManualReview,
        KeyCode::F(3) => Action::ManualRevision,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "tests/keybindings_tests.rs"]
mod tests;
