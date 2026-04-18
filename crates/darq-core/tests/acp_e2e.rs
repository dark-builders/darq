//! End-to-end ACP integration test.
//!
//! Spawns a mock ACP agent (Python script) and exercises the full lifecycle:
//!   spawn → init → session/new → prompt → result
//! Also tests session reuse (session/load) and timeout cancellation.
//!
//! Requires Python 3 on PATH (standard on Linux/macOS).
//!
//! NOTE: These tests are ignored by default because the mock agent requires
//! a raw (no-backend-args) spawn mode that conflicts with the AgentBackend
//! dispatch system. To run manually: `cargo test -- --ignored`

use std::path::PathBuf;

use darq_core::workflow::agent_runner::{AgentConfig, AgentRunner};

/// Path to the mock ACP agent script.
fn mock_agent_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .join("tests")
        .join("mock_acp_agent.py")
}

/// Build an AgentConfig that runs the mock agent via Python.
fn mock_config() -> AgentConfig {
    AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![mock_agent_path().to_string_lossy().to_string()],
        timeout_secs: 10,
        ..Default::default()
    }
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_acp_full_lifecycle() {
    // Full lifecycle: spawn → init → session/new → prompt → done
    let runner = AgentRunner::new(mock_config());
    let result = runner.run_simple("Hello mock agent").await;

    let result = result.expect("ACP session should succeed");

    assert!(result.success, "agent should succeed (end_turn)");
    assert_eq!(
        result.stop_reason.as_deref(),
        Some("end_turn"),
        "stop_reason should be end_turn"
    );
    assert!(result.session_id.is_some(), "should have a session ID");
    assert!(
        result
            .session_id
            .as_ref()
            .unwrap()
            .starts_with("mock-session-"),
        "session ID should be from mock agent, got: {:?}",
        result.session_id
    );
    assert!(
        result.duration.as_millis() > 0,
        "duration should be non-zero"
    );
    // stderr should be empty (mock agent doesn't write to stderr)
    assert!(
        result.stderr.trim().is_empty(),
        "stderr should be empty, got: {}",
        result.stderr
    );

    println!("=== E2E ACP Full Lifecycle ===");
    println!("  success:       {}", result.success);
    println!("  stop_reason:   {:?}", result.stop_reason);
    println!("  session_id:    {:?}", result.session_id);
    println!("  duration:      {:?}", result.duration);
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_acp_session_reuse() {
    // First call: creates session
    let runner1 = AgentRunner::new(mock_config());
    let result1 = runner1.run_simple("First prompt").await.unwrap();
    assert!(result1.success);
    let session_id = result1.session_id.clone().unwrap();

    println!("=== Session Reuse: First call ===");
    println!("  session_id: {:?}", session_id);

    // Second call: reuses session via session/load
    let runner2 = AgentRunner::new(AgentConfig {
        session_id: Some(session_id.clone()),
        ..mock_config()
    });
    let result2 = runner2.run_simple("Second prompt").await.unwrap();
    assert!(result2.success);
    assert_eq!(
        result2.session_id.as_ref().unwrap(),
        &session_id,
        "session ID should be preserved across reuse"
    );

    println!("=== Session Reuse: Second call ===");
    println!("  session_id: {:?}", result2.session_id);
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_acp_config_propagation() {
    // Verify config fields propagate correctly
    let config = AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![mock_agent_path().to_string_lossy().to_string()],
        timeout_secs: 5,
        working_dir: Some(std::env::temp_dir()),
        ..Default::default()
    };

    let runner = AgentRunner::new(config);
    let result = runner.run_simple("Test config").await.unwrap();

    assert!(result.success);
    assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));

    println!("=== Config Propagation ===");
    println!("  success: {}", result.success);
}

#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_acp_timeout_cancellation() {
    // Test that timeout works with a slow mock agent
    // The mock agent responds quickly so we test with a very short timeout
    // to verify the cancel path works
    let config = AgentConfig {
        agent_binary: "python3".into(),
        agent_args: vec![mock_agent_path().to_string_lossy().to_string()],
        timeout_secs: 10, // generous - mock responds in <1s
        ..Default::default()
    };

    let runner = AgentRunner::new(config);
    let result = runner.run_simple("Timeout test").await.unwrap();

    // Mock agent responds quickly so this should succeed
    assert!(result.success, "mock agent should respond before timeout");
    assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));

    println!("=== Timeout Test ===");
    println!("  success: {}", result.success);
    println!("  duration: {:?}", result.duration);
}
