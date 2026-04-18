//! Learn-update workflow — captures what worked/failed from run artifacts.
//!
//! Implements hybrid extraction (rule-based + LLM semantic) per D-04, D-05, D-07.
//! Only stores learning records when the run outcome is successful (write gating).

use crate::db::ArtifactRepository;
use crate::safe_char_boundary;
use crate::types::{Artifact, ArtifactKind, LearningRecord, PatternType};
use crate::workflow::agent_runner::{AgentConfig, AgentRunner};
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

use async_trait::async_trait;

/// Collects all run artifacts and builds a learning summary.
/// This is the terminal workflow — it produces no next_workflow.
pub struct LearnUpdate;

impl LearnUpdate {
    /// Check if `text` contains `word` as a whole word (not as a substring of another word).
    /// E.g., has_word("compass_test", "pass") == false, has_word("test pass", "pass") == true.
    fn has_word(text: &str, word: &str) -> bool {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|w| w == word)
    }
}

/// Rule-based extraction results from diff and test artifacts.
#[allow(dead_code)]
struct RuleBasedData {
    files_changed: usize,
    insertions: usize,
    deletions: usize,
    changed_files: Vec<String>,
    diff_summary: String,
    test_pass: usize,
    test_fail: usize,
    outcome: String,
}

/// LLM semantic extraction results.
struct SemanticData {
    what_worked: Vec<String>,
    what_failed: Vec<String>,
    patterns_to_reuse: Vec<String>,
    patterns_to_avoid: Vec<String>,
}

impl LearnUpdate {
    /// Collect all artifact files from the run directory and artifact repository.
    async fn collect_artifacts(
        run_dir: &std::path::Path,
        db: &crate::db::Db,
    ) -> Vec<(String, String)> {
        let mut artifacts = Vec::new();
        let known_files = [
            ("plan.md", "Plan"),
            ("diff.patch", "Diff"),
            ("review_comments.md", "Review Comments"),
            ("fix_diff.patch", "Fix Diff"),
            ("merge_result.txt", "Merge Result"),
            ("test_results.md", "Test Results"),
        ];

        for (filename, label) in &known_files {
            let path = run_dir.join(filename);
            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                artifacts.push((label.to_string(), content));
            }
        }

        // Fetch PR URL from artifact repository (not filesystem - pr_url.txt no longer written)
        let run_name = match run_dir.file_name() {
            Some(name) => name.to_string_lossy().to_string(),
            None => {
                tracing::warn!(path = %run_dir.display(), "run_dir has no filename, skipping DB artifact lookup");
                return artifacts;
            }
        };
        let artifact_repo = ArtifactRepository::new(db);
        if let Ok(db_artifacts) = artifact_repo.list_by_run(&run_name)
            && let Some(pr_url_artifact) =
                db_artifacts.iter().find(|a| a.kind == ArtifactKind::PrUrl)
            && let Some(url) = &pr_url_artifact.url
        {
            artifacts.push(("PR URL".to_string(), url.clone()));
        }

