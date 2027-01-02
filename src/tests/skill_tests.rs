use super::*;
use crate::{
    app::{Action as AppAction, App, Effect},
    event::{AgentEvent::*, AgentRole},
    launch::TaskProfiles,
};
use seigyo::profiles::Registry;
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "seigyo-setup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn assignments(&self, skills: &[&str], rule: &str) -> Assignments {
        let header = serde_json::json!({"name":"Parent","skills":skills});
        fs::write(
            self.0.join("parent.md"),
            format!("---\n{header}\n---\n{rule}"),
        )
        .unwrap();
        fs::write(
            self.0.join("child.md"),
            "---\n{\"name\":\"Child\",\"extends\":\"user.parent\"}\n---\nChild rule",
        )
        .unwrap();
        fs::write(
            self.0.join("other.md"),
            "---\n{\"name\":\"Other\",\"skills\":[\"unused\"]}\n---\nOther",
        )
        .unwrap();
        Assignments::new(
            Registry::load(&self.0),
            Some("user.child".into()),
            Some("user.parent".into()),
        )
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn skill(name: &str, path: &str) -> Skill {
    Skill {
        name: name.into(),
        path: path.into(),
        scope: "user".into(),
        plugin: None,
        enabled: true,
    }
}
fn inventory(items: Vec<Skill>) -> Action {
    Action::Report(Report {
        inventory: Ok(items),
        installation: None,
    })
}
fn setup(app: &mut App, action: Action) -> Option<Effect> {
    app.update(AppAction::Skills(action))
}
fn render(app: &App, w: u16, h: u16) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| crate::ui::draw(f, app, &mut Default::default()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn inherited_names_are_grouped_and_each_duplicate_needs_an_explicit_choice() {
    let dir = Temp::new();
    for second in [true, false] {
        let mut app = App::with_assignments(
            dir.assignments(&["a", "b", "missing", "other", "unique"], "rule"),
        );
        app.prompt_mode = crate::app::PromptMode::DirectQueue;
        app.queue.resume();
        app.input.insert("draft");
        assert_eq!(
            setup(&mut app, Action::Check),
            Some(Effect::Skills(Job::Discover))
        );
        setup(
            &mut app,
            inventory(vec![
                skill("a", "/1"),
                skill("a", "/2"),
                skill("b", "/3"),
                skill("b", "/4"),
                skill("unique", "/5"),
            ]),
        );
        let text = render(&app, 85, 22);
        assert_eq!(text.matches("Coder + Reviewer").count(), 4);
        for label in [
            "a ·", "b ·", "/1", "/2", "missing", "other", "user", "Missing",
        ] {
            assert!(text.contains(label), "{label}");
        }
        assert!(!text.contains("unused"));
        assert!(render(&app, 28, 10).contains("Skill setup"));
        for action in [
            AppAction::PromptSubmitted,
            AppAction::ManualReview,
            AppAction::ManualRevision,
        ] {
            assert_eq!(app.update(action), None);
        }
        setup(&mut app, Action::Continue);
        assert!(app.skills.open());
        if second {
            setup(&mut app, Action::Move(true));
        }
        setup(&mut app, Action::Select);
        setup(&mut app, Action::Select);
        setup(&mut app, Action::Continue);
        assert!(!app.skills.open());
        assert_eq!(setup(&mut app, Action::Check), None);
        assert_eq!(
            app.update(AppAction::PromptSubmitted),
            Some(Effect::CaptureBaseline)
        );
        let Some(Effect::StartAgent { profile, request }) =
            app.update(AppAction::BaselineCaptured(None))
        else {
            panic!()
        };
        assert_eq!(request.prompt, "draft");
        assert_eq!(
            profile.skills,
            vec![
                ("a".into(), if second { "/2".into() } else { "/1".into() }),
                ("b".into(), "/3".into()),
                ("unique".into(), "/5".into())
            ]
        );
    }
}

#[test]
fn failed_inventory_requires_a_choice_and_disabled_skills_can_be_retried() {
    let dir = Temp::new();
    let mut app = App::with_assignments(dir.assignments(&["a"], "instructions"));
    app.input.insert("draft");
    for _ in 0..2 {
        assert_eq!(
            app.update(AppAction::ManualReview),
            Some(Effect::Skills(Job::Discover))
        );
        setup(&mut app, Action::Report(Report::interrupted()));
        assert!(render(&app, 60, 19).contains("Cannot verify skills"));
        setup(&mut app, Action::Source(false));
        assert!(matches!(app.skills.screen, Screen::Failed(_)));
        setup(&mut app, Action::Cancel);
        assert!(!app.skills.open());
        assert_eq!(app.input.text(), "draft");
    }
    setup(&mut app, Action::Check);
    setup(&mut app, Action::Report(Report::interrupted()));
    assert_eq!(
        setup(&mut app, Action::Retry),
        Some(Effect::Skills(Job::Discover))
    );
    let mut disabled = skill("a", "/disabled");
    disabled.enabled = false;
    setup(&mut app, inventory(vec![disabled]));
    assert!(render(&app, 60, 19).contains("Disabled"));
    setup(&mut app, Action::Retry);
    setup(&mut app, inventory(vec![skill("a", "/enabled")]));
    assert!(!app.skills.open());
    let Some(Effect::StartAgent { profile, .. }) = app.update(AppAction::ManualReview) else {
        panic!()
    };
    assert_eq!(profile.skills[0].1, "/enabled");
    assert_eq!(profile.instructions, "instructions");
    app.update(AppAction::Agent(Reviewer, Cancelled));
    app.assignments = dir.assignments(&["a", "new"], "new instructions");
    setup(&mut app, Action::Check);
    assert_eq!(app.skills.rows.len(), 1);
    setup(&mut app, Action::Report(Report::interrupted()));
    setup(&mut app, Action::Continue);
    let Some(Effect::StartAgent { profile, .. }) = app.update(AppAction::ManualReview) else {
        panic!()
    };
    assert!(profile.skills.is_empty());
    assert_eq!(profile.instructions, "new instructions");
    assert_eq!(app.input.text(), "draft");
}

#[test]
fn frozen_profiles_survive_revision_retries_and_changes_to_a_parent() {
    let dir = Temp::new();
    let mut assignments = dir.assignments(&["a"], "old");
    assignments
        .use_for_session(Reviewer, "builtin.reviewer")
        .unwrap();
    let mut app = App::with_assignments(assignments);
    app.prompt_mode = crate::app::PromptMode::DirectQueue;
    app.queue.resume();
    setup(&mut app, Action::Check);
    setup(&mut app, inventory(vec![skill("a", "/first")]));
    app.input.insert("original");
    app.update(AppAction::PromptSubmitted);
    app.assignments = dir.assignments(&["a"], "changed");
    app.assignments
        .use_for_session(Reviewer, "builtin.reviewer")
        .unwrap();
    app.skills
        .choices
        .insert("a".into(), Some("/second".into()));
    let initial = app.update(AppAction::BaselineCaptured(Some("commit".into())));
    let Some(Effect::StartAgent { profile: old, .. }) = initial else {
        panic!()
    };
    assert_eq!(old.instructions, "old\n\nChild rule");
    assert_eq!(old.skills[0].1, "/first");
    let thread = |role: AgentRole| AppAction::Agent(role, ThreadStarted(format!("{role:?}")));
    app.update(thread(Coder));
    let Some(Effect::StartAgent {
        profile: review,
        request,
    }) = app.update(AppAction::Agent(Coder, Completed))
    else {
        panic!()
    };
    assert!(review.skills.is_empty());
    assert!(!review.instructions.contains("## Response format"));
    assert_eq!(request.prompt.matches("## Response format").count(), 1);
    app.update(thread(Reviewer));
    for automatic in [true, false] {
        app.update(AppAction::Agent(
            Reviewer,
            ReviewReady(r#"{"verdict":"CHANGES_REQUESTED","findings":"fix"}"#.into()),
        ));
        let result = app.update(AppAction::Agent(Reviewer, Completed));
        let revision = if automatic {
            result
        } else {
            assert_eq!(result, None);
            app.update(AppAction::ManualRevision)
        };
        let Some(Effect::StartAgent { profile, request }) = revision else {
            panic!()
        };
        assert_eq!(profile, old);
        assert_eq!(request.thread_id.as_deref(), Some("Coder"));
        assert!(!request.prompt.contains("/first"));
        let Some(Effect::StartAgent { profile, request }) =
            app.update(AppAction::Agent(Coder, Completed))
        else {
            panic!()
        };
        assert_eq!(profile, review);
        assert_eq!(request.thread_id.as_deref(), Some("Reviewer"));
    }
    app.update(AppAction::Agent(Reviewer, Failed("retry".into())));
    let Some(Effect::StartAgent { profile, .. }) = app.update(AppAction::ManualReview) else {
        panic!()
    };
    assert_eq!(profile, review);
    app.update(AppAction::Agent(Reviewer, Cancelled));
    app.queue.resume();
    app.input.insert("next");
    app.update(AppAction::PromptSubmitted);
    let Some(Effect::StartAgent { profile, request }) =
        app.update(AppAction::BaselineCaptured(None))
    else {
        panic!()
    };
    assert!(request.thread_id.is_none());
    assert_eq!(profile.skills[0].1, "/second");
    assert!(profile.instructions.contains("changed"));
    assert_eq!(app.reviewer.thread_id.as_deref(), Some("Reviewer"));
    app.update(AppAction::Agent(Coder, Failed("failed".into())));
    assert!(!app.can_revise());
    assert!(app.coder.thread_id.is_none());
}

#[test]
fn changing_just_the_selected_copy_invalidates_the_thread() {
    let dir = Temp::new();
    let assignments = dir.assignments(&["a"], "same");
    let mut session = crate::session::AgentSession::new();
    for (i, path) in ["/a", "/a", "/b"].iter().enumerate() {
        let choices = Choices::from([("a".into(), Some(path.to_string()))]);
        session.select_profile(TaskProfiles::capture(&assignments, &choices).get(Coder));
        assert_eq!(session.thread_id.is_some(), i == 1);
        session.thread_id = Some("thread".into());
    }
}

async fn accepted(home: &std::path::Path, name: &str) -> Result<(), String> {
    assert!(
        home.join(".agents/skills")
            .join(name)
            .join("SKILL.md")
            .is_file()
    );
    Ok(())
}

fn preview(app: &mut App, git: bool, source: &str) {
    for input in [
        Action::Source(git),
        Action::Type(source.into()),
        Action::Select,
    ] {
        assert_eq!(setup(app, input), None);
    }
    let text = render(app, 140, 20);
    assert!(
        text.contains("Confirm install") && text.contains(source) && text.contains("Destination:")
    );
}

#[tokio::test]
async fn installs_require_confirmation_and_verified_copies_survive_partial_failure() {
    let dir = Temp::new();
    let mut app = App::with_assignments(dir.assignments(&["alpha", "beta"], "rule"));
    let destination = dir.0.join("home/.agents/skills");
    app.skills.directory = Some(destination.clone());
    setup(&mut app, Action::Check);
    setup(&mut app, inventory(vec![]));
    let source = dir.0.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("SKILL.md"),
        "---\nname: alpha\ndescription: local\n---\nA",
    )
    .unwrap();
    preview(&mut app, false, source.to_str().unwrap());
    setup(&mut app, Action::Cancel);
    assert!(!destination.exists());
    preview(&mut app, false, source.to_str().unwrap());
    let Some(Effect::Skills(Job::Install(plan))) = setup(&mut app, Action::Confirm) else {
        panic!()
    };
    assert_eq!(plan.destination, destination.join("alpha"));
    let path = install::run(plan.clone(), &WatchdogHandle::default(), accepted)
        .await
        .unwrap();
    assert!(
        install::run(plan, &WatchdogHandle::default(), accepted)
            .await
            .is_err()
    );
    setup(
        &mut app,
        Action::Report(Report {
            inventory: Ok(vec![skill("alpha", &path)]),
            installation: Some(Ok(path.clone())),
        }),
    );
    assert_eq!(app.skills.rows.len(), 1);
    preview(&mut app, false, source.to_str().unwrap());
    let Some(Effect::Skills(Job::Install(plan))) = setup(&mut app, Action::Confirm) else {
        panic!()
    };
    let failed = install::run(plan, &WatchdogHandle::default(), accepted).await;
    assert!(failed.is_err());
    setup(
        &mut app,
        Action::Report(Report {
            inventory: Ok(vec![skill("alpha", &path)]),
            installation: Some(failed),
        }),
    );
    assert!(render(&app, 80, 24).contains("SKILL.md"));
    assert!(app.skills.open() && !destination.join("beta").exists());
    assert_eq!(
        setup(&mut app, Action::Retry),
        Some(Effect::Skills(Job::Discover))
    );
    setup(&mut app, inventory(vec![skill("alpha", &path)]));
    setup(&mut app, Action::Continue);
    assert!(!app.skills.open());
    assert_eq!(app.skills.choices["alpha"], Some(path));
    assert_eq!(app.skills.choices["beta"], None);
}

#[tokio::test]
async fn git_install_reads_the_selected_directory_without_repository_metadata() {
    let dir = Temp::new();
    let repo = dir.0.join("repository");
    fs::create_dir_all(repo.join("tools/demo")).unwrap();
    fs::write(
        repo.join("tools/demo/SKILL.md"),
        "---\nname: demo\ndescription: example\n---\nFrom Git",
    )
    .unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "tools"],
        &["commit", "-qm", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&repo)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid"
                ])
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let mut app = App::with_assignments(dir.assignments(&["demo"], "rule"));
    app.skills.directory = Some(dir.0.join("skills"));
    setup(&mut app, Action::Check);
    setup(&mut app, inventory(vec![]));
    preview(&mut app, true, &format!("{}#tools/demo", repo.display()));
    let Some(Effect::Skills(Job::Install(mut plan))) = setup(&mut app, Action::Confirm) else {
        panic!()
    };
    let path = install::run(plan.clone(), &WatchdogHandle::default(), accepted)
        .await
        .unwrap();
    assert!(fs::read_to_string(&path).unwrap().ends_with("From Git"));
    assert!(!plan.destination.join(".git").exists());
    setup(
        &mut app,
        Action::Report(Report {
            inventory: Ok(vec![skill("demo", &path)]),
            installation: Some(Ok(path)),
        }),
    );
    assert!(!app.skills.open());
    plan.source = format!("{}#../outside", repo.display());
    assert!(
        install::run(plan, &WatchdogHandle::default(), accepted)
            .await
            .is_err()
    );
}

