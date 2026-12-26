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

Single-repo structural queries (`get_task_context`, `find_symbol`, `find_callers`, `find_callees`, `get_symbol_outline`, `get_imports`, `find_importers`, `find_impact`, `find_cycles`, `list_routes`, `get_repo_overview`) are served read-only from `snapshot.sqlite`.

When the publisher also has `.trace/topology.sqlite`, `trace publish` bundles it as `topology.sqlite` inside the snapshot directory and sets `"has_topology": true` in `manifest.json`. Connected instances can then call `list_projects`, `find_cross_repo_callers`, and `get_cross_repo_impact` read-only **without re-indexing**. If no `topology.sqlite` is bundled, those tools return an explicit error directing the user to run `trace disconnect`.

### Role-scoped views (no IAM)

Set `role` under `[shared_graph]` in `.trace/config.toml` to reweight `get_task_context` for your workflow (filtering/ranking only — no access control):

- `engineer` *(default)* — unchanged ranking
- `reviewer` — boosts files modified in `git diff --name-only`
- `security` — boosts auth, token, secret, crypto, permission, and session symbols

### Publish-on-CI recipe (GitHub Actions)

```yaml
name: publish-trace-snapshot
on:
  push:
    branches: [main]
jobs:
  publish:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install trace
        run: curl -fsSL https://raw.githubusercontent.com/ayoubzulfiqar/trace/main/install.sh | sh
      - name: Publish snapshot
        env:
          TRACE_GRAPH_TOKEN: ${{ secrets.TRACE_GRAPH_TOKEN }}
        run: |
          trace scan --root .
          trace publish --to ./trace-snapshot --token "$TRACE_GRAPH_TOKEN"
      - name: Upload artifact
        uses: actions/upload-artifact@v4
        with:
          name: trace-snapshot
          path: ./trace-snapshot/
```

Teams using S3-compatible storage can replace the final step with `aws s3 sync ./trace-snapshot/ s3://my-bucket/trace-snapshot/`.

### Disconnect (revert to local-only)

```bash
trace disconnect
```

## Extensible transports

The snapshot format (`snapshot.sqlite` + `manifest.json`) is transport-agnostic. Teams can sync the snapshot directory using:

- **S3-compatible object stores** (e.g. `aws s3 sync` / `rclone` in CI and a local mirror directory)
- **git-lfs** (tracking `snapshot.sqlite` inside a dedicated artifacts branch or repo)
