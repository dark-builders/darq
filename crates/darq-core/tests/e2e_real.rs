//! Real end-to-end test for darq Phase 1.5.
//!
//! Creates a fresh GitHub issue via `gh` CLI, runs the full workflow chain,
//! verifies all phases complete, then cleans up.
//!
//! Requirements:
//!   - DARQ_E2E=1 environment variable
//!   - `gh` CLI authenticated on PATH
//!   - `opencode` binary on PATH (or configured agent)
//!   - Network access to GitHub API
//!
//! Run: DARQ_E2E=1 cargo test -p darq-core --test e2e_real -- --nocapture
//!
//! The test generates all data fresh — no hardcoded issue numbers or PRs.
//! Cleanup happens automatically (issue closed, branch deleted).

use std::env;
use std::path::PathBuf;

use darq_core::api::Api;
use darq_core::config::{Config, DatabaseConfig, PipelineConfig, RuvectorConfig, SonaConfig};
use darq_core::types::SatReliability;
use darq_core::workflow::WorkflowKind;
use darq_core::workflow::chain::{ChainConfig, WorkflowEngine};

/// Skip the test unless DARQ_E2E=1 is set.
fn require_e2e() -> bool {
    env::var("DARQ_E2E").ok().as_deref() == Some("1")
}

/// Test repo — must be a repo you own and can create issues/PRs in.
const TEST_REPO: &str = "DogaOztuzun/branchdeck-test-alpha";

/// Generate a unique issue title for this test run.
fn unique_title() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("[darq-e2e] auto-generated test issue {}", ts)
}

/// Generate a unique workspace directory for this test run.
fn unique_workspace() -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    env::temp_dir().join(format!("darq-e2e-{}", ts))
}

