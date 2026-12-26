//! Pilot data-flow graph linking HTTP handlers → ORM models → SQL/Prisma tables & columns.
//!
//! Scoped to Python (FastAPI + SQLAlchemy), `.sql` migrations, and `schema.prisma`.
//! Gated behind `[infra] enabled = true` so default tool surface and benchmarks stay unchanged.

use crate::model::normalize_rel;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataNodeKind {
    DbTable,
    DbColumn,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataEdgeKind {
    WritesTo,
    ReadsFrom,
    FlowsTo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DataFlowEdge {
    pub from: String,
    pub from_file: String,
    pub to: String,
    pub kind: DataEdgeKind,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelFieldRef {
    pub file: String,
    pub model: String,
    pub field: String,
    pub table: String,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolAccess {
    pub file: String,
    pub symbol: String,
    pub line: usize,
    pub is_handler: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnImpactReport {
    pub column: String,
    pub table: String,
    pub field: String,
    pub defined_in: Vec<String>,
    pub model_fields: Vec<ModelFieldRef>,
    pub handlers: Vec<SymbolAccess>,
    pub readers: Vec<SymbolAccess>,
    pub writers: Vec<SymbolAccess>,
    pub edges: Vec<DataFlowEdge>,
}

#[derive(Debug, Default)]
pub struct DataFlowGraph {
    pub tables: HashMap<String, Vec<String>>, // table -> files defining it
    pub columns: HashMap<String, Vec<String>>, // "table.col" -> files defining it
    pub model_to_table: HashMap<String, String>, // Python class -> table
    pub model_fields: Vec<ModelFieldRef>,
    pub edges: Vec<DataFlowEdge>,
    pub handlers: HashSet<(String, String)>, // (file, fn_name)
}

fn sql_table_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:[\w]+\.)?([\w]+)\s*\(([^;]*)\)")
            .unwrap()
    })
}

fn prisma_model_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)model\s+(\w+)\s*\{([^}]*)\}").unwrap())
}

fn py_class_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^class\s+(\w+)\s*\([^)]*\):").unwrap())
}

fn py_tablename_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"__tablename__\s*=\s*["'](\w+)["']"#).unwrap())
}

fn py_col_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s+(\w+)\s*(?::\s*Mapped\[[^\]]+\]\s*)?=\s*(?:mapped_)?[Cc]olumn\b").unwrap()
    })
}

fn py_def_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:async\s+)?def\s+(\w+)\s*\(").unwrap())
}

fn py_route_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^@(?:app|router)\.(?:get|post|put|patch|delete)\(").unwrap())
}

fn parse_sql_schema(rel: &str, content: &str, g: &mut DataFlowGraph) {
    for cap in sql_table_re().captures_iter(content) {
        let table = cap[1].to_ascii_lowercase();
        g.tables.entry(table.clone()).or_default().push(rel.to_string());
        for raw_line in cap[2].lines() {
            let t = raw_line.trim().trim_end_matches(',');
            if t.is_empty() || t.starts_with("--") {
                continue;
            }
            let upper = t.to_ascii_uppercase();
            if ["PRIMARY ", "FOREIGN ", "UNIQUE ", "CONSTRAINT ", "CHECK ", "KEY ", "INDEX "]
                .iter()
                .any(|kw| upper.starts_with(kw))
            {
                continue;
            }
            if let Some(col) = t.split_whitespace().next() {
                let col_clean = col.trim_matches(['"', '`', '\'']).to_ascii_lowercase();
                if col_clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !col_clean.is_empty() {
                    let fq = format!("{table}.{col_clean}");
                    g.columns.entry(fq).or_default().push(rel.to_string());
                }
            }
        }
    }
}

fn parse_prisma_schema(rel: &str, content: &str, g: &mut DataFlowGraph) {
    for cap in prisma_model_re().captures_iter(content) {
        let table = cap[1].to_ascii_lowercase();
        g.tables.entry(table.clone()).or_default().push(rel.to_string());
        for raw_line in cap[2].lines() {
            let t = raw_line.trim();
            if t.is_empty() || t.starts_with("//") || t.starts_with("@@") {
                continue;
            }
            if let Some(col) = t.split_whitespace().next() {
                let fq = format!("{table}.{}", col.to_ascii_lowercase());
                g.columns.entry(fq).or_default().push(rel.to_string());
            }
        }
    }
}

