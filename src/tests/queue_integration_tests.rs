use crate::{
    app::{Action, App, CancelTarget, Effect, PromptMode, QueueAction, QueueOwnershipState},
    event::{AgentEvent, AgentRole},
    launch::{Choices, MissingProfile, TaskProfiles},
    runtime::Runtime,
    skills::{Action as SkillAction, Job as SkillJob, Report, Skill},
    ui,
    view::{Focus, Mode, View},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, layout::Size};
use seigyo::{
    assignments::Assignments,
    profiles::{CODER, REVIEWER, Registry},
    queue::{QueueMode, TaskId, TaskQueue, TaskSpec, TaskStatus},
    queue_store::{OWNERSHIP_LOST_MESSAGE, QueueStore},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

const PASS: &str = r#"{"verdict":"PASS","findings":""}"#;
const CHANGES: &str = r#"{"verdict":"CHANGES_REQUESTED","findings":"Fix edge case"}"#;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "seigyo-pr2-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn screen(app: &App, view: &mut View, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app, view)).unwrap();
    let b = terminal.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_queue_effects(
    app: &mut App,
    runtime: &mut Runtime,
    mut effect: Option<Effect>,
) -> Option<Effect> {
    while let Some(current) = effect {
        match current {
            Effect::Queue(_) | Effect::SaveProfile(_) | Effect::SaveProjectDefault(..) => {
                let next = runtime.execute(current);
                effect = next.and_then(|action| app.update(action));
            }
            other => return Some(other),
        }
    }
    None
}

fn skill(name: &str, path: &str) -> Skill {
    Skill {
        name: name.into(),
        path: path.into(),
        scope: "user".into(),
        enabled: true,
        plugin: None,
    }
}

fn report_ok(skills: Vec<Skill>) -> Action {
    Action::Skills(SkillAction::Report(Report::from_inventory_for_test(Ok(
        skills,
    ))))
}

#[test]
fn capture_ids_returns_missing_profile_without_silent_fallback() {
    let registry = Registry::default();
    let choices = Choices::new();
    let ok = TaskProfiles::capture_ids(&registry, CODER, REVIEWER, &choices).unwrap();
    assert_eq!(ok.id(AgentRole::Coder), CODER);
    assert_eq!(ok.id(AgentRole::Reviewer), REVIEWER);

    assert_eq!(
        TaskProfiles::capture_ids(&registry, "user.deleted", REVIEWER, &choices).unwrap_err(),
        MissingProfile {
            role: AgentRole::Coder,
            id: "user.deleted".into(),
        }
    );
    assert_eq!(
        TaskProfiles::capture_ids(&registry, CODER, "user.gone", &choices).unwrap_err(),
        MissingProfile {
            role: AgentRole::Reviewer,
            id: "user.gone".into(),
        }
    );
}

#[test]
fn startup_loads_queue_paused_logs_warnings_and_never_autostarts_or_creates_files() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    // Fresh project: no queue file created, starts Paused and Unclaimed.
    let (app, store) = crate::startup(Some(dir.path()), &project);
    let store = store.expect("queue store discovered");
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert_eq!(app.queue_ownership, QueueOwnershipState::Unclaimed);
    assert!(!store.path().exists());

    // Pre-populate a queued task on disk, then restart -> loads Paused and ReadOnly, never auto-starts.
    let (mut owner, mut seeded) = store.take_ownership().unwrap();
    seeded
        .enqueue(
            TaskSpec::new("Persisted task", "Do work", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    owner.try_save(&seeded).unwrap();
    drop(owner);

    let (restarted, _store2) = crate::startup(Some(dir.path()), &project);
    assert_eq!(restarted.queue.mode(), QueueMode::Paused);
    assert_eq!(restarted.queue.len(), 1);
    assert_eq!(restarted.queue.tasks()[0].status, TaskStatus::Queued);
    assert!(!restarted.busy());
    assert!(restarted.queue_ownership.is_read_only());

    // Corrupt queue file -> logs warning to Coder log and never crashes or overwrites.
    fs::write(store.path(), "{not valid json").unwrap();
    let (broken, _) = crate::startup(Some(dir.path()), &project);
    assert_eq!(broken.queue.mode(), QueueMode::Paused);
    assert!(broken.queue.is_empty());
    assert!(broken.coder.logs.iter().any(|entry| {
        matches!(entry, crate::session::LogEntry::Text(t) if t.contains("Cannot load task queue"))
    }));
    assert_eq!(fs::read(store.path()).unwrap(), b"{not valid json");
}

#[test]
fn direct_queue_mode_toggles_with_planner_and_preserves_draft() {
    let mut app = App::new();
    let mut view = View::default();
    assert_eq!(app.prompt_mode, PromptMode::DirectQueue);

    app.input.insert("Plan CSV export");
    let action = view.key(ctrl('t'), &app).unwrap();
    app.update(action);
    assert_eq!(app.prompt_mode, PromptMode::Planner);
    assert!(screen(&app, &mut view, 80, 24).contains("Prompt [Planner]"));

    assert_eq!(app.input.text(), "Plan CSV export");
    assert!(app.queue.is_empty());

    let toggle_back = view.key(ctrl('t'), &app).unwrap();
    app.update(toggle_back);
    assert_eq!(app.prompt_mode, PromptMode::DirectQueue);
    assert!(app.prompt_notice.is_none());
}

#[test]
fn dequeue_captures_fresh_baseline_reuses_or_invalidates_threads_and_persists_run_lifecycle() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    let agents = dir.path().join(".config/seigyo/agents");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("rust.md"),
        "---\n{\"name\":\"Rust\"}\n---\nWrite idiomatic Rust.",
    )
    .unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    // Enqueue Task 1 while Paused -> claims ownership & saves, does NOT dequeue yet.
    app.input.insert("Task one");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Queued);
    assert!(matches!(
        app.queue_ownership,
        QueueOwnershipState::Owned { active_run: None }
    ));

    // Enqueue Task 2 with custom Coder profile (same Reviewer profile).
    app.assignments
        .use_for_session(AgentRole::Coder, "user.rust")
        .unwrap();
    app.input.insert("Task two");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.queue.len(), 2);
    assert_eq!(app.queue.tasks()[0].coder_profile, CODER);
    assert_eq!(app.queue.tasks()[1].coder_profile, "user.rust");
    assert_eq!(app.queue.tasks()[1].reviewer_profile, REVIEWER);

    // Resume queue -> persists Running BEFORE CaptureBaseline; another session cannot take over.
    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    let eff = run_queue_effects(&mut app, &mut runtime, eff);
    assert_eq!(eff, Some(Effect::CaptureBaseline));
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Running);
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    // Pressing TakeOwnership in the already-owning session does not downgrade it to ReadOnly.
    assert_eq!(app.update(Action::Queue(QueueAction::TakeOwnership)), None);
    assert!(matches!(
        app.queue_ownership,
        QueueOwnershipState::Owned {
            active_run: Some(_)
        }
    ));

    // Simulate git HEAD changing before Task 1 dequeued -> baseline "head-1" is captured at dequeue time.
    let start_c1 = app.update(Action::BaselineCaptured(Some("head-1".into())));
    assert!(matches!(
        start_c1,
        Some(Effect::StartAgent { ref request, ref profile })
            if request.role == AgentRole::Coder
                && request.prompt == "Task one"
                && request.thread_id.is_none()
                && profile.id == CODER
    ));
    app.update(Action::Agent(
        AgentRole::Coder,
        AgentEvent::ThreadStarted("coder-t1".into()),
    ));

    // Coder finishes -> Reviewer starts with "head-1" while running lock stays held.
    let start_r1 = app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed));
    assert!(matches!(
        start_r1,
        Some(Effect::StartAgent { ref request, .. })
            if request.role == AgentRole::Reviewer && request.prompt.contains("head-1")
    ));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ThreadStarted("reviewer-t1".into()),
    ));
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));

    // Reviewer finishes PASS -> finishes run 1 on disk AND auto-dequeues Task 2 -> CaptureBaseline!
    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    let eff = run_queue_effects(&mut app, &mut runtime, eff);
    assert_eq!(eff, Some(Effect::CaptureBaseline));
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Passed);
    assert_eq!(app.queue.tasks()[1].status, TaskStatus::Running);

    // Task 2 captures a FRESH baseline "head-2", gets a fresh Coder thread (different profile),
    // and keeps Reviewer thread (same profile)!
    let start_c2 = app.update(Action::BaselineCaptured(Some("head-2".into())));
    assert!(matches!(
        start_c2,
        Some(Effect::StartAgent { ref request, ref profile })
            if request.role == AgentRole::Coder
                && request.prompt == "Task two"
                && request.thread_id.is_none()
                && profile.id == "user.rust"
    ));
    app.update(Action::Agent(
        AgentRole::Coder,
        AgentEvent::ThreadStarted("coder-t2".into()),
    ));
    let start_r2 = app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed));
    assert!(matches!(
        start_r2,
        Some(Effect::StartAgent { ref request, ref profile })
            if request.role == AgentRole::Reviewer
                && request.thread_id.as_deref() == Some("reviewer-t1")
                && request.prompt.contains("head-2")
                && profile.id == REVIEWER
    ));
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));
    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.queue.tasks()[1].status, TaskStatus::Passed);
    // Once finished, another session can now take ownership cleanly.
    let (_other_owner, persisted) = store.try_take_ownership().unwrap();
    assert_eq!(persisted.tasks()[0].status, TaskStatus::Passed);
    assert_eq!(persisted.tasks()[1].status, TaskStatus::Passed);
}