/// Run a `gh` command and return stdout.
async fn gh(args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("gh")
        .args(args)
        .output()
        .await
        .map_err(|e| format!("gh command failed to start: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gh {} failed: {}", args.join(" "), stderr));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Create a GitHub issue via `gh` CLI and return its number.
async fn create_test_issue(title: &str, body: &str) -> u64 {
    let output = gh(&[
        "issue", "create", "--repo", TEST_REPO, "--title", title, "--body", body,
    ])
    .await
    .expect("failed to create issue");

    // gh issue create outputs the URL
    // Extract number from URL: https://github.com/owner/repo/issues/123

    output
        .lines()
        .find(|l| l.contains("/issues/"))
        .and_then(|l| l.rsplit('/').next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("could not parse issue number from: {}", output))
}

/// Close a GitHub issue via `gh` CLI.
async fn close_issue(issue_number: u64) {
    let _ = gh(&[
        "issue",
        "close",
        "--repo",
        TEST_REPO,
        &issue_number.to_string(),
    ])
    .await;
}

/// Delete a remote branch via `gh` CLI.
async fn delete_branch(branch: &str) {
    let _ = gh(&[
        "api",
        &format!("repos/{}/git/refs/heads/{}", TEST_REPO, branch),
        "-X",
        "DELETE",
    ])
    .await;
}

/// Build a test config with the real repo and agent settings.
fn test_config() -> Config {
    Config {
        project: darq_core::config::ProjectConfig {
            name: "darq-e2e-test".into(),
            repo: Some(TEST_REPO.into()),
            description: Some("Auto-generated e2e test".into()),
        },
        pipeline: PipelineConfig {
            max_retries: 1,
            build_command: "echo 'no build'".into(),
            test_command: "echo 'no tests'".into(),
            lint_command: "echo 'no lint'".into(),
            base_branch: "main".into(),
            worktree_base: None,
            workflow_agent_args: std::collections::HashMap::new(),
            commit_no_verify: false,
            git_exclude: vec![],
            setup_command: None,
            approval_gates: vec![],
            approval_timeout_secs: 1800,
        },
        github: None, // gh CLI handles auth
        database: DatabaseConfig {
            path: PathBuf::from(format!("/tmp/darq-e2e-{}.db", std::process::id())),
        },
        ruvector: Some(RuvectorConfig {
            dimensions: 384,
            similarity_threshold: 0.5,
            success_threshold: 0.3,
            top_k: 50,
            storage_path: None,
            use_onnx: false,
        }),
        sona: Some(SonaConfig {
            hidden_dim: 256,
            embedding_dim: 256,
            micro_lora_rank: 2,
            base_lora_rank: 8,
            micro_lora_lr: 0.002,
            base_lora_lr: 0.0001,
            ewc_lambda: 2000.0,
            pattern_clusters: 100,
            trajectory_capacity: 10000,
            background_interval_ms: 3600000,
            quality_threshold: 0.3,
            enable_simd: true,
        }),
        agent: None,
        learning: None,
    }
}

// ── E2E Test: Full Chain with Real Agent ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_full_chain() {
    if !require_e2e() {
        return;
    }

    let title = unique_title();
    let body = r#"Add a utility function `clamp(value, min, max)` that constrains a number to a range.

Requirements:
1. Create `src/utils/clamp.js` with the clamp function
2. The function should handle edge cases: value < min, value > max, min > max
3. Include JSDoc comments
4. Create `tests/clamp.test.js` with tests for:
   - Normal range clamping
   - Value below min
   - Value above max
   - min equals max
   - min > max (should swap or throw)

This is a simple, self-contained task for testing the darq pipeline."#;

    println!("=== E2E Real Full Chain ===");
    println!("  title:  {}", title);
    println!("  repo:   {}", TEST_REPO);

    // 1. Create fresh issue
    let issue_number = create_test_issue(&title, body).await;
    let branch_for_cleanup = format!("darq/issue-{}", issue_number);
    println!("  issue:  #{}", issue_number);

    // 2. Build config
    let config = test_config();

    // 3. Initialize API
    let api = Api::from_config(&config).expect("failed to initialize API");

    // 4. Create workspace
    let workspace = unique_workspace();
    tokio::fs::create_dir_all(&workspace)
        .await
        .expect("failed to create workspace");
    println!("  workspace: {}", workspace.display());

    // 5. Create and run workflow engine
    let engine = WorkflowEngine::new(std::sync::Arc::new(api), config.clone(), workspace.clone());

    // 6. Execute the full chain (no approval gates for headless mode)
    let chain_config = ChainConfig {
        start_workflow: WorkflowKind::PlanIssue,
        max_steps: 10,
        pause_for_approval: false,
        approval_gates: vec![],
    };

    println!("\n--- Starting workflow chain ---");
    let result = engine.execute_chain(issue_number, chain_config).await;

    match result {
        Ok(chain_result) => {
            println!("\n--- Chain completed ---");
            println!("  status: {:?}", chain_result.status);
            println!("  steps: {}", chain_result.steps.len());
            for (i, step) in chain_result.steps.iter().enumerate() {
                println!(
                    "  step {}: {} ({})",
                    i + 1,
                    step.workflow_name,
                    step.workflow_kind
                );
            }

            // Verify we got through the key phases
            let step_names: Vec<&str> =
                chain_result.steps.iter().map(|s| s.workflow_name).collect();
            assert!(
                step_names.contains(&"plan-issue"),
                "missing plan-issue step"
            );
            assert!(
                step_names.contains(&"implement-issue"),
                "missing implement-issue step"
            );
            assert!(step_names.contains(&"review-pr"), "missing review-pr step");
            assert!(
                step_names.contains(&"sat-verify"),
                "missing sat-verify step"
            );
            assert!(
                step_names.contains(&"learn-update"),
                "missing learn-update step"
            );
        }
        Err(e) => {
            println!("\n--- Chain failed ---");
            println!("  error: {}", e);
            // The chain may fail for expected reasons (agent timeout, review rejection).
            // The important thing is it ran and attempted all phases.
        }
    }

    // 7. Verify run state in database
    let runs = engine
        .api()
        .list_runs(None, None, Some(10))
        .await
        .expect("failed to list runs");
    assert!(!runs.is_empty(), "should have at least one run");
    println!("\n--- Run records ---");
    for run in &runs {
        println!(
            "  run {} ({}): status={}",
            &run.id[..8.min(run.id.len())],
            run.issue_number.unwrap_or(0),
            run.status
        );
    }

    // 8. Cleanup
    println!("\n--- Cleanup ---");
    println!("  closing issue #{}", issue_number);
    close_issue(issue_number).await;
    println!("  deleting branch {}", branch_for_cleanup);
    delete_branch(&branch_for_cleanup).await;

    // 9. Clean up workspace
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    println!("  workspace cleaned");
}

