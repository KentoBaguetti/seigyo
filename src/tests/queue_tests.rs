use super::*;
use crate::profiles::{CODER, REVIEWER};

fn spec(title: &str, goal: &str) -> TaskSpec {
    TaskSpec::new(title, goal, vec![])
}

#[test]
fn enqueue_assigns_monotonic_ids_preserves_order_and_validates_inputs() {
    let mut queue = TaskQueue::new();
    assert_eq!(queue.mode(), QueueMode::Paused);
    assert_eq!(queue.next_id(), 1);
    assert!(queue.is_empty());

    assert_eq!(
        queue.enqueue(spec("   ", "valid goal"), CODER, REVIEWER),
        Err(QueueError::EmptyTitle)
    );
    assert_eq!(
        queue.enqueue(spec("valid title", "\t\n"), CODER, REVIEWER),
        Err(QueueError::EmptyGoal)
    );
    assert_eq!(
        queue.enqueue(spec("title", "goal"), "", REVIEWER),
        Err(QueueError::EmptyProfile)
    );
    assert_eq!(
        queue.enqueue(spec("title", "goal"), CODER, "  "),
        Err(QueueError::EmptyProfile)
    );
    assert_eq!(queue.next_id(), 1);

    let first = queue
        .enqueue(
            TaskSpec::new(
                "Add CSV export",
                "Export summaries",
                vec!["RFC 4180".into()],
            ),
            "user.rust",
            REVIEWER,
        )
        .unwrap()
        .clone();
    assert_eq!(first.id, TaskId(1));
    assert_eq!(first.status, TaskStatus::Queued);
    assert_eq!(first.note, None);
    assert_eq!(first.coder_profile, "user.rust");
    assert_eq!(first.reviewer_profile, REVIEWER);

    let second = queue
        .enqueue(spec("Second", "Do second"), CODER, REVIEWER)
        .unwrap()
        .clone();
    assert_eq!(second.id, TaskId(2));
    assert_eq!(queue.next_id(), 3);
    assert_eq!(queue.len(), 2);

    // Deleting or clearing completed never reuses old IDs.
    queue.delete(TaskId(2)).unwrap();
    let third = queue
        .enqueue(spec("Third", "Do third"), CODER, REVIEWER)
        .unwrap()
        .clone();
    assert_eq!(third.id, TaskId(3));
    assert_eq!(
        queue.tasks().iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![TaskId(1), TaskId(3)]
    );
}

#[test]
fn enqueue_rejects_id_overflow() {
    let mut queue = TaskQueue {
        mode: QueueMode::Paused,
        next_id: u64::MAX,
        tasks: Vec::new(),
    };
    assert_eq!(
        queue.enqueue(spec("Overflow", "Goal"), CODER, REVIEWER),
        Err(QueueError::IdOverflow)
    );
    assert!(queue.is_empty());
}

#[test]
fn dequeue_requires_auto_mode_and_no_running_task() {
    let mut queue = TaskQueue::new();
    queue
        .enqueue(spec("One", "Goal 1"), CODER, REVIEWER)
        .unwrap();
    queue
        .enqueue(spec("Two", "Goal 2"), CODER, REVIEWER)
        .unwrap();

    // Paused by default.
    assert!(queue.dequeue_next().is_none());
    assert!(queue.running().is_none());

    queue.resume();
    assert_eq!(queue.mode(), QueueMode::Auto);
    let running = queue.dequeue_next().unwrap();
    assert_eq!(running.id, TaskId(1));
    assert_eq!(running.status, TaskStatus::Running);

    // Cannot dequeue a second task while one is running.
    assert!(queue.dequeue_next().is_none());
    assert_eq!(queue.running().map(|t| t.id), Some(TaskId(1)));
    assert_eq!(queue.next_queued().map(|t| t.id), Some(TaskId(2)));
}