#[test]
fn no_references_skip_discovery_and_esc_cancels_an_inflight_check() {
    let mut app = App::new();
    assert_eq!(setup(&mut app, Action::Check), None);
    let dir = Temp::new();
    app.assignments = dir.assignments(&["demo"], "rule");
    app.input.insert("unsent");
    assert_eq!(
        app.update(AppAction::PromptSubmitted),
        Some(Effect::Skills(Job::Discover))
    );
    assert_eq!(
        setup(&mut app, Action::Cancel),
        Some(Effect::Skills(Job::Cancel))
    );
    setup(&mut app, inventory(vec![skill("demo", "/stale")]));
    assert!(!app.skills.open() && app.skills.choices.is_empty());
    assert_eq!(app.input.text(), "unsent");
    assert_eq!(
        app.update(AppAction::PromptSubmitted),
        Some(Effect::Skills(Job::Discover))
    );
}

#[test]
fn verification_does_not_silently_substitute_another_copy() {
    let dir = Temp::new();
    let mut app = App::with_assignments(dir.assignments(&["demo"], "rule"));
    app.skills.directory = Some(dir.0.join("skills"));
    setup(&mut app, Action::Check);
    setup(&mut app, inventory(vec![]));
    preview(&mut app, false, "/first");
    setup(&mut app, Action::Confirm);
    setup(
        &mut app,
        Action::Report(Report {
            inventory: Ok(vec![skill("demo", "/other/SKILL.md")]),
            installation: Some(Ok("/first/SKILL.md".into())),
        }),
    );
    assert!(app.skills.open());
    assert!(app.skills.choices.is_empty());
    assert!(render(&app, 80, 24).contains("did not enable"));
    setup(&mut app, Action::Select);
    assert_eq!(
        app.skills.choices["demo"].as_deref(),
        Some("/other/SKILL.md")
    );
}

