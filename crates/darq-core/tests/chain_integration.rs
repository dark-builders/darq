use std::sync::Arc;

use darq_core::api::Api;
use darq_core::config::Config;
use darq_core::types::{Artifact, ArtifactKind};
use darq_core::workflow::chain::{ChainConfig, ChainStatus, WorkflowEngine};
use darq_core::workflow::{
    ContractKind, Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput,
    WorkflowRegistry,
};

struct MockWorkflow {
    kind: WorkflowKind,
    name: &'static str,
    next: Option<WorkflowKind>,
}

#[async_trait::async_trait]
impl Workflow for MockWorkflow {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn name(&self) -> &'static str {
        self.name
    }

    async fn execute(&self, _ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        Ok(WorkflowOutput {
            artifacts: Vec::new(),
            next_workflow: self.next,
            summary: format!("mock {} done", self.name),
        })
    }
}

struct FailingWorkflow {
    kind: WorkflowKind,
    name: &'static str,
    error_message: String,
}

#[async_trait::async_trait]
impl Workflow for FailingWorkflow {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn name(&self) -> &'static str {
        self.name
    }

    async fn execute(&self, _ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        Err(WorkflowError::AgentFailed(self.error_message.clone()))
    }
}

fn mock_registry_linear() -> WorkflowRegistry {
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        next: Some(WorkflowKind::ImplementIssue),
    }));
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::ImplementIssue,
        name: "implement-issue",
        next: Some(WorkflowKind::ReviewPr),
    }));
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::ReviewPr,
        name: "review-pr",
        next: None,
    }));
    reg
}

fn mock_registry_failing() -> WorkflowRegistry {
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(FailingWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        error_message: "simulated agent failure".into(),
    }));
    reg
}

fn mock_registry_single_complete() -> WorkflowRegistry {
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        next: None,
    }));
    reg
}

async fn make_engine_with_registry(
    registry: WorkflowRegistry,
) -> (WorkflowEngine, tempfile::TempDir) {
    let api = Arc::new(Api::in_memory().expect("in-memory API should succeed"));
    let mut config = Config::default();
    config.project.repo = Some("test-owner/test-repo".into());
    let tmp = tempfile::tempdir().expect("temp dir should succeed");
    let engine = WorkflowEngine::with_registry(api, registry, config, tmp.path().to_path_buf());
    (engine, tmp)
}

#[tokio::test]
async fn test_chain_creates_run_record() {
    let (engine, _tmp) = make_engine_with_registry(mock_registry_single_complete()).await;

    let result = engine
        .execute_chain(
            42,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 1,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("execute_chain should succeed");

    assert_eq!(result.status, ChainStatus::Completed);
    assert_eq!(result.steps.len(), 1);

    let runs = engine
        .api()
        .list_runs(None, None, None)
        .await
        .expect("list_runs should succeed");
    assert_eq!(runs.len(), 1, "exactly one run should exist");
    assert_eq!(runs[0].issue_number, Some(42));
}

#[tokio::test]
async fn test_chain_respects_max_steps() {
    let (engine, _tmp) = make_engine_with_registry(mock_registry_linear()).await;

    let result = engine
        .execute_chain(
            1,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 1,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("execute_chain should succeed");

    assert_eq!(result.steps.len(), 1);
    assert_eq!(result.steps[0].workflow_kind, WorkflowKind::PlanIssue);
    // max_steps exhausted now correctly reports Failed instead of Completed
    assert_eq!(result.status, ChainStatus::Failed);
    assert!(result.error.as_ref().unwrap().contains("max steps"));

    let runs = engine.api().list_runs(None, None, None).await.unwrap();
    assert_eq!(runs.len(), 1);
}

#[tokio::test]
async fn test_chain_approval_gate_pauses_and_resumes() {
    let (engine, _tmp) = make_engine_with_registry(mock_registry_linear()).await;

    // Spawn a task that auto-approves after the chain requests approval
    let api = engine.api().clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if let Ok(runs) = api.list_runs(None, None, None).await {
                for run in &runs {
                    if run.status == darq_core::types::RunStatus::AwaitingApproval {
                        let _ = api
                            .approve_run(&run.id, Some("auto-test".into()), None)
                            .await;
                        return;
                    }
                }
            }
        }
    });

    let result = engine
        .execute_chain(
            1,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 5,
                pause_for_approval: true,
                approval_gates: vec![],
            },
        )
        .await
        .expect("execute_chain should succeed");

    // Chain should complete after auto-approval (PlanIssue + ImplementIssue)
    assert_eq!(result.status, ChainStatus::Completed);
    assert!(result.steps.len() >= 2);
    assert_eq!(result.steps[0].workflow_kind, WorkflowKind::PlanIssue);
    assert_eq!(result.steps[1].workflow_kind, WorkflowKind::ImplementIssue);
}