#[test]
fn finish_running_applies_circuit_breaker_on_failure_and_keeps_auto_on_pass() {
    let mut queue = TaskQueue::new();
    assert_eq!(
        queue.finish_running(true, None),
        Err(QueueError::NoRunningTask)
    );

    queue
        .enqueue(spec("One", "Goal 1"), CODER, REVIEWER)
        .unwrap();
    queue
        .enqueue(spec("Two", "Goal 2"), CODER, REVIEWER)
        .unwrap();
    queue
        .enqueue(spec("Three", "Goal 3"), CODER, REVIEWER)
        .unwrap();
    queue.resume();

    // Task 1 passes -> stays Auto.
    assert_eq!(queue.dequeue_next().unwrap().id, TaskId(1));
    let passed = queue.finish_running(true, None).unwrap();
    assert_eq!(passed.status, TaskStatus::Passed);
    assert_eq!(passed.note, None);
    assert_eq!(queue.mode(), QueueMode::Auto);

    // Task 2 fails -> NeedsAttention + Paused.
    assert_eq!(queue.dequeue_next().unwrap().id, TaskId(2));
    let failed = queue
        .finish_running(false, Some("Changes still requested".into()))
        .unwrap();
    assert_eq!(failed.status, TaskStatus::NeedsAttention);
    assert_eq!(failed.note.as_deref(), Some("Changes still requested"));
    assert_eq!(queue.mode(), QueueMode::Paused);

    // Task 3 does not dequeue while paused.
    assert!(queue.dequeue_next().is_none());

    // Blank failure notes normalize to None.
    queue.resume();
    assert_eq!(queue.dequeue_next().unwrap().id, TaskId(3));
    let failed_blank = queue.finish_running(false, Some("   ".into())).unwrap();
    assert_eq!(failed_blank.status, TaskStatus::NeedsAttention);
    assert_eq!(failed_blank.note, None);
    assert_eq!(queue.mode(), QueueMode::Paused);
}

#[test]
fn manual_mark_passed_keeps_queue_paused_and_clears_note() {
    let mut queue = TaskQueue::new();
    queue
        .enqueue(spec("One", "Goal 1"), CODER, REVIEWER)
        .unwrap();
    queue
        .enqueue(spec("Two", "Goal 2"), CODER, REVIEWER)
        .unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();
    queue
        .finish_running(false, Some("Review failed".into()))
        .unwrap();
    assert_eq!(queue.mode(), QueueMode::Paused);

    // Only NeedsAttention tasks can be marked passed manually.
    assert!(matches!(
        queue.mark_passed(TaskId(2)),
        Err(QueueError::InvalidState {
            id: TaskId(2),
            status: TaskStatus::Queued,
            ..
        })
    ));

    let recovered = queue.mark_passed(TaskId(1)).unwrap();
    assert_eq!(recovered.status, TaskStatus::Passed);
    assert_eq!(recovered.note, None);
    assert_eq!(queue.mode(), QueueMode::Paused);
    assert!(queue.dequeue_next().is_none());
}

#[test]
fn mark_needs_attention_pauses_queue_for_queued_or_running_task() {
    let mut queue = TaskQueue::new();
    queue
        .enqueue(spec("One", "Goal 1"), CODER, REVIEWER)
        .unwrap();
    queue.resume();

    let marked = queue
        .mark_needs_attention(TaskId(1), Some("Missing profile user.deleted".into()))
        .unwrap();
    assert_eq!(marked.status, TaskStatus::NeedsAttention);
    assert_eq!(marked.note.as_deref(), Some("Missing profile user.deleted"));
    assert_eq!(queue.mode(), QueueMode::Paused);

    assert!(matches!(
        queue.mark_needs_attention(TaskId(1), None),
        Err(QueueError::InvalidState {
            status: TaskStatus::NeedsAttention,
            ..
        })
    ));
}

