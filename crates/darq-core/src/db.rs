//! SQLite persistence layer for darq-core.

use crate::error::DatabaseError;
use crate::types::{
    Approval, ApprovalDecision, Artifact, ArtifactKind, LearningRecord, Run, RunStatus,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, Row, params, types::Type};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Database handle wrapping a rusqlite connection.
///
/// The connection is wrapped in Arc<Mutex<Connection>> to make Db Send + Sync + Clone,
/// which is required for sharing across async workflow contexts.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    /// Open or create the database at the given path.
    /// Creates parent directories if they don't exist.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                DatabaseError::MigrationFailed(format!(
                    "failed to create db directory {}: {}",
                    parent.display(),
                    e
                ))
            })?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Open an in-memory database (for testing).
    pub fn open_in_memory() -> Result<Self, DatabaseError> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    /// Run schema migrations (idempotent).
    fn migrate(&self) -> Result<(), DatabaseError> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| DatabaseError::MigrationFailed(format!("db lock poisoned: {e}")))?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS runs (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL DEFAULT 'pending',
                issue_number INTEGER,
                issue_title TEXT,
                milestone TEXT,
                repo TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                started_at TEXT,
                completed_at TEXT,
                error_message TEXT,
                parent_run_id TEXT
            );

            CREATE TABLE IF NOT EXISTS approvals (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                decision TEXT NOT NULL,
                approved_by TEXT,
                approved_at TEXT NOT NULL,
                notes TEXT
            );

            CREATE TABLE IF NOT EXISTS artifacts (
                id TEXT PRIMARY KEY,
                run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                path TEXT NOT NULL,
                url TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS learnings (
                id TEXT PRIMARY KEY,
                pattern_type TEXT NOT NULL,
                source_run_id TEXT NOT NULL,
                source_issue INTEGER NOT NULL,
                outcome TEXT NOT NULL,
                success_score REAL NOT NULL DEFAULT 0.0,
                description TEXT NOT NULL,
                issue_title TEXT NOT NULL,
                diff_summary TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_runs_status ON runs(status);
            CREATE INDEX IF NOT EXISTS idx_runs_milestone ON runs(milestone);
            CREATE INDEX IF NOT EXISTS idx_approvals_run_id ON approvals(run_id);
            CREATE INDEX IF NOT EXISTS idx_artifacts_run_id ON artifacts(run_id);
            CREATE INDEX IF NOT EXISTS idx_learnings_source_run ON learnings(source_run_id);
            CREATE INDEX IF NOT EXISTS idx_learnings_pattern_type ON learnings(pattern_type);
            CREATE INDEX IF NOT EXISTS idx_learnings_success_score ON learnings(success_score);

            ",
        )?;

        // Migration: add parent_run_id to existing databases (added Phase 05)
        // SQLite ALTER TABLE ADD COLUMN fails if column exists — ignore that error.
        let _ = conn.execute_batch("ALTER TABLE runs ADD COLUMN parent_run_id TEXT;");

        // Migration: add pattern effectiveness tracking columns (Phase 1.5)
        let _ = conn.execute_batch("ALTER TABLE runs ADD COLUMN patterns_used TEXT DEFAULT '[]';");
        let _ = conn.execute_batch("ALTER TABLE runs ADD COLUMN sat_score REAL;");
        let _ = conn
            .execute_batch("ALTER TABLE runs ADD COLUMN patterns_effectiveness TEXT DEFAULT '[]';");

        // Migration: add agent PID tracking for cancellation
        let _ = conn.execute_batch("ALTER TABLE runs ADD COLUMN agent_pid INTEGER;");

        // Migration: add SAT trajectory tables (Phase 1.6)
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS sat_trajectories (
                id TEXT PRIMARY KEY,
                run_id TEXT REFERENCES runs(id),
                issue_number INTEGER,
                issue_type TEXT,
                issue_title TEXT,
                code_diff_hash TEXT,
                blended_score REAL,
                verdict TEXT,
                patterns_applied TEXT DEFAULT '[]',
                embedding BLOB,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sat_persona_results (
                id TEXT PRIMARY KEY,
                trajectory_id TEXT REFERENCES sat_trajectories(id) ON DELETE CASCADE,
                persona TEXT NOT NULL,
                score REAL NOT NULL,
                criterion_pass_count INTEGER NOT NULL DEFAULT 0,
                criterion_total INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS sat_criterion_results (
                id TEXT PRIMARY KEY,
                persona_result_id TEXT REFERENCES sat_persona_results(id) ON DELETE CASCADE,
                criterion_name TEXT NOT NULL,
                passed INTEGER NOT NULL,
                judge_reasoning TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_sat_trajectories_run ON sat_trajectories(run_id);
            CREATE INDEX IF NOT EXISTS idx_sat_trajectories_issue ON sat_trajectories(issue_type);
            CREATE INDEX IF NOT EXISTS idx_sat_trajectories_verdict ON sat_trajectories(verdict);
            CREATE INDEX IF NOT EXISTS idx_sat_persona_trajectory ON sat_persona_results(trajectory_id);
            CREATE INDEX IF NOT EXISTS idx_sat_criterion_persona ON sat_criterion_results(persona_result_id);
            ",
        )?;

        Ok(())
    }

    /// Execute a closure with a locked connection.
    ///
    /// The mutex is held for the duration of the closure. This is the primary
    /// way to access the connection — it ensures thread safety across async contexts.
    pub fn run<F, T>(&self, f: F) -> Result<T, DatabaseError>
    where
        F: FnOnce(&Connection) -> Result<T, DatabaseError>,
    {
        let conn = self
            .conn
            .lock()
            .map_err(|_e| DatabaseError::Sqlite(rusqlite::Error::ExecuteReturnedResults))?;
        f(&conn)
    }

    /// Get a reference to the underlying mutex-guarded connection.
    ///
    /// SAFETY: Panics if the mutex is poisoned (a thread panicked while holding
    /// the lock). This is intentional — a poisoned mutex means corrupted state.
    /// Prefer `run()` for operations that should propagate errors gracefully.
    pub fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("db lock poisoned")
    }
}

