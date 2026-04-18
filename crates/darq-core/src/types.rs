use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ── Run Status ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    AwaitingApproval,
    Completed,
    Failed,
    Cancelled,
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "pending"),
            Self::Running => write!(f, "running"),
            Self::AwaitingApproval => write!(f, "awaiting_approval"),
            Self::Completed => write!(f, "completed"),
            Self::Failed => write!(f, "failed"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

// ── Run ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub status: RunStatus,
    pub issue_number: Option<u64>,
    pub issue_title: Option<String>,
    pub milestone: Option<String>,
    pub repo: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub error_message: Option<String>,
    pub artifacts: Vec<Artifact>,
    pub approvals: Vec<Approval>,
    pub parent_run_id: Option<String>,
    pub patterns_used: Vec<String>,
    pub sat_score: Option<f64>,
    pub patterns_effectiveness: Vec<PatternEffectiveness>,
    /// PID of the currently running agent process (for cancellation).
    #[serde(default)]
    pub agent_pid: Option<u32>,
}

impl Run {
    /// Create a new run with the given issue/milestone context.
    pub fn new(
        issue_number: Option<u64>,
        issue_title: Option<String>,
        milestone: Option<String>,
        repo: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            status: RunStatus::Pending,
            issue_number,
            issue_title,
            milestone,
            repo,
            created_at: now,
            updated_at: now,
            started_at: None,
            completed_at: None,
            error_message: None,
            artifacts: Vec::new(),
            approvals: Vec::new(),
            parent_run_id: None,
            patterns_used: Vec::new(),
            sat_score: None,
            patterns_effectiveness: Vec::new(),
            agent_pid: None,
        }
    }

    /// Set the parent run ID (for SAT runs linked to their source).
    pub fn with_parent_run_id(mut self, id: String) -> Self {
        self.parent_run_id = Some(id);
        self
    }

    /// Check if a transition to `to` is valid from current status.
    pub fn can_transition(&self, to: RunStatus) -> bool {
        use RunStatus::*;
        matches!(
            (self.status, to),
            (Pending, Running)
                | (Running, AwaitingApproval)
                | (Running, Completed)
                | (Running, Failed)
                | (Running, Cancelled)
                | (AwaitingApproval, Running)
                | (AwaitingApproval, Cancelled)
        )
    }

    /// Transition to a new status. Returns error if transition is invalid.
    pub fn transition(&mut self, to: RunStatus) -> Result<(), crate::error::RunError> {
        if !self.can_transition(to) {
            return Err(crate::error::RunError::InvalidTransition {
                from: self.status.to_string(),
                to: to.to_string(),
            });
        }
        let now = Utc::now();
        self.status = to;
        self.updated_at = now;
        match to {
            RunStatus::Running => self.started_at = Some(now),
            RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled => {
                self.completed_at = Some(now);
            }
            _ => {}
        }
        Ok(())
    }

    /// Add an artifact to this run.
    pub fn add_artifact(&mut self, artifact: Artifact) {
        self.artifacts.push(artifact);
        self.updated_at = Utc::now();
    }

    /// Set error message and transition to Failed.
    pub fn fail(&mut self, message: String) -> Result<(), crate::error::RunError> {
        self.error_message = Some(message);
        self.transition(RunStatus::Failed)
    }
}

/// Tracks whether a retrieved pattern's historical failure mode was avoided.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternEffectiveness {
    pub pattern_id: String,
    pub historical_failure: String,
    pub avoided: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SatCriterionResult {
    pub id: String,
    pub persona_result_id: String,
    pub criterion_name: String,
    pub passed: bool,
    pub judge_reasoning: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SatPersonaResult {
    pub id: String,
    pub trajectory_id: String,
    pub persona: String,
    pub score: f32,
    pub criterion_pass_count: u32,
    pub criterion_total: u32,
    pub criteria: Vec<SatCriterionResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SatTrajectory {
    pub id: String,
    pub run_id: String,
    pub issue_number: Option<u64>,
    pub issue_type: String,
    pub issue_title: String,
    pub code_diff_hash: String,
    pub blended_score: f32,
    pub verdict: String,
    pub patterns_applied: Vec<String>,
    pub embedding: Vec<f32>,
    pub created_at: i64,
    pub persona_results: Vec<SatPersonaResult>,
}

impl SatTrajectory {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_id: String,
        issue_number: Option<u64>,
        issue_type: String,
        issue_title: String,
        code_diff_hash: String,
        blended_score: f32,
        verdict: String,
        patterns_applied: Vec<String>,
        embedding: Vec<f32>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            run_id,
            issue_number,
            issue_type,
            issue_title,
            code_diff_hash,
            blended_score,
            verdict,
            patterns_applied,
            embedding,
            created_at: chrono::Utc::now().timestamp(),
            persona_results: Vec::new(),
        }
    }
}

