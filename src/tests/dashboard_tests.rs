use super::*;
use crate::{app::Action, event::AgentEvent::*};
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
    submit(
        &mut app,
        "Fix the parser and test empty input".into(),
        Some("abc".into()),
    );
    send(&mut app, Coder, Started);
    send(&mut app, Coder, ThreadStarted("coder".into()));
    send(&mut app, Coder, Activity("✓ cargo test".into()));
    send(&mut app, Coder, Activity("Updated src/parser.rs".into()));
    send(
        &mut app,
        Coder,
        TokensUsed(TokenUsage {
            input: 3000,
            cached_input: 500,
            output: 600,
        }),
    );
    send(&mut app, Coder, Completed);
    send(&mut app, Reviewer, Started);
    send(
        &mut app,
        Reviewer,
        Activity("› Running git diff abc".into()),
    );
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
    assert!(view.key(key(F(2)), &app).is_none());
    assert!(matches!(
        view.key(KeyEvent::new(Char('c'), KeyModifiers::CONTROL), &app),
        Some(Action::CancelOrQuit(_))
    ));
    app.workflow.revision_count = MAX_REVIEW_COUNT;
    send(&mut app,Reviewer,ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"Missing test for empty input. Add it to tests/parser.rs."}"#.into()));
    send(&mut app, Reviewer, Completed);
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
    assert!(matches!(
        view.key(key(F(3)), &app),
        Some(Action::ManualRevision)
    ));
}

#[test]
fn logs_open_independently_under_their_agents_and_preserve_the_draft() {
    for (w, h) in [(60, 19), (80, 24), (120, 40)] {
        let (mut app, mut view) = sample();
        app.coder.log("coder-only");
        app.reviewer.log("reviewer-only");
        for code in [Char('a'), Char('b'), Left, Char(' '), Right] {
            app.update(view.key(key(code), &app).unwrap());
        }
        let closed = screen(&app, &mut view, w, h);
        assert!(closed.contains("Tab Logs"));
        assert!(!closed.contains("coder-only") && !closed.contains("reviewer-only"));
        let pos = |text| closed.lines().position(|line| line.contains(text)).unwrap();
        assert_eq!(pos(" Coder  ") + 3, pos("▸ Coder log"));
        assert_eq!(pos(" Reviewer  ") + 3, pos("▸ Reviewer log"));

        view.key(key(Tab), &app);
        assert_eq!(view.focus, Focus::Planner);
        view.key(key(Tab), &app);
        assert_eq!(view.focus, Focus::Queue);
        view.key(key(Tab), &app);
        assert!(screen(&app, &mut view, w, h).contains("Space Open"));
        view.key(key(Char(' ')), &app);
        let coder = screen(&app, &mut view, w, h);
        assert!(coder.contains("coder-only") && !coder.contains("reviewer-only"));
        assert!(coder.contains("Space Hide"));
        view.key(key(Tab), &app);
        view.key(key(Right), &app);
        let both = screen(&app, &mut view, w, h);
        assert!(
            both.contains("coder-only") && both.contains("reviewer-only"),
            "{both}"
        );
        let reviewer_status = both
            .lines()
            .find(|line| line.contains("Reviewer") && line.contains("Running"))
            .unwrap();
        assert!(both.find("coder-only").unwrap() < both.find(reviewer_status).unwrap());
        assert!(both.find("reviewer-only").unwrap() > both.find("▾ Reviewer log").unwrap());
        view.key(key(BackTab), &app);
        view.key(key(Left), &app);
        view.key(key(Enter), &app);
        assert!(screen(&app, &mut view, w, h).contains("coder-only"));
        view.key(key(Esc), &app);
        let reviewer = screen(&app, &mut view, w, h);
        assert!(!reviewer.contains("coder-only") && reviewer.contains("reviewer-only"));
        view.key(key(Tab), &app);
        view.key(key(Char(' ')), &app);
        view.key(key(Esc), &app);
        assert_eq!(app.input.text(), "a b");
        let restored = screen(&app, &mut view, w, h);
        assert!(restored.contains("▸ Coder log") && restored.contains("▸ Reviewer log"));
        assert!(!restored.contains("coder-only") && !restored.contains("reviewer-only"));
        assert_eq!(view.focus, Focus::Prompt);
    }
}

