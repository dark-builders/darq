//! SONA engine wrappers for darq.
//!
//! Wraps ruvector-sona's SonaEngine + ReasoningBank into a single
//! darq-specific interface. The ReasoningBank is the single source
//! of truth for trajectory storage, pattern extraction, pruning,
//! and similarity search. SonaEngine handles LoRA learning separately.
//!
//! Pattern extraction is done only in learn() to avoid duplicate growth
//! from ReasoningBank::extract_patterns() which appends without clearing.
//!
//! Quality threshold pruning in learn() is done by filtering extracted
//! patterns directly, since ReasoningBank::prune_patterns() uses age-based
//! pruning which doesn't work on freshly extracted patterns (age = 0).

use ruvector_sona::{
    engine::SonaEngine,
    reasoning_bank::{PatternConfig, ReasoningBank},
    trajectory::TrajectoryBuilder,
    types::{LearnedPattern, QueryTrajectory, SonaConfig as SonaSonaConfig},
};

use crate::config::SonaConfig;

/// Shared reference to a SONA engine, safe for concurrent access across workflows.
pub type SonaEngineRef = std::sync::Arc<std::sync::Mutex<DarqSonaEngine>>;

/// darq-specific wrapper around SONA + ReasoningBank.
///
/// The ReasoningBank is the single source of truth for:
/// - Trajectory storage (add_trajectory)
/// - Pattern extraction (extract_patterns — called only in learn())
/// - Similarity search (find_similar)
/// - Pruning (prune_patterns)
///
/// SonaEngine handles LoRA weight adaptation separately.
///
/// We store our own copy of trajectories to rebuild the ReasoningBank
/// on each learn() call, avoiding duplicate pattern growth from
/// extract_patterns() which appends without clearing.
pub struct DarqSonaEngine {
    sona: SonaEngine,
    reasoning_bank: ReasoningBank,
    active_trajectory: Option<TrajectoryBuilder>,
    /// Our own copy of trajectories for rebuilding the reasoning bank.
    /// Capped at trajectory_capacity to bound memory and rebuild cost.
    trajectories: Vec<QueryTrajectory>,
    pattern_config: PatternConfig,
    /// Maximum number of trajectories to retain.
    trajectory_capacity: usize,
}

impl DarqSonaEngine {
    /// Create a new engine from darq config.
    pub fn new(config: &SonaConfig) -> Self {
        let sona_config = SonaSonaConfig {
            hidden_dim: config.hidden_dim,
            embedding_dim: config.embedding_dim,
            micro_lora_rank: config.micro_lora_rank,
            base_lora_rank: config.base_lora_rank,
            micro_lora_lr: config.micro_lora_lr,
            base_lora_lr: config.base_lora_lr,
            ewc_lambda: config.ewc_lambda,
            pattern_clusters: config.pattern_clusters,
            trajectory_capacity: config.trajectory_capacity,
            background_interval_ms: config.background_interval_ms,
            quality_threshold: config.quality_threshold,
            enable_simd: config.enable_simd,
        };

        let sona = SonaEngine::with_config(sona_config);
        let pattern_config = PatternConfig {
            k_clusters: config.pattern_clusters,
            embedding_dim: config.embedding_dim,
            ..Default::default()
        };
        let reasoning_bank = ReasoningBank::new(pattern_config.clone());

        Self {
            sona,
            reasoning_bank,
            active_trajectory: None,
            trajectories: Vec::new(),
            pattern_config,
            trajectory_capacity: config.trajectory_capacity,
        }
    }

    /// Begin recording a darq run as a trajectory.
    pub fn begin_run(&mut self, embedding: Vec<f32>) {
        let builder = self.sona.begin_trajectory(embedding);
        self.active_trajectory = Some(builder);
    }

    /// Record a phase completion within the current run.
    pub fn record_phase(&mut self, phase: &str, success: bool, duration_ms: u64) {
        let reward = if success { 1.0 } else { 0.0 };
        let activations = Self::phase_embedding(phase, success, duration_ms);
        let Some(ref mut builder) = self.active_trajectory else {
            return;
        };
        builder.add_step(activations, vec![], reward);
    }

