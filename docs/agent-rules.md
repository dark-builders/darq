# Project Context for AI Agents

_This file contains critical rules and patterns that AI agents must follow when implementing code in this project. Focus on unobvious details that agents might otherwise miss._

---

## Technology Stack & Versions

- **Rust edition 2024** — two-crate workspace
  - `darq-core` (library, all logic) — `thiserror` for errors, NO `anyhow`
  - `darq` (thin binary, named `darq`) — `anyhow` for error context
- **tokio 1.50** (full features) — async runtime
- **clap 4.6** (derive) — CLI argument parsing
- **serde_yml 0.0** — YAML serialization (NOT serde_yaml, which is deprecated)
- **rusqlite 0.39** (bundled, chrono) — compiles SQLite from source
- **agent-client-protocol 0.10.4** (unstable_session_usage) — ACP agent bridge
- **liquid 0.26** — prompt templates (Go-style `{{variable}}` syntax, NOT Tera)
- **ruvector-core 2.1** + **ruvector-sona 0.1.6** — vector DB + neural learning
- **ratatui 0.30** + **crossterm 0.29** — TUI rendering
- **config 0.15** — layered config: file → env vars → CLI args
- **reqwest** with `rustls-tls` — avoids OpenSSL C dependency
- **No git2/libgit2** — shells out to `git` CLI for all git operations
- **No octocrab** — shells out to `gh` CLI for all GitHub operations

### Critical Runtime Constraints

- **ACP futures are !Send** — all agent_runner code must use `tokio::task::LocalSet` + `block_in_place`. Never spawn ACP work on tokio's multi-thread executor.
- **rusqlite Connection is !Send** — wrapped in `Arc<Mutex<Connection>>`. Never `.await` while holding the lock — release the lock before any async point or deadlock.
- **JSON-lines IPC** — daemon protocol uses newlines as frame delimiters. Always `serde_json::to_string()`, never `to_string_pretty()`.
- **SQLite migrations are idempotent** — use `IF NOT EXISTS` / `CREATE TABLE IF NOT EXISTS`. Schema auto-migrates on daemon startup.

### Version Stability Notes

- `agent-client-protocol 0.10.4` is pre-1.0 with `unstable_session_usage` feature — expect breaking changes
- `ruvector-core` / `ruvector-sona` are early-stage — pin exact versions

## Critical Implementation Rules

### Rust Language Rules

- **Error boundary is crate-level**: `thiserror` in `darq-core`, `anyhow` in `darq`. Never cross these. Adding `anyhow` to darq-core is a build-breaking convention violation.
- **No `unwrap()` in production paths** — all workflows return `Result`. Use `?` propagation or explicit error handling.
- **`WorkflowError::is_retryable()`** — network/timeout errors are retryable; config/merge-conflict errors are not. New error variants must specify retryability.
- **Two async_trait modes**: `#[async_trait]` (Send) for Workflow trait, `#[async_trait(?Send)]` for ACP client. Using the wrong one causes cryptic compile errors.
- **`block_in_place` + `LocalSet` pattern** — the only safe way to call ACP from a tokio multi-thread runtime. Don't invent alternatives.
- **Shell out for external tools** — use `tokio::process::Command` for git/gh/agent binaries. Never use Rust bindings (git2, octocrab) — avoids C dependency chain.
- **Workspace dependency management** — all shared deps declared in root `Cargo.toml` with `workspace = true` in members. Never add a dep version directly to a member crate if it's already in workspace.

### Framework-Specific Rules

#### Workflow System
- **Implement the `Workflow` trait** — `kind() → WorkflowKind`, `name() → &'static str`, `async execute(&self, ctx: &WorkflowContext) → Result<WorkflowOutput, WorkflowError>`
- **Chain via `next_workflow`** — workflows return `WorkflowOutput` with optional `next_workflow: Option<WorkflowKind>`. Never hardcode workflow sequencing outside of this mechanism.
- **`WorkflowRegistry`** holds built-in + dynamic (WORKFLOW.md) workflows. New built-in workflows must be registered in the registry.
- **`WorkflowContext`** provides run state, config, and DB — don't create side-channel access to these resources.

#### Workflow Implementation
- **Workflows don't emit events** — RunManager handles all event broadcasting via `ctx`. Workflows return `WorkflowOutput`; the engine handles the rest.
- **Learning injection pattern** — `PlanIssue` queries ruvector/sona, writes `learned_patterns.md` to run dir, passes as `context_files` to agent prompt. Extraction happens atomically in `LearnUpdate` only.
- **Learning store is optional** — `ctx.learning_store` is `Option<Arc<...>>`. Always handle `None` gracefully (no-op fallback, not error).
- **Agent runner is serialized** — one agent process at a time via the daemon. Agent binary configurable in `darq.yaml` (`agent.binary`, default: `opencode`).

