//! Phase 5 (experimental, opt-in): Shared team graph mode.
//!
//! Reference transport: local filesystem / network share directory containing:
//! - `snapshot.sqlite` — portable read-only SQLite snapshot created with `VACUUM INTO`
//! - `manifest.json` — snapshot hash, timestamp, schema version, project list,
//!   counts, and optional auth token hash
//!
//! Other transports (S3-compatible object stores, git-lfs) are documented as
//! extensible in `docs/shared-graph.md`. Disabled by default via
//! `[shared_graph] enabled = false` in `.trace/config.toml`.

use crate::config::{SharedGraphConfig, TraceConfig};
use crate::humanize::now_ms;
use crate::scan;
use crate::store::{TraceStore, SCHEMA_VERSION};
use crate::structural::{FileFacts, IndexedFile, STRUCTURAL_EXTRACTOR_VERSION};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SNAPSHOT_FILE: &str = "snapshot.sqlite";
pub const TOPOLOGY_SNAPSHOT_FILE: &str = "topology.sqlite";
pub const MANIFEST_FILE: &str = "manifest.json";

/// Metadata stored alongside `snapshot.sqlite`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub version: u32,
    pub snapshot_hash: String,
    pub timestamp_ms: i64,
    pub schema_version: i32,
    pub extractor_version: u32,
    pub projects: Vec<String>,
    pub file_count: usize,
    pub symbol_count: usize,
    /// True when a read-only `topology.sqlite` snapshot is bundled alongside `snapshot.sqlite`.
    #[serde(default)]
    pub has_topology: bool,
    /// Present when the publisher configured a shared auth token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_token_hash: Option<String>,
}

/// Result of `trace publish`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishReport {
    pub location: String,
    pub snapshot_path: String,
    pub manifest_path: String,
    pub manifest: SnapshotManifest,
}

