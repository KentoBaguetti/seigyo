use super::*;

fn press(code: KeyCode) -> Option<Action> {
    action(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn control_c_is_distinct_from_typing_c() {
    let cancel = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(matches!(action(cancel), Some(Action::CancelOrQuit(_))));
    assert!(matches!(
        press(KeyCode::Char('c')),
        Some(Action::Edit(Edit::Insert('c')))
    ));
}

#[test]
fn shortcuts_map_to_their_actions() {
    assert!(matches!(
        press(KeyCode::Backspace),
        Some(Action::Edit(Edit::Backspace))
    ));
    assert!(matches!(
        press(KeyCode::Enter),
        Some(Action::PromptSubmitted)
    ));
    assert!(matches!(press(KeyCode::F(2)), Some(Action::ManualReview)));
    assert!(matches!(press(KeyCode::F(3)), Some(Action::ManualRevision)));
    assert!(matches!(press(KeyCode::Esc), Some(Action::Quit)));
}

#[test]
fn ignores_unbound_keys_repeats_and_releases() {
    assert!(press(KeyCode::Left).is_none());
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let key = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind);
        assert!(action(key).is_none());
    }
}
