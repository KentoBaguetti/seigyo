# Usage reference

Start with the [quick start](../README.md#quick-start). Use this page for shortcuts, planning, the task queue, review results, and usage counters.

## Terminal controls

| Key | Action |
| --- | --- |
| F1 | Show shortcuts. Outside the prompt, `?` also opens help. |
| Enter | Message the Planner, or add a task in Direct Queue mode. On a focused panel, open the full-size chat, queue, or log. |
| Ctrl+T | In the prompt, switch between Planner and Direct Queue. Each mode keeps its own text and history. |
| Ctrl+E | Send the Planner's draft to the task queue. |
| Ctrl+N | Start a new idea. This clears the chat and the draft. |
| ← / →, Home / End, Backspace / Delete | Edit the draft. Bracketed paste supports multiple lines. |
| ↑ / ↓ | Recall prompts, scroll a focused log or select an agent in the tree. |
| Tab / Shift+Tab | Move focus between the prompt, Planner, queue, and logs. |
| Space | Open or hide the focused log below its agent. In the prompt, Space inserts a space. |
| ← / → | Close or open the focused log on the dashboard. |
| PgUp / PgDn, Home / End | Page through a log or jump to the start or live tail. |
| F2 | While idle, recheck a completed coding task using its original request and Git baseline. Without that context, review the current diff. |
| F3 | Send pending, accepted findings to the coder when its thread can resume. |
| F4 | Toggle readable activity and raw Codex stdout. From F6, open the raw reviewer log. Raw events can include sensitive workspace data. |
| F5 | Switch between the handoff diagram and the two-agent task tree. |
| F6 | Read the request, review history, Git summary and token totals. |
| F7 | Open the profile picker and editor. From the Planner or the queue, choose profiles for that draft or task. |
| F8 | Open the task queue. |
| Ctrl+C | Cancel the process that the footer names, or quit when idle. |
| Esc | Return to the dashboard, return focus to the prompt or quit from the prompt. |

Each agent starts with a one-line log summary. Press Tab until the log has focus, or Shift+Tab from the prompt for Reviewer, then Space to show the log. Each open log shows up to 14 lines inside its border. Open both to split the available rows. Use ↑ / ↓ or PgUp / PgDn to scroll, End to follow new output, or Enter for the full-screen view. Press Space again to hide a log. Both agents keep collecting output while their logs are hidden. Esc returns focus to the prompt.

The minimum size is 28×10. While the resize warning is visible, Seigyo preserves the draft and ignores input except Ctrl+C and Esc.

## Plan a task

Seigyo starts in Planner mode. Describe an idea and press Enter. The Planner reads the repository, answers questions, and drafts a task with a title, a goal, and acceptance criteria. It cannot edit files. It can run while a task is coding or in review.

1. Send more messages to refine the draft. Press Enter on the Planner panel for a full-size chat.
2. Press F7 on the Planner panel or in the full-size chat to choose the Coder and Reviewer profiles for the draft. Without a draft, F7 opens the project profiles, which each new draft inherits.
3. Press Ctrl+E to queue the draft. The chat stays open for the next idea. If the queue is read-only, press F8, t to take ownership, and Esc first.

If a profile needs a skill that Seigyo has not resolved, skill setup opens first. The draft joins the queue when setup finishes. If you cancel setup or the queue cannot save the task, the draft stays and a notice gives the reason. Ctrl+E does nothing while the Planner is replying, so press it again after the reply.

The chat and draft exist only in memory, and a restart clears them. Codex saves no transcript of planning turns. Seigyo resends the chat on each turn, so the Planner can forget the oldest messages in a long chat.

To skip planning, press Ctrl+T for Direct Queue mode, type the task, and press Enter.

## Task queue

Press F8 to open the queue. Tasks run one at a time, in order. Each task starts from the Git commit that is current at that moment.

| Key | Action |
| --- | --- |
| p | Start or pause the queue. |
| ↑ / ↓, ← / → | Select a task or change page. |
| e | Edit a task's title, goal, and acceptance criteria. |
| F7 | Choose the task's profiles. |
| [ / ] | Move a task up or down. |
| r / s / d | Retry, skip, or delete a task. |
| c | Clear passed and skipped tasks. |
| t | Take ownership of a read-only queue. |
| S | Retry a task result that could not be saved. |
| R | Recover a task that was running when Seigyo stopped. |

The queue always starts paused. If the project already has a saved queue, it opens as read-only. Press t to take ownership before you change or start it. A task that passes starts the next one. If a task fails, is cancelled, or needs attention, the queue pauses. You can use F2 or F3 to finish that task, then press p to continue.

Seigyo saves the queue in `~/.config/seigyo/queues/`, outside the repository. One session owns a project's queue at a time. Other sessions show it as read-only and can still use the Planner.

## Review results

Seigyo labels reviewer prose as unconfirmed. After the reviewer exits successfully, the readable log shows a numbered task or diff review, the elapsed task time and the formatted JSON. Green ✓ means `PASS`. Yellow ! means `CHANGES_REQUESTED`. A red × explains why Seigyo could not accept a verdict. F4 shows raw events, including messages that arrived before the process exited. Extra JSON fields remain in raw output. F3 sends only the accepted `verdict` and `findings` fields. A diff-only review can report findings for manual follow-up. It has no effect on the task's approval or automatic revision budget.

Press F6 to see the review history for the current request. Use the arrow keys or Page Up and Page Down to scroll. History survives automatic revisions and F2 retries. Submitting a new request resets the history and numbering. Older reviews can still appear in the rolling log. Seigyo keeps both views in memory only.

## Workspace and usage

Git counts refresh about every four seconds. Tracked line totals compare the working tree with HEAD and include pre-existing edits. New untracked files count separately. Session tokens include input and output across requests. Cached input is already part of input. Agent totals reset for each new request. Timers count active time.

Prompt history and each agent's readable and raw logs stay in memory, with up to 100 entries each. Raw lines are clipped at 16 KiB.
