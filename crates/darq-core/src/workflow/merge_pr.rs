//! Merge-pr workflow — merges approved PR via GitHub API.

use crate::db::ArtifactRepository;
use crate::types::{Artifact, ArtifactKind};
use crate::workflow::github_service::GitHubClient;
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Merges an approved pull request using squash merge via GitHub API.
pub struct MergePr;

#[async_trait]
impl Workflow for MergePr {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::MergePr
    }

    fn name(&self) -> &'static str {
        "merge-pr"
    }

    async fn check_preconditions(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        let artifact_repo = crate::db::ArtifactRepository::new(&ctx.db);
        let artifacts = artifact_repo
            .list_by_run(&ctx.run_id)
            .map_err(|e| WorkflowError::AgentFailed(format!("failed to load artifacts: {e}")))?;
        if !artifacts
            .iter()
            .any(|a| a.kind == crate::types::ArtifactKind::PrUrl)
        {
            return Err(WorkflowError::ContractViolation {
                workflow: "merge-pr".into(),
                kind: super::ContractKind::MissingArtifact,
                expected: "PrUrl artifact from implement_issue".into(),
                found: "no PrUrl artifact in run".into(),
                suggested_fix: "Ensure implement_issue and review completed first".into(),
            });
        }
        Ok(())
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "merge-pr: merging PR"
        );

        let pr_number = {
            let artifact_repo = ArtifactRepository::new(&ctx.db);
            let artifacts = artifact_repo.list_by_run(&ctx.run_id).map_err(|e| {
                WorkflowError::AgentFailed(format!("failed to load artifacts: {}", e))
            })?;
            let artifact = artifacts
                .iter()
                .find(|a| a.kind == ArtifactKind::PrUrl)
                .ok_or_else(|| {
                    WorkflowError::AgentFailed(
                        "No PrUrl artifact found in run context. Cannot determine PR number. \
                Ensure implement_issue completed successfully before merge."
                            .to_string(),
                    )
                })?;

            let pr_url = artifact.url.as_ref().ok_or_else(|| {
                WorkflowError::AgentFailed("PrUrl artifact has no URL field".into())
            })?;

            super::extract_pr_number(pr_url)?
        };

        // 2. Merge the PR
        let start = std::time::Instant::now();
        let gh = GitHubClient::new(ctx.repo.clone());
        gh.merge_pr(pr_number).await?;
        let duration = start.elapsed().as_millis() as u64;

        // 3. Save merge result artifact
        let artifact_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::create_dir_all(&artifact_dir).await?;
        let merge_path = super::paths::merge_result(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::write(&merge_path, format!("PR #{} merged via squash", pr_number)).await?;

        let pr_url = format!("https://github.com/{}/pull/{}", ctx.repo, pr_number);
        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::Dialogue,
            merge_path.to_string_lossy().to_string(),
            Some(pr_url),
        );

        tracing::info!(
            run_id = %ctx.run_id,
            pr = pr_number,
            "merge-pr: PR merged successfully"
        );

        // Record phase in SONA trajectory
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            engine.record_phase("merge_pr", true, duration);
        }

        // Chain to SatVerify → LearnUpdate
        Ok(WorkflowOutput::new(format!("PR #{} merged", pr_number))
            .with_artifact(artifact)
            .with_next(WorkflowKind::SatVerify))
    }
}
