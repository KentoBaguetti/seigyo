use super::*;

#[test]
fn backspace_removes_one_character_and_tolerates_an_empty_draft() {
    let mut input = Input::default();
    input.update(Edit::Backspace);
    input.update(Edit::Insert('a'));
    input.update(Edit::Insert('猫'));
    assert_eq!(input.text(), "a猫");
    input.update(Edit::Backspace);
    assert_eq!(input.text(), "a");
}

#[test]
fn taking_the_draft_preserves_whitespace_and_starts_a_fresh_draft() {
    let mut input = Input::default();
    for c in " fix ".chars() {
        input.update(Edit::Insert(c));
    }
    let submitted = input.take();
    assert_eq!(input.text(), "");
    input.update(Edit::Insert('x'));
    assert_eq!(submitted, " fix ");
    assert_eq!(input.text(), "x");
}
