# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project

darq is a Rust CLI + TUI that orchestrates spec-to-app software generation through an autonomous pipeline. It takes a GitHub issue, plans implementation via ACP-compatible AI agents, validates output through SAT (Scenario-driven AI Testing) with persona-based scoring, and feeds results back into a learning loop. Core loop: `spec → plan → implement → review → merge → test → learn → repeat`.

## Build & Test Commands

```bash
cargo build                          # Build all crates (debug)
cargo build --release                # Release build
cargo test                           # All unit tests (both crates)
cargo test -p darq-core              # Core library tests only
cargo test -p darq                   # CLI binary tests only
cargo test test_workflow_registry    # Single test by name
cargo test -p darq-core workflow::   # Tests in a module
cargo clippy --workspace             # Lint
cargo fmt --check                    # Format check
```

Integration tests live in `tests/` at the workspace root:
```bash
cargo test --test spine_integration
cargo test --test sweep_integration
cargo test --test workflow_integration
```

The binary and package are both named `darq`:
```bash
cargo run -- sat run --target /path/to/project
cargo run -- run issue 42 --full
```

## Workspace Structure

Two-crate workspace:
- **`crates/darq-core`** — All logic. Library crate. Uses `thiserror` for typed errors.
- **`crates/darq`** — Thin binary wrapper (package name `darq`). Uses `anyhow` for error context. Never use `anyhow` in darq-core.

## Architecture

### Daemon Model

darq uses a daemon architecture. Most CLI commands are thin clients that connect to a background daemon via Unix socket (`~/.darq/daemon.sock`).

- `darq daemon start` launches the daemon (owns DB, event broadcaster, workflow engine)
- CLI commands auto-start the daemon if not running (`DaemonClient::connect_or_start`)
- JSON-lines protocol over Unix socket for IPC
- `darq tui` connects to the daemon for real-time event streaming

### 7-Step Workflow Chain

Workflows implement the `Workflow` trait (`crates/darq-core/src/workflow/mod.rs`). The chain:

```
PlanIssue → ImplementIssue → ReviewPr → (FixReview → ReviewPr)* → MergePr → SatVerify → LearnUpdate
```

Each workflow returns `WorkflowOutput` with optional `next_workflow` to drive chaining. The `WorkflowRegistry` holds all 7 built-in workflows plus dynamically discovered WORKFLOW.md files.

### Agent Runner (ACP)

`workflow/agent_runner.rs` bridges darq to ACP-compatible coding agents via JSON-RPC over stdin/stdout. Key constraints:
- ACP SDK futures are `!Send` — uses `block_in_place` + `LocalSet`
- Auto-approves all permissions (headless mode)
- Agent binary is configurable in `darq.yaml` (`agent.binary`, defaults to `opencode`)

### GitHub Integration

All GitHub operations shell out to `gh` CLI (not octocrab, despite it being a dependency). See `workflow/github_service.rs`.

### Event Broadcasting

Three-tier system in `streaming.rs`:
1. Global broadcast channel (all events)
2. Per-run channels (filtered by run ID)
3. External subscribers (socket clients)

### Learning System

- **ruvector** — Vector DB for storing/querying learning patterns (`crates/darq-core/src/ruvector/`)
- **sona_engine** — Neural pattern learning with micro-LoRA (`crates/darq-core/src/sona_engine.rs`)
- Patterns extracted during `LearnUpdate` workflow, injected during `PlanIssue`

## Configuration

`darq.yaml` at project root. Key sections: `project`, `pipeline`, `database`, `ruvector`, `sona`, `agent`, `learning`. Loaded via the `config` crate with layered precedence (file → env → CLI args). See `crates/darq-core/src/config.rs` for all fields.

## Error Handling Conventions

- `darq-core`: typed errors via `thiserror`. Error hierarchy in `error.rs`: `PipelineError` → `ConfigError`, `DatabaseError`, `RunError`, `StreamingError`, `GitHubError`.
- `darq` (binary crate): `anyhow::Result` with `.context()` for human-readable error chains.
- Workflow errors (`WorkflowError` in `workflow/mod.rs`) have `is_retryable()` — network/timeout errors are retried, config/merge-conflict errors are not.

## Tech Stack Decisions

- **serde_yml** (not serde_yaml) — serde_yaml is deprecated
- **liquid** for prompt templates — matches Go-style `{{variable}}` syntax from the original dark-factory
- **rusqlite** with `bundled` feature — compiles SQLite from source, no system dependency
- **reqwest** with `rustls-tls` — avoids OpenSSL dependency for cross-compilation
- Shell out to `git` CLI in v1 (not git2) — avoids libgit2 C dependency
- Rust edition 2024

## Additional Context

- **[docs/index.md](./docs/index.md)** — Documentation index
- **[docs/agent-rules.md](./docs/agent-rules.md)** — Comprehensive AI agent implementation rules (runtime constraints, framework patterns, testing, code quality, anti-patterns, security)

## Directory-Scoped Agent Guides

Each subfolder `AGENTS.md` contains local navigation and conventions for that directory only. Project-wide rules live here and in [`docs/agent-rules.md`](./docs/agent-rules.md).

- **[crates/darq-core/src/AGENTS.md](./crates/darq-core/src/AGENTS.md)** — Module index for darq-core (SAT, config, DB, types, streaming, learning)
- **[crates/darq-core/src/workflow/AGENTS.md](./crates/darq-core/src/workflow/AGENTS.md)** — Workflow module structure, phase flow diagram, file-to-task mapping
- **[crates/darq-core/tests/AGENTS.md](./crates/darq-core/tests/AGENTS.md)** — Integration/E2E test patterns, mock agents, gating conventions
- **[crates/darq/src/commands/AGENTS.md](./crates/darq/src/commands/AGENTS.md)** — CLI command handlers, subcommand conventions
- **[crates/darq/src/daemon/AGENTS.md](./crates/darq/src/daemon/AGENTS.md)** — Daemon IPC architecture, socket protocol, method list