// ── Artifact ──

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    PrUrl,
    Diff,
    ReviewComments,
    TestResults,
    Dialogue,
    Plan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub run_id: String,
    pub kind: ArtifactKind,
    pub path: String,
    pub url: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl Artifact {
    pub fn new(run_id: String, kind: ArtifactKind, path: String, url: Option<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            run_id,
            kind,
            path,
            url,
            created_at: Utc::now(),
        }
    }
}

impl std::fmt::Display for ArtifactKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PrUrl => write!(f, "pr_url"),
            Self::Diff => write!(f, "diff"),
            Self::ReviewComments => write!(f, "review_comments"),
            Self::TestResults => write!(f, "test_results"),
            Self::Dialogue => write!(f, "dialogue"),
            Self::Plan => write!(f, "plan"),
        }
    }
}

// ── SAT Types ──

/// Verdict of a SAT run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SatVerdict {
    Pass,
    Fail,
    Inconclusive,
}

impl std::fmt::Display for SatVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pass => write!(f, "pass"),
            Self::Fail => write!(f, "fail"),
            Self::Inconclusive => write!(f, "inconclusive"),
        }
    }
}

/// Reliability assessment of a SAT run based on ensemble variance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SatReliability {
    Reliable,
    Unreliable,
    SingleRun,
}

impl std::fmt::Display for SatReliability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reliable => write!(f, "reliable"),
            Self::Unreliable => write!(f, "unreliable"),
            Self::SingleRun => write!(f, "single_run"),
        }
    }
}

/// Per-criterion binary evaluation result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriterionResult {
    pub criterion: String,
    pub passed: bool,
    pub evidence: String,
}

impl CriterionResult {
    pub fn new(criterion: impl Into<String>, passed: bool, evidence: impl Into<String>) -> Self {
        Self {
            criterion: criterion.into(),
            passed,
            evidence: evidence.into(),
        }
    }
}

/// Per-persona satisfaction score from SAT.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonaScore {
    pub persona: String,
    pub score: f64,
    pub observations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variance: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria_results: Vec<CriterionResult>,
}

/// Reliability of consensus result based on judge agreement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusReliability {
    High,
    Medium,
    Low,
    InsufficientJudges,
}

/// Score disagreement between judges for a specific persona.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Disagreement {
    pub persona: String,
    pub score_range: (f64, f64),
    pub threshold_exceeded: bool,
}

/// Score from a single judge in a multi-judge SAT run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgeScore {
    pub judge_id: usize,
    pub persona_scores: Vec<PersonaScore>,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregated result from multi-judge consensus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsensusResult {
    pub median_scores: Vec<PersonaScore>,
    pub judge_scores: Vec<JudgeScore>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disagreements: Vec<Disagreement>,
    pub reliability: ConsensusReliability,
}

/// Structured result of a SAT run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SatRunResult {
    pub verdict: SatVerdict,
    pub persona_scores: Vec<PersonaScore>,
    pub test_pass: u32,
    pub test_fail: u32,
    pub test_duration_ms: u64,
    pub scenario_count: u32,
    pub threshold: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reliability: Option<SatReliability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus: Option<ConsensusResult>,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
}

fn default_schema_version() -> u32 {
    2
}

// ── Sweep Types ──

/// Deterministic action for an issue during milestone sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", content = "reason", rename_all = "snake_case")]
pub enum SweepAction {
    Implement(String), // open issue, no PR → plan_issue chain
    Review(String),    // open PR, no reviews → review_pr
    Fix(String),       // PR has changes_requested → fix_review
    Merge(String),     // PR approved, checks pass → merge_pr
    Sat(String),       // merged, not SAT-verified → sat_verify
    Skip(String),      // closed issue → no action
    Noop(String),      // indeterminate state → flag for human
}

