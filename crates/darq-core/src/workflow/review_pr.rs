//! Review-pr workflow — reads PR diff, spawns agent for review.

use crate::db::ArtifactRepository;
use crate::types::{Artifact, ArtifactKind};
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};
use crate::workflow::github_service::GitHubClient;
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Fetches PR diff and uses agent to review code quality, bugs, and test coverage.
pub struct ReviewPr;

impl ReviewPr {
    /// Determine if the review found issues based on agent output.
    ///
    /// Looks for exact approval signals (case-insensitive) as standalone lines.
    /// Only exact tokens count — "approved with reservations" is NOT an approval.
    fn review_found_issues(output: &str) -> bool {
        !output.lines().any(Self::line_is_approval)
    }

    /// Check if a single line is an unambiguous approval signal.
    ///
    /// Strips surrounding whitespace and common markdown emphasis chars
    /// (`*`, `_`, `` ` ``, `#`) so `**APPROVED**`, `_approved_`, `` `APPROVED` ``,
    /// and `## APPROVED` all match.
    fn line_is_approval(line: &str) -> bool {
        let trimmed = line
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '_' | '`' | '#'))
            .to_lowercase();
        // Exact matches only — no prefix matching
        trimmed == "approved"
            || trimmed == "lgtm"
            || trimmed == "verdict: approved"
            || trimmed == "verdict: approve"
            || trimmed == "decision: approved"
            || trimmed == "result: approved"
    }
}

