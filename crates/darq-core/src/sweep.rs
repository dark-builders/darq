//! Sweep decision engine and sweep execution orchestration.
//!
//! Pure function that maps issue/PR state to the correct next action
//! for milestone sweep execution. `execute_sweep` orchestrates the
//! full loop: GitHub → decision engine → WorkflowEngine → aggregate.

use crate::db::Db;
use crate::types::{SweepAction, SweepIssueResult, SweepResult};
use crate::workflow::WorkflowKind;
use crate::workflow::chain::{ChainConfig, ChainStatus, WorkflowEngine};
use crate::workflow::github_service::GitHubClient;

// ── SweepError ──

#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error("milestone not found: {0}")]
    MilestoneNotFound(String),

    #[error("GitHub error: {0}")]
    GitHub(String),
}

/// Simplified issue state for decision engine input.
#[derive(Debug, Clone)]
pub struct IssueState {
    pub number: u64,
    pub title: String,
    pub state: IssueStateKind,
    pub has_pr: bool,
    pub pr_merged: bool,
    pub pr_state: Option<PrState>,
    pub has_review: bool,
    pub review_decision: Option<ReviewDecision>,
    pub has_sat_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueStateKind {
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

/// Map issue state to the correct sweep action.
///
/// Decision rules (per D-02):
/// 1. Closed issue, no PR → Skip
/// 2. Closed issue, PR merged, no SAT → Sat
/// 3. Closed issue (other) → Skip
/// 4. Open issue, no PR → Implement
/// 5. Open issue, PR exists, no review → Review
/// 6. PR has changes_requested → Fix
/// 7. PR approved → Merge
/// 8. PR closed/merged unexpectedly → Noop
/// 9. Fallback → Noop
pub fn decide_action(state: &IssueState) -> SweepAction {
    // Rule 1: Closed issue, no PR → skip
    if state.state == IssueStateKind::Closed && !state.has_pr {
        return SweepAction::Skip("closed issue, no PR".into());
    }

    // Rule 2: Closed issue, PR merged, no SAT → sat
    if state.state == IssueStateKind::Closed && state.pr_merged && !state.has_sat_run {
        return SweepAction::Sat("merged PR, not SAT-verified".into());
    }

    // Rule 3: Closed issue (other) → skip
    if state.state == IssueStateKind::Closed {
        return SweepAction::Skip("closed, already processed".into());
    }

    // From here: issue is Open

    // Rule 4: No PR → implement
    if !state.has_pr {
        return SweepAction::Implement("open issue, no PR".into());
    }

    // Rule 5: PR exists, no review → review
    if !state.has_review {
        return SweepAction::Review("open PR, no reviews".into());
    }

    // Rule 6: Review requested changes → fix
    if state.review_decision == Some(ReviewDecision::ChangesRequested) {
        return SweepAction::Fix("review requested changes".into());
    }

    // Rule 7: Review approved → merge
    if state.review_decision == Some(ReviewDecision::Approved) {
        return SweepAction::Merge("PR approved".into());
    }

    // Rule 8: PR closed/merged unexpectedly → noop
    if state.pr_state == Some(PrState::Closed) || state.pr_state == Some(PrState::Merged) {
        return SweepAction::Noop("PR closed/merged but issue still open".into());
    }

    // Rule 9: Fallback → noop
    SweepAction::Noop("indeterminate state".into())
}

// ── IssueState builder ──

/// Build IssueState from GitHub API data for a single issue.
async fn build_issue_state(
    gh: &GitHubClient,
    issue: &crate::workflow::github_service::Issue,
    db: Option<&Db>,
) -> IssueState {
    let state = if issue.state == "OPEN" {
        IssueStateKind::Open
    } else {
        IssueStateKind::Closed
    };

    // Try to find PR: first via issue.pull_request, then by branch name
    let pr_number_from_ref = issue
        .pull_request
        .as_ref()
        .and_then(|pr| {
            pr.url
                .as_ref()
                .and_then(|u| u.rsplit('/').next().map(|s| s.to_string()))
        })
        .and_then(|n: String| n.parse::<u64>().ok());

    let pr_number = if let Some(num) = pr_number_from_ref {
        Some(num)
    } else {
        // Search by branch name pattern: darq/issue-{N}
        let branch = crate::workflow::issue_branch_name(issue.number);
        gh.find_pr_by_branch(&branch).await.ok().flatten()
    };

    let has_pr = pr_number.is_some();

    // If issue has a PR, inspect it
    let (pr_merged, pr_state, has_review, review_decision) = if let Some(num) = pr_number {
        // Get PR state
        let (merged, pstate) = match gh.get_pr(num).await {
            Ok(pr) => {
                let merged = pr.state == "MERGED";
                let pstate = if merged {
                    PrState::Merged
                } else if pr.state == "CLOSED" {
                    PrState::Closed
                } else {
                    PrState::Open
                };
                (merged, Some(pstate))
            }
            Err(_) => (false, None),
        };

        // Get review decision — find the strongest actionable signal across all reviews.
        // ChangesRequested > Approved > Dismissed > Commented (most restrictive wins).
        let (reviewed, decision) = match gh.list_pr_reviews(num).await {
            Ok(reviews) if !reviews.is_empty() => {
                let has_changes_requested = reviews.iter().any(|r| r.state == "CHANGES_REQUESTED");
                let has_approved = reviews.iter().any(|r| r.state == "APPROVED");
                let has_dismissed = reviews.iter().any(|r| r.state == "DISMISSED");
                let decision = if has_changes_requested {
                    ReviewDecision::ChangesRequested
                } else if has_approved {
                    ReviewDecision::Approved
                } else if has_dismissed {
                    ReviewDecision::Dismissed
                } else {
                    ReviewDecision::Commented
                };
                (true, Some(decision))
            }
            _ => (false, None),
        };

        (merged, pstate, reviewed, decision)
    } else {
        (false, None, false, None)
    };

    // SAT check: query DB for existing SAT trajectories on this issue
    let has_sat_run = if let Some(db) = db {
        match db.run(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sat_trajectories WHERE issue_number = ?1",
                    rusqlite::params![issue.number as i64],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            Ok(count > 0)
        }) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    issue = issue.number,
                    error = %e,
                    "sweep: SAT trajectory DB query failed, assuming no prior run"
                );
                false
            }
        }
    } else {
        false
    };

    IssueState {
        number: issue.number,
        title: issue.title.clone(),
        state,
        has_pr,
        pr_merged,
        pr_state,
        has_review,
        review_decision,
        has_sat_run,
    }
}

