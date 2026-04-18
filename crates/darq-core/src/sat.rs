//! SAT (Scenario-driven AI Testing) scoring engine.
//!
//! Evaluates test results against persona satisfaction criteria to produce
//! a quality verdict. Used by SatVerifyWorkflow and the CLI `darq sat run` command.

use crate::config::{SatConfig, SatPersona};
use crate::types::{
    ConsensusReliability, ConsensusResult, Disagreement, JudgeScore, PersonaScore, SatReliability,
    SatRunResult, SatVerdict,
};
use crate::workflow::WorkflowError;
use crate::workflow::agent_runner::{AgentConfig, AgentResult, AgentRunner};

use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Compute median of a sorted slice.
fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let len = values.len();
    if len == 0 {
        return 0.0;
    }
    if len.is_multiple_of(2) {
        (values[len / 2 - 1] + values[len / 2]) / 2.0
    } else {
        values[len / 2]
    }
}

/// Compute range (max - min) as a simple variance proxy.
fn score_range(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    max - min
}

/// Select the run whose score is closest to the median for criteria_results.
/// If two runs are equidistant, select the one with higher score (optimistic tiebreak).
fn select_representative_run<'a>(
    all_scores: &'a [Vec<PersonaScore>],
    persona_name: &str,
    median_score: f64,
) -> Option<&'a PersonaScore> {
    all_scores
        .iter()
        .filter_map(|scores| scores.iter().find(|s| s.persona == persona_name))
        .min_by(|a, b| {
            let dist_a = (a.score - median_score).abs();
            let dist_b = (b.score - median_score).abs();
            dist_a
                .partial_cmp(&dist_b)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        })
}

/// Context for SAT execution — what the scoring engine needs.
pub struct SatContext {
    pub workspace_dir: PathBuf,
    pub project_dir: PathBuf,
    pub parent_run_id: String,
    pub config: SatConfig,
    pub test_command: String,
    pub code_diff: Option<String>,
    /// Agent settings for running the scoring agent (binary, args, timeout)
    pub agent_settings: Option<crate::config::AgentSettings>,
}

/// Result of SAT execution including the structured verdict and raw agent output.
pub struct SatOutput {
    pub result: SatRunResult,
    pub raw_output: String,
    pub test_result: Option<AgentResult>,
}

/// Run a single SAT pass: tests → agent scoring → parse scores.
async fn run_single_sat_pass(
    ctx: &SatContext,
    run_index: usize,
) -> Result<(Vec<PersonaScore>, AgentResult), WorkflowError> {
    let test_result = run_tests(&ctx.project_dir, &ctx.test_command).await?;
    let prompt = build_scoring_prompt(&ctx.config, &test_result, ctx.code_diff.as_deref());
    tracing::debug!(
        prompt_len = prompt.len(),
        code_diff_len = ctx.code_diff.as_ref().map(|d| d.len()).unwrap_or(0),
        "sat: built scoring prompt"
    );
    let timeout = ctx.config.timeout_secs;
    let settings = ctx.agent_settings.as_ref().cloned().unwrap_or_default();
    let runner = AgentRunner::new(AgentConfig::from_settings(
        &settings,
        ctx.workspace_dir.clone(),
    ));
    let agent_result = runner.run_simple(&prompt).await;

    let agent_result = match agent_result {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("Primary agent failed, trying fallback backend: {e}");
            let fallback_settings = crate::config::AgentSettings {
                backend: crate::config::AgentBackend::ClaudeCli,
                binary: "claude".into(),
                args: None,
                env: None,
                timeout_secs: timeout,
            };
            let fallback_runner = AgentRunner::new(AgentConfig::from_settings(
                &fallback_settings,
                ctx.workspace_dir.clone(),
            ));
            fallback_runner.run_simple(&prompt).await?
        }
    };

    tracing::info!(
        output_len = agent_result.output.len(),
        success = agent_result.success,
        "sat: agent scoring complete"
    );
    if agent_result.output.len() < 100 {
        tracing::warn!(
            output = %agent_result.output,
            "sat: agent output is suspiciously short"
        );
    }
    tracing::debug!(
        "===== SAT RAW OUTPUT ({} chars) =====",
        agent_result.output.len()
    );
    tracing::debug!(
        "{}",
        &agent_result.output[..agent_result.output.len().min(2000)]
    );
    tracing::debug!("===== END RAW OUTPUT =====");

    let persona_scores = parse_persona_scores(&agent_result.output, &ctx.config.personas);
    tracing::debug!(
        "DEBUG: parse_persona_scores returned {} scores:",
        persona_scores.len()
    );
    for ps in &persona_scores {
        let pass_count = ps.criteria_results.iter().filter(|c| c.passed).count();
        tracing::debug!(
            "  {} - {} passed, {} total, score={}",
            ps.persona,
            pass_count,
            ps.criteria_results.len(),
            ps.score
        );
    }
    let scores_with_index: Vec<PersonaScore> = persona_scores
        .into_iter()
        .map(|mut s| {
            s.run_index = Some(run_index);
            s
        })
        .collect();
    Ok((scores_with_index, test_result))
}

/// Run a multi-judge SAT pass: spawn N judges in parallel, collect results.
/// Each judge runs independently; failures are captured per-judge, not fatal.
/// Rate-limited to max 3 concurrent judges to prevent cost amplification.
async fn run_multi_judge_sat(
    ctx: &SatContext,
    judge_count: usize,
) -> Result<Vec<JudgeScore>, WorkflowError> {
    tracing::info!(
        judge_count = judge_count,
        "sat: starting multi-judge execution"
    );

    let semaphore = Arc::new(Semaphore::new(3));
    let mut handles = Vec::with_capacity(judge_count);

    for judge_id in 0..judge_count {
        let ctx_clone = SatContext {
            workspace_dir: ctx.workspace_dir.clone(),
            project_dir: ctx.project_dir.clone(),
            parent_run_id: format!("{}-judge-{}", ctx.parent_run_id, judge_id),
            config: ctx.config.clone(),
            test_command: ctx.test_command.clone(),
            code_diff: ctx.code_diff.clone(),
            agent_settings: ctx.agent_settings.clone(),
        };
        let sem = semaphore.clone();

        let handle: tokio::task::JoinHandle<Result<JudgeScore, WorkflowError>> =
            tokio::spawn(async move {
                let _permit = sem.acquire().await.map_err(|_| {
                    WorkflowError::Config("SAT judge semaphore closed unexpectedly".into())
                })?;
                match run_single_sat_pass(&ctx_clone, judge_id).await {
                    Ok((persona_scores, _test_result)) => Ok(JudgeScore {
                        judge_id,
                        persona_scores,
                        success: true,
                        error: None,
                    }),
                    Err(e) => {
                        tracing::warn!(
                            judge_id = judge_id,
                            error = %e,
                            "sat: judge failed"
                        );
                        Ok(JudgeScore {
                            judge_id,
                            persona_scores: Vec::new(),
                            success: false,
                            error: Some(e.to_string()),
                        })
                    }
                }
            });

        handles.push(handle);
    }

    let mut results = Vec::with_capacity(judge_count);
    for (i, handle) in handles.into_iter().enumerate() {
        let result = handle
            .await
            .map_err(|e| WorkflowError::AgentFailed(format!("judge {i} task panicked: {e}")))?;
        results.push(result?);
    }

    let success_count = results.iter().filter(|j| j.success).count();
    tracing::info!(
        success = success_count,
        total = judge_count,
        "sat: multi-judge execution complete"
    );

    Ok(results)
}

