use crate::input::Input;

#[derive(Debug, Default, PartialEq, Eq)]
pub enum WorkflowStatus {
    #[default]
    Idle,
    Running,
    Revising,
    Passed,
    ChangesStillRequested,
    NeedsManualAttention,
}

#[derive(Default)]
pub struct Workflow {
    pub status: WorkflowStatus,
    pub revision_count: u8,
    pub request: Option<String>,
    pub baseline: Option<String>,
    pub latest_review: Option<String>,
    pub awaiting_baseline: bool,
}

impl Workflow {
    pub fn submit(&mut self, input: &mut Input) -> bool {
        if input.text().trim().is_empty() {
            return false;
        }
        *self = Self {
            request: Some(input.take()),
            status: WorkflowStatus::Running,
            awaiting_baseline: true,
            ..Self::default()
        };
        true
    }

    pub fn baseline_captured(&mut self, commit: Option<String>) -> Option<String> {
        if !self.awaiting_baseline {
            return None;
        }
        self.awaiting_baseline = false;
        self.baseline = commit;
        self.request.clone()
    }

    pub fn manual_revision(&mut self) -> Option<String> {
        let review = self.latest_review.take()?;
        self.status = WorkflowStatus::Revising;
        Some(format!(
            "Address the applicable findings from this review:\n\n{review}"
        ))
    }
}
