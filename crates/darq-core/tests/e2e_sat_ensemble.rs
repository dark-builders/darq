//! End-to-end tests for Phase 1.5 SAT ensemble scoring.
//!
//! Uses a mock SAT scoring agent (Python) that speaks ACP JSON-RPC 2.0
//! and responds with persona scores in the binary rubric format darq expects.
//!
//! Tests the full ensemble flow: N passes -> median -> blend -> verdict -> reliability.
//!
//! Requires Python 3 on PATH.
//!
//! NOTE: These tests are ignored by default because the mock agent requires
//! a raw (no-backend-args) spawn mode that conflicts with the AgentBackend
//! dispatch system. To run manually: `cargo test -- --ignored`

use std::path::PathBuf;

use darq_core::config::SatPersona;
use darq_core::types::{CriterionResult, PersonaScore, SatReliability, SatRunResult, SatVerdict};

/// Path to the mock SAT agent script.
fn mock_sat_agent_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .join("tests")
        .join("mock_sat_agent.py")
}

/// Helper to create a test persona.
fn test_persona(name: &str) -> SatPersona {
    SatPersona {
        name: name.into(),
        description: "Test persona".into(),
        satisfaction_criteria: vec!["Works correctly".into()],
        behaviors: vec!["Tests things".into()],
        frustration_threshold: "medium".into(),
        technical_level: "intermediate".into(),
        weight: 1.0,
    }
}

// -- E2E: Mock Agent Lifecycle --

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_mock_sat_agent_responds() {
    use darq_core::workflow::agent_runner::{AgentConfig, AgentRunner};

    let config = AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![mock_sat_agent_path().to_string_lossy().to_string()],
        timeout_secs: 10,
        ..Default::default()
    };

    let runner = AgentRunner::new(config);
    let prompt = r#"You are a UX satisfaction evaluator using binary rubric scoring.

## Personas

### API Consumer
Description: Developer using the API
Frustration threshold: medium
Technical level: intermediate
Satisfaction criteria:
- API is discoverable

## Instructions
For each persona, evaluate each satisfaction criterion as PASS or FAIL.
Use the format:
PERSONA: <name>
CRITERION 1: PASS|FAIL
EVIDENCE: <one line>
"#;

    let result = runner
        .run_simple(prompt)
        .await
        .expect("mock agent should respond");

    println!("=== Mock SAT Agent Response ===");
    println!("success: {}", result.success);
    println!("stop_reason: {:?}", result.stop_reason);
    println!("output: {}", result.output);
    println!("stderr: {}", result.stderr);

    assert!(result.success, "mock agent should succeed");
    assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));
    // Mock agent responds with PERSONA/CRITERION/EVIDENCE/VERDICT format
    assert!(result.output.contains("PERSONA:"));
    assert!(result.output.contains("CRITERION"));
    assert!(result.output.contains("VERDICT: PASS"));
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_mock_sat_agent_with_variance() {
    use darq_core::workflow::agent_runner::{AgentConfig, AgentRunner};

    let config = AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![
            mock_sat_agent_path().to_string_lossy().to_string(),
            "--variance=20".into(),
        ],
        timeout_secs: 10,
        ..Default::default()
    };

    let prompt = r#"## Personas

### Test Persona
Description: Test
Frustration threshold: medium
Technical level: intermediate
Satisfaction criteria:
- Works
- Is fast
- Is reliable

## Instructions
Evaluate each criterion as PASS or FAIL.
"#;

    let mut scores = Vec::new();
    for _ in 0..3 {
        let runner = AgentRunner::new(config.clone());
        let result = runner.run_simple(prompt).await.unwrap();
        assert!(result.success);

        // Count PASS vs FAIL criteria to derive score
        let mut pass_count = 0u32;
        let mut total_count = 0u32;
        for line in result.output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("CRITERION") && trimmed.contains(':') {
                total_count += 1;
                if trimmed.contains("PASS") {
                    pass_count += 1;
                }
            }
        }
        if total_count > 0 {
            scores.push((pass_count as f64 / total_count as f64) * 100.0);
        }
    }

    // With variance=20, scores should differ across runs (some criteria randomly flipped)
    assert_eq!(scores.len(), 3);
    let min = scores.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = scores.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let range = max - min;
    assert!(
        range > 0.0,
        "scores should vary with --variance=20, got range={range}"
    );
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_mock_sat_agent_fail_verdict() {
    use darq_core::workflow::agent_runner::{AgentConfig, AgentRunner};

    let config = AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![
            mock_sat_agent_path().to_string_lossy().to_string(),
            "--fail".into(),
        ],
        timeout_secs: 10,
        ..Default::default()
    };

    let prompt =
        "## Personas\n\n### Test\n\n## Instructions\nEvaluate each criterion as PASS or FAIL.\n";

    let runner = AgentRunner::new(config);
    let result = runner.run_simple(prompt).await.unwrap();

    assert!(result.success); // Agent itself succeeds
    assert!(result.output.contains("VERDICT: FAIL"));
}