fn collect_source_files(root: &Path, out: &mut Vec<(String, String)>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if p.is_dir() {
                if matches!(name, ".git" | ".trace" | "target" | "node_modules" | "__pycache__" | ".venv") {
                    continue;
                }
                stack.push(p);
            } else if p.is_file() {
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".sql") || lower.ends_with(".prisma") || lower.ends_with(".py") {
                    if let Ok(rel_p) = p.strip_prefix(root) {
                        if let Ok(body) = std::fs::read_to_string(&p) {
                            out.push((normalize_rel(&rel_p.to_string_lossy()), body));
                        }
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
}

/// Scan `root` for SQL/Prisma schemas and Python SQLAlchemy/FastAPI data-flow edges.
pub fn scan_dataflow(root: &Path) -> DataFlowGraph {
    let mut g = DataFlowGraph::default();
    let mut files = Vec::new();
    collect_source_files(root, &mut files);

    // Pass 1: schemas (.sql, .prisma) and SQLAlchemy model classes.
    for (rel, body) in &files {
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".sql") {
            parse_sql_schema(rel, body, &mut g);
        } else if lower.ends_with(".prisma") {
            parse_prisma_schema(rel, body, &mut g);
        } else if lower.ends_with(".py") {
            let mut cur_class: Option<String> = None;
            let mut cur_table: Option<String> = None;
            let mut pending_cols: Vec<(String, usize)> = Vec::new();
            let flush = |g: &mut DataFlowGraph,
                         cls: &Option<String>,
                         tbl: &Option<String>,
                         cols: &mut Vec<(String, usize)>| {
                if let (Some(c), Some(t)) = (cls, tbl) {
                    g.model_to_table.insert(c.clone(), t.clone());
                    for (col, line) in cols.drain(..) {
                        let fq = format!("{t}.{col}");
                        g.model_fields.push(ModelFieldRef {
                            file: rel.clone(),
                            model: c.clone(),
                            field: col.clone(),
                            table: t.clone(),
                            line,
                        });
                        g.edges.push(DataFlowEdge {
                            from: format!("{c}.{col}"),
                            from_file: rel.clone(),
                            to: fq,
                            kind: DataEdgeKind::FlowsTo,
                            line,
                        });
                    }
                } else {
                    cols.clear();
                }
            };
            for (idx, line) in body.lines().enumerate() {
                if let Some(cap) = py_class_re().captures(line) {
                    flush(&mut g, &cur_class, &cur_table, &mut pending_cols);
                    cur_class = Some(cap[1].to_string());
                    cur_table = None;
                } else if cur_class.is_some() {
                    if !line.trim().is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
                        flush(&mut g, &cur_class, &cur_table, &mut pending_cols);
                        cur_class = None;
                        cur_table = None;
                        continue;
                    }
                    if let Some(cap) = py_tablename_re().captures(line) {
                        cur_table = Some(cap[1].to_ascii_lowercase());
                    } else if let Some(cap) = py_col_re().captures(line) {
                        pending_cols.push((cap[1].to_ascii_lowercase(), idx + 1));
                    }
                }
            }
            flush(&mut g, &cur_class, &cur_table, &mut pending_cols);
        }
    }

    // Pass 2: Python handlers & service functions reading/writing model columns.
    for (rel, body) in &files {
        if !rel.to_ascii_lowercase().ends_with(".py") {
            continue;
        }
        let mut cur_fn: Option<String> = None;
        let mut pending_route = false;
        for (idx, line) in body.lines().enumerate() {
            let trimmed = line.trim();
            if py_route_re().is_match(trimmed) {
                pending_route = true;
                continue;
            }
            if let Some(cap) = py_def_re().captures(line) {
                let name = cap[1].to_string();
                if pending_route {
                    g.handlers.insert((rel.clone(), name.clone()));
                    pending_route = false;
                }
                cur_fn = Some(name);
                continue;
            }
            if !trimmed.is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
                cur_fn = None;
                pending_route = false;
                continue;
            }
            let Some(fn_name) = &cur_fn else {
                continue;
            };
            let line_no = idx + 1;
            for (model, table) in &g.model_to_table {
                let ctor_prefix = format!("{model}(");
                let model_dot = format!("{model}.");
                let var_lower = model.to_ascii_lowercase();
                let var_dot = format!("{var_lower}.");

                for mf in g.model_fields.iter().filter(|m| &m.model == model) {
                    let col = &mf.field;
                    let fq = format!("{table}.{col}");
                    // Write patterns: `User(email=...)` or `user.email = ...`
                    let kw_write = trimmed.contains(&ctor_prefix) && trimmed.contains(&format!("{col}="));
                    let assign_write = trimmed.contains(&format!("{var_dot}{col} ="))
                        || trimmed.contains(&format!("{var_dot}{col}="))
                        || trimmed.contains(&format!("{model_dot}{col} ="));
                    let is_read = trimmed.contains(&format!("{model_dot}{col}"))
                        || trimmed.contains(&format!("{var_dot}{col}"));
                    if kw_write || assign_write {
                        g.edges.push(DataFlowEdge {
                            from: fn_name.clone(),
                            from_file: rel.clone(),
                            to: fq.clone(),
                            kind: DataEdgeKind::WritesTo,
                            line: line_no,
                        });
                    } else if is_read {
                        g.edges.push(DataFlowEdge {
                            from: fn_name.clone(),
                            from_file: rel.clone(),
                            to: fq.clone(),
                            kind: DataEdgeKind::ReadsFrom,
                            line: line_no,
                        });
                    }
                }
            }
        }
    }
    g
}

