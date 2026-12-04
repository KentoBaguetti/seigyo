mod agent;
mod event;
mod ui;
mod consts;
mod usage;

use std::{io, time::Duration};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use tokio::sync::mpsc;

use crate::event::{AgentCommand, AgentEvent, AgentRole, AgentState, App, ReviewJson, WorkflowStatus};
use crate::consts::{REVIEW_INSTRUCTIONS, CODER_REVIEW_INSTRUCTIONS, MAX_REVIEW_COUNT};
use crate::usage::TokenUsage;

#[tokio::main]
async fn main() -> io::Result<()> {
    // Channel for agents to send messages to app
    let (tx, mut rx) = mpsc::channel::<(AgentRole, AgentEvent)>(100);

    // active channel to send events to agents
    let mut active_agent_tx: Option<mpsc::Sender<AgentCommand>> = None;

    // Create initial application state.
    let mut app = App::new();

    // Initialize terminal interface.
    let mut terminal = ratatui::init();

    // Main application loop.
    let result = loop {
        // Process all currently available agent events.
        while let Ok((agent_role, agent_event)) = rx.try_recv() {
            match agent_role {
                AgentRole::Coder => {
                    let coder_completed = matches!(&agent_event, AgentEvent::Completed);

                    if matches!(&agent_event, AgentEvent::Failed(_)) {
                        app.workflow_status = WorkflowStatus::NeedsManualAttention;
                    }

                    if matches!(&agent_event, AgentEvent::Cancelled) {
                        app.workflow_status = WorkflowStatus::Idle;
                        active_agent_tx = None;
                    }

                    app.coder.handle_event(agent_event);

                    if coder_completed && !matches!(app.reviewer.state, AgentState::Running) {
                        let thread_id = app.reviewer.thread_id.clone();
                        let agent_tx = tx.clone();

                        let review_prompt;
                        let Some(previous_input) = app.previous_input.as_deref() else {
                            continue;
                        };
                        let Some(baseline_git_commit) = app.baseline_git_commit.as_deref() else {
                            app.reviewer.handle_event(AgentEvent::Activity("Automatic review skipped: No Git starting commit.".to_string()));
                            app.workflow_status = WorkflowStatus::NeedsManualAttention;
                            continue;
                        };

                        review_prompt = format!("
                            {REVIEW_INSTRUCTIONS}\n\n
                            Original coding request: {previous_input}\n\n
                            Baseline git commit hash: {baseline_git_commit}
                            ");

                        app.reviewer.state = AgentState::Running;
                        app.latest_review = None;

                        let (reviewer_tx, reviewer_rx) = mpsc::channel::<AgentCommand>(10);
                        active_agent_tx = Some(reviewer_tx.clone());

                        tokio::spawn(async move {
                            agent::run_agent(agent_tx, reviewer_rx, AgentRole::Reviewer, review_prompt.to_string(), thread_id).await;
                        });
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
                            let agent_tx = tx.clone();
                            let Some(thread_id) = app.coder.thread_id.clone() else {
                                continue;
                            };
                            let prompt = format!(
                               "{CODER_REVIEW_INSTRUCTIONS}{findings}"
                            );

                            app.coder.state = AgentState::Running;
                            app.revision_count += 1;
                            app.latest_review = None;
                            app.workflow_status = WorkflowStatus::Revising;

                            let (coder_tx, coder_rx) = mpsc::channel::<AgentCommand>(10);
                            active_agent_tx = Some(coder_tx.clone());

                            tokio::spawn(async move {
                                agent::run_agent(agent_tx, coder_rx, AgentRole::Coder, prompt.to_string(), Some(thread_id)).await;
                            });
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
                }
            }
        }

        // Render the current application state.
        if let Err(error) = terminal.draw(|frame| {
            ui::draw(frame, &app);
        }) {
            break Err(error);
        }

        // Handle keyboard input without waiting indefinitely.
        match crossterm::event::poll(Duration::from_millis(100)) {
            Ok(true) => {
                match crossterm::event::read() {
                    Ok(Event::Key(key))
                        if key.kind == KeyEventKind::Press => {
                            match key.code {
                                KeyCode::Esc => {
                                    break Ok(());
                                }

                                // `ctrl+C` Cancel currently running agent
                                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {

                                    if !matches!(app.coder.state, AgentState::Running) && !matches!(app.reviewer.state, AgentState::Running) {
                                        break Ok(());
                                    }

                                    // Cancel agent
                                    let Some(curr_agent_tx) = active_agent_tx.clone() else {
                                        continue;
                                    };
                                    let _ = curr_agent_tx.send(AgentCommand::Cancel).await;
                                }

                                KeyCode::Char(c) => {
                                    app.input.push(c);
                                }

                                KeyCode::Backspace => {
                                    app.input.pop();
                                }

                                KeyCode::Enter => {
                                    if matches!(app.coder.state, AgentState::Running) || matches!(app.reviewer.state, AgentState::Running) {
                                        continue;
                                    }

                                    if app.input.trim().is_empty() {
                                        continue;
                                    }

                                    let prompt = std::mem::take(&mut app.input);
                                    let thread_id = app.coder.thread_id.clone();
                                    let agent_tx = tx.clone();

                                    app.previous_input = Some(prompt.clone());
                                    app.coder.state = AgentState::Running;
                                    app.revision_count = 0;
                                    app.coder.tokens = TokenUsage::default();
                                    app.reviewer.tokens = TokenUsage::default();
                                    app.latest_review = None;
                                    app.baseline_git_commit = record_git_command_output(vec!["rev-parse".to_string(), "--verify".to_string(), "HEAD".to_string()]); // get the baseline git commit hash
                                    app.workflow_status = WorkflowStatus::Running;

                                    let (coder_tx, coder_rx) = mpsc::channel::<AgentCommand>(10);
                                    active_agent_tx = Some(coder_tx.clone());

                                    tokio::spawn(async move {
                                        agent::run_agent(agent_tx, coder_rx, AgentRole::Coder, prompt, thread_id).await;
                                    });
                                }

                                // Temporary branch. Manually let the user start a review
                                KeyCode::F(2) => {
                                    if matches!(app.reviewer.state, AgentState::Running) || matches!(app.coder.state, AgentState::Running) {
                                        continue;
                                    }

                                    let prompt = "Review the latest git diff";
                                    let thread_id = app.reviewer.thread_id.clone();
                                    let agent_tx = tx.clone();

                                    app.reviewer.state = AgentState::Running;

                                    let (reviewer_tx, reviewer_rx) = mpsc::channel::<AgentCommand>(10);
                                    active_agent_tx = Some(reviewer_tx.clone());

                                    tokio::spawn(async move {
                                        agent::run_agent(agent_tx, reviewer_rx, AgentRole::Reviewer, prompt.to_string(), thread_id).await;
                                    });
                                }

                                // temporary branch to send the reviewed message to the coder
                                KeyCode::F(3) => {
                                    if matches!(app.coder.state, AgentState::Running) || matches!(app.reviewer.state, AgentState::Running) {
                                        continue;
                                    }

                                    let Some(thread_id) = app.coder.thread_id.clone() else {
                                        continue;
                                    };
                                    let agent_tx = tx.clone();

                                    let Some(review_message) = app.latest_review.take() else {
                                        continue;
                                    };

                                    let prompt = format!("Address the applicable findings from this review:\n\n{review_message}");
                                    app.coder.state = AgentState::Running;
                                    app.workflow_status = WorkflowStatus::Revising;

                                    let (coder_tx, coder_rx) = mpsc::channel::<AgentCommand>(10);
                                    active_agent_tx = Some(coder_tx.clone());

                                    tokio::spawn(async move {
                                        agent::run_agent(agent_tx, coder_rx, AgentRole::Coder, prompt, Some(thread_id)).await;
                                    });
                                }

                                _ => {}
                            }
                        }

                    Ok(_) => {}

                    Err(error) => break Err(error),
                }
            }

            Ok(false) => {}

            Err(error) => break Err(error),
        }
    };

    // Restore the normal terminal.
    ratatui::restore();

    result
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
