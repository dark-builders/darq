# darq-core Tests

> For project-wide conventions and anti-patterns, see [CLAUDE.md](../../../CLAUDE.md) and [agent-rules.md](../../../docs/agent-rules.md).

## WHERE TO LOOK

| File | Pattern | Notes |
|------|---------|-------|
| `e2e_real.rs` | Real E2E gated by `DARQ_E2E=1` | Uses `gh` CLI, auto-cleanup, silent pass when env absent |
| `e2e_sat_ensemble.rs` | Mock SAT agent over stdio | `#[ignore]` by default; `mock_sat_agent.py` speaks ACP JSON-RPC |
| `spine_integration.rs` | In-memory API tests | `Api::in_memory()` for no-disk testing |
| `workflow_integration.rs` | `tempfile::tempdir()` | Sync tests with ephemeral filesystem |
| `mock_sat_agent.py` | ACP JSON-RPC over stdio | Binary rubric format: `PERSONA/CRITERION/EVIDENCE/VERDICT` |
| `mock_acp_agent.py` | ACP JSON-RPC over stdio | Handles initialize, session/new, session/prompt |

## LOCAL CONVENTIONS

- **`DARQ_E2E=1` gating** — Real E2E tests check `env::var("DARQ_E2E")` and silently pass when absent
- **`#[ignore]` on mock E2E** — `e2e_sat_ensemble.rs` uses `#[ignore]`; run with `cargo test -- --ignored`
- **Multi-thread tokio** — Mock agent tests use `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`
- **Python mock agents** — Speak ACP JSON-RPC 2.0, output `PERSONA:`/`CRITERION:`/`EVIDENCE:`/`VERDICT:` blocks
- **Do not hardcode issue numbers or PRs** — `e2e_real.rs` generates unique titles via timestamps
- **Do not assume `gh` CLI is present** — Tests requiring it are gated by `DARQ_E2E=1`
- **Do not use `mock_sat_agent.py` for unit tests** — It's for full ACP protocol E2E; unit tests should mock at Rust level
