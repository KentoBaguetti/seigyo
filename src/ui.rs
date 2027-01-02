use crate::{
    app::{App, CancelTarget, PromptMode},
    consts::MAX_REVIEW_COUNT,
    event::AgentRole::{self, *},
    input::Input,
    planner_ui,
    queue_ui::status_badge,
    session::{AgentSession, AgentState, LogEntry},
    usage::TokenUsage,
    view::{Focus, LogView, Mode, Scroll, View},
    workflow::{DiffReview, ReviewRecord, ReviewScope, WorkflowStatus},
};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Margin, Rect},
    style::{Color, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use seigyo::{
    assignments::Source,
    queue::{QueueMode, TaskStatus},
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const ACCENT: Color = Color::Cyan;
pub(crate) const MUTED: Color = Color::DarkGray;
pub(crate) const WARN: Color = Color::Yellow;
const WIDE_FOOTER: u16 = 76;
const DIAGRAM_HEIGHT: u16 = 7;
const LOG_PREVIEW_ROWS: u16 = 2;
const MAX_LOG_ROWS: u16 = 14;

fn status(app: &App) -> (&'static str, Color) {
    use WorkflowStatus::*;
    match app.workflow.status {
        Running | Revising if app.reviewer.state == AgentState::Running => ("Reviewing", ACCENT),
        Running => ("Coding", ACCENT),
        Revising => ("Revising", ACCENT),
        Passed if app.workflow.request.is_none() => ("✓ Diff passed", Color::Green),
        Passed => ("✓ Passed", Color::Green),
        NeedsManualAttention
            if app.coder.state == AgentState::Failed && app.workflow.diff.is_some() =>
        {
            ("Task failed", Color::LightRed)
        }
        Idle if app.coder.state == AgentState::Cancelled
            || app.reviewer.state == AgentState::Cancelled =>
        {
            ("Cancelled", Color::LightMagenta)
        }
        Idle => ("Ready", ACCENT),
        ChangesStillRequested => ("! Changes still requested", WARN),
        NeedsManualAttention => ("! Needs attention", Color::LightRed),
    }
}

fn diff_label(app: &App) -> Option<&'static str> {
    Some(match app.workflow.diff.as_ref()? {
        DiffReview::Running => "Reviewing diff",
        DiffReview::Passed => "Diff passed",
        DiffReview::Changes(_) => "Diff changes requested",
        DiffReview::Invalid(_) => "Diff needs attention",
        DiffReview::Cancelled => "Diff cancelled",
    })
}

pub(crate) fn state(session: &AgentSession) -> (String, Color) {
    use AgentState::*;
    match session.state {
        Idle => ("○ Idle".into(), Color::Gray),
        Running => {
            let frames = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
            let i = session.timer.elapsed().as_millis() / 100;
            (
                format!("{} Running", frames[i as usize % frames.len()]),
                ACCENT,
            )
        }
        Completed => ("✓ Done".into(), Color::Gray),
        Failed => ("! Failed".into(), Color::LightRed),
        Cancelled => ("× Cancelled".into(), Color::LightMagenta),
    }
}

fn name(role: AgentRole) -> &'static str {
    match role {
        Coder => "Coder",
        Reviewer => "Reviewer",
    }
}

pub(crate) fn clip(text: &str, width: u16) -> String {
    let line = text.lines().next().unwrap_or("");
    if Span::raw(line).width() <= width as usize && line.len() == text.len() {
        return line.into();
    }
    let mut remaining = width.saturating_sub(1) as usize;
    let mut result = String::new();
    for g in line.graphemes(true) {
        let w = Span::raw(g).width();
        if w > remaining {
            break;
        }
        result.push_str(g);
        remaining -= w;
    }
    result.push('…');
    result
}

pub fn draw(frame: &mut Frame, app: &App, view: &mut View) {
    let area = frame.area();
    view.resize_warning = !View::fits(area.width, area.height);
    if view.resize_warning {
        let keys = if app.skills.open() {
            "Resize for skill setup"
        } else if let Some(picker) = &view.picker {
            if picker.editor_open() {
                "Resize to edit profile"
            } else {
                "Esc Close profiles"
            }
        } else if view.mode == Mode::Queue {
            if view.queue.editor_open() {
                "Resize to edit task"
            } else if view.queue.modal_open() {
                "Resize to recover run"
            } else {
                "Esc Close queue"
            }
        } else if app.cancel_choice(CancelTarget::Worker).is_some() {
            "Ctrl+C cancel · Esc quit"
        } else {
            "Ctrl+C quit · Esc quit"
        };
        let mut lines = vec![Line::from("Resize to 28×10"), Line::from(keys)];
        if let Some(diff) = diff_label(app) {
            lines.push(Line::from(diff));
        }
        lines.push(Line::from(status(app).0));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }
    if app.skills.open() {
        return crate::skills::screen::draw(frame, &app.skills);
    }
    if let Some(picker) = &mut view.picker {
        return picker.draw(frame, app);
    }
    let [header, body, footer] = Layout::vertical([Length(2), Min(1), Length(2)]).areas(area);
    draw_header(frame, app, view, header);
    draw_footer(frame, app, view, footer);
    match view.mode {
        Mode::Dashboard => dashboard(frame, app, view, body),
        Mode::Expanded => {
            let role = view.role(app);
            let [agent, logs] = Layout::vertical([Length(3), Min(3)]).areas(body);
            frame.render_widget(agent_panel(name(role), app.agent(role), agent), agent);
            log_panel(frame, app, view, role, logs);
        }
        Mode::Tree => tree(frame, app, view, body),
        Mode::Help | Mode::Details => details(frame, app, view, body),
        Mode::Queue => view.queue.draw(frame, app, body),
        Mode::Planner => planner_chat(frame, app, view, body),
    }
}

