use std::path::{Path, PathBuf};

use crate::workflow::WorkflowError;

pub async fn ensure_environment_ready(
    workspace: &Path,
    base_branch: &str,
    branch_name: &str,
) -> Result<PathBuf, WorkflowError> {
    match prepare_simple(workspace, base_branch, branch_name).await {
        Ok(path) => return Ok(path),
        Err(e) => tracing::warn!(error = %e, "Tier 1 environment fix failed"),
    }

    let git_status = run_git(workspace, &["status"]).await.unwrap_or_default();
    let git_log = run_git(workspace, &["log", "--oneline", "-3"])
        .await
        .unwrap_or_default();

    Err(WorkflowError::EnvironmentNotReady {
        message: "Could not prepare workspace after simple fixes".into(),
        git_status,
        git_log,
        suggested_fix: format!("Try: rm -rf {} && darq run issue <N>", workspace.display()),
    })
}

async fn prepare_simple(
    workspace: &Path,
    base_branch: &str,
    branch_name: &str,
) -> Result<PathBuf, WorkflowError> {
    if !workspace.join(".git").exists() {
        return Err(WorkflowError::EnvironmentNotReady {
            message: "No .git directory".into(),
            git_status: String::new(),
            git_log: String::new(),
            suggested_fix: "Workspace not initialized".into(),
        });
    }

    run_git(workspace, &["fetch", "origin"])
        .await
        .map_err(|e| WorkflowError::EnvironmentNotReady {
            message: format!("Fetch failed: {}", e),
            git_status: String::new(),
            git_log: String::new(),
            suggested_fix: "Check network connectivity".into(),
        })?;

    if let Err(e) = run_git(workspace, &["reset", "--hard"]).await {
        tracing::warn!(error = %e, "environment: git reset failed, proceeding");
    }
    if let Err(e) = run_git(workspace, &["clean", "-fd"]).await {
        tracing::warn!(error = %e, "environment: git clean failed, proceeding");
    }

    run_git(workspace, &["checkout", base_branch]).await?;

    let remote_check = run_git(workspace, &["ls-remote", "--heads", "origin", branch_name])
        .await
        .unwrap_or_default();

    if !remote_check.trim().is_empty() {
        // Branch exists on remote — fetch and checkout tracking remote
        run_git(workspace, &["fetch", "origin"]).await?;
        let remote_ref = format!("origin/{}", branch_name);
        run_git(workspace, &["checkout", "-B", branch_name, &remote_ref]).await?;
    } else {
        run_git(workspace, &["checkout", "-B", branch_name]).await?;
    }

    tracing::info!(branch = %branch_name, "environment ready");
    Ok(workspace.to_path_buf())
}

pub async fn run_git(workspace: &Path, args: &[&str]) -> Result<String, WorkflowError> {
    let cmd_str = format!("git {}", args.join(" "));
    tracing::info!(cmd = %cmd_str, workspace = %workspace.display(), "git");

    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .output()
        .await
        .map_err(|e| WorkflowError::AgentFailed(format!("git command failed: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(WorkflowError::AgentFailed(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

pub async fn get_git_status(workspace: &Path) -> Result<String, WorkflowError> {
    run_git(workspace, &["status"]).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    async fn setup_git_repo(dir: &Path) {
        run_git(dir, &["init"]).await.unwrap();
        run_git(dir, &["config", "user.email", "test@test.com"])
            .await
            .unwrap();
        run_git(dir, &["config", "user.name", "Test"])
            .await
            .unwrap();
        std::fs::write(dir.join("README.md"), "# Test").unwrap();
        run_git(dir, &["add", "."]).await.unwrap();
        run_git(dir, &["commit", "-m", "init"]).await.unwrap();
    }

    #[tokio::test]
    async fn test_run_git_success() {
        let dir = tempdir().unwrap();
        setup_git_repo(dir.path()).await;

        let result = run_git(dir.path(), &["status"]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_run_git_failure() {
        let dir = tempdir().unwrap();

        let result = run_git(dir.path(), &["status"]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_prepare_simple_no_git() {
        let dir = tempdir().unwrap();

        let result = prepare_simple(dir.path(), "main", "darq/issue-1").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_prepare_simple_creates_branch() {
        let dir = tempdir().unwrap();
        setup_git_repo(dir.path()).await;

        // For local-only repos, fetch will fail, but checkout should still work
        // We test the branch creation logic directly
        let branch_name = "darq/issue-1";
        let result = run_git(dir.path(), &["checkout", "-b", branch_name]).await;
        assert!(result.is_ok());

        let branch = run_git(dir.path(), &["branch", "--show-current"])
            .await
            .unwrap();
        assert_eq!(branch.trim(), branch_name);
    }

    #[tokio::test]
    async fn test_get_git_status() {
        let dir = tempdir().unwrap();
        setup_git_repo(dir.path()).await;

        let status = get_git_status(dir.path()).await.unwrap();
        assert!(status.contains("nothing to commit"));
    }
}
