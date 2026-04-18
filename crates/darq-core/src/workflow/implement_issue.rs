//! Implement-issue workflow — spawns agent to write code + tests, creates branch + PR.

use crate::types::{Artifact, ArtifactKind};
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};
use crate::workflow::github_service::GitHubClient;
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Clones/fetches workspace, runs agent to write code and tests, pushes branch, creates PR.
pub struct ImplementIssue;

impl ImplementIssue {
    /// Build the initial implement prompt from issue context and optional plan.
    async fn build_prompt(
        ctx: &WorkflowContext,
        plan_content: Option<&str>,
        issue_title: &str,
        issue_body: &str,
    ) -> String {
        let plan_section = plan_content
            .map(|p| format!("\n\nImplementation Plan:\n{}", p))
            .unwrap_or_default();

        format!(
            "Implement the changes described below for the workspace at {}.\n\n\
            ## Issue #{}: {}\n\n{}\n\n\
            ## Instructions\n\
            - Write code that compiles and ALL tests pass (both existing and new)\n\
            - Include unit tests for new functionality\n\
            - Follow existing project conventions\n\
            - Do NOT look up the issue on GitHub — all requirements are above\n\
            - Run the project's test command and confirm ALL tests pass before finishing\n\
            - If your tests fail, re-read the requirements above carefully:\n\
              - If a test assertion contradicts the requirements, fix the TEST ASSERTION\n\
              - If the implementation contradicts the requirements, fix the IMPLEMENTATION\n\
              - The requirements above are the source of truth, not your test assumptions{}\n\n\
            After implementation, provide a summary of all files changed.",
            ctx.workspace_dir.display(),
            ctx.issue_number,
            issue_title,
            issue_body,
            plan_section
        )
    }

    /// Build a retry prompt that includes the original context plus the previous failure output.
    async fn build_retry_prompt(
        ctx: &WorkflowContext,
        plan_content: Option<&str>,
        error_output: &str,
        agent_stderr: Option<&str>,
        is_timeout: bool,
    ) -> String {
        let plan_section = plan_content
            .map(|p| format!("\n\nImplementation Plan:\n{}", p))
            .unwrap_or_default();

        let agent_output_section = agent_stderr
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("\n\nAgent output from previous attempt:\n```\n{}\n```", s))
            .unwrap_or_default();

