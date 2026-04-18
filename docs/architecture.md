# Architecture

> Generated: 2026-04-16 | Source: Exhaustive source code analysis (17,487 LOC)

## Executive Summary

darq is a Rust CLI + daemon + TUI that orchestrates autonomous software generation pipelines. A background daemon owns all state (SQLite, event broadcaster, workflow engine) while CLI commands and the TUI connect as thin clients via Unix socket IPC. The core loop chains 7 workflows: plan → implement → review → fix → merge → test → learn. SAT (Scenario-driven AI Testing) validates output through persona-based scoring. A vector DB + neural learning system accumulates patterns across runs.

## System Architecture

```
┌──────────────────────────────────────────────────────────┐
│                     User Interface                        │
│                                                          │
│  ┌─────────┐   ┌──────────────┐   ┌──────────────────┐  │
│  │ CLI     │   │ TUI          │   │ Future: Web API  │  │
│  │ (clap)  │   │ (ratatui)    │   │ (axum SSE)       │  │
│  └────┬────┘   └──────┬───────┘   └──────────────────┘  │
│       │               │                                  │
│       └───────┬───────┘                                  │
│               │ Unix Socket (JSON-lines)                 │
│               ▼                                          │
│  ┌────────────────────────────────────────────────────┐  │
│  │              Daemon (background process)           │  │
│  │                                                    │  │
│  │  SocketServer ──▶ Request Dispatch (11 methods)    │  │
│  │       │                                            │  │
│  │       ▼                                            │  │
│  │  ┌──────────────────────────────────────────────┐  │  │
│  │  │              darq-core                       │  │  │
│  │  │                                              │  │  │
│  │  │  Api ──▶ RunManager ──▶ WorkflowEngine       │  │  │
│  │  │           │                │                  │  │  │
│  │  │           ▼                ▼                  │  │  │
│  │  │        Db (SQLite)    WorkflowRegistry        │  │  │
│  │  │           │                │                  │  │  │
│  │  │           ▼                ▼                  │  │  │
│  │  │    EventBroadcaster    7 Workflows            │  │  │
│  │  │    (3-tier events)     + MD workflows         │  │  │
│  │  │                            │                  │  │  │
│  │  │                   ┌────────┼────────┐         │  │  │
│  │  │                   ▼        ▼        ▼         │  │  │
│  │  │             AgentRunner  GitHub   Learning    │  │  │
│  │  │             (ACP/CLI)    (gh CLI)  (ruvector) │  │  │
│  │  └──────────────────────────────────────────────┘  │  │
│  └────────────────────────────────────────────────────┘  │
└──────────────────────────────────────────────────────────┘
```

## Daemon Architecture

The daemon is a long-running background process that owns:
- **SQLite database** (Arc<Mutex<Connection>>) — runs, approvals, artifacts, learnings, SAT trajectories
- **EventBroadcaster** — 3-tier real-time event distribution
- **WorkflowEngine** — registry + chain executor
- **LearningStore** (optional) — ruvector VectorDB

### Lifecycle

| File | Purpose |
|------|---------|
| `~/.darq/daemon.pid` | PID of running daemon |
| `~/.darq/daemon.sock` | Unix socket (0o600 permissions) |

Detection: PID file + socket exists + `libc::kill(pid, 0)` process alive check.
Auto-start: `DaemonClient::connect_or_start()` spawns daemon if not running, waits up to 5s for socket.
Shutdown: graceful via `shutdown` socket command.

### IPC Protocol

JSON-lines over Unix socket. 11 methods:

| Method | Direction | Purpose |
|--------|-----------|---------|
| `status` | req/resp | Run counts by status |
| `run_list` | req/resp | List runs with filters |
| `run_show` | req/resp | Full run state + artifacts + approvals |
| `run_approve` | req/resp | Approve run at approval gate |
| `run_cancel` | req/resp | Cancel a run |
| `workflow_start` | req/resp | Start single workflow (background) |
| `workflow_chain` | req/resp | Full 7-step chain (background) |
| `sweep` | req/resp | Process all issues in milestone |
| `subscribe` | push | Stream events (must be first command) |
| `stats` | req/resp | Learning analytics |
| `shutdown` | req/resp | Graceful daemon shutdown |

## Event Broadcasting

Three-tier distribution via `EventBroadcaster`:

1. **Global broadcast** (`broadcast::Sender<RunEvent>`) — all events to all subscribers
2. **Per-run channels** (`HashMap<String, broadcast::Sender>`) — events filtered by run ID
3. **External subscribers** (`Vec<mpsc::UnboundedSender>`) — socket clients, auto-pruned on disconnect

### Event Types

```
StatusChanged { run_id, from, to }
ArtifactAdded { run_id, artifact_id, kind }
ApprovalRecorded { run_id, approval_id, decision }
Log { run_id, level, message }
SatStarted { run_id, parent_run_id }
SatPersonaScore { run_id, persona, score }
SatVerdict { run_id, verdict }
```

## Run State Machine

```
Pending ──▶ Running ──▶ AwaitingApproval ──▶ Running ──▶ Completed
                │                │                         
                ▼                ▼                         
             Failed          Cancelled                     
                │                                          
                ▼                                          
            Cancelled                                      
```

Valid transitions enforced by `Run::transition()` in types.rs. Each transition: validate → update DB → broadcast event.

## Workflow Chain

### 7 Built-in Workflows

