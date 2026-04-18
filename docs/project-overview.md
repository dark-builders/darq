# Project Overview

> Last updated: 2026-04-18

## What is darq?

darq is the **dark software factory** — software that writes itself, and gets smarter without you in between. Given a GitHub issue, darq plans the implementation, generates the code via an ACP-compatible AI agent, opens and reviews the PR, fixes review findings, merges, then SAT-tests the result through three persona-driven judges. Every successful run extracts patterns into a learning store; the next run starts smarter.

**Core loop:** `issue → plan → implement → review ⇄ fix → merge → SAT → learn → next run`

## Architecture type

CLI + background daemon + TUI, with three-tier event broadcasting.

- CLI commands are thin clients that connect to a long-lived daemon over a Unix socket
- The daemon owns all state (SQLite database, event broadcaster, workflow engine)
- The TUI is a real-time dashboard subscribed to the daemon's event stream
- Event distribution: global → per-run → external subscribers

## Tech stack

| Category | Technology |
|---|---|
| Language | Rust (edition 2024) |
| CLI | clap 4.6 (derive) |
| Async | tokio (multi-threaded runtime) |
| TUI | ratatui + crossterm |
| Database | rusqlite (SQLite, bundled) |
| Config | config + serde_yml |
| Templates | liquid |
| Agent protocol | agent-client-protocol (ACP, JSON-RPC over stdio) |
| Learning | ruvector-core (vector DB) + ruvector-sona (neural patterns) |
| GitHub | `gh` CLI (shelled out) |
| Logging | tracing + tracing-subscriber |
| Errors | thiserror (core) / anyhow (CLI) |

## Repository structure

Cargo workspace with two crates:

- **`darq-core`** — workflow engine, SAT engine, learning store, event broadcaster, configuration. All logic lives here.
- **`darq`** — thin binary crate. CLI command handlers, daemon lifecycle, TUI rendering.

## Key concepts

### 7-step workflow chain

```
PlanIssue → ImplementIssue → ReviewPr ⇄ FixReview → MergePr → SatVerify → LearnUpdate
```

`ReviewPr ⇄ FixReview` is a fix loop — review can route back to fix until the gate passes. `WorkflowEngine` chains stations together via `WorkflowOutput::next_workflow`.

### SAT — Scenario-driven AI Testing

Quality gate is persona-based judgment, not just `cargo test`. Three judges (junior / senior / maintainer) score the diff against rubric criteria. Scores blend into a verdict against a configurable threshold. Gate-failures route back to FixReview.

### Learning loop

Every successful run extracts patterns to a vector store (ruvector). `PlanIssue` retrieves the top-K similar past patterns and injects them into the agent's planning prompt as "what worked" / "what to avoid" hints. Neural pattern learning via `sona_engine` accumulates intelligence over time.

### Alien-living TUI

A 30 Hz ratatui dashboard with a chain-topology panel + agent oscilloscope. The scope shows the agent's heartbeat, breathing, and tool-use bursts as a live decay-trace. Three readable shapes — *idle / thinking / producing* — and per-station carrier signatures so you can read the workflow state from the wave.