        artifacts
    }

    /// Rule-based extraction: parse diff and test results for structured data.
    fn extract_rule_based(artifacts: &[(String, String)]) -> RuleBasedData {
        let mut files_changed = 0usize;
        let mut insertions = 0usize;
        let mut deletions = 0usize;
        let mut changed_files = Vec::new();

        // Parse diff for file stats
        if let Some((_, diff_content)) = artifacts.iter().find(|(label, _)| label == "Diff") {
            for line in diff_content.lines() {
                if line.starts_with("diff --git") {
                    files_changed += 1;
                    // Extract file path from "diff --git a/path b/path"
                    if let Some(path) = line.split(" b/").last() {
                        changed_files.push(path.to_string());
                    }
                } else if line.starts_with('+') && !line.starts_with("+++") {
                    insertions += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    deletions += 1;
                }
            }
        }

        // Also check fix diff
        if let Some((_, fix_diff)) = artifacts.iter().find(|(label, _)| label == "Fix Diff") {
            for line in fix_diff.lines() {
                if line.starts_with("diff --git") {
                    files_changed += 1;
                    if let Some(path) = line.split(" b/").last()
                        && !changed_files.contains(&path.to_string())
                    {
                        changed_files.push(path.to_string());
                    }
                } else if line.starts_with('+') && !line.starts_with("+++") {
                    insertions += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    deletions += 1;
                }
            }
        }

        let diff_summary = format!("{} file(s), +{}/-{}", files_changed, insertions, deletions);

        // Parse test results for pass/fail counts.
        // Use word-boundary matching to avoid false positives like "compass_test" matching "pass".
        let mut test_pass = 0usize;
        let mut test_fail = 0usize;
        if let Some((_, test_content)) = artifacts.iter().find(|(label, _)| label == "Test Results")
        {
            for line in test_content.lines() {
                let lower = line.to_lowercase();
                // Prioritize fail over pass to avoid double-counting ambiguous lines.
                if lower.contains("success: false")
                    || lower.contains("failed")
                    || lower.contains("verdict: fail")
                    || Self::has_word(&lower, "fail")
                {
                    test_fail += 1;
                } else if lower.contains("success: true")
                    || lower.contains("passed")
                    || lower.contains("verdict: pass")
                    || Self::has_word(&lower, "pass")
                {
                    test_pass += 1;
                }
            }
        }

        let outcome = if test_fail == 0 { "success" } else { "failure" }.to_string();

        RuleBasedData {
            files_changed,
            insertions,
            deletions,
            changed_files,
            diff_summary,
            test_pass,
            test_fail,
            outcome,
        }
    }

    /// LLM semantic extraction: use agent to extract structured learning patterns.
    async fn extract_llm_semantic(
        ctx: &WorkflowContext,
        artifacts: &[(String, String)],
    ) -> Result<SemanticData, WorkflowError> {
        // Build artifact context for the agent
        let mut artifact_context = String::new();
        for (label, content) in artifacts {
            // Truncate each artifact to keep prompt size manageable
            let truncated = if content.len() > 2000 {
                format!("{}...", &content[..safe_char_boundary(content, 2000)])
            } else {
                content.clone()
            };
            artifact_context.push_str(&format!("## {}\n\n{}\n\n", label, truncated));
        }

        let prompt = format!(
            "Analyze the following run artifacts from a software development cycle. \
            Extract structured learning patterns.\n\n\
            Artifacts:\n{}\n\n\
            Return ONLY a JSON object with these exact fields (no markdown, no explanation):\n\
            {{\n  \
              \"what_worked\": [\"...\"],\n  \
              \"what_failed\": [\"...\"],\n  \
              \"patterns_to_reuse\": [\"...\"],\n  \
              \"patterns_to_avoid\": [\"...\"]\n\
            }}",
            artifact_context
        );

        let settings = ctx.config.agent.as_ref().cloned().unwrap_or_default();
        let runner = AgentRunner::new(AgentConfig::from_settings_with_workflow(
            &settings,
            ctx.workspace_dir.clone(),
            &WorkflowKind::LearnUpdate,
            &ctx.config.pipeline.workflow_agent_args,
        ));

        match runner.run_simple(&prompt).await {
            Ok(result) if result.success => {
                // Parse JSON from agent output
                let output = result.output.trim();
                // Try to extract JSON from the output (may have surrounding text)
                let json_str = if let Some(start) = output.find('{') {
                    if let Some(end) = output.rfind('}') {
                        &output[start..=end]
                    } else {
                        output
                    }
                } else {
                    output
                };

                match serde_json::from_str::<serde_json::Value>(json_str) {
                    Ok(val) => {
                        let extract_string_array = |key: &str| -> Vec<String> {
                            val.get(key)
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|v| v.as_str().map(String::from))
                                        .collect()
                                })
                                .unwrap_or_default()
                        };

                        Ok(SemanticData {
                            what_worked: extract_string_array("what_worked"),
                            what_failed: extract_string_array("what_failed"),
                            patterns_to_reuse: extract_string_array("patterns_to_reuse"),
                            patterns_to_avoid: extract_string_array("patterns_to_avoid"),
                        })
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "failed to parse LLM semantic extraction JSON, using defaults"
                        );
                        Ok(SemanticData {
                            what_worked: vec!["Chain completed".into()],
                            what_failed: vec![],
                            patterns_to_reuse: vec![],
                            patterns_to_avoid: vec![],
                        })
                    }
                }
            }
            Ok(result) => {
                tracing::warn!(
                    stop_reason = ?result.stop_reason,
                    "LLM semantic extraction agent failed, using defaults"
                );
                Ok(SemanticData {
                    what_worked: vec!["Chain completed".into()],
                    what_failed: vec![],
                    patterns_to_reuse: vec![],
                    patterns_to_avoid: vec![],
                })
            }
            Err(e) => {
                tracing::warn!(error = %e, "LLM semantic extraction failed, using defaults");
                Ok(SemanticData {
                    what_worked: vec!["Chain completed".into()],
                    what_failed: vec![],
                    patterns_to_reuse: vec![],
                    patterns_to_avoid: vec![],
                })
            }
        }
    }

    /// Calculate success score from rule-based data.
    fn calculate_success_score(data: &RuleBasedData) -> f32 {
        let total = data.test_pass + data.test_fail;
        if total == 0 {
            1.0 // No tests = assume success (chain completed)
        } else {
            data.test_pass as f32 / total as f32
        }
    }

    /// Build a learning summary markdown from extraction data.
    fn build_summary(
        ctx: &WorkflowContext,
        rule_data: &RuleBasedData,
        semantic: &SemanticData,
        artifacts: &[(String, String)],
    ) -> String {
        let mut summary = format!(
            "# Learning Summary — Run {}\n\n\
            **Issue:** #{}\n\
            **Completed:** {}\n\n",
            ctx.run_id,
            ctx.issue_number,
            chrono::Utc::now().to_rfc3339()
        );

        summary.push_str("## Artifacts Collected\n\n");
        for (label, _) in artifacts {
            summary.push_str(&format!("- {}\n", label));
        }

        summary.push_str("\n## Diff Summary\n\n");
        summary.push_str(&format!("- {}\n", rule_data.diff_summary));
        summary.push_str(&format!(
            "- Files changed: {}\n",
            rule_data.changed_files.join(", ")
        ));

        summary.push_str("\n## Test Results\n\n");
        summary.push_str(&format!(
            "- Pass: {}, Fail: {}\n",
            rule_data.test_pass, rule_data.test_fail
        ));
        summary.push_str(&format!("- Outcome: {}\n", rule_data.outcome));

        summary.push_str("\n## What Worked\n\n");
        for item in &semantic.what_worked {
            summary.push_str(&format!("- {}\n", item));
        }

        if !semantic.what_failed.is_empty() {
            summary.push_str("\n## What Failed\n\n");
            for item in &semantic.what_failed {
                summary.push_str(&format!("- {}\n", item));
            }
        }

        if !semantic.patterns_to_reuse.is_empty() {
            summary.push_str("\n## Patterns to Reuse\n\n");
            for item in &semantic.patterns_to_reuse {
                summary.push_str(&format!("- {}\n", item));
            }
        }

        if !semantic.patterns_to_avoid.is_empty() {
            summary.push_str("\n## Patterns to Avoid\n\n");
            for item in &semantic.patterns_to_avoid {
                summary.push_str(&format!("- {}\n", item));
            }
        }

        summary
    }
}

