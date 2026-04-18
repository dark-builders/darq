//! Integration tests for the darq-core spine.
//!
//! Tests exercise the public Api interface — the same API Phase 2 CLI will call.
//! All tests use in-memory SQLite (no disk, no side effects).

use darq_core::api::Api;
use darq_core::streaming::EventStream;
use darq_core::types::{ArtifactKind, RunEvent, RunStatus};
use std::time::Duration;

fn api() -> Api {
    Api::in_memory().expect("failed to create in-memory api")
}

// ── Test 1: Full lifecycle with event streaming ──

#[tokio::test]
async fn full_lifecycle_with_streaming() {
    let api = api();
    let mut stream = api.broadcaster().subscribe_all();

    // Create run
    let run = api
        .create_run(
            Some(42),
            Some("Fix bug".into()),
            Some("Phase 1".into()),
            Some("owner/repo".into()),
        )
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Pending);
    assert_eq!(run.issue_number, Some(42));
    let id = run.id.clone();

    // Verify create event
    let event = recv_event(&mut stream).await;
    assert_status_event(&event, &id, "pending", "pending");

    // Start
    let run = api.start_run(&id).await.unwrap();
    assert_eq!(run.status, RunStatus::Running);
    let event = recv_event(&mut stream).await;
    assert_status_event(&event, &id, "pending", "running");

    // Request approval
    let run = api.request_approval(&id).await.unwrap();
    assert_eq!(run.status, RunStatus::AwaitingApproval);
    let event = recv_event(&mut stream).await;
    assert_status_event(&event, &id, "running", "awaiting_approval");

    // Approve
    let run = api
        .approve_run(&id, Some("human@example.com".into()), Some("LGTM".into()))
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);

    // Two events: approval_recorded + status_changed
    let event1 = recv_event(&mut stream).await;
    match event1 {
        RunEvent::ApprovalRecorded {
            run_id, decision, ..
        } => {
            assert_eq!(run_id, id);
            assert_eq!(decision, darq_core::types::ApprovalDecision::Approved);
        }
        _ => panic!("expected ApprovalRecorded, got {:?}", event1),
    }

    let event2 = recv_event(&mut stream).await;
    assert_status_event(&event2, &id, "awaiting_approval", "running");

    // Complete
    let run = api.complete_run(&id).await.unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert!(run.completed_at.is_some());

    let event = recv_event(&mut stream).await;
    assert_status_event(&event, &id, "running", "completed");

    // Verify full state from SQLite
    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.status, RunStatus::Completed);
    assert_eq!(loaded.issue_number, Some(42));
    assert_eq!(loaded.issue_title, Some("Fix bug".into()));
    assert!(loaded.completed_at.is_some());
}

// ── Test 2: Failure path ──

#[tokio::test]
async fn failure_path() {
    let api = api();

    let run = api.create_run(None, None, None, None).await.unwrap();
    let id = run.id.clone();

    api.start_run(&id).await.unwrap();
    let run = api
        .fail_run(&id, "build error: missing dependency".into())
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Failed);

    // Verify error persisted in SQLite
    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.status, RunStatus::Failed);
    assert_eq!(
        loaded.error_message,
        Some("build error: missing dependency".into())
    );
    assert!(loaded.completed_at.is_some());

    // Cannot restart a failed run
    let result = api.start_run(&id).await;
    assert!(result.is_err());
}

// ── Test 3: Cancel from awaiting approval ──

#[tokio::test]
async fn cancel_from_awaiting_approval() {
    let api = api();

    let run = api.create_run(None, None, None, None).await.unwrap();
    let id = run.id.clone();

    api.start_run(&id).await.unwrap();
    api.request_approval(&id).await.unwrap();

    let run = api
        .cancel_run(&id, Some("user requested cancellation".into()))
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);

    // Verify persisted
    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.status, RunStatus::Cancelled);
    assert_eq!(
        loaded.error_message,
        Some("user requested cancellation".into())
    );
    assert!(loaded.completed_at.is_some());
}

// ── Test 4: Artifact persistence ──

#[tokio::test]
async fn artifact_persistence() {
    let api = api();

    let run = api.create_run(None, None, None, None).await.unwrap();
    let id = run.id.clone();

    // Add PR URL artifact
    api.add_artifact(
        &id,
        ArtifactKind::PrUrl,
        "pr_url.txt".into(),
        Some("https://github.com/owner/repo/pull/42".into()),
    )
    .await
    .unwrap();

    // Add diff artifact
    api.add_artifact(&id, ArtifactKind::Diff, "diff.patch".into(), None)
        .await
        .unwrap();

    // Verify both artifacts persisted
    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.artifacts.len(), 2);

    assert_eq!(loaded.artifacts[0].kind, ArtifactKind::PrUrl);
    assert_eq!(
        loaded.artifacts[0].url,
        Some("https://github.com/owner/repo/pull/42".into())
    );

    assert_eq!(loaded.artifacts[1].kind, ArtifactKind::Diff);
    assert_eq!(loaded.artifacts[1].url, None);
}

