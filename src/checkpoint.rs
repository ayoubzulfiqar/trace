//! Volatile cross-agent execution checkpointing (`.trace/checkpoint.json`).
//!
//! Stores in-flight task state separately from permanent SQLite session history
//! so interrupted agents (e.g., hit by a rate limit or quota lockout) can hand
//! off cleanly to another agent or provider via `trace_checkpoint`.

use crate::invariant::{self, PlannedFile};
use crate::root::resolve_in_root;
use crate::scan;
use crate::structural::extract_with_lang;
use crate::tree_sitter_detector::Lang;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

/// Volatile checkpoint file inside `<root>/.trace/`.
pub const CHECKPOINT_FILE: &str = "checkpoint.json";
/// Directory holding parked/named checkpoints inside `<root>/.trace/`.
pub const CHECKPOINTS_DIR: &str = "checkpoints";

const MAX_DIFF_SUMMARY_CHARS: usize = 2000;
const MAX_HUNK_PREVIEW_CHARS: usize = 1200;
static CHECKPOINT_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    #[default]
    InProgress,
    Blocked,
    Completed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VouchStatus {
    #[default]
    Unverified,
    Vouched,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AccomplishedEntry {
    Text(String),
    Step {
        step: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NextStep {
    pub file: String,
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_hint: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileFingerprint {
    pub size: u64,
    pub hash: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitDrift {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_head: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Checkpoint {
    pub task_id: String,
    pub goal: String,
    pub status: CheckpointStatus,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
    #[serde(default)]
    pub handoff_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    #[serde(default)]
    pub accomplished: Vec<AccomplishedEntry>,
    #[serde(default)]
    pub vouch_status: VouchStatus,
    #[serde(default)]
    pub dead_ends: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<NextStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dirty_fingerprints: BTreeMap<String, FileFingerprint>,
}

#[derive(Debug, Clone, Default)]
pub struct SaveCheckpointInput {
    pub task_id: Option<String>,
    pub goal: Option<String>,
    pub status: Option<CheckpointStatus>,
    pub last_agent: Option<String>,
    pub accomplished: Option<Vec<AccomplishedEntry>>,
    pub vouch_status: Option<VouchStatus>,
    pub dead_ends: Option<Vec<String>>,
    pub next_step: Option<NextStep>,
    pub replace: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirtyFile {
    pub path: String,
    pub git_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GitReconciliation {
    pub git_available: bool,
    pub uncheckpointed_dirty_files: Vec<DirtyFile>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_drift: Option<GitDrift>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadOutcome {
    pub checkpoint: Option<Checkpoint>,
    pub quarantined_corrupt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckpointSummary {
    pub task_id: String,
    pub goal: String,
    pub status: CheckpointStatus,
    pub vouch_status: VouchStatus,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
    pub handoff_count: u32,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirtyHunkRange {
    pub file: String,
    pub start_line: usize,
    pub line_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VouchReport {
    pub task_id: String,
    pub vouch_status: VouchStatus,
    pub allowed: bool,
    pub errors: usize,
    pub warnings: usize,
    pub parse_errors: usize,
    pub files_checked: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_reasons: Vec<String>,
}

pub fn checkpoints_dir(root: &Path) -> PathBuf {
    root.join(".trace").join(CHECKPOINTS_DIR)
}

fn sanitize_task_id(task_id: &str) -> String {
    let cleaned: String = task_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "task".to_string()
    } else {
        cleaned
    }
}

pub fn task_checkpoint_path(root: &Path, task_id: &str) -> PathBuf {
    checkpoints_dir(root).join(format!("{}.json", sanitize_task_id(task_id)))
}

pub fn checkpoint_path(root: &Path) -> PathBuf {
    root.join(".trace").join(CHECKPOINT_FILE)
}

fn ensure_trace_dir(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join(".trace");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        let _ = std::fs::write(
            &gitignore,
            "# trace runtime state (index cache, history)\n*\n",
        );
    }
    Ok(dir)
}

fn now_iso_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn generate_task_id(goal: &str) -> String {
    let slug: String = goal
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let prefix: String = slug.chars().take(32).collect();
    let suffix = Utc::now().format("%Y%m%d%H%M%S");
    if prefix.is_empty() {
        format!("task-{suffix}")
    } else {
        format!("{prefix}-{suffix}")
    }
}

fn normalize_accomplished(
    root: &Path,
    entries: Vec<AccomplishedEntry>,
) -> Result<Vec<AccomplishedEntry>, String> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            AccomplishedEntry::Text(t) => {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    out.push(AccomplishedEntry::Text(trimmed.to_string()));
                }
            }
            AccomplishedEntry::Step { step, files } => {
                let step_trimmed = step.trim().to_string();
                let mut norm_files = Vec::with_capacity(files.len());
                for f in files {
                    if f.trim().is_empty() {
                        continue;
                    }
                    let rel = resolve_in_root(root, &f)?.rel;
                    if !rel.is_empty() && !norm_files.contains(&rel) {
                        norm_files.push(rel);
                    }
                }
                if !step_trimmed.is_empty() || !norm_files.is_empty() {
                    out.push(AccomplishedEntry::Step {
                        step: step_trimmed,
                        files: norm_files,
                    });
                }
            }
        }
    }
    Ok(out)
}

fn normalize_next_step(root: &Path, step: NextStep) -> Result<NextStep, String> {
    let file = if step.file.trim().is_empty() {
        String::new()
    } else {
        resolve_in_root(root, &step.file)?.rel
    };
    Ok(NextStep {
        file,
        instruction: step.instruction.trim().to_string(),
        line_hint: step.line_hint,
    })
}

fn checkpoint_lock(root: &Path) -> Result<std::fs::File, String> {
    let dir = ensure_trace_dir(root)?;
    let path = dir.join("checkpoint.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    file.lock()
        .map_err(|e| format!("locking {}: {e}", path.display()))?;
    Ok(file)
}

fn push_unique_str(target: &mut Vec<String>, items: Vec<String>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

fn merge_accomplished(target: &mut Vec<AccomplishedEntry>, items: Vec<AccomplishedEntry>) {
    for item in items {
        match item {
            AccomplishedEntry::Text(_) => {
                if !target.contains(&item) {
                    target.push(item);
                }
            }
            AccomplishedEntry::Step { step, files } => {
                if let Some(AccomplishedEntry::Step {
                    files: existing_files,
                    ..
                }) = target
                    .iter_mut()
                    .find(|e| matches!(e, AccomplishedEntry::Step { step: s, .. } if *s == step))
                {
                    push_unique_str(existing_files, files);
                } else {
                    target.push(AccomplishedEntry::Step { step, files });
                }
            }
        }
    }
}

fn quarantine_corrupt_checkpoint(root: &Path, path: &Path) -> Option<String> {
    let ts = crate::humanize::now_ms();
    let quarantined = root
        .join(".trace")
        .join(format!("{CHECKPOINT_FILE}.corrupt-{ts}"));
    if std::fs::rename(path, &quarantined).is_ok() {
        Some(format!(".trace/{CHECKPOINT_FILE}.corrupt-{ts}"))
    } else {
        None
    }
}

fn read_checkpoint_file(path: &Path) -> Result<Option<Checkpoint>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let cp: Checkpoint = serde_json::from_str(&text)
        .map_err(|e| format!("invalid checkpoint file {}: {e}", path.display()))?;
    Ok(Some(cp))
}

fn read_checkpoint_unlocked(root: &Path) -> Result<Option<Checkpoint>, String> {
    read_checkpoint_file(&checkpoint_path(root))
}

fn write_checkpoint_atomic(dir: &Path, target: &Path, cp: &Checkpoint) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cp)
        .map_err(|e| format!("failed to serialize checkpoint: {e}"))?;
    let seq = CHECKPOINT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".checkpoint.tmp-{}-{seq}", std::process::id()));
    std::fs::write(&tmp, format!("{json}\n"))
        .map_err(|e| format!("failed to write temporary checkpoint: {e}"))?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to replace {}: {e}", target.display())
    })
}

/// Load the active volatile checkpoint from `<root>/.trace/checkpoint.json`, if present.
pub fn load_checkpoint(root: &Path) -> Result<Option<Checkpoint>, String> {
    read_checkpoint_unlocked(root)
}

/// Load the active volatile checkpoint, quarantining corrupt JSON rather than failing.
pub fn load_checkpoint_or_quarantine(root: &Path) -> Result<LoadOutcome, String> {
    let path = checkpoint_path(root);
    if !path.exists() {
        return Ok(LoadOutcome::default());
    }
    let _lock = checkpoint_lock(root)?;
    match read_checkpoint_unlocked(root) {
        Ok(cp) => Ok(LoadOutcome {
            checkpoint: cp,
            quarantined_corrupt: None,
        }),
        Err(_) => {
            let moved = quarantine_corrupt_checkpoint(root, &path);
            Ok(LoadOutcome {
                checkpoint: None,
                quarantined_corrupt: moved,
            })
        }
    }
}

/// Load a specific named task checkpoint (from `.trace/checkpoint.json` or parked in
/// `.trace/checkpoints/<task_id>.json`), promoting it to active if found in parked storage.
pub fn load_task_checkpoint(root: &Path, task_id: &str) -> Result<LoadOutcome, String> {
    let _lock = checkpoint_lock(root)?;
    let dir = ensure_trace_dir(root)?;
    let wanted = sanitize_task_id(task_id);
    let active = match read_checkpoint_unlocked(root) {
        Ok(cp) => (cp, None),
        Err(_) => (
            None,
            quarantine_corrupt_checkpoint(root, &checkpoint_path(root)),
        ),
    };
    if let (Some(cp), quarantined) = active {
        if sanitize_task_id(&cp.task_id) == wanted || cp.task_id == task_id.trim() {
            return Ok(LoadOutcome {
                checkpoint: Some(cp),
                quarantined_corrupt: quarantined,
            });
        }
        // Park the currently active checkpoint before switching.
        let parked_prev = task_checkpoint_path(root, &cp.task_id);
        let _ = write_checkpoint_atomic(&dir, &parked_prev, &cp);
    }

    let parked = task_checkpoint_path(root, task_id);
    match read_checkpoint_file(&parked) {
        Ok(Some(cp)) => {
            write_checkpoint_atomic(&dir, &checkpoint_path(root), &cp)?;
            Ok(LoadOutcome {
                checkpoint: Some(cp),
                quarantined_corrupt: None,
            })
        }
        Ok(None) => Ok(LoadOutcome::default()),
        Err(_) => {
            let moved = quarantine_corrupt_checkpoint(root, &parked);
            Ok(LoadOutcome {
                checkpoint: None,
                quarantined_corrupt: moved,
            })
        }
    }
}

/// List the active checkpoint and any parked task checkpoints in `<root>/.trace/checkpoints/`.
pub fn list_checkpoints(root: &Path) -> Result<Vec<CheckpointSummary>, String> {
    let mut active_id: Option<String> = None;
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(Some(cp)) = read_checkpoint_unlocked(root) {
        active_id = Some(cp.task_id.clone());
        seen.insert(cp.task_id.clone());
        items.push(CheckpointSummary {
            task_id: cp.task_id,
            goal: cp.goal,
            status: cp.status,
            vouch_status: cp.vouch_status,
            updated_at: cp.updated_at,
            last_agent: cp.last_agent,
            handoff_count: cp.handoff_count,
            active: true,
        });
    }

    let dir = checkpoints_dir(root);
    if dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(Some(cp)) = read_checkpoint_file(&path) {
                    if seen.insert(cp.task_id.clone()) {
                        let active = active_id.as_deref() == Some(cp.task_id.as_str());
                        items.push(CheckpointSummary {
                            task_id: cp.task_id,
                            goal: cp.goal,
                            status: cp.status,
                            vouch_status: cp.vouch_status,
                            updated_at: cp.updated_at,
                            last_agent: cp.last_agent,
                            handoff_count: cp.handoff_count,
                            active,
                        });
                    }
                }
            }
        }
    }

    items.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    Ok(items)
}

