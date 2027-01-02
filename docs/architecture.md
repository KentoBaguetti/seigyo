# Architecture

This guide describes the current implementation: a Planner, a Coder, and a Reviewer. The [project vision](../README.md#vision) describes how it could grow into multi-agent orchestration.

Seigyo owns the terminal interface, the task queue, and the coder–reviewer workflow. The local Codex CLI runs agent turns in the directory where you launch Seigyo. Git supplies the starting commit and workspace status. The runtime runs one Coder or Reviewer turn at a time. The Planner has its own process slot and can run beside either one.

## From input to agent events

1. The terminal loop reads Crossterm events and refreshes the Ratatui view. `View` maps input to actions based on which panel has focus.
2. `App::update` applies an action to session and workflow state. It returns effects for operations such as reading Git HEAD, starting or cancelling an agent, checking skills, and saving profiles or project defaults.
3. `Runtime` executes effects. For each turn it launches `codex exec --json`, using `resume` when that role already has a usable thread. Seigyo selects the model in [`src/codex.rs`](../src/codex.rs).
4. The process runner reads stdout and stderr. The JSON decoder extracts thread IDs, activity, token usage, and the reviewer's latest completed message. The terminal loop drains those events into `App` and redraws the dashboard. The Git workspace watcher updates the workspace summary independently.

## From idea to task

The Planner runs in a `read-only` sandbox and never touches the workflow or the queue. Each turn is a new `codex exec --ephemeral` process. Seigyo sends its [instructions](../prompts/PLANNER.md), the chat, the current draft, and the new message through stdin. The reply is a JSON object with a message and an optional draft.

Ctrl+E and Direct Queue share one path into the queue. `App` checks that this session can change the queue, resolves the skills of the task's profiles, adds the task, and asks the runtime to save it. The draft clears only after the save succeeds. The next Planner turn includes a note that the task was queued, so the Planner does not draft it again.

The runtime owns the queue file and its locks. It saves a task as running before the coder starts, and it holds a run lock until the worker processes have stopped.

## Review lifecycle

When a task starts, Seigyo captures `HEAD` as the baseline and starts the coder in the `workspace-write` sandbox. A turn must emit `turn.completed` and exit successfully before the workflow can advance. If the coder succeeds and a baseline is available, Seigyo starts the reviewer in the `read-only` sandbox.

The reviewer gets the original request and baseline commit. Its [review instructions](../prompts/REVIEWER.md) ask it to use the Git diff as evidence and inspect related code and tests. The baseline records the commit, so the diff can also contain edits that were already in the working tree when the task started.

Seigyo checks the final reviewer message for a JSON object with string fields `verdict` and `findings`. The workflow accepts `PASS` or `CHANGES_REQUESTED`, which requires nonempty findings. A change request can trigger one automatic coder revision if the coder thread can resume. A successful revision leads to another review against the same request and baseline. If that review still requests changes, the user can decide whether to send the findings back with F3.

F2 uses the original task context when the coder completed and the baseline is available. Otherwise, F2 asks the reviewer to inspect the current diff. A diff review records a separate verdict without approving the original task or triggering an automatic revision. Failed or cancelled turns stop the automatic handoff. An invalid review result appears in the review history with the reason it could not be accepted.

## Profiles and skill resolution

A new task resolves each role's profile in order of precedence: session choice, saved project default, then built-in profile. Seigyo loads personal Markdown definitions and resolves their inheritance at startup. Saved defaults are keyed by the canonical Git common directory, so branches and linked worktrees share them. Outside Git, Seigyo keys settings by the canonical launch directory.

The editor validates a draft against the registry before it requests a save. The runtime takes a nonblocking file lock, validates the draft against the current files, and publishes the changed file atomically. It rejects conflicting IDs and edits whose source bytes changed since load. It also rejects changes to the affected profile set or its effective instructions and skills. After a successful save, the app updates the saved profile and its descendants in the registry.

The skill setup uses `codex app-server` to discover installed copies when a selected profile names a skill. Before a task starts, Seigyo captures the resolved profile instructions and exact skill paths for both roles. Reviews, revisions, and manual retries for that task use the snapshot. If a role's profile ID, resolved instructions, or skill paths change, Seigyo starts a fresh thread for that role on the next task. A failed or cancelled first turn also clears its thread ID.

Each queued task stores its own profile IDs, which the user can change until it runs.

Seigyo keeps the Planner chat, prompt history, review history, and dashboard logs in memory. The task queue, saved project defaults, and confirmed skill installations persist on disk. See [agent profiles](AGENT_PROFILES.md) for configuration and setup.

## Source map

| Area | Files and responsibilities |
| --- | --- |
| Terminal interface | [`main.rs`](../src/main.rs) runs the event loop. [`view.rs`](../src/view.rs) handles focus and input routing. [`ui.rs`](../src/ui.rs) draws the interface. [`picker.rs`](../src/picker.rs) and [`editor.rs`](../src/editor.rs) handle profile browsing and editing. |
| Planning | [`planner.rs`](../src/planner.rs) holds the chat and draft, builds requests, and parses replies. [`planner_ui.rs`](../src/planner_ui.rs) draws the chat. |
| Task queue | [`queue.rs`](../src/queue.rs) defines tasks and their states. [`queue_store.rs`](../src/queue_store.rs) saves the queue and guards ownership. [`queue_ui.rs`](../src/queue_ui.rs) draws and edits it. |
| Task state | [`app.rs`](../src/app.rs) applies actions and coordinates handoffs. [`workflow.rs`](../src/workflow.rs) tracks the task baseline, verdicts, and revision budget. [`session.rs`](../src/session.rs) holds per-role state and logs. |
| Agent execution | [`runtime.rs`](../src/runtime.rs) runs effects and routes events. [`agent.rs`](../src/agent.rs) manages the Codex subprocess. [`defunct.rs`](../src/defunct.rs) checks for exited processes. [`codex.rs`](../src/codex.rs) builds CLI arguments and decodes events. |
| Configuration | [`profiles/`](../src/profiles/) loads and resolves profiles. [`assignments.rs`](../src/assignments.rs) selects a profile per role. [`settings.rs`](../src/settings.rs) saves project defaults. [`skills/`](../src/skills/) handles discovery and installation. [`launch.rs`](../src/launch.rs) captures task profiles. |
| Workspace and usage | [`workspace.rs`](../src/workspace.rs) reads Git status. [`usage.rs`](../src/usage.rs) handles token accounting and process sampling. |
