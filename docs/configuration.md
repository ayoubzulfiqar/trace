# Configuration

trace works with no configuration at all. This page is for when you want to change something: settings, ignore rules, where data lives, and how to tune it for a very large repository.

[Documentation index](README.md) · [How it works](concepts.md) · [CLI reference](cli.md) · [Troubleshooting](troubleshooting.md)

## Contents

1. [Project files](#1-project-files)
2. [Environment variables](#2-environment-variables)
3. [Controlling what is indexed](#3-controlling-what-is-indexed)
4. [Where trace stores data](#4-where-trace-stores-data)
5. [Installer options](#5-installer-options)
6. [Tuning for large repositories](#6-tuning-for-large-repositories)
7. [Monorepos](#7-monorepos)
8. [Uninstalling](#8-uninstalling)

---

## 1. Project files

Everything trace reads from your project, in one table:

| File | Purpose | Commit it? |
|---|---|---|
| `.architectural-rules.json` / `.yaml` / `.yml` | [Architectural rules](rules.md) | Yes |
| `trace.toml` | Rules as `[[rules]]`, and a marker for the project root | Yes |
| `.traceignore` | Extra paths to leave out of the index | Yes |
| `docs/decisions/*.md` | [Decision records](decisions.md) | Yes |
| `.trace/` | Index cache, session history, lock files | No — git-ignored automatically |

An empty `trace.toml` is a valid way to say "the project starts here", which is useful when the repository root is not where you want trace to work.

## 2. Environment variables

| Variable | Default | What it does |
|---|---|---|
| `TRACE_ROOT` | discovered | The project root, when the working directory cannot be trusted |
| `TRACE_REFRESH_MS` | `1500` | How stale the index may be before a query refreshes it |
| `TRACE_WATCH_MS` | `5000` | Daemon background watcher interval while clients are connected (`0` disables) |
| `TRACE_HOME` | `~/.trace` | Where sockets, logs and the agent registry live |
| `TRACE_NO_DAEMON` | unset | Any non-empty value except `0` makes `trace serve` serve in-process |
| `TRACE_ALLOW_BROAD_ROOT` | unset | Set to `1` to allow indexing a home directory or `/` |

In an agent's configuration they go in the server entry's `env`:

```json
{
  "mcpServers": {
    "trace": {
      "command": "/usr/local/bin/trace",
      "args": ["serve"],
      "env": { "TRACE_ROOT": "/home/me/code/app", "TRACE_REFRESH_MS": "5000" }
    }
  }
}
```

**`TRACE_REFRESH_MS` in practice.** Lower means fresher answers and more `stat` calls; higher means fewer checks. `1500` suits editing by hand. On a repository of hundreds of thousands of files, `5000`–`10000` reduces the background work without an agent ever noticing. `0` refreshes before every single query.

## 3. Controlling what is indexed

trace already skips the obvious: anything `.gitignore` excludes, hidden directories, dependency and tool directories, build output, files over 2 MB and binaries. The full list is in [How it works](concepts.md#6-what-gets-skipped).

To exclude more, add `.traceignore` in the project root. It uses gitignore syntax and applies only to trace:

```gitignore
# Vendored code we never touch
third_party/
# Huge generated clients
src/generated/**
# Snapshots that are data, not code
tests/__snapshots__/
```

`.ignore` works too, for tools that share it (ripgrep, fd).

**To index something normally skipped**, un-ignore it:

```gitignore
!src/generated/api-types.ts
```

Note that `.gitignore` still wins for anything git ignores — un-ignore it there as well if you really want it indexed.

**Why exclude anything?** Generated code inflates the call graph and makes `find_callers` noisy. Excluding a 40,000-line generated client usually makes answers better, not just faster.

## 4. Where trace stores data

**In the project** — `<root>/.trace/`:

| File | Contents | Safe to delete |
|---|---|---|
| `trace.db` | Per-project index cache, `scip_edges`, `bm25` FTS5, `symbol_embeddings`, `symbol_usefulness`, `symbol_test_coverage`, `file_churn`, `trace_telemetry` (schema v5), sessions, touched files, events | Yes — costs a re-index, loses history |
| `trace.db-wal`, `trace.db-shm` | SQLite write-ahead log | Yes, when trace is not running |
| `topology.sqlite` | Cross-repo topology index (opt-in via `[topology] enabled = true`) | Yes — rebuild anytime with `trace topology scan` |
| `topology.json` | Registered projects for cross-repo topology | Commit if shared by the team |
| `config.toml` | Optional feature flags (`[topology]`, `[scip]`, `[shared_graph]`, `[retrieval]`, `[guardrails]`, `[infra]`, `[risk]`, `[telemetry]`) | Optional (all flags default to `false`) |
| `guardrail_status.json` | Latest pre-edit / watcher architectural rule verdict (`trace://guardrails/status`) | Yes |
| `models/` | Local embedding backend cache metadata (when `[retrieval] embeddings = true`) | Yes — rebuilt by `trace embeddings build` |
| `adr.lock` | Serialises decision numbering | Yes |
| `.gitignore` | Written by trace so the directory is never committed | Keep |

### Feature flags (`.trace/config.toml`)

All optional capabilities default to `false` and run strictly locally (no cloud calls, no API keys, no remote telemetry):

```toml
[topology]
enabled = false

[scip]
enabled = false
# Note: SCIP ingestion is manual-only (`trace scip ingest <path> --lang <lang>`).
# The daemon watcher re-merges persisted `scip_edges` on refresh but does NOT
# automatically re-run external SCIP indexers on file edits.
# Repeated ingests replace `scip_edges` for that language idempotently.
# Optional per-language overrides:
# [scip.indexer_command]
# typescript = "scip-typescript index"
# python = "scip-python index ."

[shared_graph]
enabled = false
# location = "/mnt/team-graphs/my-repo"
# max_staleness_secs = 3600
# auth_token = "shared-secret"

[retrieval]
# FTS5 BM25 + graph (+ optional semantic/learned) RRF fusion in `get_task_context`.
# Offline: uses built-in SQLite FTS5 only when `embeddings = false`.
hybrid = false
# Local 256-dim dense-vector similarity (`local-subword-v1`, zero network access,
# metadata cached under `.trace/models/`). Run `trace embeddings build` to precompute.
embeddings = false
# Embedding backend selector: "subword" (default) or "neural" (opt-in bge-small-en-v1.5
# cached under `.trace/models/bge-small-en-v1.5/`; never calls remote APIs at query time).
embeddings_backend = "subword"
# Bounded co-access usefulness boost (capped at 0.05) from `symbol_usefulness`.
# Reset anytime with `trace usefulness reset`.
learned_ranking = false

[guardrails]
# Evaluate edited files against architectural rules inside the daemon watcher
# and persist verdicts to `trace://guardrails/status`.
pre_edit_gate = false
# Enable `check_duplication` / `check_rename` structural similarity checks.
duplicate_detection = false

[infra]
# Index Dockerfile, Kubernetes YAML, Terraform links, CI pipelines, and
# OpenAPI/GraphQL schemas (local lightweight parsers, no external services).
enabled = false

[risk]
# Enable heuristic test-coverage associations, 90-day local git churn,
# `assess_change_risk`, `compare_branches`, and `risk_summary` in `get_task_context`.
enabled = false

[telemetry]
# Record rolling per-tool MCP latency, token size, and error stats (last 10,000 rows)
# inside local `.trace/trace.db` only. Never phones home.
enabled = false
```

### Offline behavior of embeddings

When `[retrieval] embeddings = true`, `trace` currently ships `local-subword-v1`, a **hashing-based encoder** (signed random projection over tokens, stems, and character 3-grams with a small static synonym list), **not** a neural embedding model. It avoids bundling `candle`/`fastembed-rs` and ONNX weights so builds stay offline and startup stays fast, with index metadata cached under `.trace/models/` after running `trace embeddings build`.

> **Known limitation (`[retrieval] embeddings`):** Because `local-subword-v1` is hashing-based rather than neural, it captures lexical/morphological overlap better than BM25 and bridges a small fixed set of keywords, but **does not capture open-ended conceptual similarity**. Queries phrased with concepts outside that fixed synonym list may still miss the target symbol.
>
> **Payload trade-off:** Running `[retrieval] hybrid = true` with `embeddings = true` also appends up to 8 semantic `PartialMatch` candidates on every query. On the 20-task benchmark (`./scripts/bench_discovery.sh --combined`, top-7 signals), total MCP payload is `20,345` (`13.5% smaller` than baseline), with two dense tasks exceeding `1,500` tokens (`refactor require_auth`: `1,534`; `fix cancel_order`: `1,793`). With `embeddings = false` (`--new-signals`), all 20 tasks fit under `1,500` (`max = 1,486`, `29.8% smaller`).

If `[retrieval] embeddings = false`, `get_task_context` skips the semantic signal entirely and uses BM25 + graph (plus optional learned usefulness).

#### Opt-in neural backend status (`embeddings_backend = "neural"`)

Neural embeddings are gated behind the Cargo feature `neural-embeddings` in `Cargo.toml`:

- **Default build (`cargo build --release`):** Ships `local-subword-v1` only. No ONNX runtime is compiled in, binary size is unchanged, and requesting `embeddings_backend = "neural"` returns a clear error from `validate_embedding_backend` telling the user to rebuild with `--features neural-embeddings`.
- **Neural build (`cargo build --release --features neural-embeddings`):** Feature gate reserved for linking `dep:fastembed` + `bge-small-en-v1.5` (~10 MB+ larger binary; first enable downloads weights into `.trace/models/bge-small-en-v1.5/`, subsequent runs offline). Note: `fastembed` is not yet in `Cargo.lock` so offline builds keep compiling cleanly without crates.io access.
- **CI matrix recommendation:** Build both default (`cargo test`) and neural (`cargo test --features neural-embeddings`) in separate jobs once `dep:fastembed` is wired in. Target ≥ 7/8 on the wording-mismatch fixture is **not yet measured**.

> `neural-embeddings` requires `cargo fetch` with network access on first build. On offline machines, the feature cannot be compiled until the `fastembed` dependency is cached. The default build (no feature) has no network requirement.

### Migration guide

All feature flags above default to **`false`**. Existing installations continue to work without creating `.trace/config.toml` or changing any MCP client configuration.

- Existing single-repo `.trace/trace.db` databases are upgraded **idempotently in place** to **schema version 5** (`PRAGMA user_version = 5`), adding `bm25` (FTS5), `symbol_embeddings`, `symbol_usefulness`, `symbol_test_coverage`, `file_churn`, and `trace_telemetry` alongside `scip_edges` (v4). None of the existing tables or rows are modified or dropped.
- Cross-repo topology remains in a **separate** file at `.trace/topology.sqlite` so multi-repo scans never mix into or overwrite any project's session history, checkpoints, or decisions.
- **Back up single-repo state:** copy `.trace/trace.db` (while `trace` is stopped, or via `sqlite3 .trace/trace.db ".backup backup.db"`).
- **Reset only topology:** `rm -f .trace/topology.sqlite .trace/topology.sqlite-wal .trace/topology.sqlite-shm && trace topology scan`.
- **Reset single-repo index cache without losing history:** `trace scan --reset`.
- **Disable any new capability:** set its flag back to `false` (or remove the section) in `.trace/config.toml`. Existing tools keep their original signatures and default responses.

**In your home directory** — `$TRACE_HOME`, default `~/.trace/`:

| Path | Contents |
|---|---|
| `project-<id>/daemon-<version>.sock` | The daemon's socket for one project |
| `project-<id>/daemon-<version>.lock` | Single-instance lock holding the daemon's PID |
| `project-<id>/daemon.log` | Daemon log, rotated past 5 MB |
| `discovery.json` | Binary path and the agents `trace setup` configured |

The directories are created with owner-only permissions. Sockets are per user and per version, so two users, or two trace versions, never share a daemon.

Decision records live in your repository as ordinary Markdown, not in any of this.

## 5. Installer options

The install script takes its settings from the environment:

| Variable | Default | Effect |
|---|---|---|
| `TRACE_VERSION` | latest | Install a specific release, e.g. `3.0.1` |
| `TRACE_INSTALL_DIR` | `/usr/local/bin`, else `~/.local/bin` | Where the binary goes |
| `TRACE_PACKAGE=1` | unset | On Linux, install the native `.deb`/`.rpm`/`.pkg.tar.zst` instead of a portable binary |
| `TRACE_NO_SETUP=1` | unset | Do not run `trace setup` afterwards |

```bash
curl -fsSL https://raw.githubusercontent.com/ayoubzulfiqar/trace/main/install.sh \
  | TRACE_VERSION=3.0.1 TRACE_INSTALL_DIR=$HOME/bin TRACE_NO_SETUP=1 sh
```

Every download is checked against the release's SHA-256 checksum before it is installed.

The native packages additionally install the man page, shell completions for bash, zsh and fish, and the documentation under `/usr/share/doc/trace/`.

## 6. Tuning for large repositories

trace is built for repositories in the hundreds of thousands of files; a refresh on a 23,000-file project takes about 60 ms when nothing has changed. If you are working at that size:

| Step | Why |
|---|---|
| Raise `TRACE_REFRESH_MS` to `5000` | Fewer freshness checks, still fresher than you can type |
| Exclude generated code in `.traceignore` | Smaller, sharper call graph |
| `trace service install` | The daemon stays warm across reboots, so the first query of the day is instant |
| Warm the index once with `trace scan` after cloning | Moves the first full parse out of your agent's first request |

Memory scales with the number of symbols and call edges, not with repository size on disk. If it ever matters, `trace scan --json` tells you the exact counts.

## 7. Monorepos

One index per project root, and the root is normally the repository root — so a monorepo is one index, and cross-package `find_callers` works as you would hope. That is usually what you want.

Split it only if the repository is unusually large or the packages are genuinely unrelated: put a `trace.toml` in each package directory and point each agent entry at it.

```json
{
  "mcpServers": {
    "trace-api": { "command": "/usr/local/bin/trace", "args": ["serve", "/repo/services/api"] },
    "trace-web": { "command": "/usr/local/bin/trace", "args": ["serve", "/repo/apps/web"] }
  }
}
```

Each gets its own index, daemon, rules, decisions and history — and calls that cross the boundary become invisible, which is the cost of splitting.

## 8. Uninstalling

```bash
trace setup --remove          # unregister from every agent
trace service uninstall       # if you installed a service (per project)
```

Then remove the binary (`rm "$(command -v trace)"`, or your package manager), and the state you no longer want:

```bash
rm -rf ~/.trace               # sockets, logs, agent registry
rm -rf /path/to/project/.trace  # one project's index and history
```

Your rules, decisions and `trace.toml` are ordinary repository files; they stay unless you delete them.