// ── Helper functions ──

fn datetime_to_rfc3339(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339()
}

fn rfc3339_to_datetime(s: &str) -> Result<DateTime<Utc>, DatabaseError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| DatabaseError::MigrationFailed(format!("bad timestamp '{}': {}", s, e)))
}

fn optional_datetime(row: &Row, idx: usize) -> Result<Option<DateTime<Utc>>, rusqlite::Error> {
    let s: Option<String> = row.get(idx)?;
    match s {
        Some(s) => rfc3339_to_datetime(&s)
            .map(Some)
            .map_err(|_| rusqlite::Error::InvalidColumnType(idx, "datetime".into(), Type::Text)),
        None => Ok(None),
    }
}

fn required_datetime(row: &Row, idx: usize) -> Result<DateTime<Utc>, rusqlite::Error> {
    let s: String = row.get(idx)?;
    rfc3339_to_datetime(&s)
        .map_err(|_| rusqlite::Error::InvalidColumnType(idx, "datetime".into(), Type::Text))
}

fn parse_run_status(s: &str) -> RunStatus {
    match s {
        "pending" => RunStatus::Pending,
        "running" => RunStatus::Running,
        "awaiting_approval" => RunStatus::AwaitingApproval,
        "completed" => RunStatus::Completed,
        "failed" => RunStatus::Failed,
        "cancelled" => RunStatus::Cancelled,
        _ => RunStatus::Pending,
    }
}

// ── RunRepository ──

/// Repository for run CRUD operations.
pub struct RunRepository<'a> {
    db: &'a Db,
}

