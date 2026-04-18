//! Fix-review workflow — reads review comments, runs agent to fix issues.
//!
//! Queries LearningStore for relevant fix patterns before building the agent prompt (D-08, D-10).
//! Retrieved patterns are written to a temp file and passed via context_files (D-09).

use crate::types::{Artifact, ArtifactKind};
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Reads review comments artifact and runs agent to address feedback.
pub struct FixReview;

impl FixReview {
    /// Run git commands in the workspace directory.
    async fn run_git(workspace: &std::path::Path, args: &[&str]) -> Result<String, WorkflowError> {
        let output = tokio::process::Command::new("git")
            .args(args)
            .current_dir(workspace)
            .output()
            .await
            .map_err(|e| WorkflowError::AgentFailed(format!("git command failed: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(WorkflowError::AgentFailed(format!(
                "git {} failed: {}",
                args.join(" "),
                stderr
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Query LearningStore for relevant fix patterns and write to temp file.
    /// Returns context_files vec (empty if no patterns or store unavailable).
    async fn retrieve_fix_patterns(
        ctx: &WorkflowContext,
        review_comments: &str,
    ) -> Vec<std::path::PathBuf> {
        let Some(ref learning_store) = ctx.learning_store else {
            return vec![];
        };

        // Query with first 500 chars of review comments + issue number
        let truncated = &review_comments[..crate::safe_char_boundary(review_comments, 500)];
        let query_text = format!("{} {}", ctx.issue_number, truncated);

        let records = match learning_store.search(&query_text, Some("fix_pattern")) {
            Ok(records) if !records.is_empty() => records,
            Ok(_) => return vec![],
            Err(e) => {
                tracing::warn!(error = %e, "learning store search failed for fix patterns");
                return vec![];
            }
        };

        // Build patterns markdown content
        let mut content = String::from("# Relevant Fix Patterns from Past Runs\n\n");
        for (record, similarity) in &records {
            content.push_str(&format!(
                "## Pattern from Issue #{} (similarity: {:.2})\n\n\
                **Type:** {}\n\
                **What worked:** {}\n\
                **Patterns to reuse:** {}\n\
                **Changed files:** {}\n\n",
                record.source_issue,
                similarity,
                record.pattern_type,
                record.what_worked.join(", "),
                record.patterns_to_reuse.join(", "),
                record.changed_files.join(", "),
            ));
        }

        // Write to temp file in run directory
        let patterns_path =
            super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id).join("learned_fix_patterns.md");

        if let Err(e) = tokio::fs::write(&patterns_path, &content).await {
            tracing::warn!(error = %e, "failed to write fix patterns context file");
            return vec![];
        }

        tracing::info!(
            count = records.len(),
            "injected fix patterns from learning store"
        );

        vec![patterns_path]
    }
}

#[async_trait]
impl Workflow for FixReview {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::FixReview
    }

    fn name(&self) -> &'static str {
        "fix-review"
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "fix-review: addressing review feedback"
        );

        // 1. Read review comments artifact
        let review_path = super::paths::review_comments(&ctx.workspace_dir, &ctx.run_id);
        let review_comments = tokio::fs::read_to_string(&review_path)
            .await
            .map_err(|e| WorkflowError::AgentFailed(format!("review comments not found: {e}")))?;

        // 2. Retrieve relevant fix patterns from learning store
        let context_files = Self::retrieve_fix_patterns(ctx, &review_comments).await;

        // 3. Build fix prompt
        let prompt = format!(
            "The following code review identified issues that need to be fixed:\n\n\
            {}\n\n\
            Fix all identified issues in the codebase. Ensure:\n\
            1. All review comments are addressed\n\
            2. If the review flagged a WRONG TEST ASSERTION, fix the test — not the implementation\n\
            3. Run the project's test command and confirm ALL tests pass\n\
            4. New tests are added for any new code paths\n\
            5. No regressions are introduced\n\n\
            You MUST run tests after fixing and confirm they all pass before finishing.\n\
            Provide a summary of all changes made.",
            review_comments
        );

        // 4. Run fix agent with context files (learned fix patterns if available)
        let settings = ctx.config.agent.as_ref().cloned().unwrap_or_default();
        let runner = AgentRunner::new(AgentConfig::from_settings_with_workflow(
            &settings,
            ctx.workspace_dir.clone(),
            &WorkflowKind::FixReview,
            &ctx.config.pipeline.workflow_agent_args,
        ));
        let start = std::time::Instant::now();
        let result = runner.run(&prompt, &context_files).await?;
        let duration = start.elapsed().as_millis() as u64;

        if !result.success {
            return Err(WorkflowError::AgentFailed(format!(
                "fix agent failed ({}): {}",
                result.stop_reason.as_deref().unwrap_or("unknown"),
                result.stderr
            )));
        }

        // 5. Stage, check, commit, and push fixes
        Self::run_git(&ctx.workspace_dir, &["add", "-A"]).await?;

        // Unstage excluded files from config
        for pattern in &ctx.config.pipeline.git_exclude {
            tracing::debug!(pattern = %pattern, "fix-review: unstaging excluded file");
            Self::run_git(&ctx.workspace_dir, &["reset", "HEAD", "--", pattern])
                .await
                .ok();
        }

        // Check if any files are actually staged before committing.
        // If the agent produced no changes, the review issues are already resolved
        // (or the review was misclassified as needing fixes). Route straight to merge
        // instead of failing the run.
        let staged =
            Self::run_git(&ctx.workspace_dir, &["diff", "--cached", "--name-only"]).await?;
        if staged.trim().is_empty() {
            tracing::warn!(
                run_id = %ctx.run_id,
                "fix-review: agent produced no file changes — treating as already-resolved, routing to merge"
            );
            if let Some(ref sona) = ctx.sona_engine
                && let Ok(mut engine) = sona.lock()
            {
                engine.record_phase("fix_review", true, duration);
            }
            return Ok(WorkflowOutput::new(
                "No fixes needed — review issues already resolved".to_string(),
            )
            .with_next(WorkflowKind::MergePr));
        }
        tracing::info!(
            files = staged.lines().count(),
            "fix-review: staged files for commit"
        );

        let mut commit_args = vec!["commit", "-m", "fix: address review feedback"];
        if ctx.config.pipeline.commit_no_verify {
            commit_args.push("--no-verify");
            tracing::debug!("fix-review: using --no-verify (commit_no_verify=true)");
        }
        Self::run_git(&ctx.workspace_dir, &commit_args).await?;
        Self::run_git(&ctx.workspace_dir, &["push"]).await?;

        // 6. Save diff artifact
        let artifact_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::create_dir_all(&artifact_dir).await?;
        let diff = Self::run_git(&ctx.workspace_dir, &["diff", "HEAD~1"]).await?;
        let diff_path = super::paths::fix_diff(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::write(&diff_path, &diff).await?;

        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::Diff,
            diff_path.to_string_lossy().to_string(),
            None,
        );

        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "fix-review: fixes pushed, routing to re-review"
        );

        // Record phase in SONA trajectory
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            engine.record_phase("fix_review", result.success, duration);
        }

        Ok(WorkflowOutput::new("Review fixes applied".to_string())
            .with_artifact(artifact)
            .with_next(WorkflowKind::ReviewPr))
    }
}