#[test]
fn display_only_edits_keep_the_thread_but_instruction_and_id_changes_reset_it() {
    let dir = Temp::new();
    let mut session = crate::session::AgentSession::new();
    for (file, name, rule, keep) in [
        ("one", "Initial", "first", false),
        ("one", "Renamed", "first", true),
        ("one", "Renamed", "second", false),
        ("two", "Renamed", "second", false),
    ] {
        fs::write(
            dir.0.join(format!("{file}.md")),
            format!("---\n{{\"name\":\"{name}\"}}\n---\n{rule}"),
        )
        .unwrap();
        let assignments =
            Assignments::new(Registry::load(&dir.0), Some(format!("user.{file}")), None);
        let profile = TaskProfiles::capture(&assignments, &Choices::new()).get(Coder);
        session.select_profile(profile);
        assert_eq!(session.thread_id.is_some(), keep);
        session.begin_turn();
        session.handle_event(ThreadStarted("thread".into()));
        session.handle_event(Completed);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn local_install_rejects_links_and_cleans_up_failed_copies() {
    let dir = Temp::new();
    let source = dir.0.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("SKILL.md"),
        "---\nname: demo\ndescription: test\n---\nTest",
    )
    .unwrap();
    std::os::unix::fs::symlink(dir.0.join("unrelated"), source.join("link")).unwrap();
    let destination = dir.0.join("skills/demo");
    let result = install::run(
        Install {
            name: "demo".into(),
            git: false,
            source: source.to_string_lossy().into_owned(),
            destination: destination.clone(),
        },
        &WatchdogHandle::default(),
        accepted,
    )
    .await;
    assert!(result.is_err());
    assert!(!destination.exists());
}

#[test]
fn install_refresh_reopens_stale_paths_but_keeps_valid_choices_and_omissions() {
    let dir = Temp::new();
    for state in ["removed", "disabled", "replaced"] {
        let mut app = App::with_assignments(dir.assignments(&["a", "b", "keep", "omit"], "rule"));
        app.skills.directory = Some(dir.0.join("skills"));
        app.skills.choices.insert("omit".into(), None);
        setup(&mut app, Action::Check);
        setup(
            &mut app,
            inventory(vec![skill("a", "/old"), skill("keep", "/chosen")]),
        );
        let frozen = TaskProfiles::capture(&app.assignments, &app.skills.choices);
        preview(&mut app, false, "/source");
        assert!(matches!(
            setup(&mut app, Action::Confirm),
            Some(Effect::Skills(Job::Install(_)))
        ));
        let mut items = vec![
            skill("b", "/installed"),
            skill("keep", "/chosen"),
            skill("keep", "/other"),
            skill("omit", "/new"),
        ];
        match state {
            "disabled" => items.push(Skill {
                enabled: false,
                ..skill("a", "/old")
            }),
            "replaced" => items.push(skill("a", "/replacement")),
            _ => items.push(skill("renamed", "/old")),
        }
        setup(
            &mut app,
            Action::Report(Report {
                inventory: Ok(items.clone()),
                installation: Some(Ok("/installed".into())),
            }),
        );
        assert!(matches!(app.skills.screen, Screen::Choose));
        assert_eq!(app.skills.rows.len(), 1);
        assert_eq!(app.skills.rows[0].name, "a");
        assert_eq!(app.skills.rows[0].roles, "Coder + Reviewer");
        assert!(!app.skills.choices.contains_key("a"));
        assert_eq!(app.skills.choices["b"].as_deref(), Some("/installed"));
        assert_eq!(app.skills.choices["keep"].as_deref(), Some("/chosen"));
        assert_eq!(app.skills.choices["omit"], None);
        assert_eq!(frozen.get(AgentRole::Coder).skills[0].1, "/old");
        setup(&mut app, Action::Retry);
        setup(&mut app, inventory(items));
        assert!(app.skills.open());
        if state == "replaced" {
            setup(&mut app, Action::Select);
            assert_eq!(app.skills.choices["a"].as_deref(), Some("/replacement"));
        } else {
            setup(&mut app, Action::Continue);
            assert_eq!(app.skills.choices["a"], None);
        }
        assert!(!app.skills.open());
    }
}

#[tokio::test]
async fn rejected_stage_leaves_no_install_and_a_retry_publishes_only_validated_files() {
    let dir = Temp::new();
    let source = dir.0.join("source");
    fs::create_dir(&source).unwrap();
    let manifest = source.join("SKILL.md");
    let invalid = "---\nname: demo\n---\nMissing description";
    fs::write(&manifest, invalid).unwrap();
    let plan = Install {
        name: "demo".into(),
        git: false,
        source: source.to_string_lossy().into_owned(),
        destination: dir.0.join("skills/demo"),
    };
    let mut staged_home = PathBuf::new();
    let rejected = install::run(
        plan.clone(),
        &WatchdogHandle::default(),
        async |home, name| {
            staged_home = home.to_owned();
            let copy = home.join(".agents/skills").join(name).join("SKILL.md");
            assert_eq!(fs::read_to_string(copy).unwrap(), invalid);
            assert!(!plan.destination.exists());
            Err("missing description".into())
        },
    )
    .await;
    assert_eq!(rejected.unwrap_err(), "missing description");
    assert!(!staged_home.exists());
    assert!(!plan.destination.exists());

    let valid = "---\nname: demo\ndescription: valid\n---\nValidated";
    fs::write(&manifest, valid).unwrap();
    let path = install::run(
        plan.clone(),
        &WatchdogHandle::default(),
        async |home, name| {
            accepted(home, name).await?;
            assert!(!plan.destination.exists());
            fs::write(&manifest, invalid).unwrap();
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), valid);
}

#[cfg(unix)]
#[tokio::test]
async fn selected_directory_link_is_rejected_before_canonicalization() {
    let dir = Temp::new();
    let source = dir.0.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("SKILL.md"),
        "---\nname: demo\ndescription: test\n---\nTest",
    )
    .unwrap();
    let alias = dir.0.join("alias");
    std::os::unix::fs::symlink(source, &alias).unwrap();
    for suffix in ["", "/", "/."] {
        let plan = Install {
            name: "demo".into(),
            git: false,
            source: format!("{}{suffix}", alias.display()),
            destination: dir.0.join("skills/demo"),
        };
        let error = install::run(plan.clone(), &WatchdogHandle::default(), accepted)
            .await
            .unwrap_err();
        assert!(error.contains("links are not supported"));
        assert!(!plan.destination.exists());
    }
}