// ── Sweep execution ──

/// Execute a milestone sweep.
///
/// For each issue in the milestone, determines the next action via the
/// decision engine and optionally executes it via WorkflowEngine.
pub async fn execute_sweep(
    gh: &GitHubClient,
    engine: &WorkflowEngine,
    milestone_name: &str,
    dry_run: bool,
) -> Result<SweepResult, SweepError> {
    let start = std::time::Instant::now();

    // 1. Find milestone by name
    let milestone_number = gh
        .list_milestone_by_name(milestone_name)
        .await
        .map_err(|e| SweepError::GitHub(e.to_string()))?
        .ok_or_else(|| SweepError::MilestoneNotFound(milestone_name.to_string()))?;

    tracing::info!(
        milestone = milestone_name,
        number = milestone_number,
        "sweep: found milestone"
    );

    // 2. List all issues
    let issues = gh
        .list_all_milestone_issues(milestone_number)
        .await
        .map_err(|e| SweepError::GitHub(e.to_string()))?;

    tracing::info!(count = issues.len(), "sweep: issues found");

    // 3. Process each issue
    let mut results = Vec::new();

    for issue in &issues {
        let issue_start = std::time::Instant::now();

        // Build state and decide action
        let db = engine.api().db();
        let state = build_issue_state(gh, issue, Some(&db)).await;
        let action = decide_action(&state);

        tracing::info!(
            issue = issue.number,
            action = %action,
            "sweep: decided action"
        );

        // Execute or record
        let (executed, chain_run_id, chain_status, error) = if dry_run {
            (false, None, None, None)
        } else {
            match action_to_workflow_kind(&action) {
                Some(kind) => {
                    let chain = ChainConfig {
                        start_workflow: kind,
                        max_steps: 20,
                        pause_for_approval: true,
                        approval_gates: vec![],
                    };
                    match engine.execute_chain(issue.number, chain).await {
                        Ok(result) => {
                            let status_str = match result.status {
                                ChainStatus::Completed => "Completed",
                                ChainStatus::Paused => "Paused",
                                ChainStatus::Failed => "Failed",
                            }
                            .to_string();
                            let err = result.error.clone();
                            (true, Some(result.run_id), Some(status_str), err)
                        }
                        Err(e) => (true, None, None, Some(e.to_string())),
                    }
                }
                None => (false, None, None, None), // Skip/Noop — no execution
            }
        };

        let duration_ms = issue_start.elapsed().as_millis() as u64;

        results.push(SweepIssueResult {
            issue_number: issue.number,
            issue_title: issue.title.clone(),
            action,
            executed,
            chain_run_id,
            chain_status,
            duration_ms,
            error,
        });
    }

    // 4. Aggregate
    let total_duration_ms = start.elapsed().as_millis() as u64;
    let completed = results
        .iter()
        .filter(|r| r.chain_status.as_deref() == Some("Completed"))
        .count();
    let skipped = results.iter().filter(|r| !r.executed).count();
    let errored = results.iter().filter(|r| r.error.is_some()).count();
    let dry_run_count = if dry_run { results.len() } else { 0 };

    Ok(SweepResult {
        milestone: milestone_name.to_string(),
        milestone_number,
        dry_run,
        total_issues: results.len(),
        issues: results,
        completed,
        skipped,
        errored,
        dry_run_count,
        total_duration_ms,
    })
}

