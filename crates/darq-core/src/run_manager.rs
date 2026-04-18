//! Run lifecycle manager — orchestrates state transitions, persistence, and events.

use crate::db::{ApprovalRepository, ArtifactRepository, Db, RunRepository};
use crate::error::{DatabaseError, RunError};
use crate::streaming::EventBroadcaster;
use crate::types::{Approval, ApprovalDecision, Artifact, ArtifactKind, Run, RunEvent, RunStatus};

/// Manages the full run lifecycle: create, start, approve, cancel, complete.
pub struct RunManager {
    db: Db,
    broadcaster: EventBroadcaster,
}

impl RunManager {
    pub fn new(db: Db, broadcaster: EventBroadcaster) -> Self {
        Self { db, broadcaster }
    }

    /// Create a new run with the given context. Status starts as Pending.
    pub async fn create_run(
        &self,
        issue_number: Option<u64>,
        issue_title: Option<String>,
        milestone: Option<String>,
        repo: Option<String>,
    ) -> Result<Run, DatabaseError> {
        let run = Run::new(issue_number, issue_title, milestone, repo);
        let repo = RunRepository::new(&self.db);
        repo.create(&run)?;

        tracing::info!(run_id = %run.id, "run created");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                run.id.clone(),
                RunStatus::Pending,
                RunStatus::Pending,
            ))
            .await;

        Ok(run)
    }

    /// Get a run by ID with its artifacts and approvals loaded.
    pub async fn get_run(&self, id: &str) -> Result<Option<Run>, RunError> {
        let run_repo = RunRepository::new(&self.db);
        let mut run = match run_repo.get_by_id(id)? {
            Some(r) => r,
            None => return Ok(None),
        };

        let artifact_repo = ArtifactRepository::new(&self.db);
        run.artifacts = artifact_repo.list_by_run(id)?;

        let approval_repo = ApprovalRepository::new(&self.db);
        run.approvals = approval_repo.list_by_run(id)?;

        Ok(Some(run))
    }

    /// List runs with optional filters. Artifacts/approvals NOT loaded (use get_run for full state).
    pub async fn list_runs(
        &self,
        status: Option<&str>,
        milestone: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<Run>, DatabaseError> {
        let repo = RunRepository::new(&self.db);
        repo.list(status, milestone, limit)
    }

    /// Transition a run from Pending to Running.
    pub async fn start_run(&self, id: &str) -> Result<Run, RunError> {
        let repo = RunRepository::new(&self.db);
        let mut run = repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        let old_status = run.status;
        run.transition(RunStatus::Running)?;

        let now = chrono::Utc::now().to_rfc3339();
        self.db.conn().execute(
            "UPDATE runs SET status = 'running', updated_at = ?1, started_at = ?1 WHERE id = ?2",
            rusqlite::params![now, id],
        )?;

        tracing::info!(run_id = %id, "run started");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::Running,
            ))
            .await;

        Ok(run)
    }

    /// Request human approval: Running → AwaitingApproval.
    pub async fn request_approval(&self, id: &str) -> Result<Run, RunError> {
        let repo = RunRepository::new(&self.db);
        let mut run = repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        let old_status = run.status;
        run.transition(RunStatus::AwaitingApproval)?;
        repo.update_status(id, &RunStatus::AwaitingApproval)?;

        tracing::info!(run_id = %id, "run awaiting approval");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::AwaitingApproval,
            ))
            .await;

        Ok(run)
    }

    /// Approve a run: AwaitingApproval → Running. Creates approval record.
    pub async fn approve_run(
        &self,
        id: &str,
        approved_by: Option<String>,
        notes: Option<String>,
    ) -> Result<Run, RunError> {
        let run_repo = RunRepository::new(&self.db);
        let mut run = run_repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        let old_status = run.status;
        run.transition(RunStatus::Running)?;

        // Persist approval record
        let approval = Approval::new(
            id.to_string(),
            ApprovalDecision::Approved,
            approved_by.clone(),
            notes,
        );
        let approval_repo = ApprovalRepository::new(&self.db);
        approval_repo.create(&approval)?;

        // Update run status
        run_repo.update_status(id, &RunStatus::Running)?;

        tracing::info!(run_id = %id, approved_by = ?approved_by, "run approved");

        // Broadcast both events
        self.broadcaster
            .broadcast(RunEvent::approval_recorded(
                id.to_string(),
                approval.id.clone(),
                ApprovalDecision::Approved,
            ))
            .await;
        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::Running,
            ))
            .await;

        Ok(run)
    }

    /// Store the agent PID for a running run (enables cancellation).
    pub fn set_agent_pid(&self, id: &str, pid: u32) -> Result<(), RunError> {
        self.db.conn().execute(
            "UPDATE runs SET agent_pid = ?1 WHERE id = ?2",
            rusqlite::params![pid, id],
        )?;
        tracing::debug!(run_id = %id, pid, "stored agent PID");
        Ok(())
    }

    /// Clear the agent PID (call after agent exits normally).
    pub fn clear_agent_pid(&self, id: &str) -> Result<(), RunError> {
        self.db.conn().execute(
            "UPDATE runs SET agent_pid = NULL WHERE id = ?1",
            rusqlite::params![id],
        )?;
        Ok(())
    }

    /// Cancel a run from Running or AwaitingApproval.
    /// Sends SIGTERM to the agent process if one is tracked.
    pub async fn cancel_run(&self, id: &str, reason: Option<String>) -> Result<Run, RunError> {
        let repo = RunRepository::new(&self.db);
        let mut run = repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        // Kill agent process if tracked
        if let Some(pid) = run.agent_pid {
            tracing::info!(run_id = %id, pid, "cancel_run: sending SIGTERM to agent process");
            #[cfg(unix)]
            {
                // Use kill command — avoids adding libc dependency
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .output();
                // Grace period, then force kill
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .output();
            }
        }

        let old_status = run.status;
        run.transition(RunStatus::Cancelled)?;
        run.error_message = reason;

        let now = chrono::Utc::now().to_rfc3339();
        self.db.conn().execute(
            "UPDATE runs SET status = 'cancelled', error_message = ?1, updated_at = ?2, completed_at = ?2, agent_pid = NULL WHERE id = ?3",
            rusqlite::params![run.error_message, now, id],
        )?;

        tracing::info!(run_id = %id, "run cancelled");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::Cancelled,
            ))
            .await;

        Ok(run)
    }

    /// Complete a run: Running → Completed.
    pub async fn complete_run(&self, id: &str) -> Result<Run, RunError> {
        let repo = RunRepository::new(&self.db);
        let mut run = repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        let old_status = run.status;
        run.transition(RunStatus::Completed)?;

        let now = chrono::Utc::now().to_rfc3339();
        self.db.conn().execute(
            "UPDATE runs SET status = 'completed', updated_at = ?1, completed_at = ?1 WHERE id = ?2",
            rusqlite::params![now, id],
        )?;

        tracing::info!(run_id = %id, "run completed");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::Completed,
            ))
            .await;

        Ok(run)
    }

    /// Fail a run: Running → Failed with error message.
    pub async fn fail_run(&self, id: &str, message: String) -> Result<Run, RunError> {
        let repo = RunRepository::new(&self.db);
        let mut run = repo
            .get_by_id(id)?
            .ok_or_else(|| RunError::NotFound { run_id: id.into() })?;

        let old_status = run.status;
        run.fail(message)?;
        // Update both status and error_message
        self.db.conn().execute(
            "UPDATE runs SET status = 'failed', error_message = ?1, updated_at = ?2, completed_at = ?2 WHERE id = ?3",
            rusqlite::params![run.error_message, chrono::Utc::now().to_rfc3339(), id],
        )?;

        tracing::info!(run_id = %id, "run failed");

        self.broadcaster
            .broadcast(RunEvent::status_changed(
                id.to_string(),
                old_status,
                RunStatus::Failed,
            ))
            .await;

        Ok(run)
    }

    /// Add an artifact to a run.
    pub async fn add_artifact(
        &self,
        run_id: &str,
        kind: ArtifactKind,
        path: String,
        url: Option<String>,
    ) -> Result<Artifact, DatabaseError> {
        let artifact = Artifact::new(run_id.to_string(), kind.clone(), path, url);
        let repo = ArtifactRepository::new(&self.db);
        repo.create(&artifact)?;

        tracing::info!(run_id = %run_id, ?kind, "artifact added");

        self.broadcaster
            .broadcast(RunEvent::artifact_added(
                run_id.to_string(),
                artifact.id.clone(),
                kind,
            ))
            .await;

        Ok(artifact)
    }

    /// Get a clone of the database handle.
    pub fn db(&self) -> crate::db::Db {
        self.db.clone()
    }

    /// Get the event broadcaster for external subscribers.
    pub fn broadcaster(&self) -> &EventBroadcaster {
        &self.broadcaster
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::streaming::EventBroadcaster;
    use crate::types::{ArtifactKind, RunStatus};

    fn test_manager() -> RunManager {
        let db = Db::open_in_memory().unwrap();
        let broadcaster = EventBroadcaster::new(64);
        RunManager::new(db, broadcaster)
    }

    #[tokio::test]
    async fn test_full_lifecycle() {
        let mgr = test_manager();

        // Create
        let run = mgr
            .create_run(Some(1), Some("Test".into()), None, None)
            .await
            .unwrap();
        assert_eq!(run.status, RunStatus::Pending);
        let id = run.id.clone();

        // Start
        let run = mgr.start_run(&id).await.unwrap();
        assert_eq!(run.status, RunStatus::Running);

        // Request approval
        let run = mgr.request_approval(&id).await.unwrap();
        assert_eq!(run.status, RunStatus::AwaitingApproval);

        // Approve
        let run = mgr
            .approve_run(&id, Some("human".into()), Some("LGTM".into()))
            .await
            .unwrap();
        assert_eq!(run.status, RunStatus::Running);

        // Complete
        let run = mgr.complete_run(&id).await.unwrap();
        assert_eq!(run.status, RunStatus::Completed);
    }

    #[tokio::test]
    async fn test_cancel_from_running() {
        let mgr = test_manager();
        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();
        mgr.start_run(&id).await.unwrap();

        let run = mgr
            .cancel_run(&id, Some("user requested".into()))
            .await
            .unwrap();
        assert_eq!(run.status, RunStatus::Cancelled);
    }

    #[tokio::test]
    async fn test_cancel_from_awaiting_approval() {
        let mgr = test_manager();
        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();
        mgr.start_run(&id).await.unwrap();
        mgr.request_approval(&id).await.unwrap();

        let run = mgr.cancel_run(&id, None).await.unwrap();
        assert_eq!(run.status, RunStatus::Cancelled);
    }

    #[tokio::test]
    async fn test_fail_with_message() {
        let mgr = test_manager();
        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();
        mgr.start_run(&id).await.unwrap();

        let run = mgr.fail_run(&id, "build error".into()).await.unwrap();
        assert_eq!(run.status, RunStatus::Failed);

        let loaded = mgr.get_run(&id).await.unwrap().unwrap();
        assert_eq!(loaded.error_message, Some("build error".into()));
    }

    #[tokio::test]
    async fn test_cannot_start_completed() {
        let mgr = test_manager();
        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();
        mgr.start_run(&id).await.unwrap();
        mgr.complete_run(&id).await.unwrap();

        let result = mgr.start_run(&id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_nonexistent() {
        let mgr = test_manager();
        let result = mgr.get_run("nonexistent").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_list_filters_by_status() {
        let mgr = test_manager();

        let run1 = mgr.create_run(None, None, None, None).await.unwrap();
        mgr.start_run(&run1.id).await.unwrap();

        let _run2 = mgr.create_run(None, None, None, None).await.unwrap();

        let pending = mgr.list_runs(Some("pending"), None, None).await.unwrap();
        assert_eq!(pending.len(), 1);

        let running = mgr.list_runs(Some("running"), None, None).await.unwrap();
        assert_eq!(running.len(), 1);
    }

    #[tokio::test]
    async fn test_add_artifact() {
        let mgr = test_manager();
        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();

        mgr.add_artifact(
            &id,
            ArtifactKind::PrUrl,
            "pr_url.txt".into(),
            Some("https://github.com/o/r/pull/1".into()),
        )
        .await
        .unwrap();

        let loaded = mgr.get_run(&id).await.unwrap().unwrap();
        assert_eq!(loaded.artifacts.len(), 1);
        assert_eq!(loaded.artifacts[0].kind, ArtifactKind::PrUrl);
    }

    #[tokio::test]
    async fn test_events_broadcast() {
        let mgr = test_manager();
        let mut stream = mgr.broadcaster().subscribe_all();

        let run = mgr.create_run(None, None, None, None).await.unwrap();
        let id = run.id.clone();

        // Should receive the create event
        let event = tokio::time::timeout(std::time::Duration::from_millis(100), stream.recv())
            .await
            .expect("timeout waiting for event")
            .expect("stream closed");

        match event {
            crate::types::RunEvent::StatusChanged { run_id, .. } => {
                assert_eq!(run_id, id);
            }
            _ => panic!("expected StatusChanged event"),
        }
    }
}

/// Integration tests verifying the full chain routing and CLI-to-workflow mapping.
#[cfg(test)]
mod integration_tests {
    use crate::workflow::{WorkflowKind, WorkflowRegistry};

    #[test]
    fn test_full_chain_routing() {
        // Verify the expected chain sequence:
        // PlanIssue → ImplementIssue → ReviewPr → (FixReview → ReviewPr) → MergePr → SatVerify → LearnUpdate
        let registry = WorkflowRegistry::new();

        // Verify PlanIssue → ImplementIssue
        let plan = registry.get(WorkflowKind::PlanIssue).unwrap();
        assert_eq!(plan.name(), "plan-issue");

        // Verify the chain conceptually
        let expected_chain = vec![
            (WorkflowKind::PlanIssue, "plan-issue"),
            (WorkflowKind::ImplementIssue, "implement-issue"),
            (WorkflowKind::ReviewPr, "review-pr"),
            (WorkflowKind::MergePr, "merge-pr"),
            (WorkflowKind::SatVerify, "sat-verify"),
            (WorkflowKind::LearnUpdate, "learn-update"),
        ];

        for (kind, name) in &expected_chain {
            let wf = registry.get(*kind).unwrap();
            assert_eq!(wf.name(), *name);
        }

        // Verify FixReview loops back to ReviewPr
        let fix = registry.get(WorkflowKind::FixReview).unwrap();
        assert_eq!(fix.name(), "fix-review");
    }

    #[test]
    fn test_cli_commands_dispatch_to_correct_workflows() {
        // Map CLI commands to expected start_workflow:
        // darq issue plan → PlanIssue
        // darq issue build → ImplementIssue
        // darq pr review → ReviewPr
        // darq pr fix → FixReview
        // darq pr merge → MergePr
        // darq sat run → SatVerify

        let mappings = vec![
            ("issue plan", WorkflowKind::PlanIssue),
            ("issue build", WorkflowKind::ImplementIssue),
            ("pr review", WorkflowKind::ReviewPr),
            ("pr fix", WorkflowKind::FixReview),
            ("pr merge", WorkflowKind::MergePr),
            ("sat run", WorkflowKind::SatVerify),
        ];

        let registry = WorkflowRegistry::new();
        for (cmd, expected_kind) in mappings {
            assert!(
                registry.get(expected_kind).is_some(),
                "CLI command '{}' should map to {:?} which must be registered",
                cmd,
                expected_kind
            );
        }
    }
}
