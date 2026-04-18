# Workflow Module

> For project-wide conventions and anti-patterns, see [CLAUDE.md](../../../../CLAUDE.md) and [agent-rules.md](../../../../docs/agent-rules.md).

## STRUCTURE

```
workflow/
├── mod.rs              # Type system: WorkflowKind, Workflow trait, context/output/error types, registry
├── chain.rs            # WorkflowEngine — sequential orchestration with approval gates
├── agent_runner.rs     # ACP agent spawner (stdio JSON-RPC)
├── executor.rs         # Markdown workflow executor
├── github_service.rs   # GitHub API via gh CLI subprocess
├── environment.rs      # Git workspace preparation + status checks
├── schema.rs           # WORKFLOW.md YAML frontmatter parser
├── registry.rs         # UnifiedWorkflowRegistry scanner
├── retry.rs            # Exponential backoff retry logic
├── workflow_improver.rs # Failure-driven workflow self-improvement
├── md_workflow.rs      # Wrapper for markdown-defined workflows
├── plan_issue.rs       # Phase 1: fetch issue → create plan via agent
├── implement_issue.rs  # Phase 2: run agent to write code + PR
├── review_pr.rs        # Phase 3: fetch diff → agent review
├── fix_review.rs       # Phase 4: apply review fixes via agent
├── merge_pr.rs         # Phase 5: squash-merge via GitHub API
├── sat_verify.rs       # Phase 6: run SAT ensemble scoring post-merge
└── learn_update.rs     # Phase 7: extract + store learning records
```

## PHASE FLOW

```
PlanIssue → ImplementIssue → ReviewPr → [FixReview] → MergePr → SatVerify → LearnUpdate
                ↑______________|          ↑__________|
                   (if review issues)      (if still issues)
```

Each phase:
1. Reads artifacts from prior phases (stored in `runs/{run_id}/`)
2. Spawns agent or calls GitHub API
3. Writes output artifacts
4. Returns `WorkflowOutput { artifacts, next_workflow, summary }`

## WHERE TO LOOK

| Task | File | Notes |
|------|------|-------|
| 7-phase chain orchestration | `chain.rs` | `WorkflowEngine::execute_chain`, approval gates, artifact storage |
| ACP agent spawning | `agent_runner.rs` | `AgentRunner::run_simple`, single-threaded ACP runtime |
| Workflow type system | `mod.rs` | `WorkflowKind` enum, `Workflow` trait, `WorkflowError` variants |
| WORKFLOW.md parsing | `schema.rs` | YAML frontmatter + markdown body, guardrails, learning config |
| Markdown workflow execution | `executor.rs` | `execute_md()` — template rendering, learning injection, workflow improvement |
| gh CLI GitHub wrapper | `github_service.rs` | `GitHubClient`, `RepoRef`, issue/PR/diff/merge operations |
| Git workspace setup | `environment.rs` | `ensure_environment_ready()`, fetch, checkout, branch |
| Retry with backoff | `retry.rs` | `with_retry()`, exponential backoff, retryable error detection |
| Workflow self-improvement | `workflow_improver.rs` | `WorkflowImprover::improve()`, failure analysis, guardrail suggestions |
| Markdown workflow registry | `registry.rs` | `UnifiedWorkflowRegistry::scan()` for `.darq/workflows/` |

## LOCAL CONVENTIONS

- Agent config: `AgentConfig::from_settings()` from `crate::config::AgentSettings`
- Markdown workflows scanned from `.darq/workflows/` directory
- Learning store queries use `ruvector` for semantic search
- No agent spawning outside `agent_runner.rs` — single ACP protocol entry point
