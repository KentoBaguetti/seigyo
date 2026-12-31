use crate::{
    consts::{CODER_REVIEW_INSTRUCTIONS, MAX_REVIEW_COUNT, REVIEW_INSTRUCTIONS},
    session::{AgentSession, AgentState},
};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Review {
    pub verdict: String,
    pub findings: String,
}

impl Review {
    fn parse(raw: &str) -> Result<Self, &'static str> {
        if raw.trim().is_empty() {
            return Err("Empty reviewer response");
        }
        let review: Self = serde_json::from_str(raw).map_err(|error| {
            if error.is_data() {
                "Expected string fields for verdict and findings"
            } else {
                "Invalid JSON response"
            }
        })?;
        if !raw.trim_start().starts_with('{') {
            return Err("Expected a JSON object");
        }
        match review.verdict.as_str() {
            "PASS" => Ok(review),
            "CHANGES_REQUESTED" if review.findings.trim().is_empty() => {
                Err("Missing findings for CHANGES_REQUESTED")
            }
            "CHANGES_REQUESTED" => Ok(review),
            _ => Err("Unknown review verdict"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReviewScope {
    Task,
    Diff,
}

#[derive(Debug)]
pub struct ReviewRecord {
    pub number: usize,
    pub scope: ReviewScope,
    pub elapsed: String,
    pub result: Result<Review, &'static str>,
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

pub enum DiffReview {
    Running,
    Passed,
    Changes(String),
    Invalid(String),
    Cancelled,
}

enum PendingReview {
    Response(String),
    Revision(Rc<ReviewRecord>),
}

#[derive(Default)]
pub struct Workflow {
    pub history: Vec<Rc<ReviewRecord>>,
    pub diff: Option<DiffReview>,
    pub status: WorkflowStatus,
    pub revision_count: u8,
    pub request: Option<String>,
    pub notice: Option<String>,
    baseline: Option<String>,
    pending_review: Option<PendingReview>,
    pub awaiting_baseline: bool,
}

impl Workflow {
    pub fn start_request(&mut self, request: String) {
        *self = Self {
            request: Some(request),
            status: WorkflowStatus::Running,
            awaiting_baseline: true,
            ..Self::default()
        };
    }

    pub fn baseline_captured(&mut self, commit: Option<String>) -> Option<String> {
        if !self.awaiting_baseline {
            return None;
        }
        self.awaiting_baseline = false;
        self.baseline = commit;
        self.request.clone()
    }

    pub fn can_review_task(&self, coder: &AgentSession) -> bool {
        coder.state == AgentState::Completed && self.task_context().is_some()
    }

    fn task_context(&self) -> Option<(&str, &str)> {
        Some((self.request.as_deref()?, self.baseline.as_deref()?))
    }

    pub fn manual_review(&mut self, coder: &AgentSession) -> String {
        self.pending_review = None;
        if coder.state == AgentState::Completed
            && let Some(prompt) = self.task_prompt()
        {
            self.notice = None;
            self.status = WorkflowStatus::Running;
            return prompt;
        }
        if self.request.is_some() {
            self.diff = Some(DiffReview::Running);
        } else {
            self.notice = None;
            self.status = WorkflowStatus::Running;
        }
        // A fresh reviewer thread does not know the automatic review format.
        let format = REVIEW_INSTRUCTIONS
            .split_once("## Response format")
            .map_or(REVIEW_INSTRUCTIONS, |(_, format)| format);
        format!("Review the latest git diff. Do not edit files.\n{format}")
    }

    pub fn manual_revision(&mut self, coder: &AgentSession) -> Option<String> {
        coder.thread_id.as_ref()?;
        let Some(PendingReview::Revision(record)) = &self.pending_review else {
            return None;
        };
        let review = serde_json::to_string(record.result.as_ref().ok()?).ok()?;
        self.pending_review = None;
        if let Some(DiffReview::Changes(findings)) = self.diff.take() {
            self.notice = Some(findings);
        }
        self.status = WorkflowStatus::Revising;
        Some(format!(
            "Address the applicable findings from this review:\n\n{review}"
        ))
    }

    pub fn automatic_review(&mut self) -> Result<Option<String>, &'static str> {
        if self.request.is_none() {
            self.status = WorkflowStatus::Idle;
            self.notice = None;
            return Ok(None);
        }
        self.pending_review = None;
        let Some(prompt) = self.task_prompt() else {
            self.status = WorkflowStatus::NeedsManualAttention;
            return Err("Automatic review skipped: No Git starting commit.");
        };
        Ok(Some(prompt))
    }

    fn task_prompt(&self) -> Option<String> {
        let (request, baseline) = self.task_context()?;
        Some(format!(
            "
                            {REVIEW_INSTRUCTIONS}\n\n
                            Original coding request: {request}\n\n
                            Baseline git commit hash: {baseline}
                            "
        ))
    }

    pub fn visible_notice(&self) -> Option<&str> {
        match &self.diff {
            Some(DiffReview::Changes(text) | DiffReview::Invalid(text)) => Some(text),
            _ => self.notice.as_deref(),
        }
    }

    pub fn has_findings(&self) -> bool {
        matches!(self.pending_review, Some(PendingReview::Revision(_)))
    }

    pub fn save_review(&mut self, message: String) {
        self.pending_review = Some(PendingReview::Response(message));
    }

    pub fn reviewer_completed(
        &mut self,
        coder: &AgentSession,
        elapsed: String,
        allow_auto_revision: bool,
    ) -> (Rc<ReviewRecord>, Option<String>) {
        let result = match self.pending_review.take() {
            Some(PendingReview::Response(raw)) => Review::parse(&raw),
            _ => Err("Empty reviewer response"),
        };
        let record = Rc::new(ReviewRecord {
            number: self.history.len() + 1,
            scope: if self.request.is_some() && self.diff.is_none() {
                ReviewScope::Task
            } else {
                ReviewScope::Diff
            },
            elapsed,
            result,
        });
        let prompt = match &record.result {
            Ok(review) if review.verdict == "PASS" => {
                if self.diff.is_some() {
                    self.diff = Some(DiffReview::Passed);
                } else {
                    self.status = WorkflowStatus::Passed;
                    self.notice = None;
                }
                None
            }
            Ok(review) => {
                let prompt =
                    self.request_changes(coder, review.findings.trim(), allow_auto_revision);
                if prompt.is_none() {
                    self.pending_review = Some(PendingReview::Revision(Rc::clone(&record)));
                }
                prompt
            }
            Err(reason) => {
                self.failed(format!(
                    "No valid review verdict. {reason}. Press F2 to retry or F4 for raw output."
                ));
                None
            }
        };
        self.history.push(Rc::clone(&record));
        (record, prompt)
    }

    fn request_changes(
        &mut self,
        coder: &AgentSession,
        findings: &str,
        allow_auto_revision: bool,
    ) -> Option<String> {
        if self.diff.is_some() {
            self.diff = Some(DiffReview::Changes(findings.into()));
        } else {
            self.notice = Some(findings.into());
            self.status = WorkflowStatus::NeedsManualAttention;
            if self.revision_count >= MAX_REVIEW_COUNT {
                self.status = WorkflowStatus::ChangesStillRequested;
            } else if allow_auto_revision
                && self.can_review_task(coder)
                && coder.thread_id.is_some()
            {
                self.revision_count += 1;
                self.status = WorkflowStatus::Revising;
                return Some(format!("{CODER_REVIEW_INSTRUCTIONS}{findings}"));
            }
        }
        None
    }

    pub fn failed(&mut self, reason: String) {
        self.pending_review = None;
        if self.diff.is_some() {
            self.diff = Some(DiffReview::Invalid(reason));
            return;
        }
        self.notice = Some(reason);
        self.status = WorkflowStatus::NeedsManualAttention;
    }

    pub fn cancelled(&mut self) {
        self.pending_review = None;
        if self.diff.is_some() {
            self.diff = Some(DiffReview::Cancelled);
            return;
        }
        self.notice = None;
        self.status = WorkflowStatus::Idle;
    }
}
#[cfg(test)]
#[path = "tests/workflow_tests.rs"]
mod tests;