impl<'a> RunRepository<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Insert a new run.
    pub fn create(&self, run: &Run) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO runs (id, status, issue_number, issue_title, milestone, repo,
             created_at, updated_at, started_at, completed_at, error_message, parent_run_id,
             patterns_used, sat_score, patterns_effectiveness)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                run.id,
                run.status.to_string(),
                run.issue_number.map(|n| n as i64),
                run.issue_title,
                run.milestone,
                run.repo,
                datetime_to_rfc3339(&run.created_at),
                datetime_to_rfc3339(&run.updated_at),
                run.started_at.as_ref().map(datetime_to_rfc3339),
                run.completed_at.as_ref().map(datetime_to_rfc3339),
                run.error_message,
                run.parent_run_id,
                serde_json::to_string(&run.patterns_used).unwrap_or_default(),
                run.sat_score,
                serde_json::to_string(&run.patterns_effectiveness).unwrap_or_default(),
            ],
        )?;
        Ok(())
    }

    /// Get a run by ID.
    pub fn get_by_id(&self, id: &str) -> Result<Option<Run>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, status, issue_number, issue_title, milestone, repo,
             created_at, updated_at, started_at, completed_at, error_message, parent_run_id,
             patterns_used, sat_score, patterns_effectiveness, agent_pid
             FROM runs WHERE id = ?1",
        )?;
        let result = stmt.query_row(params![id], Self::row_to_run);
        match result {
            Ok(run) => Ok(Some(run)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(DatabaseError::Sqlite(e)),
        }
    }

    /// List runs with optional filters.
    pub fn list(
        &self,
        status_filter: Option<&str>,
        milestone_filter: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<Run>, DatabaseError> {
        let conn = self.db.conn();
        let mut sql = String::from(
            "SELECT id, status, issue_number, issue_title, milestone, repo,
             created_at, updated_at, started_at, completed_at, error_message, parent_run_id,
             patterns_used, sat_score, patterns_effectiveness, agent_pid
             FROM runs WHERE 1=1",
        );
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(status) = status_filter {
            sql.push_str(" AND status = ?");
            params_vec.push(Box::new(status.to_string()));
        }
        if let Some(milestone) = milestone_filter {
            sql.push_str(" AND milestone = ?");
            params_vec.push(Box::new(milestone.to_string()));
        }
        sql.push_str(" ORDER BY created_at DESC");
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            params_vec.push(Box::new(limit as i64));
        }

        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(&param_refs[..], Self::row_to_run)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row?);
        }
        Ok(runs)
    }

    /// Update run status.
    pub fn update_status(&self, id: &str, status: &RunStatus) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        let now = datetime_to_rfc3339(&Utc::now());
        let affected = conn.execute(
            "UPDATE runs SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status.to_string(), now, id],
        )?;
        if affected == 0 {
            return Err(DatabaseError::NotFound {
                resource: "run".into(),
                id: id.into(),
            });
        }
        Ok(())
    }

    pub fn update_pattern_tracking(
        &self,
        id: &str,
        patterns_used: &[String],
        sat_score: Option<f64>,
        patterns_effectiveness: &[crate::types::PatternEffectiveness],
    ) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "UPDATE runs SET patterns_used = ?1, sat_score = ?2, patterns_effectiveness = ?3 WHERE id = ?4",
            params![
                serde_json::to_string(patterns_used).unwrap_or_default(),
                sat_score,
                serde_json::to_string(patterns_effectiveness).unwrap_or_default(),
                id,
            ],
        )?;
        Ok(())
    }

    /// List runs by parent run ID.
    pub fn list_by_parent(&self, parent_id: &str) -> Result<Vec<Run>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, status, issue_number, issue_title, milestone, repo,
             created_at, updated_at, started_at, completed_at, error_message, parent_run_id,
             patterns_used, sat_score, patterns_effectiveness, agent_pid
             FROM runs WHERE parent_run_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![parent_id], Self::row_to_run)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row?);
        }
        Ok(runs)
    }

    /// Map a database row to a Run (without nested artifacts/approvals).
    fn row_to_run(row: &Row) -> Result<Run, rusqlite::Error> {
        Ok(Run {
            id: row.get(0)?,
            status: parse_run_status(&row.get::<_, String>(1)?),
            issue_number: row.get::<_, Option<i64>>(2)?.map(|n| n as u64),
            issue_title: row.get(3)?,
            milestone: row.get(4)?,
            repo: row.get(5)?,
            created_at: required_datetime(row, 6)?,
            updated_at: required_datetime(row, 7)?,
            started_at: optional_datetime(row, 8)?,
            completed_at: optional_datetime(row, 9)?,
            error_message: row.get(10)?,
            artifacts: Vec::new(),
            approvals: Vec::new(),
            parent_run_id: row.get(11)?,
            patterns_used: Vec::new(),
            sat_score: None,
            patterns_effectiveness: Vec::new(),
            agent_pid: row.get::<_, Option<i64>>(15)?.map(|p| p as u32),
        })
    }
}