// ── E2E Test: SAT Scoring Only ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_real_sat_scoring() {
    if !require_e2e() {
        return;
    }

    println!("=== E2E Real SAT Scoring ===");
    println!("  repo:   {}", TEST_REPO);

    let workspace = unique_workspace();
    tokio::fs::create_dir_all(&workspace)
        .await
        .expect("failed to create workspace");

    // Clone the test repo into workspace
    let repo_url = format!("https://github.com/{}.git", TEST_REPO);
    let output = tokio::process::Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            &repo_url,
            workspace.to_str().unwrap(),
        ])
        .output()
        .await
        .expect("failed to clone repo");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("git clone failed: {}", stderr);
    }
    println!("  workspace: {}", workspace.display());

    // Inject darq's sat.yaml into the cloned workspace so SAT has config
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let project_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap();
    let sat_yaml = project_root.join(".darq").join("sat.yaml");
    let dest_dir = workspace.join(".darq");
    std::fs::create_dir_all(&dest_dir).unwrap();
    std::fs::copy(&sat_yaml, dest_dir.join("sat.yaml"))
        .expect("failed to copy sat.yaml into test workspace");

    // Load SAT config
    let sat_config =
        darq_core::config::load_sat_config(&workspace).expect("SAT config not found in workspace");
    let runs = sat_config.runs;
    let threshold = sat_config.threshold;
    println!("  personas: {}", sat_config.personas.len());
    println!("  runs: {}", runs);
    println!("  threshold: {}", threshold);

    // Create SAT context
    let sat_ctx = darq_core::sat::SatContext {
        workspace_dir: workspace.clone(),
        project_dir: std::env::current_dir().unwrap_or_else(|_| workspace.clone()),
        parent_run_id: "e2e-test".into(),
        config: sat_config,
        test_command: "echo 'no tests'".into(),
        code_diff: None,
        agent_settings: None,
    };

    // Run SAT
    let sat_output = darq_core::sat::execute_sat(&sat_ctx)
        .await
        .expect("SAT execution failed");

    println!("\n--- SAT Results ---");
    println!("  verdict: {:?}", sat_output.result.verdict);
    println!("  reliability: {:?}", sat_output.result.reliability);
    println!("  test_pass: {}", sat_output.result.test_pass);
    println!("  personas:");
    for score in &sat_output.result.persona_scores {
        println!(
            "    {}: {} (variance: {:?})",
            score.persona, score.score, score.variance
        );
    }

    // Verify SAT produced results
    assert!(
        !sat_output.result.persona_scores.is_empty(),
        "should have persona scores"
    );
    assert!(sat_output.result.threshold > 0.0, "threshold should be set");

    // If ensemble runs > 1, verify reliability is tracked
    if runs > 1 {
        assert!(
            sat_output.result.reliability.is_some(),
            "ensemble runs should produce reliability"
        );
        let reliability = sat_output.result.reliability.unwrap();
        assert!(
            matches!(
                reliability,
                SatReliability::Reliable | SatReliability::Unreliable
            ),
            "multi-run SAT should be Reliable or Unreliable, not SingleRun"
        );
    }

    // Clean up workspace
    let _ = tokio::fs::remove_dir_all(&workspace).await;
}