#[test]
fn missing_profile_on_dequeue_marks_needs_attention_pauses_and_never_falls_back() {
    let mut app = App::with_assignments(Assignments::default());
    app.queue
        .enqueue(
            TaskSpec::new("Deleted profile task", "Do work", vec![]),
            "user.deleted",
            REVIEWER,
        )
        .unwrap();

    let effect = app.update(Action::Queue(QueueAction::ToggleMode));
    assert_eq!(effect, None);
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert!(!app.busy());
    let task = app.queue.get(TaskId(1)).unwrap();
    assert_eq!(task.status, TaskStatus::NeedsAttention);
    assert!(
        task.note
            .as_deref()
            .is_some_and(|note| note.contains("user.deleted"))
    );
    assert!(app.coder.logs.iter().any(|entry| {
        matches!(entry, crate::session::LogEntry::Text(t) if t.contains("user.deleted"))
    }));
}

#[test]
fn dequeue_reverifies_skills_and_pauses_into_setup_if_skill_becomes_missing() {
    let dir = TempDir::new();
    let agents = dir.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("skilled.md"),
        "---\n{\"name\":\"Skilled\",\"skills\":[\"lint-check\"]}\n---\nCheck lint.",
    )
    .unwrap();
    let registry = Registry::load(&agents);
    let mut assignments = Assignments::new(registry, None, None);
    assignments
        .use_for_session(AgentRole::Coder, "user.skilled")
        .unwrap();

    let mut app = App::with_assignments(assignments);
    app.prompt_mode = PromptMode::DirectQueue;
    // Queue starts Paused; enqueue triggers initial skill check.
    app.input.insert("Use skill");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::Skills(SkillJob::Discover))
    );
    // Enqueue-time discovery finds unique enabled copy.
    assert_eq!(
        app.update(report_ok(vec![skill(
            "lint-check",
            "/skills/lint/SKILL.md"
        )])),
        None
    );
    assert!(!app.skills.open());
    // Re-submit now that skill is verified -> enqueues while Paused.
    assert_eq!(app.update(Action::PromptSubmitted), None);
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Queued);

    // Now resume queue -> dequeue re-verifies skills even though choices had a cached path!
    assert_eq!(
        app.update(Action::Queue(QueueAction::ToggleMode)),
        Some(Effect::Skills(SkillJob::Discover))
    );
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Queued);

    // Skill disappeared since enqueue -> queue pauses and skill setup opens before coding starts!
    assert_eq!(app.update(report_ok(vec![])), None);
    assert!(app.skills.open());
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert!(!app.busy());
    assert_eq!(app.queue.tasks()[0].status, TaskStatus::Queued);
}