// ── Tests ──

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Db {
        Db::open_in_memory().expect("failed to open in-memory db")
    }

    #[test]
    fn test_create_and_get_run() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let run = Run::new(
            Some(42),
            Some("Test issue".into()),
            Some("Phase 1".into()),
            Some("owner/repo".into()),
        );
        let id = run.id.clone();

        repo.create(&run).unwrap();
        let loaded = repo.get_by_id(&id).unwrap().unwrap();

        assert_eq!(loaded.id, id);
        assert_eq!(loaded.status, RunStatus::Pending);
        assert_eq!(loaded.issue_number, Some(42));
        assert_eq!(loaded.issue_title, Some("Test issue".into()));
        assert_eq!(loaded.milestone, Some("Phase 1".into()));
    }

    #[test]
    fn test_get_nonexistent_run() {
        let db = test_db();
        let repo = RunRepository::new(&db);
        let result = repo.get_by_id("nonexistent").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_list_runs_with_status_filter() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let mut run1 = Run::new(None, None, None, None);
        run1.transition(RunStatus::Running).unwrap();
        repo.create(&run1).unwrap();

        let run2 = Run::new(None, None, None, None);
        repo.create(&run2).unwrap();

        let pending = repo.list(Some("pending"), None, None).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, RunStatus::Pending);

        let running = repo.list(Some("running"), None, None).unwrap();
        assert_eq!(running.len(), 1);
    }

    #[test]
    fn test_update_run_status() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let run = Run::new(None, None, None, None);
        let id = run.id.clone();
        repo.create(&run).unwrap();

        repo.update_status(&id, &RunStatus::Running).unwrap();
        let loaded = repo.get_by_id(&id).unwrap().unwrap();
        assert_eq!(loaded.status, RunStatus::Running);
    }

    #[test]
    fn test_create_and_list_approvals() {
        let db = test_db();
        let run_repo = RunRepository::new(&db);
        let approval_repo = ApprovalRepository::new(&db);

        let run = Run::new(None, None, None, None);
        run_repo.create(&run).unwrap();

        let approval = Approval::new(
            run.id.clone(),
            ApprovalDecision::Approved,
            Some("human@example.com".into()),
            Some("Looks good".into()),
        );
        approval_repo.create(&approval).unwrap();

        let approvals = approval_repo.list_by_run(&run.id).unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].decision, ApprovalDecision::Approved);
        assert_eq!(approvals[0].approved_by, Some("human@example.com".into()));
    }

    #[test]
    fn test_create_and_list_artifacts() {
        let db = test_db();
        let run_repo = RunRepository::new(&db);
        let artifact_repo = ArtifactRepository::new(&db);

        let run = Run::new(None, None, None, None);
        run_repo.create(&run).unwrap();

        let artifact = Artifact::new(
            run.id.clone(),
            ArtifactKind::PrUrl,
            "pr_url.txt".into(),
            Some("https://github.com/o/r/pull/1".into()),
        );
        artifact_repo.create(&artifact).unwrap();

        let artifacts = artifact_repo.list_by_run(&run.id).unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].kind, ArtifactKind::PrUrl);
    }

    #[test]
    fn test_parent_run_id_persists() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let parent_run = Run::new(None, None, None, None);
        repo.create(&parent_run).unwrap();

        let child_run = Run::new(None, None, None, None).with_parent_run_id(parent_run.id.clone());
        let child_id = child_run.id.clone();
        repo.create(&child_run).unwrap();

        let loaded = repo.get_by_id(&child_id).unwrap().unwrap();
        assert_eq!(loaded.parent_run_id, Some(parent_run.id.clone()));
    }

    #[test]
    fn test_parent_run_id_defaults_none() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let run = Run::new(None, None, None, None);
        let id = run.id.clone();
        repo.create(&run).unwrap();

        let loaded = repo.get_by_id(&id).unwrap().unwrap();
        assert!(loaded.parent_run_id.is_none());
    }

    #[test]
    fn test_list_by_parent() {
        let db = test_db();
        let repo = RunRepository::new(&db);

        let parent_run = Run::new(None, None, None, None);
        repo.create(&parent_run).unwrap();

        let child1 = Run::new(None, None, None, None).with_parent_run_id(parent_run.id.clone());
        repo.create(&child1).unwrap();

        let child2 = Run::new(None, None, None, None).with_parent_run_id(parent_run.id.clone());
        repo.create(&child2).unwrap();

        let unrelated = Run::new(None, None, None, None);
        repo.create(&unrelated).unwrap();

        let children = repo.list_by_parent(&parent_run.id).unwrap();
        assert_eq!(children.len(), 2);
    }

    // ── LearningRepository Tests ──

    fn make_learning_record(run_id: &str, issue: u64, score: f32) -> LearningRecord {
        LearningRecord {
            id: uuid::Uuid::new_v4().to_string(),
            pattern_type: crate::types::PatternType::FixPattern,
            description: format!("Learning for issue {issue}"),
            issue_labels: vec!["bug".into()],
            issue_title: format!("Issue {issue}"),
            changed_files: vec!["src/main.rs".into()],
            diff_summary: "1 file, +5/-2 lines".into(),
            outcome: "success".into(),
            success_score: score,
            source_run_id: run_id.to_string(),
            source_issue: issue,
            embedding_text: format!("Learning for issue {issue} Issue {issue} bug"),
            what_worked: vec!["fix pattern A".into()],
            what_failed: vec![],
            patterns_to_reuse: vec!["pattern A".into()],
            patterns_to_avoid: vec![],
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    #[test]
    fn test_learnings_table_created() {
        let db = test_db();
        let conn = db.conn();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='learnings'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "learnings table should exist after migration");
    }

    #[test]
    fn test_learning_repository_create_and_list() {
        let db = test_db();
        let run_repo = RunRepository::new(&db);
        let learning_repo = LearningRepository::new(&db);

        let run = Run::new(None, None, None, None);
        run_repo.create(&run).unwrap();

        let record = make_learning_record(&run.id, 1, 0.9);
        learning_repo.create(&record).unwrap();

        let records = learning_repo.list_by_run(&run.id).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].source_issue, 1);
        assert_eq!(records[0].success_score, 0.9);
        assert_eq!(records[0].pattern_type, "fix_pattern");
    }

    #[test]
    fn test_learning_repository_list_recent() {
        let db = test_db();
        let run_repo = RunRepository::new(&db);
        let learning_repo = LearningRepository::new(&db);

        let run = Run::new(None, None, None, None);
        run_repo.create(&run).unwrap();

        for i in 1..=5 {
            let record = make_learning_record(&run.id, i, 0.8);
            learning_repo.create(&record).unwrap();
        }

        let recent = learning_repo.list_recent(3).unwrap();
        assert_eq!(recent.len(), 3);

        let all = learning_repo.list_recent(100).unwrap();
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn test_learning_repository_count() {
        let db = test_db();
        let run_repo = RunRepository::new(&db);
        let learning_repo = LearningRepository::new(&db);

        assert_eq!(learning_repo.count().unwrap(), 0);

        let run = Run::new(None, None, None, None);
        run_repo.create(&run).unwrap();

        learning_repo
            .create(&make_learning_record(&run.id, 1, 0.7))
            .unwrap();
        learning_repo
            .create(&make_learning_record(&run.id, 2, 0.8))
            .unwrap();

        assert_eq!(learning_repo.count().unwrap(), 2);
    }
}