impl std::fmt::Display for SweepAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Implement(r) => write!(f, "implement: {r}"),
            Self::Review(r) => write!(f, "review: {r}"),
            Self::Fix(r) => write!(f, "fix: {r}"),
            Self::Merge(r) => write!(f, "merge: {r}"),
            Self::Sat(r) => write!(f, "sat: {r}"),
            Self::Skip(r) => write!(f, "skip: {r}"),
            Self::Noop(r) => write!(f, "noop: {r}"),
        }
    }
}

/// Outcome per issue from a sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SweepIssueResult {
    pub issue_number: u64,
    pub issue_title: String,
    pub action: SweepAction,
    pub executed: bool,
    pub chain_run_id: Option<String>,
    pub chain_status: Option<String>,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Aggregate sweep report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SweepResult {
    pub milestone: String,
    pub milestone_number: u64,
    pub dry_run: bool,
    pub issues: Vec<SweepIssueResult>,
    pub total_issues: usize,
    pub completed: usize,
    pub skipped: usize,
    pub errored: usize,
    pub dry_run_count: usize,
    pub total_duration_ms: u64,
}

impl std::fmt::Display for SweepResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Sweep: {} (#{})", self.milestone, self.milestone_number)?;
        writeln!(
            f,
            "  Total: {} | Completed: {} | Skipped: {} | Errored: {} | Dry: {}",
            self.total_issues, self.completed, self.skipped, self.errored, self.dry_run_count
        )?;
        writeln!(f, "  Duration: {}ms", self.total_duration_ms)?;
        for issue in &self.issues {
            writeln!(
                f,
                "  #{} {}: {}",
                issue.issue_number, issue.issue_title, issue.action
            )?;
        }
        Ok(())
    }
}

// ── Learning Types ──

/// Type of pattern captured from a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternType {
    PlanPattern,
    FixPattern,
    SatFailurePattern,
}

impl std::fmt::Display for PatternType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlanPattern => write!(f, "plan_pattern"),
            Self::FixPattern => write!(f, "fix_pattern"),
            Self::SatFailurePattern => write!(f, "sat_failure_pattern"),
        }
    }
}

/// A learning record stored in the vector database.
/// Full context bundle per D-06.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LearningRecord {
    pub id: String,
    pub pattern_type: PatternType,
    pub description: String,
    pub issue_labels: Vec<String>,
    pub issue_title: String,
    pub changed_files: Vec<String>,
    pub diff_summary: String,
    pub outcome: String,
    pub success_score: f32,
    pub source_run_id: String,
    pub source_issue: u64,
    pub embedding_text: String,
    pub what_worked: Vec<String>,
    pub what_failed: Vec<String>,
    pub patterns_to_reuse: Vec<String>,
    pub patterns_to_avoid: Vec<String>,
    pub created_at: String,
}

impl LearningRecord {
    /// Build the embedding text from components.
    /// Concatenation of description + issue_title + labels for semantic matching.
    pub fn build_embedding_text(
        description: &str,
        issue_title: &str,
        issue_labels: &[String],
    ) -> String {
        let labels_str = issue_labels.join(", ");
        format!("{} {} {}", description, issue_title, labels_str)
    }
}

impl Default for LearningRecord {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            pattern_type: PatternType::PlanPattern,
            description: String::new(),
            issue_labels: vec![],
            issue_title: String::new(),
            changed_files: vec![],
            diff_summary: String::new(),
            outcome: "success".into(),
            success_score: 1.0,
            source_run_id: String::new(),
            source_issue: 0,
            embedding_text: String::new(),
            what_worked: vec![],
            what_failed: vec![],
            patterns_to_reuse: vec![],
            patterns_to_avoid: vec![],
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

// ── Approval ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Cancelled,
}

impl std::fmt::Display for ApprovalDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Approved => write!(f, "approved"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub run_id: String,
    pub decision: ApprovalDecision,
    pub approved_by: Option<String>,
    pub approved_at: DateTime<Utc>,
    pub notes: Option<String>,
}

impl Approval {
    pub fn new(
        run_id: String,
        decision: ApprovalDecision,
        approved_by: Option<String>,
        notes: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            run_id,
            decision,
            approved_by,
            approved_at: Utc::now(),
            notes,
        }
    }
}

