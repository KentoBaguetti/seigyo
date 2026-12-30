use super::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "seigyo-profiles-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn add(&self, file: &str, header: &str, body: &str) {
        fs::write(self.0.join(file), format!("---\n{header}\n---\n{body}\n")).unwrap();
    }

    fn load(&self) -> Registry {
        Registry::load(&self.0)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn absent_personal_directory_needs_no_setup() {
    let dir = Directory::new();
    let missing = dir.0.join("agents");
    let registry = Registry::load(&missing);
    assert!(!missing.exists());
    assert!(registry.diagnostics().is_empty());
    assert_eq!(registry.profiles().count(), 2);
    for (id, name) in [(CODER, "Coder"), (REVIEWER, "Reviewer")] {
        let profile = registry.get(id).unwrap();
        assert_eq!(profile.local.name, name);
        assert!(profile.local.extends.is_none());
        assert!(!profile.instructions.is_empty());
        assert!(profile.skills.is_empty());
    }
    assert!(
        !registry
            .get(REVIEWER)
            .unwrap()
            .instructions
            .contains("## Response format")
    );
}

#[test]
fn file_name_determines_id_and_cannot_replace_a_builtin() {
    let dir = Directory::new();
    dir.add("Coder.md", r#"{"name":"Different"}"#, "custom");
    let registry = dir.load();
    assert_eq!(registry.get("user.coder").unwrap().instructions, "custom");
    assert_eq!(registry.get(CODER).unwrap().local.name, "Coder");
    dir.add("Coder.md", r#"{"name":"Renamed"}"#, "edited");
    assert_eq!(dir.load().get("user.coder").unwrap().local.name, "Renamed");
    assert_eq!(registry.get("user.coder").unwrap().instructions, "custom");
}

#[test]
fn three_levels_resolve_parent_first_without_affecting_siblings() {
    let dir = Directory::new();
    dir.add(
        "root.md",
        r#"{"name":"Base", "skills":["a","b","a"]}"#,
        "Base rule",
    );
    dir.add(
        "mid.md",
        r#"{"name":"Middle","extends":"user.root","skills":["b","c"]}"#,
        "Middle rule",
    );
    dir.add(
        "child.md",
        r#"{"name":"Child","extends":"user.mid","skills":["d","a","d"]}"#,
        "Child rule",
    );
    dir.add(
        "sibling.md",
        r#"{"name":"Sibling","extends":"user.mid"}"#,
        "Sibling rule",
    );
    let registry = dir.load();
    assert!(registry.diagnostics().is_empty());
    let child = registry.get("user.child").unwrap();
    assert_eq!(child.instructions, "Base rule\n\nMiddle rule\n\nChild rule");
    assert_eq!(child.skills, ["a", "b", "c", "d"]);
    assert_eq!(child.local.instructions, "Child rule");
    assert_eq!(child.local.skills, ["d", "a", "d"]);
    let sibling = registry.get("user.sibling").unwrap();
    assert_eq!(
        sibling.instructions,
        "Base rule\n\nMiddle rule\n\nSibling rule"
    );
    assert_eq!(sibling.skills, ["a", "b", "c"]);
    assert_eq!(registry.get("user.root").unwrap().instructions, "Base rule");
}

#[test]
fn extends_builtins_with_optional_body_and_namespaced_skills() {
    let dir = Directory::new();
    dir.add(
        "review.md",
        r#"{"name":"Review","extends":"builtin.reviewer","skills":["asd-ste100","plugin:check"]}"#,
        "",
    );
    dir.add(
        "rust.md",
        r#"{"name":"Rust","extends":"builtin.coder"}"#,
        "Check ownership.",
    );
    let registry = dir.load();
    let review = registry.get("user.review").unwrap();
    assert_eq!(
        review.instructions,
        registry.get(REVIEWER).unwrap().instructions
    );
    assert_eq!(review.skills, ["asd-ste100", "plugin:check"]);
    assert_eq!(
        registry.get("user.rust").unwrap().instructions,
        format!(
            "{}\n\nCheck ownership.",
            registry.get(CODER).unwrap().instructions
        )
    );
}

#[test]
fn multiline_json_and_markdown_keep_indentation_and_horizontal_rules() {
    let dir = Directory::new();
    fs::write(
        dir.0.join("test.md"),
        "---\r\n{\r\n  \"name\": \"日本語\"\r\n}\r\n---\r\n    code\r\n---\r\n# Next\r\n",
    )
    .unwrap();
    let registry = dir.load();
    let profile = registry.get("user.test").unwrap();
    assert_eq!(profile.local.name, "日本語");
    assert_eq!(profile.instructions, "    code\n---\n# Next");
}

#[test]
fn malformed_sources_do_not_hide_valid_profiles() {
    let dir = Directory::new();
    dir.add("valid.md", r#"{"name":"Valid"}"#, "ok");
    dir.add("ignore.txt", "invalid", "ignored");
    fs::create_dir(dir.0.join("folder.md")).unwrap();
    let invalid = [
        "no header",
        "---\n{}",
        "---\n{bad}\n---",
        "---\n{}\n---",
        "---\n[\"a\",null,[]]\n---",
        "---\n{\"name\":\"  \"}\n---",
        "---\n{\"name\":\"a\",\"name\":\"b\"}\n---",
        "---\n{\"name\":\"a\",\"sandbox\":\"workspace-write\"}\n---",
        "---\n{\"name\":\"a\",\"skills\":[\"bad name\"]}\n---",
        "---\n{\"name\":\"a\",\"extends\":\"../outside\"}\n---",
    ];
    for (i, text) in invalid.iter().enumerate() {
        fs::write(dir.0.join(format!("bad{i}.md")), text).unwrap();
    }
    fs::write(dir.0.join("broken.md"), [0xff]).unwrap();
    fs::write(dir.0.join("invalid id.md"), "invalid").unwrap();
    let registry = dir.load();
    assert_eq!(registry.profiles().count(), 3);
    assert_eq!(registry.get("user.valid").unwrap().instructions, "ok");
    assert_eq!(registry.diagnostics().len(), invalid.len() + 2);
    for error in registry.diagnostics() {
        assert!(error.path.is_file());
        assert!(!error.message.is_empty());
    }
}

#[test]
fn cycles_and_missing_parents_report_the_file_and_full_chain() {
    let dir = Directory::new();
    for (id, parent) in [
        ("a", "b"),
        ("b", "a"),
        ("c", "a"),
        ("self", "self"),
        ("x", "y"),
        ("y", "missing"),
    ] {
        dir.add(
            &format!("{id}.md"),
            &format!(r#"{{"name":"{id}","extends":"user.{parent}"}}"#),
            "rule",
        );
    }
    let registry = dir.load();
    assert_eq!(registry.profiles().count(), 2);
    assert_eq!(registry.diagnostics().len(), 6);
    for (file, chain, reason) in [
        ("c.md", "user.c -> user.a -> user.b -> user.a", "cycle"),
        ("self.md", "user.self -> user.self", "cycle"),
        ("x.md", "user.x -> user.y -> user.missing", "missing parent"),
    ] {
        let error = registry
            .diagnostics()
            .iter()
            .find(|e| e.path == dir.0.join(file))
            .unwrap()
            .to_string();
        assert!(
            error.contains(file) && error.contains(chain) && error.contains(reason),
            "{error}"
        );
    }
}

#[test]
fn duplicate_ids_invalidate_both_definitions_and_dependents() {
    let first = Directory::new();
    let second = Directory::new();
    first.add("base.md", r#"{"name":"First"}"#, "first");
    second.add("BASE.md", r#"{"name":"Other"}"#, "second");
    first.add(
        "child.md",
        r#"{"name":"Child","extends":"user.base"}"#,
        "child",
    );
    let mut sources = loader::Sources::load(&first.0);
    sources.personal(second.0.join("BASE.md"), false).unwrap();
    let registry = Registry::resolve(sources);
    assert!(registry.get("user.base").is_none());
    assert!(registry.get("user.child").is_none());
    assert_eq!(registry.diagnostics().len(), 3);
    assert!(
        registry
            .diagnostics()
            .iter()
            .all(|e| e.message.contains("duplicate profile ID"))
    );
    assert!(
        registry
            .diagnostics()
            .iter()
            .any(|e| e.chain == ["user.child", "user.base"])
    );
}

#[test]
fn unreadable_directory_reports_an_error_and_retains_builtins() {
    let dir = Directory::new();
    let path = dir.0.join("file");
    fs::write(&path, "").unwrap();
    let registry = Registry::load(&path);
    assert_eq!(registry.profiles().count(), 2);
    assert_eq!(registry.diagnostics()[0].path, path);
}

#[test]
fn invalid_parent_reports_each_dependent_without_affecting_other_families() {
    let dir = Directory::new();
    dir.add(
        "root.md",
        r#"{"name":"Root","skills":"not an array"}"#,
        "broken",
    );
    dir.add(
        "mid.md",
        r#"{"name":"Middle","extends":"user.root"}"#,
        "middle",
    );
    dir.add(
        "child.md",
        r#"{"name":"Child","extends":"user.mid"}"#,
        "child",
    );
    dir.add(
        "other.md",
        r#"{"name":"Other","extends":"builtin.coder"}"#,
        "valid",
    );
    let registry = dir.load();
    assert!(registry.get("user.other").is_some());
    assert_eq!(registry.diagnostics().len(), 3);
    let child = registry
        .diagnostics()
        .iter()
        .find(|e| e.path.ends_with("child.md"))
        .unwrap();
    assert_eq!(child.chain, ["user.child", "user.mid", "user.root"]);
    assert!(child.message.contains("invalid JSON header"));
    assert!(
        registry
            .diagnostics()
            .iter()
            .any(|e| e.path.ends_with("root.md"))
    );
    assert!(registry.get("user.child").is_none());
}

#[test]
fn nul_and_large_sources_exclude_descendants_only() {
    let dir = Directory::new();
    let header = r#"{"name":"A"}"#;
    for (name, size) in [
        ("below", MAX_SOURCE_BYTES - 1),
        ("at", MAX_SOURCE_BYTES),
        ("over", MAX_SOURCE_BYTES + 1),
    ] {
        dir.add(
            &format!("{name}.md"),
            header,
            &"a".repeat(size - header.len() - 10),
        );
    }
    dir.add("bad.md", header, "bad\0body");
    dir.add("child.md", r#"{"name":"Child","extends":"user.bad"}"#, "");
    dir.add("big.md", header, &"a".repeat(256 * 1024));
    for i in 0..256 {
        dir.add(
            &format!("small{i}.md"),
            r#"{"name":"Small","extends":"user.big"}"#,
            "ok",
        );
    }
    let r = dir.load();
    assert!(r.get("user.at").is_some() && r.get("user.below").is_some());
    assert_eq!(r.profiles().count(), 4);
    assert_eq!(r.diagnostics().len(), 260);
    for name in ["bad", "child"] {
        assert!(
            r.diagnostics()
                .iter()
                .any(|d| d.path.ends_with(format!("{name}.md"))
                    && d.message.contains("NUL")
                    && d.chain.last().unwrap() == "user.bad")
        );
    }
    assert!(
        r.diagnostics()
            .iter()
            .any(|d| d.path.ends_with("over.md") && d.message.contains("source bytes"))
    );
}

#[test]
fn inherited_limit_counts_separators_and_utf8_bytes() {
    let dir = Directory::new();
    dir.add("root.md", r#"{"name":"Root"}"#, &"é".repeat(12000));
    dir.add(
        "middle.md",
        r#"{"name":"Mid","extends":"user.root"}"#,
        &"b".repeat(24000),
    );
    for (name, len) in [
        ("below", MAX_INSTRUCTION_BYTES - 1),
        ("at", MAX_INSTRUCTION_BYTES),
        ("over", MAX_INSTRUCTION_BYTES + 1),
    ] {
        dir.add(
            &format!("{name}.md"),
            r#"{"name":"Child","extends":"user.middle"}"#,
            &"c".repeat(len - 48004),
        );
    }
    dir.add("child.md", r#"{"name":"Child","extends":"user.over"}"#, "");
    let r = dir.load();
    assert_eq!(
        r.get("user.at").unwrap().instructions.len(),
        MAX_INSTRUCTION_BYTES
    );
    assert_eq!(
        r.get("user.below").unwrap().instructions.len(),
        MAX_INSTRUCTION_BYTES - 1
    );
    assert!(r.get("user.over").is_none() && r.get("user.child").is_none());
    assert!(
        r.diagnostics()
            .iter()
            .all(|d| d.message.contains("resolved instructions"))
    );
}

fn draft(name: &str, parent: Option<&str>, instructions: &str) -> Definition {
    Definition {
        name: name.into(),
        extends: parent.map(str::to_owned),
        instructions: instructions.into(),
        skills: Vec::new(),
    }
}

#[test]
fn save_validates_descendants_and_only_refreshes_the_affected_family() {
    let dir = Directory::new();
    dir.add(
        "Root.MD",
        r#"{"name":"Root","skills":["shared"]}"#,
        "Old root",
    );
    dir.add(
        "middle.md",
        r#"{"name":"Middle","extends":"user.root"}"#,
        &"m".repeat(23000),
    );
    dir.add(
        "child.md",
        r#"{"name":"Child","extends":"user.middle","skills":["shared","child"]}"#,
        &"c".repeat(23000),
    );
    dir.add(
        "unrelated.md",
        r#"{"name":"Broken","extends":"user.absent"}"#,
        "",
    );
    let mut registry = dir.load();
    let old = fs::read(dir.0.join("Root.MD")).unwrap();

    for (definition, expected) in [
        (draft("Root", Some("user.child"), ""), "cycle"),
        (draft("Root", Some("user.missing"), ""), "missing parent"),
        (draft("Root", None, "a\0b"), "NUL"),
        (draft("Ro\0ot", None, ""), "NUL"),
        (
            draft("Root", None, &"a".repeat(MAX_SOURCE_BYTES)),
            "source bytes",
        ),
        (
            draft("Root", None, &"a".repeat(21000)),
            "resolved instructions",
        ),
    ] {
        let error = registry
            .prepare_save("user.root", definition, true)
            .unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert_eq!(fs::read(dir.0.join("Root.MD")).unwrap(), old);
        assert!(
            registry
                .get("user.child")
                .unwrap()
                .instructions
                .starts_with("Old root")
        );
    }

    let mut definition = draft("Renamed", Some(CODER), "# Root\n---\n    Example");
    definition.skills = vec!["shared".into(), "shared".into()];
    let coder = registry.get(CODER).unwrap().instructions.as_ptr();
    let pending = registry
        .prepare_save("user.root", definition, true)
        .unwrap();
    assert_eq!(fs::read(dir.0.join("Root.MD")).unwrap(), old);
    let saved = pending.write().unwrap();
    assert_eq!(registry.get("user.root").unwrap().local.name, "Root");
    registry.apply_save(saved);
    assert_eq!(registry.get("user.root"), dir.load().get("user.root"));
    assert_eq!(registry.get("user.child"), dir.load().get("user.child"));
    assert_eq!(
        registry.get("user.child").unwrap().skills,
        ["shared", "child"]
    );
    assert_eq!(registry.get(CODER).unwrap().instructions.as_ptr(), coder);
    assert_eq!(registry.diagnostics(), dir.load().diagnostics());
    assert_eq!(registry.diagnostics().len(), 1);
}

#[test]
fn new_profile_recovers_existing_children_and_refuses_cached_and_on_disk_collisions() {
    let dir = Directory::new();
    fs::write(dir.0.join("broken.md"), "malformed").unwrap();
    dir.add(
        "child.md",
        r#"{"name":"Child","extends":"user.new"}"#,
        "Local rule",
    );
    let mut registry = dir.load();
    assert!(registry.get("user.child").is_none());
    assert!(
        registry
            .prepare_save("user.broken", draft("Broken", None, ""), false)
            .unwrap_err()
            .contains("already exists")
    );
    let new = || draft("New", None, "Parent rule");
    let staged = registry.prepare_save("user.new", new(), false).unwrap();
    dir.add("NEW.MD", r#"{"name":"External"}"#, "external");
    assert_eq!(
        staged.write().unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert!(
        fs::read_to_string(dir.0.join("NEW.MD"))
            .unwrap()
            .ends_with("external\n")
    );
    fs::remove_file(dir.0.join("NEW.MD")).unwrap();

    let first = registry.prepare_save("user.new", new(), false).unwrap();
    let second = registry.prepare_save("user.new", new(), false).unwrap();
    registry.apply_save(first.write().unwrap());
    assert_eq!(
        second.write().unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        registry.get("user.child").unwrap().instructions,
        "Parent rule\n\nLocal rule"
    );
    assert_eq!(registry.diagnostics().len(), 1);
    assert_eq!(registry.diagnostics(), dir.load().diagnostics());
}

#[test]
fn edit_compares_original_bytes_and_reports_lock_contention_and_deletion() {
    let dir = Directory::new();
    let path = dir.0.join("expert.md");
    let original = b"---\r\n{\r\n  \"name\": \"Expert\"\r\n}\r\n---\r\nOld\r\n";
    fs::write(&path, original).unwrap();
    let registry = dir.load();
    let edit = || {
        registry
            .prepare_save("user.expert", draft("Expert", None, "New"), true)
            .unwrap()
    };
    let lock = crate::storage::lock(&dir.0.join(".profiles.lock"), true).unwrap();
    assert_eq!(
        edit().write().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(lock);
    fs::write(&path, String::from_utf8_lossy(original).replace('\r', "")).unwrap();
    assert!(
        edit()
            .write()
            .unwrap_err()
            .to_string()
            .contains("changed or was deleted")
    );
    fs::remove_file(&path).unwrap();
    assert!(
        edit()
            .write()
            .unwrap_err()
            .to_string()
            .contains("changed or was deleted")
    );
    assert!(!path.exists());
    fs::write(&path, original).unwrap();
    edit().write().unwrap();
    assert_eq!(dir.load().get("user.expert").unwrap().instructions, "New");
    assert_eq!(registry.get("user.expert").unwrap().instructions, "Old");
}

#[test]
fn stale_sessions_cannot_save_opposite_inheritance_links() {
    let dir = Directory::new();
    dir.add("a.md", r#"{"name":"A"}"#, "Rule A");
    dir.add("b.md", r#"{"name":"B"}"#, "Rule B");
    let mut first_session = dir.load();
    let other_session = dir.load();
    let first = first_session
        .prepare_save("user.a", draft("A", Some("user.b"), "Rule A"), true)
        .unwrap();
    let second = other_session
        .prepare_save("user.b", draft("B", Some("user.a"), "Rule B"), true)
        .unwrap();

    first_session.apply_save(first.write().unwrap());
    let before = fs::read(dir.0.join("b.md")).unwrap();
    let error = second.write().unwrap_err().to_string();
    assert!(error.contains("inheritance cycle"), "{error}");
    assert_eq!(fs::read(dir.0.join("b.md")).unwrap(), before);
    let restarted = dir.load();
    assert!(restarted.diagnostics().is_empty());
    assert_eq!(
        restarted.get("user.a").unwrap().instructions,
        "Rule B\n\nRule A"
    );
    assert_eq!(restarted.get("user.b").unwrap().instructions, "Rule B");
}

#[test]
fn stale_session_cannot_create_a_child_of_a_deleted_parent() {
    let dir = Directory::new();
    dir.add("parent.md", r#"{"name":"Parent"}"#, "Rule");
    let registry = dir.load();
    let pending = registry
        .prepare_save("user.child", draft("Child", Some("user.parent"), ""), false)
        .unwrap();
    fs::remove_file(dir.0.join("parent.md")).unwrap();
    let error = pending.write().unwrap_err().to_string();
    assert!(error.contains("missing parent"), "{error}");
    assert!(!dir.0.join("child.md").exists());
}

#[test]
fn stale_child_save_rejects_changed_inherited_instructions_or_skills() {
    for (rules, skill) in [("New rule", "old-skill"), ("Old rule", "new-skill")] {
        let dir = Directory::new();
        dir.add(
            "parent.md",
            r#"{"name":"Parent","skills":["old-skill"]}"#,
            "Old rule",
        );
        let mut parent_session = dir.load();
        let child_session = dir.load();
        let child = || draft("Child", Some("user.parent"), "Child rule");
        let pending = child_session
            .prepare_save("user.child", child(), false)
            .unwrap();
        let mut parent = draft("Parent", None, rules);
        parent.skills.push(skill.into());
        let saved = parent_session
            .prepare_save("user.parent", parent, true)
            .unwrap()
            .write()
            .unwrap();
        parent_session.apply_save(saved);

        let error = pending.write().unwrap_err().to_string();
        assert!(error.contains("for user.child changed on disk"), "{error}");
        assert!(!dir.0.join("child.md").exists());
        let mut restarted = dir.load();
        let saved = restarted
            .prepare_save("user.child", child(), false)
            .unwrap()
            .write()
            .unwrap();
        restarted.apply_save(saved);
        assert_eq!(restarted.get("user.child"), dir.load().get("user.child"));
        assert_eq!(restarted.get("user.child").unwrap().skills, [skill]);
        assert_eq!(
            restarted.get("user.child").unwrap().instructions,
            format!("{rules}\n\nChild rule")
        );
    }
}

#[test]
fn stale_parent_save_rejects_a_new_descendant_without_changing_the_file() {
    let dir = Directory::new();
    dir.add("parent.md", r#"{"name":"Parent"}"#, "Old rule");
    let parent_session = dir.load();
    let child_session = dir.load();
    let pending = parent_session
        .prepare_save("user.parent", draft("Parent", None, "New rule"), true)
        .unwrap();
    child_session
        .prepare_save("user.child", draft("Child", Some("user.parent"), ""), false)
        .unwrap()
        .write()
        .unwrap();

    let error = pending.write().unwrap_err().to_string();
    assert!(error.contains("descendants changed on disk"), "{error}");
    assert_eq!(
        dir.load().get("user.child").unwrap().instructions,
        "Old rule"
    );
}

#[test]
fn renaming_a_parent_does_not_invalidate_an_effectively_identical_child_save() {
    let dir = Directory::new();
    dir.add("parent.md", r#"{"name":"Parent"}"#, "Rule");
    let mut registry = dir.load();
    let pending = registry
        .prepare_save("user.child", draft("Child", Some("user.parent"), ""), false)
        .unwrap();
    dir.add("parent.md", r#"{"name":"Renamed parent"}"#, "Rule");

    registry.apply_save(pending.write().unwrap());
    assert_eq!(registry.get("user.child"), dir.load().get("user.child"));
    assert_eq!(registry.get("user.parent").unwrap().local.name, "Parent");
}
