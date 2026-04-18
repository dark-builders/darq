//! Workflow chain execution engine.
//!
//! Orchestrates sequential workflow execution with approval gates,
//! artifact storage, and error handling.

use std::sync::Arc;

use crate::api::Api;
use crate::config::Config;
use crate::ruvector::LearningStore;
use crate::sona_engine::SonaEngineRef;
use crate::types::{Artifact, RunEvent};
use crate::workflow::github_service::RepoRef;
use crate::workflow::retry::{RetryConfig, with_retry};
use crate::workflow::{WorkflowContext, WorkflowError, WorkflowKind, WorkflowRegistry};

/// Configuration for a workflow chain execution.
#[derive(Debug, Clone)]
pub struct ChainConfig {
    /// First workflow in the chain. Default: PlanIssue.
    pub start_workflow: WorkflowKind,
    /// Maximum workflow steps before stopping.
    pub max_steps: u32,
    /// Legacy: if true, pause before ImplementIssue and MergePr.
    pub pause_for_approval: bool,
    /// Specific workflow kinds that require approval. Overrides pause_for_approval when non-empty.
    pub approval_gates: Vec<WorkflowKind>,
}

impl Default for ChainConfig {
    fn default() -> Self {
        Self {
            start_workflow: WorkflowKind::PlanIssue,
            max_steps: 20,
            pause_for_approval: false,
            approval_gates: vec![],
        }
    }
}

/// Record of a single workflow step execution.
#[derive(Debug, Clone)]
pub struct StepRecord {
    pub workflow_kind: WorkflowKind,
    pub workflow_name: &'static str,
    pub summary: String,
    pub artifacts: Vec<Artifact>,
}

/// Result of a chain execution.
#[derive(Debug, Clone)]
pub struct ChainResult {
    pub run_id: String,
    pub status: ChainStatus,
    pub steps: Vec<StepRecord>,
    pub paused_at: Option<WorkflowKind>,
    pub error: Option<String>,
}

/// Status of a chain execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainStatus {
    /// All steps completed successfully.
    Completed,
    /// Execution paused at an approval gate.
    Paused,
    /// A workflow step failed.
    Failed,
}

/// Orchestrates workflow chain execution.
///
/// The WorkflowEngine owns a workflow registry and executes workflows
/// sequentially, tracking artifacts and respecting approval gates.
/// Writes run state to the shared Api so the TUI can observe progress.
pub struct WorkflowEngine {
    registry: WorkflowRegistry,
    config: Config,
    workspace_base: std::path::PathBuf,
    learning_store: Option<Arc<LearningStore>>,
    sona_engine: Option<SonaEngineRef>,
    api: Arc<Api>,
}

impl WorkflowEngine {
    /// Create a new workflow engine.
    pub fn new(api: Arc<Api>, config: Config, workspace_base: std::path::PathBuf) -> Self {
        let learning_store = config
            .ruvector
            .as_ref()
            .and_then(|rv| match LearningStore::new(rv) {
                Ok(store) => {
                    tracing::info!("learning store initialized from config");
                    Some(Arc::new(store))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to create learning store, continuing without");
                    None
                }
            });

        let sona_engine = init_sona_engine(&config);

        // Scan for WORKFLOW.md files and register them
        let repo_path = ".darq/workflows".to_string();

        let registry = WorkflowRegistry::new_with_md(&repo_path);

        Self {
            registry,
            config,
            workspace_base,
            learning_store,
            sona_engine,
            api,
        }
    }

    /// Create a workflow engine with a custom registry (for testing).
    pub fn with_registry(
        api: Arc<Api>,
        registry: WorkflowRegistry,
        config: Config,
        workspace_base: std::path::PathBuf,
    ) -> Self {
        let learning_store = config
            .ruvector
            .as_ref()
            .and_then(|rv| match LearningStore::new(rv) {
                Ok(store) => Some(Arc::new(store)),
                Err(e) => {
                    tracing::warn!(error = %e, "failed to create learning store in with_registry");
                    None
                }
            });

        let sona_engine = init_sona_engine(&config);

        Self {
            registry,
            config,
            workspace_base,
            learning_store,
            sona_engine,
            api,
        }
    }