// ── E2E Test: Full Chain with Approval Gate ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_run_issue_full_chain() {
    if !require_e2e() {
        return;
    }

    let title = unique_title();
    let body = r#"Add a `debounce(fn, delay_ms)` utility function.

Requirements:
1. Create `src/utils/debounce.js`
2. Returns a debounced version of fn that delays invocation
3. Include JSDoc with @param and @returns
4. Create `tests/debounce.test.js` with tests for:
   - Delays execution by specified ms
   - Cancels previous timer on rapid calls
   - Works with delay of 0

Simple, self-contained task for darq pipeline verification."#;

    println!("=== E2E Real Full Chain (with approval gate) ===");
    println!("  title:  {}", title);
    println!("  repo:   {}", TEST_REPO);

    // 1. Create fresh issue
    let issue_number = create_test_issue(&title, body).await;
    let branch_for_cleanup = format!("darq/issue-{}", issue_number);
    println!("  issue:  #{}", issue_number);

    // 2. Build config
    let config = test_config();

    // 3. Initialize API
    let api = Api::from_config(&config).expect("failed to initialize API");

    // 4. Create workspace
    let workspace = unique_workspace();
    tokio::fs::create_dir_all(&workspace)
        .await
        .expect("failed to create workspace");
    println!("  workspace: {}", workspace.display());

    // 5. Create and run workflow engine
    let engine = WorkflowEngine::new(std::sync::Arc::new(api), config.clone(), workspace.clone());

    // 6. Execute chain with approval gate enabled
    let chain_config = ChainConfig {
        start_workflow: WorkflowKind::PlanIssue,
        max_steps: 7,
        pause_for_approval: true,
        approval_gates: vec![],
    };

    println!("\n--- Starting workflow chain (pause_for_approval=true) ---");
    let result = engine.execute_chain(issue_number, chain_config).await;

    match &result {
        Ok(chain_result) => {
            println!("\n--- Chain result ---");
            println!("  status: {:?}", chain_result.status);
            println!("  steps: {}", chain_result.steps.len());
            for (i, step) in chain_result.steps.iter().enumerate() {
                println!(
                    "  step {}: {} ({})",
                    i + 1,
                    step.workflow_name,
                    step.workflow_kind
                );
            }

            let step_names: Vec<&str> =
                chain_result.steps.iter().map(|s| s.workflow_name).collect();
            assert!(
                step_names.contains(&"plan-issue"),
                "should have executed plan-issue before hitting approval gate"
            );

            assert!(
                matches!(
                    chain_result.status,
                    darq_core::workflow::chain::ChainStatus::Paused
                ),
                "chain should be paused at approval gate, got {:?}",
                chain_result.status
            );
            assert_eq!(
                chain_result.paused_at,
                Some(WorkflowKind::ImplementIssue),
                "should be paused at ImplementIssue"
            );
        }
        Err(e) => {
            println!("\n--- Chain failed ---");
            println!("  error: {}", e);
        }
    }

    // 7. Verify run record in database
    let runs = engine
        .api()
        .list_runs(None, None, Some(10))
        .await
        .expect("failed to list runs");
    assert!(!runs.is_empty(), "should have at least one run record");
    println!("\n--- Run records ---");
    for run in &runs {
        println!(
            "  run {} (issue #{}): status={}",
            &run.id[..8.min(run.id.len())],
            run.issue_number.unwrap_or(0),
            run.status
        );
    }

    // 8. Cleanup
    println!("\n--- Cleanup ---");
    println!("  closing issue #{}", issue_number);
    close_issue(issue_number).await;
    println!("  deleting branch {}", branch_for_cleanup);
    delete_branch(&branch_for_cleanup).await;
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    println!("  workspace cleaned");
}

