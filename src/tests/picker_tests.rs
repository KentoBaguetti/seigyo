use crate::{
    app::{Action, App, Effect},
    event::{AgentEvent, AgentRole::*},
    view::{Focus, Mode, View},
};
use crossterm::event::{Event, KeyCode, KeyCode::*, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, layout::Size};
use seigyo::profiles::{CODER, REVIEWER};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "seigyo-picker-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let agents = home.join(".config/seigyo/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("base.md"),
            "---\n{\"name\":\"Base\",\"skills\":[\"base-skill\"]}\n---\nParent rule",
        )
        .unwrap();
        fs::write(agents.join("expert.md"), "---\n{\"name\":\"Expert\",\"extends\":\"user.base\",\"skills\":[\"expert-skill\"]}\n---\nLocal rule").unwrap();
        Self(home)
    }

    fn start(&self) -> App {
        let mut app = crate::startup(Some(&self.0), &self.0).0;
        app.queue_ownership = crate::app::QueueOwnershipState::MemoryOnly;
        app.queue.resume();
        app.prompt_mode = crate::app::PromptMode::DirectQueue;
        app
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn key(app: &mut App, view: &mut View, code: KeyCode) -> Option<Effect> {
    view.event(
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        app,
        Size::new(80, 24),
    )
    .and_then(|action| app.update(action))
}

fn save_default(app: &mut App, view: &mut View, code: KeyCode) {
    let effect = key(app, view, code).expect("save effect");
    assert!(matches!(effect, Effect::SaveProjectDefault(..)));
    let role = app.assignments.role(Coder);
    assert_eq!(role.project_default(), None);
    let result = crate::runtime::Runtime::default().execute(effect).unwrap();
    assert_eq!(app.update(result), None);
}

fn screen(app: &App, view: &mut View, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, app, view))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn preview_use_clear_and_save_use_the_existing_profile_settings() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Down, Enter] {
        assert_eq!(key(&mut app, &mut view, code), None);
    }
    let text = screen(&app, &mut view, 80, 24);
    for label in [
        "Expert",
        "Inherited from Base",
        "Parent rule",
        "base-skill",
        "Local rule",
        "expert-skill",
    ] {
        assert!(text.contains(label), "{label}: {text}");
    }
    assert_eq!(app.assignments.selected(Coder).0.id, CODER);
    assert_eq!(app.assignments.selected(Reviewer).0.id, REVIEWER);
    for (w, h) in [(28, 10), (60, 19), (80, 24)] {
        let text = screen(&app, &mut view, w, h);
        assert!(
            text.contains("Expert") && text.contains("Esc Back"),
            "{text}"
        );
    }

    key(&mut app, &mut view, Char('u'));
    assert_eq!(app.assignments.selected(Coder).0.id, "user.expert");
    assert_eq!(fixture.start().assignments.selected(Coder).0.id, CODER);
    key(&mut app, &mut view, Char('c'));
    assert_eq!(app.assignments.selected(Coder).0.id, CODER);
    key(&mut app, &mut view, Char('u'));
    save_default(&mut app, &mut view, Char('s'));
    assert_eq!(app.assignments.role(Coder).session_override(), None);
    assert_eq!(
        fixture.start().assignments.role(Coder).project_default(),
        Some("user.expert")
    );
    key(&mut app, &mut view, Tab);
    assert!(screen(&app, &mut view, 80, 24).contains("Profiles · Reviewer"));
    assert_eq!(app.assignments.selected(Reviewer).0.id, REVIEWER);

    key(&mut app, &mut view, Esc);
    app.input.insert("new task");
    assert!(matches!(
        key(&mut app, &mut view, Enter),
        Some(Effect::Skills(_))
    ));
}

#[test]
fn running_task_keeps_its_profiles_and_receives_events_while_picker_is_open() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    app.input.insert("task");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    assert!(matches!(
        app.update(Action::BaselineCaptured(Some("head".into()))),
        Some(Effect::StartAgent { .. })
    ));
    app.input.insert("draft for later");
    let mut view = View {
        focus: Focus::Log(Reviewer),
        mode: Mode::Expanded,
        ..Default::default()
    };
    for code in [F(7), Down, Down, Enter, Char('u')] {
        key(&mut app, &mut view, code);
    }
    assert_eq!(app.assignments.selected(Reviewer).0.id, "user.expert");
    let text = screen(&app, &mut view, 80, 24);
    assert!(
        text.contains("Current: Reviewer") && text.contains("Next [session]: Expert"),
        "{text}"
    );
    assert!(
        view.event(Event::Paste("ignored".into()), &app, Size::new(80, 24))
            .is_none()
    );
    let Some(Effect::StartAgent { profile, .. }) =
        app.update(Action::Agent(Coder, AgentEvent::Completed))
    else {
        panic!("expected a reviewer handoff");
    };
    assert_eq!(profile.id, REVIEWER);
    key(&mut app, &mut view, Esc);
    assert_eq!(view.focus, Focus::Log(Reviewer));
    assert_eq!(view.mode, Mode::Expanded);
    assert_eq!(app.input.text(), "draft for later");
}

