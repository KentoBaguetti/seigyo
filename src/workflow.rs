use crate::{
    consts::{CODER_REVIEW_INSTRUCTIONS, MAX_REVIEW_COUNT, REVIEW_INSTRUCTIONS},
    event::AgentRole,
    input::Input,
    session::{AgentSession, AgentState},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Review {
    verdict: String,
    findings: String,
}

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
    request: Option<String>,
    baseline: Option<String>,
    latest_review: Option<String>,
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

    pub fn manual_review(&self) -> String {
        "Review the latest git diff".into()
    }

    pub fn manual_revision(&mut self, coder: &AgentSession) -> Option<String> {
        coder.thread_id.as_ref()?;
        let review = self.latest_review.take()?;
        self.status = WorkflowStatus::Revising;
        Some(format!(
            "Address the applicable findings from this review:\n\n{review}"
        ))
    }

    pub fn automatic_review(&mut self) -> Result<Option<String>, &'static str> {
        let Some(request) = &self.request else {
            // A manual review and F3 can precede the first submitted request.
            return Ok(None);
        };
        let Some(baseline) = &self.baseline else {
            self.status = WorkflowStatus::NeedsManualAttention;
            return Err("Automatic review skipped: No Git starting commit.");
        };
        self.latest_review = None;
        // Preserve the whitespace in the existing reviewer prompt.
        Ok(Some(format!(
            "
                            {REVIEW_INSTRUCTIONS}\n\n
                            Original coding request: {request}\n\n
                            Baseline git commit hash: {baseline}
                            "
        )))
    }

    pub fn save_review(&mut self, message: String) {
        self.latest_review = Some(message);
    }

    /// Only a successful reviewer exit can apply the saved verdict.
    pub fn reviewer_completed(&mut self, coder: &AgentSession) -> Option<String> {
        self.status = WorkflowStatus::NeedsManualAttention;
        let review: Review = serde_json::from_str(self.latest_review.as_deref()?).ok()?;
        let findings = review.findings.trim();
        match review.verdict.as_str() {
            "PASS" => self.status = WorkflowStatus::Passed,
            "CHANGES_REQUESTED" if !findings.is_empty() => {
                if self.revision_count >= MAX_REVIEW_COUNT {
                    self.status = WorkflowStatus::ChangesStillRequested;
                } else if coder.state == AgentState::Completed && coder.thread_id.is_some() {
                    self.revision_count += 1;
                    self.latest_review = None;
                    self.status = WorkflowStatus::Revising;
                    return Some(format!("{CODER_REVIEW_INSTRUCTIONS}{findings}"));
                }
            }
            _ => {}
        }
        None
    }

    pub fn failed(&mut self) {
        self.status = WorkflowStatus::NeedsManualAttention;
    }

    pub fn cancelled(&mut self, role: AgentRole) {
        // Preserve the existing footer behavior when the reviewer is cancelled.
        if role == AgentRole::Coder {
            self.status = WorkflowStatus::Idle;
        }
    }
}