fn artifact_kind_str(kind: &ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::PrUrl => "pr_url",
        ArtifactKind::Diff => "diff",
        ArtifactKind::ReviewComments => "review_comments",
        ArtifactKind::TestResults => "test_results",
        ArtifactKind::Dialogue => "dialogue",
        ArtifactKind::Plan => "plan",
    }
}

fn parse_artifact_kind(s: &str) -> ArtifactKind {
    match s {
        "pr_url" => ArtifactKind::PrUrl,
        "diff" => ArtifactKind::Diff,
        "review_comments" => ArtifactKind::ReviewComments,
        "test_results" => ArtifactKind::TestResults,
        "dialogue" => ArtifactKind::Dialogue,
        "plan" => ArtifactKind::Plan,
        _ => ArtifactKind::Dialogue,
    }
}

// ── ApprovalRepository ──

/// Repository for approval CRUD operations.
pub struct ApprovalRepository<'a> {
    db: &'a Db,
}

impl<'a> ApprovalRepository<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Insert a new approval record.
    pub fn create(&self, approval: &Approval) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO approvals (id, run_id, decision, approved_by, approved_at, notes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                approval.id,
                approval.run_id,
                serde_json::to_string(&approval.decision)
                    .unwrap()
                    .trim_matches('"'),
                approval.approved_by,
                datetime_to_rfc3339(&approval.approved_at),
                approval.notes,
            ],
        )?;
        Ok(())
    }

    /// List approvals for a run, ordered by time.
    pub fn list_by_run(&self, run_id: &str) -> Result<Vec<Approval>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, decision, approved_by, approved_at, notes
             FROM approvals WHERE run_id = ?1 ORDER BY approved_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            let decision_str: String = row.get(2)?;
            let decision = match decision_str.as_str() {
                "approved" => ApprovalDecision::Approved,
                "cancelled" => ApprovalDecision::Cancelled,
                other => {
                    tracing::warn!(
                        value = other,
                        "unknown approval decision in DB, defaulting to Cancelled"
                    );
                    ApprovalDecision::Cancelled
                }
            };
            Ok(Approval {
                id: row.get(0)?,
                run_id: row.get(1)?,
                decision,
                approved_by: row.get(3)?,
                approved_at: required_datetime(row, 4)?,
                notes: row.get(5)?,
            })
        })?;
        let mut approvals = Vec::new();
        for row in rows {
            approvals.push(row?);
        }
        Ok(approvals)
    }
}

