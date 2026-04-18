//! Canonical path construction for workflow artifacts and run directories.
//!
//! All workflows should use these functions instead of inline path construction
//! to ensure consistency and enable future path scheme changes.

use std::path::{Path, PathBuf};

/// Root directory for a specific run's artifacts.
pub fn run_dir(workspace: &Path, run_id: &str) -> PathBuf {
    workspace.join("runs").join(run_id)
}

/// Path to the plan file for a run.
pub fn plan_file(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("plan.md")
}

/// Path to review comments artifact.
pub fn review_comments(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("review_comments.md")
}

/// Path to learned patterns file.
pub fn learned_patterns(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("learned_patterns.md")
}

/// Path to diff patch artifact.
pub fn diff_patch(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("diff.patch")
}

/// Path to fix diff artifact.
pub fn fix_diff(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("fix_diff.patch")
}

/// Path to merge result artifact.
pub fn merge_result(workspace: &Path, run_id: &str) -> PathBuf {
    run_dir(workspace, run_id).join("merge_result.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_run_dir() {
        let p = run_dir(Path::new("/workspace"), "abc-123");
        assert_eq!(p, PathBuf::from("/workspace/runs/abc-123"));
    }

    #[test]
    fn test_plan_file() {
        let p = plan_file(Path::new("/ws"), "run-1");
        assert_eq!(p, PathBuf::from("/ws/runs/run-1/plan.md"));
    }

    #[test]
    fn test_learned_patterns() {
        let p = learned_patterns(Path::new("/ws"), "run-1");
        assert_eq!(p, PathBuf::from("/ws/runs/run-1/learned_patterns.md"));
    }

    #[test]
    fn test_review_comments() {
        let p = review_comments(Path::new("/ws"), "run-1");
        assert_eq!(p, PathBuf::from("/ws/runs/run-1/review_comments.md"));
    }

    #[test]
    fn test_diff_patch() {
        let p = diff_patch(Path::new("/ws"), "run-1");
        assert_eq!(p, PathBuf::from("/ws/runs/run-1/diff.patch"));
    }
}
