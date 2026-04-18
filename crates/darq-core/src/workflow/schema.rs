//! WORKFLOW.md schema types and parser.
//!
//! Supports Symphony-compatible YAML frontmatter + markdown body format.
//! Includes guardrails, harnessing, learning, and version tracking.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

use crate::workflow::WorkflowError;

/// Parsed WORKFLOW.md: YAML frontmatter + markdown body.
#[derive(Debug, Clone)]
pub struct WorkflowDef {
    pub config: WorkflowConfig,
    pub prompt: String,
}

/// YAML frontmatter of WORKFLOW.md.
/// Symphony-compatible base + darq extensions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct WorkflowConfig {
    pub name: String,
    pub description: Option<String>,
    pub tracker: TrackerConfig,
    pub polling: Option<PollingConfig>,
    pub workspace: Option<WorkspaceConfig>,
    pub hooks: Option<HooksConfig>,
    pub agent: Option<AgentConfig>,
    pub outcomes: Option<Vec<OutcomeConfig>>,

    #[serde(default = "default_version")]
    pub version: u32,

    #[serde(default)]
    pub version_history: Vec<VersionEntry>,

    pub guardrails: Option<Vec<GuardrailConfig>>,

    pub harness: Option<Vec<HarnessConfig>>,

    pub learning: Option<LearningConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackerConfig {
    pub kind: TrackerKind,
    pub filter: Option<HashMap<String, serde_json::Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrackerKind {
    GithubIssue,
    GithubPr,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollingConfig {
    #[serde(default = "default_polling_interval")]
    pub interval_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HooksConfig {
    pub after_create: Option<String>,
    pub before_run: Option<String>,
    pub after_run: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub max_turns: Option<u32>,
    pub max_budget_usd: Option<f64>,
    pub timeout_minutes: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeConfig {
    pub name: String,
    pub detect: OutcomeDetector,
    pub next: OutcomeAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeDetector {
    PrCreated,
    CiPassing,
    FileExists,
    RunFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeAction {
    Complete,
    Retry,
    ImproveWorkflow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailConfig {
    pub name: String,
    pub learned_from: String,
    pub description: String,
    pub enforcement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub harness_type: HarnessType,
    pub description: String,
    pub command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessType {
    GhPrCheck,
    Command,
    GitCheck,
    FileExists,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LearningConfig {
    pub inject_past_patterns: Option<bool>,
    pub record: Option<Vec<LearningHint>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LearningHint {
    pub what_worked: Option<String>,
    pub what_failed: Option<String>,
    pub pattern: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionEntry {
    pub version: u32,
    pub change: String,
    pub learned_from: String,
}

fn default_version() -> u32 {
    1
}

fn default_polling_interval() -> u64 {
    30_000
}

/// Parse WORKFLOW.md file (YAML frontmatter + markdown body).
pub fn parse_workflow(path: &Path) -> Result<WorkflowDef, WorkflowError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| WorkflowError::Config(format!("read {}: {}", path.display(), e)))?;

    parse_workflow_content(&content)
}

/// Parse workflow content string.
pub fn parse_workflow_content(content: &str) -> Result<WorkflowDef, WorkflowError> {
    let trimmed = content.trim_start();

    if !trimmed.starts_with("---") {
        return Err(WorkflowError::Config(
            "workflow must start with YAML frontmatter (---)".into(),
        ));
    }

    let after_first = &trimmed[3..];
    let end_pos = after_first.find("---").ok_or_else(|| {
        WorkflowError::Config("unclosed frontmatter — missing closing ---".into())
    })?;

    let frontmatter = &after_first[..end_pos];
    let prompt = after_first[end_pos + 3..].trim().to_string();

    let config: WorkflowConfig = serde_yml::from_str(frontmatter)
        .map_err(|e| WorkflowError::Config(format!("frontmatter parse: {e}")))?;

    Ok(WorkflowDef { config, prompt })
}

/// Render template variables in prompt using Liquid syntax.
pub fn render_template(
    template: &str,
    vars: &HashMap<String, serde_json::Value>,
) -> Result<String, WorkflowError> {
    let engine = liquid::ParserBuilder::with_stdlib()
        .build()
        .map_err(|e| WorkflowError::Config(format!("template engine: {e}")))?;

    let parsed = engine
        .parse(template)
        .map_err(|e| WorkflowError::Config(format!("template parse: {e}")))?;

    let globals: liquid::Object = vars
        .iter()
        .map(|(k, v)| {
            (
                k.clone().into(),
                liquid::model::to_value(v).unwrap_or_default(),
            )
        })
        .collect();

    parsed
        .render(&globals)
        .map_err(|e| WorkflowError::Config(format!("template render: {e}")))
}

/// Serialize workflow back to WORKFLOW.md format.
pub fn serialize_workflow(workflow: &WorkflowDef) -> Result<String, WorkflowError> {
    let frontmatter = serde_yml::to_string(&workflow.config)
        .map_err(|e| WorkflowError::Config(format!("serialize: {e}")))?;

    Ok(format!("---\n{}\n---\n\n{}", frontmatter, workflow.prompt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_valid_workflow() {
        let content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 1
---

Test prompt"#;

        let result = parse_workflow_content(content).unwrap();
        assert_eq!(result.config.name, "test-workflow");
        assert_eq!(result.config.version, 1);
        assert_eq!(result.prompt, "Test prompt");
    }

    #[test]
    fn test_parse_with_guardrails() {
        let content = r#"---
name: test-workflow
tracker:
  kind: github-issue
guardrails:
  - name: no-force-push
    learned_from: run-123
    description: Don't force push
    enforcement: "Do NOT force push"
---

Test prompt"#;

        let result = parse_workflow_content(content).unwrap();
        let guardrails = result.config.guardrails.unwrap();
        assert_eq!(guardrails.len(), 1);
        assert_eq!(guardrails[0].name, "no-force-push");
    }

    #[test]
    fn test_parse_with_harness() {
        let content = r#"---
name: test-workflow
tracker:
  kind: github-issue
harness:
  - name: pr-exists
    type: gh-pr-check
    description: PR must exist
  - name: tests-pass
    type: command
    command: "npm test"
    description: Tests must pass
---

Test prompt"#;

        let result = parse_workflow_content(content).unwrap();
        let harness = result.config.harness.unwrap();
        assert_eq!(harness.len(), 2);
    }

    #[test]
    fn test_parse_with_version_history() {
        let content = r#"---
name: test-workflow
tracker:
  kind: github-issue
version: 2
version_history:
  - version: 2
    change: Added guardrail
    learned_from: run-456
---

Test prompt"#;

        let result = parse_workflow_content(content).unwrap();
        assert_eq!(result.config.version, 2);
        assert_eq!(result.config.version_history.len(), 1);
    }

    #[test]
    fn test_parse_missing_frontmatter() {
        let content = "No frontmatter here";

        let result = parse_workflow_content(content);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_unclosed_frontmatter() {
        let content = "---\nname: test\nNo closing";

        let result = parse_workflow_content(content);
        assert!(result.is_err());
    }

    #[test]
    fn test_render_template() {
        let template = "Hello {{ name }}!";
        let mut vars = HashMap::new();
        vars.insert("name".into(), serde_json::json!("World"));

        let result = render_template(template, &vars).unwrap();
        assert_eq!(result, "Hello World!");
    }

    #[test]
    fn test_render_template_loop() {
        let template = "{% for item in items %}- {{ item }}\n{% endfor %}";
        let mut vars = HashMap::new();
        vars.insert("items".into(), serde_json::json!(["one", "two", "three"]));

        let result = render_template(template, &vars).unwrap();
        assert!(result.contains("- one"));
        assert!(result.contains("- two"));
        assert!(result.contains("- three"));
    }

    #[test]
    fn test_serialize_workflow() {
        let workflow = WorkflowDef {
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
        };

        let result = serialize_workflow(&workflow).unwrap();
        assert!(result.contains("name: test"));
        assert!(result.contains("---"));
        assert!(result.contains("Test prompt"));
    }
}