/// Answer "what breaks if I rename this database column?" (e.g. `users.email`).
pub fn get_column_impact(root: &Path, column: &str) -> ColumnImpactReport {
    let g = scan_dataflow(root);
    let norm = column.trim().to_ascii_lowercase();
    let (table, field) = match norm.split_once('.') {
        Some((t, f)) => (t.to_string(), f.to_string()),
        None => (String::new(), norm.clone()),
    };

    let matches_col = |target: &str| -> bool {
        target == norm || (table.is_empty() && target.ends_with(&format!(".{field}")))
    };

    let mut defined_in: BTreeSet<String> = BTreeSet::new();
    for (col, files) in &g.columns {
        if matches_col(col) {
            for f in files {
                defined_in.insert(f.clone());
            }
        }
    }

    let model_fields: Vec<ModelFieldRef> = g
        .model_fields
        .iter()
        .filter(|mf| matches_col(&format!("{}.{}", mf.table, mf.field)))
        .cloned()
        .collect();

    let mut handlers = Vec::new();
    let mut readers = Vec::new();
    let mut writers = Vec::new();
    let mut edges = Vec::new();
    let mut seen_h = HashSet::new();
    let mut seen_r = HashSet::new();
    let mut seen_w = HashSet::new();

    for e in &g.edges {
        if !matches_col(&e.to) {
            continue;
        }
        edges.push(e.clone());
        let is_handler = g.handlers.contains(&(e.from_file.clone(), e.from.clone()));
        let access = SymbolAccess {
            file: e.from_file.clone(),
            symbol: e.from.clone(),
            line: e.line,
            is_handler,
        };
        if is_handler && seen_h.insert((e.from_file.clone(), e.from.clone())) {
            handlers.push(access.clone());
        }
        match e.kind {
            DataEdgeKind::ReadsFrom => {
                if seen_r.insert((e.from_file.clone(), e.from.clone())) {
                    readers.push(access);
                }
            }
            DataEdgeKind::WritesTo => {
                if seen_w.insert((e.from_file.clone(), e.from.clone())) {
                    writers.push(access);
                }
            }
            DataEdgeKind::FlowsTo => {}
        }
    }

    ColumnImpactReport {
        column: norm,
        table,
        field,
        defined_in: defined_in.into_iter().collect(),
        model_fields,
        handlers,
        readers,
        writers,
        edges,
    }
}

/// Summarize DB column write fan-out for `assess_change_risk`.
pub fn column_write_recommendations(root: &Path, symbol: &str) -> Vec<String> {
    let g = scan_dataflow(root);
    let mut recs = Vec::new();
    let mut seen = HashSet::new();
    for e in &g.edges {
        if e.kind == DataEdgeKind::WritesTo && e.from == symbol && seen.insert(e.to.clone()) {
            let reader_files: HashSet<&str> = g
                .edges
                .iter()
                .filter(|r| r.kind == DataEdgeKind::ReadsFrom && r.to == e.to && r.from != symbol)
                .map(|r| r.from_file.as_str())
                .collect();
            if !reader_files.is_empty() {
                recs.push(format!(
                    "this handler writes to `{}`, which is read by {} other module(s)",
                    e.to,
                    reader_files.len()
                ));
            }
        }
    }
    recs
}
