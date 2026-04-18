use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Top-level configuration loaded from darq.yaml.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub project: ProjectConfig,
    pub pipeline: PipelineConfig,
    pub github: Option<GitHubConfig>,
    pub database: DatabaseConfig,
    pub ruvector: Option<RuvectorConfig>,
    #[serde(default)]
    pub sona: Option<SonaConfig>,
    #[serde(default)]
    pub agent: Option<AgentSettings>,
    #[serde(default)]
    pub learning: Option<LearningConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    pub repo: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PipelineConfig {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_build_command")]
    pub build_command: String,
    #[serde(default = "default_test_command")]
    pub test_command: String,
    #[serde(default = "default_lint_command")]
    pub lint_command: String,
    #[serde(default = "default_base_branch")]
    pub base_branch: String,
    #[serde(default)]
    pub worktree_base: Option<PathBuf>,
    #[serde(default)]
    pub workflow_agent_args: std::collections::HashMap<String, Vec<String>>,
    /// Skip pre-commit hooks (--no-verify) on automated commits.
    #[serde(default)]
    pub commit_no_verify: bool,
    /// Files to unstage before committing (e.g., agent.log).
    #[serde(default = "default_git_exclude")]
    pub git_exclude: Vec<String>,
    /// Command to run before tests if dependencies need installing (e.g., "pnpm install").
    #[serde(default)]
    pub setup_command: Option<String>,
    /// Workflow steps that pause for approval. Values: "plan_issue", "implement_issue", "merge_pr".
    /// Empty = no approval gates. Default: ["plan_issue"].
    #[serde(default = "default_approval_gates")]
    pub approval_gates: Vec<String>,
    /// Timeout in seconds for approval polling. 0 = no timeout. Default: 1800 (30 min).
    #[serde(default = "default_approval_timeout_secs")]
    pub approval_timeout_secs: u64,
}

fn default_approval_timeout_secs() -> u64 {
    1800 // 30 minutes
}

fn default_git_exclude() -> Vec<String> {
    vec!["agent.log".into()]
}

fn default_approval_gates() -> Vec<String> {
    vec!["plan_issue".into()]
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubConfig {
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    #[serde(default = "default_db_path")]
    pub path: PathBuf,
}

// ── Agent Backend ──

/// Supported agent backends for ACP-compatible agent spawning.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentBackend {
    /// `opencode acp --pure` — JSON-RPC 2.0 over stdio (default)
    #[default]
    OpencodeAcp,
    /// `claude --dangerously-skip-permissions -p` — direct prompt mode
    ClaudeCli,
    /// `codex acp` — OpenAI Codex CLI (future)
    CodexAcp,
}

impl std::fmt::Display for AgentBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpencodeAcp => write!(f, "opencode_acp"),
            Self::ClaudeCli => write!(f, "claude_cli"),
            Self::CodexAcp => write!(f, "codex_acp"),
        }
    }
}

// ── Agent Config ──

/// Agent configuration for ACP agent binary.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AgentSettings {
    /// Agent backend to use. Default: opencode_acp
    #[serde(default)]
    pub backend: AgentBackend,
    /// Path to the ACP agent binary. Default: "opencode"
    #[serde(default = "default_agent_binary")]
    pub binary: String,
    /// Arguments to pass to the agent (e.g., ["--model", "opencode/minimax2.5-free"])
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Environment variables to set for the agent process
    #[serde(default)]
    pub env: Option<std::collections::HashMap<String, String>>,
    /// Maximum seconds the agent can run before being cancelled. Default: 600 (10 min)
    #[serde(default = "default_agent_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_agent_binary() -> String {
    "opencode".into()
}

fn default_agent_timeout_secs() -> u64 {
    600
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            backend: AgentBackend::default(),
            binary: "opencode".into(),
            args: None,
            env: None,
            timeout_secs: 600,
        }
    }
}

// ── Ruvector Config ──

/// Ruvector vector store configuration.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RuvectorConfig {
    #[serde(default = "default_ruvector_dimensions")]
    pub dimensions: usize,
    #[serde(default = "default_ruvector_similarity_threshold")]
    pub similarity_threshold: f32,
    #[serde(default = "default_ruvector_success_threshold")]
    pub success_threshold: f32,
    #[serde(default = "default_ruvector_top_k")]
    pub top_k: usize,
    #[serde(default)]
    pub storage_path: Option<String>,
    #[serde(default)]
    pub use_onnx: bool,
}

