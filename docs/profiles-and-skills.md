# Profiles and skills

## Choose a profile

Seigyo loads personal profiles from `~/.config/seigyo/agents/` and reads project defaults from `~/.config/seigyo/projects/`. Without settings, it uses the built-in Coder and Reviewer. Press F7 to see the current and next profiles and the saved default. Use Tab to switch roles. Browse with the arrow keys and press Enter to preview the inherited and local rules and skills. Press U in the preview to use the profile for this session, or S to save it as the project default. Press C to clear a session choice. Esc restores the previous screen and draft.

A successful save clears the temporary choice for that role. A failed save preserves it. Assignment changes apply to future tasks. The current task keeps its profiles through review and revision.

## Write a profile

Create a Markdown file such as `~/.config/seigyo/agents/rust-coder.md` before starting Seigyo.

```markdown
---
{"name": "Rust Coder", "extends": "builtin.coder"}
---
Run the relevant Cargo checks and report their results.
```

The file name determines the profile ID. For example, `rust-coder.md` becomes `user.rust-coder`. Use ASCII letters, digits, hyphens, or underscores in the file name. Seigyo lowercases the ID. The JSON header requires `name` and accepts optional `extends` and `skills` fields. Use a profile ID for `extends` and a JSON array of skill names for `skills`. Seigyo joins parent instructions before child instructions and removes duplicate skill names. The built-in profiles are [Coder](../profiles/coder.md) and [Reviewer](../profiles/reviewer.md).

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
