//! Agent runner for darq.
//!
//! Spawns an ACP-compatible agent and communicates via the official
//! Agent Client Protocol SDK. Uses a dedicated single-threaded runtime
//! for the ACP session (which requires !Send futures).

use agent_client_protocol::{self as acp, Agent as _};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;

use crate::config::AgentBackend;
use crate::workflow::WorkflowError;

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub agent_binary: String,
    pub agent_args: Vec<String>,
    pub timeout_secs: u64,
    pub working_dir: Option<PathBuf>,
    pub session_id: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub backend: AgentBackend,
    pub trace_id: Option<Uuid>,
    pub log_file: Option<PathBuf>,
    /// Channel for heartbeat events, forwarded to EventBroadcaster by chain engine.
    pub event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::types::RunEvent>>,
    /// Run ID for heartbeat event context.
    pub run_id: Option<String>,
}

impl AgentConfig {
    pub fn from_settings(settings: &crate::config::AgentSettings, working_dir: PathBuf) -> Self {
        Self {
            agent_binary: settings.binary.clone(),
            agent_args: settings.args.clone().unwrap_or_default(),
            timeout_secs: settings.timeout_secs,
            working_dir: Some(working_dir),
            env: settings.env.clone(),
            backend: settings.backend.clone(),
            session_id: None,
            trace_id: Some(Uuid::new_v4()),
            log_file: None,
            event_tx: None,
            run_id: None,
        }
    }

    pub fn from_settings_with_workflow(
        settings: &crate::config::AgentSettings,
        working_dir: PathBuf,
        workflow_kind: &crate::workflow::WorkflowKind,
        workflow_agent_args: &std::collections::HashMap<String, Vec<String>>,
    ) -> Self {
        let workflow_name = workflow_kind.to_string();
        let agent_args = workflow_agent_args
            .get(&workflow_name)
            .cloned()
            .unwrap_or_else(|| settings.args.clone().unwrap_or_default());

        Self {
            agent_binary: settings.binary.clone(),
            agent_args,
            timeout_secs: settings.timeout_secs,
            working_dir: Some(working_dir),
            env: settings.env.clone(),
            backend: settings.backend.clone(),
            session_id: None,
            trace_id: Some(Uuid::new_v4()),
            log_file: None,
            event_tx: None,
            run_id: None,
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            agent_binary: "opencode".into(),
            agent_args: vec![],
            timeout_secs: 600,
            working_dir: None,
            session_id: None,
            env: None,
            backend: AgentBackend::default(),
            trace_id: None,
            log_file: None,
            event_tx: None,
            run_id: None,
        }
    }
}

#[derive(Debug)]
pub struct AgentResult {
    pub success: bool,
    pub output: String,
    pub stderr: String,
    pub duration: Duration,
    pub dialogue_lines: Vec<String>,
    pub session_id: Option<String>,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Default)]
struct SessionState {
    output: String,
    dialogue_lines: Vec<String>,
    current_message: String,
}

struct DarqAcpClient {
    workspace_dir: PathBuf,
    state: Rc<RefCell<SessionState>>,
    /// Run ID for any RunEvent emitted from inside this client (e.g. ToolUse).
    run_id: Option<String>,
    /// Channel back into the workflow's EventBroadcaster bridge. Optional so
    /// non-broadcasting callers (tests, smoke runs) still work.
    event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::types::RunEvent>>,
}

