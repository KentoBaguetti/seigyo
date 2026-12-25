use super::*;
use crate::{event::AgentEvent::*, view::Action};
use crossterm::event::{KeyCode::*, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};

fn screen(app: &App, view: &mut View, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| draw(f, app, view)).unwrap();
    let b = terminal.backend().buffer();
    let rows = (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    if std::env::var_os("SEIGYO_DUMP").is_some() {
        println!("{rows}");
    }
    rows
}

fn sample() -> (App, View) {
    let mut app = App::new();
    let mut view = View::default();
    view.workspace.project = "seigyo / design/ui".into();
    view.workspace.changes = "3 tracked +18 −4".into();
    app.submit(
        "Fix the parser and test empty input".into(),
        Some("abc".into()),
    );
    app.on_event(Coder, Started);
    app.on_event(Coder, ThreadStarted("coder".into()));
    app.on_event(Coder, Activity("✓ cargo test".into()));
    app.on_event(Coder, Activity("Updated src/parser.rs".into()));
    app.on_event(
        Coder,
        TokensUsed(TokenUsage {
            input: 3000,
            cached_input: 500,
            output: 600,
        }),
    );
    app.on_event(Coder, Completed);
    app.on_event(Reviewer, Started);
    app.on_event(Reviewer, Activity("› Running git diff abc".into()));
    (app, view)
}

fn key(code: crossterm::event::KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn active_and_stopped_states_have_distinct_shortcuts_and_pinned_findings() {
    let (mut app, mut view) = sample();
    let active = screen(&app, &mut view, 80, 24);
    for label in [
        "Reviewing",
        "Ctrl+C Cancel",
        "3.6k session tokens",
        "Fix the parser",
        "git diff abc",
    ] {
        assert!(active.contains(label), "{label}");
    }
    assert!(!active.contains("F2 Review"));
    assert_eq!(view.key(key(F(2)), &app), None);
    assert_eq!(
        view.key(KeyEvent::new(Char('c'), KeyModifiers::CONTROL), &app),
        Some(Action::Cancel)
    );
    app.revision_count = MAX_REVIEW_COUNT;
    app.on_event(Reviewer,ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"Missing test for empty input. Add it to tests/parser.rs."}"#.into()));
    app.on_event(Reviewer, Completed);
    for (w, h) in [(80, 24), (60, 19), (100, 28)] {
        let stopped = screen(&app, &mut view, w, h);
        for label in [
            "Changes still requested",
            "Missing test",
            "F3 Revise",
            "F6 Details",
        ] {
            assert!(stopped.contains(label), "{label}");
        }
    }
    view.key(key(F(6)), &app);
    assert!(screen(&app, &mut view, 60, 19).contains("tests/parser.rs"));
    assert_eq!(view.key(key(F(3)), &app), Some(Action::Revise));
}

#[test]
fn scroll_expand_switch_raw_tree_help_and_return() {
    let (mut app, mut view) = sample();
    for i in 0..40 {
        app.coder.log(&format!("event {i:02}"));
    }
    app.on_event(Coder, Raw("raw record".into()));
    view.key(key(Tab), &app);
    assert!(screen(&app, &mut view, 80, 24).contains("event 39"));
    view.key(key(Home), &app);
    assert!(!screen(&app, &mut view, 80, 24).contains("event 39"));
    view.key(key(End), &app);
    view.key(key(Enter), &app);
    let expanded = screen(&app, &mut view, 80, 24);
    assert!(expanded.contains("event 39") && !expanded.contains("Reviewer log"));
    view.key(key(F(4)), &app);
    assert!(screen(&app, &mut view, 80, 24).contains("raw record"));
    view.key(key(F(5)), &app);
    view.key(key(Down), &app);
    assert!(screen(&app, &mut view, 90, 20).contains("Reviewer raw"));
    view.key(key(F(1)), &app);
    assert!(screen(&app, &mut view, 80, 28).contains("Keyboard shortcuts"));
    view.key(key(Esc), &app);
    view.key(key(Esc), &app);
    assert_eq!(view.focus, Focus::Prompt);
    assert_eq!(view.mode, Mode::Dashboard);
}

#[test]
fn prompt_wraps_wide_cells_and_keeps_full_row_cursor_visible() {
    assert_eq!(
        wrap("a猫b", 2, 1),
        (vec!["a".into(), "猫".into(), "b".into()], 1, 0)
    );
    assert_eq!(
        wrap("e\u{301}x", 2, 4),
        (vec!["e\u{301}x".into(), "".into()], 1, 0)
    );
    let mut view = View::default();
    view.editor.insert(&"x".repeat(78));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| draw(f, &App::new(), &mut view)).unwrap();
    let pos = terminal.get_cursor_position().unwrap();
    assert_eq!((pos.x, pos.y), (1, 20));
}

#[test]
fn extra_height_keeps_log_rows_and_tiny_terminals_recover() {
    let (app, mut view) = sample();
    view.focus = Focus::Log(Coder);
    for (w, h) in [
        (1, 1),
        (28, 10),
        (32, 12),
        (60, 19),
        (80, 27),
        (80, 28),
        (120, 40),
    ] {
        let text = screen(&app, &mut view, w, h);
        if h >= 19 {
            assert!(text.contains("Coder log"));
        }
        if h >= 27 {
            assert!(view.coder.scroll.page >= 10);
        }
    }
}

#[test]
fn log_height_does_not_shrink_at_breakpoints() {
    let (mut app, mut view) = sample();
    app.notice = Some("Missing coverage. ".repeat(10));
    let mut last = 0;
    for height in 18..=32 {
        screen(&app, &mut view, 80, height);
        let rows = view.coder.scroll.page + 1;
        assert!(rows >= last, "lost rows at height {height}");
        last = rows;
    }
}

#[test]
fn draft_cannot_submit_until_idle_and_session_totals_survive_new_tasks() {
    let (mut app, mut view) = sample();
    view.editor.insert("Next?");
    assert_eq!(view.key(key(Enter), &app), None);
    app.on_event(Reviewer, Cancelled);
    assert_eq!(
        view.key(key(Enter), &app),
        Some(Action::Submit("Next?".into()))
    );
    app.submit("Next?".into(), None);
    assert_eq!(app.coder.tokens, TokenUsage::default());
    assert_eq!(app.session_tokens.input, 3000);
    assert_eq!(app.session_tokens.output, 600);
    app.on_event(Coder, Completed);
    let screen = screen(&app, &mut view, 80, 24);
    assert!(screen.contains("No Git starting commit"));
    assert!(screen.contains("Needs attention"));
}