// ── RunEvent (for streaming) ──

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    StatusChanged {
        run_id: String,
        from: RunStatus,
        to: RunStatus,
        timestamp: DateTime<Utc>,
    },
    ArtifactAdded {
        run_id: String,
        artifact_id: String,
        kind: ArtifactKind,
        timestamp: DateTime<Utc>,
    },
    ApprovalRecorded {
        run_id: String,
        approval_id: String,
        decision: ApprovalDecision,
        timestamp: DateTime<Utc>,
    },
    Log {
        run_id: String,
        level: String,
        message: String,
        timestamp: DateTime<Utc>,
    },
    SatStarted {
        run_id: String,
        parent_run_id: String,
        timestamp: DateTime<Utc>,
    },
    SatPersonaScore {
        run_id: String,
        persona: String,
        score: f64,
        timestamp: DateTime<Utc>,
    },
    SatVerdict {
        run_id: String,
        verdict: SatVerdict,
        timestamp: DateTime<Utc>,
    },
    /// A workflow step is starting within a chain.
    StepStarted {
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        workflow_name: String,
        timestamp: DateTime<Utc>,
    },
    /// A workflow step completed successfully.
    StepCompleted {
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        workflow_name: String,
        summary: String,
        artifact_count: u32,
        duration_ms: u64,
        timestamp: DateTime<Utc>,
    },
    /// A workflow step failed.
    StepFailed {
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        error: String,
        duration_ms: u64,
        timestamp: DateTime<Utc>,
    },
    /// A workflow contract violation was detected.
    ContractViolation {
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        error: String,
        timestamp: DateTime<Utc>,
    },
    /// Periodic heartbeat from an active ACP agent session.
    AgentHeartbeat {
        run_id: String,
        session_id: String,
        elapsed_secs: u64,
        output_chars: usize,
        timestamp: DateTime<Utc>,
    },
    /// A tool_use frame surfaced from an ACP `SessionUpdate::ToolCall`.
    /// Drives the magenta `⚡` lines in the TUI waterfall and the `tools N` counter
    /// in the HeaderBar. See docs/design-tui.md §EventWaterfall.
    ToolUse {
        run_id: String,
        tool_call_id: String,
        title: String,
        kind: String,
        timestamp: DateTime<Utc>,
    },
    /// Blueprints (learning patterns) injected during PlanIssue's plan-pattern retrieval.
    /// Drives the copper `▼ blueprints injected` line in the waterfall and the
    /// `[b]` blueprints toggle panel. See docs/design-tui.md §"Inline events".
    BlueprintsInjected {
        run_id: String,
        matches: Vec<BlueprintMatchEvent>,
        timestamp: DateTime<Utc>,
    },
}

/// One match in a `BlueprintsInjected` event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintMatchEvent {
    pub run_id: String,
    pub utility_name: String,
    pub similarity: f32,
    pub kind: BlueprintKindEvent,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlueprintKindEvent {
    Reuse,
    Avoid,
}

impl RunEvent {
    pub fn status_changed(run_id: String, from: RunStatus, to: RunStatus) -> Self {
        Self::StatusChanged {
            run_id,
            from,
            to,
            timestamp: Utc::now(),
        }
    }

    pub fn approval_recorded(
        run_id: String,
        approval_id: String,
        decision: ApprovalDecision,
    ) -> Self {
        Self::ApprovalRecorded {
            run_id,
            approval_id,
            decision,
            timestamp: Utc::now(),
        }
    }

    pub fn artifact_added(run_id: String, artifact_id: String, kind: ArtifactKind) -> Self {
        Self::ArtifactAdded {
            run_id,
            artifact_id,
            kind,
            timestamp: Utc::now(),
        }
    }

    pub fn log(run_id: String, level: String, message: String) -> Self {
        Self::Log {
            run_id,
            level,
            message,
            timestamp: Utc::now(),
        }
    }

    pub fn sat_started(run_id: String, parent_run_id: String) -> Self {
        Self::SatStarted {
            run_id,
            parent_run_id,
            timestamp: Utc::now(),
        }
    }

