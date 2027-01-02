use crate::{
    app::App,
    planner::{ChatEntry, PlannerSession},
    ui::{ACCENT, MUTED, WARN, clip, draw_rows, session_block, state, wrap},
    view::{Focus, LogView, Mode, View},
};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Stylize},
    text::Line,
    widgets::Block,
};

/// Returns the pane height that shows the whole chat, or one row before planning starts.
pub fn wanted_height(app: &App, view: &mut View, width: u16) -> u16 {
    let planner = &app.planner;
    if is_empty(planner) {
        return 1;
    }
    prepare(planner, &mut view.planner, width.saturating_sub(2));
    let rows = view.planner.rows.len() + status_lines(planner, width).len() + 2;
    rows.min(u16::MAX.into()) as u16
}

pub fn is_empty(planner: &PlannerSession) -> bool {
    planner.chat.is_empty() && planner.draft.is_none() && !planner.is_running()
}

pub fn draw(frame: &mut Frame, app: &App, view: &mut View, area: Rect) {
    let planner = &app.planner;
    let focused = view.mode == Mode::Planner || view.focus == Focus::Planner;
    if area.height < 3 {
        let row = Rect { height: 1, ..area };
        frame.render_widget(summary(app, focused, area.width), row);
        return;
    }
    let paused = view.planner.scroll.top.is_some();
    let mut block: Block = session_block("Planner", &planner.agent, area.width);
    if focused {
        block = block.border_style(ACCENT);
    }
    if paused {
        block = block.title(" paused ".fg(WARN));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // The chat always keeps one row. The draft line comes first, so it outlasts the activity.
    let mut status = status_lines(planner, inner.width);
    status.truncate(inner.height.saturating_sub(1).into());
    let [chat, info] = Layout::vertical([Min(1), Length(status.len() as u16)]).areas(inner);
    if planner.chat.is_empty() {
        let hint = "Describe an idea. The Planner reads the code and drafts a task.";
        frame.render_widget(Line::from(clip(hint, chat.width)).dark_gray(), chat);
    } else {
        prepare(planner, &mut view.planner, chat.width);
        let log = &mut view.planner;
        draw_rows(frame, &log.rows, chat, &mut log.scroll);
    }
    for (line, row) in status.into_iter().zip(info.rows()) {
        frame.render_widget(line, row);
    }
}

fn status_lines(planner: &PlannerSession, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![];
    if let Some(draft) = &planner.draft {
        let profiles = format!(" · {} / {}", draft.coder_profile, draft.reviewer_profile);
        let label = format!("Draft ready: {:?}", draft.spec.title);
        let text = if Line::raw(&label).width() + Line::raw(&profiles).width() <= width.into() {
            label + &profiles
        } else {
            clip(&label, width)
        };
        lines.push(Line::from(text).fg(Color::Green).bold());
    }
    if planner.is_running() {
        lines.push(Line::from(clip(&planner.agent.activity, width)).fg(MUTED));
    }
    lines
}

fn summary(app: &App, focused: bool, width: u16) -> Line<'static> {
    let planner = &app.planner;
    let marker = if focused { "▶" } else { " " };
    let (label, color) = state(&planner.agent);
    // The smallest dashboard has no notice row while the Planner has focus.
    let notice = app.prompt_notice.as_deref().filter(|_| focused);
    let detail = if let Some(notice) = notice.filter(|_| app.has_planner_notice()) {
        format!("! {notice}")
    } else if planner.is_running() {
        format!("{label} · {}", planner.agent.activity)
    } else if let Some(draft) = &planner.draft {
        format!("Draft ready: {:?}", draft.spec.title)
    } else if let Some(entry) = planner.chat.last() {
        match entry {
            ChatEntry::User(text) | ChatEntry::Planner(text) => text.clone(),
            ChatEntry::Notice(text) => format!("! {text}"),
            ChatEntry::Draft(spec) => spec.title.clone(),
            ChatEntry::Queued(id, title) => format!("Queued task #{id}: {title}"),
        }
    } else {
        "· Enter opens the chat".into()
    };
    let line = Line::from(clip(&format!("{marker}Planner {detail}"), width));
    if planner.is_running() {
        line.fg(color)
    } else {
        line.fg(if focused { ACCENT } else { MUTED })
    }
}

fn prepare(planner: &PlannerSession, log: &mut LogView, width: u16) {
    if log.first != planner.generation {
        log.reset();
    }
    if log.width == width
        && log.first == planner.generation
        && log.starts.len() == planner.chat.len()
    {
        return;
    }
    log.width = width;
    log.first = planner.generation;
    log.starts.clear();
    log.rows.clear();
    for entry in &planner.chat {
        log.starts.push(log.rows.len());
        let (text, color) = match entry {
            ChatEntry::User(text) => (format!("You: {text}"), ACCENT),
            ChatEntry::Planner(text) => (format!("Planner: {text}"), Color::Reset),
            ChatEntry::Notice(text) => (format!("! {text}"), WARN),
            ChatEntry::Queued(id, title) => (format!("✓ Queued task #{id}: {title}"), Color::Green),
            ChatEntry::Draft(spec) => {
                let mut text = format!("Draft: {}\n{}", spec.title, spec.goal);
                for item in &spec.acceptance_criteria {
                    text.push_str(&format!("\n- {item}"));
                }
                (text, Color::Green)
            }
        };
        let rows = wrap(&text, width, usize::MAX).0;
        log.rows
            .extend(rows.into_iter().map(|row| Line::from(row).fg(color)));
    }
    log.restore();
}