#[test]
fn manual_f2_and_f3_pass_marks_needs_attention_task_passed_and_keeps_queue_paused() {
    for via_f3 in [true, false] {
        let mut app = App::new();
        app.input.insert("Task one");
        assert_eq!(
            app.update(Action::PromptSubmitted),
            Some(Effect::CaptureBaseline)
        );
        app.update(Action::BaselineCaptured(Some("base".into())));
        app.update(Action::Agent(
            AgentRole::Coder,
            AgentEvent::ThreadStarted("c1".into()),
        ));

        // Enqueue Task 2 while Task 1 is running.
        app.input.insert("Task two");
        assert_eq!(app.update(Action::PromptSubmitted), None);
        assert_eq!(app.queue.len(), 2);

        // Coder finishes -> Reviewer requests changes twice -> ChangesStillRequested -> NeedsAttention + Paused.
        assert!(
            app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                .is_some()
        );
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(CHANGES.into()),
        ));
        // Automatic revision 1
        assert!(
            app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed))
                .is_some()
        );
        assert!(
            app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                .is_some()
        );
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(CHANGES.into()),
        ));
        assert_eq!(
            app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed)),
            None
        );

        assert_eq!(app.queue.mode(), QueueMode::Paused);
        assert_eq!(
            app.queue.get(TaskId(1)).unwrap().status,
            TaskStatus::NeedsAttention
        );
        assert_eq!(app.active_queue_task(), Some(TaskId(1)));

        if via_f3 {
            // Manual F3 revision -> Coder -> Reviewer PASS.
            assert!(app.update(Action::ManualRevision).is_some());
            assert!(
                app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                    .is_some()
            );
        } else {
            // Manual F2 task review retry -> Reviewer PASS.
            assert!(app.update(Action::ManualReview).is_some());
        }
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(PASS.into()),
        ));
        assert_eq!(
            app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed)),
            None
        );

        // Task 1 is now Passed, queue STAYS Paused, and Task 2 did NOT auto-dequeue!
        assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
        assert_eq!(app.queue.mode(), QueueMode::Paused);
        assert_eq!(app.queue.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
        assert!(!app.busy());
    }
}

#[test]
fn ownership_loss_restores_draft_and_explicit_recovery_unblocks_takeover() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    // Seed an interrupted run (owner dropped while Running).
    let store = QueueStore::discover(&dir.path().join(".config/seigyo"), &project).unwrap();
    let (mut dead_owner, mut seeded) = store.take_ownership().unwrap();
    seeded
        .enqueue(
            TaskSpec::new("Crashed", "Interrupted work", vec![]),
            CODER,
            REVIEWER,
        )
        .unwrap();
    seeded.resume();
    seeded.dequeue_next().unwrap();
    dead_owner.try_save(&seeded).unwrap();
    let crashed_run = dead_owner.active_run().cloned().unwrap();
    drop(dead_owner);

    let (mut app, queue_store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let mut runtime = Runtime::with_queue_store(queue_store);
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert_eq!(app.queue_ownership.recovery_run(), Some(&crashed_run));

    // Trying to take ownership before recovery is rejected with RecoveryRequired.
    let eff = app.update(Action::Queue(QueueAction::TakeOwnership));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(app.queue_ownership.is_read_only());

    // Open F8 -> R -> Y confirms worker exit and recovers the run as NeedsAttention.
    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    assert_eq!(view.mode, Mode::Queue);
    assert!(view.key(key(KeyCode::Char('R')), &app).is_none());
    assert!(screen(&app, &mut view, 80, 24).contains("Recover interrupted run"));
    let recover = view.key(key(KeyCode::Char('Y')), &app).unwrap();
    let eff = app.update(recover);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );

    // Now press t -> Take ownership succeeds!
    let take = view.key(key(KeyCode::Char('t')), &app).unwrap();
    let eff = app.update(take);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(matches!(
        app.queue_ownership,
        QueueOwnershipState::Owned { active_run: None }
    ));

    // Another session steals ownership -> our next Direct Queue submit fails cleanly and keeps draft!
    let (_thief, _) = store.try_take_ownership().unwrap();
    view.key(key(KeyCode::Esc), &app);
    app.input.insert("My unsaved task");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.input.text(), "My unsaved task");
    assert!(app.queue_ownership.is_read_only());
    assert_eq!(app.queue_message.as_deref(), Some(OWNERSHIP_LOST_MESSAGE));
}