fn fingerprint_file(abs: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(abs).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    // Avoid hashing huge files inside checkpoints; size alone still catches changes.
    let hash = if size <= 2 * 1024 * 1024 {
        std::fs::read(abs)
            .map(|b| crate::scan::content_hash(&b))
            .unwrap_or(0)
    } else {
        0
    };
    Some(FileFingerprint { size, hash })
}

fn current_git_head(root: &Path) -> (Option<String>, Option<String>) {
    let branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let sha = run_git(root, &["rev-parse", "--short", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    (branch, sha)
}

fn snapshot_dirty_fingerprints(root: &Path) -> BTreeMap<String, FileFingerprint> {
    let mut map = BTreeMap::new();
    let Some(status_out) = run_git(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain",
            "-uall",
        ],
    ) else {
        return map;
    };
    for line in status_out.lines() {
        let Some((git_status, rel_path)) = parse_porcelain_line(line) else {
            continue;
        };
        let abs = root.join(&rel_path);
        if let Some(fp) = fingerprint_file(&abs) {
            map.insert(rel_path, fp);
        } else if git_status.contains('D') {
            map.insert(rel_path, FileFingerprint { size: 0, hash: 0 });
        }
    }
    map
}

/// Incrementally create or update `<root>/.trace/checkpoint.json`.
pub fn save_checkpoint(root: &Path, input: SaveCheckpointInput) -> Result<Checkpoint, String> {
    let _lock = checkpoint_lock(root)?;
    let dir = ensure_trace_dir(root)?;
    let existing = match read_checkpoint_unlocked(root) {
        Ok(cp) => cp,
        Err(_) => {
            let _ = quarantine_corrupt_checkpoint(root, &checkpoint_path(root));
            None
        }
    };

    let starting_new = match (&existing, &input.task_id) {
        (None, _) => true,
        (Some(prev), Some(new_id))
            if !new_id.trim().is_empty() && new_id.trim() != prev.task_id =>
        {
            true
        }
        _ => false,
    };

    let (git_branch, head_sha) = current_git_head(root);
    let dirty_fingerprints = snapshot_dirty_fingerprints(root);

    let switching_to_parked = match (&existing, &input.task_id) {
        (Some(prev), Some(new_id))
            if !new_id.trim().is_empty() && new_id.trim() != prev.task_id =>
        {
            let parked_prev = task_checkpoint_path(root, &prev.task_id);
            let _ = write_checkpoint_atomic(&dir, &parked_prev, prev);
            read_checkpoint_file(&task_checkpoint_path(root, new_id))
                .ok()
                .flatten()
        }
        (None, Some(new_id)) if !new_id.trim().is_empty() => {
            read_checkpoint_file(&task_checkpoint_path(root, new_id))
                .ok()
                .flatten()
        }
        _ => None,
    };

    let base = if starting_new {
        switching_to_parked
    } else {
        existing
    };

    let mut cp = match base {
        None => {
            let goal = input
                .goal
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing required argument 'goal' for new checkpoint".to_string())?
                .to_string();
            let task_id = input
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| generate_task_id(&goal));
            let last_agent = input.last_agent.filter(|s| !s.trim().is_empty());
            let agents = last_agent.iter().cloned().collect();
            Checkpoint {
                task_id,
                goal,
                status: input.status.unwrap_or(CheckpointStatus::InProgress),
                updated_at: now_iso_utc(),
                last_agent,
                handoff_count: 0,
                agents,
                accomplished: Vec::new(),
                vouch_status: input.vouch_status.unwrap_or(VouchStatus::Unverified),
                dead_ends: Vec::new(),
                next_step: None,
                git_branch,
                head_sha,
                dirty_fingerprints,
            }
        }
        Some(mut prev) => {
            if let Some(goal) = input
                .goal
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                prev.goal = goal.to_string();
            }
            if let Some(status) = input.status {
                prev.status = status;
            }
            if let Some(agent) = input.last_agent.filter(|s| !s.trim().is_empty()) {
                if prev.last_agent.as_deref().is_some_and(|old| old != agent) {
                    prev.handoff_count = prev.handoff_count.saturating_add(1);
                }
                if !prev.agents.contains(&agent) {
                    prev.agents.push(agent.clone());
                }
                prev.last_agent = Some(agent);
            }
            if let Some(vouch) = input.vouch_status {
                prev.vouch_status = vouch;
            }
            prev.updated_at = now_iso_utc();
            prev.git_branch = git_branch;
            prev.head_sha = head_sha;
            prev.dirty_fingerprints = dirty_fingerprints;
            prev
        }
    };

    if let Some(entries) = input.accomplished {
        let normalized = normalize_accomplished(root, entries)?;
        if input.replace {
            cp.accomplished = normalized;
        } else {
            merge_accomplished(&mut cp.accomplished, normalized);
        }
    }

    if let Some(dead_ends) = input.dead_ends {
        let normalized: Vec<String> = dead_ends
            .into_iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        if input.replace {
            cp.dead_ends = normalized;
        } else {
            push_unique_str(&mut cp.dead_ends, normalized);
        }
    }

    if let Some(next_step) = input.next_step {
        cp.next_step = Some(normalize_next_step(root, next_step)?);
    }

    write_checkpoint_atomic(&dir, &checkpoint_path(root), &cp)?;
    write_checkpoint_atomic(&dir, &task_checkpoint_path(root, &cp.task_id), &cp)?;

    Ok(cp)
}

