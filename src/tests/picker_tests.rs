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
        crate::startup(Some(&self.0), &self.0)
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
    key(&mut app, &mut view, Char('s'));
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
    key(&mut app, &mut view, Char('s'));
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
    key(&mut app, &mut view, Char('S'));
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