// ── ArtifactRepository ──

/// Repository for artifact CRUD operations.
pub struct ArtifactRepository<'a> {
    db: &'a Db,
}

impl<'a> ArtifactRepository<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Insert a new artifact.
    pub fn create(&self, artifact: &Artifact) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO artifacts (id, run_id, kind, path, url, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                artifact.id,
                artifact.run_id,
                artifact_kind_str(&artifact.kind),
                artifact.path,
                artifact.url,
                datetime_to_rfc3339(&artifact.created_at),
            ],
        )?;
        Ok(())
    }

    /// List artifacts for a run, ordered by creation time.
    pub fn list_by_run(&self, run_id: &str) -> Result<Vec<Artifact>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, kind, path, url, created_at
             FROM artifacts WHERE run_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            let kind_str: String = row.get(2)?;
            let kind = parse_artifact_kind(&kind_str);
            Ok(Artifact {
                id: row.get(0)?,
                run_id: row.get(1)?,
                kind,
                path: row.get(3)?,
                url: row.get(4)?,
                created_at: required_datetime(row, 5)?,
            })
        })?;
        let mut artifacts = Vec::new();
        for row in rows {
            artifacts.push(row?);
        }
        Ok(artifacts)
    }
}

// ── LearningSummary ──

/// Lightweight summary of a learning record from SQLite metadata.
#[derive(Debug, Clone)]
pub struct LearningSummary {
    pub id: String,
    pub pattern_type: String,
    pub source_run_id: String,
    pub source_issue: u64,
    pub outcome: String,
    pub success_score: f32,
    pub description: String,
    pub issue_title: String,
    pub diff_summary: String,
    pub created_at: String,
}

// ── LearningRepository ──

/// Repository for learning record metadata CRUD operations.
pub struct LearningRepository<'a> {
    db: &'a Db,
}

