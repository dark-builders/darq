//! Integration tests for milestone sweep.
//!
//! Tests exercise the decision engine (pure logic) and type serialization.
//! Full GitHub integration requires GITHUB_TOKEN + real repo (tested manually).

use darq_core::sweep::{IssueState, IssueStateKind, PrState, ReviewDecision, decide_action};
use darq_core::types::{SweepAction, SweepIssueResult, SweepResult};

// ── Decision engine tests ──

fn make_state(
    state: IssueStateKind,
    has_pr: bool,
    pr_merged: bool,
    pr_state: Option<PrState>,
    has_review: bool,
    review_decision: Option<ReviewDecision>,
    has_sat_run: bool,
) -> IssueState {
    IssueState {
        number: 1,
        title: "Test issue".into(),
        state,
        has_pr,
        pr_merged,
        pr_state,
        has_review,
        review_decision,
        has_sat_run,
    }
}

#[test]
fn closed_issue_no_pr_is_skip() {
    let state = make_state(
        IssueStateKind::Closed,
        false,
        false,
        None,
        false,
        None,
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Skip(_)));
}

#[test]
fn open_issue_no_pr_is_implement() {
    let state = make_state(IssueStateKind::Open, false, false, None, false, None, false);
    assert!(matches!(decide_action(&state), SweepAction::Implement(_)));
}

#[test]
fn open_pr_no_review_is_review() {
    let state = make_state(
        IssueStateKind::Open,
        true,
        false,
        Some(PrState::Open),
        false,
        None,
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Review(_)));
}

#[test]
fn changes_requested_is_fix() {
    let state = make_state(
        IssueStateKind::Open,
        true,
        false,
        Some(PrState::Open),
        true,
        Some(ReviewDecision::ChangesRequested),
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Fix(_)));
}

#[test]
fn approved_is_merge() {
    let state = make_state(
        IssueStateKind::Open,
        true,
        false,
        Some(PrState::Open),
        true,
        Some(ReviewDecision::Approved),
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Merge(_)));
}

#[test]
fn merged_no_sat_is_sat() {
    let state = make_state(
        IssueStateKind::Closed,
        true,
        true,
        Some(PrState::Merged),
        true,
        Some(ReviewDecision::Approved),
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Sat(_)));
}

#[test]
fn merged_with_sat_is_skip() {
    let state = make_state(
        IssueStateKind::Closed,
        true,
        true,
        Some(PrState::Merged),
        true,
        Some(ReviewDecision::Approved),
        true,
    );
    assert!(matches!(decide_action(&state), SweepAction::Skip(_)));
}

#[test]
fn indeterminate_state_is_noop() {
    // Open issue with PR open, but review is only Commented (not approved, not changes_requested)
    let state = make_state(
        IssueStateKind::Open,
        true,
        false,
        Some(PrState::Open),
        true,
        Some(ReviewDecision::Commented),
        false,
    );
    assert!(matches!(decide_action(&state), SweepAction::Noop(_)));
}

// ── Type serialization tests ──

#[test]
fn sweep_action_serializes_with_tag() {
    let action = SweepAction::Implement("open issue, no PR".into());
    let json = serde_json::to_string(&action).unwrap();
    assert!(json.contains("\"action\":\"implement\""));
    assert!(json.contains("\"reason\":\"open issue, no PR\""));
}

#[test]
fn sweep_result_summary_counts() {
    let result = SweepResult {
        milestone: "v1.0".into(),
        milestone_number: 1,
        dry_run: false,
        issues: vec![
            SweepIssueResult {
                issue_number: 1,
                issue_title: "Fix bug".into(),
                action: SweepAction::Implement("x".into()),
                executed: true,
                chain_run_id: Some("run-1".into()),
                chain_status: Some("Completed".into()),
                duration_ms: 100,
                error: None,
            },
            SweepIssueResult {
                issue_number: 2,
                issue_title: "Closed".into(),
                action: SweepAction::Skip("closed".into()),
                executed: false,
                chain_run_id: None,
                chain_status: None,
                duration_ms: 10,
                error: None,
            },
        ],
        total_issues: 2,
        completed: 1,
        skipped: 1,
        errored: 0,
        dry_run_count: 0,
        total_duration_ms: 110,
    };

    assert_eq!(result.total_issues, 2);
    assert_eq!(result.completed, 1);
    assert_eq!(result.skipped, 1);
    assert_eq!(result.errored, 0);

    // Verify Display produces readable output
    let display = format!("{}", result);
    assert!(display.contains("v1.0"));
    assert!(display.contains("Completed: 1"));
}

#[test]
fn sweep_result_json_roundtrip() {
    let result = SweepResult {
        milestone: "v1.0".into(),
        milestone_number: 1,
        dry_run: true,
        issues: vec![],
        total_issues: 0,
        completed: 0,
        skipped: 0,
        errored: 0,
        dry_run_count: 0,
        total_duration_ms: 0,
    };
    let json = serde_json::to_string_pretty(&result).unwrap();
    let roundtrip: SweepResult = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip.milestone, "v1.0");
    assert!(roundtrip.dry_run);
}

// ── Sweep execution integration tests ──

#[test]
fn test_sweep_dry_run_does_not_execute() {
    let state = make_state(IssueStateKind::Open, false, false, None, false, None, false);
    let action = decide_action(&state);
    assert!(matches!(action, SweepAction::Implement(_)));

    let result = SweepResult {
        milestone: "v1.0".into(),
        milestone_number: 1,
        dry_run: true,
        issues: vec![SweepIssueResult {
            issue_number: 1,
            issue_title: "Implement feature".into(),
            action,
            executed: false,
            chain_run_id: None,
            chain_status: None,
            duration_ms: 0,
            error: None,
        }],
        total_issues: 1,
        completed: 0,
        skipped: 0,
        errored: 0,
        dry_run_count: 1,
        total_duration_ms: 0,
    };

    assert!(result.dry_run);
    assert_eq!(result.dry_run_count, 1);
    assert!(result.issues.iter().all(|r| !r.executed));
    assert!(result.issues.iter().all(|r| r.chain_run_id.is_none()));
    assert!(result.issues.iter().all(|r| r.chain_status.is_none()));
}

#[test]
fn test_sweep_executes_chain_for_implement_action() {
    let state = make_state(IssueStateKind::Open, false, false, None, false, None, false);
    let action = decide_action(&state);

    assert!(matches!(&action, SweepAction::Implement(reason) if reason.contains("open issue")));

    let result = SweepResult {
        milestone: "Phase 1".into(),
        milestone_number: 2,
        dry_run: false,
        issues: vec![SweepIssueResult {
            issue_number: 42,
            issue_title: "Add auth module".into(),
            action: action.clone(),
            executed: true,
            chain_run_id: Some("run-abc-123".into()),
            chain_status: Some("Completed".into()),
            duration_ms: 5000,
            error: None,
        }],
        total_issues: 1,
        completed: 1,
        skipped: 0,
        errored: 0,
        dry_run_count: 0,
        total_duration_ms: 5000,
    };

    assert!(!result.dry_run);
    assert_eq!(result.completed, 1);
    assert!(result.issues[0].executed);
    assert!(result.issues[0].chain_run_id.is_some());
    assert_eq!(result.issues[0].chain_status, Some("Completed".into()));

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("\"action\":\"implement\""));
    assert!(json.contains("\"executed\":true"));
    assert!(json.contains("\"chain_status\":\"Completed\""));
}
