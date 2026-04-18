use crate::workflow::schema::WorkflowDef;
use crate::workflow::{Workflow, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput};

pub struct MdWorkflow {
    def: WorkflowDef,
}

impl MdWorkflow {
    pub fn new(def: WorkflowDef) -> Self {
        Self { def }
    }
}

#[async_trait::async_trait]
impl Workflow for MdWorkflow {
    fn kind(&self) -> WorkflowKind {
        match self.def.config.name.as_str() {
            "implement-issue" => WorkflowKind::ImplementIssue,
            "plan-issue" => WorkflowKind::PlanIssue,
            "review-pr" => WorkflowKind::ReviewPr,
            "fix-review" => WorkflowKind::FixReview,
            "merge-pr" => WorkflowKind::MergePr,
            _ => WorkflowKind::ImplementIssue,
        }
    }

    fn name(&self) -> &'static str {
        match self.def.config.name.as_str() {
            "implement-issue" => "implement-issue (MD)",
            "plan-issue" => "plan-issue (MD)",
            "review-pr" => "review-pr (MD)",
            "fix-review" => "fix-review (MD)",
            "merge-pr" => "merge-pr (MD)",
            _ => "unknown (MD)",
        }
    }

    async fn execute(&self, ctx: &WorkflowContext) -> Result<WorkflowOutput, WorkflowError> {
        crate::workflow::executor::execute_md(&self.def, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::schema::{TrackerConfig, TrackerKind};

    #[test]
    fn test_md_workflow_kind() {
        let def = WorkflowDef {
            config: crate::workflow::schema::WorkflowConfig {
                name: "implement-issue".into(),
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
            prompt: "Test".into(),
        };

        let workflow = MdWorkflow::new(def);
        assert_eq!(workflow.kind(), WorkflowKind::ImplementIssue);
        assert_eq!(workflow.name(), "implement-issue (MD)");
    }
}