// -- E2E: Ensemble Scoring Pipeline --

/// Parse persona scores from agent output using binary rubric format
/// (mirrors sat.rs logic for e2e testing).
fn parse_scores(output: &str, personas: &[SatPersona]) -> Vec<PersonaScore> {
    let mut scores = Vec::new();
    for persona in personas {
        let mut criteria_results = Vec::new();

        let persona_marker = format!("PERSONA: {}", persona.name);
        if let Some(start) = output.find(&persona_marker) {
            let section = &output[start..];
            // Find the end of this persona's section (next PERSONA: or end of string)
            let section_end = section[1..]
                .find("PERSONA:")
                .map(|p| p + 1)
                .unwrap_or(section.len());
            let persona_section = &section[..section_end];

            for line in persona_section.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("CRITERION") && trimmed.contains(':') {
                    let passed = trimmed.contains("PASS");
                    // Look ahead for EVIDENCE line
                    let evidence = persona_section
                        .lines()
                        .skip_while(|l| l.trim() != trimmed)
                        .nth(1)
                        .and_then(|l| l.trim().strip_prefix("EVIDENCE:"))
                        .map(|e| e.trim().to_string())
                        .unwrap_or_default();

                    criteria_results.push(CriterionResult {
                        criterion: format!("criterion_{}", criteria_results.len() + 1),
                        passed,
                        evidence,
                    });
                }
            }
        }

        let pass_count = criteria_results.iter().filter(|c| c.passed).count() as f64;
        let total = criteria_results.len() as f64;
        let score = if total > 0.0 {
            (pass_count / total) * 100.0
        } else {
            0.0
        };

        scores.push(PersonaScore {
            persona: persona.name.clone(),
            score,
            observations: vec![],
            run_index: None,
            variance: None,
            criteria_results,
        });
    }
    scores
}

#[test]
fn e2e_ensemble_scoring_from_mock_agent_output() {
    let personas = vec![
        test_persona("API Consumer"),
        test_persona("Integration Engineer"),
        test_persona("Maintainer"),
    ];

    // Simulate 3 runs of mock agent output with binary rubric format.
    // Each persona has 1 criterion (matching test_persona which has 1 criterion: "Works correctly").
    // All criteria PASS across all runs.
    let run_outputs = [
        "PERSONA: API Consumer\nCRITERION 1: PASS\nEVIDENCE: Good API design\n\nPERSONA: Integration Engineer\nCRITERION 1: PASS\nEVIDENCE: Clean interfaces\n\nPERSONA: Maintainer\nCRITERION 1: PASS\nEVIDENCE: Well structured\n\nVERDICT: PASS",
        "PERSONA: API Consumer\nCRITERION 1: PASS\nEVIDENCE: Good API design\n\nPERSONA: Integration Engineer\nCRITERION 1: PASS\nEVIDENCE: Clean interfaces\n\nPERSONA: Maintainer\nCRITERION 1: PASS\nEVIDENCE: Well structured\n\nVERDICT: PASS",
        "PERSONA: API Consumer\nCRITERION 1: PASS\nEVIDENCE: Good API design\n\nPERSONA: Integration Engineer\nCRITERION 1: PASS\nEVIDENCE: Clean interfaces\n\nPERSONA: Maintainer\nCRITERION 1: PASS\nEVIDENCE: Well structured\n\nVERDICT: PASS",
    ];

    // Parse scores from each run
    let all_scores: Vec<Vec<PersonaScore>> = run_outputs
        .iter()
        .map(|output| parse_scores(output, &personas))
        .collect();

    assert_eq!(all_scores.len(), 3);
    for scores in &all_scores {
        assert_eq!(scores.len(), 3);
    }

    // Compute medians (mirroring execute_sat logic)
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

    fn score_range(values: &[f64]) -> f64 {
        if values.is_empty() {
            return 0.0;
        }
        let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        max - min
    }

    let persona_names = ["API Consumer", "Integration Engineer", "Maintainer"];
    let mut medians = Vec::new();
    let mut variances = Vec::new();

    for name in &persona_names {
        let mut run_scores: Vec<f64> = all_scores
            .iter()
            .filter_map(|scores| scores.iter().find(|s| s.persona == *name))
            .map(|s| s.score)
            .collect();

        medians.push(median(&mut run_scores));
        variances.push(score_range(&run_scores));
    }

    // Verify medians: all 100.0 for single-criterion all-pass
    assert!((medians[0] - 100.0).abs() < f64::EPSILON); // [100, 100, 100] -> 100
    assert!((medians[1] - 100.0).abs() < f64::EPSILON); // [100, 100, 100] -> 100
    assert!((medians[2] - 100.0).abs() < f64::EPSILON); // [100, 100, 100] -> 100

    // Verify zero variance
    let max_var = variances.iter().cloned().fold(0.0f64, f64::max);
    assert!(
        max_var < f64::EPSILON,
        "variance should be zero for identical scores"
    );

    // Blended score: 0.6 * 100 + 0.4 * 100 = 100.0
    let avg_persona: f64 = medians.iter().sum::<f64>() / medians.len() as f64;
    let blended: f64 = 0.6 * 100.0 + 0.4 * avg_persona;
    assert!((blended - 100.0).abs() < f64::EPSILON);
    assert!(blended >= 70.0);
}