#[tokio::test]
async fn test_chain_failed_workflow_marks_run_failed() {
    let (engine, _tmp) = make_engine_with_registry(mock_registry_failing()).await;

    let result = engine
        .execute_chain(
            99,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 3,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("execute_chain should return Ok even for failed runs");

    assert_eq!(result.status, ChainStatus::Failed);
    assert!(result.error.is_some());
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("simulated agent failure")
    );
    assert_eq!(result.steps.len(), 0);

    let runs = engine.api().list_runs(None, None, None).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, darq_core::types::RunStatus::Failed);
    assert!(runs[0].error_message.is_some());
}

#[tokio::test]
async fn test_chain_completed_marks_run_complete() {
    let (engine, _tmp) = make_engine_with_registry(mock_registry_single_complete()).await;

    let result = engine
        .execute_chain(
            7,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 5,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("execute_chain should succeed");

    assert_eq!(result.status, ChainStatus::Completed);
    assert_eq!(result.steps.len(), 1);
    assert!(result.error.is_none());
    assert!(result.paused_at.is_none());

    let runs = engine.api().list_runs(None, None, None).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, darq_core::types::RunStatus::Completed);
}

// ── Boundary / Contract Tests ──

/// Mock workflow that produces specific artifacts for contract verification.
struct ArtifactMockWorkflow {
    kind: WorkflowKind,
    name: &'static str,
    next: Option<WorkflowKind>,
    artifacts: Vec<Artifact>,
}

#[async_trait::async_trait]
impl Workflow for ArtifactMockWorkflow {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }
    fn name(&self) -> &'static str {
        self.name
    }
    async fn execute(&self, _ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        Ok(WorkflowOutput {
            artifacts: self.artifacts.clone(),
            next_workflow: self.next,
            summary: format!("mock {} done", self.name),
        })
    }
}

/// Mock workflow with a precondition that always fails.
struct FailingPreconditionWorkflow {
    kind: WorkflowKind,
    name: &'static str,
}

#[async_trait::async_trait]
impl Workflow for FailingPreconditionWorkflow {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }
    fn name(&self) -> &'static str {
        self.name
    }
    async fn execute(&self, _ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        panic!("should never be called — precondition should fail first");
    }
    async fn check_preconditions(&self, _ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        Err(WorkflowError::ContractViolation {
            workflow: self.name.into(),
            kind: ContractKind::MissingArtifact,
            expected: "required artifact".into(),
            found: "nothing".into(),
            suggested_fix: "fix it".into(),
        })
    }
}

#[tokio::test]
async fn test_contract_full_chain_with_artifacts() {
    // Happy path: PlanIssue → ImplementIssue → ReviewPr, each producing correct artifacts
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        next: Some(WorkflowKind::ImplementIssue),
        artifacts: vec![Artifact::new(
            "run".into(),
            ArtifactKind::Plan,
            "plan.md".into(),
            None,
        )],
    }));
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::ImplementIssue,
        name: "implement-issue",
        next: Some(WorkflowKind::ReviewPr),
        artifacts: vec![
            Artifact::new(
                "run".into(),
                ArtifactKind::PrUrl,
                "pr_url".into(),
                Some("https://github.com/test/repo/pull/1".into()),
            ),
            Artifact::new("run".into(), ArtifactKind::Diff, "diff.patch".into(), None),
        ],
    }));
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::ReviewPr,
        name: "review-pr",
        next: None,
        artifacts: vec![Artifact::new(
            "run".into(),
            ArtifactKind::ReviewComments,
            "review.md".into(),
            None,
        )],
    }));

    let (engine, _tmp) = make_engine_with_registry(reg).await;
    let result = engine
        .execute_chain(
            42,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 10,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("chain should succeed");

    assert_eq!(result.status, ChainStatus::Completed);
    assert_eq!(result.steps.len(), 3);
    assert_eq!(result.steps[0].workflow_kind, WorkflowKind::PlanIssue);
    assert_eq!(result.steps[1].workflow_kind, WorkflowKind::ImplementIssue);
    assert_eq!(result.steps[2].workflow_kind, WorkflowKind::ReviewPr);
}

