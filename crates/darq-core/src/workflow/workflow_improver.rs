use crate::workflow::WorkflowError;
use crate::workflow::schema::{GuardrailConfig, VersionEntry, WorkflowDef};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Deserialize)]
pub struct GuardrailRule {
    pub pattern: String,
    pub category: String,
    pub action: String,
    #[serde(default)]
    pub enforcement: String,
    #[serde(default)]
    pub improvement: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub root_cause: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuardrailRulesConfig {
    pub guardrail_rules: Vec<GuardrailRule>,
}

static GUARDRAIL_RULES: OnceLock<Vec<GuardrailRule>> = OnceLock::new();

fn get_guardrail_rules_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".darq")
        .join("config")
        .join("guardrail_rules.yaml")
}

fn load_guardrail_rules_from_yaml() -> Option<Vec<GuardrailRule>> {
    let path = get_guardrail_rules_path();
    let content = std::fs::read_to_string(path).ok()?;
    let config: GuardrailRulesConfig = serde_yml::from_str(&content).ok()?;
    Some(config.guardrail_rules)
}

fn get_loaded_guardrail_rules() -> &'static Vec<GuardrailRule> {
    GUARDRAIL_RULES.get_or_init(|| {
        load_guardrail_rules_from_yaml().unwrap_or_else(|| {
            vec![
                GuardrailRule {
                    pattern: "pre-commit".into(),
                    category: "code_quality".into(),
                    action: "guardrail".into(),
                    enforcement: "Run lint/pre-commit checks before git commit. Fix ALL errors first.".into(),
                    improvement: String::new(),
                    summary: "Code quality check failed".into(),
                    root_cause: "Agent committed code that failed linting/pre-commit checks".into(),
                    name: "run-lint-before-commit".into(),
                },
                GuardrailRule {
                    pattern: "lint".into(),
                    category: "code_quality".into(),
                    action: "guardrail".into(),
                    enforcement: "Run lint/pre-commit checks before git commit. Fix ALL errors first.".into(),
                    improvement: String::new(),
                    summary: "Code quality check failed".into(),
                    root_cause: "Agent committed code that failed linting/pre-commit checks".into(),
                    name: "run-lint-before-commit".into(),
                },
                GuardrailRule {
                    pattern: "push".into(),
                    category: "remote_sync".into(),
                    action: "prompt_improvement".into(),
                    enforcement: String::new(),
                    improvement: "\n\nIMPORTANT: After committing, you MUST push to remote.".into(),
                    summary: "Push failed".into(),
                    root_cause: "Agent didn't push changes to remote".into(),
                    name: String::new(),
                },
                GuardrailRule {
                    pattern: "tests".into(),
                    category: "tests".into(),
                    action: "guardrail".into(),
                    enforcement: "All tests MUST pass before git commit. Run tests and fix failures.".into(),
                    improvement: String::new(),
                    summary: "Tests failed".into(),
                    root_cause: "Agent committed code with failing tests".into(),
                    name: "tests-before-commit".into(),
                },
            ]
        })
    })
}

pub struct FailureContext {
    pub error: String,
    pub agent_output: String,
    pub git_status: String,
    pub run_id: String,
}

pub struct FailureAnalysis {
    pub summary: String,
    pub root_cause: String,
    pub suggested_guardrail: Option<SuggestedGuardrail>,
    pub suggested_prompt_improvement: Option<String>,
}

pub struct SuggestedGuardrail {
    pub name: String,
    pub description: String,
    pub enforcement: String,
}

pub struct Improvement {
    pub run_id: String,
    pub summary: String,
    pub suggested_guardrail: Option<SuggestedGuardrail>,
    pub suggested_prompt_improvement: Option<String>,
}

pub struct WorkflowImprover;

impl WorkflowImprover {
    pub async fn improve(
        workflow: &WorkflowDef,
        failure_ctx: &FailureContext,
    ) -> Result<WorkflowDef, WorkflowError> {
        let analysis = Self::analyze_failure(failure_ctx).await?;

        let improvement = Improvement {
            run_id: failure_ctx.run_id.clone(),
            summary: analysis.summary.clone(),
            suggested_guardrail: analysis.suggested_guardrail,
            suggested_prompt_improvement: analysis.suggested_prompt_improvement,
        };

        let improved = Self::apply_improvement(workflow, &improvement)?;

        Ok(improved)
    }

