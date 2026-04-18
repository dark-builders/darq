//! Workflow type system for darq.
//!
//! Defines the trait, enum, context, output, and error types that all workflows implement.
//! Includes WorkflowRegistry for discovering and executing workflows by kind.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub mod agent_runner;
pub mod github_service;

pub mod fix_review;
pub mod implement_issue;
pub mod learn_update;
pub mod merge_pr;
pub mod plan_issue;
pub mod review_pr;
pub mod sat_verify;

pub mod chain;
pub mod retry;

pub mod environment;
pub mod executor;
pub mod md_workflow;
pub mod paths;
pub mod registry;
pub mod schema;
pub mod workflow_improver;

// ── WorkflowKind ──

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKind {
    PlanIssue,
    ImplementIssue,
    ReviewPr,
    FixReview,
    MergePr,
    SatVerify,
    LearnUpdate,
}

impl std::fmt::Display for WorkflowKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlanIssue => write!(f, "plan_issue"),
            Self::ImplementIssue => write!(f, "implement_issue"),
            Self::ReviewPr => write!(f, "review_pr"),
            Self::FixReview => write!(f, "fix_review"),
            Self::MergePr => write!(f, "merge_pr"),
            Self::SatVerify => write!(f, "sat_verify"),
            Self::LearnUpdate => write!(f, "learn_update"),
        }
    }
}

// ── Workflow trait ──

#[async_trait::async_trait]
pub trait Workflow: Send + Sync {
    fn kind(&self) -> WorkflowKind;
    fn name(&self) -> &'static str;
    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError>;

    /// Verify preconditions before execution. Default: always passes.
    async fn check_preconditions(&self, _ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Verify postconditions after execution. Default: always passes.
    fn check_postconditions(
        &self,
        _ctx: &WorkflowContext,
        _output: &WorkflowOutput,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }
}

// ── WorkflowContext ──

pub struct WorkflowContext {
    pub repo: github_service::RepoRef,
    pub run_id: String,
    pub issue_number: u64,
    pub config: crate::config::Config,
    pub db: crate::db::Db,
    pub workspace_dir: PathBuf,
    pub learning_store: Option<Arc<crate::ruvector::LearningStore>>,
    pub sona_engine: Option<crate::sona_engine::SonaEngineRef>,
    /// Channel for agent heartbeat events. Forwarded to EventBroadcaster by the chain engine.
    pub event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::types::RunEvent>>,
}

// ── WorkflowOutput ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowOutput {
    pub artifacts: Vec<crate::types::Artifact>,
    pub next_workflow: Option<WorkflowKind>,
    pub summary: String,
}

impl WorkflowOutput {
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            artifacts: Vec::new(),
            next_workflow: None,
            summary: summary.into(),
        }
    }

    pub fn with_artifact(mut self, artifact: crate::types::Artifact) -> Self {
        self.artifacts.push(artifact);
        self
    }

    pub fn with_next(mut self, kind: WorkflowKind) -> Self {
        self.next_workflow = Some(kind);
        self
    }
}

// ── WorkflowError ──

// ── Contract Types ──

/// Classification of contract violations between workflow steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractKind {
    MissingArtifact,
    MissingFile,
    InvalidState,
    MissingConfig,
}

