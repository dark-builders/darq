use ruvector_core::embeddings::{EmbeddingProvider, HashEmbedding};
use std::sync::Mutex;

/// SAFETY:
///
/// The MODEL OnceLock is initialized exactly once via get_or_init().
/// If a thread panics while holding the mutex (inside embed()), the mutex
/// becomes poisoned. This is INTENTIONAL — a poisoned lock means the
/// HashEmbedding state is corrupted (partial write, inconsistent hash).
///
/// Unlike db.rs where the Db struct is constructed at startup and any
/// panic indicates startup failure, here the static is shared across all
/// embed() calls. If the lock is poisoned, subsequent calls to embed()
/// will also panic rather than silently return bad vectors.
///
/// This is the correct behavior: bad vectors are worse than no vectors.
/// Proceed only after fully understanding the implications.
static MODEL: std::sync::OnceLock<Mutex<HashEmbedding>> = std::sync::OnceLock::new();

fn get_model() -> &'static Mutex<HashEmbedding> {
    MODEL.get_or_init(|| Mutex::new(HashEmbedding::new(384)))
}

pub fn embed(text: &str) -> Vec<f32> {
    let model = get_model();
    let guard = model.lock().expect("model poisoned");
    guard.embed(text).unwrap_or_default()
}