#[test]
fn f8_queue_view_pagination_editor_per_task_f7_and_layout_breakpoints() {
    let dir = TempDir::new();
    let agents = dir.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("rust.md"),
        "---\n{\"name\":\"Rust\"}\n---\nPrefer borrowing.",
    )
    .unwrap();
    let mut app = App::with_assignments(Assignments::new(Registry::load(&agents), None, None));
    for i in 1..=10 {
        app.queue
            .enqueue(
                TaskSpec::new(format!("Task {i}"), format!("Goal {i}"), vec![]),
                CODER,
                REVIEWER,
            )
            .unwrap();
    }
    app.input.insert("keep my prompt draft");

    // Dashboard layouts at 80x24, 60x19, and 28x10 minimum.
    let mut view = View::default();
    for (w, h) in [(80, 24), (60, 19), (28, 10)] {
        let dash = screen(&app, &mut view, w, h);
        assert!(dash.contains("Queue [Paused"), "{w}x{h}\n{dash}");
    }

    // Tab past the Planner -> Enter on Queue strip opens Mode::Queue and preserves draft + focus on Esc.
    view.key(key(KeyCode::Tab), &app);
    view.key(key(KeyCode::Tab), &app);
    assert_eq!(view.focus, Focus::Queue);
    view.key(key(KeyCode::Enter), &app);
    assert_eq!(view.mode, Mode::Queue);

    // Draw at 80x14 so pagination splits 10 tasks across multiple pages (strict page-by-page).
    let page1 = screen(&app, &mut view, 80, 14);
    assert!(page1.contains("Page 1/"), "{page1}");
    assert!(view.queue.total_pages(app.queue.len()) >= 2);
    let page_size = view.queue.page_size;
    // Pressing Down beyond page_size stays on Page 1 (strict pagination, no continuous scroll).
    for _ in 0..(page_size + 3) {
        view.key(key(KeyCode::Down), &app);
    }
    assert_eq!(view.queue.page, 0);
    assert_eq!(view.queue.selected, page_size - 1);

    // Right / PgDn flips to Page 2.
    view.key(key(KeyCode::Right), &app);
    assert_eq!(view.queue.page, 1);
    let page2 = screen(&app, &mut view, 80, 14);
    assert!(page2.contains("Page 2/"), "{page2}");
    view.key(key(KeyCode::PageUp), &app);
    assert_eq!(view.queue.page, 0);
    assert_eq!(view.queue.selected_task(&app).unwrap().id, TaskId(1));

    // Inline modal task editor (e): edit title, criteria, and save with Ctrl+S.
    view.key(key(KeyCode::Char('e')), &app);
    assert!(view.queue.editor_open());
    for (w, h) in [(80, 24), (60, 19), (28, 10)] {
        assert!(screen(&app, &mut view, w, h).contains("Edit Task #1"));
    }
    view.key(key(KeyCode::Char('!')), &app);
    // Tab to Criteria and paste a multi-line criterion.
    view.key(key(KeyCode::Tab), &app);
    view.key(key(KeyCode::Tab), &app);
    view.event(
        Event::Paste("First criterion\n\tSecond criterion".into()),
        &app,
        Size::new(80, 24),
    );
    let save_action = view.key(ctrl('s'), &app).unwrap();
    app.update(save_action);
    screen(&app, &mut view, 80, 24);
    assert!(!view.queue.editor_open());
    let edited = app.queue.get(TaskId(1)).unwrap();
    assert_eq!(edited.title, "Task 1!");
    assert_eq!(
        edited.acceptance_criteria,
        vec!["First criterion", "Second criterion"]
    );

    // Per-task F7 profile picker from Mode::Queue: assign user.rust to Task 1's Coder profile.
    view.key(key(KeyCode::F(7)), &app);
    assert!(view.picker.is_some());
    let picker_screen = screen(&app, &mut view, 80, 24);
    assert!(picker_screen.contains("Profiles · Task #1 · Coder"));
    // Browse down to user.rust (index 2 after builtin.coder and builtin.reviewer), preview, and U assign.
    view.key(key(KeyCode::Down), &app);
    view.key(key(KeyCode::Down), &app);
    view.key(key(KeyCode::Enter), &app);
    let assign = view.key(key(KeyCode::Char('u')), &app).unwrap();
    app.update(assign);
    assert_eq!(app.queue.get(TaskId(1)).unwrap().coder_profile, "user.rust");
    // Global assignment was NOT modified!
    assert_eq!(app.assignments.selected(AgentRole::Coder).0.id, CODER);
    view.key(key(KeyCode::Esc), &app);
    assert!(view.picker.is_none());
    assert_eq!(view.mode, Mode::Queue);

    // Reorder (J), Skip (s), Delete (d), Clear completed (c).
    let move_down = view.key(key(KeyCode::Char('J')), &app).unwrap();
    app.update(move_down);
    assert_eq!(app.queue.tasks()[1].id, TaskId(1));

    let skip = view.key(key(KeyCode::Char('s')), &app).unwrap();
    app.update(skip);
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Skipped
    );

    let clear = view.key(key(KeyCode::Char('c')), &app).unwrap();
    app.update(clear);
    assert!(app.queue.get(TaskId(1)).is_none());
    assert_eq!(app.queue.len(), 9);

    // Close Mode::Queue with F8 -> preserves Prompt draft and previous Focus!
    view.key(key(KeyCode::F(8)), &app);
    assert_eq!(view.mode, Mode::Dashboard);
    assert_eq!(view.focus, Focus::Queue);
    assert_eq!(app.input.text(), "keep my prompt draft");
}

fn seed_queue_for_controls(home: &Path, project: &Path) -> QueueStore {
    fs::create_dir_all(project).unwrap();
    let (_, store) = crate::startup(Some(home), project);
    let store = store.unwrap();
    let mut queue = TaskQueue::new();
    for title in ["Retry me", "Keep me", "Delete me", "Already skipped"] {
        queue
            .enqueue(TaskSpec::new(title, "Goal", vec![]), CODER, REVIEWER)
            .unwrap();
    }
    queue
        .mark_needs_attention(TaskId(1), Some("Review failed".into()))
        .unwrap();
    queue.skip(TaskId(4)).unwrap();
    store.try_claim_new(&queue).unwrap();
    store
}

#[test]
fn queue_mutation_shortcuts_persist_changes_and_keep_the_reordered_task_selected() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    let store = seed_queue_for_controls(dir.path(), &project);
    let (mut app, _) = crate::startup(Some(dir.path()), &project);
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));
    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    screen(&app, &mut view, 80, 24);

    let mut press = |shortcut, app: &mut App, view: &mut View| {
        let action = view.key(key(KeyCode::Char(shortcut)), app).unwrap();
        let effect = app.update(action);
        assert_eq!(run_queue_effects(app, &mut runtime, effect), None);
        let persisted = store.load().unwrap();
        assert_eq!(persisted, app.queue, "shortcut {shortcut}");
        persisted
    };

    press('t', &mut app, &mut view);
    let retried = press('r', &mut app, &mut view);
    let task = retried.get(TaskId(1)).unwrap();
    assert_eq!(task.status, TaskStatus::Queued);
    assert_eq!(task.note, None);

    let moved_down = press(']', &mut app, &mut view);
    assert_eq!(moved_down.tasks()[0].id, TaskId(2));
    assert_eq!(moved_down.tasks()[1].id, TaskId(1));
    assert_eq!(view.queue.selected_task(&app).unwrap().id, TaskId(1));

    let moved_up = press('[', &mut app, &mut view);
    assert_eq!(moved_up, retried);
    assert_eq!(view.queue.selected_task(&app).unwrap().id, TaskId(1));

    let skipped = press('s', &mut app, &mut view);
    assert_eq!(skipped.get(TaskId(1)).unwrap().status, TaskStatus::Skipped);

    view.key(key(KeyCode::Down), &app);
    view.key(key(KeyCode::Down), &app);
    assert_eq!(view.queue.selected_task(&app).unwrap().id, TaskId(3));
    let deleted = press('d', &mut app, &mut view);
    assert!(deleted.get(TaskId(3)).is_none());

    let cleared = press('c', &mut app, &mut view);
    assert_eq!(cleared.tasks(), &[retried.get(TaskId(2)).unwrap().clone()]);
}