#[test]
fn e2e_ensemble_scoring_unreliable_verdict() {
    let personas = vec![test_persona("API Consumer")];

    // Vary pass/fail across runs:
    // Run 1: PASS (100), Run 2: FAIL (0), Run 3: PASS (100)
    let run_outputs = [
        "PERSONA: API Consumer\nCRITERION 1: PASS\nEVIDENCE: Great\n\nVERDICT: PASS",
        "PERSONA: API Consumer\nCRITERION 1: FAIL\nEVIDENCE: Terrible\n\nVERDICT: FAIL",
        "PERSONA: API Consumer\nCRITERION 1: PASS\nEVIDENCE: Great\n\nVERDICT: PASS",
    ];

    let all_scores: Vec<Vec<PersonaScore>> = run_outputs
        .iter()
        .map(|output| parse_scores(output, &personas))
        .collect();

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

    fn score_range(values: &[f64]) -> f64 {
        if values.is_empty() {
            return 0.0;
        }
        let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        max - min
    }

    let mut run_scores: Vec<f64> = all_scores
        .iter()
        .filter_map(|scores| scores.iter().find(|s| s.persona == "API Consumer"))
        .map(|s| s.score)
        .collect();

    let med = median(&mut run_scores);
    let var = score_range(&run_scores);

    assert!((med - 100.0).abs() < f64::EPSILON); // [0, 100, 100] -> 100
    assert!((var - 100.0).abs() < f64::EPSILON); // 100 - 0 = 100

    let reliability = if var > 10.0 {
        SatReliability::Unreliable
    } else {
        SatReliability::Reliable
    };
    assert_eq!(reliability, SatReliability::Unreliable);
}

#[test]
fn e2e_sat_result_with_reliability_roundtrip() {
    let result = SatRunResult {
        verdict: SatVerdict::Pass,
        persona_scores: vec![
            PersonaScore {
                persona: "API Consumer".into(),
                score: 85.0,
                observations: vec!["Clear API design".into(), "Good error messages".into()],
                run_index: Some(3),
                variance: Some(2.0),
                criteria_results: vec![CriterionResult {
                    criterion: "Works correctly".into(),
                    passed: true,
                    evidence: "API is discoverable and well-documented".into(),
                }],
            },
            PersonaScore {
                persona: "Integration Engineer".into(),
                score: 80.0,
                observations: vec!["Clean interfaces".into()],
                run_index: Some(3),
                variance: Some(4.0),
                criteria_results: vec![CriterionResult {
                    criterion: "Works correctly".into(),
                    passed: true,
                    evidence: "Interfaces are clean and well-typed".into(),
                }],
            },
        ],
        test_pass: 1,
        test_fail: 0,
        test_duration_ms: 1200,
        scenario_count: 2,
        threshold: 70.0,
        reliability: Some(SatReliability::Reliable),
        consensus: None,
        schema_version: 2,
    };

    let json = serde_json::to_string_pretty(&result).unwrap();
    assert!(json.contains("\"reliability\": \"reliable\""));
    assert!(json.contains("\"variance\": 2.0"));
    assert!(json.contains("\"run_index\": 3"));

    let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip.verdict, SatVerdict::Pass);
    assert_eq!(roundtrip.persona_scores.len(), 2);
    assert_eq!(roundtrip.reliability, Some(SatReliability::Reliable));
    assert_eq!(roundtrip.persona_scores[0].variance, Some(2.0));
    assert_eq!(roundtrip.persona_scores[1].variance, Some(4.0));

    // Verify criteria_results round-trip
    assert_eq!(roundtrip.persona_scores[0].criteria_results.len(), 1);
    assert!(roundtrip.persona_scores[0].criteria_results[0].passed);
    assert_eq!(
        roundtrip.persona_scores[0].criteria_results[0].criterion,
        "Works correctly"
    );
}