impl<'a> LearningRepository<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Insert a learning record metadata row.
    pub fn create(&self, record: &LearningRecord) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO learnings (id, pattern_type, source_run_id, source_issue,
             outcome, success_score, description, issue_title, diff_summary, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                record.id,
                record.pattern_type.to_string(),
                record.source_run_id,
                record.source_issue as i64,
                record.outcome,
                record.success_score,
                record.description,
                record.issue_title,
                record.diff_summary,
                record.created_at,
            ],
        )?;
        Ok(())
    }

    /// List learning records for a specific run.
    pub fn list_by_run(&self, run_id: &str) -> Result<Vec<LearningSummary>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, pattern_type, source_run_id, source_issue, outcome,
             success_score, description, issue_title, diff_summary, created_at
             FROM learnings WHERE source_run_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            Ok(LearningSummary {
                id: row.get(0)?,
                pattern_type: row.get(1)?,
                source_run_id: row.get(2)?,
                source_issue: row.get::<_, i64>(3)? as u64,
                outcome: row.get(4)?,
                success_score: row.get(5)?,
                description: row.get(6)?,
                issue_title: row.get(7)?,
                diff_summary: row.get(8)?,
                created_at: row.get(9)?,
            })
        })?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// List most recent learning records.
    pub fn list_recent(&self, limit: u32) -> Result<Vec<LearningSummary>, DatabaseError> {
        let conn = self.db.conn();
        let mut stmt = conn.prepare(
            "SELECT id, pattern_type, source_run_id, source_issue, outcome,
             success_score, description, issue_title, diff_summary, created_at
             FROM learnings ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(LearningSummary {
                id: row.get(0)?,
                pattern_type: row.get(1)?,
                source_run_id: row.get(2)?,
                source_issue: row.get::<_, i64>(3)? as u64,
                outcome: row.get(4)?,
                success_score: row.get(5)?,
                description: row.get(6)?,
                issue_title: row.get(7)?,
                diff_summary: row.get(8)?,
                created_at: row.get(9)?,
            })
        })?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// Count total learning records.
    pub fn count(&self) -> Result<u32, DatabaseError> {
        let conn = self.db.conn();
        let count: u32 = conn.query_row("SELECT COUNT(*) FROM learnings", [], |row| row.get(0))?;
        Ok(count)
    }
}

/// Cosine similarity between two vectors. Returns value in [-1, 1].
fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut norm_a, mut norm_b) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b.iter()) {
        let (x, y) = (*x as f64, *y as f64);
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 { 0.0 } else { dot / denom }
}

pub struct SatTrajectoryRepository<'a> {
    db: &'a Db,
}