#[test]
fn read_only_queue_shortcuts_leave_the_queue_unchanged() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    let store = seed_queue_for_controls(dir.path(), &project);
    let (_owner, original) = store.try_take_ownership().unwrap();
    let (mut app, _) = crate::startup(Some(dir.path()), &project);
    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    screen(&app, &mut view, 80, 24);
    assert!(matches!(
        app.queue_ownership,
        QueueOwnershipState::ReadOnly { .. }
    ));

    for (shortcut, selected) in [('r', 1), ('s', 1), ('d', 1), ('c', 1), ('[', 2)] {
        if selected == 2 {
            view.key(key(KeyCode::Down), &app);
        }
        let action = view.key(key(KeyCode::Char(shortcut)), &app).unwrap();
        assert_eq!(app.update(action), None, "shortcut {shortcut}");
        assert_eq!(app.queue, original, "shortcut {shortcut}");
        assert_eq!(store.load().unwrap(), original, "shortcut {shortcut}");
        assert_eq!(view.queue.selected_task(&app).unwrap().id, TaskId(selected));
        let rendered = screen(&app, &mut view, 80, 24);
        assert!(rendered.contains("Queue is read-only"), "{rendered}");
    }

    assert!(view.key(key(KeyCode::Char('e')), &app).is_none());
    assert!(!view.queue.editor_open());
    let rendered = screen(&app, &mut view, 80, 24);
    assert!(rendered.contains("Queue is read-only"), "{rendered}");
}

#[test]
fn failed_completion_save_keeps_takeover_blocked_until_retry_succeeds() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    app.input.insert("Finish save failure");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    let eff = run_queue_effects(&mut app, &mut runtime, eff);
    assert_eq!(eff, Some(Effect::CaptureBaseline));
    app.update(Action::BaselineCaptured(Some("head-1".into())));
    app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed));
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));

    // Block atomic write with a colliding .tmp file so FinishRun fails.
    let blocker = store
        .path()
        .with_added_extension(format!("{}.tmp", std::process::id()));
    fs::write(&blocker, b"unrelated").unwrap();
    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

    // Completion failed to persist -> pending_run_completion stays set, queue pauses, takeover stays blocked!
    assert!(app.pending_run_completion.is_some());
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    assert!(
        app.queue_message
            .as_deref()
            .is_some_and(|msg| msg.contains("Press F8 then S to retry"))
    );

    // Removing blocker and pressing S in F8 retries pending completion (not Skip!) and unblocks takeover.
    fs::remove_file(&blocker).unwrap();
    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    assert!(screen(&app, &mut view, 80, 24).contains("S Retry completion save"));
    let retry = view.key(key(KeyCode::Char('S')), &app).unwrap();
    let eff = app.update(retry);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(app.pending_run_completion.is_none());
    let (_owner, reloaded) = store.try_take_ownership().unwrap();
    assert_eq!(reloaded.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
}

#[test]
fn transient_lock_contention_on_finish_run_retries_without_pausing() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    app.input.insert("Task 1");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    app.input.insert("Task 2");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    let eff = run_queue_effects(&mut app, &mut runtime, eff);
    assert_eq!(eff, Some(Effect::CaptureBaseline));
    app.update(Action::BaselineCaptured(Some("head-1".into())));
    app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed));
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));

    // Hold the queue lock briefly (30ms) from another thread while FinishRun runs.
    let lock_path = store.path().with_added_extension("lock");
    let lock_file = fs::File::options()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    lock_file.lock().unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        let _ = lock_file.unlock();
    });

    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    let eff = run_queue_effects(&mut app, &mut runtime, eff);
    releaser.join().unwrap();

    // Retry succeeded cleanly: queue stayed Auto, Task 1 Passed, Task 2 auto-dequeued!
    assert_eq!(eff, Some(Effect::CaptureBaseline));
    assert!(app.pending_run_completion.is_none());
    assert_eq!(app.queue.mode(), QueueMode::Auto);
    assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(
        app.queue.get(TaskId(2)).unwrap().status,
        TaskStatus::Running
    );
}

