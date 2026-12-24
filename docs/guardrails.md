# Active guardrails

`trace` provides opt-in active guardrails under `[guardrails]` in `.trace/config.toml`:

```toml
[guardrails]
pre_edit_gate = false
duplicate_detection = false
```

## Pre-edit safety gate (`pre_edit_gate = true`)

- When enabled, the background watcher evaluates edited files against `.architectural-rules.json` and persists the latest verdict to `.trace/guardrail_status.json`.
- MCP resource `trace://guardrails/status` exposes `{ verdict: "allow" | "warn" | "block", violations: [...], file, timestamp }`.
- MCP tool `check_edit_safe(file, proposed_change?)` evaluates a proposed edit synchronously using the same rule engine as `trace check`.
- On `block`, `trace` writes a warning to `stderr` and updates `trace://guardrails/status`.

## Duplicate detection & rename checks (`duplicate_detection = true`)

- `check_duplication(symbol_name, file?)` returns existing symbols matching case-insensitively or having high structural signature similarity (token Jaccard score + deterministic `signature_hash`).
- `check_rename(old_name, new_name?)` returns all definitions, callers, and field references (with `resolution_tier`) that would change, plus any collisions if `new_name` already exists.

## Architectural drift

- `check_architecture_drift(days = 30)` groups current rule violations by file and compares against the oldest commit in the last `days` of git history, reporting `introduced_count`, `removed_count`, and `trend` (`"worsening"`, `"improving"`, `"stable"`, or `"unavailable"` on non-git repos).