        if is_timeout {
            format!(
                "Implement the changes described in issue #{} for workspace at {}.\n\
                - Write code that compiles and passes tests\n\
                - Include unit tests for new functionality\n\
                - Follow existing project conventions{}\n\n\
                IMPORTANT: Your previous attempt timed out. You may have been making progress.\n\
                Continue implementation from where you left off. Check what files exist\n\
                and what still needs to be done.\n\n\
                Timeout after: {}\n{}\n\n\
                - Continue from existing work — do NOT start over\n\
                - Focus on completing the remaining tasks\n\
                - After implementation, provide a summary of all files changed.",
                ctx.issue_number,
                ctx.workspace_dir.display(),
                plan_section,
                error_output,
                agent_output_section
            )
        } else {
            format!(
                "Implement the changes described in issue #{} for workspace at {}.\n\
                - Write code that compiles and passes tests\n\
                - Include unit tests for new functionality\n\
                - Follow existing project conventions{}\n\n\
                IMPORTANT: Your previous attempt failed. Errors below:\n\n\
                ```\n{}\n```\n{}\n\n\
                Before fixing, CLASSIFY each error:\n\
                - COMPILE ERROR → fix the code\n\
                - LINT ERROR → fix the code style\n\
                - TEST FAILURE → re-read the requirements above, then decide:\n\
                  - If the test assertion is WRONG (contradicts requirements), fix the TEST\n\
                  - If the implementation is wrong, fix the IMPLEMENTATION\n\
                  - The requirements above are the source of truth\n\n\
                - Fix ALL errors listed above\n\
                - Do NOT remove functionality to fix errors\n\
                - Do NOT add new features — only fix the errors\n\
                - Run tests and confirm ALL pass before finishing\n\
                - After fixing, provide a summary of files changed.",
                ctx.issue_number,
                ctx.workspace_dir.display(),
                plan_section,
                error_output,
                agent_output_section
            )
        }
    }

    // Git operations delegated to super::environment::run_git

    async fn prepare_worktree(
        ctx: &WorkflowContext,
        base_branch: &str,
    ) -> Result<std::path::PathBuf, WorkflowError> {
        // If workspace already has a cloned repo (from plan_issue), use it directly
        if ctx.workspace_dir.join(".git").exists() {
            if let Err(e) =
                super::environment::run_git(&ctx.workspace_dir, &["fetch", "origin"]).await
            {
                tracing::warn!(error = %e, "prepare_worktree: fetch failed, proceeding with local state");
            }
            if let Err(e) = super::environment::run_git(
                &ctx.workspace_dir,
                &["reset", "--hard", &format!("origin/{}", base_branch)],
            )
            .await
            {
                tracing::warn!(error = %e, "prepare_worktree: reset to origin failed, proceeding with current state");
            }
            if let Err(e) = super::environment::run_git(&ctx.workspace_dir, &["clean", "-fd"]).await
            {
                tracing::warn!(error = %e, "prepare_worktree: clean failed (non-fatal)");
            }

            // Ensure we're on a branch (not detached HEAD) before creating new branch
            if let Err(e) =
                super::environment::run_git(&ctx.workspace_dir, &["checkout", base_branch]).await
            {
                tracing::warn!(error = %e, "prepare_worktree: checkout base branch failed");
            }

            let branch_name = super::issue_branch_name(ctx.issue_number);
            tracing::debug!("[implement-issue] creating branch: {}", branch_name);
            let remote_check = super::environment::run_git(
                &ctx.workspace_dir,
                &["ls-remote", "--heads", "origin", &branch_name],
            )
            .await
            .unwrap_or_default();
            if !remote_check.trim().is_empty() {
                tracing::debug!(
                    "[implement-issue] branch exists on remote, fetching and creating local tracking branch"
                );
                super::environment::run_git(&ctx.workspace_dir, &["fetch", "origin"]).await?;
                let remote_ref = format!("origin/{}", branch_name);
                super::environment::run_git(
                    &ctx.workspace_dir,
                    &["checkout", "-B", &branch_name, &remote_ref],
                )
                .await?;
            } else {
                tracing::debug!("[implement-issue] creating new branch");
                super::environment::run_git(&ctx.workspace_dir, &["checkout", "-B", &branch_name])
                    .await?;
            }
            tracing::debug!("[implement-issue] branch ready: {}", branch_name);
            tracing::info!(branch = %branch_name, "prepare_worktree: branch ready (reused workspace)");

            return Ok(ctx.workspace_dir.clone());
        }

        // Otherwise create a worktree from a bare clone
        let worktrees_base = ctx
            .config
            .pipeline
            .worktree_base
            .clone()
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .or_else(|| {
                        tracing::warn!("HOME not set, falling back to /tmp for worktree base");
                        Some(std::path::PathBuf::from("/tmp"))
                    })
                    .unwrap() // safe: or_else always returns Some
                    .join(".darq")
                    .join("worktrees")
            });
        let repo_slug = ctx.repo.to_string().replace('/', "-");
        let worktree_path = worktrees_base
            .join(&repo_slug)
            .join(format!("issue-{}", ctx.issue_number));
        let bare_path = worktrees_base.join(&repo_slug).join("bare.git");

        if worktree_path.join(".git").exists() {
            if super::environment::run_git(&worktree_path, &["rev-parse", "--git-dir"])
                .await
                .is_ok()
            {
                if let Err(e) =
                    super::environment::run_git(&worktree_path, &["fetch", "origin"]).await
                {
                    tracing::warn!(error = %e, "prepare_worktree: fetch failed in existing worktree");
                }
                if let Err(e) = super::environment::run_git(
                    &worktree_path,
                    &["checkout", &format!("origin/{}", base_branch)],
                )
                .await
                {
                    tracing::warn!(error = %e, "prepare_worktree: checkout origin base failed in worktree");
                }

                // Ensure we're on a branch (not detached HEAD) before creating new branch
                if let Err(e) =
                    super::environment::run_git(&worktree_path, &["checkout", base_branch]).await
                {
                    tracing::warn!(error = %e, "prepare_worktree: checkout base branch failed in worktree");
                }

                let branch_name = super::issue_branch_name(ctx.issue_number);
                tracing::debug!("[implement-issue] creating branch: {}", branch_name);
                let remote_check = super::environment::run_git(
                    &worktree_path,
                    &["ls-remote", "--heads", "origin", &branch_name],
                )
                .await
                .unwrap_or_default();
                if !remote_check.trim().is_empty() {
                    tracing::debug!(
                        "[implement-issue] branch exists on remote, fetching and creating local tracking branch"
                    );
                    super::environment::run_git(&worktree_path, &["fetch", "origin"]).await?;
                    let remote_ref = format!("origin/{}", branch_name);
                    super::environment::run_git(
                        &worktree_path,
                        &["checkout", "-B", &branch_name, &remote_ref],
                    )
                    .await?;
                } else {
                    tracing::debug!("[implement-issue] creating new branch");
                    super::environment::run_git(&worktree_path, &["checkout", "-B", &branch_name])
                        .await?;
                }
                tracing::debug!("[implement-issue] branch ready: {}", branch_name);
                tracing::info!(branch = %branch_name, "prepare_worktree: branch ready (existing worktree)");

                return Ok(worktree_path);
            }
            let _ = tokio::fs::remove_dir_all(&worktree_path).await;
        }

        let worktree_parent = worktree_path
            .parent()
            .ok_or_else(|| WorkflowError::Config("worktree path has no parent directory".into()))?;

        tokio::fs::create_dir_all(worktree_parent)
            .await
            .map_err(|e| {
                WorkflowError::AgentFailed(format!("failed to create worktree dir: {e}"))
            })?;

        if !bare_path.exists() {
            let repo_url = format!("https://github.com/{}.git", ctx.repo);
            super::environment::run_git(
                worktree_parent,
                &["clone", "--bare", &repo_url, "bare.git"],
            )
            .await?;
        }

        let worktree_str = worktree_path.to_string_lossy();
        let bare_parent = bare_path
            .parent()
            .ok_or_else(|| WorkflowError::Config("bare git path has no parent directory".into()))?;
        super::environment::run_git(
            bare_parent,
            &[
                "worktree",
                "add",
                &worktree_str,
                &format!("origin/{}", base_branch),
            ],
        )
        .await?;

        tracing::debug!(
            "✓ Worktree ready at ~/.darq/worktrees/{}/{}",
            repo_slug,
            format!("issue-{}", ctx.issue_number)
        );

        // Ensure we're on a branch (not detached HEAD) before creating new branch
        if let Err(e) =
            super::environment::run_git(&worktree_path, &["checkout", base_branch]).await
        {
            tracing::warn!(error = %e, "prepare_worktree: checkout base branch failed in fresh worktree");
        }

        let branch_name = super::issue_branch_name(ctx.issue_number);
        tracing::debug!("[implement-issue] creating branch: {}", branch_name);
        let remote_check = super::environment::run_git(
            &worktree_path,
            &["ls-remote", "--heads", "origin", &branch_name],
        )
        .await
        .unwrap_or_default();
        if !remote_check.trim().is_empty() {
            tracing::debug!(
                "[implement-issue] branch exists on remote, fetching and creating local tracking branch"
            );
            super::environment::run_git(&worktree_path, &["fetch", "origin"]).await?;
            let remote_ref = format!("origin/{}", branch_name);
            super::environment::run_git(
                &worktree_path,
                &["checkout", "-B", &branch_name, &remote_ref],
            )
            .await?;
        } else {
            tracing::debug!("[implement-issue] creating new branch");
            super::environment::run_git(&worktree_path, &["checkout", "-B", &branch_name]).await?;
        }
        tracing::debug!("[implement-issue] branch ready: {}", branch_name);
        tracing::info!(branch = %branch_name, "prepare_worktree: branch ready (fresh worktree)");

        Ok(worktree_path)
    }

    async fn detect_and_resolve_conflicts(
        workspace: &std::path::Path,
        base_branch: &str,
        branch_name: &str,
    ) -> Result<(), WorkflowError> {
        tracing::info!(
            base = %base_branch,
            branch = %branch_name,
            "implement-issue: checking for conflicts"
        );
        super::environment::run_git(workspace, &["fetch", "origin"]).await?;

        let origin_base = format!("origin/{}", base_branch);
        let merge_base =
            super::environment::run_git(workspace, &["merge-base", &origin_base, "HEAD"]).await?;
        let base_head =
            super::environment::run_git(workspace, &["rev-parse", &origin_base]).await?;

        if merge_base.trim() != base_head.trim() {
            tracing::warn!(
                base = %base_branch,
                merge_base = %merge_base.trim(),
                base_head = %base_head.trim(),
                "implement-issue: base branch moved forward, rebasing"
            );
            match super::environment::run_git(workspace, &["rebase", &origin_base]).await {
                Ok(_) => {
                    tracing::info!("implement-issue: rebase succeeded");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "implement-issue: rebase failed, aborting");
                    if let Err(abort_err) =
                        super::environment::run_git(workspace, &["rebase", "--abort"]).await
                    {
                        tracing::warn!(error = %abort_err, "implement-issue: rebase --abort failed, workspace may need manual cleanup");
                    }
                    return Err(WorkflowError::AgentFailed(format!(
                        "rebase onto origin/{base_branch} failed after commit: {e}"
                    )));
                }
            }
        } else {
            tracing::info!("implement-issue: no conflicts detected");
        }

        tracing::info!(branch = %branch_name, "implement-issue: pushing branch");
        super::environment::run_git(
            workspace,
            &["push", "--set-upstream", "--force", "origin", branch_name],
        )
        .await?;
        tracing::info!(branch = %branch_name, "implement-issue: push succeeded");
        Ok(())
    }
}