/// Remove `<root>/.trace/checkpoint.json` (and its parked copy) if it exists. Returns whether a file was removed.
pub fn clear_checkpoint(root: &Path) -> Result<bool, String> {
    let _lock = checkpoint_lock(root)?;
    let path = checkpoint_path(root);
    let active_task = read_checkpoint_unlocked(root)
        .ok()
        .flatten()
        .map(|cp| cp.task_id);
    let removed = match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("failed to clear {}: {e}", path.display())),
    };
    if let Some(task_id) = active_task {
        let _ = std::fs::remove_file(task_checkpoint_path(root, &task_id));
    }
    Ok(removed)
}

/// Remove a specific checkpoint by `task_id` from active and parked storage.
pub fn clear_task_checkpoint(root: &Path, task_id: &str) -> Result<bool, String> {
    let _lock = checkpoint_lock(root)?;
    let mut removed = false;
    if let Ok(Some(active)) = read_checkpoint_unlocked(root) {
        if active.task_id == task_id
            || sanitize_task_id(&active.task_id) == sanitize_task_id(task_id)
        {
            let _ = std::fs::remove_file(checkpoint_path(root));
            removed = true;
        }
    }
    match std::fs::remove_file(task_checkpoint_path(root, task_id)) {
        Ok(()) => removed = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to clear task checkpoint: {e}")),
    }
    Ok(removed)
}

