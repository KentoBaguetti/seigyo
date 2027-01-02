# Seigyo

Seigyo is a Rust terminal UI for directing and monitoring coding agents. The goal is to give developers one terminal where they can coordinate work across several agents and see what needs their attention.

## Vision

Submit one request and follow it from the overall task down to each agent’s work. The dashboard should show who is working, what is waiting on another task, and where you need to step in. Agents should pass work and review findings between roles without asking you to copy context between terminals.

For example, a supervising agent could split a feature into independent subtasks and coordinate several coder–reviewer pairs. If one reviewer finds a missing test, its coder could fix it while work continues on another subtask. You could follow that revision in the agent’s log and see whether it still blocks the overall request.

![Seigyo v1 multi-agent architecture](docs/assets/Seigyo-v1.png)

## How it works today

The current workflow is the first step toward that vision. A planner helps you write tasks while one coder and one reviewer work through the queue. Each handoff and verdict is visible in the dashboard.

1. You describe an idea to the **Planner**, which reads the code without editing it and drafts a task. Press **Ctrl+E** to send the draft to the task queue.
2. When the task starts, Seigyo records the current Git commit and runs the **Coder** with workspace-write access.
3. When coding succeeds, Seigyo sends the original request and Git baseline to a **Reviewer** with read-only access.
4. The reviewer returns a verdict. If it requests changes, Seigyo can resume the coder for one automatic revision and then review the result again. After a pass, the queue starts the next task.

Ratatui and Crossterm handle the terminal. The workflow runs one coder or reviewer process at a time, with the planner beside it, and turns their JSON events into activity logs, status updates, and token counts. Git supplies the baseline and workspace summary.

## Current features

- Plan the next task in a chat while the current one runs.
- Queue tasks, reorder or edit them, and choose profiles for each one. The queue survives a restart.
- Follow the handoff diagram or task tree, with readable activity and raw Codex logs for each role.
- Inspect review history, retry a review, or send pending findings back to the coder.
- Track Git changes, elapsed time, and token usage as you work.

## Quick start

You need a recent stable Rust toolchain with Cargo, Git, and an authenticated `codex` CLI on your PATH.

```sh
git clone https://github.com/KentoBaguetti/seigyo.git
cd seigyo
cargo build --locked
```

Change to the Git checkout you want the agents to work in. It needs at least one commit for automatic review. Run the built binary using its absolute path, for example `/path/to/seigyo/target/debug/seigyo`. To work on Seigyo itself, run `cargo run --locked` from this checkout.

Describe an idea and press **Enter** to talk to the planner. When the draft is ready, press **Ctrl+E** to queue it, then **F8** and **p** to start the queue. If the project already has a saved queue, first press **F8**, **t** to take ownership and **Esc** to return. To skip planning, press **Ctrl+T** and type the task yourself.

Press **F1** for shortcuts or **F6** for task details. **Ctrl+C** cancels a running agent or quits when idle.

## Documentation

- [Usage reference](docs/usage.md) covers keyboard controls, planning, the task queue, review results, and workspace metrics.
- [Agent profiles](docs/AGENT_PROFILES.md) covers custom profiles, project defaults, and skill setup.
- [Architecture](docs/architecture.md) covers the event loop, review lifecycle, and source layout.