#[test]
fn save_failure_is_visible_and_keeps_the_session_choice() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Down, Enter, Char('u')] {
        key(&mut app, &mut view, code);
    }
    fs::write(
        fixture.0.join(".config/seigyo/projects"),
        "settings path blocked",
    )
    .unwrap();
    save_default(&mut app, &mut view, Char('s'));
    assert!(screen(&app, &mut view, 80, 24).contains("Cannot save"));
    assert_eq!(
        app.assignments.role(Coder).session_override(),
        Some("user.expert")
    );
    assert_eq!(app.assignments.role(Coder).project_default(), None);
}

#[test]
fn uppercase_use_save_and_clear_keys_match_the_footer() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Down, Enter] {
        key(&mut app, &mut view, code);
    }
    key(&mut app, &mut view, Char('U'));
    assert_eq!(app.assignments.selected(Coder).0.id, "user.expert");
    key(&mut app, &mut view, Char('C'));
    assert_eq!(app.assignments.role(Coder).session_override(), None);
    save_default(&mut app, &mut view, Char('S'));
    assert_eq!(
        fixture.start().assignments.role(Coder).project_default(),
        Some("user.expert")
    );
}

#[test]
fn standalone_review_shows_the_running_reviewer_profile() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    assert!(matches!(
        app.update(Action::ManualReview),
        Some(Effect::StartAgent { .. })
    ));
    key(&mut app, &mut view, F(7));
    let text = screen(&app, &mut view, 80, 24);
    assert!(
        text.contains("Profiles · Reviewer") && text.contains("Current: Reviewer"),
        "{text}"
    );
    assert_eq!(app.task_profile_id(Coder), None);
    app.update(Action::Agent(Reviewer, AgentEvent::Cancelled));
    assert!(screen(&app, &mut view, 80, 24).contains("Current: —"));
}

#[test]
fn resize_warning_blocks_picker_assignments_until_redrawn() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Down, Enter] {
        key(&mut app, &mut view, code);
    }
    screen(&app, &mut view, 20, 6);
    assert!(view.resize_warning);
    // The terminal grew back before the next draw, but the warning is still shown.
    assert_eq!(key(&mut app, &mut view, Char('u')), None);
    assert_eq!(app.assignments.selected(Coder).0.id, CODER);
    screen(&app, &mut view, 80, 24);
    key(&mut app, &mut view, Char('u'));
    assert_eq!(app.assignments.selected(Coder).0.id, "user.expert");
}

fn paste(app: &App, view: &mut View, text: &str) {
    assert!(
        view.event(Event::Paste(text.to_owned()), app, Size::new(80, 24))
            .is_none()
    );
}

fn ctrl_s(app: &mut App, view: &mut View) -> Option<Effect> {
    let action = view.event(
        Event::Key(KeyEvent::new(Char('s'), KeyModifiers::CONTROL)),
        app,
        Size::new(80, 24),
    )?;
    app.update(action)
}

fn run_profile_save(app: &mut App, effect: Option<Effect>) {
    let effect = effect.expect("profile save effect");
    assert!(matches!(effect, Effect::SaveProfile(_)));
    let result = crate::runtime::Runtime::default().execute(effect).unwrap();
    assert_eq!(app.update(result), None);
}

