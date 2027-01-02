# Agent profiles

## Choose a profile

Seigyo loads personal profiles from `~/.config/seigyo/agents/` and reads project defaults from `~/.config/seigyo/projects/`. Without settings, it uses the built-in Coder and Reviewer. Press F7 to see the current and next profiles and the saved default. Use Tab to switch roles. Browse with the arrow keys and press Enter to preview the inherited and local rules and skills. Press U in the preview to use the profile for this session, or S to save it as the project default. Press C to clear a session choice. Esc restores the previous screen and draft.

Each task has its own Coder and Reviewer. A Planner draft and a Direct Queue task inherit the current choices. Press F7 on the Planner or a selected task in the queue, then U in the preview, to change only that draft or task.

A successful save clears the temporary choice for that role. A failed save preserves it. Assignment changes and edits to profile definitions apply to future tasks. The current task keeps its profiles through review and revision.

## Write a profile

Open Profiles with F7. Press N to create an independent profile, X to extend the selected profile, or E to edit a personal profile. These keys work in the list and preview.

| Field | Controls |
| --- | --- |
| Name | Type a display name. |
| ID | The name supplies an initial `user.<slug>` ID. Edit the slug to set it manually. Existing profile IDs are locked. |
| Extends | Use Left and Right to select a parent or None. |
| Skills | Use Up and Down to browse references. Press A or Enter to add a reference. Press Enter to accept the name. Use Delete to remove a local reference. Inherited references are read-only. |
| Instructions | Use Enter or paste to add lines. Use the arrow keys, Home, End and the page keys to move the cursor. |

Use Tab and Shift+Tab to move between fields. Press Ctrl+S to validate the profile and its descendants. For a shared edit, press Y to confirm or X to make a separate copy of the draft with its own ID. The copy keeps the draft's selected parent. Esc cancels a confirmation. Esc or F7 asks before discarding unsaved changes. A successful save opens the profile preview, where you can assign it to the current role.

You can also write a Markdown file such as `~/.config/seigyo/agents/rust-engineer.md` and restart Seigyo to load it.

```markdown
---
{"name": "Rust Engineer", "extends": "builtin.coder", "skills": ["rust-checks"]}
---
Run the relevant Cargo checks.
```

The file name determines the profile ID. For example, `rust-engineer.md` becomes `user.rust-engineer`. Use ASCII letters, digits, hyphens, or underscores in the file name. Seigyo lowercases the ID. The JSON header requires `name` and accepts optional `extends` and `skills` fields. Use a profile ID for `extends` and a JSON array of skill names for `skills`. Seigyo joins parent instructions before child instructions and removes duplicate skill names. The built-in profiles are [Coder](../profiles/coder.md) and [Reviewer](../profiles/reviewer.md).

Each Markdown file can contain up to 32 KiB, including its JSON header. Resolved instructions can contain up to 64 KiB, including the two newlines between nonempty parent and child rules. Seigyo counts UTF-8 bytes. A NUL byte or an exceeded limit makes that profile and its descendants unavailable. Seigyo reports the error and keeps unrelated profiles available.

## Resolve and install skills

At startup and before a new task, Seigyo checks skills for the selected profiles with the local Codex app server. It skips discovery when neither role names a skill. A single enabled copy needs no user input. For other cases, use the setup screen.

| Key | Action |
| --- | --- |
| ↑ / ↓, Enter | Select an exact copy from the listed paths. PgUp and PgDn scroll long details. |
| L / G | Supply a local skill directory or a Git repository for the selected missing skill. |
| Enter, then Y | Preview the source and destination, then confirm installation for your user account. |
| R | Check availability again after a failure or after enabling a skill in Codex. |
| C | Continue without the listed unavailable skills for this session. Resolve duplicate names first. If discovery failed, this skips all profile skill references. |
| Esc | Back out of the install preview or cancel setup. The draft stays intact. Submit again to reopen setup. |

Install only trusted skills. A local directory must contain a `SKILL.md` with a matching `name:` field and a `description:` field. For Git, enter an HTTPS URL or an absolute repository path. Append `#path/to/skill` to select a subdirectory. Seigyo asks Codex to validate a temporary copy in an isolated home directory. If validation succeeds, Seigyo copies the validated files to `~/.agents/skills/<name>/`, excludes Git metadata, rejects links and special files, and never replaces an existing directory. Each inventory refresh checks the installed copy and all previous selections. If a selected copy disappears or becomes disabled, choose a replacement or resolve the missing skill before launch. Canceling setup does not remove confirmed installations.

Seigyo sends profile instructions and links to the selected skill copies when a Codex thread starts. Resumed turns use the existing conversation. Selecting a skill requests its use. Codex decides whether to run it. See [architecture](architecture.md#profiles-and-skill-resolution) for the task snapshot and thread reuse rules.