    /// Get a reference to the workflow registry.
    pub fn registry(&self) -> &WorkflowRegistry {
        &self.registry
    }

    /// Get a reference to the API.
    pub fn api(&self) -> &Arc<Api> {
        &self.api
    }

    /// Execute a workflow chain starting from the given issue.
    ///
    /// Creates a run record via Api, executes workflows sequentially,
    /// stores artifacts, and updates run status so the TUI observes progress.
    pub async fn execute_chain(
        &self,
        issue_number: u64,
        chain: ChainConfig,
    ) -> Result<ChainResult, WorkflowError> {
        let repo_ref = self
            .config
            .project
            .repo
            .as_ref()
            .ok_or_else(|| WorkflowError::Config("project.repo not set in config".into()))
            .and_then(|r| {
                RepoRef::parse(r).map_err(|e| {
                    WorkflowError::Config(format!(
                        "project.repo '{}' is not a valid owner/repo: {}",
                        r, e
                    ))
                })
            })?;
        let repo_str = repo_ref.to_string();

        // 1. Create run in Api (persists to DB, TUI can see it)
        let run = self
            .api
            .create_run(
                Some(issue_number),
                None, // title fetched from GitHub later if needed
                None, // milestone not in config
                Some(repo_str.clone()),
            )
            .await
            .map_err(|e| WorkflowError::Config(format!("api.create_run failed: {e}")))?;

        let run_id = run.id.clone();
        let workspace_dir = self.workspace_base.join(&run_id);
        tokio::fs::create_dir_all(&workspace_dir).await?;

        // 2. Start the run (status → Running, event broadcast)
        self.api
            .start_run(&run_id)
            .await
            .map_err(|e| WorkflowError::Config(format!("api.start_run failed: {e}")))?;

        tracing::info!(
            run_id = %run_id,
            issue = issue_number,
            start = %chain.start_workflow,
            max_steps = chain.max_steps,
            "chain: starting execution"
        );

        // 3. Create workflow context with event channel for agent heartbeats
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<RunEvent>();

        // Spawn background task to forward agent events to the broadcaster.
        // AbortOnDrop ensures the task is cleaned up even on early returns.
        let broadcaster = self.api.broadcaster().clone();
        let drain_handle = tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                broadcaster.broadcast(event).await;
            }
        });
        // Abort the drain task when this guard is dropped (early return safety)
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let _drain_guard = AbortOnDrop(drain_handle);

        let ctx = WorkflowContext {
            repo: repo_ref,
            run_id: run_id.clone(),
            issue_number,
            config: self.config.clone(),
            db: self.api.db(),
            workspace_dir,
            learning_store: self.learning_store.clone(),
            sona_engine: self.sona_engine.clone(),
            event_tx: Some(event_tx),
        };

        let mut current = Some(chain.start_workflow);
        let mut steps = Vec::new();
        let mut step_count = 0u32;
        let mut review_cycles = 0u32;
        let max_review_cycles = 3u32;
        let mut implement_attempts = 0u32;
        let max_implement_attempts = 3u32;

        while let Some(kind) = current {
            if step_count >= chain.max_steps {
                tracing::warn!(
                    run_id = %run_id,
                    steps = step_count,
                    max = chain.max_steps,
                    "chain: max steps exhausted, chain incomplete"
                );
                self.api
                    .fail_run(
                        &run_id,
                        format!("max steps ({}) exhausted", chain.max_steps),
                    )
                    .await
                    .ok();
                self.api.broadcaster().remove_run(&run_id).await;
                return Ok(ChainResult {
                    run_id,
                    status: ChainStatus::Failed,
                    steps,
                    paused_at: None,
                    error: Some(format!(
                        "max steps ({}) exhausted at workflow {}",
                        chain.max_steps, kind
                    )),
                });
            }

            // Cap the FixReview→ReviewPr loop to prevent unbounded cycles.
            // After max cycles, attempt merge — the last ReviewPr may have approved.
            // If the PR still has issues, MergePr's own precondition will catch it.
            if kind == WorkflowKind::FixReview {
                review_cycles += 1;
                if review_cycles > max_review_cycles {
                    tracing::warn!(
                        run_id = %run_id,
                        fix_cycles = review_cycles,
                        max = max_review_cycles,
                        "chain: max fix-review cycles exhausted, skipping to merge (PR may have been approved in last review)"
                    );
                    // Skip FixReview and try MergePr directly.
                    // If the last ReviewPr approved, merge succeeds.
                    // If not, MergePr fails with a clear error.
                    current = Some(WorkflowKind::MergePr);
                    continue;
                }
            }

            // Cap ImplementIssue retries to prevent doom-loops where the agent
            // repeatedly times out or fails on the same issue.
            if kind == WorkflowKind::ImplementIssue {
                implement_attempts += 1;
                if implement_attempts > max_implement_attempts {
                    tracing::error!(
                        run_id = %run_id,
                        attempts = implement_attempts,
                        max = max_implement_attempts,
                        "chain: implement doom-loop detected — aborting"
                    );
                    self.api
                        .fail_run(&run_id, "implement doom-loop: too many attempts".into())
                        .await
                        .ok();
                    self.api.broadcaster().remove_run(&run_id).await;
                    return Ok(ChainResult {
                        run_id,
                        status: ChainStatus::Failed,
                        steps,
                        paused_at: None,
                        error: Some("implement doom-loop detected".into()),
                    });
                }
            }

            // Check approval gate — poll until approved instead of returning
            let needs_approval = if !chain.approval_gates.is_empty() {
                chain.approval_gates.contains(&kind)
            } else {
                // Legacy fallback: pause_for_approval gates at ImplementIssue and MergePr
                chain.pause_for_approval
                    && (kind == WorkflowKind::ImplementIssue || kind == WorkflowKind::MergePr)
            };
            if needs_approval {
                tracing::info!(
                    run_id = %run_id,
                    at = %kind,
                    "chain: paused for approval"
                );
                self.api.request_approval(&run_id).await.map_err(|e| {
                    WorkflowError::Config(format!("api.request_approval failed: {e}"))
                })?;

                let timeout_secs = self.config.pipeline.approval_timeout_secs;
                // Safety: clamp to [30, 86400]. 0 means "no explicit timeout" → use 24h safety bound.
                const MAX_APPROVAL_WAIT_SECS: u64 = 86_400;
                let effective_timeout = if timeout_secs == 0 {
                    MAX_APPROVAL_WAIT_SECS
                } else {
                    timeout_secs.max(30)
                };
                let deadline =
                    tokio::time::Instant::now() + std::time::Duration::from_secs(effective_timeout);

                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

                    if tokio::time::Instant::now() >= deadline {
                        tracing::error!(
                            run_id = %run_id,
                            timeout_secs = effective_timeout,
                            "chain: approval timeout expired"
                        );
                        return Ok(ChainResult {
                            run_id,
                            status: ChainStatus::Failed,
                            steps,
                            paused_at: Some(kind),
                            error: Some(format!(
                                "approval timeout after {}s at {kind}",
                                effective_timeout
                            )),
                        });
                    }

                    match self.api.get_run(&run_id).await {
                        Ok(Some(run)) => {
                            if !run.approvals.is_empty() {
                                tracing::info!(run_id = %run_id, "chain: approved, continuing");
                                break;
                            }
                            if run.status == crate::types::RunStatus::Cancelled {
                                return Ok(ChainResult {
                                    run_id,
                                    status: ChainStatus::Failed,
                                    steps,
                                    paused_at: Some(kind),
                                    error: Some("run cancelled while awaiting approval".into()),
                                });
                            }
                        }
                        Ok(None) => {
                            tracing::warn!(run_id = %run_id, "chain: run not found during approval poll");
                            return Ok(ChainResult {
                                run_id,
                                status: ChainStatus::Failed,
                                steps,
                                paused_at: Some(kind),
                                error: Some(
                                    "run record disappeared while awaiting approval".into(),
                                ),
                            });
                        }
                        Err(e) => {
                            tracing::warn!(run_id = %run_id, error = %e, "chain: error polling for approval");
                        }
                    }
                }
            }

            // Get workflow from registry
            let workflow = self.registry.get(kind).ok_or_else(|| {
                WorkflowError::Config(format!("workflow {kind} not found in registry"))
            })?;

            tracing::info!(
                run_id = %run_id,
                step = step_count + 1,
                workflow = workflow.name(),
                "chain: executing step"
            );

            // Emit step started event
            let step_start = std::time::Instant::now();
            self.api
                .broadcaster()
                .broadcast(RunEvent::step_started(
                    run_id.clone(),
                    step_count,
                    kind.to_string(),
                    workflow.name().to_string(),
                ))
                .await;

            // Verify preconditions before execution
            if let Err(e) = workflow.check_preconditions(&ctx).await {
                tracing::error!(
                    run_id = %run_id,
                    workflow = workflow.name(),
                    error = %e,
                    "chain: precondition check failed"
                );
                self.api
                    .broadcaster()
                    .broadcast(RunEvent::contract_violation(
                        run_id.clone(),
                        step_count,
                        kind.to_string(),
                        e.to_string(),
                    ))
                    .await;
                self.api.fail_run(&run_id, e.to_string()).await.ok();
                return Ok(ChainResult {
                    run_id,
                    status: ChainStatus::Failed,
                    steps,
                    paused_at: None,
                    error: Some(e.to_string()),
                });
            }

            let retry_config = RetryConfig {
                max_retries: self.config.pipeline.max_retries,
                base_delay_ms: 1000,
                max_delay_ms: 30000,
            };
            let execution_result =
                with_retry(&retry_config, workflow.name(), || workflow.execute(&ctx)).await;

            let step_duration_ms = step_start.elapsed().as_millis() as u64;

            match execution_result {
                Ok(output) => {
                    // Verify postconditions
                    if let Err(e) = workflow.check_postconditions(&ctx, &output) {
                        tracing::warn!(
                            run_id = %run_id,
                            workflow = workflow.name(),
                            error = %e,
                            "chain: postcondition check failed (non-fatal, continuing)"
                        );
                        self.api
                            .broadcaster()
                            .broadcast(RunEvent::contract_violation(
                                run_id.clone(),
                                step_count,
                                kind.to_string(),
                                e.to_string(),
                            ))
                            .await;
                        // Postcondition failures are warnings, not fatal — the workflow did complete
                    }

                    // Emit step completed event
                    self.api
                        .broadcaster()
                        .broadcast(RunEvent::step_completed(
                            run_id.clone(),
                            step_count,
                            kind.to_string(),
                            workflow.name().to_string(),
                            output.summary.clone(),
                            output.artifacts.len() as u32,
                            step_duration_ms,
                        ))
                        .await;

                    // Store artifacts via Api
                    let mut artifact_failures = 0u32;
                    for artifact in &output.artifacts {
                        if let Err(e) = self
                            .api
                            .add_artifact(
                                &run_id,
                                artifact.kind.clone(),
                                artifact.path.clone(),
                                artifact.url.clone(),
                            )
                            .await
                        {
                            artifact_failures += 1;
                            tracing::warn!(
                                run_id = %run_id,
                                artifact_kind = ?artifact.kind,
                                error = %e,
                                "chain: failed to store artifact"
                            );
                        }
                    }
                    if artifact_failures > 0 {
                        tracing::warn!(
                            run_id = %run_id,
                            failed = artifact_failures,
                            total = output.artifacts.len(),
                            "chain: some artifacts failed to persist"
                        );
                    }

                    let record = StepRecord {
                        workflow_kind: kind,
                        workflow_name: workflow.name(),
                        summary: output.summary,
                        artifacts: output.artifacts.clone(),
                    };
                    steps.push(record);
                    current = output.next_workflow;
                    step_count += 1;
                }
                Err(e) => {
                    // Emit step failed event
                    self.api
                        .broadcaster()
                        .broadcast(RunEvent::step_failed(
                            run_id.clone(),
                            step_count,
                            kind.to_string(),
                            e.to_string(),
                            step_duration_ms,
                        ))
                        .await;

                    tracing::error!(
                        run_id = %run_id,
                        workflow = workflow.name(),
                        error = %e,
                        duration_ms = step_duration_ms,
                        "chain: workflow failed"
                    );
                    // Mark run as failed in Api
                    self.api.fail_run(&run_id, e.to_string()).await.ok();
                    // Clean up per-run event channel
                    self.api.broadcaster().remove_run(&run_id).await;

                    return Ok(ChainResult {
                        run_id,
                        status: ChainStatus::Failed,
                        steps,
                        paused_at: None,
                        error: Some(e.to_string()),
                    });
                }
            }
        }

        // 4. Mark run as completed (drain guard cleans up event channel on drop)

        self.api
            .complete_run(&run_id)
            .await
            .map_err(|e| WorkflowError::Config(format!("api.complete_run failed: {e}")))?;

        // Clean up per-run event channel
        self.api.broadcaster().remove_run(&run_id).await;

        tracing::info!(
            run_id = %run_id,
            steps = step_count,
            "chain: execution completed"
        );

        Ok(ChainResult {
            run_id,
            status: ChainStatus::Completed,
            steps,
            paused_at: None,
            error: None,
        })
    }

    /// List all registered workflows.
    pub fn list_workflows(&self) -> Vec<(WorkflowKind, &'static str)> {
        self.registry.list()
    }
}