/// Deterministic 64-bit keyed hash for token checking (no extra crypto dep).
/// Constant-time comparison helper is used when checking tokens.
pub fn hash_token(token: &str) -> String {
    format!("{:016x}", scan::content_hash(format!("trace-shared-token:{token}").as_bytes()))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Verify an optional caller token against the manifest's `auth_token_hash`.
pub fn verify_token(manifest: &SnapshotManifest, provided: Option<&str>) -> Result<(), String> {
    let Some(expected) = manifest.auth_token_hash.as_deref() else {
        return Ok(());
    };
    let Some(tok) = provided.filter(|t| !t.is_empty()) else {
        return Err("shared snapshot requires auth_token in [shared_graph] config".to_string());
    };
    let got = hash_token(tok);
    if !constant_time_eq(&got, expected) {
        return Err("shared snapshot auth_token mismatch".to_string());
    }
    Ok(())
}

/// Build/refresh the index for `root` and publish a portable SQLite snapshot +
/// `manifest.json` to `destination`.
pub fn publish_snapshot(
    root: &Path,
    destination: &Path,
    auth_token: Option<&str>,
) -> Result<PublishReport, String> {
    std::fs::create_dir_all(destination)
        .map_err(|e| format!("failed to create publish dir {}: {e}", destination.display()))?;

    // Build/refresh the local index cleanly first.
    let (graph, _) = scan::scan_repo(root);
    let stats = graph.stats();

    let db_path = root.join(".trace/trace.db");
    let mut store = TraceStore::open(&db_path)
        .map_err(|e| format!("failed to open {}: {e}", db_path.display()))?;

    let upserts: Vec<(String, IndexedFile)> = graph
        .files()
        .map(|(rel, idx)| (rel.to_string(), idx.clone()))
        .collect();
    store
        .save_index_changes(&upserts, &[], &[])
        .map_err(|e| format!("failed to persist index before publish: {e}"))?;

    let snapshot_path = destination.join(SNAPSHOT_FILE);
    if snapshot_path.exists() {
        let _ = std::fs::remove_file(&snapshot_path);
    }
    let escaped = snapshot_path.display().to_string().replace('\'', "''");
    store
        .conn
        .execute_batch(&format!("VACUUM INTO '{escaped}'"))
        .map_err(|e| format!("failed to export snapshot via VACUUM INTO: {e}"))?;

    let bytes = std::fs::read(&snapshot_path)
        .map_err(|e| format!("failed to read snapshot for hashing: {e}"))?;
    let snapshot_hash = format!("{:016x}", scan::content_hash(&bytes));

    let project_name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project")
        .to_string();

    let mut projects = vec![project_name];
    if let Ok(topo) = crate::topology::TopologyManifest::load(root) {
        for p in topo.projects {
            if !projects.contains(&p.name) {
                projects.push(p.name);
            }
        }
    }

    let local_topo = root.join(crate::topology::TOPOLOGY_DB_REL);
    let has_topology = if local_topo.is_file() {
        let topo_dest = destination.join(TOPOLOGY_SNAPSHOT_FILE);
        if topo_dest.exists() {
            let _ = std::fs::remove_file(&topo_dest);
        }
        let topo_conn = Connection::open_with_flags(
            &local_topo,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("failed to open {}: {e}", local_topo.display()))?;
        let topo_esc = topo_dest.display().to_string().replace('\'', "''");
        topo_conn
            .execute_batch(&format!("VACUUM INTO '{topo_esc}'"))
            .map_err(|e| format!("failed to export topology snapshot via VACUUM INTO: {e}"))?;
        true
    } else {
        false
    };

    let manifest = SnapshotManifest {
        version: 1,
        snapshot_hash,
        timestamp_ms: now_ms(),
        schema_version: SCHEMA_VERSION,
        extractor_version: STRUCTURAL_EXTRACTOR_VERSION,
        projects,
        file_count: stats.files,
        symbol_count: stats.symbols,
        has_topology,
        auth_token_hash: auth_token.filter(|t| !t.is_empty()).map(hash_token),
    };

    let manifest_path = destination.join(MANIFEST_FILE);
    let body = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to serialize manifest.json: {e}"))?;
    std::fs::write(&manifest_path, format!("{body}\n"))
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;

    Ok(PublishReport {
        location: destination.display().to_string(),
        snapshot_path: snapshot_path.display().to_string(),
        manifest_path: manifest_path.display().to_string(),
        manifest,
    })
}

/// Read `manifest.json` from a shared snapshot location.
pub fn read_manifest(location: &Path) -> Result<SnapshotManifest, String> {
    let path = location.join(MANIFEST_FILE);
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid {}: {e}", path.display()))
}

/// Configure `root` to serve read-only queries from the shared snapshot at `location`.
pub fn connect(
    root: &Path,
    location: &Path,
    max_staleness_secs: Option<u64>,
    auth_token: Option<String>,
) -> Result<SnapshotManifest, String> {
    let abs = location.canonicalize().unwrap_or_else(|_| location.to_path_buf());
    let manifest = read_manifest(&abs)?;
    if !abs.join(SNAPSHOT_FILE).is_file() {
        return Err(format!("missing {} in {}", SNAPSHOT_FILE, abs.display()));
    }
    verify_token(&manifest, auth_token.as_deref())?;

    let mut cfg = TraceConfig::load(root)?;
    cfg.shared_graph.enabled = true;
    cfg.shared_graph.location = Some(abs.display().to_string());
    if let Some(secs) = max_staleness_secs {
        cfg.shared_graph.max_staleness_secs = secs;
    }
    cfg.shared_graph.auth_token = auth_token;
    cfg.save(root)?;
    Ok(manifest)
}

/// Return the path to a bundled read-only `topology.sqlite` snapshot when in
/// connected mode and the snapshot directory contains one.
pub fn topology_snapshot_path(cfg: &SharedGraphConfig) -> Option<PathBuf> {
    if !cfg.enabled {
        return None;
    }
    let loc = cfg.location.as_deref().filter(|s| !s.trim().is_empty())?;
    let path = Path::new(loc).join(TOPOLOGY_SNAPSHOT_FILE);
    path.is_file().then_some(path)
}

/// Revert `root` to local-only indexing.
pub fn disconnect(root: &Path) -> Result<PathBuf, String> {
    let mut cfg = TraceConfig::load(root)?;
    cfg.shared_graph.enabled = false;
    cfg.shared_graph.location = None;
    cfg.shared_graph.auth_token = None;
    cfg.save(root)
}

/// Load a fresh read-only snapshot if configured, authorized, and not stale.
/// Returns `Err(reason)` when the caller should fall back to local indexing.
pub fn load_fresh_snapshot(
    cfg: &SharedGraphConfig,
) -> Result<(SnapshotManifest, Vec<(String, IndexedFile)>), String> {
    if !cfg.enabled {
        return Err("shared_graph disabled".to_string());
    }
    let Some(loc_str) = cfg.location.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Err("shared_graph enabled but no location configured".to_string());
    };
    let loc = Path::new(loc_str);
    let manifest = read_manifest(loc)?;
    verify_token(&manifest, cfg.auth_token.as_deref())?;

    let age_ms = now_ms().saturating_sub(manifest.timestamp_ms);
    let max_age_ms = (cfg.max_staleness_secs as i64).saturating_mul(1000);
    if age_ms > max_age_ms {
        return Err(format!(
            "shared snapshot is stale (age {}s > max_staleness_secs {}s)",
            age_ms / 1000,
            cfg.max_staleness_secs
        ));
    }

    let snap_path = loc.join(SNAPSHOT_FILE);
    let conn = Connection::open_with_flags(
        &snap_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("failed to open read-only snapshot {}: {e}", snap_path.display()))?;

    let mut stmt = conn
        .prepare(
            "SELECT rel_path, mtime_ns, size, hash, facts FROM file_index
             WHERE extractor_version = ?1",
        )
        .map_err(|e| format!("failed to query snapshot file_index: {e}"))?;
    let rows = stmt
        .query_map(params![STRUCTURAL_EXTRACTOR_VERSION], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| format!("failed to iterate snapshot rows: {e}"))?;

    let mut entries = Vec::new();
    for row in rows {
        let (rel, mtime_ns, size, hash, facts_json) =
            row.map_err(|e| format!("snapshot row decode error: {e}"))?;
        if let Ok(mut facts) = serde_json::from_str::<FileFacts>(&facts_json) {
            facts.set_path(&rel);
            entries.push((
                rel,
                IndexedFile {
                    mtime_ns,
                    size: size as u64,
                    hash: hash as u64,
                    facts,
                },
            ));
        }
    }
    Ok((manifest, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn publish_connect_verify_token_and_disconnect() {
        let src_dir = TempDir::new().unwrap();
        let share_dir = TempDir::new().unwrap();
        let consumer_dir = TempDir::new().unwrap();

        std::fs::create_dir_all(src_dir.path().join("src")).unwrap();
        std::fs::write(
            src_dir.path().join("src/auth.rs"),
            "pub fn issue_jwt() -> &'static str { \"tok\" }\n",
        )
        .unwrap();

        let report = publish_snapshot(src_dir.path(), share_dir.path(), Some("team-secret")).unwrap();
        assert_eq!(report.manifest.file_count, 1);
        assert!(report.manifest.symbol_count >= 1);
        assert!(report.manifest.auth_token_hash.is_some());

        // Missing or wrong token rejected.
        assert!(connect(consumer_dir.path(), share_dir.path(), Some(3600), None).is_err());
        assert!(connect(
            consumer_dir.path(),
            share_dir.path(),
            Some(3600),
            Some("wrong".into())
        )
        .is_err());

        // Matching token succeeds and loads snapshot read-only.
        connect(
            consumer_dir.path(),
            share_dir.path(),
            Some(3600),
            Some("team-secret".into()),
        )
        .unwrap();
        let cfg = TraceConfig::load(consumer_dir.path()).unwrap();
        assert!(cfg.shared_graph.enabled);

        let (_manifest, entries) = load_fresh_snapshot(&cfg.shared_graph).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "src/auth.rs");

        disconnect(consumer_dir.path()).unwrap();
        let cfg_after = TraceConfig::load(consumer_dir.path()).unwrap();
        assert!(!cfg_after.shared_graph.enabled);
        assert!(cfg_after.shared_graph.location.is_none());
    }
}