/// Extract compact unified diff hunks and changed line ranges for dirty tracked files.
pub fn dirty_hunk_preview(root: &Path, dirty: &[DirtyFile]) -> (String, Vec<DirtyHunkRange>) {
    let tracked_paths: Vec<&str> = dirty
        .iter()
        .filter(|d| d.git_status != "??" && !d.git_status.contains('D'))
        .map(|d| d.path.as_str())
        .take(10)
        .collect();
    if tracked_paths.is_empty() {
        return (String::new(), Vec::new());
    }
    let has_head = run_git(root, &["rev-parse", "--verify", "HEAD"]).is_some();
    let mut args = vec!["diff"];
    if has_head {
        args.push("HEAD");
    }
    args.extend(["-U1", "--no-color", "--"]);
    args.extend(tracked_paths);
    let Some(raw) = run_git(root, &args) else {
        return (String::new(), Vec::new());
    };

    let mut hunks = Vec::new();
    let mut current_file: Option<String> = None;
    let mut preview = String::new();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = Some(rest.replace('\\', "/"));
        } else if line.starts_with("@@ ") {
            if let Some(file) = &current_file {
                if let Some((start, count)) = parse_hunk_header(line) {
                    hunks.push(DirtyHunkRange {
                        file: file.clone(),
                        start_line: start,
                        line_count: count,
                    });
                }
            }
        }
        if preview.chars().count() < MAX_HUNK_PREVIEW_CHARS
            && (line.starts_with("+++ ")
                || line.starts_with("@@ ")
                || (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---")))
        {
            if !preview.is_empty() {
                preview.push('\n');
            }
            preview.push_str(line);
        }
    }
    if preview.chars().count() > MAX_HUNK_PREVIEW_CHARS {
        preview = format!(
            "{}…",
            preview
                .chars()
                .take(MAX_HUNK_PREVIEW_CHARS)
                .collect::<String>()
        );
    }
    (preview, hunks)
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let plus = line.split_whitespace().find(|tok| tok.starts_with('+'))?;
    let spec = plus.trim_start_matches('+');
    let (start_str, count_str) = spec.split_once(',').unwrap_or((spec, "1"));
    let start = start_str.parse::<usize>().ok()?;
    let count = count_str.parse::<usize>().ok()?;
    Some((start, count.max(1)))
}