    /// Record a phase with explicit reward signal (0.0-1.0).
    /// Use when you have a fine-grained quality signal rather than binary success.
    pub fn record_phase_with_reward(&mut self, phase: &str, reward: f32, duration_ms: u64) {
        let activations = Self::phase_embedding(phase, reward >= 0.5, duration_ms);
        let Some(ref mut builder) = self.active_trajectory else {
            return;
        };
        builder.add_step(activations, vec![], reward);
    }

    /// Complete the trajectory with SAT quality score.
    ///
    /// Builds the trajectory, stores it for later pattern extraction,
    /// and submits to SonaEngine for LoRA learning.
    /// Pattern extraction is deferred to learn() to avoid duplicate growth.
    ///
    /// Trajectories are capped at trajectory_capacity — oldest are dropped.
    pub fn end_run(&mut self, sat_score: f32) {
        let Some(builder) = self.active_trajectory.take() else {
            return;
        };

        let quality = sat_score / 100.0;
        let trajectory = builder.build(quality);

        // Store our own copy for rebuilding the reasoning bank in learn()
        self.trajectories.push(trajectory.clone());

        // Enforce capacity cap — drop oldest trajectories
        if self.trajectories.len() > self.trajectory_capacity {
            self.trajectories
                .drain(0..self.trajectories.len() - self.trajectory_capacity);
        }

        // Also add to reasoning bank for trajectory_count() accuracy
        self.reasoning_bank.add_trajectory(&trajectory);

        // Submit to SonaEngine for LoRA weight adaptation
        self.sona.submit_trajectory(trajectory);
        self.sona.tick();
    }

    /// Find similar past runs for planning.
    /// Queries the reasoning bank's extracted patterns.
    pub fn find_similar_runs(&self, query: &[f32], k: usize) -> Vec<&LearnedPattern> {
        self.reasoning_bank.find_similar(query, k)
    }

    /// Force learning cycle: rebuild pattern set from retained trajectories,
    /// then filter by quality threshold. This is the ONLY place patterns are
    /// extracted, avoiding duplicate growth from ReasoningBank::extract_patterns().
    ///
    /// Rebuilds the reasoning bank from scratch using our stored trajectory
    /// copies, extracts patterns once, then filters out patterns below
    /// quality_threshold. We filter directly because ReasoningBank::prune_patterns()
    /// uses age-based pruning which doesn't work on freshly extracted patterns.
    pub fn learn(&mut self, quality_threshold: f32) -> Vec<LearnedPattern> {
        if self.trajectories.is_empty() {
            return Vec::new();
        }

        // Rebuild reasoning bank from scratch to avoid duplicate patterns
        let fresh_bank = ReasoningBank::new(self.pattern_config.clone());
        self.reasoning_bank = fresh_bank;

        // Replay only retained trajectories (respecting capacity cap)
        for trajectory in &self.trajectories {
            self.reasoning_bank.add_trajectory(trajectory);
        }

        // Extract patterns exactly once from the clean bank
        self.reasoning_bank.extract_patterns();

        // Filter patterns by quality threshold directly.
        // ReasoningBank::prune_patterns() uses age-based pruning which
        // doesn't work on fresh patterns (age = 0), so we filter manually.
        let kept: Vec<LearnedPattern> = self
            .reasoning_bank
            .get_all_patterns()
            .into_iter()
            .filter(|p| p.avg_quality >= quality_threshold)
            .collect();

        // Rebuild bank with only kept patterns
        let clean_bank = ReasoningBank::new(self.pattern_config.clone());
        self.reasoning_bank = clean_bank;
        for pattern in kept {
            self.reasoning_bank.insert_pattern(pattern);
        }

        self.reasoning_bank.get_all_patterns()
    }

    /// Get all stored patterns without forcing learning.
    pub fn get_patterns(&self) -> Vec<LearnedPattern> {
        self.reasoning_bank.get_all_patterns()
    }

    /// Prune low-quality patterns from the reasoning bank.
    /// Note: This uses age-based pruning from the library, which only
    /// removes patterns that are old enough. For immediate quality-based
    /// pruning, use learn(quality_threshold) instead.
    pub fn prune(&mut self, quality_threshold: f32) {
        self.reasoning_bank
            .prune_patterns(quality_threshold, 1, 86400);
    }

