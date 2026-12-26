use super::{AgentRole::*, *};

fn check(assignments: &Assignments, role: AgentRole, id: &str, source: Source) {
    let (profile, actual) = assignments.selected(role);
    assert_eq!(profile.id, id);
    assert_eq!(actual, source);
}

#[test]
fn no_configuration_selects_each_roles_builtin() {
    let assignments = Assignments::default();
    check(&assignments, Coder, CODER, Source::Builtin);
    check(&assignments, Reviewer, REVIEWER, Source::Builtin);
}

#[test]
fn temporary_choices_are_independent_and_clear_restores_each_default() {
    let mut assignments = Assignments::new(
        Registry::default(),
        Some(REVIEWER.into()),
        Some(CODER.into()),
    );
    assignments.use_for_session(Coder, CODER).unwrap();
    assignments.use_for_session(Reviewer, REVIEWER).unwrap();
    check(&assignments, Coder, CODER, Source::Session);
    check(&assignments, Reviewer, REVIEWER, Source::Session);
    assert!(assignments.use_for_session(Coder, "user.missing").is_err());
    check(&assignments, Coder, CODER, Source::Session);
    assignments.clear_override(Coder);
    check(&assignments, Coder, REVIEWER, Source::Project);
    check(&assignments, Reviewer, REVIEWER, Source::Session);
    assignments.clear_override(Reviewer);
    check(&assignments, Reviewer, CODER, Source::Project);
}

#[test]
fn invalid_saved_ids_remain_available_for_repair() {
    let mut assignments = Assignments::new(
        Registry::default(),
        Some("user.missing".into()),
        Some(CODER.into()),
    );
    check(&assignments, Coder, CODER, Source::Builtin);
    check(&assignments, Reviewer, CODER, Source::Project);
    assignments.use_for_session(Coder, REVIEWER).unwrap();
    check(&assignments, Coder, REVIEWER, Source::Session);
    assignments.clear_override(Coder);
    check(&assignments, Coder, CODER, Source::Builtin);
    assert_eq!(
        assignments.role(Coder).project_default(),
        Some("user.missing")
    );
}