/// Objectively verify the active checkpoint's touched/dirty files against architectural rules
/// and syntax parsing, updating `vouch_status` (`vouched` or `failed`) in `.trace/checkpoint.json`.
pub fn vouch_checkpoint(root: &Path) -> Result<VouchReport, String> {
    let mut cp =
        load_checkpoint(root)?.ok_or_else(|| "no active checkpoint to vouch".to_string())?;
    let rec = reconcile_with_checkpoint(root, Some(&cp));
    let mut files = referenced_files(&cp);
    for d in &rec.uncheckpointed_dirty_files {
        if !d.git_status.contains('D') && !files.contains(&d.path) {
            files.push(d.path.clone());
        }
    }
    if files.is_empty() {
        files = scan::collect_files(root)
            .files
            .into_iter()
            .take(500)
            .map(|f| f.rel)
            .collect();
    }

    let planned: Vec<PlannedFile> = files.iter().map(PlannedFile::path).collect();
    let eval = if planned.is_empty() {
        invariant::EvalResult {
            allowed: true,
            ..Default::default()
        }
    } else {
        invariant::eval_plan(root, &planned)
    };

    let mut parse_errors = 0usize;
    let mut failure_reasons = Vec::new();
    for rel in &files {
        let Some(lang) = Lang::from_path(rel) else {
            continue;
        };
        let Ok(resolved) = resolve_in_root(root, rel) else {
            continue;
        };
        if let Ok(text) = std::fs::read_to_string(&resolved.abs) {
            let facts = extract_with_lang(&resolved.rel, lang, &text);
            if facts.has_parse_errors {
                parse_errors += 1;
                failure_reasons.push(format!("syntax parse error in {rel}"));
            }
        }
    }
    if let Some(err) = &eval.config_error {
        failure_reasons.push(format!("rules config error: {err}"));
    }
    for v in eval
        .violations
        .iter()
        .filter(|v| v.severity == invariant::Severity::Error)
        .take(5)
    {
        failure_reasons.push(format!("[{}] {}: {}", v.rule_id, v.file, v.detail));
    }

    let passed = eval.allowed && eval.config_error.is_none() && parse_errors == 0;
    let vouch_status = if passed {
        VouchStatus::Vouched
    } else {
        VouchStatus::Failed
    };
    let task_id = cp.task_id.clone();

    cp = save_checkpoint(
        root,
        SaveCheckpointInput {
            task_id: Some(task_id.clone()),
            vouch_status: Some(vouch_status),
            dead_ends: (!passed).then(|| failure_reasons.clone()),
            ..Default::default()
        },
    )?;

    Ok(VouchReport {
        task_id: cp.task_id,
        vouch_status: cp.vouch_status,
        allowed: passed,
        errors: eval.errors,
        warnings: eval.warnings,
        parse_errors,
        files_checked: files.len(),
        failure_reasons,
    })
}

/// Collect unique repository-relative file paths referenced by `accomplished` and `next_step`.
pub fn referenced_files(cp: &Checkpoint) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    if let Some(next) = &cp.next_step {
        if !next.file.is_empty() && seen.insert(next.file.clone()) {
            files.push(next.file.clone());
        }
    }
    for entry in &cp.accomplished {
        if let AccomplishedEntry::Step { files: list, .. } = entry {
            for f in list {
                if !f.is_empty() && seen.insert(f.clone()) {
                    files.push(f.clone());
                }
            }
        }
    }
    files
}

