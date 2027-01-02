use super::{tests::*, *};
use crate::{
    app::{Action, App, Effect, PromptMode, QueueAction, QueueOwnershipState},
    event::AgentRole::{self, Coder, Reviewer},
    runtime::Runtime,
    skills::{Action as SkillAction, Job, Report, Skill},
    view::{Focus, Mode, View},
};
use crossterm::event::{KeyCode, KeyEvent};
use seigyo::{
    profiles::{CODER, REVIEWER},
    queue::TaskStatus,
    queue_store::{ActiveRun, QueueStore, RunOutcome},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

/// A project with a saved queue, and a Coder profile that needs one skill.
struct Session {
    dir: PathBuf,
    app: App,
    view: View,
    runtime: Runtime,
    store: QueueStore,
}

impl Session {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "seigyo-draft-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let agents = dir.join(".config/seigyo/agents");
        fs::create_dir_all(dir.join("project")).unwrap();
        fs::create_dir_all(&agents).unwrap();
        fs::write(
            agents.join("skilled.md"),
            "---\n{\"name\":\"Skilled\",\"skills\":[\"custom-skill\"]}\n---\nUse skill.",
        )
        .unwrap();
        let (app, store) = crate::startup(Some(&dir), &dir.join("project"));
        let store = store.unwrap();
        Self {
            app,
            view: View::default(),
            runtime: Runtime::with_queue_store(Some(store.clone())),
            store,
            dir,
        }
    }

    /// Runs queue saves and a skill cancel. Returns the first effect that needs an agent.
    fn run(&mut self, mut effect: Option<Effect>) -> Option<Effect> {
        while matches!(effect, Some(Effect::Queue(_) | Effect::Skills(Job::Cancel))) {
            effect = self
                .runtime
                .execute(effect.unwrap())
                .and_then(|action| self.app.update(action));
        }
        effect
    }

    fn act(&mut self, action: Action) -> Option<Effect> {
        let effect = self.app.update(action);
        self.run(effect)
    }

    fn press(&mut self, key: KeyEvent) -> Option<Effect> {
        let action = self.view.key(key, &self.app)?;
        self.act(action)
    }

    fn keys(&mut self, codes: &[KeyCode]) {
        for &code in codes {
            assert_eq!(self.press(key(code)), None);
        }
    }

    fn plan(&mut self, message: &str, reply: &str) {
        ask(&mut self.app, message);
        answer(&mut self.app, reply);
    }

    fn agent(&mut self, role: AgentRole, event: AgentEvent) -> Option<Effect> {
        self.act(Action::Agent(role, event))
    }

    /// Queues and starts one task through Direct Queue.
    fn start_task(&mut self, text: &str) {
        self.app.prompt_mode = PromptMode::DirectQueue;
        self.app.input.insert(text);
        assert_eq!(self.act(Action::PromptSubmitted), None);
        self.app.prompt_mode = PromptMode::Planner;
        assert_eq!(
            self.act(Action::Queue(QueueAction::ToggleMode)),
            Some(Effect::CaptureBaseline)
        );
        self.act(Action::BaselineCaptured(Some("head-1".into())));
    }

    /// Completes the running task and returns the effect that follows its review.
    fn pass_task(&mut self) -> Option<Effect> {
        self.agent(Coder, AgentEvent::ThreadStarted("coder".into()));
        self.agent(Coder, AgentEvent::Completed);
        self.agent(Reviewer, AgentEvent::ReviewReady(PASS.into()));
        self.agent(Reviewer, AgentEvent::Completed)
    }

    fn need_skill(&mut self) {
        self.act(Action::DraftProfile(Coder, "user.skilled".into()));
        assert_eq!(
            self.app.planner.draft.as_ref().unwrap().coder_profile,
            "user.skilled"
        );
    }

    fn status(&self, index: usize) -> TaskStatus {
        self.app.queue.tasks()[index].status
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn skills_found(found: bool) -> Action {
    let skill = Skill {
        name: "custom-skill".into(),
        path: "/skills/custom/SKILL.md".into(),
        scope: "user".into(),
        enabled: true,
        plugin: None,
    };
    let skills = if found { vec![skill] } else { vec![] };
    Action::Skills(SkillAction::Report(Report::from_inventory_for_test(Ok(
        skills,
    ))))
}

#[test]
fn seigyo_starts_in_planner_mode() {
    let mut session = Session::new();
    assert_eq!(session.app.prompt_mode, PromptMode::Planner);
    for (w, h) in [(80, 24), (60, 19), (28, 10)] {
        let text = screen(&session.app, &mut session.view, w, h);
        assert!(h == 10 || text.contains("Prompt [Planner]"), "{text}");
    }
    for c in "Idea".chars() {
        session.press(key(KeyCode::Char(c)));
    }
    assert!(matches!(
        session.press(key(KeyCode::Enter)),
        Some(Effect::StartPlanner(_))
    ));
    assert!(session.app.queue.is_empty());
}

#[test]
fn ctrl_e_saves_the_draft_as_a_task_and_keeps_the_chat() {
    // The shortcut works from the prompt, the Planner pane and the full-size chat.
    for (focus, mode) in [
        (Focus::Prompt, Mode::Dashboard),
        (Focus::Planner, Mode::Dashboard),
        (Focus::Planner, Mode::Planner),
    ] {
        let mut session = Session::new();
        session.plan("Export", DRAFT);
        session.app.input.insert("unsent task");
        session.app.planner_input.insert("unsent message");
        (session.view.focus, session.view.mode) = (focus, mode);
        for (w, h) in [(80, 24), (28, 10)] {
            let text = screen(&session.app, &mut session.view, w, h);
            // The narrow prompt footer has room only for Enter and the mode.
            let hidden = w == 28 && focus == Focus::Prompt;
            assert!(
                hidden || text.contains("Ctrl+E Queue draft"),
                "{w}x{h}\n{text}"
            );
        }
        assert_eq!(session.press(ctrl('e')), None);

        let saved = session.store.load().unwrap();
        assert_eq!(saved.tasks(), session.app.queue.tasks());
        let task = &saved.tasks()[0];
        assert_eq!(task.title, "Add CSV export");
        assert_eq!(task.goal, "Add --csv");
        assert_eq!(task.acceptance_criteria, ["Header row"]);
        assert_eq!(
            (task.coder_profile.as_str(), task.reviewer_profile.as_str()),
            (CODER, REVIEWER)
        );
        // A restarted queue stays paused until the user resumes it.
        assert_eq!(task.status, TaskStatus::Queued);
        assert!(session.app.planner.draft.is_none());
        assert_eq!(session.app.input.text(), "unsent task");
        assert_eq!(session.app.planner_input.text(), "unsent message");
        let text = screen(&session.app, &mut session.view, 80, 24);
        assert!(text.contains("✓ Queued task #1: Add CSV export"), "{text}");
        assert!(!text.contains("Ctrl+E"), "{text}");

        // A second press cannot add the same draft again.
        assert_eq!(session.press(ctrl('e')), None);
        assert_eq!(session.app.queue.len(), 1);

        session.app.planner_input.take();
        let next = conversation(&ask(&mut session.app, "Next idea"));
        assert_eq!(next["current_draft"], Value::Null);
        let last = next["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["role"], "queue");
        assert_eq!(
            last["text"],
            "The developer queued the draft \"Add CSV export\" as task #1."
        );
    }
}

#[test]
fn a_blocked_draft_stays_and_the_reason_is_visible_at_every_size() {
    let completion = ActiveRun {
        task_id: TaskId::new(1),
        run_id: "run".into(),
    };
    type Block<'a> = &'a dyn Fn(&mut App);
    let cases: [(&str, &str, Block); 4] = [
        ("Press Ctrl+E again", "Busy. Ctrl+E after reply.", &|app| {
            ask(app, "Refine");
        }),
        ("a new idea", "New idea pending. Wait.", &|app| {
            ask(app, "Refine");
            send(app, AgentEvent::UnconfirmedStop("Lost.".into()));
            assert_eq!(app.update(Action::NewIdea), None);
        }),
        ("read-only", "Read-only: F8, then t.", &|app| {
            app.queue_ownership = QueueOwnershipState::ReadOnly {
                active_run: None,
                recovery_required: false,
            };
        }),
        ("F8 then S", "Save result: F8, then S.", &|app| {
            app.pending_run_completion = Some((completion.clone(), RunOutcome::Passed));
        }),
    ];
    for (reason, short, block) in cases {
        let mut session = Session::new();
        session.plan("Export", DRAFT);
        block(&mut session.app);
        let draft = session.app.planner.draft.clone();
        session.view.focus = Focus::Planner;
        assert_eq!(session.press(ctrl('e')), None);
        assert_eq!(session.app.planner.draft, draft);
        assert!(session.app.queue.is_empty());
        let notice = session.app.prompt_notice.clone().unwrap();
        assert!(notice.contains(reason), "{notice}");
        // A finding from the worker must not hide the answer to this key press.
        session.app.workflow.notice = Some("Old finding".into());
        for (w, h) in [(80, 24), (60, 19), (28, 10), (28, 24)] {
            for (focus, mode) in [
                (Focus::Planner, Mode::Dashboard),
                (Focus::Prompt, Mode::Dashboard),
                (Focus::Planner, Mode::Planner),
            ] {
                (session.view.focus, session.view.mode) = (focus, mode);
                let text = screen(&session.app, &mut session.view, w, h);
                // The full reason can wrap inside a word, so compare without spaces.
                let squash = |text: &str| text.split_whitespace().collect::<String>();
                let full = squash(&text).contains(&squash(reason));
                assert!(
                    text.contains(short) || (w > 28 && full),
                    "{w}x{h} {focus:?} {mode:?}\n{text}"
                );
            }
        }
    }

    let mut session = Session::new();
    assert_eq!(session.press(ctrl('e')), None);
    let notice = session.app.prompt_notice.as_deref().unwrap();
    assert!(notice.contains("describe an idea"), "{notice}");
}

#[test]
fn a_failed_save_keeps_the_draft_and_removes_the_task() {
    let mut session = Session::new();
    session.plan("Export", DRAFT);
    assert_eq!(session.press(ctrl('e')), None);
    session.plan("Import", &DRAFT.replace("export", "import"));
    let draft = session.app.planner.draft.clone();
    // Another session takes the queue after this one saved its first task.
    let (_other, saved) = session.store.try_take_ownership().unwrap();
    session.app.input.insert("unsent task");
    assert_eq!(session.press(ctrl('e')), None);
    assert_eq!(session.app.planner.draft, draft);
    assert_eq!(session.app.queue.tasks(), saved.tasks());
    assert_eq!(session.app.input.text(), "unsent task");
    assert!(session.app.queue_ownership.is_read_only());
    let notice = session.app.prompt_notice.as_deref().unwrap();
    assert!(notice.starts_with("Draft not queued: "), "{notice}");
    let text = screen(&session.app, &mut session.view, 28, 10);
    assert!(text.contains("Not saved. F8 for details."), "{text}");
}

#[test]
fn cancelling_draft_skill_setup_lets_an_auto_queue_continue() {
    for during_check in [true, false] {
        let mut session = Session::new();
        session.start_task("Task 1");
        session.app.prompt_mode = PromptMode::DirectQueue;
        session.app.input.insert("Task 2");
        assert_eq!(session.act(Action::PromptSubmitted), None);
        session.app.prompt_mode = PromptMode::Planner;
        session.plan("Export", DRAFT);
        session.need_skill();
        session.press(ctrl('e'));
        if !during_check {
            session.act(skills_found(false));
        }
        assert_eq!(session.pass_task(), None);
        assert_eq!(
            session.act(Action::Skills(SkillAction::Cancel)),
            Some(Effect::CaptureBaseline)
        );
        assert_eq!(session.status(1), TaskStatus::Running);
        assert_eq!(session.app.queue.len(), 2);
        assert!(session.app.planner.draft.is_some());
        let notice = session.app.prompt_notice.as_deref().unwrap();
        assert!(notice.starts_with("Draft not queued: "), "{notice}");
    }
}

/// Follows the steps in README.md and docs/usage.md.
#[test]
fn documented_keys_queue_and_start_a_draft_in_a_new_and_a_reopened_project() {
    let mut session = Session::new();
    for reopened in [false, true] {
        if reopened {
            let (app, store) = crate::startup(Some(&session.dir), &session.dir.join("project"));
            session.app = app;
            session.view = View::default();
            session.runtime = Runtime::with_queue_store(store);
        }
        ask(&mut session.app, "Export");
        // A press during the reply does nothing later. The user must press again.
        session.press(ctrl('e'));
        answer(&mut session.app, DRAFT);
        let before = session.app.queue.len();
        assert!(session.app.planner.draft.is_some());
        if reopened {
            session.press(ctrl('e'));
            assert_eq!(session.app.queue.len(), before);
            session.keys(&[KeyCode::F(8), KeyCode::Char('t'), KeyCode::Esc]);
        }
        session.press(ctrl('e'));
        assert_eq!(session.app.queue.len(), before + 1);
        assert!(session.app.planner.draft.is_none());
    }
    session.keys(&[KeyCode::F(8)]);
    assert_eq!(
        session.press(key(KeyCode::Char('p'))),
        Some(Effect::CaptureBaseline)
    );
}

#[test]
fn skill_setup_queues_the_draft_when_it_finishes_and_keeps_it_when_cancelled() {
    // Setup can finish with a found skill, or after the user skips a missing one.
    for found in [true, false] {
        let mut session = Session::new();
        session.plan("Export", DRAFT);
        session.need_skill();
        assert_eq!(
            session.press(ctrl('e')),
            Some(Effect::Skills(Job::Discover))
        );
        assert!(session.app.queue.is_empty() && session.app.planner.draft.is_some());
        assert_eq!(session.act(skills_found(found)), None);
        if !found {
            // Esc from the install form returns to the list and does not cancel the draft.
            session.act(Action::Skills(SkillAction::Source(false)));
            session.act(Action::Skills(SkillAction::Cancel));
            assert!(session.app.skills.open());
            assert!(session.app.prompt_notice.is_none());
            session.act(Action::Skills(SkillAction::Continue));
        }
        assert!(!session.app.skills.open());
        assert!(session.app.planner.draft.is_none());
        let saved = session.store.load().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved.tasks()[0].coder_profile, "user.skilled");
    }

    for during_check in [true, false] {
        let mut session = Session::new();
        session.plan("Export", DRAFT);
        session.need_skill();
        session.press(ctrl('e'));
        if !during_check {
            session.act(skills_found(false));
        }
        assert_eq!(session.act(Action::Skills(SkillAction::Cancel)), None);
        assert!(!session.app.skills.open());
        assert!(session.app.planner.draft.is_some());
        assert!(session.app.queue.is_empty());
        let text = screen(&session.app, &mut session.view, 80, 24);
        assert!(text.contains("Draft not queued: skill setup was"), "{text}");
        let text = screen(&session.app, &mut session.view, 28, 10);
        assert!(text.contains("Not queued: setup closed."), "{text}");
        // A later setup for something else must not queue the cancelled draft.
        session.app.prompt_mode = PromptMode::DirectQueue;
        session
            .app
            .assignments
            .use_for_session(Coder, "user.skilled")
            .unwrap();
        session.app.input.insert("Direct");
        assert_eq!(
            session.act(Action::PromptSubmitted),
            Some(Effect::Skills(Job::Discover))
        );
        session.act(skills_found(true));
        assert!(session.app.queue.is_empty());
        assert!(session.app.planner.draft.is_some());
    }
}

#[test]
fn a_failed_draft_save_after_skill_setup_still_starts_the_next_task() {
    let mut session = Session::new();
    session.start_task("Task 1");
    session.app.prompt_mode = PromptMode::DirectQueue;
    session.app.input.insert("Task 2");
    assert_eq!(session.act(Action::PromptSubmitted), None);
    session.app.prompt_mode = PromptMode::Planner;
    session.plan("Export", DRAFT);
    session.need_skill();
    session.press(ctrl('e'));
    assert_eq!(session.pass_task(), None);
    assert_eq!(session.status(1), TaskStatus::Queued);

    let Some(Effect::Queue(_)) = session.app.update(skills_found(true)) else {
        panic!("expected a save");
    };
    let busy = crate::app::QueueResult::Saved(Err(std::io::Error::from(
        std::io::ErrorKind::WouldBlock,
    )
    .into()));
    assert_eq!(
        session.act(Action::QueueResult(busy)),
        Some(Effect::CaptureBaseline)
    );
    assert_eq!(session.status(1), TaskStatus::Running);
    assert_eq!(session.app.queue.len(), 2);
    assert!(session.app.planner.draft.is_some());
}

#[test]
fn f7_assigns_profiles_to_the_draft_only() {
    let mut session = Session::new();
    session.view.focus = Focus::Planner;
    // Without a draft, F7 still opens the project profiles.
    session.keys(&[KeyCode::F(7)]);
    assert!(screen(&session.app, &mut session.view, 80, 24).contains("Next ["));
    session.keys(&[KeyCode::F(7)]);

    session.plan("Export", DRAFT);
    for mode in [Mode::Dashboard, Mode::Planner] {
        session.view.mode = mode;
        session.keys(&[KeyCode::F(7)]);
        let text = screen(&session.app, &mut session.view, 80, 24);
        assert!(text.contains("Profiles · Draft · Coder"), "{text}");
        assert!(text.contains("Add CSV export"), "{text}");
        session.keys(&[KeyCode::F(7)]);
        assert_eq!(session.view.mode, mode);
    }
    session.keys(&[KeyCode::F(7)]);
    let skilled = session
        .app
        .assignments
        .registry()
        .profiles()
        .position(|profile| profile.id == "user.skilled")
        .unwrap();
    session.keys(&[KeyCode::Up; 9]);
    session.keys(&vec![KeyCode::Down; skilled]);
    session.keys(&[KeyCode::Enter, KeyCode::Char('u')]);
    assert!(screen(&session.app, &mut session.view, 80, 24).contains("Draft profile updated."));
    session.keys(&[KeyCode::F(7)]);

    let profiles = |app: &App| {
        let draft = app.planner.draft.as_ref().unwrap();
        (draft.coder_profile.clone(), draft.reviewer_profile.clone())
    };
    let picked = ("user.skilled".to_owned(), REVIEWER.to_owned());
    assert_eq!(profiles(&session.app), picked);
    assert_eq!(session.app.assignments.selected(Coder).0.id, CODER);
    // A revised draft keeps the choice. The draft after Ctrl+E starts from the defaults.
    session.plan("Refine", &DRAFT.replace("--csv", "--csv <path>"));
    assert_eq!(profiles(&session.app), picked);
    session.press(ctrl('e'));
    session.act(skills_found(true));
    assert_eq!(session.app.queue.len(), 1);
    session.plan("Import", DRAFT);
    assert_eq!(profiles(&session.app), (CODER.into(), REVIEWER.into()));
}

#[test]
fn a_task_planned_during_another_task_starts_when_the_first_one_passes() {
    let mut session = Session::new();
    session.start_task("Task 1");
    assert_eq!(session.status(0), TaskStatus::Running);

    session.plan("Export", QUESTION);
    session.plan("Fail if it exists", DRAFT);
    session.need_skill();
    assert_eq!(
        session.press(ctrl('e')),
        Some(Effect::Skills(Job::Discover))
    );
    // The worker continues while setup is open.
    session.agent(Coder, AgentEvent::Activity("Testing".into()));
    assert_eq!(session.app.coder.activity, "Testing");
    assert_eq!(session.act(skills_found(true)), None);
    assert_eq!(session.status(0), TaskStatus::Running);
    assert_eq!(session.status(1), TaskStatus::Queued);

    // Starting the task checks its skill again, because it can change while the task waits.
    assert_eq!(session.pass_task(), Some(Effect::Skills(Job::Discover)));
    assert_eq!(
        session.act(skills_found(true)),
        Some(Effect::CaptureBaseline)
    );
    assert_eq!(session.status(0), TaskStatus::Passed);
    assert_eq!(session.status(1), TaskStatus::Running);
    // Planning continues beside the second task too.
    ask(&mut session.app, "Another idea");

    match session.act(Action::BaselineCaptured(Some("head-2".into()))) {
        Some(Effect::StartAgent { request, profile }) => {
            assert_eq!(request.role, Coder);
            assert!(request.prompt.contains("Add --csv"), "{}", request.prompt);
            assert!(request.prompt.contains("Header row"), "{}", request.prompt);
            assert_eq!(profile.id, "user.skilled");
            assert_eq!(
                profile.skills,
                [("custom-skill".into(), "/skills/custom/SKILL.md".into())]
            );
        }
        other => panic!("expected the Coder, got {other:?}"),
    }
    session.agent(Coder, AgentEvent::ThreadStarted("coder-2".into()));
    match session.agent(Coder, AgentEvent::Completed) {
        Some(Effect::StartAgent { request, .. }) => {
            assert_eq!(request.role, Reviewer);
            assert!(request.prompt.contains("head-2"), "{}", request.prompt);
        }
        other => panic!("expected the Reviewer, got {other:?}"),
    }
    session.agent(Reviewer, AgentEvent::ReviewReady(PASS.into()));
    assert_eq!(session.agent(Reviewer, AgentEvent::Completed), None);
    let saved = session.store.load().unwrap();
    assert!(
        saved
            .tasks()
            .iter()
            .all(|task| task.status == TaskStatus::Passed)
    );
    assert!(session.app.planner.is_running());
}