#[test]
fn hiding_logs_makes_room_for_a_longer_draft_without_losing_it() {
    let mut app = App::new();
    let mut view = View::default();
    let draft = "first\nsecond\nthird\nfourth\nfifth\nsixth\nseventh\neighth";
    app.input.insert(draft);
    let closed = screen(&app, &mut view, 80, 24);
    assert!(closed.contains("first") && closed.contains("eighth"));
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    for _ in 0..2 {
        view.key(key(Tab), &app);
        view.key(key(Char(' ')), &app);
    }
    let open = screen(&app, &mut view, 80, 24);
    assert!(!open.contains("first") && open.contains("eighth"));
    assert_eq!(app.input.text(), draft);
}

#[test]
fn outlined_logs_show_at_most_fourteen_rows_and_scroll_independently() {
    let mut app = App::new();
    let mut view = View::default();
    for i in 0..40 {
        app.coder.log(&format!("code-{i:02}"));
        app.reviewer.log(&format!("review-{i:02}"));
    }
    let check_box = |screen: &str, label: &str, prefix: &str| {
        let mut lines = screen
            .lines()
            .map(|line| line.trim().trim_start_matches('┃').trim_start())
            .skip_while(|line| !line.contains(label));
        let title = lines.next().unwrap();
        assert!(title.starts_with('┌') && title.ends_with('┐'));
        for _ in 0..14 {
            let row = lines.next().unwrap();
            assert!(
                row.starts_with('│') && row.contains(prefix) && row.ends_with('│'),
                "{row}"
            );
        }
        let bottom = lines.next().unwrap();
        assert!(bottom.starts_with('└') && bottom.ends_with('┘'));
    };
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    view.key(key(Right), &app);
    let single = screen(&app, &mut view, 80, 60);
    check_box(&single, "▾ Coder log", "code-");
    assert!(single.contains("code-26") && !single.contains("code-25"));
    view.key(key(Tab), &app);
    view.key(key(Right), &app);
    let both = screen(&app, &mut view, 80, 60);
    check_box(&both, "▾ Coder log", "code-");
    check_box(&both, "▾ Reviewer log", "review-");
    view.key(key(Up), &app);
    let paused = screen(&app, &mut view, 80, 60);
    assert!(paused.contains("review-25") && !paused.contains("review-39"));
    assert!(paused.contains("code-39") && !paused.contains("code-25"));
    view.key(key(PageUp), &app);
    assert!(screen(&app, &mut view, 80, 60).contains("review-12"));
    view.key(key(Home), &app);
    assert!(screen(&app, &mut view, 80, 60).contains("review-00"));
    view.key(key(End), &app);
    assert_eq!(screen(&app, &mut view, 80, 60), both);
    view.key(key(Enter), &app);
    let full = screen(&app, &mut view, 80, 60);
    assert!(full.contains("review-00") && full.contains("review-39"));
}

#[test]
fn minimum_dashboard_keeps_both_open_logs_and_findings_visible() {
    let (mut app, mut view) = sample();
    app.workflow.notice = Some("Check tests".into());
    app.coder.log("coder-only");
    app.reviewer.log("reviewer-only");
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    for _ in 0..2 {
        view.key(key(Tab), &app);
        view.key(key(Char(' ')), &app);
    }
    let tiny = screen(&app, &mut view, 28, 10);
    for text in [
        "Coder",
        "Reviewer",
        "coder-only",
        "reviewer-only",
        "Check tests",
        "Space Hide",
    ] {
        assert!(tiny.contains(text), "{text}\n{tiny}");
    }
}

#[test]
fn scroll_expand_switch_raw_tree_help_and_return() {
    let (mut app, mut view) = sample();
    for i in 0..40 {
        app.coder.log(&format!("event {i:02}"));
    }
    send(&mut app, Coder, Raw("raw record".into()));
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    view.key(key(Char(' ')), &app);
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
    let mut app = App::new();
    app.input.insert(&"x".repeat(78));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| draw(f, &app, &mut view)).unwrap();
    let pos = terminal.get_cursor_position().unwrap();
    assert_eq!((pos.x, pos.y), (1, 20));
}