#[test]
fn extend_in_preview_edits_local_skills_and_multiline_instructions_at_minimum_size() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    app.input.insert("dashboard draft");
    let mut view = View::default();
    for code in [F(7), Down, Down, Enter, Char('X')] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "Rust Engineer");
    for (width, height) in [(28, 10), (60, 19), (80, 24)] {
        let text = screen(&app, &mut view, width, height);
        for row in [
            "Name Rust Engineer",
            "ID user.rust-engineer",
            "Extends user.base",
            "Skills",
            "Instructions",
            "Ctrl+S Save",
        ] {
            assert!(text.contains(row), "{row}: {text}");
        }
    }
    for code in [Tab, Tab, Right, Left, Tab] {
        key(&mut app, &mut view, code);
    }
    assert!(screen(&app, &mut view, 28, 10).contains("Inherited: base-skill"));
    key(&mut app, &mut view, Delete);
    paste(&app, &mut view, "base-skill");
    key(&mut app, &mut view, Enter);
    let error = screen(&app, &mut view, 28, 10);
    assert!(
        error
            .split_whitespace()
            .collect::<String>()
            .contains("alreadylisted"),
        "{error}"
    );
    for code in [Esc, Esc, Char('a')] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "remove-me");
    for code in [Enter, Delete, Char('a')] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "rust-skill");
    for code in [Enter, Tab] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "first\r\nsecond\nthird\nfourth");
    for code in [Up, Home, Char('!'), End, Enter] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "inserted");
    let view_text = screen(&app, &mut view, 28, 10);
    assert!(
        view_text.contains("!third") && view_text.contains("inserted"),
        "{view_text}"
    );
    assert!(!app.busy());
    key(&mut app, &mut view, F(7));
    assert!(screen(&app, &mut view, 28, 10).contains("Discard unsaved changes?"));
    key(&mut app, &mut view, Esc);
    let effect = ctrl_s(&mut app, &mut view);
    assert!(
        app.assignments
            .registry()
            .get("user.rust-engineer")
            .is_none()
    );
    assert!(
        fixture
            .start()
            .assignments
            .registry()
            .get("user.rust-engineer")
            .is_none()
    );
    run_profile_save(&mut app, effect);
    assert!(screen(&app, &mut view, 80, 24).contains("Profile saved"));
    assert_eq!(app.assignments.selected(Coder).0.id, CODER);
    save_default(&mut app, &mut view, Char('s'));
    key(&mut app, &mut view, Esc);
    assert_eq!(app.input.text(), "dashboard draft");

    let restarted = fixture.start();
    let profile = restarted.assignments.selected(Coder).0;
    assert_eq!(profile.id, "user.rust-engineer");
    assert_eq!(profile.local.skills, ["rust-skill"]);
    assert_eq!(profile.skills, ["base-skill", "rust-skill"]);
    assert_eq!(
        profile.instructions,
        "Parent rule\n\nfirst\nsecond\n!third\ninserted\nfourth"
    );
}

#[test]
fn new_creates_an_independent_profile_with_manual_id_and_no_skills() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Char('E')] {
        key(&mut app, &mut view, code);
    }
    assert!(screen(&app, &mut view, 28, 10).contains("Built-in. Use X"));
    for code in [Char('N'), Tab] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "user.manual-id");
    key(&mut app, &mut view, BackTab);
    paste(&app, &mut view, "Independent");
    let effect = ctrl_s(&mut app, &mut view);
    run_profile_save(&mut app, effect);

    let restarted = fixture.start();
    let profile = restarted
        .assignments
        .registry()
        .get("user.manual-id")
        .unwrap();
    assert_eq!(profile.local.name, "Independent");
    assert_eq!(profile.local.extends, None);
    assert!(profile.skills.is_empty());
    assert!(profile.instructions.is_empty());
}

#[test]
fn edit_confirms_shared_changes_and_can_save_the_retained_draft_as_a_variant() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Char('e'), Tab, Char('x')] {
        key(&mut app, &mut view, code);
    }
    assert!(screen(&app, &mut view, 28, 10).contains("ID (locked) user.base"));
    for code in [Tab, Right, Tab, Tab, End, Enter] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "New rule");
    assert_eq!(ctrl_s(&mut app, &mut view), None);
    let dialog = screen(&app, &mut view, 28, 10);
    assert!(dialog.contains("projects using this profile") && dialog.contains("X Save as variant"));

    let path = fixture.0.join(".config/seigyo/agents/base.md");
    fs::write(&path, "---\n{\"name\":\"External\"}\n---\nExternal rule").unwrap();
    let effect = key(&mut app, &mut view, Char('y'));
    run_profile_save(&mut app, effect);
    let error = screen(&app, &mut view, 28, 10);
    assert!(
        error
            .split_whitespace()
            .collect::<String>()
            .contains("changedorwasdeleted"),
        "{error}"
    );
    assert!(
        app.assignments
            .registry()
            .get("user.expert")
            .unwrap()
            .instructions
            .starts_with("Parent rule")
    );

    key(&mut app, &mut view, Esc);
    assert_eq!(ctrl_s(&mut app, &mut view), None);
    key(&mut app, &mut view, Char('x'));
    assert!(screen(&app, &mut view, 80, 24).contains("user.base-variant"));
    let effect = ctrl_s(&mut app, &mut view);
    run_profile_save(&mut app, effect);
    let restarted = fixture.start();
    let registry = restarted.assignments.registry();
    assert_eq!(
        registry.get("user.base").unwrap().instructions,
        "External rule"
    );
    let variant = registry.get("user.base-variant").unwrap();
    assert_eq!(variant.local.extends.as_deref(), Some(CODER));
    assert_eq!(variant.local.instructions, "Parent rule\nNew rule");
}