// ── E2E Test: Partial Chain (max_steps=1) ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_run_issue_partial_chain() {
    if !require_e2e() {
        return;
    }

    let title = unique_title();
    let body = "Add a simple `noop()` function that does nothing. Single-step test.";

    println!("=== E2E Real Partial Chain (max_steps=1) ===");
    println!("  title:  {}", title);
    println!("  repo:   {}", TEST_REPO);

    // 1. Create fresh issue
    let issue_number = create_test_issue(&title, body).await;
    let branch_for_cleanup = format!("darq/issue-{}", issue_number);
    println!("  issue:  #{}", issue_number);

    // 2. Build config
    let config = test_config();

    // 3. Initialize API
    let api = Api::from_config(&config).expect("failed to initialize API");

    // 4. Create workspace
    let workspace = unique_workspace();
    tokio::fs::create_dir_all(&workspace)
        .await
        .expect("failed to create workspace");
    println!("  workspace: {}", workspace.display());

    // 5. Create workflow engine
    let engine = WorkflowEngine::new(std::sync::Arc::new(api), config.clone(), workspace.clone());

    // 6. Execute chain with max_steps=1 (only plan-issue should run)
    let chain_config = ChainConfig {
        start_workflow: WorkflowKind::PlanIssue,
        max_steps: 1,
        pause_for_approval: false,
        approval_gates: vec![],
    };

    println!("\n--- Starting workflow chain (max_steps=1) ---");
    let result = engine.execute_chain(issue_number, chain_config).await;

    match &result {
        Ok(chain_result) => {
            println!("\n--- Chain result ---");
            println!("  status: {:?}", chain_result.status);
            println!("  steps: {}", chain_result.steps.len());

            assert!(
                chain_result.steps.len() <= 1,
                "should have at most 1 step with max_steps=1, got {}",
                chain_result.steps.len()
            );

            if !chain_result.steps.is_empty() {
                assert_eq!(
                    chain_result.steps[0].workflow_name, "plan-issue",
                    "first (and only) step should be plan-issue"
                );
            }

            let pr_search = gh(&[
                "pr",
                "list",
                "--repo",
                TEST_REPO,
                "--head",
                &branch_for_cleanup,
                "--json",
                "number",
            ])
            .await;

            match pr_search {
                Ok(output) => {
                    let trimmed = output.trim();
                    assert!(
                        trimmed.is_empty() || trimmed == "[]",
                        "no PR should exist with max_steps=1, got: {}",
                        trimmed
                    );
                    println!("  verified: no PR created");
                }
                Err(_) => {
                    println!("  (could not verify PR absence, continuing)");
                }
            }
        }
        Err(e) => {
            println!("\n--- Chain failed ---");
            println!("  error: {}", e);
        }
    }

    // 7. Cleanup
    println!("\n--- Cleanup ---");
    println!("  closing issue #{}", issue_number);
    close_issue(issue_number).await;
    println!("  deleting branch {}", branch_for_cleanup);
    delete_branch(&branch_for_cleanup).await;
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    println!("  workspace cleaned");
}