impl std::fmt::Display for ContractKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingArtifact => write!(f, "missing_artifact"),
            Self::MissingFile => write!(f, "missing_file"),
            Self::InvalidState => write!(f, "invalid_state"),
            Self::MissingConfig => write!(f, "missing_config"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("GitHub API error: {0}")]
    GitHub(String),

    /// GitHub error that is known to be transient (timeout, rate limit, connection).
    #[error("GitHub API transient error: {0}")]
    GitHubTransient(String),

    #[error("Agent failed: {0}")]
    AgentFailed(String),

    /// Agent failure that is known to be transient (timeout, spawn, connection).
    #[error("Agent transient failure: {0}")]
    AgentTransient(String),

    #[error("PR not found: #{0}")]
    PrNotFound(u64),

    #[error("Merge conflict on PR #{0}")]
    MergeConflict(u64),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Config error: {0}")]
    Config(String),

    #[error("learning store error: {0}")]
    LearningStore(String),

    #[error("retryable error (attempt {attempt}/{max}): {reason}")]
    Retryable {
        attempt: u32,
        max: u32,
        reason: String,
    },

    #[error(
        "environment not ready: {message}\ngit status:\n{git_status}\nsuggested fix: {suggested_fix}"
    )]
    EnvironmentNotReady {
        message: String,
        git_status: String,
        git_log: String,
        suggested_fix: String,
    },

    #[error("workflow improved from v{old_version} to v{new_version}: {summary}")]
    WorkflowImproved {
        old_version: u32,
        new_version: u32,
        summary: String,
    },

    #[error("outcome not met: {0}")]
    OutcomeNotMet(String),

    #[error("timeout after {0}s")]
    Timeout(u64),

    #[error("doom loop detected: {0}")]
    DoomLoop(String),

    #[error(
        "contract violation at {workflow} ({kind}): expected {expected}, found {found}. Fix: {suggested_fix}"
    )]
    ContractViolation {
        workflow: String,
        kind: ContractKind,
        expected: String,
        found: String,
        suggested_fix: String,
    },
}

impl WorkflowError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Retryable { .. } | Self::Timeout(_) => true,
            Self::GitHubTransient(_) | Self::AgentTransient(_) => true,
            Self::GitHub(_) | Self::AgentFailed(_) => false,
            Self::Io(e) => {
                matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                )
            }
            Self::Config(_)
            | Self::MergeConflict(_)
            | Self::PrNotFound(_)
            | Self::LearningStore(_)
            | Self::EnvironmentNotReady { .. }
            | Self::WorkflowImproved { .. }
            | Self::OutcomeNotMet(_)
            | Self::DoomLoop(_)
            | Self::ContractViolation { .. } => false,
        }
    }

    // Patterns used for transient error classification (case-insensitive matching).
    const TRANSIENT_TIMEOUT: &'static str = "timeout";
    const TRANSIENT_RATE_LIMIT: &'static str = "rate limit";
    const TRANSIENT_CONNECTION: &'static str = "connection";
    const TRANSIENT_SPAWN: &'static str = "spawn";
    const TRANSIENT_CRASH: &'static str = "crash";
    const TRANSIENT_PREMATURE: &'static str = "premature";

    /// Classify a GitHub CLI error as transient or permanent based on the stderr content.
    /// Use this at the call site when constructing GitHub errors from `gh` stderr.
    pub fn github_from_stderr(stderr: &str) -> Self {
        let lower = stderr.to_lowercase();
        if lower.contains(Self::TRANSIENT_TIMEOUT)
            || lower.contains(Self::TRANSIENT_RATE_LIMIT)
            || lower.contains(Self::TRANSIENT_CONNECTION)
        {
            Self::GitHubTransient(stderr.to_string())
        } else {
            Self::GitHub(stderr.to_string())
        }
    }

    /// Classify an agent error as transient or permanent based on the error message.
    pub fn agent_from_error(msg: &str) -> Self {
        let lower = msg.to_lowercase();
        if lower.contains(Self::TRANSIENT_TIMEOUT)
            || lower.contains(Self::TRANSIENT_SPAWN)
            || lower.contains(Self::TRANSIENT_CONNECTION)
            || lower.contains(Self::TRANSIENT_CRASH)
            || lower.contains(Self::TRANSIENT_PREMATURE)
        {
            Self::AgentTransient(msg.to_string())
        } else {
            Self::AgentFailed(msg.to_string())
        }
    }
}

impl From<crate::ruvector::LearningStoreError> for WorkflowError {
    fn from(e: crate::ruvector::LearningStoreError) -> Self {
        WorkflowError::LearningStore(e.to_string())
    }
}

// ── Helpers ──

/// Canonical branch name for a darq issue. Single source of truth — all workflows use this.
pub fn issue_branch_name(issue_number: u64) -> String {
    format!("darq/issue-{issue_number}")
}