#[test]
fn reorder_only_moves_queued_items_and_never_crosses_running() {
    let mut queue = TaskQueue::new();
    queue.enqueue(spec("One", "G1"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Two", "G2"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Three", "G3"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Four", "G4"), CODER, REVIEWER).unwrap();

    // Start Task 1 -> Running at index 0.
    queue.resume();
    queue.dequeue_next().unwrap();

    // Cannot reorder Running task.
    assert!(matches!(
        queue.reorder(TaskId(1), 1),
        Err(QueueError::InvalidState {
            id: TaskId(1),
            status: TaskStatus::Running,
            ..
        })
    ));
    assert!(matches!(
        queue.move_down(TaskId(1)),
        Err(QueueError::InvalidState {
            id: TaskId(1),
            status: TaskStatus::Running,
            ..
        })
    ));

    // Move Task 4 up to index 1 (just below Running Task 1).
    assert_eq!(queue.reorder(TaskId(4), 1), Ok(1));
    assert_eq!(
        queue.tasks().iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![TaskId(1), TaskId(4), TaskId(2), TaskId(3)]
    );

    // Cannot move Task 4 above Running Task 1.
    assert_eq!(
        queue.move_up(TaskId(4)),
        Err(QueueError::CannotMovePastRunning)
    );
    assert_eq!(
        queue.reorder(TaskId(3), 0),
        Err(QueueError::CannotMovePastRunning)
    );

    // move_down / move_up work among queued items and respect bounds.
    assert_eq!(queue.move_down(TaskId(3)), Ok(false));
    assert_eq!(queue.move_up(TaskId(3)), Ok(true));
    assert_eq!(
        queue.tasks().iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![TaskId(1), TaskId(4), TaskId(3), TaskId(2)]
    );
    assert_eq!(
        queue.reorder(TaskId(2), 10),
        Err(QueueError::IndexOutOfBounds { index: 10, len: 4 })
    );

    // Finishing Task 1 dequeues Task 4 next because it was moved to the front of Queued.
    queue.finish_running(true, None).unwrap();
    assert_eq!(queue.dequeue_next().unwrap().id, TaskId(4));

    // Verify a Queued item above a Running item also cannot move down past Running.
    let mut queue2 = TaskQueue::new();
    queue2
        .enqueue(spec("First", "G1"), CODER, REVIEWER)
        .unwrap();
    queue2
        .enqueue(spec("Second", "G2"), CODER, REVIEWER)
        .unwrap();
    queue2.resume();
    queue2.dequeue_next().unwrap();
    queue2.finish_running(false, Some("fail".into())).unwrap();
    queue2.resume();
    assert_eq!(queue2.dequeue_next().unwrap().id, TaskId(2));
    queue2.retry(TaskId(1)).unwrap(); // Now [Queued(#1), Running(#2)]
    assert_eq!(queue2.move_up(TaskId(1)), Ok(false));
    assert_eq!(
        queue2.move_down(TaskId(1)),
        Err(QueueError::CannotMovePastRunning)
    );
}

#[test]
fn edit_and_set_profiles_allow_queued_and_needs_attention_only() {
    let mut queue = TaskQueue::new();
    queue.enqueue(spec("One", "G1"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Two", "G2"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Three", "G3"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Four", "G4"), CODER, REVIEWER).unwrap();

    // Edit and set profiles while Queued.
    let edited = queue
        .edit(
            TaskId(1),
            TaskSpec::new("One v2", "Goal 1 v2", vec!["AC 1".into()]),
        )
        .unwrap();
    assert_eq!(edited.title, "One v2");
    assert_eq!(edited.goal, "Goal 1 v2");
    assert_eq!(edited.acceptance_criteria, vec!["AC 1"]);

    let profiled = queue
        .set_profiles(TaskId(1), "user.coder", "user.reviewer")
        .unwrap();
    assert_eq!(profiled.coder_profile, "user.coder");
    assert_eq!(profiled.reviewer_profile, "user.reviewer");

    // Task 1 -> Passed, Task 2 -> NeedsAttention, Task 3 -> Running, Task 4 -> Skipped.
    queue.resume();
    queue.dequeue_next().unwrap();
    queue.finish_running(true, None).unwrap();
    queue.dequeue_next().unwrap();
    queue.finish_running(false, Some("blocked".into())).unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();
    queue.skip(TaskId(4)).unwrap();

    // NeedsAttention allows edit & set_profiles and preserves note.
    let edited_na = queue
        .edit(TaskId(2), spec("Two fixed", "G2 fixed"))
        .unwrap();
    assert_eq!(edited_na.note.as_deref(), Some("blocked"));
    assert_eq!(edited_na.status, TaskStatus::NeedsAttention);
    queue
        .set_profiles(TaskId(2), "user.rust", REVIEWER)
        .unwrap();

    // Running, Passed, and Skipped reject edit and set_profiles.
    for id in [TaskId(1), TaskId(3), TaskId(4)] {
        assert!(matches!(
            queue.edit(id, spec("Nope", "Nope")),
            Err(QueueError::InvalidState { .. })
        ));
        assert!(matches!(
            queue.set_profiles(id, CODER, REVIEWER),
            Err(QueueError::InvalidState { .. })
        ));
    }
}

#[test]
fn retry_skip_delete_and_clear_completed_follow_state_rules() {
    let mut queue = TaskQueue::new();
    queue.enqueue(spec("One", "G1"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Two", "G2"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Three", "G3"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Four", "G4"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Five", "G5"), CODER, REVIEWER).unwrap();

    queue.resume();
    // #1 -> Passed
    queue.dequeue_next().unwrap();
    queue.finish_running(true, None).unwrap();
    // #2 -> NeedsAttention
    queue.dequeue_next().unwrap();
    queue.finish_running(false, Some("err".into())).unwrap();
    // #3 -> Running
    queue.resume();
    queue.dequeue_next().unwrap();
    // #4 -> Skipped
    let skipped = queue.skip(TaskId(4)).unwrap();
    assert_eq!(skipped.status, TaskStatus::Skipped);

    // Retry only works on NeedsAttention.
    assert!(matches!(
        queue.retry(TaskId(1)),
        Err(QueueError::InvalidState { .. })
    ));
    assert!(matches!(
        queue.retry(TaskId(3)),
        Err(QueueError::InvalidState { .. })
    ));
    assert!(matches!(
        queue.retry(TaskId(4)),
        Err(QueueError::InvalidState { .. })
    ));
    assert!(matches!(
        queue.retry(TaskId(5)),
        Err(QueueError::InvalidState { .. })
    ));

    // Delete rejects Running, allows non-Running.
    assert!(matches!(
        queue.delete(TaskId(3)),
        Err(QueueError::InvalidState {
            id: TaskId(3),
            status: TaskStatus::Running,
            ..
        })
    ));
    let deleted = queue.delete(TaskId(5)).unwrap();
    assert_eq!(deleted.id, TaskId(5));

    // clear_completed removes ONLY Passed (#1) and Skipped (#4).
    assert_eq!(queue.clear_completed(), 2);
    assert_eq!(
        queue
            .tasks()
            .iter()
            .map(|t| (t.id, t.status))
            .collect::<Vec<_>>(),
        vec![
            (TaskId(2), TaskStatus::NeedsAttention),
            (TaskId(3), TaskStatus::Running),
        ]
    );

    // Retry #2 resets to Queued and clears note.
    let retried = queue.retry(TaskId(2)).unwrap();
    assert_eq!(retried.status, TaskStatus::Queued);
    assert_eq!(retried.note, None);
    assert_eq!(queue.next_id(), 6);
}

#[test]
fn recover_on_load_converts_running_to_needs_attention_and_pauses() {
    let mut queue = TaskQueue::new();
    queue.enqueue(spec("One", "G1"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Two", "G2"), CODER, REVIEWER).unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();
    assert_eq!(queue.mode(), QueueMode::Auto);

    let recovered = queue.recover_on_load();
    assert_eq!(recovered, 1);
    assert_eq!(queue.mode(), QueueMode::Paused);
    assert_eq!(
        queue.get(TaskId(1)).unwrap().status,
        TaskStatus::NeedsAttention
    );
    assert_eq!(
        queue.get(TaskId(1)).unwrap().note.as_deref(),
        Some(INTERRUPTED_NOTE)
    );
    assert_eq!(queue.get(TaskId(2)).unwrap().status, TaskStatus::Queued);
    assert_eq!(queue.get(TaskId(2)).unwrap().note, None);
}

#[test]
fn recover_running_only_recovers_the_targeted_running_task() {
    let mut queue = TaskQueue::new();
    queue.enqueue(spec("One", "G1"), CODER, REVIEWER).unwrap();
    queue.enqueue(spec("Two", "G2"), CODER, REVIEWER).unwrap();
    queue.resume();
    queue.dequeue_next().unwrap();

    assert!(matches!(
        queue.recover_running(TaskId(2), None),
        Err(QueueError::InvalidState {
            id: TaskId(2),
            status: TaskStatus::Queued,
            ..
        })
    ));

    let recovered = queue.recover_running(TaskId(1), None).unwrap();
    assert_eq!(recovered.status, TaskStatus::NeedsAttention);
    assert_eq!(recovered.note.as_deref(), Some(INTERRUPTED_NOTE));
    assert_eq!(queue.mode(), QueueMode::Paused);
}

#[test]
fn format_request_appends_acceptance_criteria_only_when_present() {
    let plain = TaskSpec::new("Simple", "Fix parser bug.", vec![]);
    assert_eq!(plain.format_request(), "Fix parser bug.");

    let blank_criteria = TaskSpec::new("Simple", "Fix parser bug.", vec!["  ".into()]);
    assert_eq!(blank_criteria.format_request(), "Fix parser bug.");

    let full = TaskSpec::new(
        "CSV export",
        "Export summaries via --csv.\n",
        vec![
            "Write RFC 4180 CSV with header row".into(),
            "  Add unit tests for commas and quotes  ".into(),
        ],
    );
    assert_eq!(
        full.format_request(),
        "Export summaries via --csv.\n\nAcceptance criteria:\n- Write RFC 4180 CSV with header row\n- Add unit tests for commas and quotes"
    );
}