#[async_trait]
impl Workflow for ImplementIssue {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::ImplementIssue
    }

    async fn check_preconditions(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        if ctx.config.pipeline.base_branch.is_empty() {
            return Err(WorkflowError::ContractViolation {
                workflow: "implement-issue".into(),
                kind: super::ContractKind::MissingConfig,
                expected: "non-empty pipeline.base_branch".into(),
                found: "empty string".into(),
                suggested_fix: "Set pipeline.base_branch in .darq/config.yaml".into(),
            });
        }
        Ok(())
    }

    fn check_postconditions(
        &self,
        _ctx: &WorkflowContext,
        output: &WorkflowOutput,
    ) -> Result<(), WorkflowError> {
        if !output
            .artifacts
            .iter()
            .any(|a| a.kind == crate::types::ArtifactKind::PrUrl)
        {
            return Err(WorkflowError::ContractViolation {
                workflow: "implement-issue".into(),
                kind: super::ContractKind::MissingArtifact,
                expected: "PrUrl artifact".into(),
                found: "no PrUrl in output".into(),
                suggested_fix: "Check agent created a PR. Re-run: darq run issue <N>".into(),
            });
        }
        Ok(())
    }

    fn name(&self) -> &'static str {
        "implement-issue"
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "implement-issue: starting implementation"
        );

        let base_branch = &ctx.config.pipeline.base_branch;
        let workspace = Self::prepare_worktree(ctx, base_branch).await?;

        // Fetch issue details so the prompt has the full spec inline
        let gh = GitHubClient::new(ctx.repo.clone());
        let issue = gh.get_issue(ctx.issue_number).await?;

        // plan.md written to workspace root by plan_issue; also archived in runs/{id}/plan.md
        let plan_path = workspace.join("plan.md");
        let plan_content = match tokio::fs::read_to_string(&plan_path).await {
            Ok(content) => Some(content),
            Err(e) => {
                tracing::warn!(path = %plan_path.display(), error = %e, "implement-issue: plan.md not found, proceeding without plan");
                None
            }
        };

        let settings = ctx.config.agent.as_ref().cloned().unwrap_or_default();
        let mut runner_config = AgentConfig::from_settings_with_workflow(
            &settings,
            workspace.clone(),
            &WorkflowKind::ImplementIssue,
            &ctx.config.pipeline.workflow_agent_args,
        );
        runner_config.log_file = Some(workspace.join("agent.log"));
        runner_config.event_tx = ctx.event_tx.clone();
        runner_config.run_id = Some(ctx.run_id.clone());
        let runner = AgentRunner::new(runner_config);

        // Try initial implementation, then retry with error context on commit failure
        let max_attempts = ctx.config.pipeline.max_retries.clamp(1, 5);
        let mut attempt = 0;
        let issue_body = issue.body.as_deref().unwrap_or("");
        let mut prompt =
            Self::build_prompt(ctx, plan_content.as_deref(), &issue.title, issue_body).await;
        let mut session_id: Option<String> = None;
        let mut last_was_timeout = false;

        loop {
            attempt += 1;
            tracing::info!(
                attempt,
                max = max_attempts,
                "implement-issue: agent attempt"
            );

            let result = match runner
                .run_with_session(&prompt, &[], session_id.as_deref())
                .await
            {
                Ok(r) => {
                    if r.session_id.is_some() {
                        session_id = r.session_id.clone();
                    }
                    r
                }
                Err(e) => {
                    let err_msg = e.to_string();
                    // Timeout handling: retry only if no changes were produced (agent was exploring).
                    // If agent produced changes but timed out, that's incomplete work — fail cleanly.
                    // Each workflow step must produce golden-quality output or fail; no partial work.
                    if err_msg.contains("timed out") {
                        let has_changes =
                            super::environment::run_git(&workspace, &["diff", "--quiet", "HEAD"])
                                .await
                                .is_err(); // exit code 1 = changes exist

                        if has_changes {
                            // Agent produced incomplete work before timeout — fail, don't salvage.
                            // Clean up the dirty workspace so it doesn't confuse a retry.
                            tracing::warn!(
                                attempt,
                                "implement-issue: agent timed out with uncommitted changes — failing (incomplete work is not shippable)"
                            );
                            let _ =
                                super::environment::run_git(&workspace, &["checkout", "--", "."])
                                    .await;
                            let _ =
                                super::environment::run_git(&workspace, &["clean", "-fd"]).await;
                            return Err(WorkflowError::AgentFailed(format!(
                                "agent timed out after producing incomplete changes (attempt {attempt}) — increase timeout_secs or simplify the issue"
                            )));
                        } else if attempt < max_attempts {
                            tracing::warn!(
                                attempt,
                                max = max_attempts,
                                session_id = ?session_id,
                                "implement-issue: agent timed out with no changes, retrying with fresh session"
                            );
                            session_id = None;
                            prompt = Self::build_retry_prompt(
                                ctx,
                                plan_content.as_deref(),
                                &format!(
                                    "The agent timed out after {} seconds.",
                                    ctx.config
                                        .agent
                                        .as_ref()
                                        .map(|a| a.timeout_secs)
                                        .unwrap_or(600)
                                ),
                                None,
                                true,
                            )
                            .await;
                            last_was_timeout = true;
                            continue;
                        } else {
                            return Err(e);
                        }
                    } else {
                        return Err(e);
                    }
                }
            };
            let agent_stderr = result.stderr.clone();

            if !result.success {
                return Err(WorkflowError::AgentFailed(format!(
                    "implement agent failed ({}): {}",
                    result.stop_reason.as_deref().unwrap_or("unknown"),
                    result.stderr
                )));
            }

            let branch_name = super::issue_branch_name(ctx.issue_number);
            tracing::info!(branch = %branch_name, attempt, "implement-issue: branch already exists from prepare_worktree");

            if attempt > 1 {
                // Always reset workspace on retry so the agent starts from a clean state.
                tracing::info!(
                    attempt,
                    was_timeout = last_was_timeout,
                    "implement-issue: retry — resetting workspace"
                );
                if let Err(e) = super::environment::run_git(&workspace, &["reset", "--hard"]).await
                {
                    tracing::error!(error = %e, "implement-issue: git reset failed during retry cleanup");
                    return Err(WorkflowError::AgentFailed(format!(
                        "workspace cleanup failed before retry (git reset): {e}"
                    )));
                }
                if let Err(e) = super::environment::run_git(&workspace, &["clean", "-fd"]).await {
                    tracing::warn!(error = %e, "implement-issue: git clean failed during retry cleanup (non-fatal)");
                }
            }
            last_was_timeout = false;

            super::environment::run_git(&workspace, &["add", "-A"]).await?;
            // Unstage excluded files from config (default: agent.log)
            for pattern in &ctx.config.pipeline.git_exclude {
                tracing::debug!(pattern = %pattern, "implement-issue: unstaging excluded file");
                super::environment::run_git(&workspace, &["reset", "HEAD", "--", pattern])
                    .await
                    .ok();
            }

            let staged =
                super::environment::run_git(&workspace, &["diff", "--cached", "--name-only"])
                    .await?;
            if staged.trim().is_empty() {
                if attempt >= max_attempts {
                    return Err(WorkflowError::AgentFailed(
                        "agent produced no file changes after max attempts".into(),
                    ));
                }
                prompt = Self::build_retry_prompt(
                    ctx,
                    plan_content.as_deref(),
                    "No files were modified. You must create or modify files to implement this issue.",
                    Some(&agent_stderr),
                    false,
                )
                .await;
                continue;
            }

            super::environment::run_git(&workspace, &["config", "user.email", "darq@bot.dev"])
                .await
                .ok();
            super::environment::run_git(&workspace, &["config", "user.name", "darq"])
                .await
                .ok();

            let commit_msg = format!("feat: implement issue #{}", ctx.issue_number);
            let mut commit_args = vec!["commit".to_string(), "-m".to_string(), commit_msg.clone()];
            if ctx.config.pipeline.commit_no_verify {
                commit_args.push("--no-verify".to_string());
                tracing::debug!("implement-issue: using --no-verify (commit_no_verify=true)");
            }
            tracing::info!(msg = %commit_msg, no_verify = ctx.config.pipeline.commit_no_verify, "implement-issue: committing changes");
            let commit_args_ref: Vec<&str> = commit_args.iter().map(|s| s.as_str()).collect();
            let commit_output = tokio::process::Command::new("git")
                .args(&commit_args_ref)
                .current_dir(&workspace)
                .output()
                .await
                .map_err(|e| WorkflowError::AgentFailed(format!("git commit failed: {e}")))?;

            if !commit_output.status.success() {
                let stderr = String::from_utf8_lossy(&commit_output.stderr);
                tracing::warn!(
                    stderr = %stderr,
                    "implement-issue: commit failed"
                );
                if attempt >= max_attempts {
                    return Err(WorkflowError::AgentFailed(format!(
                        "git commit failed after {} attempts: {}",
                        max_attempts, stderr
                    )));
                }
                prompt = Self::build_retry_prompt(
                    ctx,
                    plan_content.as_deref(),
                    &stderr,
                    Some(&agent_stderr),
                    false,
                )
                .await;
                continue;
            }

            // Commit succeeded — proceed with PR creation
            tracing::info!("implement-issue: commit succeeded");
            Self::detect_and_resolve_conflicts(&workspace, base_branch, &branch_name).await?;

            let gh = GitHubClient::new(ctx.repo.clone());

            // Check if a PR already exists for this branch
            let existing_pr = match gh.find_pr_by_branch(&branch_name).await {
                Ok(pr) => pr,
                Err(e) => {
                    tracing::warn!(error = %e, "implement-issue: find_pr_by_branch failed, will create new PR");
                    None
                }
            };
            let pr_number = if let Some(existing) = existing_pr {
                tracing::info!(pr = existing, branch = %branch_name, "implement-issue: PR already exists, reusing");
                existing
            } else {
                let pr_title = format!("feat: implement issue #{}", ctx.issue_number);
                let pr_body = format!(
                    "Closes #{}\n\n\
                    Automated implementation for #{}.\n\n\
                    Changes generated by darq workflow engine.",
                    ctx.issue_number, ctx.issue_number
                );
                tracing::info!(
                    title = %pr_title,
                    branch = %branch_name,
                    base = %base_branch,
                    "implement-issue: creating PR"
                );
                let pr = gh
                    .create_pr(&pr_title, &branch_name, base_branch, &pr_body)
                    .await?;
                tracing::info!(pr = pr, "implement-issue: PR created");
                pr
            };

            let pr = gh.get_pr(pr_number).await?;
            if pr.mergeable.as_deref() == Some("CONFLICTING") {
                tracing::warn!(pr = pr_number, "implement-issue: PR has merge conflicts");
                return Err(WorkflowError::MergeConflict(pr_number));
            }
            if pr.mergeable.as_deref() == Some("UNKNOWN") {
                tracing::warn!(
                    pr = pr_number,
                    "mergeability status unknown, GitHub may still be computing"
                );
            }

            let artifact_dir = super::paths::run_dir(&workspace, &ctx.run_id);
            tokio::fs::create_dir_all(&artifact_dir).await?;

            let pr_url = format!("https://github.com/{}/pull/{}", ctx.repo, pr_number);

            let pr_artifact = Artifact::new(
                ctx.run_id.clone(),
                ArtifactKind::PrUrl,
                format!("runs/{}/pr_url", ctx.run_id),
                Some(pr_url.clone()),
            );

            let origin_base = format!("origin/{}", base_branch);
            let diff =
                super::environment::run_git(&workspace, &["diff", &origin_base, "HEAD"]).await?;
            let diff_path = artifact_dir.join("diff.patch");
            tokio::fs::write(&diff_path, &diff).await?;

            let diff_artifact = Artifact::new(
                ctx.run_id.clone(),
                ArtifactKind::Diff,
                diff_path.to_string_lossy().to_string(),
                None,
            );

            tracing::info!(
                run_id = %ctx.run_id,
                issue = ctx.issue_number,
                pr = pr_number,
                attempts = attempt,
                "implement-issue: PR created"
            );

            if let Some(ref sona) = ctx.sona_engine
                && let Ok(mut engine) = sona.lock()
            {
                engine.record_phase("implement_issue", result.success, attempt as u64);
            }

            return Ok(WorkflowOutput::new(format!(
                "PR #{} created for issue #{} ({} attempt{})",
                pr_number,
                ctx.issue_number,
                attempt,
                if attempt > 1 { "s" } else { "" }
            ))
            .with_artifact(pr_artifact)
            .with_artifact(diff_artifact)
            .with_next(WorkflowKind::ReviewPr));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_conflict_error_display() {
        let err = WorkflowError::MergeConflict(42);
        assert_eq!(err.to_string(), "Merge conflict on PR #42");
    }

    #[test]
    fn test_merge_conflict_error_not_retryable() {
        let err = WorkflowError::MergeConflict(42);
        assert!(!err.is_retryable());
    }
}
