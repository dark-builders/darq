use std::collections::HashMap;
use std::path::Path;

use crate::workflow::environment::{ensure_environment_ready, get_git_status, run_git};
use crate::workflow::schema::{WorkflowConfig, WorkflowDef, render_template};
use crate::workflow::workflow_improver::{FailureContext, WorkflowImprover};
use crate::workflow::{WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use crate::types::Artifact;
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};

pub async fn execute_md(
    def: &WorkflowDef,
    ctx: &WorkflowContext,
) -> Result<WorkflowOutput, WorkflowError> {
    tracing::info!(
        workflow = %def.config.name,
        version = def.config.version,
        issue = ctx.issue_number,
        "executing markdown workflow"
    );

    let branch_name = super::issue_branch_name(ctx.issue_number);
    let workspace = ensure_environment_ready(
        &ctx.workspace_dir,
        &ctx.config.pipeline.base_branch,
        &branch_name,
    )
    .await?;

    let vars = build_template_vars(ctx, &workspace).await?;
    let prompt = render_template(&def.prompt, &vars)?;

    let prompt = if def
        .config
        .learning
        .as_ref()
        .and_then(|l| l.inject_past_patterns)
        .unwrap_or(false)
    {
        inject_learning_context(&prompt, ctx).await
    } else {
        prompt
    };

    let agent_config = AgentConfig::from_settings(
        ctx.config
            .agent
            .as_ref()
            .unwrap_or(&crate::config::AgentSettings::default()),
        workspace.clone(),
    );

    let runner = AgentRunner::new(agent_config);
    let result = runner.run_simple(&prompt).await?;

    if !result.success {
        if should_improve_workflow(&def.config, &result) {
            tracing::info!(
                workflow = %def.config.name,
                version = def.config.version,
                "improving workflow based on failure"
            );

            let git_status = get_git_status(&workspace).await.unwrap_or_default();

            let failure_ctx = FailureContext {
                error: result.output.clone(),
                agent_output: result.stderr.clone(),
                git_status,
                run_id: ctx.run_id.clone(),
            };

            let improved = WorkflowImprover::improve(def, &failure_ctx).await?;

            save_improved_workflow(&improved, &workspace).await?;
            commit_workflow_improvement(&workspace, &improved).await?;

            return Err(WorkflowError::WorkflowImproved {
                old_version: def.config.version,
                new_version: improved.config.version,
                summary: "Workflow improved based on failure".into(),
            });
        }

        return Err(WorkflowError::AgentFailed(result.output));
    }

    let artifact = Artifact::new(
        ctx.run_id.clone(),
        crate::types::ArtifactKind::Plan,
        workspace.display().to_string(),
        None,
    );

    Ok(WorkflowOutput {
        artifacts: vec![artifact],
        next_workflow: determine_next_workflow(&def.config, &result),
        summary: result.output,
    })
}

async fn build_template_vars(
    ctx: &WorkflowContext,
    workspace: &Path,
) -> Result<HashMap<String, serde_json::Value>, WorkflowError> {
    let mut vars = HashMap::new();

    vars.insert("issue.number".into(), serde_json::json!(ctx.issue_number));
    vars.insert("repo.owner".into(), serde_json::json!(ctx.repo.owner));
    vars.insert("repo.name".into(), serde_json::json!(ctx.repo.repo));
    vars.insert(
        "workspace".into(),
        serde_json::json!(workspace.display().to_string()),
    );
    vars.insert(
        "pipeline.test_command".into(),
        serde_json::json!(ctx.config.pipeline.test_command),
    );
    vars.insert(
        "pipeline.base_branch".into(),
        serde_json::json!(ctx.config.pipeline.base_branch),
    );

    Ok(vars)
}

