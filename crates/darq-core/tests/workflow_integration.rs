//! Integration tests for the self-improving WORKFLOW.md system.

use tempfile::tempdir;

use darq_core::workflow::registry::UnifiedWorkflowRegistry;
use darq_core::workflow::schema::{parse_workflow, serialize_workflow};
use darq_core::workflow::workflow_improver::{FailureContext, WorkflowImprover};

#[test]
fn test_full_workflow_lifecycle() {
    let dir = tempdir().unwrap();
    let workflow_dir = dir.path().join(".darq/workflows/test-workflow");
    std::fs::create_dir_all(&workflow_dir).unwrap();

    let initial_content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

    std::fs::write(workflow_dir.join("WORKFLOW.md"), initial_content).unwrap();

    let def = parse_workflow(&workflow_dir.join("WORKFLOW.md")).unwrap();
    assert_eq!(def.config.name, "test-workflow");
    assert_eq!(def.config.version, 1);
    assert!(def.config.guardrails.is_none());
}

#[test]
fn test_workflow_improvement_adds_guardrail() {
    let dir = tempdir().unwrap();
    let workflow_dir = dir.path().join(".darq/workflows/test-workflow");
    std::fs::create_dir_all(&workflow_dir).unwrap();

    let initial_content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

    std::fs::write(workflow_dir.join("WORKFLOW.md"), initial_content).unwrap();

    let def = parse_workflow(&workflow_dir.join("WORKFLOW.md")).unwrap();

    let ctx = FailureContext {
        error: "pre-commit hook failed: lint errors".into(),
        agent_output: String::new(),
        git_status: String::new(),
        run_id: "run-123".into(),
    };

    let improved = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(WorkflowImprover::improve(&def, &ctx))
        .unwrap();

    assert_eq!(improved.config.version, 2);
    assert!(improved.config.guardrails.is_some());
    let guardrails = improved.config.guardrails.as_ref().unwrap();
    assert_eq!(guardrails.len(), 1);
    assert_eq!(guardrails[0].name, "run-lint-before-commit");

    let serialized = serialize_workflow(&improved).unwrap();
    assert!(serialized.contains("version: 2"));
    assert!(serialized.contains("run-lint-before-commit"));
}

#[test]
fn test_workflow_improvement_adds_prompt_instruction() {
    let dir = tempdir().unwrap();
    let workflow_dir = dir.path().join(".darq/workflows/test-workflow");
    std::fs::create_dir_all(&workflow_dir).unwrap();

    let initial_content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

    std::fs::write(workflow_dir.join("WORKFLOW.md"), initial_content).unwrap();

    let def = parse_workflow(&workflow_dir.join("WORKFLOW.md")).unwrap();

    let ctx = FailureContext {
        error: "push failed: no upstream branch".into(),
        agent_output: String::new(),
        git_status: String::new(),
        run_id: "run-456".into(),
    };

    let improved = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(WorkflowImprover::improve(&def, &ctx))
        .unwrap();

    assert!(improved.prompt.contains("MUST push"));
}

#[test]
fn test_registry_scans_workflows() {
    let dir = tempdir().unwrap();
    let workflow_dir = dir.path().join(".darq/workflows/test-workflow");
    std::fs::create_dir_all(&workflow_dir).unwrap();

    let content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

    std::fs::write(workflow_dir.join("WORKFLOW.md"), content).unwrap();

    let registry = UnifiedWorkflowRegistry::scan(dir.path().to_str().unwrap());
    assert_eq!(registry.len(), 1);
    assert!(registry.get("test-workflow").is_some());
}

#[test]
fn test_version_history_tracking() {
    let dir = tempdir().unwrap();
    let workflow_dir = dir.path().join(".darq/workflows/test-workflow");
    std::fs::create_dir_all(&workflow_dir).unwrap();

    let initial_content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

    std::fs::write(workflow_dir.join("WORKFLOW.md"), initial_content).unwrap();

    let def = parse_workflow(&workflow_dir.join("WORKFLOW.md")).unwrap();

    let ctx = FailureContext {
        error: "tests failed".into(),
        agent_output: String::new(),
        git_status: String::new(),
        run_id: "run-789".into(),
    };

    let improved = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(WorkflowImprover::improve(&def, &ctx))
        .unwrap();

    assert_eq!(improved.config.version_history.len(), 1);
    assert_eq!(improved.config.version_history[0].version, 2);
    assert_eq!(improved.config.version_history[0].learned_from, "run-789");
}
