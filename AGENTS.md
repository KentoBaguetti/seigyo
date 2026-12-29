## Engineering and safety

- Check the project's `Decisions/` and `Engineering/` notes in Obsidian (when available) before making architectural changes, and flag conflicts instead of silently diverging.
- Before making a non-trivial architectural choice, changing a public contract or schema, or expanding scope, surface the options and trade-offs to Kentaro instead of silently picking one.
- Run the relevant build, test, and lint checks before opening or updating a PR. Report only checks that actually ran.
- Never skip, weaken, or delete failing tests or checks to make a build pass; fix the underlying issue or report the blocker.
- Never force-push, rewrite pushed history, or merge or close a PR without explicit approval.
- Justify new third-party dependencies before adding them. Never introduce an ORM without acknowledging the underlying SQL.
- Never commit secrets, tokens, or `.env` files, and omit secrets from PR descriptions and vault notes.
- Keep `AGENTS.md` concise: link to detailed design docs or Obsidian notes instead of pasting specs inline.

## PR summary for the user

When opening a PR or reporting substantial PR updates to Kentaro, explain it from an architect's perspective. For minor follow-up changes, report only what changed instead of repeating the full summary. Use the `asd-ste100` skill if it is installed.

Cover the topics that apply (omit any that do not apply to the PR):

- **Why and scope** — what triggered the change, the user or system impact, and what is in or out of scope.
- **Before and after** — compact table of observable or measurable changes when applicable.
- **Architecture and data flow.**
- **File responsibilities.**
- **Key types and public interfaces.**
- **Design decisions and trade-offs.**
- **Risks and assumptions.**
- **Tests and verification.**
- **Decisions needing Kentaro's attention** — explicitly flag any design decisions made without Kentaro's guidance.

Keep the explanation under 500 words. Omit implementation details unless they affect architecture, correctness, maintainability, or performance.

## Reviewing pull requests

When reviewing a PR, prioritize correctness, concurrency and edge cases, security, and alignment with `Decisions/` and `Engineering/` over style nits. Separate blocking issues from optional suggestions, and use the `asd-ste100` skill if it is installed.

## Pull requests and commits

- Keep PRs small and focused. Aim for one or two changes or one cohesive set of closely related changes.
- Split independent fixes, features, refactors, and unrelated cleanup into separate PRs. Sharing a frontend or backend location alone does not make changes cohesive.
- Use small, meaningful commits. Keep independently reviewable steps in separate commits where practical.
- Include regression tests with their behavior changes and keep intermediate commits working.
- Review the full diff before opening a PR. Split the work if the diff has grown beyond a focused, reviewable change.

Follow these defaults unless Kentaro explicitly requests a different scope.

### Branch cleanup

- When a task is finished, delete its local branch and the same-named branch on `origin` after verifying that the work merged into the intended target. For squash or rebase merges, verify the merged PR and its final head commit. Never infer the remote branch to delete from the local upstream.
- Keep branches with unmerged changes, new commits, open or dependent PRs, or ongoing work in another worktree. Never delete the default branch, protected branches, or shared integration branches. Closing a PR without merging does not authorize deletion.
- If the finished branch is checked out, switch to the default branch only when the working tree is clean. Verify cleanup and report any branch retained and why.

### PR titles and prefixes

Start the PR title and the first line of its description with the same lowercase tags in square brackets. Use exactly one primary type, chosen by the main purpose of the change, and keep the same tags on the squash merge commit title:

`[feature]`, `[bug-fix]`, `[refactor]`, `[performance]`, `[design]`, `[docs]`, `[test]`, `[build]`, `[ci]`, `[security]`, `[dependencies]`, `[chore]`, `[revert]`

Optionally add a scope such as `[frontend]`, `[backend]`, or `[engine]` after the type. For incompatible changes, you may add `[breaking]` as the last tag. Keep tags together and leave one space before the summary.

- **Title** — `[bug-fix][worker] Handle request timeouts`
- **Description opening** — `[bug-fix][worker] Stop the run when a request times out so the next job can start.`
- **Without a scope** — `[docs] Simplify the project README`
- **With a breaking change** — `[feature][backend][breaking] Replace single-item imports with a batch API`

### PR descriptions and vault records

Always put the technical review record in the GitHub PR description, even when an Obsidian vault is available, so a reviewer can assess the PR without opening the vault. Use the `asd-ste100` skill in `STE-flavored` mode, if it is installed, and prefer concise bullets or small tables over dense prose paragraphs. Target 300–550 words in the visible body and tuck long command outputs or test matrices inside `<details>`.

After the prefixed opening line, include only the sections that apply:

- **Why.** Explain why this PR is needed now: the trigger (issue, incident, bottleneck, user pain, or prerequisite for upcoming work), the impact of doing nothing, and the goal. Link the relevant issue, ticket, or Obsidian `Decisions/` note when one exists.
- **Problem and behavior.** Explain what was broken or missing, what changed, and the observable contracts (CLI flags, exit codes, HTTP statuses, invariants).
- **Before and after.** When the PR changes observable or measurable behavior, include a compact `Area | Before | After` table (or `Metric | Before | After | Delta` for benchmarks) covering only the dimensions that changed: performance and resources (latency, memory, query count, bundle or build size), contracts and bug repros (API payloads, HTTP statuses, CLI output or exit codes), architecture or data flow, UI (screenshots or clips), schema or config, failure modes and permissions, observability, or call-site ergonomics. State the input, dataset, or environment for any measured numbers:

  | Area | Before | After |
  | --- | --- | --- |
  | **Latency** *(1,000 rows, local PG)* | p95 `1,180 ms` | p95 `74 ms` (`-94%`) |
  | **DB queries** *(per request)* | `1 + N` (`101` queries) | `2` queries |
  | **Timeout failure mode** | Hung `30 s`, proxy `502` | Cancels at `5 s`, returns `504` |
  | **UI / contract / schema** | *(old behavior, shape, or screenshot)* | *(new behavior, shape, or screenshot)* |

- **Architecture and file map.** Summarize the end-to-end flow, changed files or packages and their responsibilities, and key public types or interfaces.
- **Design decisions and trade-offs.** List non-obvious choices and trade-offs. Clearly separate Kentaro's decisions from assistant proposals.
- **Validation.** Report only checks run on the final head commit: grouped commands or suites, pass counts, key scenarios covered, and manual checks. Drop superseded SHA runs and temporary debug overlays once committed tests cover them. Put verbose command dumps in `<details>`.
- **Risks and open items.** Note material limits, assumptions, and scope boundaries. Use `- [ ]` checkboxes only for unfinished checks, blockers, and concrete follow-ups; omit boilerplate merge or deploy checkboxes unless a real pending step exists.

**Keep it current, not chronological.** Describe the final implementation. When updating a PR after review or follow-up commits, rewrite the affected sections in place instead of appending `Review checks`, `Earlier checks`, or `Address review at <sha>` entries. Omit a `Commits` list and checked-off history from GitHub (GitHub tracks commits and review rounds natively).

When a connected Obsidian vault is accessible, mirror the PR description in the active PR note (`Active/PR <number> — <short title>.md`) alongside its YAML frontmatter (`status`, `repo`, `pr`, `target`, `goal` with secrets omitted) and dashboard links. Update `goal` if scope changes. Keep vault-only handoff context—such as a 1-line-per-round **Review notes** list (`<sha> — finding -> fixed in <sha>`) or post-merge verification—in the Obsidian note rather than bloating the GitHub PR body.

### Project tracking in Obsidian

Start at `second-brain/projects/seigyo/Seigyo.md` when the vault is available. Keep the dashboard focused on current state, open work, blockers, and next checks.

- Keep vision, roadmap, and build plan in `Planning/`. Explain how the system works in `Engineering/`. Record significant choices, their rationale, trade-offs, and sources in `Decisions/`. Link them from the dashboard. Put dated handoffs in `Archive/Session Handoffs.md`.
- GitHub holds the full review history. While a PR is open or in draft, mirror the review record in `Active/PR <number> — <short title>.md` with `status: open`, the repository, PR link, and goal. Reuse records by repository and number. Reconcile at session start and after PR work.
- On confirmed closure, update the relevant engineering and decision notes with lasting knowledge. Remove the active dashboard link and carry forward unfinished checks. Distinguish a merge into the actual target from closure without merge. Verify deployment and live behavior independently.
- Use the closure date in Vancouver time for `Archive/YYYY-MM.md`. Add one concise entry per PR with date, outcome, target branch, change, validation, outstanding work, and links to GitHub, the topic, and any preserved record. Update existing entries without duplication. A closed PR discovered without a local record only needs a summary.
- Mark the full note `status: closed` with outcome, closure date, target, and merge SHA if applicable. Set `archived: true`, `archived_date`, and `reason`. Move it to `second-brain/_archive/projects/seigyo/Active/`, preserving links. Keep existing legacy archives in place. If reopened, restore the note to `Active/`, clear closure metadata, restore the dashboard link, and mark the earlier summary superseded.
- If GitHub is unavailable, preserve the last confirmed state. If the vault is unavailable, continue the work and report the pending sync. Tracking never authorizes a GitHub merge or closure.