#[test]
fn extra_height_keeps_log_rows_and_tiny_terminals_recover() {
    let (app, mut view) = sample();
    view.focus = Focus::Log(Coder);
    view.coder.open = true;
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
    view.coder.open = true;
    app.workflow.notice = Some("Missing coverage. ".repeat(10));
    let mut last = 0;
    for height in 18..=32 {
        screen(&app, &mut view, 80, height);
        let rows = view.coder.scroll.page + 1;
        assert!(rows >= last, "lost rows at height {height}");
        last = rows;
    }
}

#[test]
fn direct_queue_enqueues_while_busy_and_session_totals_survive_new_tasks() {
    let (mut app, mut view) = sample();
    app.input.insert("Next?");
    assert!(matches!(
        view.key(key(Enter), &app),
        Some(Action::PromptSubmitted)
    ));
    app.update(Action::PromptSubmitted);
    assert_eq!(app.queue.len(), 2);
    assert_eq!(app.queue.tasks()[1].goal, "Next?");
    assert_eq!(app.queue.tasks()[1].status, TaskStatus::Queued);
    send(&mut app, Reviewer, Cancelled);
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    app.queue.resume();
    app.input.insert("Third?");
    assert!(matches!(
        view.key(key(Enter), &app),
        Some(Action::PromptSubmitted)
    ));
    app.update(Action::PromptSubmitted);
    app.update(Action::BaselineCaptured(None));
    assert_eq!(app.coder.tokens, TokenUsage::default());
    assert_eq!(app.session_tokens.input, 3000);
    assert_eq!(app.session_tokens.output, 600);
    send(&mut app, Coder, Completed);
    let screen = screen(&app, &mut view, 80, 24);
    assert!(screen.contains("No Git starting commit"));
    assert!(screen.contains("Needs attention"));
}

fn send(app: &mut App, role: AgentRole, event: crate::event::AgentEvent) {
    app.update(Action::Agent(role, event));
}
fn submit(app: &mut App, text: String, baseline: Option<String>) {
    app.input.insert(&text);
    app.update(Action::PromptSubmitted);
    app.update(Action::BaselineCaptured(baseline));
}

#[test]
fn a_proposed_pass_does_not_look_successful_if_the_process_fails() {
    let (mut app, mut view) = sample();
    let mut decoder = crate::codex::Decoder::new(Reviewer);
    let line = serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":r#"{"verdict":"PASS","findings":""}"#}});
    for event in decoder.decode(&line.to_string()) {
        send(&mut app, Reviewer, event);
    }
    assert!(!screen(&app, &mut view, 100, 30).contains("Review passed"));
    send(&mut app, Reviewer, Failed("Process exited 1".into()));
    let failed = screen(&app, &mut view, 100, 30);
    assert!(failed.contains("Needs attention") && !failed.contains("Review passed"));
}

#[test]
fn resize_warning_blocks_hidden_input_and_launches_until_redrawn() {
    use crossterm::event::Event;
    use ratatui::layout::Size;
    let (mut app, mut view) = sample();
    app.workflow.revision_count = MAX_REVIEW_COUNT;
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"Add tests"}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    assert!(app.can_revise());
    app.input.insert("saved draft");
    let full = Size::new(28, 10);
    let small = Size::new(26, 9);
    assert!(screen(&app, &mut view, 26, 9).contains("Resize"));
    for event in [
        Event::Key(key(Enter)),
        Event::Key(key(F(2))),
        Event::Key(key(F(3))),
        Event::Paste("hidden".into()),
        Event::Key(key(Char('x'))),
        Event::Key(key(Backspace)),
        Event::Resize(28, 10),
    ] {
        assert!(view.event(event, &app, small).is_none());
    }
    assert!(matches!(
        view.event(Event::Key(key(Esc)), &app, small),
        Some(Action::Quit)
    ));
    assert!(view.event(Event::Key(key(Enter)), &app, full).is_none());
    assert!(screen(&app, &mut view, 28, 10).contains("saved draft"));
    for size in [Size::new(27, 10), Size::new(28, 9)] {
        assert!(view.event(Event::Key(key(Enter)), &app, size).is_none());
    }
    for code in [Enter, F(2), F(3)] {
        assert!(view.event(Event::Key(key(code)), &app, full).is_some());
    }
    app.update(Action::ManualRevision);
    screen(&app, &mut view, 26, 9);
    let cancel = Event::Key(KeyEvent::new(Char('c'), KeyModifiers::CONTROL));
    let action = view.event(cancel, &app, small).unwrap();
    assert_eq!(app.update(action), Some(crate::app::Effect::CancelAgent));
    assert_eq!(app.input.text(), "saved draft");
}

