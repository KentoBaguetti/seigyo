# Seigyo - Agent Orchestrator Terminal UI
Terminal UI for users to control and view multiple agents at once across multiple levels with visual indicators of the status of each agent.

## Terminal controls

Run `cargo run --locked` from a Git checkout with Codex configured. Enter sends a coding request to a workspace-write agent. A read-only reviewer checks the result and can return findings to the coder for one automatic revision. The header keeps the request visible while you draft the next one.

| Key | Action |
| --- | --- |
| F1 | Show shortcuts. Outside the prompt, `?` also opens help. |
| Enter | Submit a prompt when idle or toggle full screen for the focused log. |
| ← / →, Home / End, Backspace / Delete | Edit the draft. Bracketed paste supports multiple lines. |
| ↑ / ↓ | Recall prompts, scroll a focused log or select an agent in the tree. |
| Tab / Shift+Tab | Move focus between the prompt and logs. |
| Space | Open or hide the focused log below its agent. In the prompt, Space inserts a space. |
| ← / → | Close or open the focused log on the dashboard. |
| PgUp / PgDn, Home / End | Page through a log or jump to the start or live tail. |
| F2 | Recheck a completed coding task against its original request and Git baseline. Otherwise, review only the current diff. A diff check cannot approve the task or start an automatic revision. |
| F3 | Send the accepted verdict and findings shown in F6 to a resumable coder. |
| F4 | Toggle readable activity and raw Codex stdout. From F6, open the raw reviewer log. Raw events can include sensitive workspace data. |
| F5 | Switch between the handoff diagram and the two-agent task tree. |
| F6 | Read the request, review history, Git summary and token totals. |
| F7 | Open the profile picker. |
| Ctrl+C | Cancel the active agent or quit when idle. |
| Esc | Return to the dashboard, return focus to the prompt or quit from the prompt. |

Each agent starts with a one-line log summary. From the prompt, press Tab for Coder or Shift+Tab for Reviewer, then Space to show the log. Each open log shows up to 14 lines inside its border. Open both to split the available rows. Use ↑ / ↓ or PgUp / PgDn to scroll, End to follow new output, or Enter for the full-screen view. Press Space again to hide a log. Both agents keep collecting output while their logs are hidden. Esc returns focus to the prompt.

The minimum size is 28×10. While the resize warning is visible, Seigyo preserves the draft and ignores input except Ctrl+C and Esc.

## Review results

Seigyo labels reviewer prose as unconfirmed. After the reviewer exits successfully, the readable log shows a numbered task or diff review, the elapsed task time and the formatted JSON. Green ✓ means `PASS`. Yellow ! means `CHANGES_REQUESTED`. A red × explains why Seigyo could not accept a verdict. F4 shows raw events, including messages that arrived before the process exited. Extra JSON fields remain in raw output. F3 sends only the accepted `verdict` and `findings` fields.

Press F6 to see the review history for the current request. Use the arrow keys or Page Up and Page Down to scroll. History survives automatic revisions and F2 retries. Submitting a new request resets the history and numbering. Older reviews can still appear in the rolling log. Seigyo keeps both views in memory only.

## Workspace and usage

Git counts refresh about every four seconds. Tracked line totals compare the working tree with HEAD and include pre-existing edits. New untracked files count separately. Session tokens include input and output across requests. Cached input is already part of input. Agent totals reset for each new request. Timers count active time.

Prompt history and each agent's readable and raw logs stay in memory, with up to 100 entries each. Raw lines are clipped at 16 KiB.

## Profiles and skill setup

Seigyo loads personal profiles from `~/.config/seigyo/agents/` and reads project defaults from `~/.config/seigyo/projects/`. Without settings, it uses the built-in Coder and Reviewer. Press F7 to see the current and next profiles and the saved default. Use Tab to switch roles. Browse with the arrow keys and press Enter to preview the inherited and local rules and skills. Press U in the preview to use the profile for this session, or S to save it as the project default. Press C to clear a session choice. Esc restores the previous screen and draft.

A successful save clears the temporary choice for that role. A failed save preserves it. Assignment changes apply to future tasks. The current task keeps its profiles through review and revision.

Each Markdown file can contain up to 32 KiB, including its JSON header. Resolved instructions can contain up to 64 KiB, including the two newlines between nonempty parent and child rules. Seigyo counts UTF-8 bytes. A NUL byte or an exceeded limit makes that profile and its descendants unavailable. Seigyo reports the error and keeps unrelated profiles available.

At startup, Seigyo checks the selected profiles with the local Codex app server. It skips discovery when neither role names a skill. A single enabled copy needs no user input. For other cases, use the setup screen.

| Key | Action |
| --- | --- |
| ↑ / ↓, Enter | Select an exact copy from the listed paths. PgUp and PgDn scroll long details. |
| L / G | Supply a local skill directory or a Git repository for the selected missing skill. |
| Enter, then Y | Preview the source and destination, then confirm installation for your user account. |
| R | Check availability again after a failure or after enabling a skill in Codex. |
| C | Continue without the listed unavailable skills for this session. Resolve duplicate names first. If discovery failed, this skips all profile skill references. |
| Esc | Back out of the install preview or cancel setup. The draft stays intact. Submit again to reopen setup. |

Install only trusted skills. A local directory must contain a `SKILL.md` with a matching `name:` field and a `description:` field. For Git, enter an HTTPS URL or an absolute repository path. Append `#path/to/skill` to select a subdirectory. Seigyo asks Codex to validate a temporary copy in an isolated home directory. If validation succeeds, Seigyo copies the validated files to `~/.agents/skills/<name>/`, excludes Git metadata, rejects links and special files, and never replaces an existing directory. Each inventory refresh checks the installed copy and all previous selections. If a selected copy disappears or becomes disabled, choose a replacement or resolve the missing skill before launch. Canceling setup does not remove confirmed installations.

Seigyo requires a successful exit and a `turn.completed` event before it starts a review or accepts a verdict. Each task keeps the same profiles and exact skill paths through review, revision and manual retries. Seigyo sends the instructions and links when a thread starts. Resumed turns rely on the existing conversation. A failed or cancelled first turn requires a fresh thread on the next attempt. Selecting a skill requests its use. Codex decides whether to run it.