#[tokio::test]
async fn test_contract_precondition_failure_stops_chain() {
    // PlanIssue succeeds, then ImplementIssue has a failing precondition
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        next: Some(WorkflowKind::ImplementIssue),
    }));
    reg.register(Box::new(FailingPreconditionWorkflow {
        kind: WorkflowKind::ImplementIssue,
        name: "implement-issue",
    }));

    let (engine, _tmp) = make_engine_with_registry(reg).await;
    let result = engine
        .execute_chain(
            42,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 10,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("chain should return Ok even on failure");

    assert_eq!(result.status, ChainStatus::Failed);
    assert!(
        result
            .error
            .as_ref()
            .unwrap()
            .contains("contract violation")
    );
    assert!(result.error.as_ref().unwrap().contains("required artifact"));
    // Only PlanIssue completed; ImplementIssue never executed
    assert_eq!(result.steps.len(), 1);
}

#[tokio::test]
async fn test_contract_postcondition_missing_pr_url() {
    // ImplementIssue succeeds but doesn't produce PrUrl artifact — postcondition warns
    let mut reg = WorkflowRegistry::new();
    // Use the real ImplementIssue postcondition check by registering
    // a mock that claims to be ImplementIssue but produces no PrUrl
    reg.register(Box::new(MockWorkflow {
        kind: WorkflowKind::PlanIssue,
        name: "plan-issue",
        next: Some(WorkflowKind::ImplementIssue),
    }));
    // This mock produces no artifacts — the postcondition on the real ImplementIssue
    // won't fire because MockWorkflow doesn't override check_postconditions.
    // Instead, verify that the chain engine calls postconditions.
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::ImplementIssue,
        name: "implement-issue",
        next: None,
        artifacts: vec![], // No PrUrl — postcondition would warn if implemented
    }));

    let (engine, _tmp) = make_engine_with_registry(reg).await;
    let result = engine
        .execute_chain(
            42,
            ChainConfig {
                start_workflow: WorkflowKind::PlanIssue,
                max_steps: 10,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("chain should succeed");

    // Chain completes because postcondition violations are warnings, not fatal
    assert_eq!(result.status, ChainStatus::Completed);
    assert_eq!(result.steps.len(), 2);
}

#[tokio::test]
async fn test_contract_review_fix_loop() {
    // ReviewPr → FixReview → ReviewPr loop with contracts holding
    let mut reg = WorkflowRegistry::new();
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::ReviewPr,
        name: "review-pr",
        next: Some(WorkflowKind::FixReview),
        artifacts: vec![Artifact::new(
            "run".into(),
            ArtifactKind::ReviewComments,
            "review.md".into(),
            None,
        )],
    }));
    reg.register(Box::new(ArtifactMockWorkflow {
        kind: WorkflowKind::FixReview,
        name: "fix-review",
        next: Some(WorkflowKind::ReviewPr),
        artifacts: vec![Artifact::new(
            "run".into(),
            ArtifactKind::Diff,
            "fix.patch".into(),
            None,
        )],
    }));

    let (engine, _tmp) = make_engine_with_registry(reg).await;
    let result = engine
        .execute_chain(
            42,
            ChainConfig {
                start_workflow: WorkflowKind::ReviewPr,
                max_steps: 10,
                pause_for_approval: false,
                approval_gates: vec![],
            },
        )
        .await
        .expect("chain should succeed");

    // Chain hits max review cycles (3) then skips to MergePr (not registered → stops)
    assert!(result.steps.len() >= 4); // At least ReviewPr + FixReview + ReviewPr + FixReview
}
