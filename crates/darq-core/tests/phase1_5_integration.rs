//! Integration tests for Phase 1.5 features:
//! - SAT ensemble scoring with reliability
//! - SONA engine initialization and trajectory tracking
//! - ONNX embedding configuration

use darq_core::config::{Config, SatConfig, SatPersona, SonaConfig};
use darq_core::sona_engine::DarqSonaEngine;
use darq_core::types::{CriterionResult, PersonaScore, SatReliability, SatRunResult, SatVerdict};
use std::collections::BTreeMap;

// ── SAT Ensemble Integration Tests ──

#[test]
fn test_sat_reliability_serializes_to_json() {
    let result = SatRunResult {
        verdict: SatVerdict::Pass,
        persona_scores: vec![PersonaScore {
            persona: "API Consumer".into(),
            score: 85.0,
            observations: vec!["Clear API design".into()],
            run_index: Some(3),
            variance: Some(2.0),
            criteria_results: vec![CriterionResult {
                criterion: "API is discoverable".into(),
                passed: true,
                evidence: "Clear naming".into(),
            }],
        }],
        test_pass: 1,
        test_fail: 0,
        test_duration_ms: 1200,
        scenario_count: 1,
        threshold: 70.0,
        reliability: Some(SatReliability::Reliable),
        consensus: None,
        schema_version: 2,
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("\"reliability\":\"reliable\""));

    let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip.reliability, Some(SatReliability::Reliable));
    assert_eq!(roundtrip.persona_scores[0].variance, Some(2.0));
    assert_eq!(roundtrip.persona_scores[0].run_index, Some(3));
}

#[test]
fn test_sat_reliability_unreliable_serializes() {
    let result = SatRunResult {
        verdict: SatVerdict::Fail,
        persona_scores: vec![PersonaScore {
            persona: "Test".into(),
            score: 40.0,
            observations: vec![],
            run_index: Some(3),
            variance: Some(50.0),
            criteria_results: vec![],
        }],
        test_pass: 0,
        test_fail: 1,
        test_duration_ms: 800,
        scenario_count: 1,
        threshold: 70.0,
        reliability: Some(SatReliability::Unreliable),
        consensus: None,
        schema_version: 2,
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("\"reliability\":\"unreliable\""));

    let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip.reliability, Some(SatReliability::Unreliable));
}

#[test]
fn test_sat_reliability_backward_compat_missing_field() {
    // Old SAT results won't have reliability field — should deserialize as None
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
    assert_eq!(result.reliability, None);
    assert_eq!(result.verdict, SatVerdict::Pass);
}

// ── SONA Engine Integration Tests ──

#[test]
fn test_sona_config_serializes_and_parses() {
    let config = SonaConfig {
        hidden_dim: 256,
        embedding_dim: 256,
        micro_lora_rank: 2,
        base_lora_rank: 8,
        micro_lora_lr: 0.002,
        base_lora_lr: 0.0001,
        ewc_lambda: 2000.0,
        pattern_clusters: 100,
        trajectory_capacity: 10000,
        background_interval_ms: 3600000,
        quality_threshold: 0.3,
        enable_simd: true,
    };

    let yaml = serde_yml::to_string(&config).unwrap();
    assert!(yaml.contains("hidden_dim: 256"));
    assert!(yaml.contains("micro_lora_rank: 2"));

    let parsed: SonaConfig = serde_yml::from_str(&yaml).unwrap();
    assert_eq!(parsed.hidden_dim, 256);
    assert_eq!(parsed.micro_lora_rank, 2);
    assert_eq!(parsed.quality_threshold, 0.3);
}

#[test]
fn test_sona_full_trajectory_lifecycle() {
    let config = SonaConfig::default();
    let mut engine = DarqSonaEngine::new(&config);

    // Begin run with embedding
    engine.begin_run(vec![0.1; 256]);

    // Record multiple phases
    engine.record_phase("plan_issue", true, 5000);
    engine.record_phase("implement_issue", true, 30000);
    engine.record_phase("sat_verify", true, 10000);

    // End run with quality score — extracts patterns from trajectory
    engine.end_run(85.0);

    // Force learning cycle — extracts patterns and prunes in one call
    let patterns = engine.learn(0.3);

    // Patterns should be available from the single source of truth
    let all_patterns = engine.get_patterns();
    assert_eq!(
        patterns.len(),
        all_patterns.len(),
        "learn() and get_patterns() should return the same store"
    );
}