#[test]
fn discard_confirmation_returns_to_picker_without_saving() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Char('n')] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "Abandoned");
    key(&mut app, &mut view, Esc);
    assert!(screen(&app, &mut view, 28, 10).contains("Discard unsaved changes?"));
    key(&mut app, &mut view, Char('y'));
    assert!(screen(&app, &mut view, 28, 10).contains("Profiles · Coder"));
    assert!(
        fixture
            .start()
            .assignments
            .registry()
            .get("user.abandoned")
            .is_none()
    );
}

#[test]
fn editing_a_parent_mid_task_preserves_both_snapshots_through_review_and_retries() {
    let fixture = Fixture::new();
    let agents = fixture.0.join(".config/seigyo/agents");
    fs::write(
        agents.join("base.md"),
        "---\n{\"name\":\"Base\"}\n---\nOld parent",
    )
    .unwrap();
    fs::write(
        agents.join("expert.md"),
        "---\n{\"name\":\"Expert\",\"extends\":\"user.base\"}\n---\nLocal rule",
    )
    .unwrap();
    let mut app = fixture.start();
    app.assignments
        .use_for_session(Reviewer, "user.expert")
        .unwrap();
    app.input.insert("first request");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    let started = app.update(Action::BaselineCaptured(Some("baseline".into())));
    assert!(matches!(started, Some(Effect::StartAgent { profile, .. }) if profile.id == CODER));
    app.update(Action::Agent(
        Coder,
        AgentEvent::ThreadStarted("coder-thread".into()),
    ));

    let mut view = View::default();
    for code in [F(7), Down, Down, Char('E'), BackTab, End, Enter] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "New parent rule");
    assert_eq!(ctrl_s(&mut app, &mut view), None);
    let effect = key(&mut app, &mut view, Char('Y'));
    run_profile_save(&mut app, effect);
    assert!(
        app.assignments
            .selected(Reviewer)
            .0
            .instructions
            .contains("New parent rule")
    );

    let finish = |app: &mut App, role| app.update(Action::Agent(role, AgentEvent::Completed));
    let changes = |app: &mut App| {
        app.update(Action::Agent(
            Reviewer,
            AgentEvent::ReviewReady(
                r#"{"verdict":"CHANGES_REQUESTED","findings":"Add a regression test."}"#.into(),
            ),
        ));
    };
    let old_review = |effect: Option<Effect>| {
        assert!(
            matches!(effect, Some(Effect::StartAgent { request, profile })
            if request.role == Reviewer && request.prompt.contains("baseline")
                && profile.instructions == "Old parent\n\nLocal rule")
        );
    };
    let coder_revision = |effect: Option<Effect>| {
        assert!(
            matches!(effect, Some(Effect::StartAgent { request, profile })
            if request.role == Coder && request.thread_id.as_deref() == Some("coder-thread")
                && profile.id == CODER)
        );
    };
    old_review(finish(&mut app, Coder));
    app.update(Action::Agent(
        Reviewer,
        AgentEvent::ThreadStarted("reviewer-thread".into()),
    ));
    changes(&mut app);
    coder_revision(finish(&mut app, Reviewer));
    old_review(finish(&mut app, Coder));
    changes(&mut app);
    assert_eq!(finish(&mut app, Reviewer), None);
    old_review(app.update(Action::ManualReview));
    changes(&mut app);
    assert_eq!(finish(&mut app, Reviewer), None);
    coder_revision(app.update(Action::ManualRevision));
    old_review(finish(&mut app, Coder));
    app.update(Action::Agent(Reviewer, AgentEvent::Cancelled));
    app.queue.resume();

    app.input.insert("next request");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    let next = app.update(Action::BaselineCaptured(Some("next-baseline".into())));
    assert!(
        matches!(next, Some(Effect::StartAgent { request, .. }) if request.thread_id.as_deref() == Some("coder-thread"))
    );
    let review = finish(&mut app, Coder);
    assert!(
        matches!(review, Some(Effect::StartAgent { request, profile })
        if request.thread_id.is_none() && profile.instructions == "Old parent\nNew parent rule\n\nLocal rule")
    );
}

