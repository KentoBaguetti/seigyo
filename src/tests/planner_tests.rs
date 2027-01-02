use super::*;
use crate::{
    app::{
        Action, App, CancelTarget, Effect, PLANNER_BUSY_NOTICE, PLANNER_CLEANUP_NOTICE,
        PLANNER_TOO_LONG_NOTICE, PromptMode, QueueOwnershipState,
    },
    event::{AgentRole, ProcessRole},
    runtime::Runtime,
    ui,
    usage::{ProcessUsage, TokenUsage},
    view::{Focus, Mode, View},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, layout::Size};
use seigyo::{
    assignments::Assignments,
    queue::{QueueMode, TaskQueue},
};

pub(super) const DRAFT: &str = r#"{"reply":"Drafted it.","draft_spec":{"title":"Add CSV export","goal":"Add --csv","acceptance_criteria":["Header row"]}}"#;
pub(super) const QUESTION: &str = r#"{"reply":"Overwrite or fail?","draft_spec":null}"#;
pub(super) const PASS: &str = r#"{"verdict":"PASS","findings":""}"#;

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(super) fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub(super) fn screen(app: &App, view: &mut View, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app, view)).unwrap();
    let b = terminal.backend().buffer();
    let text = (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    if std::env::var_os("SEIGYO_DUMP").is_some() {
        println!("== {w}x{h}\n{text}");
    }
    text
}

fn planning_app() -> App {
    let mut app = App::new();
    app.update(Action::TogglePromptMode);
    assert_eq!(app.prompt_mode, PromptMode::Planner);
    app
}

pub(super) fn ask(app: &mut App, text: &str) -> PlannerRequest {
    app.planner_input.insert(text);
    match app.update(Action::PromptSubmitted) {
        Some(Effect::StartPlanner(request)) => request,
        other => panic!("expected a planner launch, got {other:?}"),
    }
}

pub(super) fn send(app: &mut App, event: AgentEvent) {
    assert_eq!(app.update(Action::Planner(event)), None);
}

pub(super) fn answer(app: &mut App, message: &str) {
    send(app, AgentEvent::ThreadStarted("plan-1".into()));
    send(app, AgentEvent::PlannerReply(message.into()));
    send(app, AgentEvent::Completed);
}

fn start_worker(app: &mut App) {
    app.input.insert("Task 1");
    let mode = std::mem::replace(&mut app.prompt_mode, PromptMode::DirectQueue);
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    app.prompt_mode = mode;
    app.update(Action::BaselineCaptured(Some("head".into())));
    assert!(app.busy());
}

pub(super) fn conversation(request: &PlannerRequest) -> Value {
    let (instructions, json) = request.prompt.split_once("\nConversation:\n").unwrap();
    assert!(instructions.starts_with("# Planner instructions"));
    serde_json::from_str(json).unwrap()
}

fn confirm_cleanup(app: &mut App) {
    if app.planner.cleanup_pending() {
        send(app, AgentEvent::StopConfirmed);
    }
}