fn draw_header(frame: &mut Frame, app: &App, view: &View, area: Rect) {
    let [project, task] = Layout::vertical([Length(1), Length(1)]).areas(area);
    let summary = format!("{}  ", view.workspace.changes);
    let width = if area.width >= 68 {
        Span::raw(&summary).width().min(area.width as usize / 2) as u16
    } else {
        0
    };
    let [left, right] = Layout::horizontal([Min(1), Length(width)]).areas(project);
    frame.render_widget(
        Line::from(vec![
            " SEIGYO ".black().on_cyan().bold(),
            "  ".into(),
            clip(&view.workspace.project, left.width.saturating_sub(10)).bold(),
        ]),
        left,
    );
    frame.render_widget(Line::from(summary).right_aligned(), right);
    let title =
        app.workflow
            .request
            .as_deref()
            .unwrap_or(if app.workflow.status == WorkflowStatus::Idle {
                "Describe a task below to start"
            } else {
                "Review working tree"
            });
    let [label, time] = Layout::horizontal([Min(1), Length(8)]).areas(task);
    frame.render_widget(
        Line::from(format!(" {}", clip(title, label.width - 1))),
        label,
    );
    frame.render_widget(
        Line::from(format!("{} ", app.timer.label()))
            .right_aligned()
            .cyan(),
        time,
    );
}

fn draw_footer(frame: &mut Frame, app: &App, view: &View, area: Rect) {
    let [line, keys] = Layout::vertical([Length(1), Length(1)]).areas(area);
    frame.render_widget(workflow_footer(app, area.width), line);
    draw_keys(frame, app, view, keys);
}

fn workflow_footer(app: &App, width: u16) -> Line<'static> {
    let (label, color) = status(app);
    let mut spans = vec![format!(" {label}").fg(color).bold()];
    if let Some(result) = diff_label(app) {
        spans.push(format!(" · {result}").into());
    } else if width < WIDE_FOOTER
        && app.workflow.status == WorkflowStatus::Idle
        && app.workflow.request.is_none()
        && app.missing_default(Reviewer).is_some()
    {
        let warning = if width >= 40 {
            " · ! Reviewer profile unavailable"
        } else {
            " · ! Reviewer fallback"
        };
        spans.push(warning.fg(WARN));
    }
    let tokens = app.session_tokens;
    let count = format!("{}/{}", app.workflow.revision_count, MAX_REVIEW_COUNT);
    let revisions = if width >= 60 {
        format!(" · {count} automatic revisions used")
    } else {
        format!(" · {count}")
    };
    let total = format!(
        "   {} session tokens",
        compact(tokens.input + tokens.output)
    );
    let queue_mode = match app.queue.mode() {
        QueueMode::Auto => "Auto",
        QueueMode::Paused => "Paused",
    };
    let queue_badge = format!(" · Queue: {queue_mode} ({})", app.queue.len());
    if spans.iter().map(Span::width).sum::<usize>() + Span::raw(&revisions).width()
        <= width as usize
    {
        spans.push(revisions.into());
    }
    if tokens != TokenUsage::default()
        && spans.iter().map(Span::width).sum::<usize>() + total.len() <= width as usize
    {
        spans.push(total.into());
    }
    if !app.queue.is_empty()
        && spans.iter().map(Span::width).sum::<usize>() + queue_badge.len() <= width as usize
    {
        spans.push(queue_badge.fg(MUTED));
    }
    Line::from(spans)
}
fn draw_keys(frame: &mut Frame, app: &App, view: &View, keys: Rect) {
    let area = keys;
    let mut actions = vec![];
    let both = app.busy() && app.planner.is_running();
    match app.cancel_choice(view.cancel_target()) {
        // One running process needs no name, and narrow footers have little room.
        Some(_) if area.width < 55 && !both => actions.push("Ctrl+C Cancel"),
        Some(CancelTarget::Planner) => actions.push("Ctrl+C Cancel planner"),
        Some(CancelTarget::Worker) => actions.push("Ctrl+C Cancel worker"),
        None => {}
    }
    let draft_ready = app.planner.draft.is_some() && !app.planner.is_running();
    if view.mode == Mode::Planner {
        if draft_ready {
            actions.push("Ctrl+E Queue draft");
        }
        actions.extend([
            "Enter Send",
            "Esc Back",
            "PgUp/Dn Scroll",
            "Ctrl+N New idea",
        ]);
    } else if view.mode == Mode::Queue {
        actions.extend([
            "F8 Back",
            "p Auto/Pause",
            "e Edit",
            "F7 Profiles",
            "←→ Page",
            "Esc Back",
        ]);
    } else if view.mode == Mode::Help || view.mode == Mode::Details {
        actions.push("Esc Back");
        if view.mode == Mode::Details {
            actions.push("F4 Reviewer raw");
        }
        actions.extend(["↑↓ Scroll", "PgUp/Dn Page"]);
    } else {
        if let Focus::Log(role) = view.focus {
            match view.mode {
                Mode::Dashboard => {
                    let open = view.log(role).open;
                    actions.push(if open { "Space Hide" } else { "Space Open" });
                    actions.push("Enter Full");
                    if open {
                        actions.push("↑↓ Scroll");
                    }
                }
                Mode::Expanded => actions.extend(["Enter Back", "↑↓ Scroll"]),
                Mode::Tree => actions.extend(["Enter Expand", "↑↓ Select"]),
                _ => unreachable!(),
            }
        } else if view.focus == Focus::Queue {
            actions.push("Enter Queue");
        } else if view.focus == Focus::Planner {
            if draft_ready {
                actions.push("Ctrl+E Queue draft");
            }
            actions.extend(["Enter Chat", "↑↓ Scroll", "Ctrl+N New idea"]);
        }
        if app.can_revise() {
            actions.push("F3 Revise");
        }
        if app.workflow.visible_notice().is_some() || !app.workflow.history.is_empty() {
            actions.push("F6 Details");
        }
        if view.focus == Focus::Prompt {
            actions.push(match app.prompt_mode {
                PromptMode::DirectQueue => "Enter Enqueue",
                PromptMode::Planner => "Enter Plan",
            });
            actions.push("Ctrl+T Mode");
            if draft_ready {
                actions.push("Ctrl+E Queue draft");
            }
        }
        actions.push(if view.focus == Focus::Prompt {
            "Tab Logs"
        } else {
            "Tab Focus"
        });
        if !app.busy() {
            actions.push(if app.workflow.can_review_task(&app.coder) {
                "F2 Review task"
            } else {
                "F2 Review diff"
            });
        }
        actions.push("F8 Queue");
        actions.push("F1 Help");
        if view.focus != Focus::Prompt {
            actions.push("Esc Back");
        } else {
            actions.push("Esc Quit");
        }
        actions.push(if view.raw { "F4 Readable" } else { "F4 Raw" });
        actions.push("F5 Tree");
    }
    actions.push("F7 Profiles");
    if area.width < 55 && view.focus == Focus::Prompt && view.mode == Mode::Dashboard {
        actions.retain(|&action| action != "F1 Help");
        actions.insert(2.min(actions.len()), "F1 Help");
    }
    let mut spans = vec![];
    let mut room = area.width as usize;
    for action in actions {
        let cost = Span::raw(action).width() + 2;
        if cost > room {
            continue;
        }
        let (key, text) = action.split_once(' ').unwrap();
        spans.extend([format!(" {key}").cyan().bold(), format!(" {text} ").into()]);
        room -= cost;
    }
    frame.render_widget(Line::from(spans), keys);
}