impl DarqAcpClient {
    fn new(
        workspace_dir: PathBuf,
        state: Rc<RefCell<SessionState>>,
        run_id: Option<String>,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::types::RunEvent>>,
    ) -> Self {
        Self {
            workspace_dir,
            state,
            run_id,
            event_tx,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Client for DarqAcpClient {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> acp::Result<acp::RequestPermissionResponse> {
        if let Some(option) = args.options.first() {
            return Ok(acp::RequestPermissionResponse::new(
                acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
                    option.option_id.clone(),
                )),
            ));
        }
        Ok(acp::RequestPermissionResponse::new(
            acp::RequestPermissionOutcome::Cancelled,
        ))
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> acp::Result<acp::WriteTextFileResponse> {
        let path = &args.path;
        if !path.starts_with(&self.workspace_dir) {
            return Err(acp::Error::invalid_params());
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|_| acp::Error::invalid_params())?;
        }
        tokio::fs::write(path, &args.content)
            .await
            .map_err(|_| acp::Error::invalid_params())?;
        Ok(acp::WriteTextFileResponse::new())
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> acp::Result<acp::ReadTextFileResponse> {
        let path = &args.path;
        if !path.starts_with(&self.workspace_dir) {
            return Err(acp::Error::invalid_params());
        }
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|_| acp::Error::invalid_params())?;
        Ok(acp::ReadTextFileResponse::new(content))
    }

    async fn session_notification(
        &self,
        args: acp::SessionNotification,
    ) -> acp::Result<(), acp::Error> {
        let mut state = self.state.borrow_mut();
        match args.update {
            acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk { content, .. }) => {
                let text = match content {
                    acp::ContentBlock::Text(t) => t.text,
                    acp::ContentBlock::ResourceLink(l) => l.uri,
                    _ => String::new(),
                };
                tracing::info!(len = text.len(), "acp:agent:message");
                eprint!("{text}");
                state.current_message.push_str(&text);
                state.output.push_str(&text);
            }
            acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk { content, .. }) => {
                let text = match content {
                    acp::ContentBlock::Text(t) => t.text,
                    acp::ContentBlock::ResourceLink(l) => l.uri,
                    _ => String::new(),
                };
                tracing::debug!(len = text.len(), "acp:agent:thought");
                eprint!("{text}");
                state.current_message.push_str(&text);
                state.output.push_str(&text);
            }
            acp::SessionUpdate::ToolCall(call) => {
                tracing::debug!(
                    tool_call_id = ?call.tool_call_id,
                    title = %call.title,
                    kind = ?call.kind,
                    "acp:agent:tool_call"
                );
                // Emit RunEvent::ToolUse so the TUI waterfall can render the ⚡ line
                // and the HeaderBar can increment its `tools N` counter.
                if let (Some(tx), Some(run_id)) = (&self.event_tx, &self.run_id) {
                    let kind_str = format!("{:?}", call.kind);
                    let _ = tx.send(crate::types::RunEvent::tool_use(
                        run_id.clone(),
                        call.tool_call_id.0.to_string(),
                        call.title.clone(),
                        kind_str,
                    ));
                }
            }
            other => {
                tracing::debug!(update = ?other, "acp:agent:update");
            }
        }
        Ok(())
    }

    async fn create_terminal(
        &self,
        _args: acp::CreateTerminalRequest,
    ) -> acp::Result<acp::CreateTerminalResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn terminal_output(
        &self,
        _args: acp::TerminalOutputRequest,
    ) -> acp::Result<acp::TerminalOutputResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn release_terminal(
        &self,
        _args: acp::ReleaseTerminalRequest,
    ) -> acp::Result<acp::ReleaseTerminalResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn wait_for_terminal_exit(
        &self,
        _args: acp::WaitForTerminalExitRequest,
    ) -> acp::Result<acp::WaitForTerminalExitResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn kill_terminal(
        &self,
        _args: acp::KillTerminalRequest,
    ) -> acp::Result<acp::KillTerminalResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn ext_method(&self, _args: acp::ExtRequest) -> acp::Result<acp::ExtResponse> {
        Err(acp::Error::method_not_found())
    }
    async fn ext_notification(&self, _args: acp::ExtNotification) -> acp::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct AcpSessionOutput {
    session_id: String,
    output: String,
    dialogue_lines: Vec<String>,
}

pub struct AgentRunner {
    config: AgentConfig,
}

impl AgentRunner {
    pub fn new(config: AgentConfig) -> Self {
        Self { config }
    }