    /// Get the number of stored trajectories (respects capacity cap).
    pub fn trajectory_count(&self) -> usize {
        self.trajectories.len()
    }

    /// Get the number of extracted patterns.
    pub fn pattern_count(&self) -> usize {
        self.reasoning_bank.pattern_count()
    }

    /// Build a deterministic phase embedding vector.
    ///
    /// Spreads phase names across 128 dimensions using byte-level hashing,
    /// encodes success in dim 128, duration in dim 129.
    /// L2-normalized for cosine similarity.
    fn phase_embedding(phase: &str, success: bool, duration_ms: u64) -> Vec<f32> {
        let dim = 256;
        let mut vec = vec![0.0f32; dim];

        // Phase name → first 128 dims (deterministic, well-spread)
        for (i, byte) in phase.bytes().enumerate() {
            let idx = (i * 17 + byte as usize * 31) % 128;
            vec[idx] += byte as f32 / 255.0;
        }

        // Success signal → dim 128
        vec[128] = if success { 1.0 } else { -1.0 };

        // Duration (log scale, normalized) → dim 129
        let log_dur = (duration_ms as f32 + 1.0).log10() / 6.0;
        vec[129] = log_dur.clamp(0.0, 1.0);

        // L2 normalize
        let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in vec.iter_mut() {
                *v /= norm;
            }
        }

        vec
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SonaConfig;

    fn test_config() -> SonaConfig {
        SonaConfig {
            hidden_dim: 256,
            embedding_dim: 256,
            pattern_clusters: 2, // Small cluster count for test data
            ..Default::default()
        }
    }

    #[test]
    fn test_engine_creation() {
        let config = test_config();
        let engine = DarqSonaEngine::new(&config);
        assert!(engine.active_trajectory.is_none());
        assert_eq!(engine.trajectory_count(), 0);
        assert_eq!(engine.pattern_count(), 0);
    }