fn dashboard(frame: &mut Frame, app: &App, view: &mut View, area: Rect) {
    let text = app.input_for(view.input_mode(app));
    let lines = wrap(&text.text, area.width - 2, text.cursor).0.len();
    let workflow_notice = app
        .workflow
        .visible_notice()
        .filter(|_| !app.has_planner_notice());
    let visible_notice = workflow_notice.or(app.prompt_notice.as_deref());
    let preview = visible_notice
        .map(|msg| wrap(msg, area.width - 13, usize::MAX).0)
        .unwrap_or_default();
    let planner_focused = view.focus == Focus::Planner;
    // The smallest body has one spare row. The Planner uses it only while focused.
    let planner_only = planner_focused && area.height < 8;
    let notice_rows = if area.height < 12 { 1 } else { 2 };
    // A Planner notice that does not fit takes one full row, without the tag.
    let short_notice = app
        .planner_notice(area.width - 2)
        .filter(|_| preview.len() > notice_rows);
    let notice = if short_notice.is_some() {
        1
    } else {
        preview.len().min(notice_rows) as u16
    };
    let notice = if planner_only { 0 } else { notice };
    let open = u16::from(view.coder.open) + u16::from(view.reviewer.open);
    // An open Coder log carries the handoff arrow on its bottom border.
    let diagram_height = DIAGRAM_HEIGHT - u16::from(view.coder.open);
    let log_height = 2 + (LOG_PREVIEW_ROWS + 1) * open;
    let queue_height = if planner_only {
        0
    } else if open > 0 {
        u16::from(area.height >= 24)
    } else if app.queue.is_empty() && app.queue_message.is_none() {
        u16::from(area.height >= 6 && (notice == 0 || area.height >= 8))
    } else if area.height >= 16 {
        3
    } else if area.height >= 12 {
        2
    } else {
        u16::from(area.height >= 6 && (notice == 0 || area.height >= 8))
    };
    let planner_active =
        !planner_ui::is_empty(&app.planner) && area.height >= if open > 0 { 24 } else { 8 };
    let planner_min = u16::from(planner_focused || planner_active);
    let prompt = if area.height < 10 {
        1
    } else {
        // Keep both log titles, queue strip, and the prompt borders when the draft grows.
        let room = area
            .height
            .saturating_sub(notice + queue_height + diagram_height + log_height + planner_min + 2);
        2 + (lines.min(8) as u16).min(room.max(1))
    };
    // Open logs use all spare rows. Otherwise the chat grows into them.
    let spare = if open > 0 {
        0
    } else {
        area.height
            .saturating_sub(notice + queue_height + diagram_height + log_height + prompt)
    };
    let planner_height = match planner_ui::wanted_height(app, view, area.width).min(spare) {
        0 => planner_min,
        // A bordered pane needs three rows.
        1 | 2 => 1,
        height => height,
    };
    let [panels, queue_area, info, planner_area, input] = Layout::vertical([
        Min(4),
        Length(queue_height),
        Length(notice),
        Length(planner_height),
        Length(prompt),
    ])
    .areas(area);
    let diagram = panels
        .height
        .saturating_sub(log_height)
        .clamp(2, diagram_height);
    diagram_panels(frame, app, view, panels, diagram);
    if queue_height > 0 {
        draw_queue_strip(frame, app, view, queue_area);
    }
    if planner_height > 0 {
        planner_ui::draw(frame, app, view, planner_area);
    }
    if notice > 0
        && let Some(text) = short_notice
    {
        let text = clip(&format!(" {text}"), info.width);
        frame.render_widget(Line::from(text).fg(WARN), info);
    } else if notice > 0 {
        let prefix = if workflow_notice.is_none() {
            " Notice "
        } else if app.busy() {
            " Findings "
        } else {
            " F6 Details "
        };
        let [tag, body] = Layout::horizontal([Length(13), Min(1)]).areas(info);
        frame.render_widget(Line::from(prefix).black().on_yellow().bold(), tag);
        let rows = preview
            .into_iter()
            .take(body.height.into())
            .map(Line::raw)
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(rows).yellow(), body);
    }
    let title = match (app.prompt_mode, input.width >= 38) {
        (PromptMode::DirectQueue, true) => " Prompt [Direct Queue] · Ctrl+T ",
        (PromptMode::DirectQueue, false) => " Prompt [Direct] ",
        (PromptMode::Planner, true) => " Prompt [Planner] · Ctrl+T ",
        (PromptMode::Planner, false) => " Prompt [Planner] ",
    };
    draw_prompt(frame, text, title, view.focus == Focus::Prompt, input);
}