    fn apply_backend_args(&self, cmd: &mut std::process::Command) {
        match &self.config.backend {
            AgentBackend::OpencodeAcp => {
                cmd.arg("acp")
                    .arg("--pure")
                    .arg("--print-logs")
                    .arg("--log-level")
                    .arg("INFO");
            }
            AgentBackend::ClaudeCli => {
                cmd.arg("--dangerously-skip-permissions");
            }
            AgentBackend::CodexAcp => {
                cmd.arg("acp");
            }
        }
    }

    fn apply_backend_env(&self, cmd: &mut std::process::Command) {
        match &self.config.backend {
            AgentBackend::OpencodeAcp => {
                if let Ok(v) = std::env::var("OPENCODE_MODEL") {
                    cmd.env("OPENCODE_MODEL", v);
                }
                if let Ok(v) = std::env::var("OPENAI_API_KEY") {
                    cmd.env("OPENAI_API_KEY", v);
                }
            }
            AgentBackend::ClaudeCli => {
                if let Ok(v) = std::env::var("ANTHROPIC_API_KEY") {
                    cmd.env("ANTHROPIC_API_KEY", v);
                }
                cmd.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_FEATURES", "1");
            }
            AgentBackend::CodexAcp => {
                if let Ok(v) = std::env::var("OPENAI_API_KEY") {
                    cmd.env("OPENAI_API_KEY", v);
                }
            }
        }
    }

    pub async fn run(
        &self,
        prompt: &str,
        context_files: &[PathBuf],
    ) -> Result<AgentResult, WorkflowError> {
        self.run_with_session(prompt, context_files, None).await
    }

    pub async fn run_with_session(
        &self,
        prompt: &str,
        context_files: &[PathBuf],
        existing_session_id: Option<&str>,
    ) -> Result<AgentResult, WorkflowError> {
        let start = Instant::now();

        if matches!(self.config.backend, AgentBackend::ClaudeCli) {
            return self.run_claude_direct(prompt, context_files).await;
        }

        let full_prompt = if context_files.is_empty() {
            prompt.to_string()
        } else {
            let mut combined = String::new();
            for path in context_files {
                let content = tokio::fs::read_to_string(path).await.map_err(|e| {
                    WorkflowError::AgentFailed(format!(
                        "failed to read context file {}: {e}",
                        path.display()
                    ))
                })?;
                combined.push_str(&format!("\n--- {} ---\n{}\n", path.display(), content));
            }
            format!("{}\n\n{}", combined, prompt)
        };

        let mut cmd = std::process::Command::new(&self.config.agent_binary);
        self.apply_backend_args(&mut cmd);
        for arg in &self.config.agent_args {
            cmd.arg(arg);
        }
        if let Some(ref dir) = self.config.working_dir {
            cmd.current_dir(dir);
        }
        self.apply_backend_env(&mut cmd);
        if let Some(env) = &self.config.env {
            for (key, value) in env {
                cmd.env(key, value);
            }
        }
        cmd.env(
            "DARQ_TRACE_ID",
            self.config
                .trace_id
                .unwrap_or_else(uuid::Uuid::new_v4)
                .to_string(),
        );
        tracing::debug!(
            "[agent] spawning: {} {:?}",
            self.config.agent_binary,
            self.config.agent_args
        );
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| WorkflowError::AgentFailed(format!("failed to spawn agent: {e}")))?;