impl<'a> SatTrajectoryRepository<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    pub fn insert_trajectory(
        &self,
        trajectory: &crate::types::SatTrajectory,
    ) -> Result<(), DatabaseError> {
        let conn = self.db.conn();
        conn.execute(
            "INSERT INTO sat_trajectories (id, run_id, issue_number, issue_type, issue_title,
             code_diff_hash, blended_score, verdict, patterns_applied, embedding, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                trajectory.id,
                trajectory.run_id,
                trajectory.issue_number.map(|n| n as i64),
                trajectory.issue_type,
                trajectory.issue_title,
                trajectory.code_diff_hash,
                trajectory.blended_score,
                trajectory.verdict,
                serde_json::to_string(&trajectory.patterns_applied).unwrap_or_default(),
                trajectory
                    .embedding
                    .iter()
                    .flat_map(|f| f.to_le_bytes())
                    .collect::<Vec<u8>>(),
                trajectory.created_at,
            ],
        )?;

        for persona in &trajectory.persona_results {
            conn.execute(
                "INSERT INTO sat_persona_results (id, trajectory_id, persona, score,
                 criterion_pass_count, criterion_total)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    persona.id,
                    persona.trajectory_id,
                    persona.persona,
                    persona.score,
                    persona.criterion_pass_count as i64,
                    persona.criterion_total as i64,
                ],
            )?;

            for criterion in &persona.criteria {
                conn.execute(
                    "INSERT INTO sat_criterion_results (id, persona_result_id,
                     criterion_name, passed, judge_reasoning)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        criterion.id,
                        criterion.persona_result_id,
                        criterion.criterion_name,
                        criterion.passed as i64,
                        criterion.judge_reasoning,
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub fn find_similar_trajectories(
        &self,
        query_embedding: &[f32],
        k: usize,
        verdict_filter: Option<&str>,
    ) -> Result<Vec<crate::types::SatTrajectory>, DatabaseError> {
        let conn = self.db.conn();
        let mut sql = String::from(
            "SELECT id, run_id, issue_number, issue_type, issue_title,
             code_diff_hash, blended_score, verdict, patterns_applied, embedding, created_at
             FROM sat_trajectories WHERE 1=1",
        );
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(v) = verdict_filter {
            sql.push_str(" AND verdict = ?");
            params_vec.push(Box::new(v.to_string()));
        }

        // Fetch a reasonable candidate pool, then rank by cosine similarity in Rust
        sql.push_str(" ORDER BY created_at DESC LIMIT 100");

        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(&param_refs[..], |row| {
            let embedding_bytes: Vec<u8> = row.get(9)?;
            let embedding: Vec<f32> = embedding_bytes
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect();

            let patterns_applied: Vec<String> =
                serde_json::from_str(&row.get::<_, Option<String>>(8)?.unwrap_or_default())
                    .unwrap_or_default();

            Ok(crate::types::SatTrajectory {
                id: row.get(0)?,
                run_id: row.get(1)?,
                issue_number: row.get::<_, Option<i64>>(2)?.map(|n| n as u64),
                issue_type: row.get(3)?,
                issue_title: row.get(4)?,
                code_diff_hash: row.get(5)?,
                blended_score: row.get(6)?,
                verdict: row.get(7)?,
                patterns_applied,
                embedding,
                created_at: row.get(10)?,
                persona_results: Vec::new(),
            })
        })?;

        let mut trajectories = Vec::new();
        for row in rows {
            trajectories.push(row?);
        }

        // Rank by cosine similarity to query_embedding
        if !query_embedding.is_empty() {
            trajectories.sort_by(|a, b| {
                let sim_a = cosine_similarity(query_embedding, &a.embedding);
                let sim_b = cosine_similarity(query_embedding, &b.embedding);
                sim_b
                    .partial_cmp(&sim_a)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }

        trajectories.truncate(k);
        Ok(trajectories)
    }

    pub fn get_trajectory_with_criteria(
        &self,
        trajectory_id: &str,
    ) -> Result<Option<crate::types::SatTrajectory>, DatabaseError> {
        let conn = self.db.conn();

        let mut stmt = conn.prepare(
            "SELECT id, run_id, issue_number, issue_type, issue_title,
             code_diff_hash, blended_score, verdict, patterns_applied, embedding, created_at
             FROM sat_trajectories WHERE id = ?1",
        )?;
        let trajectory = stmt.query_row(params![trajectory_id], |row| {
            let embedding_bytes: Vec<u8> = row.get(9)?;
            let embedding: Vec<f32> = embedding_bytes
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect();

            let patterns_applied: Vec<String> =
                serde_json::from_str(&row.get::<_, Option<String>>(8)?.unwrap_or_default())
                    .unwrap_or_default();

            Ok(crate::types::SatTrajectory {
                id: row.get(0)?,
                run_id: row.get(1)?,
                issue_number: row.get::<_, Option<i64>>(2)?.map(|n| n as u64),
                issue_type: row.get(3)?,
                issue_title: row.get(4)?,
                code_diff_hash: row.get(5)?,
                blended_score: row.get(6)?,
                verdict: row.get(7)?,
                patterns_applied,
                embedding,
                created_at: row.get(10)?,
                persona_results: Vec::new(),
            })
        });

        match trajectory {
            Ok(mut t) => {
                let mut stmt = conn.prepare(
                    "SELECT id, trajectory_id, persona, score, criterion_pass_count, criterion_total
                     FROM sat_persona_results WHERE trajectory_id = ?1",
                )?;
                let persona_rows = stmt.query_map(params![trajectory_id], |row| {
                    Ok(crate::types::SatPersonaResult {
                        id: row.get(0)?,
                        trajectory_id: row.get(1)?,
                        persona: row.get(2)?,
                        score: row.get(3)?,
                        criterion_pass_count: row.get::<_, i64>(4)? as u32,
                        criterion_total: row.get::<_, i64>(5)? as u32,
                        criteria: Vec::new(),
                    })
                })?;

                for persona_row in persona_rows {
                    let mut persona = persona_row?;
                    let mut c_stmt = conn.prepare(
                        "SELECT id, persona_result_id, criterion_name, passed, judge_reasoning
                         FROM sat_criterion_results WHERE persona_result_id = ?1",
                    )?;
                    let crit_rows = c_stmt.query_map(params![persona.id], |row| {
                        Ok(crate::types::SatCriterionResult {
                            id: row.get(0)?,
                            persona_result_id: row.get(1)?,
                            criterion_name: row.get(2)?,
                            passed: row.get::<_, i64>(3)? != 0,
                            judge_reasoning: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        })
                    })?;
                    for crit_row in crit_rows {
                        persona.criteria.push(crit_row?);
                    }
                    t.persona_results.push(persona);
                }

                Ok(Some(t))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(DatabaseError::Sqlite(e)),
        }
    }
}