// ── Test 5: Cancel from Running state ──

#[tokio::test]
async fn cancel_from_running() {
    let api = api();

    let run = api.create_run(None, None, None, None).await.unwrap();
    let id = run.id.clone();

    api.start_run(&id).await.unwrap();
    assert_eq!(
        api.get_run(&id).await.unwrap().unwrap().status,
        RunStatus::Running
    );

    let run = api
        .cancel_run(&id, Some("abort requested".into()))
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);

    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.status, RunStatus::Cancelled);
    assert_eq!(loaded.error_message, Some("abort requested".into()));
    assert!(loaded.completed_at.is_some());
}

// ── Test 6: Approvals load via get_run ──

#[tokio::test]
async fn approvals_load_in_get_run() {
    let api = api();

    let run = api.create_run(None, None, None, None).await.unwrap();
    let id = run.id.clone();

    api.start_run(&id).await.unwrap();
    api.request_approval(&id).await.unwrap();
    api.approve_run(
        &id,
        Some("reviewer@example.com".into()),
        Some("looks good".into()),
    )
    .await
    .unwrap();

    // Verify approval persisted and loads in get_run
    let loaded = api.get_run(&id).await.unwrap().unwrap();
    assert_eq!(loaded.approvals.len(), 1);
    assert_eq!(
        loaded.approvals[0].approved_by,
        Some("reviewer@example.com".into())
    );
    assert_eq!(loaded.approvals[0].notes, Some("looks good".into()));
    assert_eq!(
        loaded.approvals[0].decision,
        darq_core::types::ApprovalDecision::Approved
    );
}

// ── Test 7: List filtering with milestone ──

#[tokio::test]
async fn list_filtering_with_milestone() {
    let api = api();

    api.create_run(None, None, Some("Phase 1".into()), None)
        .await
        .unwrap();
    api.create_run(None, None, Some("Phase 1".into()), None)
        .await
        .unwrap();
    api.create_run(None, None, Some("Phase 2".into()), None)
        .await
        .unwrap();

    let phase1 = api.list_runs(None, Some("Phase 1"), None).await.unwrap();
    assert_eq!(phase1.len(), 2);

    let phase2 = api.list_runs(None, Some("Phase 2"), None).await.unwrap();
    assert_eq!(phase2.len(), 1);

    let all = api.list_runs(None, None, None).await.unwrap();
    assert_eq!(all.len(), 3);
}

// ── Test 8: List filtering ──

#[tokio::test]
async fn list_filtering() {
    let api = api();

    // Create 3 runs with different statuses
    let run1 = api.create_run(None, None, None, None).await.unwrap();
    let run2 = api.create_run(None, None, None, None).await.unwrap();
    let run3 = api.create_run(None, None, None, None).await.unwrap();

    // run1 stays Pending
    // run2 → Running
    api.start_run(&run2.id).await.unwrap();
    // run3 → Running → Completed
    api.start_run(&run3.id).await.unwrap();
    api.complete_run(&run3.id).await.unwrap();

    // Filter by status
    let pending = api.list_runs(Some("pending"), None, None).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, run1.id);

    let running = api.list_runs(Some("running"), None, None).await.unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].id, run2.id);

    let completed = api.list_runs(Some("completed"), None, None).await.unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].id, run3.id);

    // No filter — all 3
    let all = api.list_runs(None, None, None).await.unwrap();
    assert_eq!(all.len(), 3);
}

// ── Test 9: Nonexistent run ──

#[tokio::test]
async fn nonexistent_run() {
    let api = api();

    let result = api.get_run("does-not-exist").await.unwrap();
    assert!(result.is_none());
}

// ── Helpers ──

async fn recv_event(stream: &mut EventStream) -> RunEvent {
    tokio::time::timeout(Duration::from_millis(500), stream.recv())
        .await
        .expect("timeout waiting for event")
        .expect("stream closed")
}

fn assert_status_event(event: &RunEvent, run_id: &str, from: &str, to: &str) {
    match event {
        RunEvent::StatusChanged {
            run_id: rid,
            from: f,
            to: t,
            ..
        } => {
            assert_eq!(rid, run_id, "run_id mismatch");
            assert_eq!(f.to_string(), from, "from status mismatch");
            assert_eq!(t.to_string(), to, "to status mismatch");
        }
        other => panic!("expected StatusChanged, got {:?}", other),
    }
}
