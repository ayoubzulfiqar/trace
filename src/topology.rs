//! Cross-repo topology indexing and querying.
//!
//! Stores a shared cross-project graph at `<root>/.trace/topology.sqlite` while
//! each registered project retains its own `<project>/.trace/trace.db`.
//! Feature-flagged behind `[topology] enabled = true` in `.trace/config.toml`.

use crate::config::TraceConfig;
use crate::humanize::{age_label, now_ms};
use crate::scan;
use crate::structural::StructuralGraph;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const TOPOLOGY_CONFIG_REL: &str = ".trace/topology.json";
pub const TOPOLOGY_DB_REL: &str = ".trace/topology.sqlite";
pub const TOPOLOGY_SCHEMA_VERSION: i32 = 1;

const ROOT_MARKERS: &[&str] = &[
    "Cargo.toml",
    "go.mod",
    "package.json",
    "pyproject.toml",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "composer.json",
    "Gemfile",
    "mix.exs",
    "Package.swift",
    "pubspec.yaml",
    "build.sbt",
];

const TOPOLOGY_SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS topo_projects (
    name            TEXT PRIMARY KEY,
    path            TEXT NOT NULL,
    root_marker     TEXT,
    last_scanned_ms INTEGER NOT NULL DEFAULT 0,
    file_count      INTEGER NOT NULL DEFAULT 0,
    symbol_count    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS topo_file_hashes (
    project  TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    hash     INTEGER NOT NULL,
    PRIMARY KEY (project, rel_path)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS topo_symbols (
    project        TEXT NOT NULL,
    file           TEXT NOT NULL,
    name           TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    kind           TEXT NOT NULL,
    line           INTEGER NOT NULL,
    end_line       INTEGER NOT NULL,
    exported       INTEGER NOT NULL,
    signature      TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (project, file, name, line)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_topo_symbols_name ON topo_symbols(name);
CREATE INDEX IF NOT EXISTS idx_topo_symbols_qname ON topo_symbols(qualified_name);

CREATE TABLE IF NOT EXISTS topo_call_edges (
    project         TEXT NOT NULL,
    from_file       TEXT NOT NULL,
    caller          TEXT NOT NULL,
    callee          TEXT NOT NULL,
    qualifier       TEXT,
    line            INTEGER NOT NULL,
    resolution_tier TEXT NOT NULL DEFAULT 'tree_sitter',
    PRIMARY KEY (project, from_file, caller, callee, line)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_topo_calls_callee ON topo_call_edges(callee);
CREATE INDEX IF NOT EXISTS idx_topo_calls_caller ON topo_call_edges(caller);

CREATE TABLE IF NOT EXISTS topo_imports (
    project    TEXT NOT NULL,
    from_file  TEXT NOT NULL,
    to_module  TEXT NOT NULL,
    names_json TEXT NOT NULL DEFAULT '[]',
    line       INTEGER NOT NULL,
    PRIMARY KEY (project, from_file, to_module, line)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS topo_dep_edges (
    from_project    TEXT NOT NULL,
    to_project      TEXT NOT NULL,
    dep_name        TEXT NOT NULL,
    source_manifest TEXT NOT NULL,
    confidence      TEXT NOT NULL DEFAULT 'manifest_only',
    PRIMARY KEY (from_project, to_project, dep_name)
) WITHOUT ROWID;
"#;

/// `.trace/topology.json` schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopologyManifest {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub projects: Vec<ProjectEntry>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectEntry {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_marker: Option<String>,
}

impl TopologyManifest {
    pub fn path(root: &Path) -> PathBuf {
        root.join(TOPOLOGY_CONFIG_REL)
    }

    pub fn load(root: &Path) -> Result<Self, String> {
        let p = Self::path(root);
        let raw = std::fs::read_to_string(&p)
            .map_err(|e| format!("failed to read {}: {e}", p.display()))?;
        serde_json::from_str(&raw).map_err(|e| format!("invalid {}: {e}", p.display()))
    }

    pub fn save(&self, root: &Path) -> Result<PathBuf, String> {
        let p = Self::path(root);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize topology.json: {e}"))?;
        std::fs::write(&p, format!("{body}\n"))
            .map_err(|e| format!("failed to write {}: {e}", p.display()))?;
        Ok(p)
    }

    /// Resolve a project's directory relative to the topology workspace root.
    pub fn resolve_project_path(root: &Path, entry: &ProjectEntry) -> PathBuf {
        let p = Path::new(&entry.path);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        joined.canonicalize().unwrap_or(joined)
    }
}

fn detect_root_marker(dir: &Path) -> Option<String> {
    ROOT_MARKERS
        .iter()
        .find(|m| dir.join(m).is_file())
        .map(|m| (*m).to_string())
}

/// Scaffold `.trace/topology.json` by detecting root markers in sibling
/// directories (and `root` itself when it has a marker).
pub fn init_topology(root: &Path) -> Result<(PathBuf, TopologyManifest), String> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut projects = Vec::new();
    let mut seen_paths = HashSet::new();

    if let Some(marker) = detect_root_marker(&root) {
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("root")
            .to_string();
        projects.push(ProjectEntry {
            name,
            path: ".".to_string(),
            root_marker: Some(marker),
        });
        seen_paths.insert(root.clone());
    }

    if let Some(parent) = root.parent() {
        if let Ok(entries) = std::fs::read_dir(parent) {
            let mut siblings: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            siblings.sort();
            for sib in siblings {
                let canon = sib.canonicalize().unwrap_or_else(|_| sib.clone());
                if seen_paths.contains(&canon) {
                    continue;
                }
                let Some(name) = sib.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if let Some(marker) = detect_root_marker(&sib) {
                    projects.push(ProjectEntry {
                        name: name.to_string(),
                        path: format!("../{name}"),
                        root_marker: Some(marker),
                    });
                    seen_paths.insert(canon);
                }
            }
        }
    }

    let manifest = TopologyManifest {
        version: 1,
        projects,
    };
    let path = manifest.save(&root)?;
    Ok((path, manifest))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DependencyEdge {
    pub from_project: String,
    pub to_project: String,
    pub dep_name: String,
    pub source_manifest: String,
    pub confidence: String,
    #[serde(default = "default_manifest_tier")]
    pub resolution_tier: String,
}

fn default_manifest_tier() -> String {
    "manifest_only".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectStatus {
    pub name: String,
    pub path: String,
    pub root_marker: Option<String>,
    pub exists: bool,
    pub last_scanned_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness: Option<String>,
    pub file_count: usize,
    pub symbol_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossRepoCaller {
    pub project: String,
    pub file: String,
    pub caller: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualifier: Option<String>,
    pub confidence: String,
    pub resolution_tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossRepoDefinition {
    pub project: String,
    pub file: String,
    pub qualified_name: String,
    pub kind: String,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossRepoImpactReport {
    pub symbol: String,
    pub definitions: Vec<CrossRepoDefinition>,
    pub impacted_projects: Vec<String>,
    pub callers: Vec<CrossRepoCaller>,
    pub dependency_edges: Vec<DependencyEdge>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TopologyScanStats {
    pub projects_scanned: usize,
    pub projects_missing: usize,
    pub files_total: usize,
    pub files_updated: usize,
    pub files_removed: usize,
    pub symbols_total: usize,
    pub call_edges_total: usize,
    pub dependency_edges: usize,
}

/// Persistent SQLite store at `.trace/topology.sqlite`.
pub struct TopologyStore {
    conn: Connection,
}

impl TopologyStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("failed to set busy_timeout: {e}"))?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_for_root(root: &Path) -> Result<Self, String> {
        if let Ok(cfg) = TraceConfig::load(root) {
            if let Some(snap_topo) = crate::shared_graph::topology_snapshot_path(&cfg.shared_graph)
            {
                let conn = Connection::open_with_flags(
                    &snap_topo,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                        | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(|e| {
                    format!(
                        "failed to open read-only topology snapshot {}: {e}",
                        snap_topo.display()
                    )
                })?;
                return Ok(Self { conn });
            }
        }
        Self::open(&root.join(TOPOLOGY_DB_REL))
    }

    fn migrate(&self) -> Result<(), String> {
        let ver: i32 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(|e| format!("failed to read topology user_version: {e}"))?;
        if ver >= TOPOLOGY_SCHEMA_VERSION {
            return Ok(());
        }
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("failed to start topology migration: {e}"))?;
        tx.execute_batch(TOPOLOGY_SCHEMA_V1)
            .map_err(|e| format!("topology schema v1 failed: {e}"))?;
        tx.pragma_update(None, "user_version", TOPOLOGY_SCHEMA_VERSION)
            .map_err(|e| format!("failed to set topology user_version: {e}"))?;
        tx.commit()
            .map_err(|e| format!("failed to commit topology migration: {e}"))
    }

    /// Incrementally update one project's symbols, call edges, and imports
    /// in place (only changed or removed files are rewritten).
    pub fn sync_project(
        &mut self,
        entry: &ProjectEntry,
        resolved_path: &Path,
        graph: &StructuralGraph,
    ) -> Result<(usize, usize, usize, usize), String> {
        let existing: HashMap<String, i64> = {
            let mut stmt = self
                .conn
                .prepare("SELECT rel_path, hash FROM topo_file_hashes WHERE project = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![&entry.name], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };

        let mut seen = HashSet::new();
        let mut updated = 0usize;
        let mut removed = 0usize;

        let tx = self.conn.transaction().map_err(|e| e.to_string())?;

        for (rel, indexed) in graph.files() {
            seen.insert(rel.to_string());
            let hash = indexed.hash as i64;
            if existing.get(rel).copied() == Some(hash) {
                continue;
            }
            updated += 1;
            tx.execute(
                "DELETE FROM topo_symbols WHERE project = ?1 AND file = ?2",
                params![&entry.name, rel],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM topo_call_edges WHERE project = ?1 AND from_file = ?2",
                params![&entry.name, rel],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM topo_imports WHERE project = ?1 AND from_file = ?2",
                params![&entry.name, rel],
            )
            .map_err(|e| e.to_string())?;

            {
                let mut sym_stmt = tx
                    .prepare_cached(
                        "INSERT OR REPLACE INTO topo_symbols
                         (project, file, name, qualified_name, kind, line, end_line, exported, signature)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )
                    .map_err(|e| e.to_string())?;
                for sym in &indexed.facts.symbols {
                    sym_stmt
                        .execute(params![
                            &entry.name,
                            rel,
                            &sym.name,
                            sym.qualified_name(),
                            sym.kind.as_str(),
                            sym.line as i64,
                            sym.end_line as i64,
                            i64::from(sym.exported),
                            &sym.signature,
                        ])
                        .map_err(|e| e.to_string())?;
                }
            }
            {
                let mut call_stmt = tx
                    .prepare_cached(
                        "INSERT OR REPLACE INTO topo_call_edges
                         (project, from_file, caller, callee, qualifier, line, resolution_tier)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'tree_sitter')",
                    )
                    .map_err(|e| e.to_string())?;
                for edge in &indexed.facts.call_edges {
                    call_stmt
                        .execute(params![
                            &entry.name,
                            rel,
                            &edge.caller,
                            &edge.callee,
                            &edge.qualifier,
                            edge.line as i64,
                        ])
                        .map_err(|e| e.to_string())?;
                }
            }
            {
                let mut imp_stmt = tx
                    .prepare_cached(
                        "INSERT OR REPLACE INTO topo_imports
                         (project, from_file, to_module, names_json, line)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )
                    .map_err(|e| e.to_string())?;
                for imp in &indexed.facts.imports {
                    let names_json =
                        serde_json::to_string(&imp.names).unwrap_or_else(|_| "[]".into());
                    imp_stmt
                        .execute(params![
                            &entry.name,
                            rel,
                            &imp.to_module,
                            names_json,
                            imp.line as i64,
                        ])
                        .map_err(|e| e.to_string())?;
                }
            }

            tx.execute(
                "INSERT OR REPLACE INTO topo_file_hashes (project, rel_path, hash) VALUES (?1, ?2, ?3)",
                params![&entry.name, rel, hash],
            )
            .map_err(|e| e.to_string())?;
        }

        for old_rel in existing.keys() {
            if seen.contains(old_rel) {
                continue;
            }
            removed += 1;
            tx.execute(
                "DELETE FROM topo_symbols WHERE project = ?1 AND file = ?2",
                params![&entry.name, old_rel],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM topo_call_edges WHERE project = ?1 AND from_file = ?2",
                params![&entry.name, old_rel],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM topo_imports WHERE project = ?1 AND from_file = ?2",
                params![&entry.name, old_rel],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "DELETE FROM topo_file_hashes WHERE project = ?1 AND rel_path = ?2",
                params![&entry.name, old_rel],
            )
            .map_err(|e| e.to_string())?;
        }

        let stats = graph.stats();
        tx.execute(
            "INSERT OR REPLACE INTO topo_projects
             (name, path, root_marker, last_scanned_ms, file_count, symbol_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                &entry.name,
                resolved_path.display().to_string(),
                &entry.root_marker,
                now_ms(),
                stats.files as i64,
                stats.symbols as i64,
            ],
        )
        .map_err(|e| e.to_string())?;

        tx.commit().map_err(|e| e.to_string())?;
        Ok((stats.files, updated, removed, stats.symbols))
    }

    pub fn replace_dep_edges(&mut self, edges: &[DependencyEdge]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM topo_dep_edges", [])
            .map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO topo_dep_edges
                     (from_project, to_project, dep_name, source_manifest, confidence)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| e.to_string())?;
            for e in edges {
                stmt.execute(params![
                    &e.from_project,
                    &e.to_project,
                    &e.dep_name,
                    &e.source_manifest,
                    &e.confidence,
                ])
                .map_err(|err| err.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn list_projects(&self, root: &Path) -> Result<Vec<ProjectStatus>, String> {
        let manifest_projects: BTreeMap<String, ProjectEntry> = TopologyManifest::load(root)
            .map(|m| m.projects.into_iter().map(|p| (p.name.clone(), p)).collect())
            .unwrap_or_default();

        let mut stmt = self
            .conn
            .prepare(
                "SELECT name, path, root_marker, last_scanned_ms, file_count, symbol_count
                 FROM topo_projects ORDER BY name",
            )
            .map_err(|e| e.to_string())?;
        let mut out: BTreeMap<String, ProjectStatus> = stmt
            .query_map([], |r| {
                let path: String = r.get(1)?;
                let last_scanned_ms: i64 = r.get(3)?;
                Ok(ProjectStatus {
                    name: r.get(0)?,
                    exists: Path::new(&path).is_dir(),
                    path,
                    root_marker: r.get(2)?,
                    last_scanned_ms,
                    freshness: age_label(last_scanned_ms),
                    file_count: r.get::<_, i64>(4)? as usize,
                    symbol_count: r.get::<_, i64>(5)? as usize,
                })
            })
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .map(|p| (p.name.clone(), p))
            .collect();

        for (name, entry) in manifest_projects {
            out.entry(name.clone()).or_insert_with(|| {
                let resolved = TopologyManifest::resolve_project_path(root, &entry);
                ProjectStatus {
                    name,
                    exists: resolved.is_dir(),
                    path: resolved.display().to_string(),
                    root_marker: entry.root_marker,
                    last_scanned_ms: 0,
                    freshness: Some("never scanned".into()),
                    file_count: 0,
                    symbol_count: 0,
                }
            });
        }
        Ok(out.into_values().collect())
    }

    pub fn dependency_edges(&self) -> Result<Vec<DependencyEdge>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT from_project, to_project, dep_name, source_manifest, confidence
                 FROM topo_dep_edges ORDER BY from_project, to_project, dep_name",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let confidence: String = r.get(4)?;
                Ok(DependencyEdge {
                    from_project: r.get(0)?,
                    to_project: r.get(1)?,
                    dep_name: r.get(2)?,
                    source_manifest: r.get(3)?,
                    resolution_tier: confidence.clone(),
                    confidence,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn find_definitions(
        &self,
        symbol: &str,
        project: Option<&str>,
    ) -> Result<Vec<CrossRepoDefinition>, String> {
        let (_, simple) = crate::structural::split_qualified(symbol.trim());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT project, file, qualified_name, kind, line
                 FROM topo_symbols
                 WHERE (name = ?1 OR qualified_name = ?2)
                   AND (?3 IS NULL OR project = ?3)
                 ORDER BY project, file, line",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![simple, symbol.trim(), project], |r| {
                Ok(CrossRepoDefinition {
                    project: r.get(0)?,
                    file: r.get(1)?,
                    qualified_name: r.get(2)?,
                    kind: r.get(3)?,
                    line: r.get::<_, i64>(4)? as usize,
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Find callers of `symbol` across all registered projects (optionally
    /// restricted to `project`).
    pub fn find_cross_repo_callers(
        &self,
        symbol: &str,
        project: Option<&str>,
    ) -> Result<(Vec<CrossRepoDefinition>, Vec<CrossRepoCaller>), String> {
        let defs = self.find_definitions(symbol, project)?;
        let def_projects: HashSet<&str> = defs.iter().map(|d| d.project.as_str()).collect();
        let dep_edges = self.dependency_edges()?;
        let dep_pairs: HashSet<(&str, &str)> = dep_edges
            .iter()
            .map(|e| (e.from_project.as_str(), e.to_project.as_str()))
            .collect();

        let (qualifier, simple) = crate::structural::split_qualified(symbol.trim());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT project, from_file, caller, line, qualifier, resolution_tier
                 FROM topo_call_edges
                 WHERE callee = ?1
                 ORDER BY project, from_file, line",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![simple], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? as usize,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(|e| e.to_string())?;

        let mut callers = Vec::new();
        for row in rows.flatten() {
            let (caller_proj, file, caller, line, qual, tier) = row;
            if let Some(q) = qualifier {
                let q_last = q.rsplit([':', '.']).next().unwrap_or(q);
                let match_ok = qual.as_deref().is_some_and(|eq| {
                    let eq_last = eq.rsplit([':', '.']).next().unwrap_or(eq);
                    eq_last == q_last
                });
                if !match_ok && qual.is_some() {
                    continue;
                }
            }
            let same_project = def_projects.contains(caller_proj.as_str());
            let has_manifest_dep = def_projects
                .iter()
                .any(|dp| dep_pairs.contains(&(caller_proj.as_str(), *dp)));

            let confidence = if has_manifest_dep && !same_project {
                "manifest_linked"
            } else if same_project {
                "local"
            } else if !def_projects.is_empty() {
                "name_match"
            } else {
                "manifest_only"
            };

            callers.push(CrossRepoCaller {
                project: caller_proj,
                file,
                caller,
                line,
                qualifier: qual,
                confidence: confidence.to_string(),
                resolution_tier: tier,
            });
        }

        // Prioritize cross-repo manifest-linked callers, then local, then name match.
        callers.sort_by(|a, b| {
            let rank = |c: &str| match c {
                "manifest_linked" => 0,
                "local" => 1,
                "name_match" => 2,
                _ => 3,
            };
            rank(&a.confidence)
                .cmp(&rank(&b.confidence))
                .then_with(|| a.project.cmp(&b.project))
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });

        Ok((defs, callers))
    }

    /// Transitive cross-repo impact of changing `symbol`: follows call edges
    /// and manifest dependency edges across projects.
    pub fn get_cross_repo_impact(&self, symbol: &str) -> Result<CrossRepoImpactReport, String> {
        let (defs, initial_callers) = self.find_cross_repo_callers(symbol, None)?;
        let dep_edges = self.dependency_edges()?;

        let mut impacted_projects: HashSet<String> =
            defs.iter().map(|d| d.project.clone()).collect();
        for c in &initial_callers {
            impacted_projects.insert(c.project.clone());
        }

        // Propagate downstream through manifest dependency edges (reverse direction).
        let mut reverse_deps: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in &dep_edges {
            reverse_deps
                .entry(e.to_project.as_str())
                .or_default()
                .push(e.from_project.as_str());
        }
        let mut q: VecDeque<String> = impacted_projects.iter().cloned().collect();
        while let Some(proj) = q.pop_front() {
            if let Some(consumers) = reverse_deps.get(proj.as_str()) {
                for consumer in consumers {
                    if impacted_projects.insert((*consumer).to_string()) {
                        q.push_back((*consumer).to_string());
                    }
                }
            }
        }

        // One more hop over callers of initial caller functions.
        let mut all_callers = initial_callers.clone();
        let mut seen_callers: HashSet<(String, String, usize)> = all_callers
            .iter()
            .map(|c| (c.project.clone(), c.file.clone(), c.line))
            .collect();
        let mut frontier: Vec<String> = initial_callers
            .iter()
            .filter(|c| c.caller != "<module>")
            .map(|c| c.caller.clone())
            .collect();
        frontier.sort();
        frontier.dedup();
        frontier.truncate(20);

        for sym in frontier {
            if let Ok((_, next_callers)) = self.find_cross_repo_callers(&sym, None) {
                for nc in next_callers {
                    if seen_callers.insert((nc.project.clone(), nc.file.clone(), nc.line)) {
                        impacted_projects.insert(nc.project.clone());
                        all_callers.push(nc);
                    }
                }
            }
        }

        let mut projects_sorted: Vec<String> = impacted_projects.into_iter().collect();
        projects_sorted.sort();
        let relevant_edges: Vec<DependencyEdge> = dep_edges
            .into_iter()
            .filter(|e| {
                projects_sorted.contains(&e.from_project)
                    && projects_sorted.contains(&e.to_project)
            })
            .collect();

        Ok(CrossRepoImpactReport {
            symbol: symbol.to_string(),
            definitions: defs,
            impacted_projects: projects_sorted,
            callers: all_callers,
            dependency_edges: relevant_edges,
        })
    }
}

/// Resolve manifest-based dependency edges across registered projects.
pub fn resolve_manifest_dependencies(projects: &[(String, PathBuf)]) -> Vec<DependencyEdge> {
    let mut pkg_name_to_project: HashMap<String, String> = HashMap::new();
    let mut go_module_to_project: HashMap<String, String> = HashMap::new();
    let mut cargo_name_to_project: HashMap<String, String> = HashMap::new();
    let mut py_name_to_project: HashMap<String, String> = HashMap::new();
    let mut path_to_project: HashMap<PathBuf, String> = HashMap::new();

    for (proj, path) in projects {
        let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
        path_to_project.insert(canon, proj.clone());

        if let Some(name) = read_package_json_name(path) {
            pkg_name_to_project.insert(name, proj.clone());
        }
        if let Some(module) = read_go_mod_module(path) {
            go_module_to_project.insert(module, proj.clone());
        }
        if let Some(name) = read_cargo_name(path) {
            cargo_name_to_project.insert(name, proj.clone());
        }
        if let Some(name) = read_pyproject_name(path) {
            py_name_to_project.insert(name.to_ascii_lowercase(), proj.clone());
        }
    }

    let mut edges = Vec::new();
    let mut seen = HashSet::new();
    let mut push_edge = |from: &str, to: &str, dep: &str, manifest: &str| {
        if from == to {
            return;
        }
        let key = (from.to_string(), to.to_string(), dep.to_string());
        if seen.insert(key) {
            edges.push(DependencyEdge {
                from_project: from.to_string(),
                to_project: to.to_string(),
                dep_name: dep.to_string(),
                source_manifest: manifest.to_string(),
                confidence: "manifest_only".to_string(),
                resolution_tier: "manifest_only".to_string(),
            });
        }
    };

    for (proj, path) in projects {
        // package.json dependencies / devDependencies / workspaces
        let pkg_path = path.join("package.json");
        if let Ok(raw) = std::fs::read_to_string(&pkg_path) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                for section in ["dependencies", "devDependencies", "peerDependencies"] {
                    if let Some(obj) = val.get(section).and_then(|v| v.as_object()) {
                        for (dep, ver) in obj {
                            if let Some(ver_str) = ver.as_str() {
                                if let Some(rel) = ver_str.strip_prefix("file:") {
                                    let target = path.join(rel);
                                    let canon = target.canonicalize().unwrap_or(target);
                                    if let Some(to) = path_to_project.get(&canon) {
                                        push_edge(proj, to, dep, "package.json");
                                        continue;
                                    }
                                }
                            }
                            if let Some(to) = pkg_name_to_project.get(dep) {
                                push_edge(proj, to, dep, "package.json");
                            }
                        }
                    }
                }
            }
        }

        // go.mod require / replace
        let gomod_path = path.join("go.mod");
        if let Ok(raw) = std::fs::read_to_string(&gomod_path) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("replace ") {
                    if let Some((mod_part, target_part)) = rest.split_once("=>") {
                        let dep = mod_part.split_whitespace().next().unwrap_or("");
                        let rhs = target_part.trim();
                        if rhs.starts_with('.') || rhs.starts_with('/') {
                            let target = path.join(rhs);
                            let canon = target.canonicalize().unwrap_or(target);
                            if let Some(to) = path_to_project.get(&canon) {
                                push_edge(proj, to, dep, "go.mod");
                                continue;
                            }
                        }
                    }
                }
                for (module, to) in &go_module_to_project {
                    if trimmed.contains(module) && !trimmed.starts_with("module ") {
                        push_edge(proj, to, module, "go.mod");
                    }
                }
            }
        }

        // Cargo.toml path dependencies
        let cargo_path = path.join("Cargo.toml");
        if let Ok(raw) = std::fs::read_to_string(&cargo_path) {
            if let Ok(val) = toml::from_str::<toml::Value>(&raw) {
                for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(tbl) = val.get(section).and_then(|v| v.as_table()) {
                        for (dep, spec) in tbl {
                            if let Some(rel) = spec.get("path").and_then(|v| v.as_str()) {
                                let target = path.join(rel);
                                let canon = target.canonicalize().unwrap_or(target);
                                if let Some(to) = path_to_project.get(&canon) {
                                    push_edge(proj, to, dep, "Cargo.toml");
                                    continue;
                                }
                            }
                            if let Some(to) = cargo_name_to_project.get(dep) {
                                push_edge(proj, to, dep, "Cargo.toml");
                            }
                        }
                    }
                }
            }
        }

        // pyproject.toml dependencies
        let py_path = path.join("pyproject.toml");
        if let Ok(raw) = std::fs::read_to_string(&py_path) {
            if let Ok(val) = toml::from_str::<toml::Value>(&raw) {
                if let Some(deps) = val
                    .get("project")
                    .and_then(|p| p.get("dependencies"))
                    .and_then(|d| d.as_array())
                {
                    for item in deps {
                        if let Some(spec) = item.as_str() {
                            let dep_name = spec
                                .split(['=', '>', '<', '!', '~', ';', '[', ' '])
                                .next()
                                .unwrap_or("")
                                .trim()
                                .to_ascii_lowercase();
                            if let Some(to) = py_name_to_project.get(&dep_name) {
                                push_edge(proj, to, &dep_name, "pyproject.toml");
                            }
                        }
                    }
                }
            }
        }
    }

    edges
}

fn read_package_json_name(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("name")?.as_str().map(str::to_string)
}

fn read_go_mod_module(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("go.mod")).ok()?;
    raw.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("module")?;
        let module = rest.trim().trim_matches('"');
        (!module.is_empty() && rest.starts_with(char::is_whitespace)).then(|| module.to_string())
    })
}

fn read_cargo_name(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let val: toml::Value = toml::from_str(&raw).ok()?;
    val.get("package")?.get("name")?.as_str().map(str::to_string)
}

fn read_pyproject_name(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("pyproject.toml")).ok()?;
    let val: toml::Value = toml::from_str(&raw).ok()?;
    val.get("project")?.get("name")?.as_str().map(str::to_string)
}

/// Scan all registered projects in `.trace/topology.json` into
/// `<root>/.trace/topology.sqlite`.
pub fn scan_topology(root: &Path) -> Result<TopologyScanStats, String> {
    let manifest = TopologyManifest::load(root)?;
    let mut store = TopologyStore::open_for_root(root)?;
    let mut stats = TopologyScanStats::default();
    let mut resolved_projects = Vec::new();

    for entry in &manifest.projects {
        let project_path = TopologyManifest::resolve_project_path(root, entry);
        if !project_path.is_dir() {
            stats.projects_missing += 1;
            continue;
        }
        let (graph, _) = scan::scan_repo(&project_path);
        let (files, updated, removed, symbols) =
            store.sync_project(entry, &project_path, &graph)?;
        stats.projects_scanned += 1;
        stats.files_total += files;
        stats.files_updated += updated;
        stats.files_removed += removed;
        stats.symbols_total += symbols;
        stats.call_edges_total += graph.stats().call_edges;
        resolved_projects.push((entry.name.clone(), project_path));
    }

    let dep_edges = resolve_manifest_dependencies(&resolved_projects);
    stats.dependency_edges = dep_edges.len();
    store.replace_dep_edges(&dep_edges)?;
    Ok(stats)
}

/// Return an error when `[topology] enabled` is not turned on, or when running
/// in shared-graph connected mode without a bundled `topology.sqlite` snapshot.
pub fn require_enabled(root: &Path) -> Result<(), String> {
    let cfg = TraceConfig::load(root)?;
    if cfg.shared_graph.enabled {
        if crate::shared_graph::topology_snapshot_path(&cfg.shared_graph).is_some() {
            return Ok(());
        }
        return Err(
            "topology tools require a local daemon with .trace/topology.sqlite and are not available in shared-graph connected mode without a bundled topology snapshot; run `trace disconnect` to revert to local mode"
                .to_string(),
        );
    }
    if !cfg.topology.enabled {
        return Err(
            "cross-repo topology is disabled; set `[topology] enabled = true` in .trace/config.toml and run `trace topology init && trace topology scan`"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn two_project_fixture_resolves_cross_repo_callers_and_impact() {
        let ws = TempDir::new().unwrap();
        let lib = ws.path().join("math-lib");
        let app = ws.path().join("web-app");

        write_file(
            &lib.join("package.json"),
            r#"{"name":"@acme/math-lib","version":"1.0.0"}"#,
        );
        write_file(
            &lib.join("src/index.ts"),
            "export function computeTotal(price: number, qty: number): number {\n  return price * qty;\n}\n",
        );

        write_file(
            &app.join("package.json"),
            r#"{"name":"@acme/web-app","dependencies":{"@acme/math-lib":"file:../math-lib"}}"#,
        );
        write_file(
            &app.join("src/checkout.ts"),
            "import { computeTotal } from '@acme/math-lib';\nexport function runCheckout() {\n  return computeTotal(10, 2);\n}\n",
        );

        // Enable topology in workspace root (.trace/config.toml).
        let mut cfg = TraceConfig::default();
        cfg.topology.enabled = true;
        cfg.save(&app).unwrap();

        let (_, manifest) = init_topology(&app).unwrap();
        assert!(manifest.projects.iter().any(|p| p.name == "math-lib"));
        assert!(manifest.projects.iter().any(|p| p.name == "web-app"));

        let stats = scan_topology(&app).unwrap();
        assert_eq!(stats.projects_scanned, 2);
        assert!(stats.dependency_edges >= 1);

        // Re-scanning unchanged projects performs zero duplicate/update writes.
        let rescan = scan_topology(&app).unwrap();
        assert_eq!(rescan.files_updated, 0);
        assert_eq!(rescan.files_removed, 0);

        let store = TopologyStore::open_for_root(&app).unwrap();
        let (defs, callers) = store.find_cross_repo_callers("computeTotal", None).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].project, "math-lib");

        let hit = callers
            .iter()
            .find(|c| c.project == "web-app")
            .expect("consumer caller should be present");
        assert_eq!(hit.file, "src/checkout.ts");
        assert_eq!(hit.line, 3);
        assert_eq!(hit.caller, "runCheckout");
        assert_eq!(hit.confidence, "manifest_linked");

        let impact = store.get_cross_repo_impact("computeTotal").unwrap();
        assert!(impact.impacted_projects.contains(&"math-lib".to_string()));
        assert!(impact.impacted_projects.contains(&"web-app".to_string()));
    }
}