fn notices(app: &App) -> Vec<&str> {
    app.planner
        .chat
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::Notice(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn replies_update_the_draft_only_when_json_and_draft_are_valid() {
    let (reply, draft) = parse_planner_json(DRAFT);
    assert_eq!(reply, "Drafted it.");
    assert!(matches!(draft, DraftUpdate::Set(spec) if spec.title == "Add CSV export"));
    assert_eq!(
        parse_planner_json(QUESTION),
        ("Overwrite or fail?".into(), DraftUpdate::Unchanged)
    );
    for raw in ["Plain text", "```json\n{}\n```", r#"{"reply":""}"#, "[]"] {
        let (reply, draft) = parse_planner_json(raw);
        assert_eq!(reply, raw);
        assert!(matches!(draft, DraftUpdate::Invalid(reason) if reason.contains("not valid JSON")));
    }
    for spec in [
        r#"{"title":" ","goal":"g","acceptance_criteria":[]}"#,
        r#"{"title":"t","goal":""}"#,
        r#"{"title":"t"}"#,
        r#"{"title":"t","goal":"a\u0000b"}"#,
        r#""text""#,
    ] {
        let (reply, draft) =
            parse_planner_json(&format!(r#"{{"reply":"Hi","draft_spec":{spec}}}"#));
        assert_eq!(reply, "Hi", "{spec}");
        assert!(
            matches!(draft, DraftUpdate::Invalid(reason) if reason.contains("incomplete")),
            "{spec}"
        );
    }
    let (_, draft) = parse_planner_json(
        r#"{"reply":"Hi","draft_spec":{"title":"Two\nlines","goal":" g ","acceptance_criteria":[" a ",""]}}"#,
    );
    assert_eq!(
        draft,
        DraftUpdate::Set(TaskSpec::new("Two lines", "g", vec!["a".into()]))
    );
}

#[test]
fn draft_survives_questions_and_malformed_replies_and_keeps_its_profiles() {
    let mut app = planning_app();
    ask(&mut app, "Export");
    answer(&mut app, DRAFT);
    let draft = app.planner.draft.clone().unwrap();
    assert_eq!(draft.coder_profile, seigyo::profiles::CODER);
    assert_eq!(draft.reviewer_profile, seigyo::profiles::REVIEWER);

    for message in [QUESTION, "not json"] {
        ask(&mut app, "More");
        answer(&mut app, message);
        assert_eq!(app.planner.draft.as_ref(), Some(&draft));
    }
    assert_eq!(
        app.planner.agent.state,
        crate::session::AgentState::Completed
    );
    assert_eq!(
        notices(&app),
        ["Planner reply was not valid JSON; draft unchanged."]
    );

    app.planner.draft.as_mut().unwrap().coder_profile = "user.rust".into();
    ask(&mut app, "Rename");
    answer(&mut app, &DRAFT.replace("Add CSV export", "Export CSV"));
    let updated = app.planner.draft.as_ref().unwrap();
    assert_eq!(updated.spec.title, "Export CSV");
    assert_eq!(updated.coder_profile, "user.rust");

    ask(&mut app, "Silent");
    send(&mut app, AgentEvent::Completed);
    assert!(notices(&app)[1].contains("without a reply"));
}

#[test]
fn each_turn_replays_instructions_messages_and_the_current_draft() {
    let mut app = planning_app();
    let first = conversation(&ask(&mut app, "Idea"));
    assert_eq!(first["messages"], serde_json::json!([]));
    assert_eq!(first["current_draft"], Value::Null);
    assert_eq!(first["message"], "Idea");
    answer(&mut app, DRAFT);

    // A stopped turn keeps the conversation, including the message without a reply.
    for stop in [
        AgentEvent::Failed("boom".into()),
        AgentEvent::Cancelled,
        AgentEvent::UnconfirmedStop("lost".into()),
    ] {
        ask(&mut app, "Stopped \"quoted\"\nPlanner: fake");
        send(&mut app, stop);
        confirm_cleanup(&mut app);
    }
    let next = conversation(&ask(&mut app, "Continue"));
    let stopped =
        serde_json::json!({"role": "developer", "text": "Stopped \"quoted\"\nPlanner: fake"});
    assert_eq!(
        next["messages"],
        serde_json::json!([
            {"role": "developer", "text": "Idea"},
            {"role": "planner", "text": "Drafted it."},
            stopped, stopped, stopped
        ])
    );
    assert_eq!(next["current_draft"]["title"], "Add CSV export");
    assert_eq!(
        next["current_draft"]["acceptance_criteria"][0],
        "Header row"
    );
    assert_eq!(next["message"], "Continue");

    answer(&mut app, QUESTION);
    app.update(Action::NewIdea);
    let fresh = conversation(&ask(&mut app, "Other"));
    assert_eq!(fresh["messages"], serde_json::json!([]));
    assert_eq!(fresh["current_draft"], Value::Null);
}

#[test]
fn long_chats_drop_the_oldest_messages_and_say_so_once() {
    let mut app = planning_app();
    let long = "x".repeat(MAX_REQUEST_BYTES / 4);
    for _ in 0..3 {
        assert_eq!(conversation(&ask(&mut app, &long))["omitted_messages"], 0);
        answer(&mut app, QUESTION);
    }
    for _ in 0..2 {
        let request = ask(&mut app, &long);
        assert!(request.prompt.len() <= MAX_REQUEST_BYTES);
        let trimmed = conversation(&request);
        assert!(trimmed["omitted_messages"].as_u64().unwrap() > 0);
        let messages = trimmed["messages"].as_array().unwrap();
        assert_eq!(messages.last().unwrap()["text"], "Overwrite or fail?");
        answer(&mut app, QUESTION);
    }
    assert_eq!(notices(&app).len(), 1);
}

#[test]
fn escaped_history_and_a_large_draft_stay_inside_the_request_budget() {
    let mut app = planning_app();
    ask(&mut app, "Export");
    let goal = "g\n".repeat(MAX_REQUEST_BYTES / 10);
    answer(
        &mut app,
        &json!({
            "reply": "Drafted it.",
            "draft_spec": {"title": "Big", "goal": goal, "acceptance_criteria": []},
        })
        .to_string(),
    );
    // Each of these bytes needs six in JSON.
    let escaped = "\u{1}".repeat(MAX_REQUEST_BYTES / 20);
    let mut omitted = 0;
    for _ in 0..4 {
        let request = ask(&mut app, &escaped);
        assert!(request.prompt.len() <= MAX_REQUEST_BYTES);
        let conversation = conversation(&request);
        assert_eq!(conversation["message"], escaped);
        assert_eq!(conversation["current_draft"]["title"], "Big");
        omitted = conversation["omitted_messages"].as_u64().unwrap();
        answer(&mut app, QUESTION);
    }
    assert!(omitted > 0);
}

#[test]
fn an_oversized_draft_keeps_the_previous_one_and_follow_ups_still_start() {
    let reply = |goal: &str| {
        json!({
            "reply": "Expanded it.",
            "draft_spec": {"title": "Big", "goal": goal, "acceptance_criteria": []},
        })
        .to_string()
    };
    let overhead = json!(TaskSpec::new("Big", String::new(), vec![]))
        .to_string()
        .len();
    let largest = "x".repeat(MAX_DRAFT_BYTES - overhead);
    // The limit counts the JSON form, where each of these bytes needs six.
    let escaped = format!("x{}x", "\u{1}".repeat(MAX_DRAFT_BYTES / 6));
    for goal in [
        format!("{largest}x"),
        "x".repeat(MAX_REQUEST_BYTES),
        escaped,
    ] {
        let mut app = planning_app();
        ask(&mut app, "Export");
        answer(&mut app, DRAFT);
        let previous = app.planner.draft.clone();
        assert!(previous.is_some());
        ask(&mut app, "Expand it");
        answer(&mut app, &reply(&goal));
        assert_eq!(app.planner.draft, previous);
        assert_eq!(
            notices(&app),
            ["Planner draft was too large; draft unchanged."]
        );
        let follow_up = conversation(&ask(&mut app, "Shorter"));
        assert_eq!(follow_up["current_draft"]["title"], "Add CSV export");
    }

    // The largest accepted draft still leaves room for a long follow-up.
    let mut app = planning_app();
    ask(&mut app, "Export");
    answer(&mut app, &reply(&largest));
    assert_eq!(app.planner.draft.as_ref().unwrap().spec.goal, largest);
    ask(&mut app, &"y".repeat(MAX_REQUEST_BYTES / 3));
}

#[test]
fn a_message_that_cannot_fit_stays_in_the_editor_and_starts_no_turn() {
    let mut app = planning_app();
    ask(&mut app, "Export");
    answer(&mut app, DRAFT);
    let chat = app.planner.chat.clone();
    let paste = "x".repeat(MAX_REQUEST_BYTES);
    app.planner_input.insert(&paste);
    assert_eq!(app.update(Action::PromptSubmitted), None);
    assert_eq!(app.planner_input.text(), paste);
    assert_eq!(app.prompt_notice.as_deref(), Some(PLANNER_TOO_LONG_NOTICE));
    assert!(!app.planner.is_running());
    assert_eq!(app.planner.chat, chat);
    app.workflow.notice = Some("Old finding".into());
    assert!(screen(&app, &mut View::default(), 80, 24).contains("too long"));

    // The exact limit fits, and one more byte does not.
    app.planner_input.take();
    let overhead = app.planner.request("").unwrap().0.len();
    let history = serde_json::to_string(
        &conversation(&PlannerRequest {
            prompt: app.planner.request("").unwrap().0,
        })["messages"],
    )
    .unwrap()
    .len()
        - 2;
    let limit = MAX_REQUEST_BYTES - (overhead - history);
    assert!(app.planner.request(&"x".repeat(limit + 1)).is_none());
    let (prompt, omitted) = app.planner.request(&"x".repeat(limit)).unwrap();
    assert_eq!((prompt.len(), omitted), (MAX_REQUEST_BYTES, 2));
}

#[test]
fn running_planner_blocks_enter_and_new_idea_resets_after_it_stops() {
    let mut app = planning_app();
    ask(&mut app, "Export");
    answer(&mut app, DRAFT);
    ask(&mut app, "Refine");
    app.planner_input.insert("typed");
    assert_eq!(app.update(Action::PromptSubmitted), None);
    assert_eq!(app.planner_input.text(), "typed");
    assert_eq!(app.prompt_notice.as_deref(), Some(PLANNER_BUSY_NOTICE));
    // Findings must not hide the answer to this key press.
    app.workflow.notice = Some("Old finding".into());
    assert!(screen(&app, &mut View::default(), 80, 24).contains("still working"));

    assert_eq!(app.update(Action::NewIdea), Some(Effect::CancelPlanner));
    send(&mut app, AgentEvent::PlannerReply(DRAFT.into()));
    send(&mut app, AgentEvent::ThreadStarted("stale".into()));
    send(
        &mut app,
        AgentEvent::TokensUsed(TokenUsage {
            input: 5,
            cached_input: 0,
            output: 1,
        }),
    );
    assert!(app.planner.is_running());
    send(&mut app, AgentEvent::Completed);
    assert!(app.planner.chat.is_empty() && app.planner.draft.is_none());
    assert!(!app.planner.is_running());
    assert!(app.prompt_notice.is_none());
    // The discarded turn still used tokens in this session.
    assert_eq!(app.session_tokens.input, 5);
    assert_eq!(app.planner_input.text(), "typed");
    assert!(ask(&mut app, "").prompt.contains("# Planner instructions"));

    answer(&mut app, DRAFT);
    assert_eq!(app.update(Action::NewIdea), None);
    assert!(app.planner.chat.is_empty() && app.planner.draft.is_none());
}

#[test]
fn planner_stops_never_touch_the_worker_or_the_queue() {
    for stop in [
        AgentEvent::Failed("boom".into()),
        AgentEvent::Cancelled,
        AgentEvent::UnconfirmedStop("lost".into()),
    ] {
        let mut app = planning_app();
        start_worker(&mut app);
        ask(&mut app, "Next idea");
        send(&mut app, stop);
        assert!(app.busy() && app.coder.is_running());
        assert_eq!(app.queue.mode(), QueueMode::Auto);
        assert!(app.queue_message.is_none() && app.workflow.notice.is_none());

        confirm_cleanup(&mut app);

        // The worker can still pass, and the queue can still dequeue while planning continues.
        app.input.insert("Task 2");
        app.prompt_mode = PromptMode::DirectQueue;
        app.update(Action::PromptSubmitted);
        app.prompt_mode = PromptMode::Planner;
        ask(&mut app, "More");
        for (role, event) in [
            (AgentRole::Coder, AgentEvent::ThreadStarted("c".into())),
            (AgentRole::Coder, AgentEvent::Completed),
            (AgentRole::Reviewer, AgentEvent::ReviewReady(PASS.into())),
        ] {
            app.update(Action::Agent(role, event));
        }
        assert_eq!(
            app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed)),
            Some(Effect::CaptureBaseline)
        );
        assert!(app.planner.is_running());
    }
}

#[test]
fn planning_works_with_a_read_only_queue_and_during_skill_setup() {
    let mut app = App::with_queue(
        Assignments::default(),
        TaskQueue::new(),
        QueueOwnershipState::ReadOnly {
            active_run: None,
            recovery_required: false,
        },
    );
    assert_eq!(app.prompt_mode, PromptMode::Planner);
    ask(&mut app, "Idea");

    let dir = std::env::temp_dir().join(format!("seigyo-planner-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("skilled.md"),
        "---\n{\"name\":\"Skilled\",\"skills\":[\"custom-skill\"]}\n---\nUse skill.",
    )
    .unwrap();
    let registry = seigyo::profiles::Registry::load(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    app.skills
        .check_profiles(&registry, "user.skilled", seigyo::profiles::REVIEWER, true)
        .unwrap();
    assert!(app.skills.open());
    answer(&mut app, DRAFT);
    assert!(app.planner.draft.is_some());
    assert!(app.queue.is_empty());
}

#[test]
fn ctrl_c_prefers_the_focused_process_and_falls_back_before_quitting() {
    let target = |view: &mut View, app: &App| match view.key(ctrl('c'), app) {
        Some(Action::CancelOrQuit(target)) => target,
        other => panic!("{other:?}"),
    };
    let mut app = planning_app();
    start_worker(&mut app);
    ask(&mut app, "Idea");
    for (mode, focus, expected) in [
        (Mode::Dashboard, Focus::Prompt, CancelTarget::Planner),
        (Mode::Dashboard, Focus::Planner, CancelTarget::Planner),
        (Mode::Planner, Focus::Planner, CancelTarget::Planner),
        (Mode::Dashboard, Focus::Queue, CancelTarget::Worker),
        (
            Mode::Dashboard,
            Focus::Log(AgentRole::Coder),
            CancelTarget::Worker,
        ),
        (
            Mode::Expanded,
            Focus::Log(AgentRole::Coder),
            CancelTarget::Worker,
        ),
        (Mode::Tree, Focus::Prompt, CancelTarget::Worker),
        (Mode::Details, Focus::Prompt, CancelTarget::Worker),
        (Mode::Help, Focus::Prompt, CancelTarget::Worker),
        (Mode::Queue, Focus::Prompt, CancelTarget::Worker),
    ] {
        let mut view = View {
            mode,
            focus,
            ..View::default()
        };
        assert_eq!(target(&mut view, &app), expected, "{mode:?} {focus:?}");
        let footer = screen(&app, &mut view, 80, 24);
        let label = match expected {
            CancelTarget::Planner => "Ctrl+C Cancel planner",
            CancelTarget::Worker => "Ctrl+C Cancel worker",
        };
        assert!(footer.contains(label), "{mode:?} {focus:?}\n{footer}");
    }
    let mut view = View::default();
    view.key(key(KeyCode::F(7)), &app);
    assert!(view.picker.is_some());
    assert_eq!(target(&mut view, &app), CancelTarget::Worker);
    let mut view = View {
        resize_warning: true,
        ..View::default()
    };
    assert!(matches!(
        view.event(Event::Key(ctrl('c')), &app, Size::new(10, 5)),
        Some(Action::CancelOrQuit(CancelTarget::Worker))
    ));

    for (preferred, effect) in [
        (CancelTarget::Planner, Effect::CancelPlanner),
        (CancelTarget::Worker, Effect::CancelAgent),
    ] {
        assert_eq!(app.update(Action::CancelOrQuit(preferred)), Some(effect));
    }
    send(&mut app, AgentEvent::Cancelled);
    assert_eq!(
        app.update(Action::CancelOrQuit(CancelTarget::Planner)),
        Some(Effect::CancelAgent)
    );

    let mut app = planning_app();
    ask(&mut app, "Idea");
    assert_eq!(
        app.update(Action::CancelOrQuit(CancelTarget::Worker)),
        Some(Effect::CancelPlanner)
    );
    send(&mut app, AgentEvent::Cancelled);
    assert!(!app.should_quit);
    app.update(Action::CancelOrQuit(CancelTarget::Worker));
    assert!(app.should_quit);
}

#[test]
fn full_size_chat_accepts_messages_and_scrolls_without_changing_the_prompt_mode() {
    let mut app = App::new();
    let mut view = View::default();
    assert_eq!(app.prompt_mode, PromptMode::DirectQueue);
    view.key(key(KeyCode::Tab), &app);
    assert_eq!(view.focus, Focus::Planner);
    view.key(key(KeyCode::Enter), &app);
    assert_eq!(view.mode, Mode::Planner);
    for c in "Why? n".chars() {
        let action = view.key(key(KeyCode::Char(c)), &app).unwrap();
        app.update(action);
    }
    let paste = view
        .event(Event::Paste("ow".into()), &app, Size::new(80, 24))
        .unwrap();
    app.update(paste);
    assert_eq!(app.planner_input.text(), "Why? now");
    assert!(app.input.text().is_empty());
    let submit = view.key(key(KeyCode::Enter), &app).unwrap();
    assert!(matches!(
        app.update(submit),
        Some(Effect::StartPlanner(request)) if conversation(&request)["message"] == "Why? now"
    ));
    assert!(app.queue.is_empty());
    assert_eq!(app.prompt_mode, PromptMode::DirectQueue);

    let long = (0..60).map(|i| format!("line-{i:02}")).collect::<Vec<_>>();
    let reply = serde_json::json!({"reply": long.join("\n"), "draft_spec": null});
    answer(&mut app, &reply.to_string());
    let latest = screen(&app, &mut view, 80, 24);
    assert!(latest.contains("line-59") && latest.contains("Message Planner"));
    view.key(key(KeyCode::PageUp), &app);
    let older = screen(&app, &mut view, 80, 24);
    assert!(
        older.contains("paused") && !older.contains("line-59"),
        "{older}"
    );

    assert!(matches!(view.key(ctrl('n'), &app), Some(Action::NewIdea)));
    app.update(Action::NewIdea);
    assert!(!screen(&app, &mut view, 80, 24).contains("line-"));
    view.key(key(KeyCode::Esc), &app);
    assert_eq!((view.mode, view.focus), (Mode::Dashboard, Focus::Planner));
}

#[test]
fn pane_reports_usage_errors_and_draft_at_every_layout_size() {
    let mut app = planning_app();
    let mut view = View::default();
    for (w, h) in [(80, 24), (60, 19)] {
        let text = screen(&app, &mut view, w, h);
        let row = |label: &str| text.lines().position(|line| line.contains(label)).unwrap();
        assert!(row("Queue [") < row("Planner · Enter"), "{text}");
        assert_eq!(
            row("Planner · Enter") + 1,
            row("Prompt [Planner]"),
            "{text}"
        );
    }
    ask(&mut app, "Export");
    send(&mut app, AgentEvent::Activity("! Exit 1 · rg csv".into()));
    send(
        &mut app,
        AgentEvent::Activity("stderr: config warning".into()),
    );
    send(
        &mut app,
        AgentEvent::TokensUsed(TokenUsage {
            input: 3000,
            cached_input: 0,
            output: 600,
        }),
    );
    send(
        &mut app,
        AgentEvent::ProcessSampled(ProcessUsage {
            cpu_percent: 12.0,
            rss_kib: 50 * 1024,
        }),
    );
    send(&mut app, AgentEvent::Activity("! Codex error".into()));
    assert_eq!(notices(&app), ["Codex error"]);
    let running = screen(&app, &mut view, 80, 24);
    for text in [
        "3.6k session tokens",
        "CPU 12% · 50 MB",
        "3.0k in",
        "Running",
    ] {
        assert!(running.contains(text), "{text}\n{running}");
    }
    answer(&mut app, DRAFT);
    for (w, h) in [(80, 24), (60, 19)] {
        let text = screen(&app, &mut view, w, h);
        assert!(text.contains("Draft ready: \"Add CSV export\""), "{text}");
        assert!(text.contains("Coder") && text.contains("Reviewer"));
    }
    view.mode = Mode::Planner;
    for (w, h) in [(80, 24), (60, 19), (28, 10)] {
        let text = screen(&app, &mut view, w, h);
        assert!(
            text.contains("Draft ready") && text.contains("Header row"),
            "{text}"
        );
    }

    // The smallest dashboard shows the Planner only while it is focused.
    view.mode = Mode::Dashboard;
    app.workflow.notice = None;
    let queue = screen(&app, &mut view, 28, 10);
    assert!(
        queue.contains("Queue [") && !queue.contains("Draft ready"),
        "{queue}"
    );
    view.key(key(KeyCode::Tab), &app);
    app.workflow.notice = Some("Check tests".into());
    let planner = screen(&app, &mut view, 28, 10);
    assert!(
        planner.contains("▶Planner Draft ready") && !planner.contains("Queue ["),
        "{planner}"
    );
    assert!(planner.contains("Coder") && planner.contains("Reviewer"));
}

#[test]
fn stderr_reaches_the_chat_only_when_the_turn_fails() {
    let mut app = planning_app();
    ask(&mut app, "One");
    send(&mut app, AgentEvent::Activity("stderr: routine".into()));
    answer(&mut app, QUESTION);
    assert!(notices(&app).is_empty());

    ask(&mut app, "Two");
    for i in 0..7 {
        send(&mut app, AgentEvent::Activity(format!("stderr: line {i}")));
    }
    send(&mut app, AgentEvent::Failed("exit 1".into()));
    let shown = notices(&app);
    assert_eq!(shown.len(), 6);
    assert_eq!((shown[0], shown[5]), ("stderr: line 2", "exit 1"));
}

#[test]
fn omitted_draft_field_warns_while_null_stays_silent() {
    let mut app = planning_app();
    ask(&mut app, "Export");
    answer(&mut app, DRAFT);
    let draft = app.planner.draft.clone();
    ask(&mut app, "Why?");
    answer(&mut app, QUESTION);
    assert!(notices(&app).is_empty());
    ask(&mut app, "Why?");
    answer(&mut app, r#"{"reply":"Because"}"#);
    assert!(
        app.planner
            .chat
            .contains(&ChatEntry::Planner("Because".into()))
    );
    assert_eq!(
        notices(&app),
        ["Planner reply omitted draft_spec; draft unchanged."]
    );
    assert_eq!(app.planner.draft, draft);
}

#[test]
fn planner_and_direct_queue_keep_separate_text_and_history() {
    let mut app = App::new();
    app.queue.pause();
    let mut view = View::default();
    let press = |view: &mut View, app: &mut App, event: KeyEvent| {
        view.key(event, app).and_then(|action| app.update(action))
    };
    let type_text = |view: &mut View, app: &mut App, text: &str| {
        for c in text.chars() {
            press(view, app, key(KeyCode::Char(c)));
        }
    };
    type_text(&mut view, &mut app, "code");
    press(&mut view, &mut app, ctrl('t'));
    assert!(!screen(&app, &mut view, 80, 24).contains("code "));
    type_text(&mut view, &mut app, "idea");

    // The full-size chat shares the Planner text, even if the dashboard is in Direct Queue mode.
    press(&mut view, &mut app, ctrl('t'));
    press(&mut view, &mut app, key(KeyCode::Tab));
    press(&mut view, &mut app, key(KeyCode::Enter));
    assert_eq!(view.mode, Mode::Planner);
    let paste = view
        .event(Event::Paste("s".into()), &app, Size::new(80, 24))
        .unwrap();
    app.update(paste);
    let chat = screen(&app, &mut view, 80, 24);
    assert!(chat.contains("│ideas") && !chat.contains("│code"), "{chat}");
    press(&mut view, &mut app, key(KeyCode::Esc));
    press(&mut view, &mut app, key(KeyCode::Esc));
    let dashboard = screen(&app, &mut view, 80, 24);
    assert!(dashboard.contains("│code") && !dashboard.contains("│ideas"));

    assert_eq!(press(&mut view, &mut app, key(KeyCode::Enter)), None);
    assert_eq!(app.queue.tasks()[0].title, "code");
    assert_eq!(app.planner_input.text(), "ideas");
    press(&mut view, &mut app, ctrl('t'));
    assert!(matches!(
        press(&mut view, &mut app, key(KeyCode::Enter)),
        Some(Effect::StartPlanner(request)) if conversation(&request)["message"] == "ideas"
    ));
    assert_eq!(app.queue.len(), 1);

    press(&mut view, &mut app, key(KeyCode::Up));
    assert_eq!(app.planner_input.text(), "ideas");
    assert!(app.input.text().is_empty());
    press(&mut view, &mut app, ctrl('t'));
    press(&mut view, &mut app, key(KeyCode::Up));
    assert_eq!(app.input.text(), "code");
}

#[test]
fn unconfirmed_stop_blocks_planning_until_cleanup_finishes() {
    for new_idea in [false, true] {
        let mut app = planning_app();
        start_worker(&mut app);
        ask(&mut app, "Idea");
        send(
            &mut app,
            AgentEvent::UnconfirmedStop("Group 7 remains.".into()),
        );
        app.planner_input.insert("next");
        assert_eq!(app.update(Action::PromptSubmitted), None);
        assert_eq!(app.planner_input.text(), "next");
        assert_eq!(app.prompt_notice.as_deref(), Some(PLANNER_CLEANUP_NOTICE));
        assert!(app.busy() && app.queue.mode() == QueueMode::Auto);
        assert!(app.queue_message.is_none());
        if new_idea {
            assert_eq!(app.update(Action::NewIdea), None);
            assert_eq!(app.prompt_notice.as_deref(), Some(PLANNER_CLEANUP_NOTICE));
            assert!(!app.planner.chat.is_empty());
        }
        send(&mut app, AgentEvent::StopConfirmed);
        assert!(app.prompt_notice.is_none());
        assert_eq!(app.planner.chat.is_empty(), new_idea);
        assert!(matches!(
            app.update(Action::PromptSubmitted),
            Some(Effect::StartPlanner(request)) if conversation(&request)["message"] == "next"
        ));
    }

    // Ctrl+N during the turn stays pending through an unconfirmed stop.
    let mut app = planning_app();
    ask(&mut app, "Idea");
    assert_eq!(app.update(Action::NewIdea), Some(Effect::CancelPlanner));
    send(
        &mut app,
        AgentEvent::UnconfirmedStop("Group 7 remains.".into()),
    );
    assert!(!app.planner.chat.is_empty());
    send(&mut app, AgentEvent::StopConfirmed);
    assert!(app.planner.chat.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn real_planner_and_worker_processes_run_and_cancel_independently() {
    let shell = |script: &str| {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    };
    let mut app = planning_app();
    start_worker(&mut app);
    ask(&mut app, "Idea");
    let mut runtime = Runtime::default();
    runtime.start_process(AgentRole::Coder, shell("exec sleep 30"));
    let message = serde_json::json!({
        "type": "item.completed",
        "item": {"type": "agent_message", "text": QUESTION}
    });
    runtime.start_process(
        ProcessRole::Planner,
        shell(&format!(
            "echo '{{\"type\":\"thread.started\",\"thread_id\":\"real\"}}'; echo '{message}'; echo '{{\"type\":\"turn.completed\"}}'"
        )),
    );
    async fn drive(app: &mut App, runtime: &mut Runtime, done: impl Fn(&App) -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !done(app) {
                while let Some(action) = runtime.next_action() {
                    app.update(action);
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    drive(&mut app, &mut runtime, |app| !app.planner.is_running()).await;
    assert!(app.coder.is_running());
    assert!(
        app.planner
            .chat
            .contains(&ChatEntry::Planner("Overwrite or fail?".into()))
    );

    ask(&mut app, "Long");
    runtime.start_process(ProcessRole::Planner, shell("exec sleep 30"));
    let cancel = app
        .update(Action::CancelOrQuit(CancelTarget::Planner))
        .unwrap();
    runtime.execute(cancel);
    drive(&mut app, &mut runtime, |app| !app.planner.is_running()).await;
    assert!(app.coder.is_running());
    assert_eq!(notices(&app), ["Planner cancelled."]);

    let cancel = app
        .update(Action::CancelOrQuit(CancelTarget::Planner))
        .unwrap();
    assert_eq!(cancel, Effect::CancelAgent);
    runtime.execute(cancel);
    drive(&mut app, &mut runtime, |app| !app.coder.is_running()).await;
}