    async fn analyze_failure(ctx: &FailureContext) -> Result<FailureAnalysis, WorkflowError> {
        let rules = get_loaded_guardrail_rules();

        let mut summary = String::new();
        let mut root_cause = String::new();
        let mut suggested_guardrail = None;
        let mut suggested_prompt_improvement = None;

        for rule in rules {
            if ctx.error.contains(&rule.pattern) {
                summary = rule.summary.clone();
                root_cause = rule.root_cause.clone();
                if rule.action == "guardrail" {
                    let name = if rule.name.is_empty() {
                        format!("{}-before-commit", rule.category)
                    } else {
                        rule.name.clone()
                    };
                    suggested_guardrail = Some(SuggestedGuardrail {
                        name,
                        description: root_cause.clone(),
                        enforcement: rule.enforcement.clone(),
                    });
                } else if rule.action == "prompt_improvement" {
                    suggested_prompt_improvement = Some(rule.improvement.clone());
                }
                break;
            }
        }

        if summary.is_empty() {
            summary = "Unknown failure".into();
            root_cause = format!("Agent failed: {}", ctx.error);
        }

        Ok(FailureAnalysis {
            summary,
            root_cause,
            suggested_guardrail,
            suggested_prompt_improvement,
        })
    }

    fn apply_improvement(
        workflow: &WorkflowDef,
        improvement: &Improvement,
    ) -> Result<WorkflowDef, WorkflowError> {
        let mut improved = workflow.clone();

        if let Some(guardrail) = &improvement.suggested_guardrail {
            improved
                .config
                .guardrails
                .get_or_insert_with(Vec::new)
                .push(GuardrailConfig {
                    name: guardrail.name.clone(),
                    learned_from: improvement.run_id.clone(),
                    description: guardrail.description.clone(),
                    enforcement: guardrail.enforcement.clone(),
                });
        }

        if let Some(prompt_improvement) = &improvement.suggested_prompt_improvement {
            improved.prompt = format!("{}\n{}", improved.prompt, prompt_improvement);
        }

        improved.config.version += 1;

        improved.config.version_history.push(VersionEntry {
            version: improved.config.version,
            change: improvement.summary.clone(),
            learned_from: improvement.run_id.clone(),
        });

        Ok(improved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::schema::{TrackerConfig, TrackerKind, WorkflowConfig};

    fn create_test_workflow() -> WorkflowDef {
        WorkflowDef {
            config: WorkflowConfig {
                name: "test".into(),
                description: None,
                tracker: TrackerConfig {
                    kind: TrackerKind::GithubIssue,
                    filter: None,
                },
                polling: None,
                workspace: None,
                hooks: None,
                agent: None,
                outcomes: None,
                version: 1,
                version_history: vec![],
                guardrails: None,
                harness: None,
                learning: None,
            },
            prompt: "Test prompt".into(),
        }
    }

    #[tokio::test]
    async fn test_improve_lint_failure() {
        let workflow = create_test_workflow();
        let ctx = FailureContext {
            error: "pre-commit hook failed: lint errors".into(),
            agent_output: String::new(),
            git_status: String::new(),
            run_id: "run-123".into(),
        };

        let improved = WorkflowImprover::improve(&workflow, &ctx).await.unwrap();
        assert_eq!(improved.config.version, 2);
        assert!(improved.config.guardrails.is_some());
        let guardrails = improved.config.guardrails.unwrap();
        assert_eq!(guardrails.len(), 1);
        assert_eq!(guardrails[0].name, "run-lint-before-commit");
    }

    #[tokio::test]
    async fn test_improve_test_failure() {
        let workflow = create_test_workflow();
        let ctx = FailureContext {
            error: "tests failed: 3 tests failing".into(),
            agent_output: String::new(),
            git_status: String::new(),
            run_id: "run-456".into(),
        };

        let improved = WorkflowImprover::improve(&workflow, &ctx).await.unwrap();
        assert_eq!(improved.config.version, 2);
        let guardrails = improved.config.guardrails.unwrap();
        assert_eq!(guardrails[0].name, "tests-before-commit");
    }

    #[tokio::test]
    async fn test_improve_push_failure() {
        let workflow = create_test_workflow();
        let ctx = FailureContext {
            error: "push failed: no upstream branch".into(),
            agent_output: String::new(),
            git_status: String::new(),
            run_id: "run-789".into(),
        };

        let improved = WorkflowImprover::improve(&workflow, &ctx).await.unwrap();
        assert!(improved.prompt.contains("MUST push"));
    }

    #[tokio::test]
    async fn test_version_increments() {
        let mut workflow = create_test_workflow();
        workflow.config.version = 2;

        let ctx = FailureContext {
            error: "tests failed".into(),
            agent_output: String::new(),
            git_status: String::new(),
            run_id: "run-999".into(),
        };

        let improved = WorkflowImprover::improve(&workflow, &ctx).await.unwrap();
        assert_eq!(improved.config.version, 3);
        assert_eq!(improved.config.version_history.len(), 1);
        assert_eq!(improved.config.version_history[0].version, 3);
    }
}
