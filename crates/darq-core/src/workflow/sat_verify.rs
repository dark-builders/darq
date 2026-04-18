//! SAT-verify workflow — runs persona-based satisfaction scoring post-merge.
//!
//! Creates a new SAT run linked to the parent via parent_run_id.
//! Runs tests, scores through persona lenses, stores result artifact,
//! and creates a follow-up GitHub issue on failure (per D-04).

use crate::config::load_sat_config;
use crate::sat::{SatContext, execute_sat};
use crate::types::{Artifact, ArtifactKind, SatVerdict};
use crate::workflow::github_service::GitHubClient;
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Runs scenario-driven AI testing (SAT) on the merged codebase.
pub struct SatVerify;

#[async_trait]
impl Workflow for SatVerify {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::SatVerify
    }

    fn name(&self) -> &'static str {
        "sat-verify"
    }

    async fn check_preconditions(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        if ctx.config.pipeline.test_command.is_empty() {
            return Err(WorkflowError::ContractViolation {
                workflow: "sat-verify".into(),
                kind: super::ContractKind::MissingConfig,
                expected: "non-empty pipeline.test_command".into(),
                found: "empty test_command".into(),
                suggested_fix: "Set pipeline.test_command in .darq/config.yaml".into(),
            });
        }
        // Verify sat.yaml exists somewhere
        let has_sat = ctx.workspace_dir.join(".darq").join("sat.yaml").exists()
            || std::env::current_dir()
                .map(|cwd| cwd.join(".darq").join("sat.yaml").exists())
                .unwrap_or(false);
        if !has_sat {
            return Err(WorkflowError::ContractViolation {
                workflow: "sat-verify".into(),
                kind: super::ContractKind::MissingConfig,
                expected: ".darq/sat.yaml in workspace or cwd".into(),
                found: "no sat.yaml found".into(),
                suggested_fix: "Create .darq/sat.yaml with persona definitions".into(),
            });
        }
        Ok(())
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "sat-verify: starting SAT verification"
        );

        // 1. Load SAT configuration (try workspace first, fall back to cwd)
        let sat_config = load_sat_config(&ctx.workspace_dir)
            .or_else(|_| {
                let cwd = std::env::current_dir().unwrap_or_default();
                tracing::info!(fallback = %cwd.display(), "sat-verify: workspace has no sat.yaml, trying cwd");
                load_sat_config(&cwd)
            })
            .map_err(|e| WorkflowError::Config(format!("SAT config: {e}")))?;

        // 2. Resolve the actual project directory (where code + node_modules live)
        let project_dir = if ctx.workspace_dir.join(".git").exists() {
            tracing::info!(dir = %ctx.workspace_dir.display(), "sat-verify: workspace has .git, using directly");
            ctx.workspace_dir.clone()
        } else {
            let fallback = find_workspace_with_changes(&ctx.workspace_dir)
                .unwrap_or_else(|| ctx.workspace_dir.clone());
            tracing::info!(
                workspace = %ctx.workspace_dir.display(),
                resolved = %fallback.display(),
                "sat-verify: workspace has no .git, resolved via heuristic"
            );
            fallback
        };

        // 3. Run setup command if configured (e.g., "pnpm install" for Node.js projects)
        if let Some(ref setup_cmd) = ctx.config.pipeline.setup_command {
            tracing::info!(cmd = %setup_cmd, dir = %project_dir.display(), "sat-verify: running setup_command");
            let setup_result = tokio::process::Command::new("sh")
                .args(["-c", setup_cmd])
                .current_dir(&project_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
                .await;
            match setup_result {
                Ok(output) if output.status.success() => {
                    tracing::info!("sat-verify: setup_command succeeded");
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let boundary = crate::safe_char_boundary(&stderr, 500);
                    tracing::warn!(
                        exit_code = ?output.status.code(),
                        stderr = %&stderr[..boundary],
                        "sat-verify: setup_command failed (non-fatal)"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "sat-verify: setup_command spawn failed (non-fatal)");
                }
            }
        }

        let code_diff = capture_git_diff(
            &project_dir,
            sat_config.diff_max_chars,
            &ctx.config.pipeline.base_branch,
        );

        // 4. Create SAT execution context
        let agent_settings = ctx.config.agent.clone();
        let sat_ctx = SatContext {
            workspace_dir: ctx.workspace_dir.clone(),
            project_dir: project_dir.clone(),
            parent_run_id: ctx.run_id.clone(),
            config: sat_config.clone(),
            test_command: ctx.config.pipeline.test_command.clone(),
            code_diff,
            agent_settings,
        };

        // 5. Execute SAT scoring
        let sat_output = execute_sat(&sat_ctx).await?;

        // 6. Serialize result to artifact file
        let artifact_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        tokio::fs::create_dir_all(&artifact_dir).await?;
        let result_path = artifact_dir.join("sat_result.json");
        let result_json = serde_json::to_string_pretty(&sat_output.result)
            .map_err(|e| WorkflowError::Config(format!("serialize SatRunResult: {e}")))?;
        tokio::fs::write(&result_path, &result_json).await?;

        // 5. Store artifact
        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::TestResults,
            result_path.to_string_lossy().to_string(),
            None,
        );

        // 6. On failure, create follow-up GitHub issue (per D-04)
        if sat_output.result.verdict == SatVerdict::Fail && sat_config.auto_create_issues {
            let gh = GitHubClient::new(ctx.repo.clone());
            let short_id = &ctx.run_id[..ctx.run_id.len().min(8)];
            let issue_title = format!("SAT Failure: Run {}", short_id);
            let issue_body = format_sat_failure_issue(&sat_output.result, &ctx.run_id);
            match gh
                .create_issue(&issue_title, &issue_body, &sat_config.labels)
                .await
            {
                Ok(issue_number) => {
                    tracing::info!(
                        run_id = %ctx.run_id,
                        issue = issue_number,
                        "sat-verify: follow-up issue created"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        run_id = %ctx.run_id,
                        error = %e,
                        "sat-verify: failed to create follow-up issue"
                    );
                }
            }
        }

        tracing::info!(
            run_id = %ctx.run_id,
            verdict = %sat_output.result.verdict,
            "sat-verify: verification complete"
        );

        let summary = format!(
            "SAT verdict: {} (threshold: {:.0}%)",
            sat_output.result.verdict, sat_output.result.threshold
        );

        // End SONA trajectory with per-persona quality signals
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            for score in &sat_output.result.persona_scores {
                let reward = (score.score / 100.0) as f32;
                let phase_name = format!("sat_{}", score.persona.to_lowercase().replace(' ', "_"));
                engine.record_phase_with_reward(&phase_name, reward, 0);
            }

            let blended = if sat_output.result.verdict == SatVerdict::Pass
                && !sat_output.result.persona_scores.is_empty()
            {
                sat_output
                    .result
                    .persona_scores
                    .iter()
                    .map(|s| s.score)
                    .sum::<f64>()
                    / sat_output.result.persona_scores.len() as f64
            } else {
                0.0
            };
            engine.end_run(blended as f32);
        }

        store_sat_trajectory(ctx, &sat_output).await;

        Ok(WorkflowOutput::new(summary)
            .with_artifact(artifact)
            .with_next(WorkflowKind::LearnUpdate))
    }
}