#[async_trait]
impl Workflow for ReviewPr {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::ReviewPr
    }

    fn name(&self) -> &'static str {
        "review-pr"
    }

    async fn check_preconditions(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        // Verify PrUrl artifact exists or branch can be found
        let artifact_repo = ArtifactRepository::new(&ctx.db);
        let artifacts = artifact_repo
            .list_by_run(&ctx.run_id)
            .map_err(|e| WorkflowError::AgentFailed(format!("failed to load artifacts: {e}")))?;
        let has_pr_url = artifacts.iter().any(|a| a.kind == ArtifactKind::PrUrl);
        if !has_pr_url {
            let branch_name = super::issue_branch_name(ctx.issue_number);
            let gh = GitHubClient::new(ctx.repo.clone());
            let pr = gh.find_pr_by_branch(&branch_name).await.ok().flatten();
            if pr.is_none() {
                return Err(WorkflowError::ContractViolation {
                    workflow: "review-pr".into(),
                    kind: super::ContractKind::MissingArtifact,
                    expected: "PrUrl artifact or open PR for branch darq/issue-*".into(),
                    found: "no PrUrl artifact and no PR found".into(),
                    suggested_fix: "Ensure implement_issue completed. Re-run: darq run issue <N>"
                        .into(),
                });
            }
        }
        Ok(())
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "review-pr: fetching PR diff"
        );

        // 1. Find the PR number from artifacts, or fall back to branch lookup
        let pr_number = {
            let artifact_repo = ArtifactRepository::new(&ctx.db);
            let artifacts = artifact_repo.list_by_run(&ctx.run_id).map_err(|e| {
                WorkflowError::AgentFailed(format!("failed to load artifacts: {}", e))
            })?;

            if let Some(artifact) = artifacts.iter().find(|a| a.kind == ArtifactKind::PrUrl) {
                let pr_url = artifact.url.as_ref().ok_or_else(|| {
                    WorkflowError::AgentFailed("PrUrl artifact has no URL field".into())
                })?;
                super::extract_pr_number(pr_url)?
            } else {
                // Fall back: look up PR by branch name pattern
                let branch_name = super::issue_branch_name(ctx.issue_number);
                let gh = GitHubClient::new(ctx.repo.clone());
                gh.find_pr_by_branch(&branch_name)
                    .await
                    .map_err(|e| {
                        WorkflowError::AgentFailed(format!("failed to find PR by branch: {}", e))
                    })?
                    .ok_or_else(|| {
                        WorkflowError::AgentFailed(format!(
                            "No PrUrl artifact and no open PR found for branch {}. \
                            Ensure implement_issue completed successfully before review.",
                            branch_name
                        ))
                    })?
            }
        };

        // 2. Fetch PR diff from GitHub
        let gh = GitHubClient::new(ctx.repo.clone());
        let raw_diff = gh.get_pr_diff(pr_number).await?;

        // Truncate large diffs to avoid overwhelming the review agent
        let max_diff_chars = 8000;
        let diff = if raw_diff.len() > max_diff_chars {
            let boundary = crate::safe_char_boundary(&raw_diff, max_diff_chars);
            format!(
                "{}...\n[truncated — {} total chars]",
                &raw_diff[..boundary],
                raw_diff.len()
            )
        } else {
            raw_diff
        };

        // 3. Build review prompt
        let prompt = format!(
            "Review the following code changes for:\n\
            1. Correctness — does the implementation match what was requested?\n\
            2. Test assertions — do tests verify the ACTUAL requirements, not assumptions?\n\
            3. Test coverage — are edge cases tested?\n\
            4. Code quality and readability\n\
            5. Security concerns\n\
            6. Performance implications\n\n\
            PR #{} diff:\n```\n{}\n```\n\n\
            CRITICAL: Check that test assertions match the intended behavior.\n\
            If a test expects X but the requirement says Y, flag the TEST as wrong.\n\n\
            Provide specific, actionable feedback.\n\
            If the changes look good overall, end with: APPROVED\n\
            If there are issues to fix, list them clearly and state what needs to change.",
            pr_number, diff
        );

        // 4. Run review agent
        let settings = ctx.config.agent.as_ref().cloned().unwrap_or_default();
        let runner = AgentRunner::new(AgentConfig::from_settings_with_workflow(
            &settings,
            ctx.workspace_dir.clone(),
            &WorkflowKind::ReviewPr,
            &ctx.config.pipeline.workflow_agent_args,
        ));
        let start = std::time::Instant::now();
        let result = runner.run_simple(&prompt).await?;
        let duration = start.elapsed().as_millis() as u64;

        if !result.success {
            return Err(WorkflowError::AgentFailed(format!(
                "review agent failed ({}): {}",
                result.stop_reason.as_deref().unwrap_or("unknown"),
                result.stderr
            )));
        }

        // Check for empty/unparseable output before routing
        if result.output.trim().is_empty() {
            return Err(WorkflowError::AgentFailed(
                "review agent returned empty output — cannot determine approval status".into(),
            ));
        }

        // 5. Save review comments as artifact
        let artifact_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::create_dir_all(&artifact_dir).await?;
        let review_path = super::paths::review_comments(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::write(&review_path, &result.output).await?;

        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::ReviewComments,
            review_path.to_string_lossy().to_string(),
            None,
        );

        // 6. Determine next workflow based on review outcome
        let approved = !Self::review_found_issues(&result.output);
        let next = if approved {
            tracing::info!(
                run_id = %ctx.run_id,
                "review-pr: approved, routing to merge"
            );
            WorkflowKind::MergePr
        } else {
            tracing::info!(
                run_id = %ctx.run_id,
                "review-pr: issues found, routing to fix-review"
            );
            WorkflowKind::FixReview
        };

        // Record phase in SONA trajectory
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            engine.record_phase("review_pr", approved, duration);
        }

        Ok(
            WorkflowOutput::new(format!("Review completed for PR #{}", pr_number))
                .with_artifact(artifact)
                .with_next(next),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exact_approval_signals() {
        // Exact matches should be recognized
        assert!(!ReviewPr::review_found_issues("APPROVED"));
        assert!(!ReviewPr::review_found_issues("approved"));
        assert!(!ReviewPr::review_found_issues("  Approved  "));
        assert!(!ReviewPr::review_found_issues("LGTM"));
        assert!(!ReviewPr::review_found_issues("lgtm"));
        assert!(!ReviewPr::review_found_issues("verdict: approved"));
        assert!(!ReviewPr::review_found_issues("Verdict: Approved"));
        assert!(!ReviewPr::review_found_issues("decision: approved"));
        assert!(!ReviewPr::review_found_issues("result: approved"));
    }

    #[test]
    fn test_partial_approval_not_matched() {
        // Partial approval phrases should NOT match (C-1 fix)
        assert!(ReviewPr::review_found_issues("Approved with reservations"));
        assert!(ReviewPr::review_found_issues(
            "Approved, but please fix linting"
        ));
        assert!(ReviewPr::review_found_issues("Approved conditionally"));
        assert!(ReviewPr::review_found_issues("Not approved"));
    }

    #[test]
    fn test_multiline_review_with_approval() {
        // Approval on one line among other content
        let output = "Some feedback here\nMinor issues noted\nAPPROVED\n";
        assert!(!ReviewPr::review_found_issues(output));

        // No approval signal in verbose review
        let output = "Multiple issues found:\n1. Missing tests\n2. Bad naming\n";
        assert!(ReviewPr::review_found_issues(output));
    }

    #[test]
    fn test_line_is_approval() {
        assert!(ReviewPr::line_is_approval("approved"));
        assert!(ReviewPr::line_is_approval("  LGTM  "));
        assert!(ReviewPr::line_is_approval("verdict: approved"));
        assert!(!ReviewPr::line_is_approval("approved with caveats"));
        assert!(!ReviewPr::line_is_approval("not lgtm"));
        assert!(!ReviewPr::line_is_approval(""));
    }

    #[test]
    fn test_markdown_emphasis_is_approval() {
        // Agents frequently wrap verdicts in markdown emphasis
        assert!(ReviewPr::line_is_approval("**APPROVED**"));
        assert!(ReviewPr::line_is_approval("*approved*"));
        assert!(ReviewPr::line_is_approval("_LGTM_"));
        assert!(ReviewPr::line_is_approval("`APPROVED`"));
        assert!(ReviewPr::line_is_approval("## APPROVED"));
        assert!(ReviewPr::line_is_approval("**Verdict: Approved**"));
        assert!(!ReviewPr::review_found_issues(
            "Some review text\n\n**APPROVED**\n"
        ));
    }
}