fn planner_chat(frame: &mut Frame, app: &App, view: &mut View, area: Rect) {
    let text = app.input_for(view.input_mode(app));
    let lines = wrap(&text.text, area.width - 2, text.cursor).0.len();
    let prompt = if area.height < 10 {
        1
    } else {
        2 + (lines as u16).clamp(1, (area.height / 3).min(8))
    };
    let notice = app
        .planner_notice(area.width - 1)
        .or(app.prompt_notice.as_deref());
    let [chat, info, input] =
        Layout::vertical([Min(3), Length(u16::from(notice.is_some())), Length(prompt)]).areas(area);
    planner_ui::draw(frame, app, view, chat);
    if let Some(text) = notice {
        frame.render_widget(
            Line::from(clip(&format!(" {text}"), info.width)).fg(WARN),
            info,
        );
    }
    draw_prompt(frame, text, " Message Planner ", true, input);
}

fn draw_prompt(frame: &mut Frame, text: &Input, title: &str, focused: bool, input: Rect) {
    let (lines, row, column) = wrap(&text.text, input.width - 2, text.cursor);
    let inner = if input.height >= 3 {
        let block =
            Block::bordered()
                .title(title)
                .border_style(if focused { ACCENT } else { MUTED });
        let inner = block.inner(input);
        frame.render_widget(block, input);
        inner
    } else {
        input.inner(Margin {
            horizontal: 1,
            vertical: 0,
        })
    };
    let top = (row + 1).saturating_sub(inner.height as usize);
    let visible = lines
        .into_iter()
        .skip(top)
        .take(inner.height as usize)
        .map(Line::raw)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible), inner);
    if focused && !inner.is_empty() {
        frame.set_cursor_position((inner.x + column, inner.y + (row - top) as u16));
    }
}