/// Format a GitHub issue body for a SAT failure.
fn format_sat_failure_issue(result: &crate::types::SatRunResult, run_id: &str) -> String {
    let mut body = String::from("## SAT Verification Failed\n\n");
    body.push_str(&format!("**Run:** {}\n", run_id));
    body.push_str(&format!("**Verdict:** {}\n", result.verdict));
    body.push_str(&format!("**Threshold:** {:.0}%\n\n", result.threshold));

    body.push_str("### Test Summary\n");
    body.push_str(&format!("- Pass: {}\n", result.test_pass));
    body.push_str(&format!("- Fail: {}\n", result.test_fail));
    body.push_str(&format!("- Duration: {}ms\n\n", result.test_duration_ms));

    body.push_str("### Persona Scores\n\n");
    body.push_str("| Persona | Score | Status |\n");
    body.push_str("|---------|-------|--------|\n");
    for ps in &result.persona_scores {
        let status = if ps.score >= result.threshold {
            "✅ PASS"
        } else {
            "❌ FAIL"
        };
        body.push_str(&format!(
            "| {} | {:.0}% | {} |\n",
            ps.persona, ps.score, status
        ));
    }

    if result
        .persona_scores
        .iter()
        .any(|ps| !ps.observations.is_empty())
    {
        body.push_str("\n### Observations\n\n");
        for ps in &result.persona_scores {
            if !ps.observations.is_empty() {
                body.push_str(&format!("**{}:**\n", ps.persona));
                for obs in &ps.observations {
                    body.push_str(&format!("- {}\n", obs));
                }
                body.push('\n');
            }
        }
    }

    body.push_str("\n---\n*Auto-generated by darq SAT*");
    body
}

