# Shared team graph mode (Experimental)

> **Experimental & opt-in.** Disabled by default (`[shared_graph] enabled = false`). `trace` remains local-first and offline; shared team graph mode simply lets CI or a build machine publish a read-only SQLite snapshot that other developers' `trace` instances can query without re-indexing.

## Reference transport: local path / network share

The reference transport writes two files to a shared directory (local disk, NFS/SMB share, or CI artifact mount):

- `snapshot.sqlite` — consistent, portable SQLite snapshot produced via `VACUUM INTO`
- `manifest.json` — snapshot hash, timestamp (`timestamp_ms`), schema & extractor versions, project list, file/symbol counts, and optional `auth_token_hash`

### Publish a snapshot (CI / maintainer)

```bash
trace publish --to /mnt/team-graphs/my-repo --token "$TRACE_GRAPH_TOKEN"
```

### Connect a developer machine (read-only)

```bash
trace connect /mnt/team-graphs/my-repo \
  --max-staleness-secs 3600 \
  --token "$TRACE_GRAPH_TOKEN"
```

This writes `.trace/config.toml`:

```toml
[shared_graph]
enabled = true
location = "/mnt/team-graphs/my-repo"
max_staleness_secs = 3600
auth_token = "..."
```

While connected, `trace` opens `snapshot.sqlite` **read-only** (`SQLITE_OPEN_READ_ONLY`) to serve queries such as `get_task_context` without running a local re-index. If the snapshot is missing, fails token validation, or exceeds `max_staleness_secs`, `trace` logs a warning and falls back cleanly to local indexing.

### Staleness threshold

- **Default:** `3600` seconds (1 hour).
- **How staleness is checked:** `(now_ms - manifest.timestamp_ms) > max_staleness_secs * 1000`.
- **How to configure it:** pass `--max-staleness-secs <seconds>` to `trace connect`, or edit `max_staleness_secs` under `[shared_graph]` in `.trace/config.toml`.

### Tool availability in connected mode

Single-repo structural queries (`get_task_context`, `find_symbol`, `find_callers`, `find_callees`, `get_symbol_outline`, `get_imports`, `find_importers`, `find_impact`, `find_cycles`, `list_routes`, `get_repo_overview`) are served read-only from `snapshot.sqlite`. Cross-repo topology tools (`list_projects`, `find_cross_repo_callers`, `get_cross_repo_impact`) require a local daemon with `.trace/topology.sqlite` and return an explicit error while connected.

### Disconnect (revert to local-only)

```bash
trace disconnect
```

## Extensible transports

The snapshot format (`snapshot.sqlite` + `manifest.json`) is transport-agnostic. Teams can sync the snapshot directory using:

- **S3-compatible object stores** (e.g. `aws s3 sync` / `rclone` in CI and a local mirror directory)
- **git-lfs** (tracking `snapshot.sqlite` inside a dedicated artifacts branch or repo)
