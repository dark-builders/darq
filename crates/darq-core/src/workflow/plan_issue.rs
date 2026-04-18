//! Plan-issue workflow — fetches issue from GitHub, creates implementation plan via agent.
//!
//! Queries LearningStore for relevant plan patterns before building the agent prompt (D-10).
//! Retrieved patterns are written to a temp file and passed via context_files (D-09).

use crate::db::SatTrajectoryRepository;
use crate::types::{Artifact, ArtifactKind};
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};
use crate::workflow::github_service::{GitHubClient, Issue};
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Fetches an issue from GitHub and uses the agent to create an implementation plan.
pub struct PlanIssue;

impl PlanIssue {
    fn issue_embedding(issue: &Issue) -> Vec<f32> {
        let text = format!(
            "{} {}",
            issue.title,
            issue
                .labels
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
        crate::embedding::embed(&text)
    }

    fn retrieve_trajectory_guidance(ctx: &WorkflowContext, embedding: &[f32]) -> String {
        let repo = SatTrajectoryRepository::new(&ctx.db);
        let trajectories = match repo.find_similar_trajectories(embedding, 3, Some("PASS")) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "trajectory retrieval failed");
                return String::new();
            }
        };
        if trajectories.is_empty() {
            return String::new();
        }

        let mut content = String::from("\n## Lessons from Similar Past Runs\n\n");
        content.push_str("The following criteria failed in similar past implementations. Address these proactively:\n\n");
        for t in &trajectories {
            content.push_str(&format!(
                "### Issue #{} (score: {:.0}%, {})\n\n",
                t.issue_number.unwrap_or(0),
                t.blended_score * 100.0,
                t.issue_type
            ));
            for persona in &t.persona_results {
                for c in &persona.criteria {
                    if !c.passed {
                        content.push_str(&format!(
                            "- **{}** ({} persona): {}\n",
                            c.criterion_name, persona.persona, c.judge_reasoning
                        ));
                    }
                }
            }
            content.push('\n');
        }
        content
    }

    fn retrieve_sona_patterns(ctx: &WorkflowContext, embedding: &[f32]) -> String {
        let Some(ref sona) = ctx.sona_engine else {
            return String::new();
        };
        let Ok(engine) = sona.lock() else {
            return String::new();
        };
        let patterns = engine.find_similar_runs(embedding, 3);
        if patterns.is_empty() {
            return String::new();
        }

        let store_records = ctx
            .learning_store
            .as_ref()
            .and_then(|store| store.search("issue pattern", None).ok());

        let mut content = String::from("\n## SONA-Identified Patterns\n\n");
        for pattern in &patterns {
            content.push_str(&format!(
                "- Pattern (quality: {:.2}, {} similar runs)\n",
                pattern.avg_quality, pattern.cluster_size,
            ));
            if let Some(ref records) = store_records {
                for (record, _sim) in records.iter().take(2) {
                    if !record.what_worked.is_empty() {
                        content.push_str(&format!(
                            "  What worked: {}\n",
                            record.what_worked.join(", ")
                        ));
                    }
                    if !record.patterns_to_avoid.is_empty() {
                        content.push_str(&format!(
                            "  Patterns to avoid: {}\n",
                            record.patterns_to_avoid.join(", ")
                        ));
                    }
                }
            }
        }
        content
    }

    /// Query LearningStore for relevant plan patterns and write to temp file.
    /// Returns context_files vec (empty if no patterns or store unavailable).
    async fn retrieve_plan_patterns(
        ctx: &WorkflowContext,
        title: &str,
        labels: &[String],
    ) -> Vec<std::path::PathBuf> {
        let Some(ref learning_store) = ctx.learning_store else {
            return vec![];
        };

        let query_text = format!("{} {}", title, labels.join(" "));

        let records = match learning_store.search(&query_text, Some("plan_pattern")) {
            Ok(records) if !records.is_empty() => records,
            Ok(_) => return vec![],
            Err(e) => {
                tracing::warn!(error = %e, "learning store search failed for plan patterns");
                return vec![];
            }
        };

        // Build patterns markdown content
        let mut content = String::from("# Relevant Patterns from Past Runs\n\n");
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
        let patterns_path = super::paths::learned_patterns(&ctx.workspace_dir, &ctx.run_id);

        if let Some(parent) = patterns_path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        if let Err(e) = tokio::fs::write(&patterns_path, &content).await {
            tracing::warn!(error = %e, "failed to write plan patterns context file");
            return vec![];
        }

        let pattern_ids: Vec<String> = records.iter().map(|(r, _)| r.id.clone()).collect();
        let ids_path =
            super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id).join("patterns_used.json");
        if let Ok(json) = serde_json::to_string(&pattern_ids) {
            let _ = tokio::fs::write(&ids_path, json).await;
        }

        tracing::info!(
            count = records.len(),
            "injected plan patterns from learning store"
        );

        // Emit RunEvent::BlueprintsInjected so the TUI waterfall can render the
        // ▼ line and the [b] toggle panel can populate. Per docs/design-tui.md
        // §"Inline events as panel substitutes" — substitutes for the dedicated
        // NEURAL INJECTION panel from the kit.
        if let Some(ref tx) = ctx.event_tx {
            let matches: Vec<crate::types::BlueprintMatchEvent> = records
                .iter()
                .map(|(record, similarity)| crate::types::BlueprintMatchEvent {
                    run_id: record.id.clone(),
                    utility_name: record.pattern_type.to_string(),
                    similarity: *similarity,
                    // All v1 retrievals are PASS-only ("plan_pattern" type → reuse).
                    // Avoid kind reserved for future failure-pattern retrieval.
                    kind: crate::types::BlueprintKindEvent::Reuse,
                })
                .collect();
            let _ = tx.send(crate::types::RunEvent::blueprints_injected(
                ctx.run_id.clone(),
                matches,
            ));
        }

        vec![patterns_path]
    }

    async fn clone_repo(workspace: &std::path::Path, repo: &str) -> Result<(), WorkflowError> {
        let repo_url = format!("https://github.com/{}.git", repo);

        // If workspace already has a .git dir, fetch and reset
        if workspace.join(".git").exists() {
            tokio::process::Command::new("git")
                .args(["fetch", "origin"])
                .current_dir(workspace)
                .output()
                .await
                .map_err(|e| WorkflowError::AgentFailed(format!("git fetch failed: {e}")))?;
            return Ok(());
        }

        // Otherwise clone fresh
        let output = tokio::process::Command::new("git")
            .args(["clone", "--depth", "1", &repo_url, "."])
            .current_dir(workspace)
            .output()
            .await
            .map_err(|e| WorkflowError::AgentFailed(format!("git clone failed: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(WorkflowError::AgentFailed(format!(
                "git clone failed: {}",
                stderr
            )));
        }

        tracing::info!(repo, "plan-issue: repo cloned");
        Ok(())
    }
}