    pub fn sat_persona_score(run_id: String, persona: String, score: f64) -> Self {
        Self::SatPersonaScore {
            run_id,
            persona,
            score,
            timestamp: Utc::now(),
        }
    }

    pub fn sat_verdict(run_id: String, verdict: SatVerdict) -> Self {
        Self::SatVerdict {
            run_id,
            verdict,
            timestamp: Utc::now(),
        }
    }

    pub fn step_started(
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        workflow_name: String,
    ) -> Self {
        Self::StepStarted {
            run_id,
            step_index,
            workflow_kind,
            workflow_name,
            timestamp: Utc::now(),
        }
    }

    pub fn step_completed(
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        workflow_name: String,
        summary: String,
        artifact_count: u32,
        duration_ms: u64,
    ) -> Self {
        Self::StepCompleted {
            run_id,
            step_index,
            workflow_kind,
            workflow_name,
            summary,
            artifact_count,
            duration_ms,
            timestamp: Utc::now(),
        }
    }

    pub fn step_failed(
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        error: String,
        duration_ms: u64,
    ) -> Self {
        Self::StepFailed {
            run_id,
            step_index,
            workflow_kind,
            error,
            duration_ms,
            timestamp: Utc::now(),
        }
    }

    pub fn contract_violation(
        run_id: String,
        step_index: u32,
        workflow_kind: String,
        error: String,
    ) -> Self {
        Self::ContractViolation {
            run_id,
            step_index,
            workflow_kind,
            error,
            timestamp: Utc::now(),
        }
    }

    pub fn agent_heartbeat(
        run_id: String,
        session_id: String,
        elapsed_secs: u64,
        output_chars: usize,
    ) -> Self {
        Self::AgentHeartbeat {
            run_id,
            session_id,
            elapsed_secs,
            output_chars,
            timestamp: Utc::now(),
        }
    }

    pub fn tool_use(run_id: String, tool_call_id: String, title: String, kind: String) -> Self {
        Self::ToolUse {
            run_id,
            tool_call_id,
            title,
            kind,
            timestamp: Utc::now(),
        }
    }

    pub fn blueprints_injected(run_id: String, matches: Vec<BlueprintMatchEvent>) -> Self {
        Self::BlueprintsInjected {
            run_id,
            matches,
            timestamp: Utc::now(),
        }
    }

