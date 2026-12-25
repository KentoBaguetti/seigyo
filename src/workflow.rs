use crate::{
    consts::{CODER_REVIEW_INSTRUCTIONS, MAX_REVIEW_COUNT, REVIEW_INSTRUCTIONS},
    event::{AgentEvent, AgentRole, AgentSession, AgentState, App, ReviewJson, WorkflowStatus},
};

pub struct Launch {
    pub role: AgentRole,
    pub prompt: String,
    pub thread: Option<String>,
}

impl App {
    pub fn busy(&self) -> bool {
        self.coder.state == AgentState::Running || self.reviewer.state == AgentState::Running
    }

    pub fn session(&self, role: AgentRole) -> &AgentSession {
        match role {
            AgentRole::Coder => &self.coder,
            AgentRole::Reviewer => &self.reviewer,
        }
    }

    fn start(&mut self, role: AgentRole, prompt: String) -> Launch {
        let session = match role {
            AgentRole::Coder => &mut self.coder,
            AgentRole::Reviewer => {
                self.latest_review = None;
                &mut self.reviewer
            }
        };
        session.state = AgentState::Running;
        session.activity = "Starting Codex…".into();
        session.timer.start();
        self.timer.start();
        Launch {
            role,
            prompt,
            thread: session.thread_id.clone(),
        }
    }

    pub fn submit(&mut self, prompt: String, baseline: Option<String>) -> Launch {
        self.previous_input = Some(prompt.clone());
        self.baseline_git_commit = baseline;
        self.revision_count = 0;
        self.latest_review = None;
        self.notice = None;
        self.workflow_status = WorkflowStatus::Running;
        self.timer = Default::default();
        for session in [&mut self.coder, &mut self.reviewer] {
            session.reset_request();
        }
        self.start(AgentRole::Coder, prompt)
    }

    pub fn review(&mut self) -> Launch {
        self.notice = None;
        self.workflow_status = WorkflowStatus::Running;
        self.start(
            AgentRole::Reviewer,
            format!(
                "Review the latest git diff. Do not edit files.\n{}",
                REVIEW_INSTRUCTIONS
                    .split_once("## Response format")
                    .map_or(REVIEW_INSTRUCTIONS, |(_, format)| format)
            ),
        )
    }

    pub fn can_revise(&self) -> bool {
        !self.busy()
            && self.coder.thread_id.is_some()
            && self
                .latest_review
                .as_ref()
                .is_some_and(|r| r.verdict == "CHANGES_REQUESTED" && !r.findings.trim().is_empty())
    }

    pub fn revise(&mut self) -> Option<Launch> {
        if !self.can_revise() {
            return None;
        }
        let findings = self.latest_review.take()?.findings;
        self.notice = Some(findings.clone());
        self.workflow_status = WorkflowStatus::Revising;
        Some(self.start(
            AgentRole::Coder,
            format!("{CODER_REVIEW_INSTRUCTIONS}{findings}"),
        ))
    }

    fn attention(&mut self, reason: impl Into<String>) {
        self.workflow_status = WorkflowStatus::NeedsManualAttention;
        self.notice = Some(reason.into());
    }

    pub fn on_event(&mut self, role: AgentRole, event: AgentEvent) -> Option<Launch> {
        if let AgentEvent::TokensUsed(tokens) = &event {
            self.session_tokens += *tokens;
        }
        if let AgentEvent::ReviewReady(raw) = &event {
            if role == AgentRole::Reviewer {
                self.latest_review = serde_json::from_str(raw).ok();
            }
            return None;
        }
        let completed = matches!(event, AgentEvent::Completed);
        match &event {
            AgentEvent::Failed(err) => {
                self.latest_review = None;
                self.attention(err.clone());
            }
            AgentEvent::Cancelled => {
                self.latest_review = None;
                self.workflow_status = WorkflowStatus::Cancelled;
                self.notice = None;
            }
            _ => {}
        }
        match role {
            AgentRole::Coder => self.coder.handle_event(event),
            AgentRole::Reviewer => self.reviewer.handle_event(event),
        }
        let launch = if completed {
            match role {
                AgentRole::Coder => self.after_coding(),
                AgentRole::Reviewer => self.after_review(),
            }
        } else {
            None
        };
        if !self.busy() {
            self.timer.stop();
        }
        launch
    }

    fn after_coding(&mut self) -> Option<Launch> {
        let (Some(request), Some(baseline)) = (&self.previous_input, &self.baseline_git_commit)
        else {
            self.attention("Automatic review skipped. No Git starting commit. Press F2 to review the working tree.");
            return None;
        };
        let prompt = format!(
            "{REVIEW_INSTRUCTIONS}\n\nOriginal coding request: {request}\n\nBaseline git commit hash: {baseline}"
        );
        self.coder.log("→ Sent to reviewer");
        Some(self.start(AgentRole::Reviewer, prompt))
    }

    fn after_review(&mut self) -> Option<Launch> {
        let Some(ReviewJson { verdict, findings }) = &self.latest_review else {
            self.reviewer.activity = "No valid verdict".into();
            self.attention(
                "No valid review verdict. Inspect the reviewer log or press F2 to retry.",
            );
            return None;
        };
        match verdict.as_str() {
            "PASS" => {
                self.workflow_status = WorkflowStatus::Passed;
                self.reviewer.activity = "Review passed".into();
                self.notice = None;
            }
            "CHANGES_REQUESTED" if !findings.trim().is_empty() => {
                self.reviewer.activity = "Changes requested".into();
                self.notice = Some(findings.trim().to_owned());
                if self.revision_count >= MAX_REVIEW_COUNT {
                    self.workflow_status = WorkflowStatus::ChangesStillRequested;
                } else if self.coder.state == AgentState::Completed && self.can_revise() {
                    self.revision_count += 1;
                    self.reviewer.log("↩ Returned to coder");
                    return self.revise();
                } else {
                    self.workflow_status = WorkflowStatus::NeedsManualAttention;
                }
            }
            _ => self.attention("Invalid review verdict or missing findings. Press F2 to retry."),
        }
        None
    }
}

#[cfg(test)]
#[path = "tests/workflow_tests.rs"]
mod tests;