fn default_ruvector_dimensions() -> usize {
    384
}
fn default_ruvector_similarity_threshold() -> f32 {
    0.7
}
fn default_ruvector_success_threshold() -> f32 {
    0.5
}
fn default_ruvector_top_k() -> usize {
    50
}

impl Default for RuvectorConfig {
    fn default() -> Self {
        Self {
            dimensions: default_ruvector_dimensions(),
            similarity_threshold: default_ruvector_similarity_threshold(),
            success_threshold: default_ruvector_success_threshold(),
            top_k: default_ruvector_top_k(),
            storage_path: Some(".darq/ruvector".into()),
            use_onnx: false,
        }
    }
}

fn default_max_retries() -> u32 {
    3
}
fn default_build_command() -> String {
    String::new()
}
fn default_test_command() -> String {
    String::new()
}
fn default_lint_command() -> String {
    String::new()
}
fn default_base_branch() -> String {
    "main".into()
}
fn default_db_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".darq")
        .join("runs.db")
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            build_command: default_build_command(),
            test_command: default_test_command(),
            lint_command: default_lint_command(),
            base_branch: default_base_branch(),
            worktree_base: None,
            workflow_agent_args: std::collections::HashMap::new(),
            commit_no_verify: false,
            git_exclude: default_git_exclude(),
            setup_command: None,
            approval_gates: default_approval_gates(),
            approval_timeout_secs: default_approval_timeout_secs(),
        }
    }
}

/// Known deprecated config keys that no longer have runtime effect.
const DEPRECATED_KEYS: &[&str] = &["max_resume"];

/// Warn if deprecated keys are found in raw YAML content.
fn warn_deprecated_keys(raw_yaml: &str) {
    for key in DEPRECATED_KEYS {
        if raw_yaml.contains(key) {
            tracing::warn!(
                "config: '{}' is deprecated and has no effect — remove it from your config",
                key
            );
        }
    }
}