fn draw_queue_strip(frame: &mut Frame, app: &App, view: &View, area: Rect) {
    let focused = view.focus == Focus::Queue;
    let marker = if focused { "▶" } else { " " };
    let mode = match app.queue.mode() {
        QueueMode::Auto => "Auto",
        QueueMode::Paused => "Paused",
    };
    let tasks = app.queue.tasks();
    let queued_count = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued)
        .count();
    let active = tasks
        .iter()
        .find(|task| task.status == TaskStatus::Running)
        .or_else(|| {
            tasks
                .iter()
                .find(|task| task.status == TaskStatus::NeedsAttention)
        });
    let next_queued = tasks.iter().find(|task| task.status == TaskStatus::Queued);

    let mut header = format!("{marker}Queue [{mode} · {}]", tasks.len());
    if app.queue_ownership.is_read_only() {
        header.push_str(&format!(" · {}", app.queue_ownership.label()));
    }
    if area.height == 1 {
        if let Some(task) = active.or(next_queued) {
            let (icon, _, _) = status_badge(task.status);
            header.push_str(&format!(" {icon} #{} {}", task.id, task.title));
        } else if let Some(msg) = &app.queue_message {
            header.push_str(&format!(" · {msg}"));
        } else {
            header.push_str(" · F8 expand");
        }
        let color = if focused { ACCENT } else { MUTED };
        frame.render_widget(Line::from(clip(&header, area.width)).fg(color), area);
        return;
    }

    header.push_str(" · F8 expand");
    let mut rows =
        vec![Line::from(clip(&header, area.width)).fg(if focused { ACCENT } else { Color::Reset })];

    let mut shown_ids = vec![];
    if let Some(task) = active {
        let (icon, label, color) = status_badge(task.status);
        shown_ids.push(task.id);
        rows.push(
            Line::from(clip(
                &format!("   {icon} #{} [{label}] {}", task.id, task.title),
                area.width,
            ))
            .fg(color),
        );
    } else if let Some(task) = next_queued {
        let (icon, label, color) = status_badge(task.status);
        shown_ids.push(task.id);
        rows.push(
            Line::from(clip(
                &format!("   {icon} #{} [{label}] {}", task.id, task.title),
                area.width,
            ))
            .fg(color),
        );
    }

    if area.height >= 3 {
        if let Some(task) = next_queued
            && !shown_ids.contains(&task.id)
        {
            shown_ids.push(task.id);
            let remaining = tasks.len().saturating_sub(shown_ids.len());
            let suffix = if remaining > 0 {
                format!(" (+{remaining} more · F8)")
            } else {
                String::new()
            };
            rows.push(
                Line::from(clip(
                    &format!("   ○ #{} Next: {}{suffix}", task.id, task.title),
                    area.width,
                ))
                .dark_gray(),
            );
        } else {
            let remaining = tasks.len().saturating_sub(shown_ids.len());
            let line = if remaining > 0 {
                format!("   +{remaining} more ({queued_count} queued) · F8 expand")
            } else if let Some(msg) = &app.queue_message {
                format!("   ! {msg}")
            } else {
                "   Press F8 to manage queue".into()
            };
            rows.push(Line::from(clip(&line, area.width)).dark_gray());
        }
    }

    frame.render_widget(Paragraph::new(rows), area);
}

pub(crate) fn wrap(text: &str, width: u16, cursor: usize) -> (Vec<String>, usize, u16) {
    let width = width.max(1);
    let mut lines = vec![String::new()];
    let mut col = 0;
    let mut position = (0, 0);
    for (i, g) in text.grapheme_indices(true) {
        let cells = (Span::raw(g).width() as u16).min(width);
        if g != "\n" && cells > width - col {
            lines.push(String::new());
            col = 0;
        }
        if i == cursor {
            position = (lines.len() - 1, col);
        }
        if g == "\n" {
            lines.push(String::new());
            col = 0;
        } else {
            lines.last_mut().unwrap().push_str(g);
            col += cells;
        }
    }
    if cursor == text.len() {
        if col == width {
            lines.push(String::new());
            col = 0;
        }
        position = (lines.len() - 1, col);
    }
    (lines, position.0, position.1)
}

fn diagram_panels(frame: &mut Frame, app: &App, view: &mut View, area: Rect, diagram: u16) {
    let gutter = area.width >= 56;
    let inner = area.inner(Margin {
        horizontal: if gutter { 5 } else { 0 },
        vertical: 0,
    });
    let status_height = diagram / 2;
    // The title uses the top border. Each open log needs one more row for its bottom border.
    let rows = inner.height - diagram - 2;
    let coder_rows = match (view.coder.open, view.reviewer.open) {
        (true, true) => rows / 2,
        (true, false) => rows,
        _ => 0,
    };
    let reviewer_rows = if view.reviewer.open {
        rows - coder_rows
    } else {
        0
    };
    let log_height = |extra: u16| Length((1 + extra).min(MAX_LOG_ROWS + 2));
    let [coder, coder_log, handoff, reviewer, reviewer_log, _] = Layout::vertical([
        Length(status_height),
        log_height(coder_rows),
        Length(diagram % 2),
        Length(status_height),
        log_height(reviewer_rows),
        Min(0),
    ])
    .areas(inner);
    for (role, panel, log) in [
        (Coder, coder, coder_log),
        (Reviewer, reviewer, reviewer_log),
    ] {
        let session = app.agent(role);
        if panel.height == 3 {
            frame.render_widget(agent_panel(name(role), session, panel), panel);
        } else {
            // A one-row log uses its only row for output, so move its indicators here.
            let state = view.log(role);
            let indicators = if state.open && log.height == 1 {
                match (view.raw, state.scroll.top.is_some()) {
                    (true, true) => " raw paused",
                    (true, false) => " raw",
                    (false, true) => " paused",
                    (false, false) => "",
                }
            } else {
                ""
            };
            small_agent(
                frame,
                session,
                role,
                panel,
                view.focus == Focus::Log(role),
                indicators,
            );
        }
        log_panel(frame, app, view, role, log);
    }
    let down = if app.reviewer.state == AgentState::Running {
        ACCENT
    } else {
        MUTED
    };
    let back = if app.workflow.status == WorkflowStatus::Revising
        && app.coder.state == AgentState::Running
    {
        WARN
    } else {
        MUTED
    };
    let handoff = if view.coder.open && coder_log.height >= 3 && handoff.is_empty() {
        Rect::new(coder_log.x, coder_log.bottom() - 1, coder_log.width, 1)
    } else {
        handoff
    };
    frame.render_widget(Line::from("▼").centered().fg(down), handoff);
    if !gutter || status_height < 3 {
        return;
    }
    let buf = frame.buffer_mut();
    let x = area.x + 1;
    buf.set_string(x, coder.y + 1, "┏━━▶", back);
    for y in coder.y + 2..=reviewer.y {
        buf.set_string(x, y, "┃", back);
    }
    buf.set_string(x, reviewer.y + 1, "┗━━━", back);
}

