//! Optional feature-flag configuration stored at `.trace/config.toml`.
//!
//! All new capabilities (cross-repo topology, SCIP ingestion, shared team
//! graph) default to disabled so existing single-repo workflows are unchanged.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Relative path of the config file within a project root.
pub const CONFIG_REL_PATH: &str = ".trace/config.toml";

/// Top-level `.trace/config.toml` schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TraceConfig {
    #[serde(default)]
    pub topology: TopologyConfig,
    #[serde(default)]
    pub scip: ScipConfig,
    #[serde(default)]
    pub shared_graph: SharedGraphConfig,
    #[serde(default)]
    pub retrieval: RetrievalConfig,
    #[serde(default)]
    pub guardrails: GuardrailsConfig,
    #[serde(default)]
    pub infra: InfraConfig,
    #[serde(default)]
    pub risk: RiskConfig,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetrievalConfig {
    /// Enable BM25 + graph (+ optional semantic/learned) RRF retrieval in `get_task_context`.
    #[serde(default)]
    pub hybrid: bool,
    /// Enable local dense-vector semantic similarity cached under `.trace/models/`.
    #[serde(default)]
    pub embeddings: bool,
    /// Embedding backend: `"subword"` (default offline hashing encoder) or `"neural"`
    /// (opt-in `bge-small-en-v1.5` under `.trace/models/`; falls back to `"subword"` if absent).
    #[serde(default = "default_embeddings_backend")]
    pub embeddings_backend: String,
    /// Enable bounded co-access usefulness boost from `symbol_usefulness`.
    #[serde(default)]
    pub learned_ranking: bool,
    /// Include non-source files (test, bench, example, docs) in `get_task_context` by default.
    #[serde(default)]
    pub include_non_source: bool,
    /// Additional user-configured generic stopwords damped in BM25 and subword similarity.
    #[serde(default)]
    pub extra_stopwords: Vec<String>,
}

fn default_embeddings_backend() -> String {
    "subword".to_string()
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            hybrid: false,
            embeddings: false,
            embeddings_backend: default_embeddings_backend(),
            learned_ranking: false,
            include_non_source: false,
            extra_stopwords: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuardrailsConfig {
    /// Evaluate edited files against architectural rules inside the daemon watcher.
    #[serde(default)]
    pub pre_edit_gate: bool,
    /// Enable duplicate/structural-similarity detection tools.
    #[serde(default)]
    pub duplicate_detection: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct InfraConfig {
    /// Index Dockerfile, Kubernetes YAML, Terraform links, CI pipelines, and API schemas.
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RiskConfig {
    /// Enable test coverage heuristics, 90-day git churn, risk scoring, and branch diffing.
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TelemetryConfig {
    /// Record local per-tool MCP latency/size/error stats in `.trace/trace.db` (never phones home).
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopologyConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScipConfig {
    /// Merge persisted SCIP edges into queries. Note: SCIP ingest is manual-only
    /// (`trace scip ingest <path> --lang <lang>`); the daemon watcher does not
    /// auto-run external SCIP indexers on file edits.
    #[serde(default)]
    pub enabled: bool,
    /// Optional per-language indexer command (e.g. `typescript = "scip-typescript index"`).
    #[serde(default)]
    pub indexer_command: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SharedGraphConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Path or location of the shared graph snapshot directory.
    #[serde(default)]
    pub location: Option<String>,
    /// Maximum snapshot age (seconds) before falling back to local indexing.
    #[serde(default = "default_max_staleness_secs")]
    pub max_staleness_secs: u64,
    /// Optional shared secret token for read-only snapshot serving checks.
    #[serde(default)]
    pub auth_token: Option<String>,
    /// Role-scoped view for `get_task_context` ranking (`engineer` | `reviewer` | `security`).
    #[serde(default = "default_shared_graph_role")]
    pub role: String,
}

fn default_max_staleness_secs() -> u64 {
    3600
}

fn default_shared_graph_role() -> String {
    "engineer".to_string()
}

impl Default for SharedGraphConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            location: None,
            max_staleness_secs: default_max_staleness_secs(),
            auth_token: None,
            role: default_shared_graph_role(),
        }
    }
}

impl TraceConfig {
    /// Path to `<root>/.trace/config.toml`.
    pub fn path(root: &Path) -> PathBuf {
        root.join(CONFIG_REL_PATH)
    }

    /// Load `<root>/.trace/config.toml`, returning defaults when absent.
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = Self::path(root);
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        toml::from_str(&raw).map_err(|e| format!("invalid {}: {e}", path.display()))
    }

    /// Save configuration to `<root>/.trace/config.toml`.
    pub fn save(&self, root: &Path) -> Result<PathBuf, String> {
        let path = Self::path(root);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let rendered = toml::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize config.toml: {e}"))?;
        std::fs::write(&path, rendered)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_config_defaults_to_all_disabled() {
        let dir = TempDir::new().unwrap();
        let cfg = TraceConfig::load(dir.path()).unwrap();
        assert!(!cfg.topology.enabled);
        assert!(!cfg.scip.enabled);
        assert!(!cfg.shared_graph.enabled);
        assert!(!cfg.retrieval.hybrid);
        assert!(!cfg.retrieval.embeddings);
        assert!(!cfg.retrieval.learned_ranking);
        assert!(!cfg.guardrails.pre_edit_gate);
        assert!(!cfg.guardrails.duplicate_detection);
        assert!(!cfg.infra.enabled);
        assert!(!cfg.risk.enabled);
        assert!(!cfg.telemetry.enabled);
        assert_eq!(cfg.shared_graph.max_staleness_secs, 3600);
    }

    #[test]
    fn round_trips_config_flags() {
        let dir = TempDir::new().unwrap();
        let mut cfg = TraceConfig::default();
        cfg.topology.enabled = true;
        cfg.scip.enabled = true;
        cfg.scip
            .indexer_command
            .insert("typescript".into(), "scip-typescript index".into());
        cfg.shared_graph.enabled = true;
        cfg.shared_graph.location = Some("/tmp/shared".into());
        cfg.shared_graph.auth_token = Some("secret".into());
        cfg.save(dir.path()).unwrap();

        let loaded = TraceConfig::load(dir.path()).unwrap();
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".trace")).unwrap();
        std::fs::write(
            dir.path().join(".trace/config.toml"),
            "[topology]\nenabled = true\n",
        )
        .unwrap();
        let loaded = TraceConfig::load(dir.path()).unwrap();
        assert!(loaded.topology.enabled);
        assert!(!loaded.scip.enabled);
        assert!(!loaded.shared_graph.enabled);
    }
}