/// Compute consensus from multi-judge scores.
/// Median per persona across successful judges, disagreement detection, reliability.
fn compute_consensus(
    judge_scores: &[JudgeScore],
    personas: &[crate::config::SatPersona],
    threshold: f64,
) -> ConsensusResult {
    let successful: Vec<&JudgeScore> = judge_scores.iter().filter(|j| j.success).collect();
    let success_count = successful.len();

    // Compute median score per persona across successful judges
    let mut median_scores: Vec<PersonaScore> = Vec::new();
    let mut disagreements: Vec<Disagreement> = Vec::new();

    for persona in personas {
        let mut run_scores: Vec<f64> = successful
            .iter()
            .flat_map(|j| j.persona_scores.iter())
            .filter(|s| s.persona == persona.name)
            .map(|s| s.score)
            .collect();

        let med = median(&mut run_scores);
        let range = score_range(&run_scores);

        // Select representative run (closest to median)
        let all_persona_scores: Vec<Vec<PersonaScore>> = successful
            .iter()
            .map(|j| j.persona_scores.clone())
            .collect();
        let representative = select_representative_run(&all_persona_scores, &persona.name, med);

        median_scores.push(PersonaScore {
            persona: persona.name.clone(),
            score: med,
            observations: representative
                .map(|s| s.observations.clone())
                .unwrap_or_default(),
            run_index: Some(success_count),
            variance: Some(range),
            criteria_results: representative
                .map(|s| s.criteria_results.clone())
                .unwrap_or_default(),
        });

        // Detect disagreement
        if range > threshold {
            disagreements.push(Disagreement {
                persona: persona.name.clone(),
                score_range: (
                    run_scores.iter().cloned().fold(f64::INFINITY, f64::min),
                    run_scores.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                ),
                threshold_exceeded: true,
            });
        }
    }

    // Determine reliability
    let reliability = if success_count <= 1 {
        ConsensusReliability::InsufficientJudges
    } else if disagreements.is_empty() {
        ConsensusReliability::High
    } else if disagreements.len() <= personas.len() / 2 {
        ConsensusReliability::Medium
    } else {
        ConsensusReliability::Low
    };

    ConsensusResult {
        median_scores,
        judge_scores: judge_scores.to_vec(),
        disagreements,
        reliability,
    }
}

/// Execute SAT with ensemble scoring: N passes, median, blend, variance.
///
/// 1. Run SAT N times (default 3)
/// 2. Compute median score per persona across runs
/// 3. Compute variance (range) per persona
/// 4. Blend execution score with persona score
/// 5. Derive verdict: blended score must meet threshold AND tests must pass
pub async fn execute_sat(ctx: &SatContext) -> Result<SatOutput, WorkflowError> {
    tracing::info!(
        parent_run = %ctx.parent_run_id,
        personas = ctx.config.personas.len(),
        runs = ctx.config.runs,
        "sat: starting ensemble execution"
    );

    let multi_judge_enabled = ctx
        .config
        .judges
        .as_ref()
        .map(|j| j.enabled)
        .unwrap_or(false);
    let judge_count = ctx
        .config
        .judges
        .as_ref()
        .map(|j| j.judge_count)
        .unwrap_or(3);
    let consensus_threshold = ctx
        .config
        .judges
        .as_ref()
        .map(|j| j.consensus_threshold)
        .unwrap_or(15.0);

    let (median_scores, consensus, test_result) = if multi_judge_enabled {
        tracing::info!(judge_count = judge_count, "sat: multi-judge path enabled");

        let judge_scores = run_multi_judge_sat(ctx, judge_count).await?;
        let consensus_result =
            compute_consensus(&judge_scores, &ctx.config.personas, consensus_threshold);

        let successful_judges: Vec<&JudgeScore> =
            judge_scores.iter().filter(|j| j.success).collect();
        let _last_test_result = successful_judges
            .iter()
            .find_map(|_j| None as Option<AgentResult>);

        let test_result = run_tests(&ctx.project_dir, &ctx.test_command).await?;

        (
            consensus_result.median_scores.clone(),
            Some(consensus_result),
            test_result,
        )
    } else {
        tracing::info!("sat: single-judge path");

        let num_runs = ctx.config.runs.max(1);
        let mut all_scores: Vec<Vec<PersonaScore>> = Vec::with_capacity(num_runs);
        let mut last_test_result: Option<AgentResult> = None;

        for run_idx in 0..num_runs {
            let (scores, test_result) = run_single_sat_pass(ctx, run_idx).await?;
            last_test_result = Some(test_result);
            all_scores.push(scores);
        }

        let test_result = last_test_result.ok_or_else(|| {
            WorkflowError::Config(
                "SAT ensemble produced no test results (num_runs may be 0)".into(),
            )
        })?;

        let persona_count = ctx.config.personas.len();
        let mut median_scores = Vec::with_capacity(persona_count);

        for persona_idx in 0..persona_count {
            let persona_name = &ctx.config.personas[persona_idx].name;
            let mut run_scores: Vec<f64> = all_scores
                .iter()
                .filter_map(|scores| {
                    scores
                        .iter()
                        .find(|s| s.persona == *persona_name)
                        .map(|s| s.score)
                })
                .collect();

            let med = median(&mut run_scores);
            let var = score_range(&run_scores);

            let representative = select_representative_run(&all_scores, persona_name, med);

            median_scores.push(PersonaScore {
                persona: persona_name.clone(),
                score: med,
                observations: representative
                    .map(|s| s.observations.clone())
                    .unwrap_or_default(),
                run_index: Some(num_runs),
                variance: Some(var),
                criteria_results: representative
                    .map(|s| s.criteria_results.clone())
                    .unwrap_or_default(),
            });
        }

        (median_scores, None, test_result)
    };

    // Determine reliability
    let reliability = if let Some(ref c) = consensus {
        match &c.reliability {
            ConsensusReliability::High | ConsensusReliability::Medium => SatReliability::Reliable,
            ConsensusReliability::Low => SatReliability::Unreliable,
            ConsensusReliability::InsufficientJudges => SatReliability::SingleRun,
        }
    } else if ctx.config.runs == 1 {
        SatReliability::SingleRun
    } else {
        let max_variance = median_scores
            .iter()
            .filter_map(|s| s.variance)
            .fold(0.0f64, f64::max);
        if max_variance > ctx.config.variance_threshold {
            SatReliability::Unreliable
        } else {
            SatReliability::Reliable
        }
    };

    // Blend execution score with persona score
    let execution_score = if test_result.success { 100.0 } else { 0.0 };
    let avg_persona_score = if median_scores.is_empty() {
        0.0
    } else {
        // Weighted average using per-persona weights from config
        let total_weight: f64 = ctx.config.personas.iter().map(|p| p.weight).sum();
        if total_weight > 0.0 {
            let weighted_sum: f64 = median_scores
                .iter()
                .zip(ctx.config.personas.iter())
                .map(|(s, p)| s.score * p.weight)
                .sum();
            weighted_sum / total_weight
        } else {
            median_scores.iter().map(|s| s.score).sum::<f64>() / median_scores.len() as f64
        }
    };
    let blended_score = ctx.config.execution_weight * execution_score
        + ctx.config.persona_weight * avg_persona_score;

    // Verdict: blended score must meet threshold AND tests must pass
    let verdict = if test_result.success && blended_score >= ctx.config.threshold {
        SatVerdict::Pass
    } else {
        SatVerdict::Fail
    };

    let result = SatRunResult {
        verdict,
        persona_scores: median_scores,
        test_pass: if test_result.success { 1 } else { 0 },
        test_fail: if test_result.success { 0 } else { 1 },
        test_duration_ms: test_result.duration.as_millis() as u64,
        scenario_count: ctx.config.personas.len() as u32,
        threshold: ctx.config.threshold,
        reliability: Some(reliability),
        consensus,
        schema_version: 3,
    };

    tracing::info!(
        verdict = %result.verdict,
        blended_score = blended_score,
        reliability = ?reliability,
        "sat: ensemble execution complete"
    );

    Ok(SatOutput {
        result,
        raw_output: String::new(),
        test_result: Some(test_result),
    })
}