#[test]
fn narrow_dashboard_follows_running_reviewer_unless_a_log_is_selected() {
    let mut app = App::new();
    let mut view = View::default();
    submit(&mut app, "Implement export".into(), Some("abc".into()));
    send(&mut app, Coder, Failed("Build failed".into()));
    app.update(Action::ManualReview);
    send(&mut app, Reviewer, Activity("Checking diff now".into()));
    let active = screen(&app, &mut view, 60, 19);
    assert!(active.contains("▸ Reviewer log") && active.contains("▸ Coder log"));
    view.key(key(F(5)), &app);
    let tree = screen(&app, &mut view, 60, 19);
    assert!(tree.contains("Reviewer log") && !tree.contains("Coder log"));
    view.key(key(Esc), &app);
    view.key(key(Esc), &app);
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    send(&mut app, Reviewer, Activity("Still checking".into()));
    view.key(key(Right), &app);
    let dashboard = screen(&app, &mut view, 60, 19);
    assert!(dashboard.contains("▾ Coder log") && dashboard.contains("▸ Reviewer log"));
    view.key(key(F(5)), &app);
    let selected = screen(&app, &mut view, 60, 19);
    assert!(selected.contains("Coder log") && !selected.contains("Reviewer log"));
}

#[test]
fn paused_logs_hold_the_wrapped_row_until_its_entry_expires() {
    for raw in [false, true] {
        let mut app = App::new();
        let mut view = View {
            raw,
            focus: Focus::Log(Coder),
            ..View::default()
        };
        view.key(key(Char(' ')), &app);
        let append = |app: &mut App, i| {
            let text = format!("entry-{i:03}{}continued-{i:03}", " ".repeat(29));
            send(app, Coder, if raw { Raw(text) } else { Activity(text) });
        };
        for i in 0..110 {
            append(&mut app, i);
        }
        screen(&app, &mut view, 40, 24);
        view.key(key(Home), &app);
        for _ in 0..71 {
            view.key(key(Down), &app);
        }
        let before = screen(&app, &mut view, 40, 24);
        assert!(before.contains("continued-045") && !before.contains("entry-045"));
        view.key(key(Left), &app);
        let hidden = screen(&app, &mut view, 40, 24);
        assert!(hidden.contains("paused") && !hidden.contains("continued-045"));
        for i in 110..130 {
            append(&mut app, i);
        }
        view.key(key(Right), &app);
        let after = screen(&app, &mut view, 40, 24);
        let log = |text: &str| {
            text.lines()
                .skip_while(|line| !line.contains("paused"))
                .take(10)
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(log(&after), log(&before));
        if !raw {
            assert!(after.contains("entry-129"));
        }
        for i in 130..150 {
            append(&mut app, i);
        }
        let expired = screen(&app, &mut view, 40, 24);
        assert!(expired.contains("entry-050") && expired.contains("paused"));
        view.key(key(End), &app);
        append(&mut app, 150);
        let live = screen(&app, &mut view, 40, 24);
        assert!(live.contains("continued-150") && !live.contains("paused"));
    }
}

#[test]
fn manual_diff_pass_keeps_failed_request_in_footer_and_details() {
    let mut app = App::new();
    let mut view = View::default();
    submit(&mut app, "Implement export".into(), Some("abc".into()));
    send(&mut app, Coder, Failed("Build error".into()));
    app.update(Action::ManualReview);
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"PASS","findings":""}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    assert_eq!(app.workflow.status, WorkflowStatus::NeedsManualAttention);
    let dashboard = screen(&app, &mut view, 60, 19);
    let footer = dashboard.lines().nth_back(1).unwrap();
    assert!(
        footer.contains("Task failed") && footer.contains("Diff passed"),
        "{footer}"
    );
    view.key(key(F(6)), &app);
    let details = screen(&app, &mut view, 60, 19);
    let body = details
        .split_once("Task details")
        .unwrap()
        .1
        .split_once('└')
        .unwrap()
        .0;
    for label in [
        "Task failed",
        "Implement export",
        "Build error",
        "Diff passed",
    ] {
        assert!(body.contains(label), "{label}");
    }
}