#[test]
fn persistent_two_session_manual_f2_and_f3_recovery_acquires_run_guard_and_blocks_takeover() {
    for via_f3 in [true, false] {
        let dir = TempDir::new();
        let project = dir.path().join("project");
        fs::create_dir_all(&project).unwrap();

        let (mut app, store) = crate::startup(Some(dir.path()), &project);
        app.prompt_mode = PromptMode::DirectQueue;
        let store = store.unwrap();
        let mut runtime = Runtime::with_queue_store(Some(store.clone()));

        app.input.insert("Task 1");
        let eff = app.update(Action::PromptSubmitted);
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
        app.input.insert("Task 2");
        let eff = app.update(Action::PromptSubmitted);
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

        // Start Task 1 -> Reviewer requests changes twice -> NeedsAttention + Paused.
        let eff = app.update(Action::Queue(QueueAction::ToggleMode));
        assert_eq!(
            run_queue_effects(&mut app, &mut runtime, eff),
            Some(Effect::CaptureBaseline)
        );
        app.update(Action::BaselineCaptured(Some("base".into())));
        app.update(Action::Agent(
            AgentRole::Coder,
            AgentEvent::ThreadStarted("c1".into()),
        ));
        assert!(
            app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                .is_some()
        );
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(CHANGES.into()),
        ));
        assert!(
            app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed))
                .is_some()
        );
        assert!(
            app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                .is_some()
        );
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(CHANGES.into()),
        ));
        let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
        assert_eq!(
            app.queue.get(TaskId(1)).unwrap().status,
            TaskStatus::NeedsAttention
        );
        assert_eq!(app.queue.mode(), QueueMode::Paused);

        // If another session steals ownership before manual F2/F3, launch is rejected!
        let (other_owner, _) = store.try_take_ownership().unwrap();
        drop(other_owner);
        let manual_action = if via_f3 {
            Action::ManualRevision
        } else {
            Action::ManualReview
        };
        let eff = app.update(manual_action);
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
        assert!(!app.busy());
        assert!(app.queue_ownership.is_read_only());
        assert_eq!(
            app.queue.get(TaskId(1)).unwrap().status,
            TaskStatus::NeedsAttention
        );

        // Re-take ownership, then trigger manual F2/F3 -> persists Running BEFORE StartAgent!
        let eff = app.update(Action::Queue(QueueAction::TakeOwnership));
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
        let eff = app.update(if via_f3 {
            Action::ManualRevision
        } else {
            Action::ManualReview
        });
        let launch = run_queue_effects(&mut app, &mut runtime, eff);
        assert!(matches!(launch, Some(Effect::StartAgent { .. })));
        assert_eq!(
            app.queue.get(TaskId(1)).unwrap().status,
            TaskStatus::Running
        );
        // Second session CANNOT take ownership while F2/F3 manual recovery is running!
        assert!(
            store
                .try_take_ownership()
                .unwrap_err()
                .is_takeover_blocked()
        );

        if via_f3 {
            assert!(
                app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
                    .is_some()
            );
            // Still blocked during automatic re-review after F3!
            assert!(
                store
                    .try_take_ownership()
                    .unwrap_err()
                    .is_takeover_blocked()
            );
        }
        app.update(Action::Agent(
            AgentRole::Reviewer,
            AgentEvent::ReviewReady(PASS.into()),
        ));
        let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
        assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

        // Task 1 is Passed, queue stays Paused (Task 2 did not start), and takeover is unblocked.
        assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
        assert_eq!(app.queue.mode(), QueueMode::Paused);
        assert_eq!(app.queue.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
        let (_session2, reloaded) = store.try_take_ownership().unwrap();
        assert_eq!(reloaded.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
        assert_eq!(reloaded.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
    }
}

#[test]
fn task_editor_stays_open_with_draft_on_save_failure_and_closes_on_success() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    app.input.insert("Original title");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    screen(&app, &mut view, 80, 24);
    view.key(key(KeyCode::Char('e')), &app);
    assert!(view.queue.editor_open());
    view.key(key(KeyCode::Char('!')), &app);

    // Another session steals ownership before Ctrl+S -> save fails, editor stays open with draft!
    let (_other, _) = store.try_take_ownership().unwrap();
    let save_action = view.key(ctrl('s'), &app).unwrap();
    let eff = app.update(save_action);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);

    let editor_screen = screen(&app, &mut view, 80, 24);
    assert!(view.queue.editor_open());
    assert!(editor_screen.contains("Original title!"), "{editor_screen}");
    assert!(
        editor_screen.contains("Another session took ownership"),
        "{editor_screen}"
    );
    assert_eq!(app.queue.get(TaskId(1)).unwrap().title, "Original title");

    // Take ownership back, then Ctrl+S succeeds and closes the editor.
    let eff = app.update(Action::Queue(QueueAction::TakeOwnership));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let save_action = view.key(ctrl('s'), &app).unwrap();
    let eff = app.update(save_action);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    screen(&app, &mut view, 80, 24);
    assert!(!view.queue.editor_open());
    assert_eq!(app.queue.get(TaskId(1)).unwrap().title, "Original title!");
}

#[test]
fn busy_enqueue_checks_skills_and_still_delivers_running_agent_events() {
    let dir = TempDir::new();
    let agents = dir.path().join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("skilled.md"),
        "---\n{\"name\":\"Skilled\",\"skills\":[\"custom-skill\"]}\n---\nUse skill.",
    )
    .unwrap();
    let mut app = App::with_assignments(Assignments::new(Registry::load(&agents), None, None));
    app.prompt_mode = PromptMode::DirectQueue;
    app.queue.resume();

    // Start Task 1 (built-in profiles, no skills).
    app.input.insert("Task 1");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::CaptureBaseline)
    );
    app.update(Action::BaselineCaptured(Some("head".into())));
    assert!(app.busy());

    // Switch default Coder profile to one requiring an unverified skill and submit Task 2 while busy.
    app.assignments
        .use_for_session(AgentRole::Coder, "user.skilled")
        .unwrap();
    app.input.insert("Task 2");
    assert_eq!(
        app.update(Action::PromptSubmitted),
        Some(Effect::Skills(SkillJob::Discover))
    );
    assert!(app.skills.open());
    assert_eq!(app.input.text(), "Task 2");

    // Background agent events for Task 1 still process while skill setup is open.
    app.update(Action::Agent(
        AgentRole::Coder,
        AgentEvent::Activity("Running cargo test".into()),
    ));
    assert_eq!(app.coder.activity, "Running cargo test");

    // Resolve skill -> setup closes -> re-submit enqueues Task 2 while Task 1 stays Running.
    app.update(report_ok(vec![skill(
        "custom-skill",
        "/skills/custom/SKILL.md",
    )]));
    assert!(!app.skills.open());
    assert_eq!(app.update(Action::PromptSubmitted), None);
    assert_eq!(app.queue.len(), 2);
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert_eq!(app.queue.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
}

#[test]
fn unconfirmed_worker_stop_keeps_queue_guard_and_blocks_takeover() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    app.input.insert("Stuck worker");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    assert_eq!(
        run_queue_effects(&mut app, &mut runtime, eff),
        Some(Effect::CaptureBaseline)
    );
    app.update(Action::BaselineCaptured(Some("head".into())));

    // If the runtime reports UnconfirmedStop, App must NOT call FinishRun or release the guard!
    let eff = app.update(Action::Agent(
        AgentRole::Coder,
        AgentEvent::UnconfirmedStop(
            "Worker process group 99 could not be confirmed stopped.".into(),
        ),
    ));
    assert_eq!(eff, None);
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    // Manual F2/F3 must also be refused while the worker stop is unconfirmed.
    assert_eq!(app.update(Action::ManualReview), None);
    assert_eq!(app.update(Action::ManualRevision), None);
    assert!(!app.busy());
}

