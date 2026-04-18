# darq-core/src

> For project-wide conventions and anti-patterns, see [CLAUDE.md](../../../CLAUDE.md) and [agent-rules.md](../../../docs/agent-rules.md).

## MODULE INDEX

| File/Dir | Purpose |
|----------|---------|
| `sat.rs` | SAT scoring engine — ensemble math, persona evaluation, verdict computation |
| `config.rs` | darq.yaml loader — layered config with environment overrides |
| `db.rs` | SQLite persistence — run history, migrations, queries |
| `types.rs` | Domain types — Run, RunStatus, Artifact, Approval, SAT types |
| `api.rs` | High-level API facade wiring RunManager + config + streaming |
| `run_manager.rs` | Run lifecycle state machine — create, start, approve, complete, fail |
| `streaming.rs` | tokio broadcast channel for real-time event distribution |
| `sweep.rs` | Sweep decision engine — milestone progress tracking |
| `sona_engine.rs` | SONA engine — pattern learning and effectiveness tracking |
| `error.rs` | Typed error hierarchy — PipelineError, ConfigError, DatabaseError, RunError |
| `embedding.rs` | Embedding utilities for learning store vector operations |
| `ruvector/` | Learning store integration — ruvector-core wrapper |
| `workflow/` | 7 workflow implementations (see `workflow/AGENTS.md`) |

## LOCAL CONVENTIONS

- **Artifact kinds** — `ArtifactKind` enum tracks code, plan, review, sat_result, learned_pattern
- **Run state machine** — Pending → Running → AwaitingApproval → Completed/Failed/Cancelled
- **Api::in_memory()** — test constructor using in-memory SQLite for zero-disk testing
- **Multi-judge ensemble** — 3 personas minimum, quorum voting, blended score threshold (default 70%)