#[test]
fn unverified_install_requires_consent_for_a_replacement_after_retry_or_resubmission() {
    let dir = Temp::new();
    let confirmed = "/user/demo/SKILL.md";
    let other = "/repo/demo/SKILL.md";
    for outcome in ["disabled", "offline", "interrupted"] {
        for cancel in [false, true] {
            for restored in [false, true] {
                let mut app = App::with_assignments(dir.assignments(&["demo"], "rule"));
                app.prompt_mode = crate::app::PromptMode::DirectQueue;
                app.skills.directory = Some("/user".into());
                app.input.insert("draft");
                setup(&mut app, Action::Check);
                setup(&mut app, inventory(vec![]));
                preview(&mut app, false, "/source");
                setup(&mut app, Action::Confirm);
                let mut original = skill("demo", confirmed);
                original.enabled = false;
                setup(
                    &mut app,
                    Action::Report(match outcome {
                        "interrupted" => Report::interrupted(),
                        "offline" => Report {
                            installation: Some(Ok(confirmed.into())),
                            inventory: Err("offline".into()),
                        },
                        _ => Report {
                            installation: Some(Ok(confirmed.into())),
                            inventory: Ok(vec![original.clone()]),
                        },
                    }),
                );
                assert!(app.skills.open());
                assert!(app.skills.choices.is_empty());
                let effect = if cancel {
                    setup(&mut app, Action::Cancel);
                    app.update(AppAction::PromptSubmitted)
                } else {
                    setup(&mut app, Action::Retry)
                };
                assert_eq!(effect, Some(Effect::Skills(Job::Discover)));
                original.enabled = restored;
                setup(&mut app, inventory(vec![original, skill("demo", other)]));
                if !restored {
                    assert!(matches!(app.skills.screen, Screen::Choose));
                    assert!(app.skills.choices.is_empty());
                    assert_eq!(app.update(AppAction::PromptSubmitted), None);
                    setup(&mut app, Action::Select);
                }
                assert!(!app.skills.open());
                assert_eq!(
                    app.skills.choices["demo"].as_deref(),
                    Some(if restored { confirmed } else { other })
                );
                assert_eq!(app.input.text(), "draft");
            }
        }
    }
}
