mod agent;
mod app;
mod consts;
mod event;
mod input;
mod keybindings;
mod runtime;
mod session;
mod ui;
mod usage;

use std::{io, time::Duration};

use crate::app::{Action, App, ReviewJson, WorkflowStatus};
use crate::runtime::Runtime;
use crossterm::event::Event;

use crate::consts::{CODER_REVIEW_INSTRUCTIONS, MAX_REVIEW_COUNT, REVIEW_INSTRUCTIONS};
use crate::event::{AgentEvent, AgentRole};
use crate::session::AgentState;

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run(&mut terminal).await;
    ratatui::restore();
    result
}

async fn run(terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut runtime = Runtime::default();
    let mut app = App::new();

    // Main application loop.
    loop {
        // Process all currently available agent events.
        while let Some((agent_role, agent_event)) = runtime.next_event() {
            match agent_role {
                AgentRole::Coder => {
                    let coder_completed = matches!(&agent_event, AgentEvent::Completed);

                    if matches!(&agent_event, AgentEvent::Failed(_)) {
                        app.workflow_status = WorkflowStatus::NeedsManualAttention;
                    }

                    if matches!(&agent_event, AgentEvent::Cancelled) {
                        app.workflow_status = WorkflowStatus::Idle;
                    }

                    app.coder.handle_event(agent_event);

                    if coder_completed && !app.reviewer.is_running() {
                        let review_prompt;
                        let Some(previous_input) = app.previous_input.as_deref() else {
                            continue;
                        };
                        let Some(baseline_git_commit) = app.baseline_git_commit.as_deref() else {
                            app.reviewer.handle_event(AgentEvent::Activity(
                                "Automatic review skipped: No Git starting commit.".to_string(),
                            ));
                            app.workflow_status = WorkflowStatus::NeedsManualAttention;
                            continue;
                        };

                        review_prompt = format!(
                            "
                            {REVIEW_INSTRUCTIONS}\n\n
                            Original coding request: {previous_input}\n\n
                            Baseline git commit hash: {baseline_git_commit}
                            "
                        );

                        app.latest_review = None;

                        runtime.start(app.prepare(AgentRole::Reviewer, review_prompt));
                    }
                }

                AgentRole::Reviewer => match agent_event {
                    AgentEvent::ReviewReady(review_message) => {
                        app.latest_review = Some(review_message);
                    }

                    AgentEvent::Completed => {
                        app.reviewer.handle_event(AgentEvent::Completed);
                        app.workflow_status = WorkflowStatus::NeedsManualAttention;

                        let Some(latest_review) = &app.latest_review else {
                            continue;
                        };
                        let Some(review_json) = parse_review_json(latest_review.as_str()) else {
                            continue;
                        };

                        let verdict = review_json.verdict;
                        let findings = review_json.findings.trim();

                        if verdict == "PASS" {
                            app.workflow_status = WorkflowStatus::Passed;
                        } else if verdict == "CHANGES_REQUESTED"
                            && matches!(app.coder.state, AgentState::Completed)
                            && app.revision_count < MAX_REVIEW_COUNT
                            && !findings.is_empty()
                        {
                            if app.coder.thread_id.is_none() {
                                continue;
                            };
                            let prompt = format!("{CODER_REVIEW_INSTRUCTIONS}{findings}");

                            app.revision_count += 1;
                            app.latest_review = None;
                            app.workflow_status = WorkflowStatus::Revising;

                            runtime.start(app.prepare(AgentRole::Coder, prompt));
                        } else if verdict == "CHANGES_REQUESTED"
                            && !findings.is_empty()
                            && app.revision_count >= MAX_REVIEW_COUNT
                        {
                            app.workflow_status = WorkflowStatus::ChangesStillRequested;
                        }
                    }

                    event @ AgentEvent::Failed(_) => {
                        app.reviewer.handle_event(event);
                        app.workflow_status = WorkflowStatus::NeedsManualAttention;
                    }

                    event => {
                        app.reviewer.handle_event(event);
                    }
                },
            }
        }

        // Render the current application state.
        if let Err(error) = terminal.draw(|frame| {
            ui::draw(frame, &app);
        }) {
            break Err(error);
        }

        // Handle keyboard input without waiting indefinitely.
        if crossterm::event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = crossterm::event::read()?
            && let Some(action) = keybindings::action(key)
        {
            match action {
                Action::Quit => break Ok(()),
                Action::CancelOrQuit => {
                    if !app.coder.is_running() && !app.reviewer.is_running() {
                        break Ok(());
                    }

                    runtime.cancel();
                }

                Action::Edit(edit) => app.input.update(edit),
                Action::PromptSubmitted => {
                    if app.coder.is_running() || app.reviewer.is_running() {
                        continue;
                    }

                    if app.input.text().trim().is_empty() {
                        continue;
                    }

                    let prompt = app.input.take();

                    app.previous_input = Some(prompt.clone());
                    app.revision_count = 0;
                    app.coder.reset_tokens();
                    app.reviewer.reset_tokens();
                    app.latest_review = None;
                    app.baseline_git_commit = record_git_command_output(vec![
                        "rev-parse".to_string(),
                        "--verify".to_string(),
                        "HEAD".to_string(),
                    ]); // get the baseline git commit hash
                    app.workflow_status = WorkflowStatus::Running;

                    runtime.start(app.prepare(AgentRole::Coder, prompt));
                }

                // Temporary branch. Manually let the user start a review
                Action::ManualReview => {
                    if app.reviewer.is_running() || app.coder.is_running() {
                        continue;
                    }

                    let prompt = "Review the latest git diff";

                    runtime.start(app.prepare(AgentRole::Reviewer, prompt.into()));
                }

                // temporary branch to send the reviewed message to the coder
                Action::ManualRevision => {
                    if app.coder.is_running() || app.reviewer.is_running() {
                        continue;
                    }

                    if app.coder.thread_id.is_none() {
                        continue;
                    };

                    let Some(review_message) = app.latest_review.take() else {
                        continue;
                    };

                    let prompt = format!(
                        "Address the applicable findings from this review:\n\n{review_message}"
                    );
                    app.workflow_status = WorkflowStatus::Revising;

                    runtime.start(app.prepare(AgentRole::Coder, prompt));
                }
            }
        }
    }
}

fn parse_review_json(raw_json: &str) -> Option<ReviewJson> {
    return serde_json::from_str(raw_json).ok();
}

fn record_git_command_output(git_args: Vec<String>) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(git_args)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    return Some(String::from_utf8_lossy(&output.stdout).trim().to_string());
}