#[async_trait]
impl Workflow for LearnUpdate {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::LearnUpdate
    }

    fn name(&self) -> &'static str {
        "learn-update"
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            "learn-update: collecting learning data"
        );

        // 1. Collect all artifacts from the run
        let run_dir = super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id);
        let artifacts = Self::collect_artifacts(&run_dir, &ctx.db).await;

        // 2. Rule-based extraction (always runs — fast, deterministic)
        let rule_data = Self::extract_rule_based(&artifacts);

        tracing::info!(
            run_id = %ctx.run_id,
            outcome = %rule_data.outcome,
            files = rule_data.files_changed,
            "learn-update: rule-based extraction complete"
        );

        // 3. LLM semantic extraction (graceful degradation on failure)
        let semantic = Self::extract_llm_semantic(ctx, &artifacts).await?;

        // 4. Calculate success score
        let success_score = Self::calculate_success_score(&rule_data);

        // 5. Build learning summary (keeps existing behavior + adds extracted data)
        let summary = Self::build_summary(ctx, &rule_data, &semantic, &artifacts);

        // 6. Save learning summary (existing behavior preserved)
        tokio::fs::create_dir_all(&run_dir).await?;
        let learning_path = run_dir.join("learning_summary.md");
        tokio::fs::write(&learning_path, &summary).await?;

        // 7. Check SAT verdict from sat_result.json (if available)
        let sat_result_path = run_dir.join("sat_result.json");
        let sat_verdict_pass = match tokio::fs::read_to_string(&sat_result_path).await {
            Ok(sat_json) => {
                let pass = serde_json::from_str::<serde_json::Value>(&sat_json)
                    .ok()
                    .and_then(|v| v.get("verdict")?.as_str().map(|s| s == "pass"))
                    .unwrap_or(true); // If verdict field missing, don't block
                tracing::info!(
                    sat_pass = pass,
                    path = %sat_result_path.display(),
                    "learn-update: read SAT verdict"
                );
                pass
            }
            Err(_) => {
                tracing::debug!("learn-update: no sat_result.json found, SAT gate not applied");
                true // No SAT result = not gated by SAT
            }
        };

        // 8. Write gating per D-07: only store if outcome is success AND SAT passed
        let should_store = rule_data.outcome == "success" && sat_verdict_pass;
        if !should_store {
            tracing::warn!(
                run_id = %ctx.run_id,
                issue = ctx.issue_number,
                outcome = %rule_data.outcome,
                sat_pass = sat_verdict_pass,
                test_fails = rule_data.test_fail,
                "learn-update: skipping learning record — write gating (outcome={}, sat_pass={})",
                rule_data.outcome, sat_verdict_pass,
            );
        }
        if should_store {
            let issue_title = artifacts
                .iter()
                .find(|(label, _)| label == "Plan")
                .map(|(_, content)| {
                    // Extract first line as title
                    content.lines().next().unwrap_or("Unknown").to_string()
                })
                .unwrap_or_else(|| format!("Issue #{}", ctx.issue_number));

            let record = LearningRecord {
                id: uuid::Uuid::new_v4().to_string(),
                pattern_type: PatternType::PlanPattern,
                description: format!(
                    "Successful run for issue #{}: {}",
                    ctx.issue_number, rule_data.diff_summary
                ),
                issue_labels: vec![], // Labels from issue would need GitHub fetch — left for future
                issue_title,
                changed_files: rule_data.changed_files.clone(),
                diff_summary: rule_data.diff_summary.clone(),
                outcome: rule_data.outcome.clone(),
                success_score,
                source_run_id: ctx.run_id.clone(),
                source_issue: ctx.issue_number,
                embedding_text: LearningRecord::build_embedding_text(
                    &format!("Successful run: {}", rule_data.diff_summary),
                    &format!("Issue #{}", ctx.issue_number),
                    &[],
                ),
                what_worked: semantic.what_worked.clone(),
                what_failed: semantic.what_failed.clone(),
                patterns_to_reuse: semantic.patterns_to_reuse.clone(),
                patterns_to_avoid: semantic.patterns_to_avoid.clone(),
                created_at: chrono::Utc::now().to_rfc3339(),
            };

            // Store in LearningStore (vector DB) if available
            if let Some(ref learning_store) = ctx.learning_store {
                match learning_store.store_record(&record) {
                    Ok(id) => {
                        tracing::info!(
                            run_id = %ctx.run_id,
                            record_id = %id,
                            score = success_score,
                            "learning record stored in vector DB"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "failed to store learning record in vector DB"
                        );
                    }
                }
            }

            // Store metadata in SQLite via LearningRepository
            let learning_repo = crate::db::LearningRepository::new(&ctx.db);
            if let Err(e) = learning_repo.create(&record) {
                tracing::warn!(
                    error = %e,
                    "failed to store learning metadata in SQLite"
                );
            }

            tracing::info!(
                run_id = %ctx.run_id,
                issue = ctx.issue_number,
                score = success_score,
                "learn-update: learning record stored (outcome: success)"
            );
        }

        // Track pattern effectiveness — read patterns_used.json and correlate with SAT outcome
        let patterns_used_path =
            super::paths::run_dir(&ctx.workspace_dir, &ctx.run_id).join("patterns_used.json");
        let patterns_used: Vec<String> = tokio::fs::read_to_string(&patterns_used_path)
            .await
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        // Build effectiveness records: each pattern's historical failure vs current outcome
        let patterns_effectiveness: Vec<crate::types::PatternEffectiveness> = patterns_used
            .iter()
            .map(|pattern_id| crate::types::PatternEffectiveness {
                pattern_id: pattern_id.clone(),
                historical_failure: String::new(), // Populated from LearningRecord if available
                avoided: success_score >= 0.5,
            })
            .collect();

        // Persist pattern tracking to DB
        let run_repo = crate::db::RunRepository::new(&ctx.db);
        if let Err(e) = run_repo.update_pattern_tracking(
            &ctx.run_id,
            &patterns_used,
            Some(success_score as f64),
            &patterns_effectiveness,
        ) {
            tracing::warn!(error = %e, "failed to update pattern tracking in DB");
        }

        // SONA learning cycle — extract patterns and prune in one call
        if let Some(ref sona) = ctx.sona_engine
            && let Ok(mut engine) = sona.lock()
        {
            let patterns = engine.learn(0.3);
            tracing::info!(
                patterns = patterns.len(),
                "learn-update: SONA learning cycle complete"
            );
        }

        let artifact = Artifact::new(
            ctx.run_id.clone(),
            ArtifactKind::Dialogue,
            learning_path.to_string_lossy().to_string(),
            None,
        );

        tracing::info!(
            run_id = %ctx.run_id,
            issue = ctx.issue_number,
            artifacts = artifacts.len(),
            "learn-update: learning summary created"
        );

        // Terminal workflow — no next_workflow
        Ok(WorkflowOutput::new(format!(
            "Learning summary created for issue #{} with {} artifacts (score: {:.2})",
            ctx.issue_number,
            artifacts.len(),
            success_score
        ))
        .with_artifact(artifact))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_has_word_exact_match() {
        assert!(LearnUpdate::has_word("test pass", "pass"));
        assert!(LearnUpdate::has_word("pass", "pass"));
        assert!(LearnUpdate::has_word("fail: some test", "fail"));
    }

    #[test]
    fn test_has_word_no_substring_match() {
        // "compass_test" should NOT match "pass"
        assert!(!LearnUpdate::has_word("compass_test", "pass"));
        // "failed" should NOT match "fail" (different word)
        assert!(!LearnUpdate::has_word("failed", "fail"));
        // "passing" should NOT match "pass"
        assert!(!LearnUpdate::has_word("passing", "pass"));
    }

    #[test]
    fn test_has_word_with_punctuation() {
        // Punctuation acts as word boundary
        assert!(LearnUpdate::has_word("result: pass!", "pass"));
        assert!(LearnUpdate::has_word("status=fail,done", "fail"));
    }
}