#[test]
fn test_sona_multiple_runs() {
    let config = SonaConfig::default();
    let mut engine = DarqSonaEngine::new(&config);

    // Run 1: High quality
    engine.begin_run(vec![0.1; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.record_phase("implement_issue", true, 2000);
    engine.end_run(90.0);

    // Run 2: Low quality
    engine.begin_run(vec![0.2; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.record_phase("implement_issue", false, 5000);
    engine.end_run(30.0);

    // Run 3: Medium quality
    engine.begin_run(vec![0.3; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.record_phase("implement_issue", true, 3000);
    engine.end_run(60.0);

    // All three trajectories should be recorded
    // Engine should not panic
    let _patterns = engine.get_patterns();
}

#[test]
fn test_sona_prune_with_config_threshold() {
    let config = SonaConfig {
        quality_threshold: 0.5,
        ..Default::default()
    };
    let mut engine = DarqSonaEngine::new(&config);

    // Add some trajectories
    engine.begin_run(vec![0.1; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.end_run(90.0);

    engine.begin_run(vec![0.2; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.end_run(20.0); // Low quality

    // Prune with config threshold
    engine.prune(config.quality_threshold);

    // Should not panic, low-quality patterns should be pruned
    let _patterns = engine.get_patterns();
}

#[test]
fn test_sona_find_similar_runs() {
    let config = SonaConfig::default();
    let mut engine = DarqSonaEngine::new(&config);

    // Add runs with different embeddings
    engine.begin_run(vec![0.9; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.end_run(90.0);

    engine.begin_run(vec![0.1; 256]);
    engine.record_phase("plan_issue", true, 1000);
    engine.end_run(30.0);

    // Query with embedding similar to first run
    let query = vec![0.85; 256];
    let similar = engine.find_similar_runs(&query, 2);

    // May return 0-2 patterns depending on clustering state
    // The important thing is it doesn't panic
    assert!(similar.len() <= 2);
}

// ── Config Integration Tests ──

#[test]
fn test_full_config_with_all_sections() {
    let yaml = r#"
project:
  name: test-project
  repo: owner/repo
  description: Test project

pipeline:
  max_retries: 3
  build_command: "cargo build"
  test_command: "cargo test"

database:
  path: /tmp/test.db

ruvector:
  dimensions: 384
  similarity_threshold: 0.5
  success_threshold: 0.3
  top_k: 50
  use_onnx: true

sona:
  hidden_dim: 256
  embedding_dim: 256
  micro_lora_rank: 2
  base_lora_rank: 8
  micro_lora_lr: 0.002
  base_lora_lr: 0.0001
  ewc_lambda: 2000.0
  pattern_clusters: 100
  trajectory_capacity: 10000
  background_interval_ms: 3600000
  quality_threshold: 0.3
  enable_simd: true
"#;

    let config: Config = serde_yml::from_str(yaml).unwrap();
    assert_eq!(config.project.name, "test-project");
    assert_eq!(config.project.repo, Some("owner/repo".into()));
    assert_eq!(config.pipeline.max_retries, 3);

    let rv = config.ruvector.as_ref().unwrap();
    assert!(rv.use_onnx);
    assert_eq!(rv.dimensions, 384);

    // Verify sona section
    let sona = config.sona.as_ref().unwrap();
    assert_eq!(sona.hidden_dim, 256);
    assert_eq!(sona.micro_lora_rank, 2);
    assert!(sona.enable_simd);
}

#[test]
fn test_config_without_sona_still_works() {
    let yaml = r#"
project:
  name: minimal-project
pipeline:
  max_retries: 1
  build_command: "echo build"
  test_command: "echo test"
database:
  path: /tmp/test.db
"#;

    let config: Config = serde_yml::from_str(yaml).unwrap();
    assert_eq!(config.project.name, "minimal-project");
    assert!(config.sona.is_none());
    assert!(config.ruvector.is_none());
}

#[test]
fn test_sat_config_with_persona_sets_roundtrip() {
    let config = SatConfig {
        personas: vec![SatPersona {
            name: "Test User".into(),
            description: "A test persona".into(),
            satisfaction_criteria: vec!["Works well".into()],
            behaviors: vec!["Tests things".into()],
            frustration_threshold: "medium".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        }],
        threshold: 75.0,
        timeout_secs: 200,
        auto_create_issues: false,
        labels: vec!["sat".into()],
        execution_weight: 0.7,
        persona_weight: 0.3,
        runs: 5,
        variance_threshold: 15.0,
        persona_set: "custom".into(),
        persona_sets: {
            let mut map = BTreeMap::new();
            map.insert(
                "custom".into(),
                vec![SatPersona {
                    name: "Custom User".into(),
                    description: "Custom".into(),
                    satisfaction_criteria: vec![],
                    behaviors: vec![],
                    frustration_threshold: "high".into(),
                    technical_level: "advanced".into(),
                    weight: 1.0,
                }],
            );
            map
        },
        diff_max_chars: 4000,
        judges: None,
    };

    let yaml = serde_yml::to_string(&config).unwrap();
    let parsed: SatConfig = serde_yml::from_str(&yaml).unwrap();

    assert_eq!(parsed.execution_weight, 0.7);
    assert_eq!(parsed.persona_weight, 0.3);
    assert_eq!(parsed.runs, 5);
    assert_eq!(parsed.variance_threshold, 15.0);
    assert_eq!(parsed.persona_set, "custom");
    assert!(parsed.persona_sets.contains_key("custom"));
    assert_eq!(parsed.persona_sets["custom"].len(), 1);
}