#[test]
fn long_save_error_can_scroll_to_its_last_line_at_minimum_size() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Char('n')] {
        key(&mut app, &mut view, code);
    }
    let name = format!("{} last-line", "r".repeat(220));
    paste(&app, &mut view, &name);
    let effect = ctrl_s(&mut app, &mut view);
    let path = fixture
        .0
        .join(".config/seigyo/agents")
        .join(format!("{}.md", name.replace(' ', "-")));
    fs::write(&path, "created externally").unwrap();
    run_profile_save(&mut app, effect);

    let top = screen(&app, &mut view, 28, 10);
    assert!(top.contains("Cannot save"));
    assert!(!top.contains("last-line.md"));
    key(&mut app, &mut view, End);
    let bottom = screen(&app, &mut view, 28, 10);
    assert!(
        bottom
            .split_whitespace()
            .collect::<String>()
            .contains("last-line.md"),
        "{bottom}"
    );
    key(&mut app, &mut view, Home);
    assert_eq!(screen(&app, &mut view, 28, 10), top);
}

#[test]
fn resize_preserves_the_editor_form_and_visible_discard_confirmation() {
    let fixture = Fixture::new();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Char('n')] {
        key(&mut app, &mut view, code);
    }
    paste(&app, &mut view, "Unfinished");
    let small = Size::new(25, 9);
    assert!(
        view.event(
            Event::Key(KeyEvent::new(Esc, KeyModifiers::NONE)),
            &app,
            small
        )
        .is_none()
    );
    assert!(screen(&app, &mut view, small.width, small.height).contains("Resize to edit profile"));
    key(&mut app, &mut view, F(7));
    let form = screen(&app, &mut view, 28, 10);
    assert!(
        form.contains("Name Unfinished") && !form.contains("Discard unsaved changes?"),
        "{form}"
    );

    key(&mut app, &mut view, Esc);
    let dialog = screen(&app, &mut view, 28, 10);
    assert!(dialog.contains("Discard unsaved changes?"));
    screen(&app, &mut view, small.width, small.height);
    for code in [Esc, F(7), Char('y')] {
        key(&mut app, &mut view, code);
    }
    assert_eq!(screen(&app, &mut view, 28, 10), dialog);
    key(&mut app, &mut view, Esc);
    assert!(screen(&app, &mut view, 28, 10).contains("Name Unfinished"));
}

#[test]
fn paste_sanitizes_profile_fields_and_preview_sanitizes_existing_files() {
    let fixture = Fixture::new();
    let external = fixture.0.join(".config/seigyo/agents/expert.md");
    fs::write(
        &external,
        "---\n{\"name\":\"Expert\",\"extends\":\"user.base\"}\n---\nBefore\x1b[31m\tAfter\x07",
    )
    .unwrap();
    let mut app = fixture.start();
    let mut view = View::default();
    for code in [F(7), Down, Down, Down, Enter] {
        key(&mut app, &mut view, code);
    }
    let preview = screen(&app, &mut view, 80, 24);
    assert!(preview.contains("Before[31m    After"), "{preview}");
    assert!(!preview.contains(['\x1b', '\x07', '\t']));

    key(&mut app, &mut view, Char('n'));
    paste(&app, &mut view, "Rust\tEditor\x07");
    key(&mut app, &mut view, BackTab);
    paste(&app, &mut view, "First\r\n\tSecond\x1b[31m\x07\rThird");
    let effect = ctrl_s(&mut app, &mut view);
    run_profile_save(&mut app, effect);
    let restarted = fixture.start();
    let profile = restarted
        .assignments
        .registry()
        .get("user.rust-editor")
        .unwrap();
    assert_eq!(profile.local.name, "Rust    Editor");
    assert_eq!(profile.local.instructions, "First\n    Second[31m\nThird");
    let saved = fs::read_to_string(fixture.0.join(".config/seigyo/agents/rust-editor.md")).unwrap();
    assert!(!saved.contains(['\x1b', '\x07', '\t', '\r']));
}