/// Load configuration from darq.yaml at the given path.
pub fn load(path: &Path) -> Result<Config, crate::error::ConfigError> {
    let content =
        std::fs::read_to_string(path).map_err(|e| crate::error::ConfigError::ReadFailed {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;
    warn_deprecated_keys(&content);
    let config: Config =
        serde_yml::from_str(&content).map_err(|e| crate::error::ConfigError::ParseFailed {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;
    Ok(config)
}

pub fn load_or_default() -> Config {
    let new_path = Path::new(".darq").join("config.yaml");
    let legacy_path = Path::new("darq.yaml");

    let mut config = if new_path.exists() {
        load(&new_path).unwrap_or_else(|e| {
            tracing::error!(path = %new_path.display(), error = %e, "failed to parse config, falling back to defaults — check your YAML syntax");
            Config::default()
        })
    } else if legacy_path.exists() {
        tracing::warn!(
            "config at root (deprecated): darq.yaml\nPlease migrate to .darq/config.yaml. Run `darq init --migrate` to migrate."
        );
        load(legacy_path).unwrap_or_else(|e| {
            tracing::error!(path = %legacy_path.display(), error = %e, "failed to parse config, falling back to defaults — check your YAML syntax");
            Config::default()
        })
    } else {
        Config::default()
    };

    if let Some(home) = dirs::home_dir() {
        let legacy_learning = home.join(".darq").join("ruvector");
        if legacy_learning.exists() {
            tracing::warn!(legacy_path = %legacy_learning.display(), "Legacy learning store found at {}. Project-level learning is now at .darq/ruvector. Run `darq init --migrate` to migrate, or delete legacy to suppress.", legacy_learning.display());
        }
    }

    config.validate();
    config
}

impl Default for Config {
    fn default() -> Self {
        Self {
            project: ProjectConfig {
                name: "unnamed".into(),
                repo: None,
                description: None,
            },
            pipeline: PipelineConfig::default(),
            github: None,
            database: DatabaseConfig {
                path: default_db_path(),
            },
            ruvector: None,
            sona: None,
            agent: None,
            learning: None,
        }
    }
}

impl Config {
    /// Validate configuration values, logging warnings for out-of-range fields.
    /// Called automatically after loading config.
    pub fn validate(&mut self) {
        // Pipeline validation
        if self.pipeline.approval_timeout_secs > 0 && self.pipeline.approval_timeout_secs < 30 {
            tracing::warn!(
                value = self.pipeline.approval_timeout_secs,
                "config: approval_timeout_secs too low, clamping to 30"
            );
            self.pipeline.approval_timeout_secs = 30;
        }
    }
}

impl SatConfig {
    /// Validate SAT config values, logging warnings for invalid fields.
    pub fn validate(&mut self) {
        if self.threshold < 0.0 || self.threshold > 100.0 {
            tracing::warn!(
                value = self.threshold,
                "sat config: threshold out of range [0, 100], resetting to 70.0"
            );
            self.threshold = 70.0;
        }
        if self.diff_max_chars == 0 {
            tracing::warn!("sat config: diff_max_chars is 0, resetting to 20000");
            self.diff_max_chars = 20000;
        }
        if let Some(ref judges) = self.judges
            && judges.judge_count == 0
        {
            tracing::warn!("sat config: judge_count is 0, multi-judge will be ineffective");
        }
        for persona in &self.personas {
            if persona.weight <= 0.0 {
                tracing::warn!(
                    persona = %persona.name,
                    weight = persona.weight,
                    "sat config: persona weight must be positive"
                );
            }
        }
        // execution_weight + persona_weight should sum to ~1.0 for correct ensemble scoring
        let weight_sum = self.execution_weight + self.persona_weight;
        if (weight_sum - 1.0).abs() > 0.01 {
            tracing::warn!(
                execution_weight = self.execution_weight,
                persona_weight = self.persona_weight,
                sum = weight_sum,
                "sat config: execution_weight + persona_weight should sum to 1.0"
            );
        }
    }
}

// ── Learning Config ──

/// Learning loop configuration for SONA trajectory injection.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LearningConfig {
    /// Whether to inject SONA trajectory patterns into planning prompts.
    /// Default: false (disabled for A/B experiment baseline).
    #[serde(default)]
    pub inject_patterns: bool,
}

// ── SONA Config ──

/// SONA (Self-Optimizing Neural Architecture) configuration.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SonaConfig {
    #[serde(default = "default_sona_hidden_dim")]
    pub hidden_dim: usize,
    #[serde(default = "default_sona_embedding_dim")]
    pub embedding_dim: usize,
    #[serde(default = "default_sona_micro_lora_rank")]
    pub micro_lora_rank: usize,
    #[serde(default = "default_sona_base_lora_rank")]
    pub base_lora_rank: usize,
    #[serde(default = "default_sona_micro_lora_lr")]
    pub micro_lora_lr: f32,
    #[serde(default = "default_sona_base_lora_lr")]
    pub base_lora_lr: f32,
    #[serde(default = "default_sona_ewc_lambda")]
    pub ewc_lambda: f32,
    #[serde(default = "default_sona_pattern_clusters")]
    pub pattern_clusters: usize,
    #[serde(default = "default_sona_trajectory_capacity")]
    pub trajectory_capacity: usize,
    #[serde(default = "default_sona_background_interval_ms")]
    pub background_interval_ms: u64,
    #[serde(default = "default_sona_quality_threshold")]
    pub quality_threshold: f32,
    #[serde(default = "default_sona_enable_simd")]
    pub enable_simd: bool,
}

fn default_sona_hidden_dim() -> usize {
    256
}
fn default_sona_embedding_dim() -> usize {
    256
}
fn default_sona_micro_lora_rank() -> usize {
    2
}
fn default_sona_base_lora_rank() -> usize {
    8
}
fn default_sona_micro_lora_lr() -> f32 {
    0.002
}
fn default_sona_base_lora_lr() -> f32 {
    0.0001
}
fn default_sona_ewc_lambda() -> f32 {
    2000.0
}
fn default_sona_pattern_clusters() -> usize {
    100
}
fn default_sona_trajectory_capacity() -> usize {
    10000
}
fn default_sona_background_interval_ms() -> u64 {
    3600000
}
fn default_sona_quality_threshold() -> f32 {
    0.3
}
fn default_sona_enable_simd() -> bool {
    true
}

impl Default for SonaConfig {
    fn default() -> Self {
        Self {
            hidden_dim: default_sona_hidden_dim(),
            embedding_dim: default_sona_embedding_dim(),
            micro_lora_rank: default_sona_micro_lora_rank(),
            base_lora_rank: default_sona_base_lora_rank(),
            micro_lora_lr: default_sona_micro_lora_lr(),
            base_lora_lr: default_sona_base_lora_lr(),
            ewc_lambda: default_sona_ewc_lambda(),
            pattern_clusters: default_sona_pattern_clusters(),
            trajectory_capacity: default_sona_trajectory_capacity(),
            background_interval_ms: default_sona_background_interval_ms(),
            quality_threshold: default_sona_quality_threshold(),
            enable_simd: default_sona_enable_simd(),
        }
    }
}

// ── SAT Config ──

/// A persona for SAT satisfaction scoring.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SatPersona {
    pub name: String,
    pub description: String,
    pub satisfaction_criteria: Vec<String>,
    pub behaviors: Vec<String>,
    #[serde(default = "default_frustration_threshold")]
    pub frustration_threshold: String,
    #[serde(default = "default_technical_level")]
    pub technical_level: String,
    #[serde(default = "default_persona_weight")]
    pub weight: f64,
}

fn default_frustration_threshold() -> String {
    "medium".into()
}

fn default_technical_level() -> String {
    "none".into()
}

/// Multi-judge consensus configuration for SAT scoring.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MultiJudgeConfig {
    #[serde(default = "default_multi_judge_enabled")]
    pub enabled: bool,
    #[serde(default = "default_judge_count")]
    pub judge_count: usize,
    #[serde(default = "default_consensus_threshold")]
    pub consensus_threshold: f64,
    #[serde(default = "default_fallback_on_failure")]
    pub fallback_on_failure: bool,
}

