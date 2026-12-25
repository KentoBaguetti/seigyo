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
mod workflow;

use std::{io, time::Duration};

use crate::runtime::Runtime;
use crate::{app::App, workflow::WorkflowStatus};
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
                        app.workflow.status = WorkflowStatus::NeedsManualAttention;
                    }

                    if matches!(&agent_event, AgentEvent::Cancelled) {
                        app.workflow.status = WorkflowStatus::Idle;
                    }

                    app.coder.handle_event(agent_event);

                    if coder_completed && !app.reviewer.is_running() {
                        let review_prompt;
                        let Some(previous_input) = app.workflow.request.as_deref() else {
                            continue;
                        };
                        let Some(baseline_git_commit) = app.workflow.baseline.as_deref() else {
                            app.reviewer.handle_event(AgentEvent::Activity(
                                "Automatic review skipped: No Git starting commit.".to_string(),
                            ));
                            app.workflow.status = WorkflowStatus::NeedsManualAttention;
                            continue;
                        };

                        review_prompt = format!(
                            "
                            {REVIEW_INSTRUCTIONS}\n\n
                            Original coding request: {previous_input}\n\n
                            Baseline git commit hash: {baseline_git_commit}
                            "
                        );

                        app.workflow.latest_review = None;

                        runtime.start(app.prepare(AgentRole::Reviewer, review_prompt));
                    }
                }

                AgentRole::Reviewer => match agent_event {
                    AgentEvent::ReviewReady(review_message) => {
                        app.workflow.latest_review = Some(review_message);
                    }

                    AgentEvent::Completed => {
                        app.reviewer.handle_event(AgentEvent::Completed);
                        app.workflow.status = WorkflowStatus::NeedsManualAttention;

                        let Some(latest_review) = &app.workflow.latest_review else {
                            continue;
                        };
                        let Some(review_json) = parse_review_json(latest_review.as_str()) else {
                            continue;
                        };

                        let verdict = review_json.verdict;
                        let findings = review_json.findings.trim();

                        if verdict == "PASS" {
                            app.workflow.status = WorkflowStatus::Passed;
                        } else if verdict == "CHANGES_REQUESTED"
                            && matches!(app.coder.state, AgentState::Completed)
                            && app.workflow.revision_count < MAX_REVIEW_COUNT
                            && !findings.is_empty()
                        {
                            if app.coder.thread_id.is_none() {
                                continue;
                            };
                            let prompt = format!("{CODER_REVIEW_INSTRUCTIONS}{findings}");

                            app.workflow.revision_count += 1;
                            app.workflow.latest_review = None;
                            app.workflow.status = WorkflowStatus::Revising;

                            runtime.start(app.prepare(AgentRole::Coder, prompt));
                        } else if verdict == "CHANGES_REQUESTED"
                            && !findings.is_empty()
                            && app.workflow.revision_count >= MAX_REVIEW_COUNT
                        {
                            app.workflow.status = WorkflowStatus::ChangesStillRequested;
                        }
                    }

                    event @ AgentEvent::Failed(_) => {
                        app.reviewer.handle_event(event);
                        app.workflow.status = WorkflowStatus::NeedsManualAttention;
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
            dispatch(&mut app, &mut runtime, action);
            if app.should_quit {
                return Ok(());
            }
        }
    }
}

fn dispatch(app: &mut App, runtime: &mut Runtime, mut action: app::Action) {
    // Finish the baseline lookup before reading another key.
    while let Some(effect) = app.update(action) {
        let Some(next) = runtime.execute(effect) else {
            break;
        };
        action = next;
    }
}

#[derive(serde::Deserialize)]
struct ReviewJson {
    verdict: String,
    findings: String,
}

fn parse_review_json(raw_json: &str) -> Option<ReviewJson> {
    return serde_json::from_str(raw_json).ok();
}