#### Daemon Architecture
- **Daemon owns all state** — CLI commands are stateless clients. Never store persistent state in the CLI crate.
- **`DaemonClient::connect_or_start()`** — always use this, never assume the daemon is running.
- **Event broadcasting is three-tier**: global broadcast → per-run filtered → external socket subscribers. New event types must propagate through all three tiers.

#### GitHub Service
- **All ops shell to `gh` CLI** — `GitHubClient::new(repo)` wraps `Command::new("gh")`. Subcommands get `--repo owner/repo`; `gh api` calls don't (repo in endpoint path).
- **Rate limits are retryable** — `gh` respects auth tokens (5000 req/hr). Retry-on-429 via `is_retryable()`.

#### Database Access in Workflows
- **Access via `ctx.db`** — use `ctx.db.conn().execute()` inside lock guard. Release the lock before any `.await` point.
- **Lock poisoning** — propagate as error, don't `unwrap()`.

#### Prompt Templates
- **Liquid engine** — use `{{variable}}` syntax. Not Tera, not Handlebars.
- **WORKFLOW.md frontmatter** — dynamic workflows define their prompts and config in YAML frontmatter parsed by the `config` crate.

### Testing Rules

- **Unit tests are inline** — `#[cfg(test)] mod tests { }` blocks in the same file. Use `use super::*` for imports.
- **All async tests require `#[tokio::test]`** — missing this causes silent hangs, not compile errors.
- **Integration tests live in `tests/`** at workspace root — `spine_integration.rs`, `sweep_integration.rs`, `workflow_integration.rs`. Run with `cargo test --test <name>`.
- **Test databases use `tempfile::tempdir()`** — each test gets a fresh SQLite DB in a temp directory. Never share DB state between tests.
- **Git test setup** — integration tests use `setup_git_repo()` helpers that create temp repos with initial commits.
- **ACP agent mocking** — Python mock helpers (`mock_acp_agent.py`) for integration tests that exercise the agent runner.
- **No `unwrap()` in tests without context** — prefer `.expect("descriptive message")` so failures are diagnosable.
- **Test naming** — prefix with `test_` (e.g., `test_workflow_improvement_adds_guardrail`). Descriptive names that document behavior.
- **Crate-scoped test runs** — `cargo test -p darq-core` or `cargo test -p darq`. Use `cargo test test_name` for single tests.

### Code Quality & Style Rules

- **No rustfmt.toml / clippy.toml** — uses Rust defaults for formatting and linting. Run `cargo fmt --check` and `cargo clippy --workspace` before committing.
- **Module-level docs** — use `//!` format (module name + brief purpose). All public APIs get `///` doc comments.
- **File naming** — snake_case for all Rust source files (e.g., `plan_issue.rs`, `agent_runner.rs`, `github_service.rs`).
- **Module organization** — one file per workflow, one file per major subsystem. Workflows live in `crates/darq-core/src/workflow/`.
- **Import ordering** — standard library first, external crates second, `use crate::*` third. Explicit paths preferred over glob imports.
- **Minimal public surface** — keep types and functions `pub(crate)` unless they need to be consumed by `darq`. Only `darq-core`'s public API crosses the crate boundary.
- **Serde conventions** — use `#[serde(rename_all = "snake_case")]` for enums serialized over IPC. Match the JSON-lines protocol field naming.

#### Tracing & Logging
- **Log levels**: `error!` unrecoverable, `warn!` retryable errors only, `info!` state transitions (workflow start/end), `debug!` parameter traces, `trace!` decision points.
- **Structured fields over string interpolation**: `debug!(workflow = %name, duration_ms = elapsed)` not `debug!("workflow {} took {}ms", name, elapsed)`.
- **Always attach `run_id` span** when inside a workflow execution context.
- **Never log credentials, file contents, or full command outputs** — even at debug level.

#### Error Messages
- **User-facing text in `#[error("...")]`** — plain English, lowercase, no trailing punctuation.
- **Technical context in structured fields**, not in the error message string (e.g., `EnvironmentNotReady { message, git_status, suggested_fix }`).
- **`anyhow::Context` in CLI only** — never in darq-core. Chain errors with `#[from]` / `#[source]`.

#### Config Fields
- **Defaults via `#[serde(default = "fn_name")]`** — not `Option<T>` for fields that always have a value.
- **Validation in `Config::validate()`** at daemon startup — not deferred to workflow runtime.

#### Derive Ordering
- **Standard order**: `Debug, Clone, Serialize, Deserialize` then `PartialEq, Eq, Hash` if needed.

### Development Workflow Rules

- **Binary is `darq`** - run with `cargo run -- <args>` during development.
- **Build commands**: `cargo build` (debug), `cargo build --release` (release). Both crates build together.
- **Lint before commit**: `cargo clippy --workspace` + `cargo fmt --check`.
- **Test before commit**: `cargo test` runs all unit tests across both crates.
- **Integration tests run separately**: `cargo test --test spine_integration`, etc. Use `-- --nocapture` for output.
- **Feature flags**: `cargo build --features onnx-embeddings` enables ONNX embeddings for ruvector. Test with and without.
- **Commit convention**: Conventional Commits — `type(scope): description`. Types: `feat`, `fix`, `docs`, `refactor`, `test`, `chore`, `security`. Scope optional but recommended (e.g., `fix(workflow):`, `feat(daemon):`).