/// SAT configuration loaded from .darq/sat.yaml.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SatConfig {
    #[serde(default = "default_sat_personas")]
    pub personas: Vec<SatPersona>,
    #[serde(default = "default_sat_threshold")]
    pub threshold: f64,
    #[serde(default = "default_sat_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_sat_auto_create_issues")]
    pub auto_create_issues: bool,
    #[serde(default = "default_sat_labels")]
    pub labels: Vec<String>,
    // Ensemble scoring fields
    /// Blending weight for test execution scores in the ensemble formula:
    /// `final_score = execution_weight * exec_score + persona_weight * avg_persona_score`.
    #[serde(default = "default_execution_weight")]
    pub execution_weight: f64,
    /// Blending weight for persona scores in the ensemble formula.
    /// This is distinct from `SatPersona.weight`, which is the relative importance
    /// weight when averaging across individual personas.
    #[serde(default = "default_persona_weight")]
    pub persona_weight: f64,
    #[serde(default = "default_sat_runs")]
    pub runs: usize,
    #[serde(default = "default_variance_threshold")]
    pub variance_threshold: f64,
    #[serde(default = "default_persona_set_name")]
    pub persona_set: String,
    #[serde(default)]
    pub persona_sets: std::collections::BTreeMap<String, Vec<SatPersona>>,
    #[serde(default = "default_diff_max_chars")]
    pub diff_max_chars: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judges: Option<MultiJudgeConfig>,
}

fn default_sat_threshold() -> f64 {
    70.0
}

fn default_sat_timeout() -> u64 {
    300
}

fn default_sat_auto_create_issues() -> bool {
    true
}

fn default_sat_labels() -> Vec<String> {
    vec!["sat-failure".into()]
}

fn default_execution_weight() -> f64 {
    0.6
}
fn default_persona_weight() -> f64 {
    0.4
}
fn default_sat_runs() -> usize {
    3
}
fn default_variance_threshold() -> f64 {
    10.0
}
fn default_persona_set_name() -> String {
    "default".into()
}

fn default_diff_max_chars() -> usize {
    20000
}

fn default_multi_judge_enabled() -> bool {
    true
}
fn default_judge_count() -> usize {
    3
}
fn default_consensus_threshold() -> f64 {
    15.0
}
fn default_fallback_on_failure() -> bool {
    true
}

fn default_sat_personas() -> Vec<SatPersona> {
    vec![
        SatPersona {
            name: "Confused Newbie".into(),
            description: "First-time user with no prior knowledge of the tool".into(),
            satisfaction_criteria: vec![
                "Error messages are clear and actionable".into(),
                "Navigation is obvious without reading docs".into(),
                "Default behavior is sensible for common use cases".into(),
            ],
            behaviors: vec![
                "Tries common workflows first".into(),
                "Reads error messages carefully".into(),
                "Gets frustrated by cryptic errors".into(),
            ],
            frustration_threshold: "low".into(),
            technical_level: "none".into(),
            weight: 1.0,
        },
        SatPersona {
            name: "Power User".into(),
            description: "Experienced developer who values efficiency and keyboard shortcuts"
                .into(),
            satisfaction_criteria: vec![
                "Keyboard shortcuts available for all actions".into(),
                "Output is concise and machine-parseable".into(),
                "Advanced options are discoverable via --help".into(),
            ],
            behaviors: vec![
                "Uses CLI flags instead of interactive prompts".into(),
                "Scripting and piping output".into(),
                "Expects fast execution".into(),
            ],
            frustration_threshold: "high".into(),
            technical_level: "advanced".into(),
            weight: 1.0,
        },
        SatPersona {
            name: "Accessibility User".into(),
            description: "User relying on screen readers and high contrast".into(),
            satisfaction_criteria: vec![
                "Screen reader can parse all output".into(),
                "No information conveyed by color alone".into(),
                "Text contrast meets WCAG AA standards".into(),
            ],
            behaviors: vec![
                "Uses screen reader for terminal output".into(),
                "Relies on text descriptions over visual indicators".into(),
                "Needs keyboard-only navigation".into(),
            ],
            frustration_threshold: "low".into(),
            technical_level: "intermediate".into(),
            weight: 1.0,
        },
    ]
}