#[test]
fn resize_warning_tracks_diff_review_and_ctrl_c_with_a_saved_draft() {
    use crate::app::Effect;
    use crossterm::event::Event;
    use ratatui::layout::Size;

    let mut app = App::new();
    let mut view = View::default();
    let ctrl_c = Event::Key(KeyEvent::new(Char('c'), KeyModifiers::CONTROL));
    let small = Size::new(26, 9);
    submit(&mut app, "Implement export".into(), Some("abc".into()));
    send(&mut app, Coder, Failed("Build failed".into()));
    app.input.insert("next draft");

    for cancel in [true, false] {
        app.update(Action::ManualReview);
        let busy = screen(&app, &mut view, 26, 9);
        assert!(
            busy.contains("Reviewing diff") && busy.contains("Ctrl+C cancel"),
            "{busy}"
        );
        if cancel {
            let action = view.event(ctrl_c.clone(), &app, small).unwrap();
            assert_eq!(app.update(action), Some(Effect::CancelAgent));
            send(&mut app, Reviewer, Cancelled);
        } else {
            send(
                &mut app,
                Reviewer,
                ReviewReady(r#"{"verdict":"PASS","findings":""}"#.into()),
            );
            send(&mut app, Reviewer, Completed);
        }
        let idle = screen(&app, &mut view, 26, 9);
        let result = if cancel {
            "Diff cancelled"
        } else {
            "Diff passed"
        };
        assert!(
            idle.contains(result) && idle.contains("Task failed"),
            "{idle}"
        );
        assert!(idle.contains("Ctrl+C quit") && !idle.contains("Ctrl+C cancel"));
        assert!(!app.should_quit);
        assert!(screen(&app, &mut view, 60, 19).contains("next draft"));
    }
    screen(&app, &mut view, 26, 9);
    let action = view.event(ctrl_c, &app, small).unwrap();
    app.update(action);
    assert!(app.should_quit);
}

#[test]
fn expanding_a_paused_log_preserves_the_entry_and_wrapped_row() {
    for raw in [false, true] {
        for wrapped in [false, true] {
            let mut app = App::new();
            let mut view = View {
                raw,
                ..View::default()
            };
            for i in 0..110 {
                let mut text = format!("entry-{i:03}");
                if wrapped {
                    text.push_str(&format!("{}continued-{i:03}", " ".repeat(29)));
                }
                send(
                    &mut app,
                    Coder,
                    if raw { Raw(text) } else { Activity(text) },
                );
            }
            view.key(key(Tab), &app);
            view.key(key(Tab), &app);
            view.key(key(Tab), &app);
            view.key(key(Char(' ')), &app);
            screen(&app, &mut view, 40, 24);
            view.key(key(Up), &app);
            let before = screen(&app, &mut view, 40, 24);
            let first = if wrapped {
                "continued-105"
            } else {
                "entry-101"
            };
            assert!(
                before.contains("paused") && before.contains(first),
                "{before}"
            );
            view.key(key(Enter), &app);
            let expanded = screen(&app, &mut view, 80, 24);
            assert!(expanded.contains("paused") && expanded.contains("entry-109"));
            view.key(key(Enter), &app);
            let after = screen(&app, &mut view, 40, 24);
            assert_eq!(after, before, "raw={raw} wrapped={wrapped}");
        }
    }
}

#[test]
fn details_keep_both_task_reviews_after_automatic_revision() {
    let (mut app, mut view) = sample();
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"Add a test"}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    assert!(app.coder.is_running());
    send(&mut app, Coder, Completed);
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"PASS","findings":""}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    view.key(key(F(6)), &app);
    let body = screen(&app, &mut view, 80, 32);
    assert!(body.contains("Review history"));
    let (first, second) = body.split_once("Task review #2").unwrap();
    assert!(first.contains("Task review #1") && first.contains("CHANGES_REQUESTED"));
    assert!(first.contains(r#""findings": "Add a test""#));
    assert!(second.contains(r#""verdict": "PASS""#));
    assert!(second.contains(r#""findings": """#));
    assert!(second.contains("Session tokens"));
}

#[test]
fn clean_log_publishes_one_final_result_after_exit_and_raw_output_stays_unchanged() {
    let (mut app, mut view) = sample();
    view.reviewer.open = true;
    let message = r#"{"verdict":"CHANGES_REQUESTED","findings":"Fix parser"}"#;
    let raw =
        serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":message}})
            .to_string();
    let mut decoder = crate::codex::Decoder::new(Reviewer);
    send(&mut app, Reviewer, Raw(raw.clone()));
    for event in decoder.decode(&raw) {
        send(&mut app, Reviewer, event);
    }
    let pending = screen(&app, &mut view, 100, 32);
    assert!(pending.contains("awaiting exit"));
    assert!(!pending.contains("Fix parser") && !pending.contains("Task review #"));
    send(&mut app, Reviewer, decoder.final_message().unwrap());
    assert!(!screen(&app, &mut view, 100, 32).contains("Task review #"));
    send(&mut app, Reviewer, Completed);
    assert!(app.coder.is_running());
    view.key(key(BackTab), &app);
    view.key(key(Enter), &app);
    let clean = screen(&app, &mut view, 100, 32);
    assert_eq!(clean.matches("Fix parser").count(), 1);
    assert_eq!(clean.matches("Task review #1").count(), 1);
    assert!(clean.contains(r#""verdict": "CHANGES_REQUESTED""#));
    assert!(clean.contains(r#""findings": "Fix parser""#));
    assert!(clean.find("Task review #1").unwrap() < clean.find("Returned to coder").unwrap());
    view.key(key(F(4)), &app);
    let raw_screen = screen(&app, &mut view, 160, 32);
    assert!(raw_screen.contains(&raw) && !raw_screen.contains("Task review #"));
    assert_eq!(app.reviewer.raw, [raw]);
}

#[test]
fn diff_review_is_labelled_and_invalid_retry_does_not_publish_a_pass() {
    let mut app = App::new();
    let mut view = View::default();
    view.reviewer.open = true;
    app.update(Action::ManualReview);
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"PASS","findings":""}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    let passed = screen(&app, &mut view, 80, 24);
    assert!(
        passed.contains("Diff review #1") && passed.contains(r#""verdict": "PASS""#),
        "{passed}"
    );
    assert!(passed.contains("F6 Details") && passed.contains("No issues found"));
    app.update(Action::ManualReview);
    send(&mut app, Reviewer, ReviewReady("{".into()));
    send(&mut app, Reviewer, Completed);
    let invalid = screen(&app, &mut view, 110, 32);
    let latest = invalid.split_once("Diff review #2").unwrap().1;
    assert!(latest.contains("Invalid JSON response") && !latest.contains("PASS"));
    assert!(latest.contains("No verdict accepted"));
    assert!(!app.can_revise());
}

#[test]
fn wrapped_review_preserves_json_and_verdict_colors() {
    for (verdict, color) in [("PASS", Color::Green), ("CHANGES_REQUESTED", WARN)] {
        let mut app = App::new();
        let findings = if verdict == "PASS" {
            ""
        } else {
            "file.rs:2: \"猫\" and e\u{301}\nSecond finding 🦀"
        };
        let expected = serde_json::json!({"verdict":verdict, "findings":findings});
        app.update(Action::ManualReview);
        send(&mut app, Reviewer, ReviewReady(expected.to_string()));
        send(&mut app, Reviewer, Completed);
        let rows = review_rows(&app.workflow.history[0], 26);
        assert!(rows.iter().all(|line| line.width() <= 26));
        assert_eq!(rows[0].style.fg, Some(color));
        let json = rows[1..].iter().map(Line::to_string).collect::<String>();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            expected
        );
        assert_eq!(rows[2].spans[0].style.fg, Some(ACCENT));
        assert_eq!(rows[2].spans[1].style.fg, Some(color));
    }
}

#[test]
fn review_history_is_available_after_the_log_rolls_over() {
    let (mut app, mut view) = sample();
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"Add a test"}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    send(&mut app, Coder, Completed);
    for i in 0..100 {
        send(&mut app, Reviewer, Activity(format!("Running check {i}")));
    }
    send(
        &mut app,
        Reviewer,
        ReviewReady(r#"{"verdict":"PASS","findings":""}"#.into()),
    );
    send(&mut app, Reviewer, Completed);
    view.key(key(BackTab), &app);
    view.key(key(Enter), &app);
    screen(&app, &mut view, 80, 24);
    view.key(key(Home), &app);
    let oldest = screen(&app, &mut view, 80, 24);
    assert!(oldest.contains("Running check") && !oldest.contains("Task review #1"));
    view.key(key(F(6)), &app);
    let history = screen(&app, &mut view, 80, 32);
    assert!(history.contains("Task review #1") && history.contains("Add a test"));
    assert!(history.contains("Task review #2"));
}

#[test]
fn f4_from_details_opens_raw_reviewer_output_even_if_raw_mode_was_on() {
    for raw in [false, true] {
        let mut app = App::new();
        let mut view = View {
            raw,
            focus: Focus::Log(Coder),
            ..View::default()
        };
        app.update(Action::ManualReview);
        send(
            &mut app,
            Reviewer,
            Raw("original malformed response".into()),
        );
        send(&mut app, Reviewer, ReviewReady("{oops".into()));
        send(&mut app, Reviewer, Completed);
        view.key(key(F(6)), &app);
        let details = screen(&app, &mut view, 90, 26);
        assert!(details.contains("Invalid JSON response") && details.contains("F4 Reviewer raw"));
        assert!(view.key(key(F(4)), &app).is_none());
        let output = screen(&app, &mut view, 90, 26);
        assert!(
            output.contains("Reviewer raw") && output.contains("original malformed response"),
            "{output}"
        );
        assert_eq!(view.focus, Focus::Log(Reviewer));
        view.key(key(F(4)), &app);
        assert!(screen(&app, &mut view, 90, 26).contains("Reviewer log"));
    }
}

#[test]
fn reviewer_prose_stays_unconfirmed_after_a_failed_exit() {
    let (mut app, mut view) = sample();
    view.reviewer.open = true;
    let mut decoder = crate::codex::Decoder::new(Reviewer);
    let line =
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"Verdict: PASS"}}"#;
    for event in decoder.decode(line) {
        send(&mut app, Reviewer, event);
    }
    let running = screen(&app, &mut view, 100, 28);
    assert!(running.contains("Unconfirmed · Verdict: PASS"), "{running}");
    send(&mut app, Reviewer, Failed("exit 1".into()));
    let failed = screen(&app, &mut view, 100, 28);
    assert!(failed.contains("Unconfirmed · Verdict: PASS"));
    assert!(!failed.contains("Review passed") && failed.contains("Needs attention"));
    view.key(key(F(6)), &app);
    assert!(!screen(&app, &mut view, 100, 28).contains("Review history"));
}

#[test]
fn narrow_startup_shows_reviewer_fallback_without_hiding_the_coder_log() {
    let mut app = App::with_assignments(seigyo::assignments::Assignments::new(
        Default::default(),
        Some("builtin.coder".into()),
        Some("user.missing".into()),
    ));
    let mut view = View::default();
    let narrow = screen(&app, &mut view, 60, 19);
    assert!(narrow.contains("Coder log"));
    assert!(narrow.contains("Reviewer profile unavailable"));
    assert!(screen(&app, &mut view, 28, 10).contains("Reviewer fallback"));
    let wide = screen(&app, &mut view, 80, 24);
    assert!(wide.contains("user.missing"));
    assert!(!wide.contains("Reviewer profile unavailable"));
    assert!(!screen(&App::new(), &mut view, 60, 19).contains("Reviewer profile unavailable"));
    app.queue.resume();
    app.prompt_mode = PromptMode::DirectQueue;
    submit(&mut app, "task".into(), None);
    let active = screen(&app, &mut view, 60, 19);
    assert!(active.contains("Coding"));
    assert!(!active.contains("Reviewer profile unavailable"));
}

#[test]
fn collapsed_logs_identify_each_missing_profile_before_launch() {
    for (coder, reviewer) in [(true, false), (false, true), (true, true)] {
        let app = App::with_assignments(seigyo::assignments::Assignments::new(
            Default::default(),
            coder.then(|| "user.backend-engineer".into()),
            reviewer.then(|| "user.repo-reviewer".into()),
        ));
        let mut view = View::default();
        for (width, height) in [(28, 10), (60, 19), (76, 24), (100, 24)] {
            let dashboard = screen(&app, &mut view, width, height);
            for (role, missing) in [(Coder, coder), (Reviewer, reviewer)] {
                let label = format!("▸ {} log", name(role));
                let row = dashboard
                    .lines()
                    .find(|line| line.contains(&label))
                    .unwrap();
                assert_eq!(row.contains("fallback"), missing, "{row}");
                if missing {
                    assert_eq!(row.contains("user."), width == 100, "{row}");
                    let warning = row.find("fallback").unwrap();
                    for detail in ["(", "user."] {
                        if let Some(pos) = row.find(detail) {
                            assert!(pos > warning, "{row}");
                        }
                    }
                    if width >= 60 {
                        assert!(row.contains("built-in"), "{row}");
                    }
                }
            }
        }
        view.coder.open = true;
        view.reviewer.open = true;
        let expanded = screen(&app, &mut view, 120, 40);
        for (missing, id, builtin) in [
            (coder, "user.backend-engineer", "builtin.coder"),
            (reviewer, "user.repo-reviewer", "builtin.reviewer"),
        ] {
            let warning = format!("Saved profile {id:?} is unavailable. Using {builtin}.");
            assert_eq!(expanded.contains(&warning), missing, "{expanded}");
        }
    }
}

#[test]
fn one_row_logs_keep_raw_and_pause_visible_beside_each_agent() {
    let (mut app, mut view) = sample();
    app.workflow.notice = Some("Check tests".into());
    view.key(key(Tab), &app);
    view.key(key(Tab), &app);
    for role in [Coder, Reviewer] {
        for i in 0..3 {
            send(&mut app, role, Raw(format!("event-{i}")));
        }
        view.key(key(Tab), &app);
        view.key(key(Right), &app);
    }
    view.key(key(BackTab), &app);
    screen(&app, &mut view, 28, 10);
    view.key(key(Home), &app);
    let paused = screen(&app, &mut view, 28, 10);
    let status = |text: &str, role| {
        text.lines()
            .find(|line| line.contains(name(role)))
            .unwrap()
            .to_owned()
    };
    assert!(status(&paused, Coder).contains("paused"), "{paused}");
    assert!(!status(&paused, Reviewer).contains("paused"));

    view.key(key(F(4)), &app);
    let raw = screen(&app, &mut view, 28, 10);
    for role in [Coder, Reviewer] {
        assert!(status(&raw, role).contains("raw"), "{raw}");
    }
    assert!(!raw.contains("paused"));
    assert_eq!(raw.matches("event-2").count(), 2);
    view.key(key(Tab), &app);
    view.key(key(Home), &app);
    let held = screen(&app, &mut view, 28, 10);
    assert!(status(&held, Reviewer).contains("raw paused"), "{held}");
    assert!(held.contains("event-0") && held.contains("event-2"));
    view.key(key(End), &app);
    let live = screen(&app, &mut view, 28, 10);
    assert!(!live.contains("paused") && live.matches("event-2").count() == 2);
    view.key(key(F(4)), &app);
    let clean = screen(&app, &mut view, 28, 10);
    assert!(!status(&clean, Coder).contains("raw") && !status(&clean, Reviewer).contains("raw"));
}