/// Map SweepAction to WorkflowKind for execution. Returns None for Skip/Noop.
fn action_to_workflow_kind(action: &SweepAction) -> Option<WorkflowKind> {
    match action {
        SweepAction::Implement(_) => Some(WorkflowKind::PlanIssue),
        SweepAction::Review(_) => Some(WorkflowKind::ReviewPr),
        SweepAction::Fix(_) => Some(WorkflowKind::FixReview),
        SweepAction::Merge(_) => Some(WorkflowKind::MergePr),
        SweepAction::Sat(_) => Some(WorkflowKind::SatVerify),
        SweepAction::Skip(_) | SweepAction::Noop(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_closed_no_pr_is_skip() {
        let state = make_state(
            IssueStateKind::Closed,
            false,
            false,
            None,
            false,
            None,
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Skip("closed issue, no PR".into())
        );
    }

    #[test]
    fn test_open_no_pr_is_implement() {
        let state = make_state(IssueStateKind::Open, false, false, None, false, None, false);
        assert_eq!(
            decide_action(&state),
            SweepAction::Implement("open issue, no PR".into())
        );
    }

    #[test]
    fn test_open_pr_no_review_is_review() {
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            false,
            None,
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Review("open PR, no reviews".into())
        );
    }

    #[test]
    fn test_open_pr_changes_requested_is_fix() {
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            true,
            Some(ReviewDecision::ChangesRequested),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Fix("review requested changes".into())
        );
    }

    #[test]
    fn test_open_pr_approved_is_merge() {
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            true,
            Some(ReviewDecision::Approved),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Merge("PR approved".into())
        );
    }

    #[test]
    fn test_closed_merged_no_sat_is_sat() {
        let state = make_state(
            IssueStateKind::Closed,
            true,
            true,
            Some(PrState::Merged),
            true,
            Some(ReviewDecision::Approved),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Sat("merged PR, not SAT-verified".into())
        );
    }

    #[test]
    fn test_open_pr_approved_with_commented_is_merge() {
        // Approved takes precedence over commented
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            true,
            Some(ReviewDecision::Approved),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Merge("PR approved".into())
        );
    }

    #[test]
    fn test_no_clear_state_is_noop() {
        // Open issue with commented review (not approved, not changes_requested)
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            true,
            Some(ReviewDecision::Commented),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Noop("indeterminate state".into())
        );
    }

    #[test]
    fn test_closed_merged_with_sat_is_skip() {
        let state = make_state(
            IssueStateKind::Closed,
            true,
            true,
            Some(PrState::Merged),
            true,
            Some(ReviewDecision::Approved),
            true,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Skip("closed, already processed".into())
        );
    }

    #[test]
    fn test_open_pr_closed_no_review_is_review() {
        // PR exists, no review yet — review fires before noop check
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Closed),
            false,
            None,
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Review("open PR, no reviews".into())
        );
    }

    #[test]
    fn test_open_pr_merged_approved_is_merge() {
        // PR merged + approved — merge fires before noop check
        let state = make_state(
            IssueStateKind::Open,
            true,
            true,
            Some(PrState::Merged),
            true,
            Some(ReviewDecision::Approved),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Merge("PR approved".into())
        );
    }

    #[test]
    fn test_open_pr_dismissed_review_is_noop() {
        let state = make_state(
            IssueStateKind::Open,
            true,
            false,
            Some(PrState::Open),
            true,
            Some(ReviewDecision::Dismissed),
            false,
        );
        assert_eq!(
            decide_action(&state),
            SweepAction::Noop("indeterminate state".into())
        );
    }

    #[test]
    fn test_action_to_workflow_kind() {
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Implement("r".into())),
            Some(WorkflowKind::PlanIssue)
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Review("r".into())),
            Some(WorkflowKind::ReviewPr)
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Fix("r".into())),
            Some(WorkflowKind::FixReview)
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Merge("r".into())),
            Some(WorkflowKind::MergePr)
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Sat("r".into())),
            Some(WorkflowKind::SatVerify)
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Skip("r".into())),
            None
        );
        assert_eq!(
            action_to_workflow_kind(&SweepAction::Noop("r".into())),
            None
        );
    }
}