fn agent_panel(title: &str, session: &AgentSession, area: Rect) -> Paragraph<'static> {
    Paragraph::new(format!(
        " {}",
        clip(&session.activity, area.width.saturating_sub(4))
    ))
    .block(session_block(title, session, area.width))
}

pub(crate) fn session_block(title: &str, session: &AgentSession, width: u16) -> Block<'static> {
    let (label, color) = state(session);
    let active = session.state == AgentState::Running;
    let mut block = Block::bordered()
        .border_style(if active { ACCENT } else { MUTED })
        .title(Line::from(vec![
            format!(" {}  ", title.trim())
                .fg(if active { ACCENT } else { Color::Reset })
                .bold(),
            label.fg(color),
            format!("  {} ", session.timer.label()).fg(Color::Gray),
        ]));
    if let Some(usage) = usage_summary(session, width.saturating_sub(2)) {
        block = block.title_bottom(Line::from(usage).right_aligned().fg(Color::Gray));
    }
    block
}

fn small_agent(
    frame: &mut Frame,
    session: &AgentSession,
    role: AgentRole,
    area: Rect,
    selected: bool,
    indicators: &str,
) {
    let (label, color) = state(session);
    let branch = if role == Coder { "├" } else { "└" };
    let marker = if selected { "▶" } else { " " };
    let mut line = Line::from(format!("{marker}{branch} {:8} ", name(role)).bold());
    let mut status = label.as_str();
    if line.width() + Span::raw(status).width() + indicators.len() > area.width as usize {
        status = status.split_whitespace().next().unwrap_or(status);
    }
    line.push_span(status.fg(color));
    line.push_span(indicators.fg(WARN).bold());
    let timer = format!("  {}", session.timer.label());
    if line.width() + timer.len() <= area.width as usize {
        line.push_span(timer);
    }
    if area.height == 1 && area.width > 35 {
        line.push_span(format!("  {}", session.activity));
    }
    frame.render_widget(line, area);
    if area.height >= 2 {
        frame.render_widget(
            Line::from(format!("   {}", clip(&session.activity, area.width - 3))),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
    }
}

fn tree(frame: &mut Frame, app: &App, view: &mut View, area: Rect) {
    let role = view.role(app);
    let [list, log] = if area.width >= 78 {
        Layout::horizontal([Length(32), Min(1)]).areas(area)
    } else {
        Layout::vertical([Length(3), Min(3)]).areas(area)
    };
    let [title, agents] = Layout::vertical([Length(1), Length(2)]).areas(list);
    frame.render_widget(
        Line::from(format!(" ▼ {}", status(app).0)).cyan().bold(),
        title,
    );
    let [coder, reviewer] = Layout::vertical([Length(1), Length(1)]).areas(agents);
    small_agent(frame, &app.coder, Coder, coder, role == Coder, "");
    small_agent(
        frame,
        &app.reviewer,
        Reviewer,
        reviewer,
        role == Reviewer,
        "",
    );
    log_panel(frame, app, view, role, log);
}

fn log_panel(frame: &mut Frame, app: &App, view: &mut View, role: AgentRole, area: Rect) {
    let session = app.agent(role);
    let focused = view.focus == Focus::Log(role);
    let (label, count) = if view.raw {
        ("raw", session.raw.len())
    } else {
        ("log", session.logs.len())
    };
    let raw = view.raw;
    let log = view.log(role);
    let paused = if log.scroll.top.is_some() {
        " · paused"
    } else {
        ""
    };
    let color = if focused { ACCENT } else { Color::Reset };
    let title = if view.mode == Mode::Dashboard {
        let arrow = if log.open { "▾" } else { "▸" };
        let mut title = Line::from(format!(" {arrow} {} {label}", name(role)).fg(color));
        let startup = !log.open
            && app.workflow.status == WorkflowStatus::Idle
            && app.workflow.request.is_none();
        let missing = if startup {
            app.missing_default(role)
        } else {
            None
        };
        if missing.is_some() {
            // Reserve the warning before the count and the potentially long saved ID.
            let builtin = " ! built-in fallback";
            let warning = if title.width() + builtin.len() <= area.width as usize
                && app.assignments.selected(role).1 == Source::Builtin
            {
                builtin
            } else {
                " ! fallback"
            };
            title.push_span(warning.fg(WARN).bold());
        }
        title.push_span(paused.fg(color));
        let entries = format!(" ({count})");
        if title.width() + entries.len() <= area.width as usize {
            title.push_span(entries.fg(MUTED));
        }
        if let Some(id) = missing {
            let detail = format!(" · missing {id:?}").fg(WARN);
            if title.width() + detail.width() <= area.width as usize {
                title.push_span(detail);
            }
        } else if startup
            && let Some(LogEntry::Text(warning)) = session.logs.last()
            && warning.starts_with("! ")
        {
            title.push_span(format!(" · {warning}").fg(WARN));
        }
        if !log.open {
            frame.render_widget(title, area);
            return;
        }
        title.push_span(" ");
        title
    } else {
        Line::from(format!(" {} {label}{paused} ", name(role)).fg(color))
    };
    // Always leave at least one output row on very short dashboards.
    let mut block = Block::default().border_style(if focused { ACCENT } else { MUTED });
    let mut borders = Borders::LEFT | Borders::RIGHT;
    if area.height >= 2 {
        borders |= Borders::TOP;
        block = block.title(title);
    }
    if area.height >= 3 {
        borders |= Borders::BOTTOM;
    }
    let block = block.borders(borders);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    draw_log_rows(frame, view.log_mut(role), session, role, raw, inner);
}

fn draw_log_rows(
    frame: &mut Frame,
    log: &mut LogView,
    session: &AgentSession,
    role: AgentRole,
    raw: bool,
    inner: Rect,
) {
    let (count, first) = if raw {
        (session.raw.len(), session.first_raw)
    } else {
        (session.logs.len(), session.first_log)
    };
    if count == 0 {
        let hint = if role == Coder {
            "Waiting for a request"
        } else {
            "Waiting for review"
        };
        frame.render_widget(Line::from(hint).dark_gray(), inner);
        return;
    }
    if log.width != inner.width || log.raw != raw || log.first != first || log.starts.len() != count
    {
        log.width = inner.width;
        log.raw = raw;
        log.first = first;
        log.starts.clear();
        log.rows.clear();
        for index in 0..count {
            log.starts.push(log.rows.len());
            let entry = if raw {
                &session.raw[index]
            } else {
                match &session.logs[index] {
                    LogEntry::Text(text) => text,
                    LogEntry::Review(record) => {
                        log.rows.extend(review_rows(record, inner.width));
                        if let Ok(review) = &record.result
                            && review.verdict == "PASS"
                            && review.findings.is_empty()
                        {
                            log.rows.push(Line::from("✓ No issues found").green());
                        }
                        continue;
                    }
                }
            };
            let color = if entry.contains("  ! ") || entry.starts_with("ERROR:") {
                WARN
            } else if entry.contains("  → ") || entry.contains("  ↩ ") {
                ACCENT
            } else {
                Color::Reset
            };
            let lines = wrap(entry, inner.width, usize::MAX).0;
            log.rows
                .extend(lines.into_iter().map(|line| Line::from(line).fg(color)));
        }
        log.restore();
    }
    draw_rows(frame, &log.rows, inner, &mut log.scroll);
}

pub(crate) fn draw_rows(
    frame: &mut Frame,
    rows: &[Line<'static>],
    area: Rect,
    scroll: &mut Scroll,
) {
    let height = area.height as usize;
    scroll.page = height.saturating_sub(1).max(1);
    scroll.max = rows.len().saturating_sub(height);
    let start = scroll.top.unwrap_or(scroll.max).min(scroll.max);
    let end = (start + height).min(rows.len());
    frame.render_widget(Paragraph::new(rows[start..end].to_vec()), area);
}

const HELP: &str = "Prompt
  Enter       Message Planner or enqueue (Direct Queue)
  Ctrl+T      Toggle [Planner] / [Direct Queue]
  ← →         Move cursor · Home / End jump
  ↑ ↓         Recall requests or restore draft
  Backspace / Delete   Remove character

Workflow
  Ctrl+C      Cancel planner or worker, quit when idle
              The footer names the one it cancels
  F2          Recheck completed task with Git baseline
              Otherwise review only the current diff
  F3          Send pending findings back to coder
  F6          Task, review history and workspace totals
  F7          Browse, edit and assign profiles
  F8          Open task queue (pause, edit, reorder, recover)

Planner (reads code, never edits)
  Enter       Open full-size chat from the Planner pane
  PgUp / PgDn Scroll the full-size chat
  Ctrl+E      Send the draft to the task queue
  F7          Pick profiles for the draft
  Ctrl+N      New idea: clear chat and draft

Navigation
  Tab / Shift+Tab   Cycle focus (Prompt, Planner, Queue, Logs)
  Space       Open or hide log (up to 14 rows)
  ← / →       Close / open focused log
  Enter       Open Queue or full screen / restore log
  ↑ ↓         Scroll focused log or select in tree
  PgUp / PgDn Scroll a page
  Home / End  Oldest / follow latest
  F4          Toggle raw Codex output
              From Details, open raw reviewer output
  F5          Toggle task tree
  Esc         Back, then quit from prompt
  F1          Help · ? outside the prompt";

fn review_rows(record: &ReviewRecord, width: u16) -> Vec<Line<'static>> {
    let (icon, color) = match &record.result {
        Ok(review) if review.verdict == "PASS" => ("✓", Color::Green),
        Ok(_) => ("!", WARN),
        Err(_) => ("×", Color::LightRed),
    };
    let scope = match record.scope {
        ReviewScope::Task => "Task",
        ReviewScope::Diff => "Diff",
    };
    let title = format!(
        "{icon} {scope} review #{} · {}",
        record.number, record.elapsed
    );
    let mut rows = wrap(&title, width, usize::MAX)
        .0
        .into_iter()
        .map(|line| Line::from(line).fg(color).bold())
        .collect::<Vec<_>>();
    let review = match &record.result {
        Ok(review) => review,
        Err(reason) => {
            let message = format!("No verdict accepted. {reason}.");
            rows.extend(
                wrap(&message, width, usize::MAX)
                    .0
                    .into_iter()
                    .map(|line| Line::from(line).fg(color)),
            );
            return rows;
        }
    };
    let json = serde_json::to_string_pretty(review).expect("review contains only strings");
    for line in json.lines() {
        let value_color = if line.starts_with("  \"verdict\"") {
            color
        } else {
            Color::Reset
        };
        for (index, part) in wrap(line, width, usize::MAX).0.into_iter().enumerate() {
            if index == 0
                && let Some((key, value)) = part.split_once(": ")
            {
                rows.push(Line::from(vec![
                    format!("{key}: ").fg(ACCENT),
                    value.to_owned().fg(value_color),
                ]));
            } else {
                rows.push(Line::from(part).fg(value_color));
            }
        }
    }
    rows
}

fn details(frame: &mut Frame, app: &App, view: &mut View, area: Rect) {
    let (title, text) = if view.mode == Mode::Help {
        (" Keyboard shortcuts ", HELP.to_owned())
    } else {
        let mut outcome = status(app).0.to_owned();
        if let Some(reason) = &app.workflow.notice {
            outcome.push_str(&format!("\n{reason}"));
        }
        if let Some(diff) = diff_label(app) {
            outcome.push_str(&format!("\n\n{diff}"));
        }
        if let Some(DiffReview::Invalid(reason) | DiffReview::Changes(reason)) = &app.workflow.diff
        {
            outcome.push_str(&format!("\n{reason}"));
        }
        (
            " Task details ",
            format!(
                "{outcome}\n\nRequest\n{}",
                app.workflow
                    .request
                    .as_deref()
                    .unwrap_or("No coding request yet"),
            ),
        )
    };
    let block = Block::bordered().title(title).border_style(ACCENT);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut rows = wrap(&text, inner.width, usize::MAX)
        .0
        .into_iter()
        .map(Line::raw)
        .collect::<Vec<_>>();
    if view.mode == Mode::Details {
        let history = &app.workflow.history;
        if !history.is_empty() {
            rows.push(Line::default());
            rows.push(Line::from("Review history").cyan().bold());
            for record in history {
                rows.push(Line::default());
                rows.extend(review_rows(record, inner.width));
            }
        }
        let tokens = app.session_tokens;
        let totals = format!(
            "\nWorkspace · {}\n{}\n\nSession tokens\n{} input ({} cached) · {} output\n{} total",
            view.workspace.project,
            view.workspace.changes,
            tokens.input,
            tokens.cached_input,
            tokens.output,
            tokens.input + tokens.output
        );
        rows.extend(
            wrap(&totals, inner.width, usize::MAX)
                .0
                .into_iter()
                .map(Line::raw),
        );
    }
    draw_rows(frame, &rows, inner, &mut view.details);
}

fn usage_summary(session: &AgentSession, max_width: u16) -> Option<String> {
    let process = session.process.map(|process| {
        let mib = process.rss_kib / 1024;
        let memory = if mib >= 1024 {
            format!("{:.1} GB", process.rss_kib as f64 / (1024.0 * 1024.0))
        } else {
            format!("{mib} MB")
        };
        format!("CPU {:.0}% · {memory}", process.cpu_percent)
    });
    let tokens = Some(session.tokens).filter(|tokens| *tokens != TokenUsage::default());
    let full_tokens = tokens.map(|tokens| {
        format!(
            "{} in ({} cached) · {} out",
            compact(tokens.input),
            compact(tokens.cached_input),
            compact(tokens.output)
        )
    });
    let short_tokens = tokens.map(|tokens| {
        format!(
            "{} in · {} out",
            compact(tokens.input),
            compact(tokens.output)
        )
    });

    [
        [&process, &full_tokens],
        [&process, &short_tokens],
        [&process, &None],
        [&None, &short_tokens],
    ]
    .into_iter()
    .map(|parts| parts.into_iter().flatten().cloned().collect::<Vec<_>>())
    .filter(|parts| !parts.is_empty())
    .map(|parts| format!(" {} ", parts.join(" │ ")))
    .find(|summary| summary.chars().count() <= usize::from(max_width))
}

fn compact(n: u64) -> String {
    let thousands = (n as f64 / 100.0).round() / 10.0;
    if n < 1_000 {
        n.to_string()
    } else if thousands < 1_000.0 {
        format!("{thousands:.1}k")
    } else {
        format!("{:.1}M", n as f64 / 1e6)
    }
}

#[cfg(test)]
#[path = "tests/ui_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/dashboard_tests.rs"]
mod dashboard_tests;