impl Default for SatConfig {
    fn default() -> Self {
        Self {
            personas: default_sat_personas(),
            threshold: default_sat_threshold(),
            timeout_secs: default_sat_timeout(),
            auto_create_issues: default_sat_auto_create_issues(),
            labels: default_sat_labels(),
            execution_weight: default_execution_weight(),
            persona_weight: default_persona_weight(),
            runs: default_sat_runs(),
            variance_threshold: default_variance_threshold(),
            persona_set: default_persona_set_name(),
            persona_sets: std::collections::BTreeMap::new(),
            diff_max_chars: default_diff_max_chars(),
            judges: None,
        }
    }
}

/// Load SAT config from .darq/sat.yaml. Falls back to defaults if file missing.
/// Tries workspace_dir first (for isolated workspaces), then current directory (project dir).
/// Load SAT config from the target workspace's `.darq/sat.yaml`.
/// Returns an error if the file is missing — no fallbacks.
pub fn load_sat_config(workspace_dir: &std::path::Path) -> Result<SatConfig, String> {
    let path = workspace_dir.join(".darq").join("sat.yaml");
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("SAT config not found at {}: {}", path.display(), e))?;
    let mut config = serde_yml::from_str::<SatConfig>(&content)
        .map_err(|e| format!("Failed to parse {}: {}", path.display(), e))?;

    if let Some(selected) = config.persona_sets.get(&config.persona_set) {
        config.personas = selected.clone();
    }
    config.validate();
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_sat_config_has_three_personas() {
        let config = SatConfig::default();
        assert_eq!(config.personas.len(), 3);
        assert_eq!(config.personas[0].name, "Confused Newbie");
        assert_eq!(config.personas[1].name, "Power User");
        assert_eq!(config.personas[2].name, "Accessibility User");
    }

    #[test]
    fn test_default_sat_config_threshold_is_70() {
        let config = SatConfig::default();
        assert!((config.threshold - 70.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_load_sat_config_missing_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let result = load_sat_config(dir.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_load_sat_config_parses_valid_file() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let darq_dir = tmp_dir.path().join(".darq");
        std::fs::create_dir_all(&darq_dir).unwrap();
        let yaml = r#"
threshold: 70.0
runs: 3
persona_set: library
persona_sets:
  library:
    - name: "Junior Dev"
      description: "test"
      weight: 0.5
      satisfaction_criteria:
        - "test criterion"
      behaviors:
        - "test behavior"
      frustration_threshold: "low"
      technical_level: "junior"
"#;
        std::fs::write(darq_dir.join("sat.yaml"), yaml).unwrap();

        let config = load_sat_config(tmp_dir.path()).unwrap();
        assert!((config.threshold - 70.0).abs() < f64::EPSILON);
        assert_eq!(config.personas.len(), 1);
        assert_eq!(config.personas[0].name, "Junior Dev");
    }

    #[test]
    fn test_load_sat_config_errors_when_persona_set_missing() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let darq_dir = tmp_dir.path().join(".darq");
        std::fs::create_dir_all(&darq_dir).unwrap();
        let yaml = r#"
threshold: 70.0
runs: 3
persona_set: nonexistent
persona_sets:
  library:
    - name: "Junior Dev"
      description: "test"
      weight: 0.5
      satisfaction_criteria:
        - "test criterion"
      behaviors:
        - "test behavior"
      frustration_threshold: "low"
      technical_level: "junior"
"#;
        std::fs::write(darq_dir.join("sat.yaml"), yaml).unwrap();

        let config = load_sat_config(tmp_dir.path()).unwrap();
        // persona_set "nonexistent" not found in persona_sets → keeps serde default personas
        assert_eq!(config.personas.len(), 3);
    }

    #[test]
    fn test_sat_config_serializes_to_yaml() {
        let config = SatConfig::default();
        let yaml = serde_yml::to_string(&config).unwrap();
        assert!(yaml.contains("Confused Newbie"));
        assert!(yaml.contains("threshold"));
        assert!(yaml.contains("70"));
    }

    // ── RuvectorConfig Tests ──

    #[test]
    fn test_ruvector_config_defaults() {
        let config = RuvectorConfig::default();
        assert_eq!(config.dimensions, 384);
        assert!((config.similarity_threshold - 0.7).abs() < f32::EPSILON);
        assert!((config.success_threshold - 0.5).abs() < f32::EPSILON);
        assert_eq!(config.top_k, 50);
        assert!(config.storage_path.is_some());
        assert!(
            config
                .storage_path
                .as_ref()
                .unwrap()
                .contains(".darq/ruvector")
        );
        assert!(!config.use_onnx);
    }

    #[test]
    fn test_ruvector_config_use_onnx_defaults_false() {
        let config = RuvectorConfig::default();
        assert!(!config.use_onnx);
    }

    #[test]
    fn test_ruvector_config_parses_use_onnx() {
        let yaml = r#"
dimensions: 384
similarity_threshold: 0.5
success_threshold: 0.3
top_k: 50
use_onnx: true
"#;
        let config: RuvectorConfig = serde_yml::from_str(yaml).unwrap();
        assert!(config.use_onnx);
    }

    #[test]
    fn test_config_with_ruvector_section() {
        let yaml = r#"
project:
  name: test
pipeline:
  max_retries: 3
  build_command: cargo build
  test_command: cargo test
  lint_command: cargo clippy
database:
  path: /tmp/test.db
ruvector:
  dimensions: 768
  similarity_threshold: 0.8
  success_threshold: 0.6
  top_k: 100
  storage_path: /tmp/ruvector
"#;
        let config: Config = serde_yml::from_str(yaml).unwrap();
        let ruvector = config.ruvector.expect("ruvector section should be present");
        assert_eq!(ruvector.dimensions, 768);
        assert!((ruvector.similarity_threshold - 0.8).abs() < f32::EPSILON);
        assert!((ruvector.success_threshold - 0.6).abs() < f32::EPSILON);
        assert_eq!(ruvector.top_k, 100);
        assert_eq!(ruvector.storage_path.as_deref(), Some("/tmp/ruvector"));
        assert!(!ruvector.use_onnx);
    }

    #[test]
    fn test_config_without_ruvector_defaults_none() {
        let yaml = r#"
project:
  name: test
pipeline:
  max_retries: 3
  build_command: cargo build
  test_command: cargo test
  lint_command: cargo clippy
database:
  path: /tmp/test.db
"#;
        let config: Config = serde_yml::from_str(yaml).unwrap();
        assert!(config.ruvector.is_none());
    }

    #[test]
    fn test_sat_config_ensemble_defaults() {
        let config = SatConfig::default();
        assert!((config.execution_weight - 0.6).abs() < f64::EPSILON);
        assert!((config.persona_weight - 0.4).abs() < f64::EPSILON);
        assert_eq!(config.runs, 3);
        assert!((config.variance_threshold - 10.0).abs() < f64::EPSILON);
        assert_eq!(config.persona_set, "default");
        assert!(config.persona_sets.is_empty());
    }

    #[test]
    fn test_sat_config_parses_persona_sets() {
        let yaml = r#"
threshold: 70.0
timeout_secs: 300
auto_create_issues: true
execution_weight: 0.5
persona_weight: 0.5
runs: 5
variance_threshold: 15.0
persona_set: "cli_tool"
persona_sets:
  cli_tool:
    - name: "First-Time User"
      description: "test"
      satisfaction_criteria: ["help text is clear"]
      behaviors: []
      frustration_threshold: "low"
      technical_level: "none"
"#;
        let config: SatConfig = serde_yml::from_str(yaml).unwrap();
        assert_eq!(config.runs, 5);
        assert_eq!(config.persona_set, "cli_tool");
        assert!(config.persona_sets.contains_key("cli_tool"));
        assert_eq!(config.persona_sets["cli_tool"].len(), 1);
    }

    #[test]
    fn test_load_sat_config_resolves_persona_set() {
        use std::io::Write;
        let yaml = r#"
threshold: 70.0
timeout_secs: 300
auto_create_issues: true
persona_set: library
persona_sets:
  library:
    - name: "Junior Dev integrating this API"
      description: "test"
      satisfaction_criteria: ["sig is clear", "edge cases handled", "docs exist", "input validated", "naming correct"]
      behaviors: []
      frustration_threshold: "low"
      technical_level: "junior"
    - name: "Senior Dev reviewing for production"
      description: "test"
      satisfaction_criteria: ["error handling", "input validation", "backward compat", "deterministic", "no unsafe"]
      behaviors: []
      frustration_threshold: "high"
      technical_level: "senior"
"#;
        let tmp_dir = std::env::temp_dir().join(format!("darq_test_{}", std::process::id()));
        std::fs::create_dir_all(tmp_dir.join(".darq")).unwrap();
        let mut file = std::fs::File::create(tmp_dir.join(".darq").join("sat.yaml")).unwrap();
        file.write_all(yaml.as_bytes()).unwrap();
        drop(file);

        let config = load_sat_config(&tmp_dir).unwrap();
        assert_eq!(config.personas.len(), 2);
        assert_eq!(config.personas[0].name, "Junior Dev integrating this API");
        assert_eq!(
            config.personas[1].name,
            "Senior Dev reviewing for production"
        );

        std::fs::remove_dir_all(&tmp_dir).ok();
    }

    #[test]
    fn test_load_sat_config_empty_personas_when_persona_set_missing() {
        use std::io::Write;
        let yaml = r#"
threshold: 70.0
timeout_secs: 300
auto_create_issues: true
persona_set: nonexistent
persona_sets:
  library:
    - name: "Junior Dev"
      description: "test"
      satisfaction_criteria: ["a", "b", "c", "d", "e"]
      behaviors: []
      frustration_threshold: "low"
      technical_level: "junior"
"#;
        let tmp_dir =
            std::env::temp_dir().join(format!("darq_test_fallback_{}", std::process::id()));
        std::fs::create_dir_all(tmp_dir.join(".darq")).unwrap();
        let mut file = std::fs::File::create(tmp_dir.join(".darq").join("sat.yaml")).unwrap();
        file.write_all(yaml.as_bytes()).unwrap();
        drop(file);

        let config = load_sat_config(&tmp_dir).unwrap();
        // persona_set "nonexistent" not found → keeps serde default personas
        assert_eq!(config.personas.len(), 3);

        std::fs::remove_dir_all(&tmp_dir).ok();
    }

    #[test]
    fn test_multi_judge_config_defaults() {
        let config = MultiJudgeConfig {
            enabled: default_multi_judge_enabled(),
            judge_count: default_judge_count(),
            consensus_threshold: default_consensus_threshold(),
            fallback_on_failure: default_fallback_on_failure(),
        };
        assert!(config.enabled);
        assert_eq!(config.judge_count, 3);
        assert!((config.consensus_threshold - 15.0).abs() < f64::EPSILON);
        assert!(config.fallback_on_failure);
    }

    #[test]
    fn test_agent_backend_defaults_to_opencode() {
        let backend = AgentBackend::default();
        assert_eq!(backend, AgentBackend::OpencodeAcp);
    }

    #[test]
    fn test_agent_backend_display() {
        assert_eq!(AgentBackend::OpencodeAcp.to_string(), "opencode_acp");
        assert_eq!(AgentBackend::ClaudeCli.to_string(), "claude_cli");
        assert_eq!(AgentBackend::CodexAcp.to_string(), "codex_acp");
    }

    #[test]
    fn test_agent_backend_serialization() {
        let json = serde_json::to_string(&AgentBackend::OpencodeAcp).unwrap();
        assert_eq!(json, "\"opencode_acp\"");
        let deserialized: AgentBackend = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, AgentBackend::OpencodeAcp);
    }

    #[test]
    fn test_agent_settings_defaults_backend() {
        let settings = AgentSettings::default();
        assert_eq!(settings.backend, AgentBackend::OpencodeAcp);
    }

    #[test]
    fn test_agent_settings_parses_backend() {
        let yaml = r#"
backend: claude_cli
binary: claude
timeout_secs: 300
"#;
        let settings: AgentSettings = serde_yml::from_str(yaml).unwrap();
        assert_eq!(settings.backend, AgentBackend::ClaudeCli);
        assert_eq!(settings.binary, "claude");
        assert_eq!(settings.timeout_secs, 300);
    }

    #[test]
    fn test_pipeline_config_base_branch_default() {
        let config = PipelineConfig::default();
        assert_eq!(config.base_branch, "main");
    }

    #[test]
    fn test_pipeline_config_parses_base_branch() {
        let yaml = r#"
max_retries: 3
base_branch: develop
"#;
        let config: PipelineConfig = serde_yml::from_str(yaml).unwrap();
        assert_eq!(config.base_branch, "develop");
    }

    #[test]
    fn test_pipeline_config_parses_worktree_base() {
        let yaml = r#"
max_retries: 3
worktree_base: /tmp/worktrees
"#;
        let config: PipelineConfig = serde_yml::from_str(yaml).unwrap();
        assert_eq!(config.worktree_base, Some(PathBuf::from("/tmp/worktrees")));
    }

    #[test]
    fn test_config_validate_clamps_low_approval_timeout() {
        let mut config = Config::default();
        config.pipeline.approval_timeout_secs = 5;
        config.validate();
        assert_eq!(config.pipeline.approval_timeout_secs, 30);
    }

    #[test]
    fn test_config_validate_leaves_zero_timeout_unchanged() {
        // 0 means "no explicit timeout" — chain.rs handles this with a safety bound
        let mut config = Config::default();
        config.pipeline.approval_timeout_secs = 0;
        config.validate();
        assert_eq!(config.pipeline.approval_timeout_secs, 0);
    }

    #[test]
    fn test_config_validate_leaves_normal_timeout_unchanged() {
        let mut config = Config::default();
        config.pipeline.approval_timeout_secs = 1800;
        config.validate();
        assert_eq!(config.pipeline.approval_timeout_secs, 1800);
    }

    #[test]
    fn test_sat_config_validate_clamps_bad_threshold() {
        let mut config = SatConfig {
            threshold: 150.0,
            ..Default::default()
        };
        config.validate();
        assert!((config.threshold - 70.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_sat_config_validate_clamps_zero_diff_max_chars() {
        let mut config = SatConfig {
            diff_max_chars: 0,
            ..Default::default()
        };
        config.validate();
        assert_eq!(config.diff_max_chars, 20000);
    }

    #[test]
    fn test_sat_config_validate_accepts_valid_config() {
        let mut config = SatConfig::default();
        let original_threshold = config.threshold;
        let original_diff = config.diff_max_chars;
        config.validate();
        assert!((config.threshold - original_threshold).abs() < f64::EPSILON);
        assert_eq!(config.diff_max_chars, original_diff);
    }

    #[test]
    fn test_full_config_fixture_parses_all_fields() {
        // Contract test: a full config with every section must parse without error.
        // If a new field is added without a serde default, this test will fail.
        let yaml = r#"
project:
  name: fixture-project
  repo: owner/repo
  description: test fixture
pipeline:
  max_retries: 5
  build_command: make build
  test_command: make test
  lint_command: make lint
  base_branch: develop
  commit_no_verify: true
  setup_command: npm install
  approval_gates:
    - plan_issue
    - merge_pr
  approval_timeout_secs: 600
database:
  path: /tmp/test.db
agent:
  binary: opencode
  timeout_secs: 1200
learning:
  inject_patterns: true
"#;
        let config: Config = serde_yml::from_str(yaml).expect("full fixture must parse");
        assert_eq!(config.project.name, "fixture-project");
        assert_eq!(config.pipeline.max_retries, 5);
        assert_eq!(config.pipeline.base_branch, "develop");
        assert!(config.pipeline.commit_no_verify);
        assert_eq!(config.pipeline.approval_gates.len(), 2);
    }

    #[test]
    fn test_deprecated_key_warning_does_not_panic() {
        // warn_deprecated_keys should not panic even with deprecated keys present
        warn_deprecated_keys("pipeline:\n  max_resume: 2\n  max_retries: 3\n");
        warn_deprecated_keys("project:\n  name: test\n");
        warn_deprecated_keys("");
    }

    #[test]
    fn test_pipeline_config_has_no_max_resume_field() {
        // Ensure max_resume is truly removed: parsing YAML with max_resume should NOT
        // set any field (it's silently ignored as an unknown field).
        let yaml = r#"
max_retries: 5
max_resume: 99
base_branch: develop
"#;
        let config: PipelineConfig = serde_yml::from_str(yaml).unwrap();
        assert_eq!(config.max_retries, 5);
        assert_eq!(config.base_branch, "develop");
        // max_resume parsed without error but has no effect — no field to check
    }
}
