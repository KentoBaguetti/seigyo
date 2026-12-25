use crate::input::Edit;

#[derive(Debug, PartialEq)]
pub enum Action {
    Edit(Edit),
    PromptSubmitted,
    ManualReview,
    ManualRevision,
    CancelOrQuit,
    Quit,
}
