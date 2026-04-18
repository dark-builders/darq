# Development Guide

> Generated: 2026-04-16 | Source: Cargo.toml, source analysis

## Prerequisites

- **Rust** (Edition 2024, stable toolchain)
- **Git** (for `gh` CLI integration and worktree operations)
- **GitHub CLI** (`gh`) — all GitHub API operations shell out to `gh` (not octocrab)
- **SQLite** — bundled via rusqlite `bundled` feature, no system install needed

## Build Commands

```bash
cargo build                          # Debug build (both crates)
cargo build --release                # Release build → target/release/darq
cargo build -p darq-core             # Build library crate only
cargo build -p darq                  # Build binary crate only
```

## Test Commands

```bash
cargo test                           # All unit + integration tests
cargo test -p darq-core              # Core library tests
cargo test -p darq                   # CLI binary tests
cargo test test_workflow_registry    # Single test by name
cargo test -p darq-core workflow::   # Tests in a module
```

### Integration Tests (workspace root)

```bash
cargo test --test spine_integration         # Run lifecycle + state machine
cargo test --test workflow_integration      # Workflow registry + chain routing
cargo test --test sweep_integration         # Sweep decision engine
cargo test --test chain_integration         # Full chain execution
cargo test --test phase1_5_integration      # Learning store + patterns
cargo test --test e2e_sat_ensemble          # SAT multi-judge ensemble
```

## Running

The binary and package are both named `darq`:

```bash
# Initialize a project
darq init

# Validate project setup
darq check

# Run the daemon
darq daemon start
darq daemon start --background
darq daemon stop
darq daemon status

# Launch TUI dashboard
darq tui

# Run full pipeline on a GitHub issue
darq run issue 42 --full

# Run individual workflow steps
darq issue plan 42
darq issue build 42
darq pr review 1
darq pr fix 1
darq pr merge 1

# Run SAT
darq sat run --target /path/to/project
darq sat run --run-id <run-id>

# Sweep a milestone
darq run milestone "Phase 2" --dry-run
darq milestone sweep "Phase 2"

# View status and stats
darq status
darq stats
```

## Configuration

### darq.yaml (project root)

Primary config — defines the target project, pipeline settings, agent backend, and learning parameters.

Key sections:
- `project` — name, repo (owner/name), description
- `pipeline` — max_retries, build/test/lint commands, base_branch, worktree_base
- `database` — SQLite path (default: `~/.darq/runs.db`)
- `ruvector` — vector DB dimensions, similarity thresholds
- `sona` — neural learning parameters (LoRA ranks, EWC lambda, SIMD)
- `agent` — binary name (opencode/claude/codex), args, timeout, env vars
- `learning` — inject_patterns flag

### .darq/sat.yaml (target project)

SAT scoring config — defines personas, scoring weights, judge settings.

Key settings:
- `threshold` — blended score pass/fail threshold (default: 70.0)
- `execution_weight` / `persona_weight` — scoring blend ratio
- `runs` — number of ensemble passes (default: 3)
- `persona_set` — which persona set to use
- `judges` — multi-judge consensus settings

### .darq/config/guardrail_rules.yaml

Workflow self-improvement rules — patterns matched against failure output to auto-add guardrails.

## Environment

- `RUST_LOG` — tracing log level (e.g., `RUST_LOG=debug`)
- `GITHUB_TOKEN` — for `gh` CLI authentication (or use `gh auth login`)
- Daemon files at `~/.darq/` (PID file, socket, database)

## Error Handling Conventions

- **darq-core**: typed errors via `thiserror` — `PipelineError` at top, domain errors (`ConfigError`, `DatabaseError`, `RunError`, `StreamingError`, `GitHubError`) nested
- **darq** (binary crate): `anyhow::Result` with `.context()` — **never use anyhow in darq-core**
- **Workflow errors**: `WorkflowError` has `is_retryable()` — network/timeout errors retry, config/merge errors don't
- **Retry strategy**: exponential backoff in `workflow/retry.rs`, configurable via `pipeline.max_retries`