/// Find the most recent run directory with code changes.
/// Looks for runs with .git directories and recent commits.
pub fn find_workspace_with_changes(merge_run_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let runs_base = merge_run_dir.parent()?;

    // Find all run directories, sorted by modification time (newest first)
    let mut run_dirs: Vec<_> = std::fs::read_dir(runs_base)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| entry.path().join(".git").exists())
        .collect();

    run_dirs.sort_by_key(|entry| {
        std::cmp::Reverse(
            entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        )
    });

    // Return the most recent run with a .git directory
    run_dirs.first().map(|entry| entry.path())
}

/// Capture git diff of the workspace for SAT context.
/// Tries merge-base against the base branch for full PR diff, falls back to HEAD~1.
/// Returns None if diff is unavailable or git command fails.
fn capture_git_diff(
    workspace_dir: &std::path::Path,
    max_chars: usize,
    base_branch: &str,
) -> Option<String> {
    // Try merge-base for full PR diff (captures all changes, not just last commit)
    let merge_base = std::process::Command::new("git")
        .args(["merge-base", &format!("origin/{base_branch}"), "HEAD"])
        .current_dir(workspace_dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let diff_args: Vec<String> = match &merge_base {
        Some(base) => {
            tracing::debug!(base_commit = %base, "sat-verify: using merge-base for full PR diff");
            vec!["diff".into(), base.clone(), "HEAD".into()]
        }
        None => {
            tracing::debug!("sat-verify: merge-base unavailable, falling back to HEAD~1 diff");
            vec!["diff".into(), "HEAD~1".into(), "HEAD".into()]
        }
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
            tracing::warn!(
                error = %stderr,
                "git diff failed, proceeding without diff"
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "git diff command failed, proceeding without diff"
            );
            None
        }
    }
}

async fn store_sat_trajectory(ctx: &WorkflowContext, sat_output: &crate::sat::SatOutput) {
    use crate::db::SatTrajectoryRepository;
    use crate::types::{SatCriterionResult, SatPersonaResult, SatTrajectory};
    use uuid::Uuid;

    let blended = if sat_output.result.verdict == SatVerdict::Pass
        && !sat_output.result.persona_scores.is_empty()
    {
        sat_output
            .result
            .persona_scores
            .iter()
            .map(|s| s.score)
            .sum::<f64>()
            / sat_output.result.persona_scores.len() as f64
    } else {
        0.0
    };

    let verdict_str = sat_output.result.verdict.to_string();
    let issue_type = classify_issue_type(&sat_output.result);

    let mut trajectory = SatTrajectory::new(
        ctx.run_id.clone(),
        Some(ctx.issue_number),
        issue_type.clone(),
        format!("Issue #{}", ctx.issue_number),
        String::new(),
        blended as f32,
        verdict_str,
        Vec::new(),
        crate::embedding::embed(&format!("{} {}", issue_type, ctx.issue_number)),
    );

    for persona_score in &sat_output.result.persona_scores {
        let persona_result_id = Uuid::new_v4().to_string();
        let pass_count = persona_score
            .criteria_results
            .iter()
            .filter(|c| c.passed)
            .count() as u32;
        let total = persona_score.criteria_results.len() as u32;

        let criteria: Vec<SatCriterionResult> = persona_score
            .criteria_results
            .iter()
            .map(|c| SatCriterionResult {
                id: Uuid::new_v4().to_string(),
                persona_result_id: persona_result_id.clone(),
                criterion_name: c.criterion.clone(),
                passed: c.passed,
                judge_reasoning: c.evidence.clone(),
            })
            .collect();

        trajectory.persona_results.push(SatPersonaResult {
            id: persona_result_id,
            trajectory_id: trajectory.id.clone(),
            persona: persona_score.persona.clone(),
            score: persona_score.score as f32,
            criterion_pass_count: pass_count,
            criterion_total: total,
            criteria,
        });
    }

    let repo = SatTrajectoryRepository::new(&ctx.db);
    if let Err(e) = repo.insert_trajectory(&trajectory) {
        tracing::warn!(error = %e, "failed to store SAT trajectory");
    }
}

fn classify_issue_type(result: &crate::types::SatRunResult) -> String {
    if result.test_fail > 0 {
        "fix".to_string()
    } else {
        "feat".to_string()
    }
}