#### File Layout
- **Project config**: `.darq/config.yaml` (project-local). Legacy `darq.yaml` at root still works but is deprecated — warns to migrate.
- **SAT config**: `.darq/sat.yaml` (project-local).
- **Custom workflows**: `.darq/workflows/` (project-local). Scanned at daemon startup.
- **Learning store**: `.darq/ruvector` (project-local). Legacy `~/.darq/ruvector` warns to migrate.
- **Daemon home**: `~/.darq/` — contains `daemon.sock`, `daemon.pid`, `runs.db`, `runs/`, `daemon.log`.

#### Local Environment Prerequisites
- `gh auth login` — required for all GitHub operations. Fails at runtime if not auth'd.
- Agent binary in PATH — default `opencode`, configurable via `.darq/config.yaml` `agent.binary`. Missing agent fails at runtime, not build time.
- C compiler (`cc`) — required for bundled SQLite compilation.
- Rust 1.82+ — required for edition 2024.

#### Daemon Development
- **Stale files after crash** — daemon doesn't clean up `~/.darq/daemon.sock` and `~/.darq/daemon.pid` on crash. Always `rm -f ~/.darq/daemon.{sock,pid}` before restarting after a crash.
- **No hot-reload** — config changes require daemon restart.
- **Debugging**: `RUST_LOG=darq=debug cargo run -- daemon start` enables debug logging to stderr.
- **If daemon hangs** — likely blocking on agent I/O. Check `ps aux | grep opencode`.

### Critical Don't-Miss Rules

#### Anti-Patterns
- **Never use `serde_yaml`** — it's deprecated. Always `serde_yml`.
- **Never use `anyhow` in `darq-core`** — only `thiserror`. The crate boundary is the error boundary.
- **Never use `git2` or `octocrab`** — shell out to `git`/`gh` CLI. No C binding dependencies.
- **Never `.await` while holding a `Mutex` lock** — release the lock first, then await. This applies to both DB access and SONA engine.
- **Never use `to_string_pretty()` for IPC** — newlines are frame delimiters in the JSON-lines protocol.
- **Never spawn ACP futures on the multi-thread executor** — use `block_in_place` + `LocalSet` only.
- **Never store persistent state in `darq`** — the daemon owns all state. CLI is stateless.
- **Never hardcode workflow sequencing** — use `WorkflowOutput::next_workflow` for chaining.
- **Never add a WorkflowKind variant without registering it in `WorkflowRegistry`** — serde will deserialize it fine, but the engine returns `None` and panics at runtime. Validate the full chain at startup.
- **Never perform side effects before recording state** — if a workflow pushes to GitHub, record the result in DB *before* returning success. Crash between side effect and record = orphaned state.
- **Never assume broadcast subscribers receive all events** — tokio broadcast drops oldest events when the buffer fills. Don't rely on event delivery for correctness, only for UI updates.

#### Edge Cases
- **Lock poisoning** — `Arc<Mutex<Connection>>` can be poisoned if a thread panics while holding the lock. Propagate as error, never `unwrap()`.
- **SONA engine absence** — `ctx.sona_engine` is `Option`. Always handle `None` (no-op, not error).
- **Learning store absence** — `ctx.learning_store` is `Option<Arc<...>>`. Graceful fallback required.
- **Agent binary missing** — fails at runtime, not compile time. Error message should suggest checking `.darq/config.yaml`.
- **Stale daemon socket** — after crash, socket file lingers. `connect_or_start()` handles stale detection but manual cleanup may be needed.
- **Worktree orphans** — if a run crashes before cleanup, worktrees persist on disk. No automatic GC exists. Manual cleanup may be needed.
- **Parallel run DB contention** — SQLite allows one writer at a time. Multiple concurrent workflow writes can hit `SQLITE_BUSY`. DB access is serialized via `Arc<Mutex<Connection>>`.
- **Agent partial output** — if the agent process times out or crashes mid-stream, stdout may contain incomplete JSON. Agent runner must handle parse failures gracefully.

#### Security
- **Never log credentials or tokens** — even at debug level.
- **SAT rate limiting** — implemented per security audit. Don't bypass.
- **Agent auto-approval is unscoped** — ACP permissions are auto-approved in headless mode. Log all approved permissions for audit trail.

---

## Usage Guidelines

**For AI Agents:**

- Read this file before implementing any code
- Follow ALL rules exactly as documented
- When in doubt, prefer the more restrictive option
- Update this file if new patterns emerge

**For Humans:**

- Keep this file lean and focused on agent needs
- Update when technology stack changes
- Review quarterly for outdated rules
- Remove rules that become obvious over time

Last Updated: 2026-04-16