#[cfg(unix)]
#[tokio::test]
async fn persistent_two_session_real_child_cancellation_stops_helper_before_finish_run() {
    use std::time::Duration;

    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let helper_pid_file = dir.path().join("helper.pid");

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    app.input.insert("Real child cancellation");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    assert_eq!(
        run_queue_effects(&mut app, &mut runtime, eff),
        Some(Effect::CaptureBaseline)
    );
    let start_effect = app.update(Action::BaselineCaptured(Some("head".into())));
    assert!(matches!(start_effect, Some(Effect::StartAgent { .. })));

    // Launch a real shell child in Runtime that spawns a background helper in its process group.
    let mut command = tokio::process::Command::new("/bin/sh");
    command.arg("-c").arg(format!(
        "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'; wait",
        helper_pid_file.display()
    ));
    runtime.start_process(AgentRole::Coder, command);

    // Wait for the helper PID file to be written.
    let helper_pid: u32 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = fs::read_to_string(&helper_pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("helper pid file should be written");

    // Session 2 cannot take ownership while the real child + helper are active.
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Cancel via App + Runtime and drive events until Cancelled arrives.
    let cancel_eff = app.update(Action::CancelOrQuit(CancelTarget::Worker));
    assert_eq!(cancel_eff, Some(Effect::CancelAgent));
    runtime.execute(Effect::CancelAgent);

    let finish_effect = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(action) = runtime.next_action() {
                let is_cancelled = matches!(action, Action::Agent(_, AgentEvent::Cancelled));
                let eff = app.update(action);
                if is_cancelled {
                    return eff;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .expect("runtime should emit Cancelled after process group exits");

    // Before FinishRun runs, the helper grandchild must ALREADY be confirmed gone.
    let alive = std::process::Command::new("/bin/kill")
        .args(["-s", "0", "--", &helper_pid.to_string()])
        .output()
        .is_ok_and(|out| out.status.success());
    assert!(
        !alive,
        "helper process {helper_pid} must be stopped before FinishRun"
    );

    // Now FinishRun persists NeedsAttention and unblocks Session 2 takeover.
    assert!(matches!(
        finish_effect,
        Some(Effect::Queue(crate::app::QueueEffect::FinishRun(..)))
    ));
    assert_eq!(
        run_queue_effects(&mut app, &mut runtime, finish_effect),
        None
    );
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
    let (_session2, reloaded) = store.try_take_ownership().unwrap();
    assert_eq!(
        reloaded.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
}

#[test]
fn persistent_f2_review_on_passed_task_guards_auto_revision_and_blocks_unguarded_coder() {
    let dir = TempDir::new();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();

    let (mut app, store) = crate::startup(Some(dir.path()), &project);
    app.prompt_mode = PromptMode::DirectQueue;
    let store = store.unwrap();
    let mut runtime = Runtime::with_queue_store(Some(store.clone()));

    // Complete Task 1 as Passed on the first review so revision budget remains (revision_count == 0).
    app.input.insert("Task 1");
    let eff = app.update(Action::PromptSubmitted);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let eff = app.update(Action::Queue(QueueAction::ToggleMode));
    assert_eq!(
        run_queue_effects(&mut app, &mut runtime, eff),
        Some(Effect::CaptureBaseline)
    );
    app.update(Action::BaselineCaptured(Some("head-1".into())));
    app.update(Action::Agent(
        AgentRole::Coder,
        AgentEvent::ThreadStarted("c1".into()),
    ));
    assert!(
        app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed))
            .is_some()
    );
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));
    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);

    // Part 1: If another session steals ownership before F2 on Passed task, launch is refused.
    let (other_owner, _) = store.try_take_ownership().unwrap();
    drop(other_owner);
    let eff = app.update(Action::ManualReview);
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(!app.busy());
    assert!(app.queue_ownership.is_read_only());
    assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);

    // Part 2: Re-take ownership, press F2 on Passed task -> persists Running BEFORE Reviewer starts.
    let eff = app.update(Action::Queue(QueueAction::TakeOwnership));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let eff = app.update(Action::ManualReview);
    let launch = run_queue_effects(&mut app, &mut runtime, eff);
    assert!(matches!(
        launch,
        Some(Effect::StartAgent { ref request, .. }) if request.role == AgentRole::Reviewer
    ));
    assert_eq!(
        app.queue.get(TaskId(1)).unwrap().status,
        TaskStatus::Running
    );
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Reviewer returns CHANGES -> automatic Coder revision starts while run guard stays active!
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(CHANGES.into()),
    ));
    let coder_launch = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert!(matches!(
        coder_launch,
        Some(Effect::StartAgent { ref request, .. }) if request.role == AgentRole::Coder
    ));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );

    // Coder finishes -> automatic re-review -> PASS -> FinishRun unblocks takeover, keeps Paused.
    assert!(matches!(
        app.update(Action::Agent(AgentRole::Coder, AgentEvent::Completed)),
        Some(Effect::StartAgent { ref request, .. }) if request.role == AgentRole::Reviewer
    ));
    assert!(
        store
            .try_take_ownership()
            .unwrap_err()
            .is_takeover_blocked()
    );
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(PASS.into()),
    ));
    let eff = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    let (_session2, reloaded) = store.try_take_ownership().unwrap();
    assert_eq!(reloaded.get(TaskId(1)).unwrap().status, TaskStatus::Passed);

    // Part 3: Session 2 took ownership above; discover OwnershipLost on write, re-take ownership,
    // clear completed tasks so Task 1 is gone, then press F2 ->
    // unguarded review returns CHANGES with revision budget still remaining -> Coder MUST NOT start!
    let eff = app.update(Action::Queue(QueueAction::ClearCompleted));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(app.queue_ownership.is_read_only());
    let eff = app.update(Action::Queue(QueueAction::TakeOwnership));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    let eff = app.update(Action::Queue(QueueAction::ClearCompleted));
    assert_eq!(run_queue_effects(&mut app, &mut runtime, eff), None);
    assert!(app.queue.is_empty());

    let review_launch = app.update(Action::ManualReview);
    assert!(matches!(
        review_launch,
        Some(Effect::StartAgent { ref request, .. }) if request.role == AgentRole::Reviewer
    ));
    app.update(Action::Agent(
        AgentRole::Reviewer,
        AgentEvent::ReviewReady(CHANGES.into()),
    ));
    let after_changes = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
    assert_eq!(
        after_changes, None,
        "unguarded F2 review must never launch a Coder revision"
    );
    assert!(!app.busy());
    assert_eq!(app.update(Action::ManualRevision), None);
}