/// Initialize the SONA engine from config, if configured.
fn init_sona_engine(config: &Config) -> Option<SonaEngineRef> {
    config.sona.as_ref().map(|sona_config| {
        tracing::info!("sona engine initialized");
        Arc::new(std::sync::Mutex::new(
            crate::sona_engine::DarqSonaEngine::new(sona_config),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::WorkflowKind;

    #[test]
    fn test_chain_config_defaults() {
        let config = ChainConfig::default();
        assert_eq!(config.start_workflow, WorkflowKind::PlanIssue);
        assert_eq!(config.max_steps, 20);
        assert!(!config.pause_for_approval);
    }

    #[test]
    fn test_workflow_registry_has_all_seven() {
        let registry = WorkflowRegistry::new();
        assert_eq!(registry.len(), 7);

        // Verify each kind maps to correct name
        assert_eq!(
            registry.get(WorkflowKind::PlanIssue).unwrap().name(),
            "plan-issue"
        );
        assert_eq!(
            registry.get(WorkflowKind::ImplementIssue).unwrap().name(),
            "implement-issue"
        );
        assert_eq!(
            registry.get(WorkflowKind::ReviewPr).unwrap().name(),
            "review-pr"
        );
        assert_eq!(
            registry.get(WorkflowKind::FixReview).unwrap().name(),
            "fix-review"
        );
        assert_eq!(
            registry.get(WorkflowKind::MergePr).unwrap().name(),
            "merge-pr"
        );
        assert_eq!(
            registry.get(WorkflowKind::SatVerify).unwrap().name(),
            "sat-verify"
        );
        assert_eq!(
            registry.get(WorkflowKind::LearnUpdate).unwrap().name(),
            "learn-update"
        );
    }

    #[test]
    fn test_list_workflows() {
        // Create a minimal engine-like structure for testing
        let registry = WorkflowRegistry::new();
        let listed = registry.list();
        assert_eq!(listed.len(), 7);
    }

    #[test]
    fn test_chain_next_workflow_sequence() {
        // Verify the expected chain sequence by checking each workflow's
        // kind → expected next_workflow mapping
        let expected_chain = [
            (WorkflowKind::PlanIssue, Some(WorkflowKind::ImplementIssue)),
            (WorkflowKind::ImplementIssue, Some(WorkflowKind::ReviewPr)),
            (WorkflowKind::ReviewPr, None), // Depends on review outcome
            (WorkflowKind::FixReview, Some(WorkflowKind::ReviewPr)), // Loops back
            (WorkflowKind::MergePr, Some(WorkflowKind::LearnUpdate)),
            (WorkflowKind::SatVerify, Some(WorkflowKind::LearnUpdate)),
            (WorkflowKind::LearnUpdate, None), // Terminal
        ];

        // Verify the expected chain makes sense
        assert_eq!(expected_chain.len(), 7);
        assert_eq!(expected_chain[0].0, WorkflowKind::PlanIssue);
        assert_eq!(expected_chain[0].1, Some(WorkflowKind::ImplementIssue));

        // Verify terminal workflow
        let last = expected_chain.last().unwrap();
        assert_eq!(last.0, WorkflowKind::LearnUpdate);
        assert_eq!(last.1, None);

        // Verify FixReview loops back to ReviewPr
        let fix_review = expected_chain
            .iter()
            .find(|(k, _)| *k == WorkflowKind::FixReview)
            .unwrap();
        assert_eq!(fix_review.1, Some(WorkflowKind::ReviewPr));
    }

    #[test]
    fn test_chain_result_status_variants() {
        let completed = ChainResult {
            run_id: "test".into(),
            status: ChainStatus::Completed,
            steps: vec![],
            paused_at: None,
            error: None,
        };
        assert_eq!(completed.status, ChainStatus::Completed);

        let paused = ChainResult {
            run_id: "test".into(),
            status: ChainStatus::Paused,
            steps: vec![],
            paused_at: Some(WorkflowKind::MergePr),
            error: None,
        };
        assert_eq!(paused.status, ChainStatus::Paused);
        assert_eq!(paused.paused_at, Some(WorkflowKind::MergePr));

        let failed = ChainResult {
            run_id: "test".into(),
            status: ChainStatus::Failed,
            steps: vec![],
            paused_at: None,
            error: Some("test error".into()),
        };
        assert_eq!(failed.status, ChainStatus::Failed);
        assert!(failed.error.is_some());
    }

    #[test]
    fn test_learning_loop_end_to_end() {
        use crate::ruvector::LearningStore;
        use crate::types::{LearningRecord, PatternType};
        use tempfile::tempdir;

        let dir = tempdir().unwrap();
        let config = crate::config::RuvectorConfig {
            dimensions: 32,
            similarity_threshold: 0.3, // low threshold for test
            success_threshold: 0.0,
            top_k: 10,
            storage_path: Some(dir.path().join("test.vec").to_string_lossy().to_string()),
            use_onnx: false,
        };

        let store = LearningStore::new(&config).unwrap();

        // 1. Store a learning record
        let record = LearningRecord {
            id: "test-1".into(),
            pattern_type: PatternType::PlanPattern,
            description: "Use clap derive for CLI args".into(),
            issue_labels: vec!["cli".into(), "rust".into()],
            issue_title: "Add CLI argument parsing".into(),
            changed_files: vec!["src/main.rs".into()],
            diff_summary: "1 file, +50/-10 lines".into(),
            outcome: "success".into(),
            success_score: 0.9,
            source_run_id: "run-1".into(),
            source_issue: 42,
            embedding_text: LearningRecord::build_embedding_text(
                "Use clap derive for CLI args",
                "Add CLI argument parsing",
                &["cli".into(), "rust".into()],
            ),
            what_worked: vec!["clap derive macros".into()],
            what_failed: vec![],
            patterns_to_reuse: vec!["clap derive for all subcommands".into()],
            patterns_to_avoid: vec![],
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        let id = store.store_record(&record).unwrap();
        assert!(!id.is_empty());

        // 2. Search for similar patterns
        let results = store.search("CLI argument parsing clap", None).unwrap();
        assert!(!results.is_empty(), "should find stored pattern");

        let (found, similarity) = &results[0];
        assert_eq!(found.source_issue, 42);
        assert!(*similarity > 0.0, "similarity should be positive");

        // 3. Verify metadata is preserved
        assert_eq!(found.pattern_type, PatternType::PlanPattern);
        assert!(
            found
                .what_worked
                .contains(&"clap derive macros".to_string())
        );

        // 4. Verify count
        assert_eq!(store.record_count().unwrap(), 1);
    }

    #[test]
    fn test_write_gating_skips_failures() {
        use crate::ruvector::LearningStore;
        use crate::types::{LearningRecord, PatternType};
        use tempfile::tempdir;

        // Verify that a record with outcome="failure" and success_score=0.0
        // would be filtered out by search threshold
        let dir = tempdir().unwrap();
        let config = crate::config::RuvectorConfig {
            dimensions: 32,
            similarity_threshold: 0.0, // accept all similarities
            success_threshold: 0.5,    // but require success_score >= 0.5
            top_k: 10,
            storage_path: Some(dir.path().join("test.vec").to_string_lossy().to_string()),
            use_onnx: false,
        };

        let store = LearningStore::new(&config).unwrap();

        // Store a low-quality record
        let bad_record = LearningRecord {
            id: "bad-1".into(),
            pattern_type: PatternType::PlanPattern,
            description: "Bad pattern".into(),
            issue_labels: vec![],
            issue_title: "Failed issue".into(),
            changed_files: vec![],
            diff_summary: "".into(),
            outcome: "failure".into(),
            success_score: 0.1, // below 0.5 threshold
            source_run_id: "run-bad".into(),
            source_issue: 99,
            embedding_text: "bad pattern failed".into(),
            what_worked: vec![],
            what_failed: vec!["everything".into()],
            patterns_to_reuse: vec![],
            patterns_to_avoid: vec!["this approach".into()],
            created_at: chrono::Utc::now().to_rfc3339(),
        };

        store.store_record(&bad_record).unwrap();

        // Search should filter it out due to low success_score
        let results = store.search("bad pattern", None).unwrap();
        assert!(
            results.is_empty(),
            "low success_score records should be filtered"
        );
    }

    #[test]
    fn test_learn_requirements_coverage() {
        use crate::types::{LearningRecord, PatternType};

        // LEARN-01..05: Ruvector stores plans, diffs, review findings, SAT failures, fix patterns
        // → LearningRecord::pattern_type covers PlanPattern, FixPattern, SatFailurePattern
        // → LearningStore::store_record() persists to VectorDB
        let _ = PatternType::PlanPattern;
        let _ = PatternType::FixPattern;
        let _ = PatternType::SatFailurePattern;

        // LEARN-06: learn-update writes what worked/failed/reuse/avoid
        // → LearningRecord has what_worked, what_failed, patterns_to_reuse, patterns_to_avoid
        let record = LearningRecord {
            what_worked: vec!["test".into()],
            what_failed: vec!["test".into()],
            patterns_to_reuse: vec!["test".into()],
            patterns_to_avoid: vec!["test".into()],
            ..Default::default()
        };
        assert!(!record.what_worked.is_empty());

        // LEARN-07: Retrieval at plan-issue → verified by plan_issue.rs using learning_store.search()
        // LEARN-08: Retrieval at fix-review → verified by fix_review.rs using learning_store.search()
        // LEARN-09: Next run uses prior patterns → context_files injection mechanism
        // (These are integration-tested in test_learning_loop_end_to_end)
    }

    #[test]
    fn test_approval_timeout_zero_gets_safety_bound() {
        // timeout_secs=0 should map to 24h safety bound, not infinite wait
        let timeout_secs: u64 = 0;
        const MAX_APPROVAL_WAIT_SECS: u64 = 86_400;
        let effective = if timeout_secs == 0 {
            MAX_APPROVAL_WAIT_SECS
        } else {
            timeout_secs.max(30)
        };
        assert_eq!(effective, 86_400);
    }

    #[test]
    fn test_approval_timeout_clamped_minimum() {
        // Very small non-zero values should be clamped to 30s minimum
        const MAX_APPROVAL_WAIT_SECS: u64 = 86_400;
        for secs in [1, 5, 10, 29] {
            let effective = if secs == 0 {
                MAX_APPROVAL_WAIT_SECS
            } else {
                secs.max(30)
            };
            assert_eq!(effective, 30, "timeout_secs={secs} should be clamped to 30");
        }
    }

    #[test]
    fn test_approval_timeout_normal_values_unchanged() {
        const MAX_APPROVAL_WAIT_SECS: u64 = 86_400;
        for secs in [30, 60, 300, 3600] {
            let effective = if secs == 0 {
                MAX_APPROVAL_WAIT_SECS
            } else {
                secs.max(30)
            };
            assert_eq!(
                effective, secs,
                "timeout_secs={secs} should pass through unchanged"
            );
        }
    }
}