/// Build the PATH for test execution by inheriting from the current environment.
/// This replaces hardcoded home directory paths with proper PATH inheritance.
/// For CI needs, agents should set PATH before launching darq.
fn build_full_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| {
        // Fallback to common system paths if PATH is not set
        "/usr/local/bin:/usr/bin:/bin".to_string()
    })
}

/// Run the project's test command and capture output.
async fn run_tests(
    workspace_dir: &PathBuf,
    test_command: &str,
) -> Result<AgentResult, WorkflowError> {
    if test_command.is_empty() {
        return Err(WorkflowError::Config("test_command is empty".into()));
    }

    let start = std::time::Instant::now();
    let full_path = build_full_path();

    // Run test command through shell to support npm/pnpm scripts that use
    // shell operators (&&, ||, pipes) internally, and glob expansion.
    let output = tokio::process::Command::new("sh")
        .args(["-c", test_command])
        .current_dir(workspace_dir)
        .env("PATH", full_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await
        .map_err(|e| WorkflowError::AgentFailed(format!("test command failed to start: {e}")))?;
    let duration = start.elapsed();

    let success = output.status.success();
    let stdout_str = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr_str = String::from_utf8_lossy(&output.stderr).to_string();
    tracing::info!(
        exit_code = ?output.status.code(),
        success = success,
        stdout_len = stdout_str.len(),
        stderr_len = stderr_str.len(),
        workspace = %workspace_dir.display(),
        command = test_command,
        "sat: run_tests completed"
    );
    if !success {
        tracing::warn!(
            stderr_tail = %stderr_str.chars().rev().take(500).collect::<String>().chars().rev().collect::<String>(),
            "sat: test command failed"
        );
    }

    Ok(AgentResult {
        success,
        output: stdout_str,
        stderr: stderr_str,
        duration,
        dialogue_lines: Vec::new(),
        session_id: None,
        stop_reason: if output.status.success() {
            Some("end_turn".into())
        } else {
            Some(format!("exit_code_{:?}", output.status.code()))
        },
    })
}

/// Build the agent prompt for persona-based satisfaction scoring.
///
/// Uses binary PASS/FAIL rubric per criterion instead of a 0-100 score.
/// Includes code diff when available.
fn build_scoring_prompt(
    config: &SatConfig,
    test_result: &AgentResult,
    code_diff: Option<&str>,
) -> String {
    let mut prompt = String::from(
        "You are a code quality evaluator. Analyze the following test output \
         and code changes, then evaluate each satisfaction criterion as PASS or FAIL \
         from each persona's perspective.\n\n",
    );

    prompt.push_str("## Test Results\n");
    prompt.push_str(&format!("Success: {}\n", test_result.success));
    prompt.push_str(&format!(
        "Stop reason: {}\n",
        test_result.stop_reason.as_deref().unwrap_or("unknown")
    ));
    prompt.push_str(&format!("Duration: {:?}\n", test_result.duration));
    prompt.push_str("\n### Test Output\n```\n");
    let truncated = if test_result.output.len() > 4000 {
        format!(
            "{}...[truncated]",
            &test_result.output[..crate::safe_char_boundary(&test_result.output, 4000)]
        )
    } else {
        test_result.output.clone()
    };
    prompt.push_str(&truncated);
    prompt.push_str("\n```\n\n");

    if let Some(diff) = code_diff.filter(|d| !d.is_empty()) {
        let limit = config.diff_max_chars;
        if diff.len() > limit {
            prompt.push_str("## Code Diff\n```diff\n");
            prompt.push_str(&diff[..crate::safe_char_boundary(diff, limit)]);
            prompt.push_str("\n...[truncated]\n```\n\n");
        } else {
            prompt.push_str("## Code Diff\n```diff\n");
            prompt.push_str(diff);
            prompt.push_str("\n```\n\n");
        }
    }

    prompt.push_str("## Personas\n\n");
    for (p_idx, persona) in config.personas.iter().enumerate() {
        prompt.push_str(&format!("### Persona {}: {}\n", p_idx + 1, persona.name));
        prompt.push_str(&format!("Description: {}\n", persona.description));
        prompt.push_str(&format!(
            "Frustration threshold: {}\n",
            persona.frustration_threshold
        ));
        prompt.push_str(&format!("Technical level: {}\n", persona.technical_level));
        prompt.push_str("Evaluate each criterion as PASS or FAIL:\n");
        for (c_idx, criterion) in persona.satisfaction_criteria.iter().enumerate() {
            prompt.push_str(&format!("  {}. {}\n", c_idx + 1, criterion));
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "\n## Instructions\n\
         You MUST follow this EXACT output format. Do NOT use markdown, headings, or any other format.\n\
         For each persona, output EXACTLY:\n\n\
         PERSONA: <exact persona name>\n\
         CRITERION 1: PASS\n\
         EVIDENCE: <one-line justification>\n\
         CRITERION 2: FAIL\n\
         EVIDENCE: <one-line justification>\n\
         ...\n\n\
         Repeat for each persona. Use ONLY the words PASS or FAIL for verdicts.\n\
         Do NOT use markdown formatting (no ** or * around verdicts).\n\
         Do NOT use headings (no ### or ##).\n\
         Do NOT add extra text between criteria.\n\n\
         End with:\n\
         VERDICT: PASS|FAIL|INCONCLUSIVE",
    );

    prompt
}

/// Parse persona scores from agent output.
///
/// Extracts per-criterion PASS/FAIL verdicts and computes persona score
/// as (pass_count / total_criteria) * 100.0.
pub(crate) fn parse_persona_scores(output: &str, personas: &[SatPersona]) -> Vec<PersonaScore> {
    use crate::types::CriterionResult;

    let mut scores = Vec::new();

    for persona in personas {
        let mut criteria_results = Vec::new();
        let total_criteria = persona.satisfaction_criteria.len();

        // Find persona section - try multiple formats
        let persona_marker = format!("PERSONA: {}", persona.name);
        let heading_marker = format!(
            "### Persona {}:",
            personas
                .iter()
                .position(|p| p.name == persona.name)
                .map(|i| i + 1)
                .unwrap_or(0)
        );

        // Also try shortened name ("Junior Dev", "Senior Dev", "Maintainer")
        let short_name: String = persona
            .name
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let short_persona_marker = format!("PERSONA: {}", short_name);

        let start = output
            .find(&persona_marker)
            .or_else(|| output.find(&heading_marker))
            .or_else(|| output.find(&short_persona_marker));

        if let Some(start_pos) = start {
            let section = &output[start_pos..];
            let section_end = personas
                .iter()
                .skip_while(|p| p.name != persona.name)
                .nth(1)
                .and_then(|next_persona| {
                    let next_heading = format!(
                        "### Persona {}:",
                        personas
                            .iter()
                            .position(|p| p.name == next_persona.name)
                            .map(|i| i + 1)
                            .unwrap_or(0)
                    );
                    let next_persona_marker = format!("PERSONA: {}", next_persona.name);
                    section
                        .find(&next_persona_marker)
                        .or_else(|| section.find(&next_heading))
                })
                .map(|pos| start_pos + pos)
                .unwrap_or(output.len());

            let persona_section = &output[start_pos..section_end];

            // For each criterion, find the numbered line and look for PASS/FAIL
            for (c_idx, criterion_text) in persona.satisfaction_criteria.iter().enumerate() {
                let criterion_num = c_idx + 1;
                let mut found = false;

                for line in persona_section.lines() {
                    let line_lower = line.to_lowercase();

                    if line_lower.contains("criterion:") && line_lower.contains("| verdict:") {
                        let criterion_text_in_line = line
                            .split('|')
                            .next()
                            .and_then(|s| s.split(':').nth(1))
                            .map(|s| s.trim())
                            .unwrap_or("");

                        if criterion_text_in_line.to_lowercase() == criterion_text.to_lowercase()
                            || line_lower.contains(&criterion_text.to_lowercase())
                        {
                            let passed = extract_verdict_pipe(line);
                            let evidence = extract_evidence_pipe(line);
                            criteria_results.push(CriterionResult {
                                criterion: criterion_text.clone(),
                                passed,
                                evidence,
                            });
                            found = true;
                            break;
                        }
                    }

                    let has_num = line_lower
                        .contains(&format!("criterion {}", criterion_num).to_lowercase())
                        || line_lower
                            .contains(&format!("criterion {}:", criterion_num).to_lowercase())
                        || line_lower
                            .contains(&format!("criterion {}**", criterion_num).to_lowercase());

                    if has_num {
                        // Check for PASS/FAIL on THIS LINE only (not evidence)
                        // Format: "CRITERION N: PASS" or "CRITERION N: FAIL"
                        let line_lower = line.to_lowercase();

                        // Extract just the verdict part after the colon
                        let verdict_part = if let Some(colon_pos) = line_lower.find(':') {
                            &line_lower[colon_pos..]
                        } else {
                            &line_lower
                        };

                        // Check verdict: PASS must be followed by end/whitespace/newline
                        // FAIL must be followed by end/whitespace/newline
                        let has_pass = verdict_part.starts_with(": pass")
                            || verdict_part.starts_with(":pass")
                            || verdict_part.starts_with(": **pass**")
                            || verdict_part.starts_with(":  pass");

                        let has_fail = verdict_part.starts_with(": fail")
                            || verdict_part.starts_with(":fail")
                            || verdict_part.starts_with(": **fail**")
                            || verdict_part.starts_with(":  fail");

                        let has_inconclusive = verdict_part.contains("inconclusive");

                        let verdict = if has_inconclusive {
                            Some(false)
                        } else if has_pass && !has_fail {
                            Some(true)
                        } else if has_fail && !has_pass {
                            Some(false)
                        } else {
                            None
                        };

                        if let Some(v) = verdict {
                            // Extract evidence - find EVIDENCE line following this CRITERION line
                            let lines: Vec<&str> = persona_section.lines().collect();
                            let evidence = if let Some(idx) = lines.iter().position(|l| *l == line)
                            {
                                // Look at next lines for EVIDENCE
                                lines
                                    .iter()
                                    .skip(idx + 1)
                                    .take(3)
                                    .find(|l| l.to_lowercase().contains("evidence"))
                                    .map(|l| {
                                        if let Some(pos) = l.find(':') {
                                            l[pos + 1..]
                                                .trim()
                                                .chars()
                                                .take(150)
                                                .collect::<String>()
                                        } else {
                                            l.trim().chars().take(150).collect::<String>()
                                        }
                                    })
                                    .unwrap_or_else(|| "No evidence provided".to_string())
                            } else {
                                "No evidence provided".to_string()
                            };

                            tracing::debug!(
                                "DEBUG: pushing {} criterion {} as {}",
                                persona.name,
                                criterion_num,
                                if v { "PASS" } else { "FAIL" }
                            );
                            criteria_results.push(CriterionResult {
                                criterion: criterion_text.clone(),
                                passed: v,
                                evidence,
                            });
                            found = true;
                            break;
                        }
                    }
                }

                if !found {
                    let has_inconclusive = persona_section.to_lowercase().contains("inconclusive");
                    tracing::warn!(
                        persona = %persona.name,
                        criterion = %criterion_text,
                        "criterion not found in LLM response, has_inconclusive={}",
                        has_inconclusive
                    );
                    criteria_results.push(CriterionResult {
                        criterion: criterion_text.clone(),
                        passed: false,
                        evidence: "Criterion not evaluated".to_string(),
                    });
                }
            }

            let _observations = extract_observations(persona_section);
        } else {
            // Persona not found at all — all criteria default to FAIL
            tracing::warn!(
                persona = %persona.name,
                "persona block not found in LLM response, all criteria default to FAIL"
            );
            for criterion_text in &persona.satisfaction_criteria {
                criteria_results.push(CriterionResult {
                    criterion: criterion_text.clone(),
                    passed: false,
                    evidence: "Criterion not evaluated".to_string(),
                });
            }
        }

        // Compute score from criteria
        let pass_count = criteria_results.iter().filter(|c| c.passed).count();
        let score = if total_criteria > 0 {
            (pass_count as f64 / total_criteria as f64) * 100.0
        } else {
            0.0
        };

        scores.push(PersonaScore {
            persona: persona.name.clone(),
            score,
            observations: Vec::new(),
            run_index: None,
            variance: None,
            criteria_results,
        });
    }

    scores
}

/// Extract verdict from "CRITERION N: PASS|FAIL" pattern.
#[allow(dead_code)]
fn extract_verdict(line: &str) -> bool {
    let after_colon = line.split_once(':').map(|(_, rest)| rest).unwrap_or(line);
    let first_word = after_colon
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_uppercase();
    first_word.starts_with("PASS")
}

/// Extract evidence from line containing "EVIDENCE: ..."
#[allow(dead_code)]
fn extract_evidence(line: &str) -> String {
    if let Some(pos) = line.find("EVIDENCE:") {
        let evidence = line[pos + "EVIDENCE:".len()..].trim();
        if evidence.is_empty() {
            "No evidence provided".to_string()
        } else {
            evidence.lines().next().unwrap_or("").to_string()
        }
    } else {
        "No evidence provided".to_string()
    }
}

/// Extract verdict from pipe-delimited "VERDICT: PASS|FAIL" pattern.
fn extract_verdict_pipe(line: &str) -> bool {
    if let Some(pos) = line.find("VERDICT:") {
        let after = &line[pos + "VERDICT:".len()..];
        let verdict = after.split('|').next().unwrap_or("").trim().to_uppercase();
        verdict.starts_with("PASS")
    } else {
        false
    }
}

/// Extract evidence from pipe-delimited "EVIDENCE: ..." pattern.
fn extract_evidence_pipe(line: &str) -> String {
    if let Some(pos) = line.find("EVIDENCE:") {
        let after = &line[pos + "EVIDENCE:".len()..];
        // Take only up to the next | or newline
        let evidence = after.split(['|', '\n']).next().unwrap_or("").trim();
        if evidence.is_empty() {
            "No evidence provided".to_string()
        } else {
            evidence.to_string()
        }
    } else {
        "No evidence provided".to_string()
    }
}

/// Extract observations from persona section (legacy support).
fn extract_observations(section: &str) -> Vec<String> {
    let mut observations = Vec::new();
    if let Some(obs_start) = section.find("OBSERVATIONS:") {
        let obs_section = &section[obs_start..];
        for line in obs_section.lines().skip(1).take(5) {
            let trimmed = line.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("PERSONA:")
                && !trimmed.starts_with("SCORE:")
                && !trimmed.starts_with("CRITERION:")
                && !trimmed.starts_with("CRITERION ")
            {
                observations.push(trimmed.to_string());
            } else if trimmed.starts_with("PERSONA:") {
                break;
            }
        }
    }
    observations
}

/// Derive overall verdict from persona scores and threshold.
#[cfg(test)]
fn derive_verdict(scores: &[PersonaScore], threshold: f64) -> SatVerdict {
    if scores.is_empty() {
        return SatVerdict::Inconclusive;
    }

    let all_pass = scores.iter().all(|s| s.score >= threshold);

    if all_pass {
        SatVerdict::Pass
    } else {
        SatVerdict::Fail
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::CriterionResult;

    #[test]
    fn test_derive_verdict_all_pass() {
        let scores = vec![
            PersonaScore {
                persona: "A".into(),
                score: 80.0,
                observations: vec![],
                run_index: None,
                variance: None,
                criteria_results: vec![],
            },
            PersonaScore {
                persona: "B".into(),
                score: 75.0,
                observations: vec![],
                run_index: None,
                variance: None,
                criteria_results: vec![],
            },
        ];
        assert_eq!(derive_verdict(&scores, 70.0), SatVerdict::Pass);
    }

    #[test]
    fn test_derive_verdict_one_fail() {
        let scores = vec![
            PersonaScore {
                persona: "A".into(),
                score: 80.0,
                observations: vec![],
                run_index: None,
                variance: None,
                criteria_results: vec![],
            },
            PersonaScore {
                persona: "B".into(),
                score: 60.0,
                observations: vec![],
                run_index: None,
                variance: None,
                criteria_results: vec![],
            },
        ];
        assert_eq!(derive_verdict(&scores, 70.0), SatVerdict::Fail);
    }

    #[test]
    fn test_derive_verdict_empty() {
        assert_eq!(derive_verdict(&[], 70.0), SatVerdict::Inconclusive);
    }

    #[test]
    fn test_derive_verdict_exact_threshold() {
        let scores = vec![PersonaScore {
            persona: "A".into(),
            score: 70.0,
            observations: vec![],
            run_index: None,
            variance: None,
            criteria_results: vec![],
        }];
        assert_eq!(derive_verdict(&scores, 70.0), SatVerdict::Pass);
    }

    /// Verifies the new binary-rubric parser produces 0.0 for legacy SCORE format input,
    /// since the parser only recognises CRITERION N: PASS/FAIL lines.
    #[test]
    fn test_parse_persona_scores_old_format_yields_zero() {
        let output = "\
                PERSONA: Confused Newbie\n\
                SCORE: 85\n\
                OBSERVATIONS: Clear feedback provided\n\
                All labels readable\n\n\
                PERSONA: Power User\n\
                SCORE: 60\n\
                OBSERVATIONS: Missing keyboard shortcuts\n\n\
                VERDICT: FAIL";
        let personas = vec![
            SatPersona {
                name: "Confused Newbie".into(),
                description: "test".into(),
                satisfaction_criteria: vec![],
                behaviors: vec![],
                frustration_threshold: "low".into(),
                technical_level: "none".into(),
                weight: 1.0,
            },
            SatPersona {
                name: "Power User".into(),
                description: "test".into(),
                satisfaction_criteria: vec![],
                behaviors: vec![],
                frustration_threshold: "high".into(),
                technical_level: "advanced".into(),
                weight: 1.0,
            },
        ];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 2);
        assert_eq!(scores[0].persona, "Confused Newbie");
        assert_eq!(scores[0].score, 0.0);
        assert_eq!(scores[1].persona, "Power User");
        assert_eq!(scores[1].score, 0.0);
    }

    #[test]
    fn test_median_odd() {
        let mut values = vec![3.0, 1.0, 2.0];
        assert!((median(&mut values) - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_median_even() {
        let mut values = vec![1.0, 2.0, 3.0, 4.0];
        assert!((median(&mut values) - 2.5).abs() < f64::EPSILON);
    }

    #[test]
    fn test_score_range() {
        assert!((score_range(&[10.0, 30.0, 20.0]) - 20.0).abs() < f64::EPSILON);
        assert!((score_range(&[50.0]) - 0.0).abs() < f64::EPSILON);
        assert!((score_range(&[]) - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_ensemble_blend_passing_tests_high_persona() {
        let execution_weight: f64 = 0.6;
        let persona_weight: f64 = 0.4;
        let threshold: f64 = 70.0;
        let execution_score: f64 = 100.0;
        let avg_persona: f64 = 80.0;
        let blended = execution_weight * execution_score + persona_weight * avg_persona;
        assert!((blended - 92.0).abs() < f64::EPSILON);
        assert!(blended >= threshold);
    }

    #[test]
    fn test_ensemble_blend_failing_tests() {
        let execution_weight: f64 = 0.6;
        let persona_weight: f64 = 0.4;
        let threshold: f64 = 70.0;
        let execution_score: f64 = 0.0;
        let avg_persona: f64 = 90.0;
        let blended = execution_weight * execution_score + persona_weight * avg_persona;
        assert!((blended - 36.0).abs() < f64::EPSILON);
        assert!(blended < threshold);
    }

    #[test]
    fn test_ensemble_blend_low_persona_passing_tests() {
        let execution_weight: f64 = 0.6;
        let persona_weight: f64 = 0.4;
        let threshold: f64 = 70.0;
        let execution_score: f64 = 100.0;
        let avg_persona: f64 = 30.0;
        let blended = execution_weight * execution_score + persona_weight * avg_persona;
        assert!((blended - 72.0).abs() < f64::EPSILON);
        assert!(blended >= threshold);
    }

    #[test]
    fn test_ensemble_reliability_reliable() {
        let scores_run1 = [80.0f64, 75.0, 85.0];
        let scores_run2 = [82.0, 73.0, 83.0];
        let scores_run3 = [79.0, 76.0, 84.0];

        let mut medians = Vec::new();
        let mut variances = Vec::new();
        for i in 0..3 {
            let mut vals = vec![scores_run1[i], scores_run2[i], scores_run3[i]];
            medians.push(median(&mut vals));
            variances.push(score_range(&vals));
        }

        let max_var = variances.iter().cloned().fold(0.0f64, f64::max);
        assert!(max_var < 10.0);
        assert_eq!(max_var, 3.0);
    }

    #[test]
    fn test_ensemble_reliability_unreliable() {
        let scores_run1 = [90.0f64];
        let scores_run2 = [30.0];
        let scores_run3 = [85.0];

        let vals = vec![scores_run1[0], scores_run2[0], scores_run3[0]];
        let var = score_range(&vals);
        assert_eq!(var, 60.0);
        assert!(var > 10.0);
    }

    #[test]
    fn test_ensemble_reliability_single_run() {
        let num_runs = 1;
        let reliability = if num_runs == 1 {
            SatReliability::SingleRun
        } else {
            SatReliability::Reliable
        };
        assert_eq!(reliability, SatReliability::SingleRun);
    }

    #[test]
    fn test_ensemble_median_stability() {
        let mut vals_with_outlier = vec![80.0f64, 82.0, 10.0];
        let median_with_outlier = median(&mut vals_with_outlier);
        assert!((median_with_outlier - 80.0).abs() < f64::EPSILON);

        let mut vals_without_outlier = vec![80.0f64, 82.0, 78.0];
        let median_without_outlier = median(&mut vals_without_outlier);
        assert!((median_without_outlier - 80.0).abs() < f64::EPSILON);

        assert!((median_with_outlier - median_without_outlier).abs() < f64::EPSILON);
    }

    // ── Binary Rubric Parser Tests (SPEC-SAT-001) ──

    #[test]
    fn test_parse_binary_rubric_pass_fail_format() {
        let output = "\
            PERSONA: API Consumer\n\
            CRITERION 1: PASS\n\
            EVIDENCE: Naming follows conventions\n\
            CRITERION 2: FAIL\n\
            EVIDENCE: No error types visible\n\
            CRITERION 3: PASS\n\
            EVIDENCE: All tests green\n\n\
            PERSONA: Integration Engineer\n\
            CRITERION 1: PASS\n\
            EVIDENCE: Exports preserved\n\
            CRITERION 2: PASS\n\
            EVIDENCE: Tests pass\n\
            CRITERION 3: PASS\n\
            EVIDENCE: No breaking changes";
        let personas = vec![
            SatPersona {
                name: "API Consumer".into(),
                description: "test".into(),
                satisfaction_criteria: vec![
                    "Do public names follow conventions?".into(),
                    "Are error types present?".into(),
                    "Do tests show zero failures?".into(),
                ],
                behaviors: vec![],
                frustration_threshold: "medium".into(),
                technical_level: "intermediate".into(),
                weight: 1.0,
            },
            SatPersona {
                name: "Integration Engineer".into(),
                description: "test".into(),
                satisfaction_criteria: vec![
                    "Are exports preserved?".into(),
                    "Do tests pass?".into(),
                    "No breaking changes?".into(),
                ],
                behaviors: vec![],
                frustration_threshold: "high".into(),
                technical_level: "advanced".into(),
                weight: 1.0,
            },
        ];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 2);

        // API Consumer: 2/3 pass = 66.67%
        assert_eq!(scores[0].persona, "API Consumer");
        assert_eq!(scores[0].criteria_results.len(), 3);
        assert!(scores[0].criteria_results[0].passed);
        assert!(!scores[0].criteria_results[1].passed);
        assert!(scores[0].criteria_results[2].passed);
        assert!((scores[0].score - 66.66666666666667).abs() < 0.01);

        // Integration Engineer: 3/3 pass = 100%
        assert_eq!(scores[1].persona, "Integration Engineer");
        assert_eq!(scores[1].criteria_results.len(), 3);
        assert!(scores[1].criteria_results.iter().all(|c| c.passed));
        assert!((scores[1].score - 100.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_binary_rubric_case_insensitive() {
        let output = "\
            PERSONA: Test\n\
            CRITERION 1: pass\n\
            EVIDENCE: ok\n\
            CRITERION 2: Pass\n\
            EVIDENCE: ok\n\
            CRITERION 3: PASS\n\
            EVIDENCE: ok\n\
            CRITERION 4: fail\n\
            EVIDENCE: nope\n\
            CRITERION 5: Fail\n\
            EVIDENCE: nope";
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: (1..=5).map(|i| format!("Criterion {}?", i)).collect(),
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].criteria_results.len(), 5);
        assert!(scores[0].criteria_results[0].passed);
        assert!(scores[0].criteria_results[1].passed);
        assert!(scores[0].criteria_results[2].passed);
        assert!(!scores[0].criteria_results[3].passed);
        assert!(!scores[0].criteria_results[4].passed);
        assert!((scores[0].score - 60.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_binary_rubric_missing_criteria_defaults_fail() {
        let output = "\
            PERSONA: Test\n\
            CRITERION 1: PASS\n\
            EVIDENCE: ok";
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["First?".into(), "Second?".into(), "Third?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].criteria_results.len(), 3);
        assert!(scores[0].criteria_results[0].passed);
        assert!(!scores[0].criteria_results[1].passed);
        assert!(!scores[0].criteria_results[2].passed);
        assert_eq!(
            scores[0].criteria_results[1].evidence,
            "Criterion not evaluated"
        );
        assert!((scores[0].score - 33.33333333333333).abs() < 0.01);
    }

    #[test]
    fn test_parse_binary_rubric_missing_persona_defaults_all_fail() {
        let output = "PERSONA: Other\nCRITERION 1: PASS\nEVIDENCE: ok";
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["First?".into(), "Second?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].criteria_results.len(), 2);
        assert!(!scores[0].criteria_results[0].passed);
        assert!(!scores[0].criteria_results[1].passed);
        assert!((scores[0].score - 0.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_binary_rubric_empty_output() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["First?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores("", &personas);
        assert_eq!(scores.len(), 1);
        assert!(!scores[0].criteria_results[0].passed);
        assert!((scores[0].score - 0.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_binary_rubric_all_pass_yields_100() {
        let output = "\
            PERSONA: Test\n\
            CRITERION 1: PASS\n\
            EVIDENCE: ok\n\
            CRITERION 2: PASS\n\
            EVIDENCE: ok\n\
            CRITERION 3: PASS\n\
            EVIDENCE: ok\n\
            CRITERION 4: PASS\n\
            EVIDENCE: ok\n\
            CRITERION 5: PASS\n\
            EVIDENCE: ok";
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: (1..=5).map(|i| format!("C{}?", i)).collect(),
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores[0].score, 100.0);
        assert_eq!(scores[0].criteria_results.len(), 5);
    }

    #[test]
    fn test_criterion_result_serialization_roundtrip() {
        let result = CriterionResult {
            criterion: "Does it compile?".into(),
            passed: true,
            evidence: "Compilation succeeded".into(),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("Does it compile?"));
        assert!(json.contains("true"));
        assert!(json.contains("Compilation succeeded"));

        let roundtrip: CriterionResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.criterion, "Does it compile?");
        assert!(roundtrip.passed);
        assert_eq!(roundtrip.evidence, "Compilation succeeded");
    }

    #[test]
    fn test_persona_score_backward_compat_deserialize_old_format() {
        let old_json = r#"{
            "persona": "Test",
            "score": 80.0,
            "observations": ["ok"]
        }"#;
        let score: PersonaScore = serde_json::from_str(old_json).unwrap();
        assert_eq!(score.persona, "Test");
        assert_eq!(score.score, 80.0);
        assert!(score.criteria_results.is_empty());
    }

    #[test]
    fn test_sat_run_result_backward_compat_deserialize_old_format() {
        let old_json = r#"{
            "verdict": "pass",
            "persona_scores": [{"persona": "A", "score": 80.0, "observations": []}],
            "test_pass": 1,
            "test_fail": 0,
            "test_duration_ms": 1000,
            "scenario_count": 1,
            "threshold": 70.0
        }"#;
        let result: SatRunResult = serde_json::from_str(old_json).unwrap();
        assert_eq!(result.verdict, SatVerdict::Pass);
        assert_eq!(result.schema_version, 2);
        assert!(result.persona_scores[0].criteria_results.is_empty());
    }

    #[test]
    fn test_sat_run_result_schema_version_2_serializes() {
        let result = SatRunResult {
            verdict: SatVerdict::Pass,
            persona_scores: vec![PersonaScore {
                persona: "Test".into(),
                score: 100.0,
                observations: vec![],
                run_index: Some(3),
                variance: Some(0.0),
                criteria_results: vec![CriterionResult {
                    criterion: "Works?".into(),
                    passed: true,
                    evidence: "All green".into(),
                }],
            }],
            test_pass: 1,
            test_fail: 0,
            test_duration_ms: 500,
            scenario_count: 1,
            threshold: 70.0,
            reliability: Some(SatReliability::Reliable),
            consensus: None,
            schema_version: 2,
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"schema_version\":2"));
        assert!(json.contains("\"criteria_results\""));
        assert!(json.contains("\"passed\":true"));

        let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.schema_version, 2);
        assert_eq!(roundtrip.persona_scores[0].criteria_results.len(), 1);
    }

    #[test]
    fn test_select_representative_run_closest_to_median() {
        let run1 = vec![PersonaScore {
            persona: "Test".into(),
            score: 40.0,
            observations: vec!["run1".into()],
            run_index: Some(0),
            variance: None,
            criteria_results: vec![CriterionResult::new("C1", false, "bad")],
        }];
        let run2 = vec![PersonaScore {
            persona: "Test".into(),
            score: 60.0,
            observations: vec!["run2".into()],
            run_index: Some(1),
            variance: None,
            criteria_results: vec![CriterionResult::new("C1", true, "good")],
        }];
        let run3 = vec![PersonaScore {
            persona: "Test".into(),
            score: 80.0,
            observations: vec!["run3".into()],
            run_index: Some(2),
            variance: None,
            criteria_results: vec![CriterionResult::new("C1", true, "great")],
        }];

        let runs = [run1, run2, run3];
        let representative = select_representative_run(&runs, "Test", 60.0);
        assert!(representative.is_some());
        assert_eq!(representative.unwrap().score, 60.0);
        assert_eq!(representative.unwrap().observations[0], "run2");
    }

    #[test]
    fn test_select_representative_run_tiebreak_higher_score() {
        let run1 = vec![PersonaScore {
            persona: "Test".into(),
            score: 40.0,
            observations: vec!["low".into()],
            run_index: Some(0),
            variance: None,
            criteria_results: vec![],
        }];
        let run2 = vec![PersonaScore {
            persona: "Test".into(),
            score: 60.0,
            observations: vec!["high".into()],
            run_index: Some(1),
            variance: None,
            criteria_results: vec![],
        }];

        // Median = 50.0, both equidistant (10.0), should pick higher (60.0)
        let runs_tiebreak = [run1, run2];
        let representative = select_representative_run(&runs_tiebreak, "Test", 50.0);
        assert!(representative.is_some());
        assert_eq!(representative.unwrap().score, 60.0);
    }

    #[test]
    fn test_build_scoring_prompt_includes_code_diff() {
        let config = SatConfig::default();
        let test_result = AgentResult {
            success: true,
            output: "all tests pass".into(),
            stderr: String::new(),
            duration: std::time::Duration::from_secs(1),
            dialogue_lines: vec![],
            session_id: None,
            stop_reason: Some("end_turn".into()),
        };
        let diff = "+fn foo() {}\n-fn bar() {}";
        let prompt = build_scoring_prompt(&config, &test_result, Some(diff));

        assert!(prompt.contains("## Code Diff"));
        assert!(prompt.contains("+fn foo()"));
        assert!(prompt.contains("-fn bar()"));
        assert!(prompt.contains("PASS or FAIL"));
        assert!(!prompt.contains("SCORE: <0-100>"));
    }

    #[test]
    fn test_build_scoring_prompt_truncates_long_diff() {
        let config = SatConfig {
            diff_max_chars: 20,
            ..Default::default()
        };
        let test_result = AgentResult {
            success: true,
            output: "ok".into(),
            stderr: String::new(),
            duration: std::time::Duration::from_secs(1),
            dialogue_lines: vec![],
            session_id: None,
            stop_reason: Some("end_turn".into()),
        };
        let diff = "this is a very long diff that exceeds the limit";
        let prompt = build_scoring_prompt(&config, &test_result, Some(diff));

        assert!(prompt.contains("[truncated]"));
        assert!(prompt.contains("this is a very long"));
    }

    #[test]
    fn test_build_scoring_prompt_omits_empty_diff() {
        let config = SatConfig::default();
        let test_result = AgentResult {
            success: true,
            output: "ok".into(),
            stderr: String::new(),
            duration: std::time::Duration::from_secs(1),
            dialogue_lines: vec![],
            session_id: None,
            stop_reason: Some("end_turn".into()),
        };
        let prompt = build_scoring_prompt(&config, &test_result, Some(""));
        assert!(!prompt.contains("## Code Diff"));

        let prompt2 = build_scoring_prompt(&config, &test_result, None);
        assert!(!prompt2.contains("## Code Diff"));
    }

    #[test]
    fn test_extract_verdict_handles_variations() {
        assert!(extract_verdict("CRITERION 1: PASS"));
        assert!(extract_verdict("CRITERION 1: pass"));
        assert!(extract_verdict("CRITERION 1: Pass"));
        assert!(extract_verdict("CRITERION 1: PASSED"));
        assert!(!extract_verdict("CRITERION 1: FAIL"));
        assert!(!extract_verdict("CRITERION 1: fail"));
        assert!(!extract_verdict("CRITERION 1: Failed"));
    }

    #[test]
    fn test_extract_verdict_pipe_handles_variations() {
        assert!(extract_verdict_pipe("VERDICT: PASS | EVIDENCE: ok"));
        assert!(extract_verdict_pipe("VERDICT: pass | EVIDENCE: ok"));
        assert!(!extract_verdict_pipe("VERDICT: FAIL | EVIDENCE: no"));
        assert!(!extract_verdict_pipe("VERDICT: fail | EVIDENCE: no"));
    }

    #[test]
    fn test_parse_binary_rubric_pipe_format() {
        let output = "\
            PERSONA: Test\n\
            CRITERION: Does it compile? | VERDICT: PASS | EVIDENCE: No errors\n\
            CRITERION: Are tests green? | VERDICT: FAIL | EVIDENCE: 2 failures";
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Does it compile?".into(), "Are tests green?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];
        let scores = parse_persona_scores(output, &personas);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].criteria_results.len(), 2);
        assert!(scores[0].criteria_results[0].passed);
        assert!(!scores[0].criteria_results[1].passed);
        assert_eq!(scores[0].criteria_results[0].evidence, "No errors");
        assert_eq!(scores[0].criteria_results[1].evidence, "2 failures");
        assert!((scores[0].score - 50.0).abs() < 0.01);
    }

    // ── Multi-Judge Consensus Tests ──

    #[test]
    fn test_consensus_three_judges_agree() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 80.0,
                    observations: vec!["ok".into()],
                    run_index: Some(0),
                    variance: None,
                    criteria_results: vec![CriterionResult::new("Works?", true, "ok")],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 82.0,
                    observations: vec!["ok".into()],
                    run_index: Some(1),
                    variance: None,
                    criteria_results: vec![CriterionResult::new("Works?", true, "ok")],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 79.0,
                    observations: vec!["ok".into()],
                    run_index: Some(2),
                    variance: None,
                    criteria_results: vec![CriterionResult::new("Works?", true, "ok")],
                }],
                success: true,
                error: None,
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(consensus.median_scores.len(), 1);
        assert!((consensus.median_scores[0].score - 80.0).abs() < 0.01);
        assert!(consensus.disagreements.is_empty());
        assert_eq!(consensus.reliability, ConsensusReliability::High);
        assert_eq!(consensus.judge_scores.len(), 3);
    }

    #[test]
    fn test_consensus_disagreement_detected() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 90.0,
                    observations: vec![],
                    run_index: Some(0),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 20.0,
                    observations: vec![],
                    run_index: Some(1),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 85.0,
                    observations: vec![],
                    run_index: Some(2),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(consensus.disagreements.len(), 1);
        assert!(consensus.disagreements[0].threshold_exceeded);
        assert_eq!(consensus.reliability, ConsensusReliability::Low);
    }

    #[test]
    fn test_consensus_one_judge_fails_gracefully() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 80.0,
                    observations: vec![],
                    run_index: Some(0),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![],
                success: false,
                error: Some("agent timeout".into()),
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 82.0,
                    observations: vec![],
                    run_index: Some(2),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(consensus.median_scores.len(), 1);
        assert_eq!(consensus.judge_scores.len(), 3);
        assert!(!consensus.judge_scores[1].success);
        assert_eq!(consensus.reliability, ConsensusReliability::High);
    }

    #[test]
    fn test_consensus_all_judges_fail() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![],
                success: false,
                error: Some("error 1".into()),
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![],
                success: false,
                error: Some("error 2".into()),
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![],
                success: false,
                error: Some("error 3".into()),
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(consensus.median_scores.len(), 1);
        assert_eq!(consensus.median_scores[0].score, 0.0);
        assert_eq!(
            consensus.reliability,
            ConsensusReliability::InsufficientJudges
        );
    }

    #[test]
    fn test_consensus_single_successful_judge() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 80.0,
                    observations: vec![],
                    run_index: Some(0),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![],
                success: false,
                error: Some("timeout".into()),
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![],
                success: false,
                error: Some("timeout".into()),
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(
            consensus.reliability,
            ConsensusReliability::InsufficientJudges
        );
        assert!((consensus.median_scores[0].score - 80.0).abs() < 0.01);
    }

    #[test]
    fn test_consensus_median_with_even_judge_count() {
        let personas = vec![SatPersona {
            name: "Test".into(),
            description: "test".into(),
            satisfaction_criteria: vec!["Works?".into()],
            behaviors: vec![],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 68.0,
                    observations: vec![],
                    run_index: Some(0),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![PersonaScore {
                    persona: "Test".into(),
                    score: 72.0,
                    observations: vec![],
                    run_index: Some(1),
                    variance: None,
                    criteria_results: vec![],
                }],
                success: true,
                error: None,
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert!((consensus.median_scores[0].score - 70.0).abs() < 0.01);
        assert_eq!(consensus.reliability, ConsensusReliability::High);
    }

    #[test]
    fn test_consensus_partial_disagreement_medium_reliability() {
        let personas = vec![
            SatPersona {
                name: "A".into(),
                description: "test".into(),
                satisfaction_criteria: vec!["C1?".into()],
                behaviors: vec![],
                frustration_threshold: "medium".into(),
                technical_level: "intermediate".into(),
                weight: 1.0,
            },
            SatPersona {
                name: "B".into(),
                description: "test".into(),
                satisfaction_criteria: vec!["C2?".into()],
                behaviors: vec![],
                frustration_threshold: "medium".into(),
                technical_level: "intermediate".into(),
                weight: 1.0,
            },
            SatPersona {
                name: "C".into(),
                description: "test".into(),
                satisfaction_criteria: vec!["C3?".into()],
                behaviors: vec![],
                frustration_threshold: "medium".into(),
                technical_level: "intermediate".into(),
                weight: 1.0,
            },
        ];

        let judge_scores = vec![
            JudgeScore {
                judge_id: 0,
                persona_scores: vec![
                    PersonaScore {
                        persona: "A".into(),
                        score: 90.0,
                        observations: vec![],
                        run_index: Some(0),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "B".into(),
                        score: 80.0,
                        observations: vec![],
                        run_index: Some(0),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "C".into(),
                        score: 85.0,
                        observations: vec![],
                        run_index: Some(0),
                        variance: None,
                        criteria_results: vec![],
                    },
                ],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 1,
                persona_scores: vec![
                    PersonaScore {
                        persona: "A".into(),
                        score: 20.0,
                        observations: vec![],
                        run_index: Some(1),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "B".into(),
                        score: 82.0,
                        observations: vec![],
                        run_index: Some(1),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "C".into(),
                        score: 83.0,
                        observations: vec![],
                        run_index: Some(1),
                        variance: None,
                        criteria_results: vec![],
                    },
                ],
                success: true,
                error: None,
            },
            JudgeScore {
                judge_id: 2,
                persona_scores: vec![
                    PersonaScore {
                        persona: "A".into(),
                        score: 88.0,
                        observations: vec![],
                        run_index: Some(2),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "B".into(),
                        score: 79.0,
                        observations: vec![],
                        run_index: Some(2),
                        variance: None,
                        criteria_results: vec![],
                    },
                    PersonaScore {
                        persona: "C".into(),
                        score: 86.0,
                        observations: vec![],
                        run_index: Some(2),
                        variance: None,
                        criteria_results: vec![],
                    },
                ],
                success: true,
                error: None,
            },
        ];

        let consensus = compute_consensus(&judge_scores, &personas, 15.0);

        assert_eq!(consensus.disagreements.len(), 1);
        assert_eq!(consensus.disagreements[0].persona, "A");
        assert_eq!(consensus.reliability, ConsensusReliability::Medium);
    }

    #[test]
    fn test_consensus_result_serialization_roundtrip() {
        let consensus = ConsensusResult {
            median_scores: vec![PersonaScore {
                persona: "Test".into(),
                score: 80.0,
                observations: vec![],
                run_index: Some(2),
                variance: Some(3.0),
                criteria_results: vec![CriterionResult::new("Works?", true, "ok")],
            }],
            judge_scores: vec![JudgeScore {
                judge_id: 0,
                persona_scores: vec![],
                success: true,
                error: None,
            }],
            disagreements: vec![Disagreement {
                persona: "Test".into(),
                score_range: (20.0, 90.0),
                threshold_exceeded: true,
            }],
            reliability: ConsensusReliability::Medium,
        };

        let json = serde_json::to_string(&consensus).unwrap();
        assert!(json.contains("\"reliability\":\"medium\""));
        assert!(json.contains("\"threshold_exceeded\":true"));

        let roundtrip: ConsensusResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.reliability, ConsensusReliability::Medium);
        assert_eq!(roundtrip.disagreements.len(), 1);
    }

    #[test]
    fn test_sat_run_result_schema_version_3_with_consensus() {
        let consensus = ConsensusResult {
            median_scores: vec![PersonaScore {
                persona: "Test".into(),
                score: 80.0,
                observations: vec![],
                run_index: Some(3),
                variance: Some(2.0),
                criteria_results: vec![],
            }],
            judge_scores: vec![],
            disagreements: vec![],
            reliability: ConsensusReliability::High,
        };

        let result = SatRunResult {
            verdict: SatVerdict::Pass,
            persona_scores: consensus.median_scores.clone(),
            test_pass: 1,
            test_fail: 0,
            test_duration_ms: 500,
            scenario_count: 1,
            threshold: 70.0,
            reliability: Some(SatReliability::Reliable),
            consensus: Some(consensus),
            schema_version: 3,
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"schema_version\":3"));
        assert!(json.contains("\"consensus\""));

        let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.schema_version, 3);
        assert!(roundtrip.consensus.is_some());
        assert_eq!(
            roundtrip.consensus.unwrap().reliability,
            ConsensusReliability::High
        );
    }
}