| # | Workflow | Entry | Output | Next |
|---|----------|-------|--------|------|
| 1 | `PlanIssue` | GitHub issue | Plan artifact | ImplementIssue |
| 2 | `ImplementIssue` | Plan + repo | Branch + PR | ReviewPr |
| 3 | `ReviewPr` | PR diff | Review comments | MergePr or FixReview |
| 3b | `FixReview` | Review comments | Fixed commits | ReviewPr (loop) |
| 4 | `MergePr` | Approved PR | Merged PR | LearnUpdate |
| 5 | `SatVerify` | Merged code | SAT scores + trajectory | LearnUpdate |
| 6 | `LearnUpdate` | All artifacts | Learning records | (terminal) |

### Chain Execution Flow

```
PlanIssue → ImplementIssue → ReviewPr → (FixReview ↔ ReviewPr)* → MergePr → LearnUpdate
                                                                         ↓
                                                                   SAT runs separately
                                                                   (post-merge, linked via parent_run_id)
```

- Sequential execution via `WorkflowEngine::execute_chain()`
- Approval gates pause at configurable steps (`pause_for_approval: true`)
- Retry with exponential backoff on retryable errors (network, timeout, spawn)
- Non-retryable errors (config, merge conflict) fail immediately
- Max steps configurable (default: 7)

### Agent Runner (ACP)

Bridges darq to ACP-compatible coding agents via JSON-RPC over stdin/stdout:

```
initialize → session/new → prompt → collect output → done
```

- Supports 3 backends: opencode (ACP), claude CLI, codex (ACP)
- Auto-approves all permissions (headless mode)
- Configurable timeout (default: 600s from darq.yaml)
- Session resumption via `session_id`
- Uses `block_in_place` + `LocalSet` because ACP SDK futures are `!Send`

### MD Workflows (User-Defined)

Users can define custom workflows as WORKFLOW.md files in `.darq/workflows/`. Parsed via `schema.rs` (YAML frontmatter + Liquid body), registered by `UnifiedWorkflowRegistry`. Self-improvement: on failure, `workflow_improver.rs` analyzes guardrail rules and auto-patches the workflow definition.

## Data Architecture

### SQLite Schema (7 tables)

| Table | Purpose | Key Columns |
|-------|---------|-------------|
| `runs` | Run state + metadata | id, status, issue_number, milestone, patterns_used, sat_score |
| `approvals` | Human approval records | run_id, decision, approved_by, notes |
| `artifacts` | Run output artifacts | run_id, kind (pr_url/diff/review/test/dialogue/plan), path, url |
| `learnings` | Extracted learning patterns | pattern_type, success_score, description, what_worked/failed |
| `sat_trajectories` | SAT run trajectory data | run_id, blended_score, verdict, embedding (BLOB), patterns_applied |
| `sat_persona_results` | Per-persona SAT scores | trajectory_id, persona, score, criterion_pass/total |
| `sat_criterion_results` | Per-criterion pass/fail | persona_result_id, criterion_name, passed, judge_reasoning |

WAL journal mode enabled. Foreign keys enforced. Migrations are idempotent (CREATE IF NOT EXISTS + ALTER ADD COLUMN with error suppression).

### Artifact System

6 artifact kinds tracked per run: `PrUrl`, `Diff`, `ReviewComments`, `TestResults`, `Dialogue`, `Plan`. Stored in SQLite with optional URL. Workflows produce and consume artifacts to pass data through the chain.

## Learning System

### Two-Layer Architecture

1. **ruvector (VectorDB)** — Stores `LearningRecord` with embeddings. Supports similarity search with configurable thresholds. Used by PlanIssue and FixReview to inject relevant patterns into agent prompts. Configurable embedder: ONNX (384-dim) or hash fallback.

2. **SONA (Neural Learning)** — `SonaEngine` + `ReasoningBank` from ruvector-sona. Manages trajectories (begin_run → record_phase → end_run), extracts patterns via LoRA learning, enforces quality threshold. Phase embeddings encode name + success + duration.

### Pattern Flow

```
Workflow execution
       │
       ▼
  LearnUpdate extracts patterns (rule-based + LLM semantic)
       │
       ├──▶ VectorDB (ruvector): embed → store
       ├──▶ SQLite: learning metadata
       └──▶ SONA: trajectory + pattern clustering
       
Next run:
       │
       ▼
  PlanIssue queries VectorDB for similar patterns
       │
       ▼
  Injects "what worked" / "patterns to avoid" into agent prompt
```

## SAT (Scenario-driven AI Testing)

### Scoring Architecture

```
Test execution (project's test command)
       │
       ▼
  Build scoring prompt (test results + persona definitions)
       │
       ▼
  Run N passes (ensemble) or M judges (consensus)
       │
       ├── Each pass: agent evaluates criteria per persona → binary PASS/FAIL
       │
       ▼
  Aggregate: median scores, reliability check, blended score
       │
       ▼
  Verdict: PASS (≥ threshold) or FAIL (< threshold)
```

- **Execution weight** (default 0.6): tests pass/fail
- **Persona weight** (default 0.4): criteria satisfaction
- **Ensemble**: N runs, median of scores, variance < 10.0
- **Multi-judge**: M judges, consensus threshold 15.0, reliability scoring
- **Persona sets**: library (Junior/Senior/Maintainer), cli_tool (Newbie/Power/Accessibility)

## TUI Dashboard

6-panel ratatui dashboard connected to daemon via event subscription:

| Panel | Content |
|-------|---------|
| Milestone | Current milestone progress |
| Runs | Active/recent runs with status |
| Approvals | Pending approval gates |
| PR State | Pull request status |
| SAT Status | Scoring results + persona breakdown |
| Learnings | Accumulated patterns + effectiveness |

Keyboard navigation between panels, confirmation dialogs for actions (approve/cancel).
