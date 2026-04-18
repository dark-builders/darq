//! Typed error hierarchy for darq-core.

/// Top-level pipeline error.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("config error: {0}")]
    Config(#[from] ConfigError),

    #[error("database error: {0}")]
    Database(#[from] DatabaseError),

    #[error("run error: {0}")]
    Run(#[from] RunError),

    #[error("streaming error: {0}")]
    Streaming(#[from] StreamingError),

    #[error("GitHub API error: {0}")]
    GitHub(#[from] GitHubError),

    #[error("agent failed after {attempts} retries: {reason}")]
    RetriesExhausted { attempts: u32, reason: String },

    #[error("verify step failed: {command}\n{output}")]
    VerifyFailed { command: String, output: String },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Configuration errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {reason}")]
    ReadFailed { path: String, reason: String },

    #[error("failed to parse config {path}: {reason}")]
    ParseFailed { path: String, reason: String },
}

/// Database errors.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("migration failed: {0}")]
    MigrationFailed(String),

    #[error("record not found: {resource} #{id}")]
    NotFound { resource: String, id: String },
}

/// Run lifecycle errors.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("run #{run_id} not found")]
    NotFound { run_id: String },

    #[error("invalid state transition: {from} -> {to}")]
    InvalidTransition { from: String, to: String },

    #[error("run #{run_id} already in state {state}")]
    AlreadyInState { run_id: String, state: String },

    #[error("database error: {0}")]
    Database(#[from] DatabaseError),

    #[error("SAT execution failed: {reason}")]
    SatExecutionFailed { reason: String },
}

impl From<rusqlite::Error> for RunError {
    fn from(e: rusqlite::Error) -> Self {
        RunError::Database(DatabaseError::Sqlite(e))
    }
}

/// Streaming errors.
#[derive(Debug, thiserror::Error)]
pub enum StreamingError {
    #[error("subscriber disconnected")]
    Disconnected,

    #[error("event serialization failed: {0}")]
    SerializationFailed(String),
}

/// GitHub API errors.
#[derive(Debug, thiserror::Error)]
pub enum GitHubError {
    #[error("API request failed: {0}")]
    RequestFailed(String),

    #[error("authentication failed — set {env_var}")]
    AuthFailed { env_var: String },

    #[error("rate limited, retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
}