    /// Extract run_id from any event variant.
    pub fn run_id(&self) -> &str {
        match self {
            Self::StatusChanged { run_id, .. }
            | Self::ArtifactAdded { run_id, .. }
            | Self::ApprovalRecorded { run_id, .. }
            | Self::Log { run_id, .. }
            | Self::SatStarted { run_id, .. }
            | Self::SatPersonaScore { run_id, .. }
            | Self::SatVerdict { run_id, .. }
            | Self::StepStarted { run_id, .. }
            | Self::StepCompleted { run_id, .. }
            | Self::StepFailed { run_id, .. }
            | Self::ContractViolation { run_id, .. }
            | Self::AgentHeartbeat { run_id, .. }
            | Self::ToolUse { run_id, .. }
            | Self::BlueprintsInjected { run_id, .. } => run_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::RunError;

    #[test]
    fn test_new_run_is_pending() {
        let run = Run::new(Some(42), Some("Test issue".into()), None, None);
        assert_eq!(run.status, RunStatus::Pending);
        assert!(!run.id.is_empty());
        assert_eq!(run.issue_number, Some(42));
    }

    #[test]
    fn test_valid_transitions() {
        let mut run = Run::new(None, None, None, None);

        assert!(run.transition(RunStatus::Running).is_ok());
        assert_eq!(run.status, RunStatus::Running);
        assert!(run.started_at.is_some());

        assert!(run.transition(RunStatus::AwaitingApproval).is_ok());
        assert_eq!(run.status, RunStatus::AwaitingApproval);

        assert!(run.transition(RunStatus::Running).is_ok());
        assert_eq!(run.status, RunStatus::Running);

        assert!(run.transition(RunStatus::Completed).is_ok());
        assert_eq!(run.status, RunStatus::Completed);
        assert!(run.completed_at.is_some());
    }

    #[test]
    fn test_invalid_transition_completed_to_running() {
        let mut run = Run::new(None, None, None, None);
        run.transition(RunStatus::Running).unwrap();
        run.transition(RunStatus::Completed).unwrap();

        let result = run.transition(RunStatus::Running);
        assert!(result.is_err());
        assert!(matches!(result, Err(RunError::InvalidTransition { .. })));
    }

    #[test]
    fn test_invalid_transition_awaiting_to_completed() {
        let mut run = Run::new(None, None, None, None);
        run.transition(RunStatus::Running).unwrap();
        run.transition(RunStatus::AwaitingApproval).unwrap();

        assert!(!run.can_transition(RunStatus::Completed));
    }

    #[test]
    fn test_cancel_from_running() {
        let mut run = Run::new(None, None, None, None);
        run.transition(RunStatus::Running).unwrap();
        assert!(run.transition(RunStatus::Cancelled).is_ok());
        assert_eq!(run.status, RunStatus::Cancelled);
        assert!(run.completed_at.is_some());
    }

    #[test]
    fn test_cancel_from_awaiting_approval() {
        let mut run = Run::new(None, None, None, None);
        run.transition(RunStatus::Running).unwrap();
        run.transition(RunStatus::AwaitingApproval).unwrap();
        assert!(run.transition(RunStatus::Cancelled).is_ok());
    }

    #[test]
    fn test_fail_sets_error_message() {
        let mut run = Run::new(None, None, None, None);
        run.transition(RunStatus::Running).unwrap();
        run.fail("build failed".into()).unwrap();
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.error_message, Some("build failed".into()));
    }

    #[test]
    fn test_add_artifact() {
        let mut run = Run::new(None, None, None, None);
        let artifact = Artifact::new(
            run.id.clone(),
            ArtifactKind::PrUrl,
            "pr_url.txt".into(),
            Some("https://github.com/owner/repo/pull/1".into()),
        );
        run.add_artifact(artifact);
        assert_eq!(run.artifacts.len(), 1);
    }

    #[test]
    fn test_run_event_serializes() {
        let event =
            RunEvent::status_changed("run-123".into(), RunStatus::Pending, RunStatus::Running);
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"status_changed\""));
    }

    // ── SAT Tests ──

    #[test]
    fn test_parent_run_id_defaults_to_none() {
        let run = Run::new(None, None, None, None);
        assert!(run.parent_run_id.is_none());
    }

    #[test]
    fn test_with_parent_run_id() {
        let run = Run::new(None, None, None, None).with_parent_run_id("parent-123".into());
        assert_eq!(run.parent_run_id, Some("parent-123".into()));
    }

    #[test]
    fn test_parent_run_id_serializes() {
        let run = Run::new(None, None, None, None).with_parent_run_id("parent-123".into());
        let json = serde_json::to_string(&run).unwrap();
        assert!(json.contains("\"parent_run_id\":\"parent-123\""));
    }

    #[test]
    fn test_sat_verdict_serializes() {
        let verdict = SatVerdict::Pass;
        let json = serde_json::to_string(&verdict).unwrap();
        assert_eq!(json, "\"pass\"");
    }

    #[test]
    fn test_persona_score_roundtrip() {
        let score = PersonaScore {
            persona: "Newbie".into(),
            score: 85.0,
            observations: vec!["clear feedback".into()],
            run_index: None,
            variance: None,
            criteria_results: vec![],
        };
        let json = serde_json::to_string(&score).unwrap();
        let roundtrip: PersonaScore = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.persona, "Newbie");
        assert_eq!(roundtrip.score, 85.0);
    }

    #[test]
    fn test_sat_run_result_roundtrip() {
        let result = SatRunResult {
            verdict: SatVerdict::Fail,
            persona_scores: vec![PersonaScore {
                persona: "Test".into(),
                score: 40.0,
                observations: vec![],
                run_index: None,
                variance: None,
                criteria_results: vec![],
            }],
            test_pass: 8,
            test_fail: 2,
            test_duration_ms: 1500,
            scenario_count: 10,
            threshold: 70.0,
            reliability: None,
            consensus: None,
            schema_version: 2,
        };
        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: SatRunResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.verdict, SatVerdict::Fail);
        assert_eq!(roundtrip.test_pass, 8);
        assert_eq!(roundtrip.threshold, 70.0);
        assert_eq!(roundtrip.schema_version, 2);
    }

    #[test]
    fn test_sat_event_serializes_with_tagged_discriminator() {
        let event = RunEvent::sat_started("sat-1".into(), "parent-1".into());
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"sat_started\""));
        assert!(json.contains("\"run_id\":\"sat-1\""));
        assert!(json.contains("\"parent_run_id\":\"parent-1\""));

        let event2 = RunEvent::sat_persona_score("sat-1".into(), "Newbie".into(), 90.0);
        let json2 = serde_json::to_string(&event2).unwrap();
        assert!(json2.contains("\"type\":\"sat_persona_score\""));

        let event3 = RunEvent::sat_verdict("sat-1".into(), SatVerdict::Pass);
        let json3 = serde_json::to_string(&event3).unwrap();
        assert!(json3.contains("\"type\":\"sat_verdict\""));
        assert!(json3.contains("\"verdict\":\"pass\""));
    }

    // ── Learning Types Tests ──

    #[test]
    fn test_pattern_type_serialization() {
        let pt = PatternType::PlanPattern;
        let json = serde_json::to_string(&pt).unwrap();
        assert_eq!(json, "\"plan_pattern\"");

        let pt2: PatternType = serde_json::from_str(&json).unwrap();
        assert_eq!(pt2, PatternType::PlanPattern);

        let pt3 = PatternType::FixPattern;
        let json3 = serde_json::to_string(&pt3).unwrap();
        assert_eq!(json3, "\"fix_pattern\"");

        let pt4 = PatternType::SatFailurePattern;
        let json4 = serde_json::to_string(&pt4).unwrap();
        assert_eq!(json4, "\"sat_failure_pattern\"");
    }

    #[test]
    fn test_learning_record_roundtrip() {
        let record = LearningRecord {
            id: "lr-001".into(),
            pattern_type: PatternType::FixPattern,
            description: "Fixed auth timeout".into(),
            issue_labels: vec!["bug".into(), "auth".into()],
            issue_title: "Auth timeout on login".into(),
            changed_files: vec!["src/auth.rs".into()],
            diff_summary: "1 file, +12/-3 lines".into(),
            outcome: "success".into(),
            success_score: 0.85,
            source_run_id: "run-001".into(),
            source_issue: 42,
            embedding_text: "Fixed auth timeout Auth timeout on login bug, auth".into(),
            what_worked: vec!["increase timeout".into()],
            what_failed: vec![],
            patterns_to_reuse: vec!["timeout fix pattern".into()],
            patterns_to_avoid: vec![],
            created_at: "2026-03-29T12:00:00Z".into(),
        };
        let json = serde_json::to_string(&record).unwrap();
        let roundtrip: LearningRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.id, "lr-001");
        assert_eq!(roundtrip.pattern_type, PatternType::FixPattern);
        assert_eq!(roundtrip.success_score, 0.85);
        assert_eq!(roundtrip.source_issue, 42);
    }

    #[test]
    fn test_build_embedding_text() {
        let text = LearningRecord::build_embedding_text(
            "Fixed auth bug",
            "Auth timeout on login",
            &["bug".into(), "auth".into()],
        );
        assert_eq!(text, "Fixed auth bug Auth timeout on login bug, auth");
    }

    #[test]
    fn test_pattern_type_display() {
        assert_eq!(PatternType::PlanPattern.to_string(), "plan_pattern");
        assert_eq!(PatternType::FixPattern.to_string(), "fix_pattern");
        assert_eq!(
            PatternType::SatFailurePattern.to_string(),
            "sat_failure_pattern"
        );
    }

    // ── Sweep Types Tests ──

    #[test]
    fn test_sweep_action_implement_serializes_and_roundtrips() {
        let action = SweepAction::Implement("open issue, no PR".into());
        let json = serde_json::to_string(&action).unwrap();
        assert!(json.contains("\"action\":\"implement\""));
        assert!(json.contains("\"reason\":\"open issue, no PR\""));
        let roundtrip: SweepAction = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, action);
    }

    #[test]
    fn test_sweep_action_all_variants_serialize() {
        let variants = [
            (SweepAction::Implement("r1".into()), "implement"),
            (SweepAction::Review("r2".into()), "review"),
            (SweepAction::Fix("r3".into()), "fix"),
            (SweepAction::Merge("r4".into()), "merge"),
            (SweepAction::Sat("r5".into()), "sat"),
            (SweepAction::Skip("r6".into()), "skip"),
            (SweepAction::Noop("r7".into()), "noop"),
        ];
        for (action, expected_tag) in variants {
            let json = serde_json::to_string(&action).unwrap();
            assert!(
                json.contains(&format!("\"action\":\"{}\"", expected_tag)),
                "Expected action tag '{}', got: {}",
                expected_tag,
                json
            );
            let roundtrip: SweepAction = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, action);
        }
    }

    #[test]
    fn test_sweep_action_display() {
        assert_eq!(
            SweepAction::Implement("open issue, no PR".into()).to_string(),
            "implement: open issue, no PR"
        );
        assert_eq!(
            SweepAction::Review("PR needs review".into()).to_string(),
            "review: PR needs review"
        );
        assert_eq!(
            SweepAction::Skip("closed issue".into()).to_string(),
            "skip: closed issue"
        );
    }

    #[test]
    fn test_sweep_issue_result_roundtrip() {
        let result = SweepIssueResult {
            issue_number: 42,
            issue_title: "Fix auth bug".into(),
            action: SweepAction::Implement("open issue, no PR".into()),
            executed: true,
            chain_run_id: Some("run-123".into()),
            chain_status: Some("Completed".into()),
            duration_ms: 5000,
            error: None,
        };
        let json = serde_json::to_string(&result).unwrap();
        let roundtrip: SweepIssueResult = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.issue_number, 42);
        assert_eq!(roundtrip.issue_title, "Fix auth bug");
        assert_eq!(
            roundtrip.action,
            SweepAction::Implement("open issue, no PR".into())
        );
        assert!(roundtrip.executed);
        assert_eq!(roundtrip.chain_run_id, Some("run-123".into()));
    }

    #[test]
    fn test_sweep_result_summary_counts() {
        let result = SweepResult {
            milestone: "v1.0".into(),
            milestone_number: 1,
            dry_run: false,
            issues: vec![
                SweepIssueResult {
                    issue_number: 1,
                    issue_title: "A".into(),
                    action: SweepAction::Implement("x".into()),
                    executed: true,
                    chain_run_id: None,
                    chain_status: None,
                    duration_ms: 100,
                    error: None,
                },
                SweepIssueResult {
                    issue_number: 2,
                    issue_title: "B".into(),
                    action: SweepAction::Skip("closed".into()),
                    executed: false,
                    chain_run_id: None,
                    chain_status: None,
                    duration_ms: 0,
                    error: None,
                },
            ],
            total_issues: 2,
            completed: 1,
            skipped: 1,
            errored: 0,
            dry_run_count: 0,
            total_duration_ms: 100,
        };
        assert_eq!(result.total_issues, 2);
        assert_eq!(result.completed, 1);
        assert_eq!(result.skipped, 1);
        assert_eq!(result.errored, 0);
    }

    #[test]
    fn test_sweep_result_display() {
        let result = SweepResult {
            milestone: "v1.0".into(),
            milestone_number: 1,
            dry_run: false,
            issues: vec![SweepIssueResult {
                issue_number: 42,
                issue_title: "Auth fix".into(),
                action: SweepAction::Implement("open issue, no PR".into()),
                executed: true,
                chain_run_id: None,
                chain_status: None,
                duration_ms: 1000,
                error: None,
            }],
            total_issues: 1,
            completed: 1,
            skipped: 0,
            errored: 0,
            dry_run_count: 0,
            total_duration_ms: 1000,
        };
        let display = result.to_string();
        assert!(display.contains("Sweep: v1.0 (#1)"));
        assert!(display.contains("Total: 1"));
        assert!(display.contains("Completed: 1"));
        assert!(display.contains("#42 Auth fix: implement: open issue, no PR"));
    }

    #[test]
    fn test_judge_score_serialization() {
        let score = JudgeScore {
            judge_id: 0,
            persona_scores: vec![],
            success: true,
            error: None,
        };
        let json = serde_json::to_string(&score).unwrap();
        let back: JudgeScore = serde_json::from_str(&json).unwrap();
        assert_eq!(back.judge_id, 0);
        assert!(back.success);
        assert!(back.error.is_none());
    }
}