#[test]
fn resize_warning_protects_queue_editor_and_recovers_cleanly() {
    let mut app = App::new();
    app.queue
        .enqueue(TaskSpec::new("Task 1", "Goal", vec![]), CODER, REVIEWER)
        .unwrap();
    let mut view = View::default();
    view.key(key(KeyCode::F(8)), &app);
    view.key(key(KeyCode::Char('e')), &app);
    assert!(view.queue.editor_open());

    let warning = screen(&app, &mut view, 26, 9);
    assert!(warning.contains("Resize to edit task"), "{warning}");
    // Esc and F8 are blocked behind the resize warning while editor is open.
    assert!(
        view.event(Event::Key(key(KeyCode::Esc)), &app, Size::new(26, 9))
            .is_none()
    );
    assert!(view.queue.editor_open());
    assert_eq!(view.mode, Mode::Queue);
    assert!(screen(&app, &mut view, 80, 24).contains("Edit Task #1"));
}

#[test]
fn cancelling_skill_setup_after_a_task_passes_starts_the_next_queued_task() {
    for cancel_during_check in [true, false] {
        let dir = TempDir::new();
        let project = dir.path().join("project");
        let agents = dir.path().join(".config/seigyo/agents");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("skilled.md"),
            "---\n{\"name\":\"Skilled\",\"skills\":[\"custom-skill\"]}\n---\nUse skill.",
        )
        .unwrap();
        let (mut app, store) = crate::startup(Some(dir.path()), &project);
        app.prompt_mode = PromptMode::DirectQueue;
        let mut runtime = Runtime::with_queue_store(store);

        for text in ["Task 1", "Task 2"] {
            app.input.insert(text);
            let effect = app.update(Action::PromptSubmitted);
            assert_eq!(run_queue_effects(&mut app, &mut runtime, effect), None);
        }
        let effect = app.update(Action::Queue(QueueAction::ToggleMode));
        assert_eq!(
            run_queue_effects(&mut app, &mut runtime, effect),
            Some(Effect::CaptureBaseline)
        );
        app.update(Action::BaselineCaptured(Some("head".into())));

        // Task 3 needs an unverified skill, so its enqueue opens skill setup.
        app.assignments
            .use_for_session(AgentRole::Coder, "user.skilled")
            .unwrap();
        app.input.insert("Task 3");
        assert_eq!(
            app.update(Action::PromptSubmitted),
            Some(Effect::Skills(SkillJob::Discover))
        );
        if !cancel_during_check {
            assert_eq!(app.update(report_ok(vec![])), None);
            assert!(app.skills.needs_user_input());
        }

        // Task 1 passes while setup is open. Task 2 must wait for setup to close.
        for (role, event) in [
            (AgentRole::Coder, AgentEvent::ThreadStarted("c".into())),
            (AgentRole::Coder, AgentEvent::Completed),
            (AgentRole::Reviewer, AgentEvent::ReviewReady(PASS.into())),
        ] {
            app.update(Action::Agent(role, event));
        }
        let effect = app.update(Action::Agent(AgentRole::Reviewer, AgentEvent::Completed));
        assert_eq!(run_queue_effects(&mut app, &mut runtime, effect), None);
        assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Passed);
        assert_eq!(app.queue.get(TaskId(2)).unwrap().status, TaskStatus::Queued);

        let mut effect = app.update(Action::Skills(SkillAction::Cancel));
        if cancel_during_check {
            // The runtime aborts the skill check before the queue resumes.
            assert_eq!(effect, Some(Effect::Skills(SkillJob::Cancel)));
            let next = runtime.execute(effect.unwrap()).unwrap();
            effect = app.update(next);
        }
        assert_eq!(
            run_queue_effects(&mut app, &mut runtime, effect),
            Some(Effect::CaptureBaseline)
        );
        assert!(!app.skills.open());
        assert_eq!(
            app.queue.get(TaskId(2)).unwrap().status,
            TaskStatus::Running
        );
        // The cancelled enqueue keeps its prompt text and adds no task.
        assert_eq!(app.input.text(), "Task 3");
        assert_eq!(app.queue.len(), 2);
    }
}

#[test]
fn cancelling_a_dequeue_skill_check_keeps_the_queue_paused() {
    let dir = TempDir::new();
    fs::write(
        dir.path().join("skilled.md"),
        "---\n{\"name\":\"Skilled\",\"skills\":[\"custom-skill\"]}\n---\nUse skill.",
    )
    .unwrap();
    let mut app = App::with_assignments(Assignments::new(Registry::load(dir.path()), None, None));
    app.queue
        .enqueue(
            TaskSpec::new("Task", "Use skill", vec![]),
            "user.skilled",
            REVIEWER,
        )
        .unwrap();
    assert_eq!(
        app.update(Action::Queue(QueueAction::ToggleMode)),
        Some(Effect::Skills(SkillJob::Discover))
    );

    let cancel = app.update(Action::Skills(SkillAction::Cancel)).unwrap();
    assert_eq!(cancel, Effect::Skills(SkillJob::Cancel));
    let resume = Runtime::default().execute(cancel).unwrap();
    assert_eq!(app.update(resume), None);
    assert_eq!(app.queue.mode(), QueueMode::Paused);
    assert_eq!(app.queue.get(TaskId(1)).unwrap().status, TaskStatus::Queued);
}