async fn inject_learning_context(prompt: &str, ctx: &WorkflowContext) -> String {
    if let Some(store) = &ctx.learning_store {
        let query = format!("issue #{}", ctx.issue_number);
        match store.search(&query, None) {
            Ok(results) => {
                if !results.is_empty() {
                    let patterns: Vec<String> = results
                        .iter()
                        .take(3)
                        .map(|(r, sim)| format!("- {} (similarity: {:.2})", r.description, sim))
                        .collect();
                    return format!(
                        "{}\n\n## Learning Context\n\n{}",
                        prompt,
                        patterns.join("\n")
                    );
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to search learning store");
            }
        }
    }
    prompt.to_string()
}

fn should_improve_workflow(
    config: &WorkflowConfig,
    result: &crate::workflow::agent_runner::AgentResult,
) -> bool {
    if result.success {
        return false;
    }
    if config.version >= 3 {
        return false;
    }
    true
}

fn determine_next_workflow(
    config: &WorkflowConfig,
    result: &crate::workflow::agent_runner::AgentResult,
) -> Option<WorkflowKind> {
    match config.name.as_str() {
        "plan-issue" => Some(WorkflowKind::ImplementIssue),
        "implement-issue" => Some(WorkflowKind::ReviewPr),
        "review-pr" => {
            // Check agent output for approval signal before routing to merge.
            // Reuse the same approval detection logic as the built-in ReviewPr workflow.
            let approved = result.output.lines().any(|line| {
                let trimmed = line.trim().to_lowercase();
                trimmed == "approved"
                    || trimmed == "lgtm"
                    || trimmed == "verdict: approved"
                    || trimmed == "verdict: approve"
                    || trimmed == "decision: approved"
                    || trimmed == "result: approved"
            });
            if approved {
                Some(WorkflowKind::MergePr)
            } else {
                Some(WorkflowKind::FixReview)
            }
        }
        "fix-review" => Some(WorkflowKind::ReviewPr),
        "merge-pr" => Some(WorkflowKind::SatVerify),
        _ => None,
    }
}

async fn save_improved_workflow(
    workflow: &WorkflowDef,
    workspace: &Path,
) -> Result<(), WorkflowError> {
    let workflow_dir = workspace
        .join(".darq")
        .join("workflows")
        .join(&workflow.config.name);
    tokio::fs::create_dir_all(&workflow_dir)
        .await
        .map_err(|e| {
            WorkflowError::Config(format!(
                "failed to create workflow dir {}: {e}",
                workflow_dir.display()
            ))
        })?;

    let workflow_path = workflow_dir.join("WORKFLOW.md");
    let content = crate::workflow::schema::serialize_workflow(workflow)?;

    tokio::fs::write(&workflow_path, &content)
        .await
        .map_err(|e| WorkflowError::Config(format!("write {}: {e}", workflow_path.display())))?;

    tracing::info!(
        workflow = %workflow.config.name,
        version = workflow.config.version,
        path = %workflow_path.display(),
        "workflow saved"
    );

    Ok(())
}

async fn commit_workflow_improvement(
    workspace: &Path,
    workflow: &WorkflowDef,
) -> Result<(), WorkflowError> {
    let workflow_dir = format!(".darq/workflows/{}", workflow.config.name);

    run_git(workspace, &["add", &workflow_dir]).await?;

    let message = format!(
        "learn(workflow): improve {} to v{}\n\n{}",
        workflow.config.name,
        workflow.config.version,
        workflow
            .config
            .version_history
            .last()
            .map(|v| v.change.as_str())
            .unwrap_or("general improvement")
    );

    run_git(workspace, &["commit", "-m", &message]).await?;

    tracing::info!(
        workflow = %workflow.config.name,
        version = workflow.config.version,
        "workflow improvement committed"
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::schema::{TrackerConfig, TrackerKind};
    use std::path::PathBuf;

    fn create_test_config() -> WorkflowConfig {
        WorkflowConfig {
            name: "test".into(),
            description: None,
            tracker: TrackerConfig {
                kind: TrackerKind::GithubIssue,
                filter: None,
            },
            polling: None,
            workspace: None,
            hooks: None,
            agent: None,
            outcomes: None,
            version: 1,
            version_history: vec![],
            guardrails: None,
            harness: None,
            learning: None,
        }
    }

    #[test]
    fn test_should_improve_workflow() {
        let mut config = create_test_config();
        let mut result = crate::workflow::agent_runner::AgentResult {
            success: false,
            output: String::new(),
            stderr: String::new(),
            duration: std::time::Duration::from_secs(0),
            dialogue_lines: vec![],
            session_id: None,
            stop_reason: None,
        };

        assert!(should_improve_workflow(&config, &result));

        config.version = 3;
        assert!(!should_improve_workflow(&config, &result));

        config.version = 1;
        result.success = true;
        assert!(!should_improve_workflow(&config, &result));
    }

    #[tokio::test]
    async fn test_build_template_vars() {
        let ctx = create_test_context();
        let workspace = Path::new("/tmp/test");

        let vars = build_template_vars(&ctx, workspace).await.unwrap();
        assert!(vars.contains_key("issue.number"));
        assert!(vars.contains_key("repo.owner"));
    }

    fn create_test_context() -> WorkflowContext {
        use crate::workflow::github_service::RepoRef;

        WorkflowContext {
            repo: RepoRef::new("test", "repo"),
            run_id: "test-run".into(),
            issue_number: 42,
            config: crate::config::Config {
                project: crate::config::ProjectConfig {
                    name: "test".into(),
                    repo: None,
                    description: None,
                },
                pipeline: crate::config::PipelineConfig {
                    max_retries: 3,
                    build_command: "cargo build".into(),
                    test_command: "cargo test".into(),
                    lint_command: String::new(),
                    base_branch: "main".into(),
                    worktree_base: None,
                    workflow_agent_args: std::collections::HashMap::new(),
                    commit_no_verify: false,
                    git_exclude: vec![],
                    setup_command: None,
                    approval_gates: vec![],
                    approval_timeout_secs: 1800,
                },
                github: None,
                database: crate::config::DatabaseConfig {
                    path: PathBuf::from("/tmp/test.db"),
                },
                ruvector: None,
                sona: None,
                agent: None,
                learning: None,
            },
            db: crate::db::Db::open_in_memory().unwrap(),
            workspace_dir: PathBuf::from("/tmp/test"),
            learning_store: None,
            sona_engine: None,
            event_tx: None,
        }
    }
}