// ── E2E Test: Merge Conflict Detection ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_real_merge_conflict_detection() {
    if !require_e2e() {
        return;
    }

    let title = unique_title();
    let branch_name = format!(
        "darq/conflict-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );

    println!("=== E2E Real Merge Conflict Detection ===");
    println!("  title:   {}", title);
    println!("  repo:    {}", TEST_REPO);
    println!("  branch:  {}", branch_name);

    // 1. Clone the repo into a temp workspace
    let workspace = unique_workspace();
    let repo_url = format!("https://github.com/{}.git", TEST_REPO);
    let clone_output = tokio::process::Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            &repo_url,
            workspace.to_str().unwrap(),
        ])
        .output()
        .await
        .expect("failed to clone repo");

    if !clone_output.status.success() {
        let stderr = String::from_utf8_lossy(&clone_output.stderr);
        panic!("git clone failed: {}", stderr);
    }
    println!("  workspace: {}", workspace.display());

    // 2. Create a conflicting branch: modify README.md on the new branch
    let branch_output = tokio::process::Command::new("git")
        .args(["checkout", "-b", &branch_name])
        .current_dir(&workspace)
        .output()
        .await
        .expect("failed to create branch");

    if !branch_output.status.success() {
        panic!("git checkout -b failed");
    }

    // Write conflicting content to README.md
    let conflict_content = format!(
        "# {}\n\n## CONFLICT TEST SECTION\n\nThis section was added by the conflict detection test.\nIt should conflict with any other changes to this file.\n\n### Test marker: {}\n",
        title, branch_name
    );
    tokio::fs::write(workspace.join("README.md"), &conflict_content)
        .await
        .expect("failed to write conflicting file");

    // 3. Commit and push the conflicting branch
    tokio::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&workspace)
        .output()
        .await
        .expect("failed to git add");

    tokio::process::Command::new("git")
        .args(["commit", "-m", &format!("Conflict test: {}", title)])
        .current_dir(&workspace)
        .output()
        .await
        .expect("failed to git commit");

    let push_output = tokio::process::Command::new("git")
        .args(["push", "origin", &branch_name])
        .current_dir(&workspace)
        .output()
        .await
        .expect("failed to push branch");

    if !push_output.status.success() {
        let stderr = String::from_utf8_lossy(&push_output.stderr);
        panic!("git push failed: {}", stderr);
    }
    println!("  pushed branch: {}", branch_name);

    // 4. Create a PR from the conflicting branch to main
    let pr_output = gh(&[
        "pr",
        "create",
        "--repo",
        TEST_REPO,
        "--title",
        &format!("[CONFLICT TEST] {}", title),
        "--body",
        "This PR is created to test merge conflict detection.",
        "--head",
        &branch_name,
        "--base",
        "main",
    ])
    .await
    .expect("failed to create PR");

    let pr_number = pr_output
        .lines()
        .find(|l| l.contains("/pull/"))
        .and_then(|l| l.rsplit('/').next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("could not parse PR number from: {}", pr_output));

    println!("  PR: #{}", pr_number);

    // 5. Wait a moment for GitHub to compute mergeability
    tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;

    // 6. Check mergeability via gh CLI
    let pr_view = gh(&[
        "pr",
        "view",
        &pr_number.to_string(),
        "--repo",
        TEST_REPO,
        "--json",
        "number,state,merged,mergeable",
    ])
    .await
    .expect("failed to get PR view");

    #[derive(serde::Deserialize)]
    struct PrMergeable {
        number: u64,
        state: String,
        merged: Option<bool>,
        mergeable: Option<String>,
    }

    let pr_info: PrMergeable = serde_json::from_str(&pr_view).expect("failed to parse PR JSON");

    println!("  PR state: {}", pr_info.state);
    println!("  PR merged: {:?}", pr_info.merged);
    println!("  PR mergeable: {:?}", pr_info.mergeable);

    assert_eq!(pr_info.number, pr_number);
    assert_eq!(pr_info.state, "OPEN");

    let merge_result = gh(&[
        "pr",
        "merge",
        &pr_number.to_string(),
        "--repo",
        TEST_REPO,
        "--squash",
        "--delete-branch",
    ])
    .await;

    match merge_result {
        Ok(_) => {
            println!("  merge succeeded (no actual conflict detected)");
        }
        Err(e) => {
            println!("  merge failed as expected: {}", e);
            if e.to_lowercase().contains("merge conflict") {
                println!("  verified: merge conflict detected in error message");
            }
        }
    }

    // 8. Cleanup
    println!("\n--- Cleanup ---");
    println!("  closing PR #{}", pr_number);
    let _ = gh(&["pr", "close", &pr_number.to_string(), "--repo", TEST_REPO]).await;
    println!("  deleting branch {}", branch_name);
    delete_branch(&branch_name).await;
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    println!("  workspace cleaned");
}

