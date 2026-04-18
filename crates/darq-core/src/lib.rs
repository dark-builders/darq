//! darq-core — Library crate for the darq dark software factory.
//!
//! All logic lives here. The `darq` binary crate is a thin wrapper.

pub mod api;

/// Find the largest byte index <= `max_bytes` that is a valid UTF-8 char boundary.
pub fn safe_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
pub mod config;
pub mod db;
pub mod embedding;
pub mod error;
pub mod run_manager;
pub mod ruvector;
pub mod sat;
pub mod sona_engine;
pub mod streaming;
pub mod sweep;
pub mod types;
pub mod workflow;
