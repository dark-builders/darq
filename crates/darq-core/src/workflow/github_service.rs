//! GitHub API client using gh CLI subprocess calls.
//!
//! Replaces the former octocrab-based GitHubService. All GitHub API operations
//! shell out to `gh` CLI, parse JSON output via serde_json, and return typed results.

use serde::Deserialize;

use crate::workflow::WorkflowError;

// ── RepoRef ──

/// Repository reference (owner/repo).
#[derive(Debug, Clone)]
pub struct RepoRef {
    pub owner: String,
    pub repo: String,
}

impl RepoRef {
    pub fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
        }
    }

    /// Parse "owner/repo" format.
    pub fn parse(s: &str) -> Result<Self, WorkflowError> {
        let (owner, repo) = s.split_once('/').ok_or_else(|| {
            WorkflowError::Config(format!("invalid repo format: '{s}', expected 'owner/repo'"))
        })?;
        if owner.is_empty() || repo.is_empty() {
            return Err(WorkflowError::Config(format!(
                "invalid repo format: '{s}', owner and repo must be non-empty"
            )));
        }
        Ok(Self::new(owner, repo))
    }
}

impl std::fmt::Display for RepoRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

// ── Custom model types ──

/// GitHub issue (from `gh issue view --json` output).
#[derive(Debug, Clone, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: String, // "OPEN" or "CLOSED"
    pub labels: Vec<Label>,
    pub milestone: Option<Milestone>,
    /// Note: `pullRequest` is not available from `gh issue list/view`.
    /// Use `list_pull_requests()` to find PRs associated with an issue.
    #[serde(default)]
    pub pull_request: Option<PullRequestRef>,
}

/// Label on an issue.
#[derive(Debug, Clone, Deserialize)]
pub struct Label {
    pub name: String,
}

/// Milestone on an issue.
#[derive(Debug, Clone, Deserialize)]
pub struct Milestone {
    pub number: u64,
    pub title: String,
}

/// Pull request reference embedded in issue JSON.
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestRef {
    pub url: Option<String>,
}

/// GitHub pull request (from `gh pr view --json` output).
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub state: String, // "OPEN", "CLOSED", "MERGED"
    pub mergeable: Option<String>,
}

/// Pull request review (from `gh pr view --json reviews` output).
#[derive(Debug, Clone, Deserialize)]
pub struct Review {
    pub state: String, // "APPROVED", "CHANGES_REQUESTED", "COMMENTED", "DISMISSED"
}

/// Wrapper for gh pr view --json reviews output.
#[derive(Debug, Deserialize)]
struct PrReviewsResponse {
    reviews: Vec<Review>,
}

/// Parse a number from a GitHub URL (e.g., https://github.com/owner/repo/pull/123 → 123).
fn parse_number_from_url(output: &str) -> Result<u64, WorkflowError> {
    output
        .trim()
        .split('/')
        .next_back()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .ok_or_else(|| {
            WorkflowError::GitHub(format!(
                "failed to parse number from URL: {}",
                output.trim()
            ))
        })
}

// ── GitHubClient ──

/// GitHub API client using gh CLI subprocess calls.
pub struct GitHubClient {
    repo: RepoRef,
}

impl GitHubClient {
    pub fn new(repo: RepoRef) -> Self {
        Self { repo }
    }

