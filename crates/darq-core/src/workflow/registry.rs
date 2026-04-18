use std::collections::HashMap;
use std::path::PathBuf;

use crate::workflow::schema::{WorkflowDef, parse_workflow};

pub struct UnifiedWorkflowRegistry {
    md_workflows: HashMap<String, WorkflowDef>,
}

impl UnifiedWorkflowRegistry {
    pub fn scan(repo_path: &str) -> Self {
        let mut md_workflows = HashMap::new();

        let search_dirs = vec![
            dirs::config_dir().map(|d| d.join("darq").join("workflows")),
            Some(PathBuf::from(repo_path).join("workflows")),
            Some(PathBuf::from(repo_path).join(".darq").join("workflows")),
        ];

        for dir in search_dirs.into_iter().flatten() {
            if !dir.is_dir() {
                continue;
            }

            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.filter_map(Result::ok) {
                    let subdir = entry.path();
                    if !subdir.is_dir() {
                        continue;
                    }

                    let workflow_file = subdir.join("WORKFLOW.md");
                    if !workflow_file.is_file() {
                        continue;
                    }

                    match parse_workflow(&workflow_file) {
                        Ok(def) => {
                            let name = def.config.name.clone();
                            tracing::info!(name = %name, path = %workflow_file.display(), "loaded workflow");
                            md_workflows.insert(name, def);
                        }
                        Err(e) => {
                            tracing::warn!(path = %workflow_file.display(), error = %e, "invalid workflow");
                        }
                    }
                }
            }
        }

        tracing::info!(count = md_workflows.len(), "workflow registry loaded");

        Self { md_workflows }
    }

    pub fn get(&self, name: &str) -> Option<&WorkflowDef> {
        self.md_workflows.get(name)
    }

    pub fn list(&self) -> Vec<String> {
        let mut names: Vec<String> = self.md_workflows.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn len(&self) -> usize {
        self.md_workflows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.md_workflows.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::tempdir;

    fn create_test_workflow(dir: &Path, name: &str) {
        let workflow_dir = dir.join(name);
        std::fs::create_dir_all(&workflow_dir).unwrap();

        let content = format!(
            r#"---
name: {}
tracker:
  kind: github-issue
version: 1
---

Test prompt for {}"#,
            name, name
        );

        std::fs::write(workflow_dir.join("WORKFLOW.md"), content).unwrap();
    }

    #[test]
    fn test_scan_empty_dir() {
        let dir = tempdir().unwrap();
        let registry = UnifiedWorkflowRegistry::scan(dir.path().to_str().unwrap());
        assert!(registry.is_empty());
    }

    #[test]
    fn test_scan_with_workflows() {
        let dir = tempdir().unwrap();
        create_test_workflow(
            dir.path().join(".darq/workflows").as_path(),
            "test-workflow",
        );

        let registry = UnifiedWorkflowRegistry::scan(dir.path().to_str().unwrap());
        assert_eq!(registry.len(), 1);
        assert!(registry.get("test-workflow").is_some());
    }

    #[test]
    fn test_list_workflows() {
        let dir = tempdir().unwrap();
        let workflows_dir = dir.path().join(".darq/workflows");
        create_test_workflow(&workflows_dir, "workflow-b");
        create_test_workflow(&workflows_dir, "workflow-a");

        let registry = UnifiedWorkflowRegistry::scan(dir.path().to_str().unwrap());
        let list = registry.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], "workflow-a");
        assert_eq!(list[1], "workflow-b");
    }

    #[test]
    fn test_get_nonexistent() {
        let dir = tempdir().unwrap();
        let registry = UnifiedWorkflowRegistry::scan(dir.path().to_str().unwrap());
        assert!(registry.get("nonexistent").is_none());
    }
}