fn parse_porcelain_line(line: &str) -> Option<(String, String)> {
    let line = line.trim_end_matches('\r');
    if line.len() < 4 {
        return None;
    }
    let status = line[..2].trim().to_string();
    let rest = &line[3..];
    let path = match rest.rsplit_once(" -> ") {
        Some((_, new_path)) => new_path,
        None => rest,
    };
    let clean = path.trim_matches('"').replace('\\', "/");
    if clean.is_empty() || clean == ".trace" || clean.starts_with(".trace/") {
        return None;
    }
    Some((status, clean))
}

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn untracked_summary_lines(root: &Path, dirty: &[DirtyFile]) -> Vec<String> {
    let mut lines = Vec::new();
    for file in dirty.iter().filter(|d| d.git_status == "??").take(15) {
        let abs = root.join(&file.path);
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let line_info = if size <= 512 * 1024 {
            std::fs::read(&abs)
                .ok()
                .map(|b| {
                    let count = b.iter().filter(|&&c| c == b'\n').count();
                    format!(", {} lines", count.max(usize::from(!b.is_empty())))
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        lines.push(format!(
            " {} (untracked{line_info}, {size} bytes)",
            file.path
        ));
    }
    lines
}

fn compact_diff_summary(root: &Path, dirty: &[DirtyFile]) -> String {
    let has_head = run_git(root, &["rev-parse", "--verify", "HEAD"]).is_some();
    let mut parts = Vec::new();
    let tracked_diff = if has_head {
        run_git(root, &["diff", "HEAD", "--stat"]).unwrap_or_default()
    } else {
        let unstaged = run_git(root, &["diff", "--stat"]).unwrap_or_default();
        let staged = run_git(root, &["diff", "--cached", "--stat"]).unwrap_or_default();
        if unstaged.trim().is_empty() {
            staged
        } else if staged.trim().is_empty() {
            unstaged
        } else {
            format!("{}\n{}", unstaged.trim_end(), staged.trim_end())
        }
    };
    if !tracked_diff.trim().is_empty() {
        parts.push(tracked_diff.trim().to_string());
    }
    let untracked = untracked_summary_lines(root, dirty);
    if !untracked.is_empty() {
        parts.push(untracked.join("\n"));
    }
    let combined = parts.join("\n");
    if combined.chars().count() <= MAX_DIFF_SUMMARY_CHARS {
        combined
    } else {
        format!(
            "{}…",
            combined
                .chars()
                .take(MAX_DIFF_SUMMARY_CHARS)
                .collect::<String>()
        )
    }
}

/// Reconcile the git working tree against a full [`Checkpoint`] (mtime, content fingerprints,
/// untracked file summaries, and branch/HEAD drift).
pub fn reconcile_with_checkpoint(
    root: &Path,
    checkpoint: Option<&Checkpoint>,
) -> GitReconciliation {
    reconcile_impl(root, checkpoint.map(|c| c.updated_at.as_str()), checkpoint)
}

/// Inspect the git working tree (`git status --porcelain` and `git diff --stat`)
/// and find uncommitted changes newer than `checkpoint_updated_at` (or all
/// uncommitted changes when no checkpoint exists). Non-git directories return
/// `git_available: false` without error.
pub fn reconcile_git_state(root: &Path, checkpoint_updated_at: Option<&str>) -> GitReconciliation {
    reconcile_impl(root, checkpoint_updated_at, None)
}

fn reconcile_impl(
    root: &Path,
    checkpoint_updated_at: Option<&str>,
    checkpoint: Option<&Checkpoint>,
) -> GitReconciliation {
    let Some(status_out) = run_git(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain",
            "-uall",
        ],
    ) else {
        return GitReconciliation::default();
    };

    let cutoff: Option<SystemTime> = checkpoint_updated_at
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(SystemTime::from);

    let mut dirty = Vec::new();
    for line in status_out.lines() {
        let Some((git_status, rel_path)) = parse_porcelain_line(line) else {
            continue;
        };
        let abs = root.join(&rel_path);
        let mtime = std::fs::metadata(&abs).and_then(|m| m.modified()).ok();

        let mtime_newer = match (cutoff, mtime) {
            (None, _) => true,
            (Some(ts), Some(mt)) => mt > ts,
            (Some(_), None) => git_status.contains('D'),
        };

        let fingerprint_changed = match checkpoint {
            Some(cp) if cp.git_branch.is_some() || !cp.dirty_fingerprints.is_empty() => {
                let current_fp = if git_status.contains('D') && !abs.exists() {
                    Some(FileFingerprint { size: 0, hash: 0 })
                } else {
                    fingerprint_file(&abs)
                };
                cp.dirty_fingerprints.get(&rel_path) != current_fp.as_ref()
            }
            _ => false,
        };

        if mtime_newer || fingerprint_changed {
            let modified_at = mtime.map(|mt| {
                let dt: DateTime<Utc> = mt.into();
                dt.to_rfc3339_opts(SecondsFormat::Secs, true)
            });
            dirty.push(DirtyFile {
                path: rel_path,
                git_status,
                modified_at,
            });
        }
    }

    let git_drift = checkpoint.and_then(|cp| {
        let (cur_branch, cur_head) = current_git_head(root);
        let branch_changed = cp.git_branch.is_some() && cp.git_branch != cur_branch;
        let head_changed = cp.head_sha.is_some() && cp.head_sha != cur_head;
        (branch_changed || head_changed).then(|| GitDrift {
            previous_branch: cp.git_branch.clone(),
            current_branch: cur_branch,
            previous_head: cp.head_sha.clone(),
            current_head: cur_head,
        })
    });

    let diff_summary = if dirty.is_empty() {
        String::new()
    } else {
        compact_diff_summary(root, &dirty)
    };

    GitReconciliation {
        git_available: true,
        uncheckpointed_dirty_files: dirty,
        diff_summary,
        git_drift,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git binary must exist for git reconciliation tests");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test User"]);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "initial"]);
        dir
    }

    #[test]
    fn save_creates_and_incrementally_updates_checkpoint() {
        let dir = TempDir::new().unwrap();
        let cp1 = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("auth-refactor".into()),
                goal: Some("Migrate auth to JWT".into()),
                last_agent: Some("hermes-agent".into()),
                accomplished: Some(vec![AccomplishedEntry::Step {
                    step: "Added token parser".into(),
                    files: vec!["src/auth.rs".into()],
                }]),
                vouch_status: Some(VouchStatus::Unverified),
                dead_ends: Some(vec!["HS256 fails key rotation".into()]),
                next_step: Some(NextStep {
                    file: "src/middleware.rs".into(),
                    instruction: "Wire JWT extractor".into(),
                    line_hint: Some(42),
                }),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(cp1.task_id, "auth-refactor");
        assert_eq!(cp1.status, CheckpointStatus::InProgress);
        assert!(checkpoint_path(dir.path()).is_file());
        assert!(DateTime::parse_from_rfc3339(&cp1.updated_at).is_ok());

        std::thread::sleep(Duration::from_millis(5));
        let cp2 = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                last_agent: Some("opencode".into()),
                accomplished: Some(vec![AccomplishedEntry::Text(
                    "Wired middleware in src/middleware.rs".into(),
                )]),
                vouch_status: Some(VouchStatus::Vouched),
                dead_ends: Some(vec![
                    "HS256 fails key rotation".into(),
                    "Avoid blocking mutex in async middleware".into(),
                ]),
                next_step: Some(NextStep {
                    file: "tests/auth_test.rs".into(),
                    instruction: "Add integration test".into(),
                    line_hint: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(cp2.task_id, "auth-refactor");
        assert_eq!(cp2.goal, "Migrate auth to JWT");
        assert_eq!(cp2.last_agent.as_deref(), Some("opencode"));
        assert_eq!(cp2.vouch_status, VouchStatus::Vouched);
        assert_eq!(cp2.accomplished.len(), 2);
        assert_eq!(cp2.dead_ends.len(), 2);
        assert_ne!(cp1.updated_at, cp2.updated_at);

        let loaded = load_checkpoint(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, cp2);
        assert!(clear_checkpoint(dir.path()).unwrap());
        assert!(load_checkpoint(dir.path()).unwrap().is_none());
    }

    #[test]
    fn reconcile_detects_dirty_files_newer_than_checkpoint() {
        let dir = init_git_repo();
        let cp = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                goal: Some("Update lib".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let clean = reconcile_git_state(dir.path(), Some(&cp.updated_at));
        assert!(clean.git_available);
        assert!(clean.uncheckpointed_dirty_files.is_empty());
        assert!(clean.diff_summary.is_empty());

        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn init() {}\npub fn partial() {}\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/untracked.rs"), "pub fn draft() {}\n").unwrap();

        let dirty = reconcile_git_state(dir.path(), Some(&cp.updated_at));
        assert!(dirty.git_available);
        let paths: Vec<&str> = dirty
            .uncheckpointed_dirty_files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert!(paths.contains(&"src/lib.rs"), "{dirty:?}");
        assert!(paths.contains(&"src/untracked.rs"), "{dirty:?}");
        assert!(dirty.diff_summary.contains("src/lib.rs"), "{dirty:?}");
    }

    #[test]
    fn reconcile_ignores_dirty_files_older_than_checkpoint_and_handles_no_checkpoint() {
        let dir = init_git_repo();
        fs::write(dir.path().join("src/lib.rs"), "pub fn edited_before() {}\n").unwrap();

        let no_cp = reconcile_git_state(dir.path(), None);
        assert!(no_cp.git_available);
        assert_eq!(no_cp.uncheckpointed_dirty_files.len(), 1);
        assert_eq!(no_cp.uncheckpointed_dirty_files[0].path, "src/lib.rs");

        std::thread::sleep(Duration::from_millis(20));
        let cp = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                goal: Some("Already checkpointed edit".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let reconciled = reconcile_git_state(dir.path(), Some(&cp.updated_at));
        assert!(reconciled.git_available);
        assert!(
            reconciled.uncheckpointed_dirty_files.is_empty(),
            "older dirty file should not appear as uncheckpointed: {reconciled:?}"
        );
    }

    #[test]
    fn reconcile_handles_non_git_directory_gracefully() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
        let rec = reconcile_git_state(dir.path(), None);
        assert!(!rec.git_available);
        assert!(rec.uncheckpointed_dirty_files.is_empty());
        assert!(rec.diff_summary.is_empty());
    }

    #[test]
    fn step_entries_merge_files_and_preserve_order() {
        let dir = TempDir::new().unwrap();
        save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("merge-test".into()),
                goal: Some("Merge step files".into()),
                accomplished: Some(vec![AccomplishedEntry::Step {
                    step: "Auth".into(),
                    files: vec!["src/a.rs".into()],
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        let cp = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                accomplished: Some(vec![AccomplishedEntry::Step {
                    step: "Auth".into(),
                    files: vec!["src/a.rs".into(), "src/b.rs".into()],
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cp.accomplished.len(), 1);
        assert_eq!(
            cp.accomplished[0],
            AccomplishedEntry::Step {
                step: "Auth".into(),
                files: vec!["src/a.rs".into(), "src/b.rs".into()],
            }
        );
    }

    #[test]
    fn fingerprint_detects_edit_even_when_mtime_not_newer() {
        let dir = init_git_repo();
        let file = dir.path().join("src/lib.rs");
        fs::write(&file, "pub fn v1() {}\n").unwrap();
        let cp = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                goal: Some("Edit lib".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // Simulate a coarse-mtime edit whose timestamp is forced back before updated_at.
        fs::write(&file, "pub fn v2_changed() {}\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let rec = reconcile_with_checkpoint(dir.path(), Some(&cp));
        assert_eq!(rec.uncheckpointed_dirty_files.len(), 1, "{rec:?}");
        assert_eq!(rec.uncheckpointed_dirty_files[0].path, "src/lib.rs");
    }

    #[test]
    fn untracked_files_appear_in_diff_summary_and_branch_drift_is_flagged() {
        let dir = init_git_repo();
        let cp = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                goal: Some("Feature work".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(cp.git_branch.is_some());
        assert!(cp.head_sha.is_some());

        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            dir.path().join("src/new_file.rs"),
            "pub fn a() {}\npub fn b() {}\n",
        )
        .unwrap();
        git(dir.path(), &["checkout", "-b", "feature/other"]);

        let rec = reconcile_with_checkpoint(dir.path(), Some(&cp));
        assert!(rec.diff_summary.contains("src/new_file.rs"), "{rec:?}");
        assert!(rec.diff_summary.contains("untracked"), "{rec:?}");
        let drift = rec.git_drift.expect("branch change must surface git_drift");
        assert_eq!(drift.current_branch.as_deref(), Some("feature/other"));
        assert_ne!(drift.previous_branch, drift.current_branch);
    }

    #[test]
    fn corrupt_checkpoint_is_quarantined_and_recovered() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".trace")).unwrap();
        fs::write(checkpoint_path(dir.path()), "{truncated json").unwrap();

        let outcome = load_checkpoint_or_quarantine(dir.path()).unwrap();
        assert!(outcome.checkpoint.is_none());
        assert!(outcome.quarantined_corrupt.is_some());
        assert!(!checkpoint_path(dir.path()).exists());
        let quarantined: Vec<_> = fs::read_dir(dir.path().join(".trace"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(quarantined.len(), 1);
    }

    #[test]
    fn concurrent_saves_never_corrupt_checkpoint() {
        let dir = std::sync::Arc::new(TempDir::new().unwrap());
        save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("concurrent".into()),
                goal: Some("Concurrent test".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let dir = std::sync::Arc::clone(&dir);
                std::thread::spawn(move || {
                    save_checkpoint(
                        dir.path(),
                        SaveCheckpointInput {
                            accomplished: Some(vec![AccomplishedEntry::Text(format!("step-{i}"))]),
                            dead_ends: Some(vec![format!("dead-{i}")]),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let cp = load_checkpoint(dir.path()).unwrap().unwrap();
        assert_eq!(cp.accomplished.len(), 8);
        assert_eq!(cp.dead_ends.len(), 8);
    }

    #[test]
    fn multi_task_parking_handoff_count_hunks_and_vouch_work() {
        let dir = init_git_repo();
        // Save task A with hermes, then hand off to opencode.
        save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("task-a".into()),
                goal: Some("Task A".into()),
                last_agent: Some("hermes".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let a2 = save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("task-a".into()),
                last_agent: Some("opencode".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(a2.handoff_count, 1);
        assert_eq!(a2.agents, vec!["hermes", "opencode"]);

        // Start task B -> task A is parked in .trace/checkpoints/task-a.json.
        save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("task-b".into()),
                goal: Some("Task B".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let list = list_checkpoints(dir.path()).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].task_id, "task-b");
        assert!(list[0].active);
        assert_eq!(list[1].task_id, "task-a");
        assert!(!list[1].active);

        // Switch back to task A via load_task_checkpoint.
        let switched = load_task_checkpoint(dir.path(), "task-a").unwrap();
        assert_eq!(switched.checkpoint.unwrap().task_id, "task-a");

        // Write valid Rust and vouch -> Vouched.
        fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn init() {}\npub fn ok() {}\n",
        )
        .unwrap();
        let dirty = reconcile_with_checkpoint(dir.path(), None);
        let (preview, hunks) = dirty_hunk_preview(dir.path(), &dirty.uncheckpointed_dirty_files);
        assert!(preview.contains("src/lib.rs"));
        assert!(!hunks.is_empty());

        let vouched = vouch_checkpoint(dir.path()).unwrap();
        assert_eq!(vouched.vouch_status, VouchStatus::Vouched);
        assert!(vouched.allowed);

        // Write broken syntax -> vouch fails and records dead end.
        fs::write(dir.path().join("src/lib.rs"), "pub fn broken( {\n").unwrap();
        let failed = vouch_checkpoint(dir.path()).unwrap();
        assert_eq!(failed.vouch_status, VouchStatus::Failed);
        assert!(!failed.allowed);
        assert!(failed.parse_errors >= 1);
    }
}
