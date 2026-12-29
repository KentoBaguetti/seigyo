# Usage reference

Start with the [quick start](../README.md#quick-start). Use this page for shortcuts, review results, and usage counters.

## Terminal controls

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
| F2 | While idle, recheck a completed coding task using its original request and Git baseline. Without that context, review the current diff. |
| F3 | Send pending, accepted findings to the coder when its thread can resume. |
| F4 | Toggle readable activity and raw Codex stdout. From F6, open the raw reviewer log. Raw events can include sensitive workspace data. |
| F5 | Switch between the handoff diagram and the two-agent task tree. |
| F6 | Read the request, review history, Git summary and token totals. |
| F7 | Open the profile picker and editor. |
| Ctrl+C | Cancel the active agent or quit when idle. |
| Esc | Return to the dashboard, return focus to the prompt or quit from the prompt. |

Each agent starts with a one-line log summary. From the prompt, press Tab for Coder or Shift+Tab for Reviewer, then Space to show the log. Each open log shows up to 14 lines inside its border. Open both to split the available rows. Use ↑ / ↓ or PgUp / PgDn to scroll, End to follow new output, or Enter for the full-screen view. Press Space again to hide a log. Both agents keep collecting output while their logs are hidden. Esc returns focus to the prompt.

The minimum size is 28×10. While the resize warning is visible, Seigyo preserves the draft and ignores input except Ctrl+C and Esc.

## Review results

Seigyo labels reviewer prose as unconfirmed. After the reviewer exits successfully, the readable log shows a numbered task or diff review, the elapsed task time and the formatted JSON. Green ✓ means `PASS`. Yellow ! means `CHANGES_REQUESTED`. A red × explains why Seigyo could not accept a verdict. F4 shows raw events, including messages that arrived before the process exited. Extra JSON fields remain in raw output. F3 sends only the accepted `verdict` and `findings` fields. A diff-only review can report findings for manual follow-up. It has no effect on the task's approval or automatic revision budget.

Press F6 to see the review history for the current request. Use the arrow keys or Page Up and Page Down to scroll. History survives automatic revisions and F2 retries. Submitting a new request resets the history and numbering. Older reviews can still appear in the rolling log. Seigyo keeps both views in memory only.

## Workspace and usage

Git counts refresh about every four seconds. Tracked line totals compare the working tree with HEAD and include pre-existing edits. New untracked files count separately. Session tokens include input and output across requests. Cached input is already part of input. Agent totals reset for each new request. Timers count active time.

Prompt history and each agent's readable and raw logs stay in memory, with up to 100 entries each. Raw lines are clipped at 16 KiB.