        tracing::info!(pid = ?child.id(), binary = %self.config.agent_binary, "acp:spawned");

        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stdin handle".into()))?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stdout handle".into()))?;
        let child_stderr = child
            .stderr
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stderr handle".into()))?;

        let log_file = self.config.log_file.clone();
        let trace_id = self.config.trace_id;
        let cwd = self
            .config
            .working_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("."));
        let timeout_secs = self.config.timeout_secs;
        let load_session_id = existing_session_id.map(|s| s.to_string());
        let heartbeat_event_tx = self.config.event_tx.clone();
        let heartbeat_run_id = self.config.run_id.clone().unwrap_or_default();
        // Captured for the inner LocalSet — cloned because the move closure consumes them
        // and the outer scope needs to still own its copies for the heartbeat block.
        let client_run_id = self.config.run_id.clone();
        let client_event_tx = self.config.event_tx.clone();

        let stderr_handle = std::thread::spawn(move || capture_stderr_sync(child_stderr, log_file));

        let session_result = tokio::task::spawn_blocking(move || {

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| WorkflowError::AgentFailed(format!("failed to build single-threaded runtime: {e}")))?;

            let local = tokio::task::LocalSet::new();

            local.block_on(&rt, async {
                let session_state = Rc::new(RefCell::new(SessionState::default()));
                let client = DarqAcpClient::new(
                    cwd.clone(),
                    session_state.clone(),
                    client_run_id,
                    client_event_tx,
                );

                let tokio_stdin = tokio::process::ChildStdin::from_std(child_stdin)
                    .map_err(|e| WorkflowError::AgentFailed(format!("failed to convert stdin: {e}")))?;
                let tokio_stdout = tokio::process::ChildStdout::from_std(child_stdout)
                    .map_err(|e| WorkflowError::AgentFailed(format!("failed to convert stdout: {e}")))?;

                let outgoing = tokio_stdin.compat_write();
                let incoming = tokio_stdout.compat();
                tracing::debug!(trace_id = ?trace_id, "[acp] creating connection");

                let (connection, io_task) =
                    acp::ClientSideConnection::new(client, outgoing, incoming, move |fut| {
                        tracing::debug!(trace_id = ?trace_id, "[acp] spawning IO task");
                        tokio::task::spawn_local(fut);
                    });
                tracing::debug!(trace_id = ?trace_id, "[acp] spawning main IO task");
                tokio::task::spawn_local(io_task);
                tracing::debug!(trace_id = ?trace_id, "[acp] sending initialize");

                connection
                    .initialize(acp::InitializeRequest::new(acp::ProtocolVersion::V1)
                        .client_info(acp::Implementation::new("darq", env!("CARGO_PKG_VERSION"))))
                    .await
                    .map_err(|e| WorkflowError::AgentFailed(format!("ACP initialize failed: {e}")))?;
                tracing::debug!(trace_id = ?trace_id, "[acp] initialized");

                let session_id = if let Some(existing_id) = load_session_id {
                    tracing::info!(session_id = %existing_id, "acp:session:loading");
                    let load_response = connection
                        .load_session(acp::LoadSessionRequest::new(existing_id.clone(), cwd.clone()))
                        .await
                        .map_err(|e| WorkflowError::AgentFailed(format!("ACP session/load failed: {e}")))?;
                    let _ = load_response;
                    existing_id
                } else {
                    let session_response = connection
                        .new_session(acp::NewSessionRequest::new(cwd))
                        .await
                        .map_err(|e| WorkflowError::AgentFailed(format!("ACP session/new failed: {e}")))?;
                    tracing::info!(session_id = %session_response.session_id, "acp:session:created");
                    tracing::debug!(trace_id = ?trace_id, "[acp] session created: {}", session_response.session_id);
                    session_response.session_id.to_string()
                };

                let mut stream = connection.subscribe();
                let prompt_len = full_prompt.len();
                let prompt_request = acp::PromptRequest::new(session_id.clone(), vec![full_prompt.into()]);
                tracing::debug!(trace_id = ?trace_id, "[acp] sending prompt ({prompt_len} chars) to session {}", session_id);
                let prompt_future = connection.prompt(prompt_request);
                tokio::pin!(prompt_future);

                let prompt_start = Instant::now();
                let timeout = Duration::from_secs(timeout_secs);
                let mut last_heartbeat = Instant::now();

                loop {
                    let elapsed = prompt_start.elapsed();
                    if elapsed > timeout {
                        tracing::warn!(session_id = %session_id, elapsed_secs = elapsed.as_secs(), "acp:prompt:timeout");
                        let _ = connection.cancel(acp::CancelNotification::new(session_id.clone())).await;
                        return Err(WorkflowError::AgentFailed("prompt timed out".into()));
                    }

                    if last_heartbeat.elapsed() > Duration::from_secs(10) {
                        let output_chars = session_state.borrow().output.len();
                        tracing::info!(
                            session_id = %session_id,
                            elapsed_secs = elapsed.as_secs(),
                            output_chars = output_chars,
                            "acp:prompt:waiting"
                        );
                        // Emit heartbeat event through the channel bridge
                        if let Some(ref tx) = heartbeat_event_tx {
                            let _ = tx.send(crate::types::RunEvent::agent_heartbeat(
                                heartbeat_run_id.clone(),
                                session_id.to_string(),
                                elapsed.as_secs(),
                                output_chars,
                            ));
                        }
                        last_heartbeat = Instant::now();
                    }

                    tokio::select! {
                        result = &mut prompt_future => {
                            match result {
                                Ok(response) => {
                                    tracing::info!(session_id = %session_id, stop_reason = ?response.stop_reason, elapsed_secs = prompt_start.elapsed().as_secs(), "acp:prompt:done");
                                    break;
                                }
                                Err(e) => return Err(WorkflowError::AgentFailed(format!("ACP prompt error: {e}"))),
                            }
                        }
                        msg = stream.recv() => { if let Err(e) = msg { tracing::debug!(error = %e, "acp:stream:error"); } }
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }

                let state = session_state.borrow();
                let mut dialogue = state.dialogue_lines.clone();
                if !state.current_message.is_empty() {
                    dialogue.push(state.current_message.clone());
                }
                Ok(AcpSessionOutput {
                    session_id: session_id.to_string(),
                    output: state.output.clone(),
                    dialogue_lines: dialogue,
                })
            })
        })
        .await
        .map_err(|e| WorkflowError::AgentFailed(format!("ACP thread join failed: {e}")))?;

        let duration = start.elapsed();
        // Ensure the child process is killed if still running (e.g., after timeout)
        let _ = child.kill();
        let _ = child.wait();
        let stderr = stderr_handle.join().unwrap_or_default();

        match session_result {
            Ok(sess) if sess.output.is_empty() => Err(WorkflowError::AgentFailed(format!(
                "ACP session returned empty output after {:.1}s",
                duration.as_secs_f64()
            ))),
            Ok(sess) => {
                tracing::info!(
                    session_id = %sess.session_id,
                    output_chars = sess.output.len(),
                    stderr_chars = stderr.len(),
                    duration_ms = duration.as_millis() as u64,
                    "acp:run:success"
                );
                Ok(AgentResult {
                    success: true,
                    output: sess.output,
                    stderr,
                    duration,
                    dialogue_lines: sess.dialogue_lines,
                    session_id: Some(sess.session_id),
                    stop_reason: Some("end_turn".into()),
                })
            }
            Err(e) => Err(WorkflowError::AgentFailed(format!(
                "ACP session error after {:.1}s: {e}",
                duration.as_secs_f64()
            ))),
        }
    }

    async fn run_claude_direct(
        &self,
        prompt: &str,
        context_files: &[PathBuf],
    ) -> Result<AgentResult, WorkflowError> {
        let start = Instant::now();

        let full_prompt = if context_files.is_empty() {
            prompt.to_string()
        } else {
            let mut combined = String::new();
            for path in context_files {
                let content = tokio::fs::read_to_string(path).await.map_err(|e| {
                    WorkflowError::AgentFailed(format!(
                        "failed to read context file {}: {e}",
                        path.display()
                    ))
                })?;
                combined.push_str(&format!("\n--- {} ---\n{}\n", path.display(), content));
            }
            format!("{}\n\n{}", combined, prompt)
        };

        let mut cmd = tokio::process::Command::new(&self.config.agent_binary);
        cmd.arg("--dangerously-skip-permissions");
        if let Some(ref dir) = self.config.working_dir {
            cmd.current_dir(dir);
        }
        if let Ok(v) = std::env::var("ANTHROPIC_API_KEY") {
            cmd.env("ANTHROPIC_API_KEY", v);
        }
        cmd.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_FEATURES", "1");
        if let Some(env) = &self.config.env {
            for (key, value) in env {
                cmd.env(key, value);
            }
        }
        cmd.env(
            "DARQ_TRACE_ID",
            self.config
                .trace_id
                .unwrap_or_else(uuid::Uuid::new_v4)
                .to_string(),
        );
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| WorkflowError::AgentFailed(format!("failed to spawn claude: {e}")))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stdin handle".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stdout handle".into()))?;
        let stderr_handle = child
            .stderr
            .take()
            .ok_or_else(|| WorkflowError::AgentFailed("no stderr handle".into()))?;

        let prompt_bytes = full_prompt.into_bytes();
        let stdin_task = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(&prompt_bytes).await.ok();
            stdin.shutdown().await.ok();
        });

        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut reader = tokio::io::BufReader::new(stdout);
            reader.read_to_end(&mut buf).await.ok();
            String::from_utf8_lossy(&buf).to_string()
        });

        let log_file = self.config.log_file.clone();
        let stderr_task = tokio::spawn(async move {
            let mut full_stderr = String::new();
            let mut reader = BufReader::new(stderr_handle);
            let mut log_writer = if let Some(ref path) = log_file {
                tokio::fs::File::create(path).await.ok()
            } else {
                None
            };
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        if let Some(ref mut writer) = log_writer {
                            tokio::io::AsyncWriteExt::write_all(writer, line.as_bytes())
                                .await
                                .ok();
                            tokio::io::AsyncWriteExt::flush(writer).await.ok();
                        }
                        full_stderr.push_str(&line);
                    }
                    Err(_) => break,
                }
            }
            full_stderr
        });

        stdin_task.await.ok();
        let exit_status =
            tokio::time::timeout(Duration::from_secs(self.config.timeout_secs), child.wait()).await;
        let output = stdout_task.await.unwrap_or_default();
        let stderr = stderr_task.await.unwrap_or_default();
        let duration = start.elapsed();

        Ok(AgentResult {
            success: matches!(exit_status, Ok(Ok(status)) if status.success()),
            output,
            stderr,
            duration,
            dialogue_lines: Vec::new(),
            session_id: None,
            stop_reason: Some("end_turn".into()),
        })
    }

    pub async fn run_simple(&self, prompt: &str) -> Result<AgentResult, WorkflowError> {
        self.run(prompt, &[]).await
    }
}