    /// Run a gh CLI command and return stdout.
    ///
    /// For `gh api` calls, `--repo` is NOT added (repo is in the endpoint path).
    /// For all other subcommands (`gh pr`, `gh issue`), `--repo` is added.
    async fn run_gh(&self, args: &[&str]) -> Result<String, WorkflowError> {
        let mut cmd = tokio::process::Command::new("gh");
        cmd.args(args);

        // gh api doesn't support --repo — repo is in the endpoint path
        let is_api = args.first() == Some(&"api");
        if !is_api {
            cmd.arg("--repo").arg(self.repo.to_string());
        }

        let output = cmd
            .output()
            .await
            .map_err(|e| WorkflowError::GitHub(format!("gh spawn failed: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(WorkflowError::GitHub(format!(
                "gh {} failed (exit {:?}): {}",
                args.join(" "),
                output.status.code(),
                stderr
            )));
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Run a gh command with JSON output, parse into T.
    async fn run_gh_json<T: serde::de::DeserializeOwned>(
        &self,
        args: &[&str],
    ) -> Result<T, WorkflowError> {
        let stdout = self.run_gh(args).await?;
        serde_json::from_str(&stdout)
            .map_err(|e| WorkflowError::GitHub(format!("gh JSON parse failed: {e}")))
    }

    // ── Issue operations ──

    /// Get a single issue by number.
    pub async fn get_issue(&self, number: u64) -> Result<Issue, WorkflowError> {
        self.run_gh_json(&[
            "issue",
            "view",
            &number.to_string(),
            "--json",
            "number,title,body,state,labels,milestone",
        ])
        .await
    }

    /// List all open issues in a milestone.
    pub async fn list_milestone_issues(&self, milestone: u64) -> Result<Vec<Issue>, WorkflowError> {
        self.run_gh_json(&[
            "issue",
            "list",
            "--milestone",
            &milestone.to_string(),
            "--state",
            "open",
            "--limit",
            "5000",
            "--json",
            "number,title,body,state,labels,milestone",
        ])
        .await
    }

    /// List all issues (open + closed) in a milestone.
    pub async fn list_all_milestone_issues(
        &self,
        milestone: u64,
    ) -> Result<Vec<Issue>, WorkflowError> {
        self.run_gh_json(&[
            "issue",
            "list",
            "--milestone",
            &milestone.to_string(),
            "--state",
            "all",
            "--limit",
            "5000",
            "--json",
            "number,title,body,state,labels,milestone",
        ])
        .await
    }

    /// Create a comment on an issue.
    pub async fn create_comment(&self, issue: u64, body: &str) -> Result<(), WorkflowError> {
        self.run_gh(&["issue", "comment", &issue.to_string(), "--body", body])
            .await?;
        Ok(())
    }

    /// Create a new issue with title, body, and labels. Returns the issue number.
    pub async fn create_issue(
        &self,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<u64, WorkflowError> {
        let mut args: Vec<&str> = vec!["issue", "create", "--title", title, "--body", body];
        // Add each label as a separate --label flag
        let label_flags: Vec<String> = labels.iter().map(|l| l.to_string()).collect();
        for label in &label_flags {
            args.push("--label");
            args.push(label.as_str());
        }
        let stdout = self.run_gh(&args).await?;
        parse_number_from_url(&stdout)
    }

    // ── PR operations ──

    /// Create a pull request. Returns the PR number.
    pub async fn create_pr(
        &self,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
    ) -> Result<u64, WorkflowError> {
        let stdout = self
            .run_gh(&[
                "pr", "create", "--title", title, "--head", head, "--base", base, "--body", body,
            ])
            .await?;
        parse_number_from_url(&stdout)
    }

    /// Find a PR by head branch name. Returns PR number if found.
    pub async fn find_pr_by_branch(&self, branch: &str) -> Result<Option<u64>, WorkflowError> {
        let stdout = self
            .run_gh(&[
                "pr", "list", "--head", branch, "--json", "number", "--limit", "1",
            ])
            .await?;
        let trimmed = stdout.trim();
        if trimmed.is_empty() || trimmed == "[]" {
            return Ok(None);
        }
        // Parse JSON array: [{"number": N}]
        #[derive(Deserialize)]
        struct PrEntry {
            number: u64,
        }
        let entries: Vec<PrEntry> = serde_json::from_str(trimmed)
            .map_err(|e| WorkflowError::GitHub(format!("parse pr list: {e}")))?;
        Ok(entries.into_iter().next().map(|e| e.number))
    }

    /// Get a pull request by number.
    pub async fn get_pr(&self, number: u64) -> Result<PullRequest, WorkflowError> {
        self.run_gh_json(&[
            "pr",
            "view",
            &number.to_string(),
            "--json",
            "number,state,mergeable",
        ])
        .await
    }

    /// Check the mergeability status of a pull request.
    ///
    /// Returns the mergeable status string: `"MERGEABLE"`, `"CONFLICTING"`, or `"UNKNOWN"`.
    /// GitHub may return `"UNKNOWN"` when mergeability is still being computed asynchronously.
    pub async fn check_mergeable(&self, number: u64) -> Result<String, WorkflowError> {
        let pr = self.get_pr(number).await?;
        Ok(pr.mergeable.unwrap_or("UNKNOWN".into()))
    }

    /// List reviews on a pull request.
    pub async fn list_pr_reviews(&self, number: u64) -> Result<Vec<Review>, WorkflowError> {
        let response: PrReviewsResponse = self
            .run_gh_json(&["pr", "view", &number.to_string(), "--json", "reviews"])
            .await?;
        Ok(response.reviews)
    }

    /// Get the diff of a pull request as a string.
    pub async fn get_pr_diff(&self, number: u64) -> Result<String, WorkflowError> {
        self.run_gh(&["pr", "diff", &number.to_string()]).await
    }

    // ── Milestone operations ──

    /// Find a milestone by name (title). Returns its number, or None if not found.
    pub async fn list_milestone_by_name(&self, name: &str) -> Result<Option<u64>, WorkflowError> {
        let stdout = self
            .run_gh(&[
                "api",
                &format!(
                    "repos/{}/{}/milestones?state=all&per_page=100",
                    self.repo.owner, self.repo.repo
                ),
                "--paginate",
                "--jq",
                &format!(".[] | select(.title == \"{}\") | .number", name),
            ])
            .await?;

        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        trimmed
            .parse::<u64>()
            .map(Some)
            .map_err(|e| WorkflowError::GitHub(format!("failed to parse milestone number: {e}")))
    }

    /// Squash merge a pull request.
    pub async fn merge_pr(&self, number: u64) -> Result<(), WorkflowError> {
        let output = tokio::process::Command::new("gh")
            .args([
                "pr",
                "merge",
                &number.to_string(),
                "--squash",
                "--delete-branch",
            ])
            .arg("--repo")
            .arg(self.repo.to_string())
            .output()
            .await
            .map_err(|e| WorkflowError::GitHub(format!("gh spawn failed: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // Detect merge conflicts
            if stderr.to_lowercase().contains("merge conflict") {
                return Err(WorkflowError::MergeConflict(number));
            }
            return Err(WorkflowError::GitHub(format!(
                "gh pr merge failed (exit {:?}): {}",
                output.status.code(),
                stderr
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_repo_ref_parse() {
        let repo = RepoRef::parse("owner/repo").unwrap();
        assert_eq!(repo.owner, "owner");
        assert_eq!(repo.repo, "repo");
    }

    #[test]
    fn test_repo_ref_parse_with_slashes_in_repo() {
        let repo = RepoRef::parse("org/repo-name").unwrap();
        assert_eq!(repo.owner, "org");
        assert_eq!(repo.repo, "repo-name");
    }

    #[test]
    fn test_repo_ref_parse_invalid() {
        assert!(RepoRef::parse("no-slash").is_err());
        assert!(RepoRef::parse("/repo").is_err());
        assert!(RepoRef::parse("owner/").is_err());
        assert!(RepoRef::parse("").is_err());
    }

    #[test]
    fn test_repo_ref_display() {
        let repo = RepoRef::new("owner", "repo");
        assert_eq!(repo.to_string(), "owner/repo");
    }

    #[test]
    fn test_issue_deserialize() {
        let json = r#"{
            "number": 42,
            "title": "Test issue",
            "body": "Description",
            "state": "OPEN",
            "labels": [{"name": "bug"}, {"name": "p1"}],
            "milestone": {"number": 1, "title": "v1.0"}
        }"#;
        let issue: Issue = serde_json::from_str(json).unwrap();
        assert_eq!(issue.number, 42);
        assert_eq!(issue.title, "Test issue");
        assert_eq!(issue.state, "OPEN");
        assert_eq!(issue.labels.len(), 2);
        assert_eq!(issue.labels[0].name, "bug");
        assert_eq!(issue.milestone.as_ref().unwrap().title, "v1.0");
        // pull_request is always None from gh CLI (field not available)
        assert!(issue.pull_request.is_none());
    }

    #[test]
    fn test_issue_deserialize_no_pr() {
        let json = r#"{
            "number": 1,
            "title": "No PR",
            "body": null,
            "state": "CLOSED",
            "labels": [],
            "milestone": null
        }"#;
        let issue: Issue = serde_json::from_str(json).unwrap();
        assert_eq!(issue.number, 1);
        assert!(issue.pull_request.is_none());
        assert!(issue.milestone.is_none());
        assert!(issue.body.is_none());
    }

    #[test]
    fn test_pull_request_deserialize() {
        let json = r#"{
            "number": 99,
            "state": "MERGED",
            "mergeable": "MERGEABLE"
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.number, 99);
        assert_eq!(pr.state, "MERGED");
        assert_eq!(pr.mergeable.as_deref(), Some("MERGEABLE"));
    }

    #[test]
    fn test_review_deserialize() {
        let json = r#"{"state": "APPROVED"}"#;
        let review: Review = serde_json::from_str(json).unwrap();
        assert_eq!(review.state, "APPROVED");
    }

    #[test]
    fn test_pr_reviews_response_deserialize() {
        let json = r#"{
            "reviews": [
                {"state": "CHANGES_REQUESTED"},
                {"state": "APPROVED"}
            ]
        }"#;
        let response: PrReviewsResponse = serde_json::from_str(json).unwrap();
        assert_eq!(response.reviews.len(), 2);
        assert_eq!(response.reviews[0].state, "CHANGES_REQUESTED");
        assert_eq!(response.reviews[1].state, "APPROVED");
    }

    #[test]
    fn test_github_client_new() {
        let repo = RepoRef::new("owner", "repo");
        let _client = GitHubClient::new(repo);
        // Verify constructor compiles and takes RepoRef
    }

    #[test]
    fn test_pull_request_mergeable_conflicting() {
        let json = r#"{
            "number": 10,
            "state": "OPEN",
            "merged": false,
            "mergeable": "CONFLICTING"
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.number, 10);
        assert_eq!(pr.mergeable, Some("CONFLICTING".into()));
    }

    #[test]
    fn test_pull_request_mergeable_null() {
        let json = r#"{
            "number": 11,
            "state": "OPEN",
            "merged": false,
            "mergeable": null
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.number, 11);
        assert_eq!(pr.mergeable, None);
    }

    #[test]
    fn test_pull_request_mergeable_missing() {
        let json = r#"{
            "number": 12,
            "state": "OPEN",
            "merged": false
        }"#;
        let pr: PullRequest = serde_json::from_str(json).unwrap();
        assert_eq!(pr.number, 12);
        assert_eq!(pr.mergeable, None);
    }
}
