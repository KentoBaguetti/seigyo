# Seigyo

Seigyo is a Rust terminal UI for directing and monitoring coding agents. The goal is to give developers one terminal where they can coordinate work across several agents and see what needs their attention.

## Vision

Submit one request and follow it from the overall task down to each agent’s work. The dashboard should show who is working, what is waiting on another task, and where you need to step in. Agents should pass work and review findings between roles without asking you to copy context between terminals.

For example, a supervising agent could split a feature into independent subtasks and coordinate several coder–reviewer pairs. If one reviewer finds a missing test, its coder could fix it while work continues on another subtask. You could follow that revision in the agent’s log and see whether it still blocks the overall request.

## How it works today

The current workflow is the first step toward that vision. One coder and one reviewer take turns on a single request, with each handoff and verdict visible in the dashboard.

1. Seigyo records the current Git commit and runs the **Coder** with workspace-write access.
2. When coding succeeds, Seigyo sends the original request and Git baseline to a **Reviewer** with read-only access.
3. The reviewer returns a verdict. If it requests changes, Seigyo can resume the coder for one automatic revision and then review the result again.

Ratatui and Crossterm handle the terminal. The workflow runs one Codex CLI process at a time and turns its JSON events into activity logs, status updates, and token counts. Git supplies the baseline and workspace summary.

## Current features

- Follow the handoff diagram or task tree, with readable activity and raw Codex logs for each role.
- Inspect review history, retry a review, or send pending findings back to the coder.
- Track Git changes, elapsed time, and token usage as you work.
- Choose profiles per role, save project defaults, and use local Codex skills.

## Quick start

You need a recent stable Rust toolchain with Cargo, Git, and an authenticated `codex` CLI on your PATH.

```sh
git clone https://github.com/KentoBaguetti/seigyo.git
cd seigyo
cargo build --locked
```

Change to the Git checkout you want the agents to work in. It needs at least one commit for automatic review. Run the built binary using its absolute path, for example `/path/to/seigyo/target/debug/seigyo`. To work on Seigyo itself, run `cargo run --locked` from this checkout.

Type a request and press **Enter**. Press **F1** for shortcuts, **F6** for task details, or **F7** to choose profiles. **Ctrl+C** cancels the active agent or quits when idle.

## Documentation

- [Usage reference](docs/usage.md) covers keyboard controls, review results, and workspace metrics.
- [Profiles and skills](docs/profiles-and-skills.md) covers custom profiles, project defaults, and skill setup.
- [Architecture](docs/architecture.md) covers the event loop, review lifecycle, and source layout.