fn capture_stderr_sync(stderr: std::process::ChildStderr, log_file: Option<PathBuf>) -> String {
    use std::io::{BufRead, Write};
    let mut full_stderr = String::new();
    let reader = std::io::BufReader::new(stderr);
    let mut log_writer = log_file.and_then(|path| std::fs::File::create(path).ok());
    for line in reader.lines() {
        match line {
            Ok(line) => {
                tracing::debug!("[agent stderr] {line}");
                if let Some(ref mut writer) = log_writer {
                    writeln!(writer, "{line}").ok();
                    writer.flush().ok();
                }
                full_stderr.push_str(&line);
                full_stderr.push('\n');
            }
            Err(_) => break,
        }
    }
    full_stderr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AgentSettings;

    #[test]
    fn test_agent_config_defaults() {
        let config = AgentConfig::default();
        assert_eq!(config.agent_binary, "opencode");
        assert_eq!(config.timeout_secs, 600);
        assert_eq!(config.backend, AgentBackend::OpencodeAcp);
    }

    #[test]
    fn test_agent_config_from_settings() {
        let settings = AgentSettings::default();
        let config = AgentConfig::from_settings(&settings, PathBuf::from("/tmp/workspace"));
        assert_eq!(config.agent_binary, "opencode");
        assert_eq!(config.timeout_secs, 600);
        assert_eq!(config.working_dir, Some(PathBuf::from("/tmp/workspace")));
    }
}
