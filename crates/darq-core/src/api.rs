//! High-level API for CLI and future handler integration.
//!
//! Api wires together RunManager, config, and streaming into a single entry point.

use crate::config::{self, Config, load_or_default};
use crate::error::PipelineError;
use crate::run_manager::RunManager;
use crate::streaming::EventBroadcaster;
use crate::types::{ArtifactKind, Run};

/// Top-level API that owns all state.
pub struct Api {
    run_manager: RunManager,
}

impl Api {
    /// Initialize the API from config. Opens database, creates broadcaster.
    pub fn from_config(config: &Config) -> Result<Self, PipelineError> {
        let db = crate::db::Db::open(&config.database.path)?;
        let broadcaster = EventBroadcaster::new(1024);
        let run_manager = RunManager::new(db, broadcaster);
        Ok(Self { run_manager })
    }

    /// Initialize with in-memory database (for testing).
    pub fn in_memory() -> Result<Self, PipelineError> {
        let db = crate::db::Db::open_in_memory()?;
        let broadcaster = EventBroadcaster::new(1024);
        let run_manager = RunManager::new(db, broadcaster);
        Ok(Self { run_manager })
    }

    /// Create a new run.
    pub async fn create_run(
        &self,
        issue_number: Option<u64>,
        issue_title: Option<String>,
        milestone: Option<String>,
        repo: Option<String>,
    ) -> Result<Run, PipelineError> {
        Ok(self
            .run_manager
            .create_run(issue_number, issue_title, milestone, repo)
            .await?)
    }