/// Extract PR number from a GitHub PR URL (e.g., "https://github.com/owner/repo/pull/42" -> 42).
/// Single source of truth — replaces inline URL parsing in review_pr and merge_pr.
pub fn extract_pr_number(url: &str) -> Result<u64, WorkflowError> {
    url.split('/')
        .next_back()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .ok_or_else(|| {
            WorkflowError::AgentFailed(format!("cannot parse PR number from URL: {url}"))
        })
}

// ── WorkflowRegistry ──

/// Registry of all available workflows, keyed by WorkflowKind.
pub struct WorkflowRegistry {
    workflows: HashMap<WorkflowKind, Box<dyn Workflow>>,
    md_workflows: HashMap<String, Box<dyn Workflow>>,
}

impl WorkflowRegistry {
    /// Create an empty registry (for testing with mock workflows).
    pub fn empty() -> Self {
        Self {
            workflows: HashMap::new(),
            md_workflows: HashMap::new(),
        }
    }

    /// Create a new registry with all 7 default workflows registered.
    pub fn new() -> Self {
        let mut reg = Self::empty();
        reg.register(Box::new(plan_issue::PlanIssue));
        reg.register(Box::new(implement_issue::ImplementIssue));
        reg.register(Box::new(review_pr::ReviewPr));
        reg.register(Box::new(fix_review::FixReview));
        reg.register(Box::new(merge_pr::MergePr));
        reg.register(Box::new(sat_verify::SatVerify));
        reg.register(Box::new(learn_update::LearnUpdate));
        reg
    }

    /// Create a new registry with all 7 default workflows + scan for WORKFLOW.md files.
    pub fn new_with_md(repo_path: &str) -> Self {
        let mut reg = Self::new();
        reg.scan_md_workflows(repo_path);
        reg
    }

    /// Scan for WORKFLOW.md files and register them.
    pub fn scan_md_workflows(&mut self, repo_path: &str) {
        let md_registry = registry::UnifiedWorkflowRegistry::scan(repo_path);
        for name in md_registry.list() {
            if let Some(def) = md_registry.get(&name) {
                tracing::info!(name = %name, "registering MD workflow");
                let workflow = Box::new(md_workflow::MdWorkflow::new(def.clone()));
                self.md_workflows.insert(name, workflow);
            }
        }
    }

    /// Register a workflow, replacing any existing registration for its kind.
    pub fn register(&mut self, workflow: Box<dyn Workflow>) {
        self.workflows.insert(workflow.kind(), workflow);
    }

    /// Register an MD workflow by name.
    pub fn register_md(&mut self, name: String, workflow: Box<dyn Workflow>) {
        self.md_workflows.insert(name, workflow);
    }

    /// Get a workflow by kind.
    pub fn get(&self, kind: WorkflowKind) -> Option<&dyn Workflow> {
        self.workflows.get(&kind).map(|b| b.as_ref())
    }

    /// Get an MD workflow by name.
    pub fn get_md(&self, name: &str) -> Option<&dyn Workflow> {
        self.md_workflows.get(name).map(|b| b.as_ref())
    }

    /// List all registered workflows as (kind, name) pairs.
    pub fn list(&self) -> Vec<(WorkflowKind, &'static str)> {
        self.workflows
            .iter()
            .map(|(kind, wf)| (*kind, wf.name()))
            .collect()
    }

    /// List all MD workflow names.
    pub fn list_md(&self) -> Vec<String> {
        self.md_workflows.keys().cloned().collect()
    }

    /// Number of registered workflows.
    pub fn len(&self) -> usize {
        self.workflows.len() + self.md_workflows.len()
    }

    /// Check if registry is empty.
    pub fn is_empty(&self) -> bool {
        self.workflows.is_empty() && self.md_workflows.is_empty()
    }
}