    #[test]
    fn test_begin_and_end_run() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);
        engine.begin_run(vec![0.1; 256]);
        assert!(engine.active_trajectory.is_some());
        engine.record_phase("plan_issue", true, 1000);
        engine.record_phase("implement_issue", true, 5000);
        engine.end_run(85.0);
        assert!(engine.active_trajectory.is_none());
        assert_eq!(engine.trajectory_count(), 1);
    }

    #[test]
    fn test_end_run_without_begin() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);
        engine.end_run(85.0); // Should not panic
        assert_eq!(engine.trajectory_count(), 0);
    }

    #[test]
    fn test_record_phase_without_begin() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);
        engine.record_phase("test", true, 100); // Should not panic
    }

    #[test]
    fn test_patterns_extracted_after_learn() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);

        // Empty before any runs
        assert_eq!(engine.trajectory_count(), 0);
        assert_eq!(engine.pattern_count(), 0);

        // Complete multiple runs to give K-means enough data
        for i in 0..5 {
            let embedding = vec![0.1 * (i as f32 + 1.0); 256];
            engine.begin_run(embedding);
            engine.record_phase("plan_issue", true, 1000);
            engine.record_phase("implement_issue", true, 5000);
            engine.end_run(70.0 + i as f32 * 5.0);
        }

        // Trajectories should be stored
        assert_eq!(engine.trajectory_count(), 5);

        // Patterns are NOT extracted until learn() is called
        assert_eq!(engine.pattern_count(), 0);

        // Call learn() to extract patterns
        let patterns = engine.learn(0.0); // threshold=0 keeps all patterns
        assert!(
            !patterns.is_empty(),
            "patterns should be extracted after learn()"
        );

        // find_similar_runs should work on the extracted patterns
        let query = vec![0.5; 256];
        let similar = engine.find_similar_runs(&query, 2);
        assert!(similar.len() <= 2);
    }

    #[test]
    fn test_learn_does_not_duplicate_patterns() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);

        // Add 5 runs
        for i in 0..5 {
            engine.begin_run(vec![0.1 * (i as f32 + 1.0); 256]);
            engine.record_phase("plan_issue", true, 1000);
            engine.end_run(70.0 + i as f32 * 5.0);
        }

        // First learn extracts patterns
        let patterns1 = engine.learn(0.0);
        let count1 = engine.pattern_count();
        assert!(!patterns1.is_empty());

        // Second learn WITHOUT adding new trajectories should NOT increase count
        let _patterns2 = engine.learn(0.0);
        let count2 = engine.pattern_count();
        assert_eq!(
            count1, count2,
            "learn() called twice without new trajectories should not increase pattern count: {count1} vs {count2}"
        );

        // Third learn should also be stable
        let _patterns3 = engine.learn(0.0);
        let count3 = engine.pattern_count();
        assert_eq!(
            count1, count3,
            "learn() called three times should not grow patterns: {count1} vs {count3}"
        );
    }

    #[test]
    fn test_learn_filters_low_quality_patterns() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);

        // Add runs with varying quality — 2 low, 3 high
        for i in 0..5 {
            engine.begin_run(vec![0.1 * (i as f32 + 1.0); 256]);
            engine.record_phase("plan_issue", i % 2 == 0, 1000);
            engine.end_run(if i < 2 { 20.0 } else { 90.0 });
        }

        // Learn with high threshold — should filter out low-quality patterns
        let high_patterns = engine.learn(0.8);
        let high_count = high_patterns.len();

        // Learn with low threshold — should keep more patterns
        let mut engine2 = DarqSonaEngine::new(&config);
        for i in 0..5 {
            engine2.begin_run(vec![0.1 * (i as f32 + 1.0); 256]);
            engine2.record_phase("plan_issue", i % 2 == 0, 1000);
            engine2.end_run(if i < 2 { 20.0 } else { 90.0 });
        }
        let low_patterns = engine2.learn(0.0);
        let low_count = low_patterns.len();

        // High threshold should have fewer or equal patterns
        assert!(
            high_count <= low_count,
            "high threshold ({high_count}) should not have more patterns than low threshold ({low_count})"
        );
    }

    #[test]
    fn test_trajectory_capacity_enforced() {
        let config = SonaConfig {
            trajectory_capacity: 2,
            ..test_config()
        };
        let mut engine = DarqSonaEngine::new(&config);

        // Add 5 runs
        for i in 0..5 {
            engine.begin_run(vec![0.1 * (i as f32 + 1.0); 256]);
            engine.record_phase("plan_issue", true, 1000);
            engine.end_run(80.0);
        }

        // Should be capped at 2
        assert_eq!(
            engine.trajectory_count(),
            2,
            "trajectory_count should respect capacity cap"
        );

        // learn() should only rebuild from the 2 retained trajectories
        let patterns = engine.learn(0.0);
        assert!(
            !patterns.is_empty(),
            "patterns should be extracted from retained trajectories"
        );
    }

    #[test]
    fn test_multiple_runs_share_pattern_store() {
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);

        // Run 1
        engine.begin_run(vec![0.1; 256]);
        engine.record_phase("plan_issue", true, 1000);
        engine.end_run(90.0);

        // Run 2
        engine.begin_run(vec![0.2; 256]);
        engine.record_phase("plan_issue", true, 1000);
        engine.end_run(30.0);

        // Run 3
        engine.begin_run(vec![0.3; 256]);
        engine.record_phase("plan_issue", true, 1000);
        engine.end_run(60.0);

        // All three trajectories in single store
        assert_eq!(engine.trajectory_count(), 3);

        // Patterns extracted after learn()
        engine.learn(0.0);
        let patterns = engine.get_patterns();
        assert!(!patterns.is_empty(), "patterns should exist after learn()");
    }

    #[test]
    fn test_end_run_does_not_extract_patterns() {
        // Verify that end_run() only stores trajectories, not patterns
        let config = test_config();
        let mut engine = DarqSonaEngine::new(&config);

        for i in 0..5 {
            engine.begin_run(vec![0.1 * (i as f32 + 1.0); 256]);
            engine.record_phase("plan_issue", true, 1000);
            engine.end_run(80.0);
        }

        // Trajectories stored, but no patterns extracted yet
        assert_eq!(engine.trajectory_count(), 5);
        assert_eq!(engine.pattern_count(), 0);
    }
}
