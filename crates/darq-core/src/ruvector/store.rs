//! Learning store — domain wrapper around ruvector-core VectorDB.
//!
//! Handles embedding generation, metadata storage, and threshold-filtered search
//! for learning patterns.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

#[cfg(feature = "onnx-embeddings")]
use ruvector_core::embeddings::OnnxEmbedding;
use ruvector_core::embeddings::{BoxedEmbeddingProvider, HashEmbedding};
use ruvector_core::types::DbOptions;
use ruvector_core::{DistanceMetric, SearchQuery, VectorDB, VectorEntry};

use crate::config::RuvectorConfig;
use crate::types::LearningRecord;

/// Errors from learning store operations.
#[derive(Debug, thiserror::Error)]
pub enum LearningStoreError {
    #[error("vector database error: {0}")]
    VectorDb(String),
    #[error("config error: {0}")]
    Config(String),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Domain wrapper around ruvector-core VectorDB for learning patterns.
///
/// Provides darq-specific insert (LearningRecord → embed → store) and
/// search (text query → embed → search → filter by thresholds → return records).
pub struct LearningStore {
    db: VectorDB,
    config: RuvectorConfig,
    embedder: BoxedEmbeddingProvider,
}

impl LearningStore {
    /// Open or create a learning store at the configured path.
    pub fn new(config: &RuvectorConfig) -> Result<Self, LearningStoreError> {
        let storage_path = config.storage_path.clone().unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".darq/ruvector")
                .to_string_lossy()
                .to_string()
        });

        // Create directory if needed
        if let Some(parent) = Path::new(&storage_path).parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| LearningStoreError::Config(format!("mkdir failed: {e}")))?;
        }

        let options = DbOptions {
            dimensions: config.dimensions,
            distance_metric: DistanceMetric::Cosine,
            storage_path: storage_path.clone(),
            hnsw_config: None,
            quantization: None,
        };

        let db = VectorDB::new(options).map_err(|e| LearningStoreError::VectorDb(e.to_string()))?;

        let embedder: BoxedEmbeddingProvider = {
            #[cfg(feature = "onnx-embeddings")]
            {
                if config.use_onnx {
                    match OnnxEmbedding::from_pretrained("sentence-transformers/all-MiniLM-L6-v2") {
                        Ok(onnx) => {
                            tracing::info!("learning store using ONNX embeddings");
                            Arc::new(onnx) as BoxedEmbeddingProvider
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "ONNX embedder init failed, falling back to hash");
                            Arc::new(HashEmbedding::new(config.dimensions))
                                as BoxedEmbeddingProvider
                        }
                    }
                } else {
                    Arc::new(HashEmbedding::new(config.dimensions)) as BoxedEmbeddingProvider
                }
            }
            #[cfg(not(feature = "onnx-embeddings"))]
            {
                Arc::new(HashEmbedding::new(config.dimensions))
            }
        };

        tracing::info!(path = %storage_path, onnx = config.use_onnx, "learning store opened");

        Ok(Self {
            db,
            config: config.clone(),
            embedder,
        })
    }

    /// Store a learning record — embeds the embedding_text and inserts with full metadata.
    pub fn store_record(&self, record: &LearningRecord) -> Result<String, LearningStoreError> {
        let vector = self.embed(&record.embedding_text);
        let metadata = self.record_to_metadata(record);

        let entry = VectorEntry {
            id: Some(record.id.clone()),
            vector,
            metadata: Some(metadata),
        };

        let id = self
            .db
            .insert(entry)
            .map_err(|e| LearningStoreError::VectorDb(e.to_string()))?;

        tracing::info!(
            id = %id,
            pattern_type = %record.pattern_type,
            source_run = %record.source_run_id,
            "learning record stored"
        );

        Ok(id)
    }

    /// Search for relevant learning records by text query.
    /// Returns records above similarity_threshold AND success_score >= success_threshold.
    pub fn search(
        &self,
        query_text: &str,
        pattern_type_filter: Option<&str>,
    ) -> Result<Vec<(LearningRecord, f32)>, LearningStoreError> {
        let vector = self.embed(query_text);

        let filter = pattern_type_filter.map(|pt| {
            let mut f = HashMap::new();
            f.insert(
                "pattern_type".to_string(),
                serde_json::Value::String(pt.to_string()),
            );
            f
        });

        let query = SearchQuery {
            vector,
            k: self.config.top_k,
            filter,
            ef_search: None,
        };

        let results = self
            .db
            .search(query)
            .map_err(|e| LearningStoreError::VectorDb(e.to_string()))?;

        let mut records = Vec::new();
        for result in results {
            // Convert cosine distance to similarity (cosine dist: 0=identical, 2=opposite)
            let similarity = 1.0 - result.score;

            if similarity < self.config.similarity_threshold {
                continue;
            }

            if let Some(metadata) = result.metadata
                && let Ok(record) = self.metadata_to_record(&metadata)
                && record.success_score >= self.config.success_threshold
            {
                records.push((record, similarity));
            }
        }

        tracing::info!(
            query = query_text,
            returned = records.len(),
            "learning search completed"
        );

        Ok(records)
    }

    /// Get total number of stored records.
    pub fn record_count(&self) -> Result<usize, LearningStoreError> {
        self.db
            .len()
            .map_err(|e| LearningStoreError::VectorDb(e.to_string()))
    }

    /// Generate embedding vector for text using the configured embedder.
    fn embed(&self, text: &str) -> Vec<f32> {
        self.embedder.embed(text).unwrap_or_else(|_| {
            tracing::warn!(
                text_len = text.len(),
                "embedder failed, falling back to hash"
            );
            self.hash_embedding(text, self.config.dimensions)
        })
    }

    /// Deterministic hash-based embedding for consistent similarity matching.
    fn hash_embedding(&self, text: &str, dimensions: usize) -> Vec<f32> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut vector = vec![0.0f32; dimensions];
        for word in text.split_whitespace() {
            let mut hasher = DefaultHasher::new();
            word.hash(&mut hasher);
            let hash = hasher.finish();
            let idx = (hash as usize) % dimensions;
            vector[idx] += 1.0;
        }

        // L2 normalize
        let norm: f32 = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in vector.iter_mut() {
                *v /= norm;
            }
        }

        vector
    }

    /// Convert LearningRecord to HashMap metadata for VectorEntry.
    fn record_to_metadata(&self, record: &LearningRecord) -> HashMap<String, serde_json::Value> {
        let mut m = HashMap::new();
        m.insert("id".into(), serde_json::json!(record.id));
        m.insert(
            "pattern_type".into(),
            serde_json::json!(record.pattern_type.to_string()),
        );
        m.insert("description".into(), serde_json::json!(record.description));
        m.insert(
            "issue_labels".into(),
            serde_json::json!(record.issue_labels),
        );
        m.insert("issue_title".into(), serde_json::json!(record.issue_title));
        m.insert(
            "changed_files".into(),
            serde_json::json!(record.changed_files),
        );
        m.insert(
            "diff_summary".into(),
            serde_json::json!(record.diff_summary),
        );
        m.insert("outcome".into(), serde_json::json!(record.outcome));
        m.insert(
            "success_score".into(),
            serde_json::json!(record.success_score),
        );
        m.insert(
            "source_run_id".into(),
            serde_json::json!(record.source_run_id),
        );
        m.insert(
            "source_issue".into(),
            serde_json::json!(record.source_issue),
        );
        m.insert(
            "embedding_text".into(),
            serde_json::json!(record.embedding_text),
        );
        m.insert("what_worked".into(), serde_json::json!(record.what_worked));
        m.insert("what_failed".into(), serde_json::json!(record.what_failed));
        m.insert(
            "patterns_to_reuse".into(),
            serde_json::json!(record.patterns_to_reuse),
        );
        m.insert(
            "patterns_to_avoid".into(),
            serde_json::json!(record.patterns_to_avoid),
        );
        m.insert("created_at".into(), serde_json::json!(record.created_at));
        m
    }

    /// Convert HashMap metadata back to LearningRecord.
    fn metadata_to_record(
        &self,
        metadata: &HashMap<String, serde_json::Value>,
    ) -> Result<LearningRecord, LearningStoreError> {
        let json = serde_json::to_value(metadata)?;
        let record: LearningRecord = serde_json::from_value(json)?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{LearningRecord, PatternType};
    use tempfile::tempdir;

    fn test_config(dir: &Path) -> RuvectorConfig {
        RuvectorConfig {
            dimensions: 384,
            similarity_threshold: 0.5,
            success_threshold: 0.3,
            top_k: 50,
            storage_path: Some(dir.join("test.db").to_string_lossy().to_string()),
            use_onnx: false,
        }
    }

    fn sample_record(id: &str, score: f32, embedding_text: &str) -> LearningRecord {
        LearningRecord {
            id: id.into(),
            pattern_type: PatternType::FixPattern,
            description: "Fixed auth timeout".into(),
            issue_labels: vec!["bug".into()],
            issue_title: "Auth timeout".into(),
            changed_files: vec!["src/auth.rs".into()],
            diff_summary: "1 file, +10/-2".into(),
            outcome: "success".into(),
            success_score: score,
            source_run_id: "run-001".into(),
            source_issue: 42,
            embedding_text: embedding_text.into(),
            what_worked: vec!["increase timeout".into()],
            what_failed: vec![],
            patterns_to_reuse: vec!["timeout fix".into()],
            patterns_to_avoid: vec![],
            created_at: "2026-03-29T12:00:00Z".into(),
        }
    }

    #[test]
    fn test_learning_store_new() {
        let dir = tempdir().unwrap();
        let config = test_config(dir.path());
        let store = LearningStore::new(&config);
        assert!(store.is_ok(), "store creation should succeed");
    }

    #[test]
    fn test_store_and_search() {
        let dir = tempdir().unwrap();
        let config = test_config(dir.path());
        let store = LearningStore::new(&config).unwrap();

        let record = sample_record("lr-001", 0.9, "Fixed auth timeout bug login flow");
        store.store_record(&record).unwrap();

        let count = store.record_count().unwrap();
        assert_eq!(count, 1);

        // Search with similar text — should find the record
        let results = store.search("auth timeout fix", None).unwrap();
        assert!(!results.is_empty(), "should find stored record");

        let (found, _similarity) = &results[0];
        assert_eq!(found.id, "lr-001");
        assert_eq!(found.pattern_type, PatternType::FixPattern);
    }

    #[test]
    fn test_search_filters_by_threshold() {
        let dir = tempdir().unwrap();
        let config = RuvectorConfig {
            dimensions: 384,
            similarity_threshold: 0.5,
            success_threshold: 0.8, // High threshold
            top_k: 50,
            storage_path: Some(dir.path().join("test.db").to_string_lossy().to_string()),
            use_onnx: false,
        };
        let store = LearningStore::new(&config).unwrap();

        // Store a low-score record
        let low_record = sample_record("lr-low", 0.2, "Fixed auth timeout bug login flow");
        store.store_record(&low_record).unwrap();

        // Store a high-score record
        let high_record = sample_record("lr-high", 0.95, "Fixed auth timeout bug login flow");
        store.store_record(&high_record).unwrap();

        // Search — only high-score record should pass success_threshold
        let results = store.search("auth timeout fix", None).unwrap();
        for (record, _sim) in &results {
            assert!(
                record.success_score >= 0.8,
                "record {} with score {} should be filtered out",
                record.id,
                record.success_score
            );
        }
    }
}