    /// List runs with filters.
    pub async fn list_runs(
        &self,
        status: Option<&str>,
        milestone: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<Run>, PipelineError> {
        Ok(self.run_manager.list_runs(status, milestone, limit).await?)
    }

    /// Get a single run with full state.
    pub async fn get_run(&self, id: &str) -> Result<Option<Run>, PipelineError> {
        Ok(self.run_manager.get_run(id).await?)
    }

    /// Start a pending run.
    pub async fn start_run(&self, id: &str) -> Result<Run, PipelineError> {
        Ok(self.run_manager.start_run(id).await?)
    }

    /// Request approval for a running run.
    pub async fn request_approval(&self, id: &str) -> Result<Run, PipelineError> {
        Ok(self.run_manager.request_approval(id).await?)
    }

    /// Approve a run awaiting approval.
    pub async fn approve_run(
        &self,
        id: &str,
        approved_by: Option<String>,
        notes: Option<String>,
    ) -> Result<Run, PipelineError> {
        Ok(self.run_manager.approve_run(id, approved_by, notes).await?)
    }

    /// Cancel a run.
    pub async fn cancel_run(&self, id: &str, reason: Option<String>) -> Result<Run, PipelineError> {
        Ok(self.run_manager.cancel_run(id, reason).await?)
    }

    /// Complete a run.
    pub async fn complete_run(&self, id: &str) -> Result<Run, PipelineError> {
        Ok(self.run_manager.complete_run(id).await?)
    }

    /// Fail a run with error message.
    pub async fn fail_run(&self, id: &str, message: String) -> Result<Run, PipelineError> {
        Ok(self.run_manager.fail_run(id, message).await?)
    }

    /// Get a clone of the database handle for sharing with other components.
    pub fn db(&self) -> crate::db::Db {
        self.run_manager.db()
    }

    /// Get the event broadcaster for subscribing to events.
    pub fn broadcaster(&self) -> &EventBroadcaster {
        self.run_manager.broadcaster()
    }

    /// Add an artifact to a run.
    pub async fn add_artifact(
        &self,
        run_id: &str,
        kind: ArtifactKind,
        path: String,
        url: Option<String>,
    ) -> Result<(), PipelineError> {
        self.run_manager
            .add_artifact(run_id, kind, path, url)
            .await?;
        Ok(())
    }

    /// Run SAT on a completed run. Creates a new SAT run with parent_run_id.
    /// Returns the SAT run and its result.
    pub async fn run_sat(
        &self,
        parent_run_id: &str,
        workspace_dir: std::path::PathBuf,
    ) -> Result<(Run, crate::types::SatRunResult), PipelineError> {
        // 1. Verify parent run exists and is completed
        let parent_run = self
            .run_manager
            .get_run(parent_run_id)
            .await?
            .ok_or_else(|| {
                PipelineError::Run(crate::error::RunError::NotFound {
                    run_id: parent_run_id.into(),
                })
            })?;

        if parent_run.status != crate::types::RunStatus::Completed {
            return Err(PipelineError::Run(crate::error::RunError::AlreadyInState {
                run_id: parent_run_id.into(),
                state: format!("SAT requires completed run, got {}", parent_run.status),
            }));
        }

        // 2. Create SAT run
        let sat_run = self
            .run_manager
            .create_run(
                parent_run.issue_number,
                Some(format!(
                    "SAT for run {}",
                    &parent_run_id[..8.min(parent_run_id.len())]
                )),
                parent_run.milestone.clone(),
                parent_run.repo.clone(),
            )
            .await?;

        // 3. Start the SAT run
        let _started = self.run_manager.start_run(&sat_run.id).await?;

        // 4. Load config and execute SAT
        let sat_config = config::load_sat_config(&workspace_dir).map_err(|e| {
            PipelineError::Config(crate::error::ConfigError::ReadFailed {
                path: workspace_dir.join(".darq/sat.yaml").display().to_string(),
                reason: e,
            })
        })?;
        let test_command = {
            let default_config = Config::default();
            default_config.pipeline.test_command
        };
        let base_branch = load_or_default().pipeline.base_branch;
        let code_diff = capture_git_diff(&workspace_dir, sat_config.diff_max_chars, &base_branch);
        let agent_settings = load_or_default().agent;
        let sat_ctx = crate::sat::SatContext {
            workspace_dir: workspace_dir.clone(),
            project_dir: std::env::current_dir().unwrap_or_else(|_| workspace_dir.clone()),
            parent_run_id: parent_run_id.to_string(),
            config: sat_config,
            test_command,
            code_diff,
            agent_settings,
        };

        let sat_output = crate::sat::execute_sat(&sat_ctx).await.map_err(|e| {
            PipelineError::Run(crate::error::RunError::SatExecutionFailed {
                reason: e.to_string(),
            })
        })?;

        // 5. Store result artifact
        let result_path = workspace_dir
            .join("runs")
            .join(&sat_run.id)
            .join("sat_result.json");
        if let Some(parent) = result_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let result_json = serde_json::to_string_pretty(&sat_output.result)?;
        tokio::fs::write(&result_path, &result_json).await?;

        self.run_manager
            .add_artifact(
                &sat_run.id,
                ArtifactKind::TestResults,
                result_path.to_string_lossy().to_string(),
                None,
            )
            .await?;

        // 6. Complete or fail the SAT run
        if sat_output.result.verdict == crate::types::SatVerdict::Fail {
            self.run_manager
                .fail_run(
                    &sat_run.id,
                    format!("SAT verdict: {}", sat_output.result.verdict),
                )
                .await?;
        } else {
            self.run_manager.complete_run(&sat_run.id).await?;
        }

        Ok((sat_run, sat_output.result))
    }
}

/// Capture git diff of the workspace for SAT context.
/// Tries merge-base for full branch diff, falls back to HEAD diff.
fn capture_git_diff(
    workspace_dir: &std::path::Path,
    max_chars: usize,
    base_branch: &str,
) -> Option<String> {
    // Try merge-base for full PR diff
    let merge_base = std::process::Command::new("git")
        .args(["merge-base", &format!("origin/{base_branch}"), "HEAD"])
        .current_dir(workspace_dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let diff_args: Vec<String> = match &merge_base {
        Some(base) => vec!["diff".into(), base.clone(), "HEAD".into()],
        None => vec!["diff".into(), "HEAD".into()],
    };

    let output = std::process::Command::new("git")
        .args(&diff_args)
        .current_dir(workspace_dir)
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let diff = String::from_utf8_lossy(&output.stdout).to_string();
            if diff.is_empty() {
                None
            } else if diff.len() > max_chars {
                Some(format!(
                    "{}...[truncated]",
                    &diff[..crate::safe_char_boundary(&diff, max_chars)]
                ))
            } else {
                Some(diff)
            }
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(error = %stderr, "git diff failed, proceeding without diff");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "git diff command failed, proceeding without diff");
            None
        }
    }
}