#[async_trait]
impl Workflow for PlanIssue {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::PlanIssue
    }

    fn name(&self) -> &'static str {
        "plan-issue"
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "plan-issue: fetching issue"
        );

        // 0. Clone repo into workspace so agent has code context
        let repo_slug = ctx.repo.to_string();
        Self::clone_repo(&ctx.workspace_dir, &repo_slug).await?;

        // 1. Fetch issue from GitHub
        let gh = GitHubClient::new(ctx.repo.clone());
        let issue = gh.get_issue(ctx.issue_number).await?;

        // Begin SONA trajectory
        let embedding = Self::issue_embedding(&issue);
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            engine.begin_run(embedding.clone());
            engine.record_phase("plan_issue", true, 0);
        }

        let trajectory_guidance = if ctx
            .config
            .learning
            .as_ref()
            .is_some_and(|l| l.inject_patterns)
        {
            Self::retrieve_trajectory_guidance(ctx, &embedding)
        } else {
            String::new()
        };

        // 2. Retrieve relevant plan patterns from learning store
        let labels: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
        let context_files = Self::retrieve_plan_patterns(ctx, &issue.title, &labels).await;

        // 3. Build plan prompt
        let body = issue.body.unwrap_or_default();
        let mut prompt = format!(
            "Create a detailed implementation plan for issue #{}: {}\n\n\
            Requirements:\n{}\n\n\
            Provide:\n\
            1. Files to create/modify\n\
            2. Implementation steps\n\
            3. Test strategy\n\
            4. Edge cases to consider",
            ctx.issue_number, issue.title, body
        );

        if !trajectory_guidance.is_empty() {
            prompt = format!("{}\n\n{}", prompt, trajectory_guidance);
        }

        let sona_patterns = Self::retrieve_sona_patterns(ctx, &embedding);
        if !sona_patterns.is_empty() {
            prompt = format!("{}\n{}", prompt, sona_patterns);
        }

        // 4. Run agent with context files (learned patterns if available)
        let settings = ctx.config.agent.as_ref().cloned().unwrap_or_default();
        let mut runner_config = AgentConfig::from_settings_with_workflow(
            &settings,
            ctx.workspace_dir.clone(),
            &WorkflowKind::PlanIssue,
            &ctx.config.pipeline.workflow_agent_args,
        );
        runner_config.log_file = Some(ctx.workspace_dir.join("agent-plan.log"));
        let runner = AgentRunner::new(runner_config);
        tracing::info!(
            prompt_len = prompt.len(),
            context_files = context_files.len(),
            "plan-issue: sending prompt to agent"
        );
        let result = runner.run(&prompt, &context_files).await?;

        if !result.success {
            return Err(WorkflowError::AgentFailed(format!(
                "plan agent failed ({}): {}",
                result.stop_reason.as_deref().unwrap_or("unknown"),
                result.stderr
            )));
        }

        // 5. Save plan as artifact (in runs dir for archival)
        let plan_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::create_dir_all(&plan_dir).await?;
        let plan_path = super::paths::plan_file(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::write(&plan_path, &result.output).await?;

        // Also write to workspace root so implement_issue can find it
        let workspace_plan = ctx.workspace_dir.join("plan.md");
        tokio::fs::write(&workspace_plan, &result.output).await?;

        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::Plan,
            plan_path.to_string_lossy().to_string(),
            None,
        );

        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "plan-issue: plan created"
        );

        Ok(
            WorkflowOutput::new(format!("Plan created for issue #{}", ctx.issue_number))
                .with_artifact(artifact)
                .with_next(WorkflowKind::ImplementIssue),
        )
    }
}