impl Default for WorkflowRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workflow_kind_display() {
        assert_eq!(WorkflowKind::PlanIssue.to_string(), "plan_issue");
        assert_eq!(WorkflowKind::ImplementIssue.to_string(), "implement_issue");
        assert_eq!(WorkflowKind::ReviewPr.to_string(), "review_pr");
        assert_eq!(WorkflowKind::FixReview.to_string(), "fix_review");
        assert_eq!(WorkflowKind::MergePr.to_string(), "merge_pr");
        assert_eq!(WorkflowKind::SatVerify.to_string(), "sat_verify");
        assert_eq!(WorkflowKind::LearnUpdate.to_string(), "learn_update");
    }

    #[test]
    fn test_workflow_kind_serialization() {
        let kind = WorkflowKind::PlanIssue;
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, "\"plan_issue\"");

        let deserialized: WorkflowKind = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, WorkflowKind::PlanIssue);
    }

    #[test]
    fn test_workflow_output_builder() {
        let output = WorkflowOutput::new("done").with_next(WorkflowKind::ReviewPr);
        assert_eq!(output.summary, "done");
        assert_eq!(output.next_workflow, Some(WorkflowKind::ReviewPr));
        assert!(output.artifacts.is_empty());
    }

    #[test]
    fn test_workflow_error_display() {
        let err = WorkflowError::AgentFailed("timeout".into());
        assert_eq!(err.to_string(), "Agent failed: timeout");

        let err = WorkflowError::PrNotFound(42);
        assert_eq!(err.to_string(), "PR not found: #42");

        let err = WorkflowError::MergeConflict(7);
        assert_eq!(err.to_string(), "Merge conflict on PR #7");
    }

    #[test]
    fn test_workflow_registry_has_all_seven() {
        let registry = WorkflowRegistry::new();
        assert_eq!(registry.len(), 7);
        assert!(!registry.is_empty());

        assert!(registry.get(WorkflowKind::PlanIssue).is_some());
        assert!(registry.get(WorkflowKind::ImplementIssue).is_some());
        assert!(registry.get(WorkflowKind::ReviewPr).is_some());
        assert!(registry.get(WorkflowKind::FixReview).is_some());
        assert!(registry.get(WorkflowKind::MergePr).is_some());
        assert!(registry.get(WorkflowKind::SatVerify).is_some());
        assert!(registry.get(WorkflowKind::LearnUpdate).is_some());
    }

    #[test]
    fn test_workflow_registry_names() {
        let registry = WorkflowRegistry::new();
        assert_eq!(
            registry.get(WorkflowKind::PlanIssue).unwrap().name(),
            "plan-issue"
        );
        assert_eq!(
            registry.get(WorkflowKind::ImplementIssue).unwrap().name(),
            "implement-issue"
        );
        assert_eq!(
            registry.get(WorkflowKind::ReviewPr).unwrap().name(),
            "review-pr"
        );
        assert_eq!(
            registry.get(WorkflowKind::FixReview).unwrap().name(),
            "fix-review"
        );
        assert_eq!(
            registry.get(WorkflowKind::MergePr).unwrap().name(),
            "merge-pr"
        );
        assert_eq!(
            registry.get(WorkflowKind::SatVerify).unwrap().name(),
            "sat-verify"
        );
        assert_eq!(
            registry.get(WorkflowKind::LearnUpdate).unwrap().name(),
            "learn-update"
        );
    }

    #[test]
    fn test_workflow_registry_list() {
        let registry = WorkflowRegistry::new();
        let listed = registry.list();
        assert_eq!(listed.len(), 7);
    }

    #[test]
    fn test_workflow_error_transient_is_retryable() {
        assert!(WorkflowError::GitHubTransient("timeout".into()).is_retryable());
        assert!(WorkflowError::AgentTransient("spawn failed".into()).is_retryable());
        assert!(WorkflowError::Timeout(600).is_retryable());
    }

    #[test]
    fn test_workflow_error_permanent_not_retryable() {
        assert!(!WorkflowError::GitHub("not found".into()).is_retryable());
        assert!(!WorkflowError::AgentFailed("bad output".into()).is_retryable());
        assert!(!WorkflowError::Config("missing field".into()).is_retryable());
        assert!(!WorkflowError::MergeConflict(42).is_retryable());
        assert!(!WorkflowError::PrNotFound(99).is_retryable());
    }

    #[test]
    fn test_github_from_stderr_classification() {
        // Transient errors
        assert!(WorkflowError::github_from_stderr("connection timeout").is_retryable());
        assert!(WorkflowError::github_from_stderr("rate limit exceeded").is_retryable());

        // Permanent errors
        assert!(!WorkflowError::github_from_stderr("not found").is_retryable());
        assert!(!WorkflowError::github_from_stderr("forbidden").is_retryable());
    }

    #[test]
    fn test_agent_from_error_classification() {
        assert!(WorkflowError::agent_from_error("spawn failed: timeout").is_retryable());
        assert!(WorkflowError::agent_from_error("connection refused").is_retryable());
        assert!(!WorkflowError::agent_from_error("bad output format").is_retryable());
    }

    #[test]
    fn test_issue_branch_name() {
        assert_eq!(issue_branch_name(42), "darq/issue-42");
        assert_eq!(issue_branch_name(1), "darq/issue-1");
        assert_eq!(issue_branch_name(9999), "darq/issue-9999");
    }

    #[test]
    fn test_workflow_error_retryable_variant() {
        let err = WorkflowError::Retryable {
            attempt: 3,
            max: 3,
            reason: "timeout".into(),
        };
        assert!(err.is_retryable());
        assert!(err.to_string().contains("attempt 3"));
        assert!(err.to_string().contains("3/3"));
    }

    #[test]
    fn test_doom_loop_error_not_retryable() {
        let err = WorkflowError::DoomLoop("stuck on same 2 test failures".into());
        assert!(!err.is_retryable());
        assert!(err.to_string().contains("doom loop detected"));
    }

    #[test]
    fn test_extract_pr_number_valid_url() {
        assert_eq!(
            extract_pr_number("https://github.com/owner/repo/pull/42").unwrap(),
            42
        );
        assert_eq!(
            extract_pr_number("https://github.com/org/project/pull/1").unwrap(),
            1
        );
        assert_eq!(
            extract_pr_number("https://github.com/a/b/pull/99999").unwrap(),
            99999
        );
    }

    #[test]
    fn test_extract_pr_number_invalid() {
        assert!(extract_pr_number("https://github.com/owner/repo/pull/").is_err());
        assert!(extract_pr_number("not-a-url").is_err());
        assert!(extract_pr_number("https://github.com/owner/repo/pull/abc").is_err());
        assert!(extract_pr_number("").is_err());
    }

    #[test]
    fn test_github_from_stderr_all_transient_patterns() {
        // Each transient pattern should produce GitHubTransient
        for msg in &[
            "Request Timeout after 30s",
            "API rate limit exceeded for user",
            "connection reset by peer",
            "TIMEOUT waiting for response",
            "Rate Limit: try again later",
            "Connection refused",
        ] {
            assert!(
                matches!(
                    WorkflowError::github_from_stderr(msg),
                    WorkflowError::GitHubTransient(_)
                ),
                "expected GitHubTransient for: {msg}"
            );
        }
    }

    #[test]
    fn test_github_from_stderr_permanent() {
        for msg in &[
            "Not Found",
            "forbidden",
            "authentication required",
            "422 Unprocessable Entity",
        ] {
            assert!(
                matches!(
                    WorkflowError::github_from_stderr(msg),
                    WorkflowError::GitHub(_)
                ),
                "expected permanent GitHub for: {msg}"
            );
        }
    }

    #[test]
    fn test_agent_from_error_all_transient_patterns() {
        for msg in &[
            "agent timeout after 300s",
            "Spawn failed: no such file",
            "connection reset",
            "process CRASH detected",
            "Premature EOF on stdin",
            "TIMEOUT",
        ] {
            assert!(
                matches!(
                    WorkflowError::agent_from_error(msg),
                    WorkflowError::AgentTransient(_)
                ),
                "expected AgentTransient for: {msg}"
            );
        }
    }

    #[test]
    fn test_agent_from_error_permanent() {
        for msg in &[
            "syntax error in generated code",
            "bad output format",
            "no changes produced",
            "empty diff",
        ] {
            assert!(
                matches!(
                    WorkflowError::agent_from_error(msg),
                    WorkflowError::AgentFailed(_)
                ),
                "expected AgentFailed for: {msg}"
            );
        }
    }
}