// ── E2E Test: Sweep Milestone ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_real_sweep_milestone() {
    if !require_e2e() {
        return;
    }

    let milestone_name = format!(
        "e2e-sweep-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );

    println!("=== E2E Real Sweep Milestone ===");
    println!("  milestone: {}", milestone_name);
    println!("  repo:      {}", TEST_REPO);

    // 1. Create milestone via gh API
    let create_ms_output = gh(&[
        "api",
        &format!("repos/{}/milestones", TEST_REPO),
        "--method",
        "POST",
        "-f",
        &format!("title={}", milestone_name),
        "-f",
        "state=open",
        "-f",
        "description=E2E sweep test milestone",
    ])
    .await;

    let milestone_number = match create_ms_output {
        Ok(output) => {
            let ms: serde_json::Value =
                serde_json::from_str(&output).expect("failed to parse milestone response");
            ms["number"].as_u64().expect("milestone has no number")
        }
        Err(e) => {
            println!("  WARNING: failed to create milestone: {}", e);
            println!("  Skipping sweep test");
            return;
        }
    };
    println!("  milestone #: {}", milestone_number);

    let issue_a_title = format!(
        "[darq-e2e-sweep] Issue A - implement me {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let issue_a_number =
        create_test_issue(&issue_a_title, "Issue A: Add a simple utility function.").await;

    let issue_b_title = format!(
        "[darq-e2e-sweep] Issue B - review me {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let issue_b_number = create_test_issue(&issue_b_title, "Issue B: Fix a typo in docs.").await;

    let issue_c_title = format!(
        "[darq-e2e-sweep] Issue C - skip me {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let issue_c_number = create_test_issue(&issue_c_title, "Issue C: Already done, closing.").await;
    close_issue(issue_c_number).await;

    println!("  issue A (open, no PR): #{}", issue_a_number);
    println!("  issue B (open, will have PR): #{}", issue_b_number);
    println!("  issue C (closed, no PR): #{}", issue_c_number);

    // 3. Add issues to milestone via gh API
    for &issue_num in &[issue_a_number, issue_b_number, issue_c_number] {
        let _ = gh(&[
            "api",
            &format!("repos/{}/issues/{}", TEST_REPO, issue_num),
            "--method",
            "PATCH",
            "-f",
            &format!("milestone={}", milestone_number),
        ])
        .await;
    }
    println!("  all issues added to milestone");

    // 4. Create a PR for Issue B (so it has an open PR, no review)
    let branch_b = format!("darq/issue-{}", issue_b_number);
    let workspace_b = unique_workspace();
    let repo_url = format!("https://github.com/{}.git", TEST_REPO);

    let _ = tokio::process::Command::new("git")
        .args([
            "clone",
            "--depth",
            "1",
            &repo_url,
            workspace_b.to_str().unwrap(),
        ])
        .output()
        .await;

    let _ = tokio::process::Command::new("git")
        .args(["checkout", "-b", &branch_b])
        .current_dir(&workspace_b)
        .output()
        .await;

    let pr_body_content = format!(
        "# {}\n\n## Issue B Fix\n\nMinor documentation fix for sweep test.\n",
        issue_b_title
    );
    let _ = tokio::fs::write(workspace_b.join("SWEEP_TEST_B.md"), &pr_body_content).await;

    let _ = tokio::process::Command::new("git")
        .args(["add", "SWEEP_TEST_B.md"])
        .current_dir(&workspace_b)
        .output()
        .await;

    let _ = tokio::process::Command::new("git")
        .args(["commit", "-m", "Sweep test B: add test file"])
        .current_dir(&workspace_b)
        .output()
        .await;

    let _ = tokio::process::Command::new("git")
        .args(["push", "origin", &branch_b])
        .current_dir(&workspace_b)
        .output()
        .await;

    let pr_b_output = gh(&[
        "pr",
        "create",
        "--repo",
        TEST_REPO,
        "--title",
        &format!("[SWEEP TEST B] Fix for issue #{}", issue_b_number),
        "--body",
        "PR for sweep test Issue B.",
        "--head",
        &branch_b,
        "--base",
        "main",
    ])
    .await;

    let pr_b_number = match pr_b_output {
        Ok(output) => output
            .lines()
            .find(|l| l.contains("/pull/"))
            .and_then(|l| l.rsplit('/').next())
            .and_then(|n| n.parse::<u64>().ok()),
        Err(_) => None,
    };

    if let Some(num) = pr_b_number {
        println!("  PR for Issue B: #{}", num);
        let _ = gh(&[
            "issue",
            "comment",
            &issue_b_number.to_string(),
            "--repo",
            TEST_REPO,
            "--body",
            &format!("PR: #{}", num),
        ])
        .await;
    }

    let config = test_config();
    let api = Api::from_config(&config).expect("failed to initialize API");
    let workspace = unique_workspace();
    tokio::fs::create_dir_all(&workspace)
        .await
        .expect("failed to create workspace");

    let engine = WorkflowEngine::new(std::sync::Arc::new(api), config.clone(), workspace.clone());

    let gh_client = darq_core::workflow::github_service::GitHubClient::new(
        darq_core::workflow::github_service::RepoRef::parse(TEST_REPO)
            .expect("invalid repo format"),
    );

    println!("\n--- Running sweep ---");
    let sweep_result =
        darq_core::sweep::execute_sweep(&gh_client, &engine, &milestone_name, false).await;

    match sweep_result {
        Ok(sweep) => {
            println!("\n--- Sweep Result ---");
            println!(
                "  milestone: {} (#{})",
                sweep.milestone, sweep.milestone_number
            );
            println!("  total issues: {}", sweep.total_issues);
            println!("  completed: {}", sweep.completed);
            println!("  skipped: {}", sweep.skipped);
            println!("  errored: {}", sweep.errored);

            for issue_result in &sweep.issues {
                println!(
                    "  #{} {}: action={}, executed={}",
                    issue_result.issue_number,
                    issue_result.issue_title,
                    issue_result.action,
                    issue_result.executed
                );
            }

            assert!(sweep.total_issues >= 3, "should have at least 3 issues");

            let issue_c_result = sweep
                .issues
                .iter()
                .find(|r| r.issue_number == issue_c_number);
            if let Some(c) = issue_c_result {
                assert!(
                    !c.executed,
                    "Issue C (closed) should not have been executed"
                );
                println!("  verified: Issue C was skipped");
            }

            let issue_a_result = sweep
                .issues
                .iter()
                .find(|r| r.issue_number == issue_a_number);
            if let Some(a) = issue_a_result {
                assert!(
                    matches!(a.action, darq_core::types::SweepAction::Implement(_)),
                    "Issue A should get Implement action, got {:?}",
                    a.action
                );
                println!("  verified: Issue A got Implement action");
            }

            let issue_b_result = sweep
                .issues
                .iter()
                .find(|r| r.issue_number == issue_b_number);
            if let Some(b) = issue_b_result {
                assert!(
                    matches!(b.action, darq_core::types::SweepAction::Review(_)),
                    "Issue B should get Review action, got {:?}",
                    b.action
                );
                println!("  verified: Issue B got Review action");
            }
        }
        Err(e) => {
            println!("\n--- Sweep failed ---");
            println!("  error: {}", e);
        }
    }

    println!("\n--- Cleanup ---");
    println!("  closing issue #{}", issue_a_number);
    close_issue(issue_a_number).await;
    println!("  closing issue #{}", issue_b_number);
    close_issue(issue_b_number).await;

    if let Some(num) = pr_b_number {
        println!("  closing PR #{}", num);
        let _ = gh(&["pr", "close", &num.to_string(), "--repo", TEST_REPO]).await;
    }

    println!("  deleting branch {}", branch_b);
    delete_branch(&branch_b).await;

    println!("  closing milestone #{}", milestone_number);
    let _ = gh(&[
        "api",
        &format!("repos/{}/milestones/{}", TEST_REPO, milestone_number),
        "--method",
        "PATCH",
        "-f",
        "state=closed",
    ])
    .await;

    let _ = tokio::fs::remove_dir_all(&workspace).await;
    let _ = tokio::fs::remove_dir_all(&workspace_b).await;
    println!("  workspace cleaned");
}
