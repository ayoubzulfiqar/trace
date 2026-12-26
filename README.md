<p align="center">
  <img src="public/trace-logo.svg" alt="trace — Architectural Memory Engine" width="520" />
</p>

<p align="center">
  <strong>Local code intelligence, architectural guardrails, and cross-agent memory over MCP.</strong>
</p>

<p align="center">
  <a href="#quick-start">Quick Start</a> ·
  <a href="#what-trace-provides">Capabilities</a> ·
  <a href="#mcp-tools-resources-and-prompts">MCP Reference</a> ·
  <a href="#cli-commands">CLI</a> ·
  <a href="#install">Install</a> ·
  <a href="docs/README.md">Docs</a>
</p>

---

<img src="public/trace-mascot.png" alt="Trace Architect Owl Mascot" width="132" align="right" />

AI coding agents spend too much time grepping across files, miss indirect callers, violate module boundaries, and lose track of completed work when sessions hit context limits or switch tools.

**trace** runs locally on your repository and indexes your codebase into SQLite using Tree-sitter. Over the Model Context Protocol (MCP) or the CLI, agents query symbols, call graphs, blast radius, and dependency cycles in microseconds, check plans against your architectural rules before writing code, read recorded decisions, and resume interrupted multi-agent tasks with git-verified checkpoints.

No cloud service, no API keys, and your source code stays on disk.

<br clear="right" />

## Quick Start

Install the binary and wire up your agents in one step:

```sh
curl -fsSL https://raw.githubusercontent.com/ayoubzulfiqar/trace/main/install.sh | sh
```

Or build from source with Rust 1.90+:

```sh
cargo install --locked --git https://github.com/ayoubzulfiqar/trace
```

Initialize `.trace/` in any project, scaffold rule templates, and register your installed MCP clients:

```sh
cd /path/to/your/repo
trace init
trace setup
```

Optional: install companion rules and `AGENTS.md` instructions so agents automatically consult `trace` before and after edits:

```sh
trace setup --project-rules --root .
```

Restart your agent or IDE and ask a structural question (for example: *"Find every caller of `verify_token` and check what breaks if its signature changes"*).

---

## What's new

Recent additions close the gap with centralized code-graph services while keeping `trace` local-first, offline, and opt-in:

- **`get_task_context` orchestration tool** — One MCP call replaces a chain of sequential discovery calls: extracts candidate symbols and paths lexically, gathers definitions, callers, callees, importers, type/field references (`field_reference`), and optional cross-repo callers when topology is enabled, ranks graph evidence ahead of same-file priors, and returns a compact token-bounded payload (paired with the `explain_task_context` prompt).
- **Cross-repo topology (`[topology] enabled = true`)** — Register sibling repositories in `.trace/topology.json`, run `trace topology init` and `trace topology scan` to populate a shared `.trace/topology.sqlite` (keeping each repo's own `.trace/trace.db`), resolve manifest-based dependency edges (`package.json`, `go.mod`, `Cargo.toml`, `pyproject.toml`, marked `confidence = "manifest_only"`), and query `list_projects`, `find_cross_repo_callers`, and `get_cross_repo_impact`. See [docs/topology.md](docs/topology.md).
- **SCIP ingestion (`[scip] enabled = true`, TS/Python pilot)** — Decodes `.scip` indexes via the official `scip` Rust crate (no hand-rolled protobuf parser), merges compiler-verified edges with `resolution_tier = "scip_resolved"` into SQLite schema v4 (`scip_edges`, idempotent replace per language; manual-only via `trace scip ingest`), and ships a per-language indexer registry that skips missing indexers cleanly while leaving Tree-sitter edges intact. Propagates `resolution_tier` additively across `find_callers`, `find_callees`, `get_task_context`, `find_cross_repo_callers`, and `get_cross_repo_impact`.
- **Language plugin registry + Terraform (HCL)** — All 18 original languages now run through the unified `LanguagePlugin` registry in `src/lang_plugin.rs`, with **Terraform / HCL** (`.tf`, `.tfvars`, `.hcl`) added as the 19th language. See [docs/adding-a-language.md](docs/adding-a-language.md).
- **Shared team graph mode (experimental, `[shared_graph] enabled = false`)** — Publish portable read-only SQLite snapshots (`trace publish --to <dir>`) and connect developer machines (`trace connect <location>` / `trace disconnect`) with optional shared-token auth and staleness fallback (`max_staleness_secs`, default `3600`s) to local indexing. See [docs/shared-graph.md](docs/shared-graph.md).
- **Hybrid retrieval (`[retrieval]`, all `false` by default)** — SQLite FTS5 `bm25` index fused with graph score via Reciprocal Rank Fusion (RRF), optional offline 256-dim dense-vector similarity (`local-subword-v1`, cached under `.trace/models/`, `trace embeddings build`), and optional bounded co-access usefulness boost (`symbol_usefulness`, capped at `0.05`, reset via `trace usefulness reset`). Adds optional `retrieval_signals` to `get_task_context` entries when `hybrid = true`.
- **Active guardrails (`[guardrails]`)** — Pre-edit safety gate (`pre_edit_gate = true`) persisting watcher verdicts to `trace://guardrails/status`, synchronous `check_edit_safe`, duplicate/similarity detection (`check_duplication`), rename collision check (`check_rename`), and git-backed drift trends (`check_architecture_drift`). See [docs/guardrails.md](docs/guardrails.md).
- **Infrastructure & config awareness (`[infra] enabled = true`)** — Lightweight offline parsers for `Dockerfile`, Kubernetes YAML, Terraform `provisions` edges, CI/CD pipelines, and OpenAPI/GraphQL schemas with `exposes`, `mounts`, `depends_on`, `provisions`, and `routes_to` edges. Adds `list_infra`, `get_infra_impact`, `find_service_endpoint`, and keyword-gated inclusion in `get_task_context`. See [docs/infra.md](docs/infra.md).
- **Risk scoring & branch diff (`[risk] enabled = true`)** — Convention-based `symbol_test_coverage`, 90-day local `file_churn`, `assess_change_risk`, offline `compare_branches(base, head)`, and additive `risk_summary` on `get_task_context`. See [docs/risk.md](docs/risk.md).
- **Developer experience (`trace bench`, `audit_config`, local telemetry)** — Built-in `trace bench` (and `--fixture <path>` reading `.trace/bench_tasks.json`), `audit_config` / `trace audit-config` for agent-config drift checks, and opt-in local rolling `trace_telemetry` (`[telemetry] enabled = true`, last 10,000 rows, never phones home) queried via `analyze_perf(slowest?)`. See [docs/benchmarking.md](docs/benchmarking.md).

### Benchmark evidence (`get_task_context`)

Reproduce locally with `./scripts/bench_discovery.sh` (synthetic **6-package, 16-file, 2,739 LOC** fixture, **20 realistic change tasks** including renames, field additions, bug fixes, and refactors):

| Configuration | Ground-truth recall | MCP calls | MCP payload tokens | Sim. discovery-turn tokens |
|---|---:|---:|---:|---:|
| Individual tools baseline (`find_symbol`, `find_callers`, `find_callees`, `find_importers`, `find_impact`, `get_symbol_outline`) | — | `120` | `23,531` | `83,530` |
| `get_task_context` (before ranking fix) | `37/63` (`58.7%`) | `20` | `42,408` (`80.2% larger`) | `76,543` (`8.4% smaller`) |
| `get_task_context` (after ranking fix, cap=3) | `55/63` (`87.3%`) | `20` | `9,902` (`57.9% smaller`) | `23,340` (`72.1% smaller`) |
| `get_task_context` (budget-aware cap=5, headroom) | `56/63` (`88.9%`) | `20` | `12,306` (`47.7% smaller`) | `24,558` (`70.6% smaller`) |
| `get_task_context` (+ `field_reference` tracking) | `62/63` (`98.4%`) | `20` | `13,058` (`44.5% smaller`) | `19,353` (`76.8% smaller`) |
| **`get_task_context` (default, headroom cap=6)** | **`63/63` (`100.0%`)** | **`20`** | **`14,262` (`39.4% smaller`, avg `713` / max `1,374`)** | **`19,443` (`76.7% smaller`)** |
| `get_task_context` (`[retrieval] hybrid = true`, top-7 signals) | `63/63` (`100.0%`) | `20` | `16,520` (`29.8% smaller`, max `1,486`) | `21,701` (`74.0% smaller`) |
| `get_task_context` (`hybrid = true, embeddings = true`, top-7 signals) | `63/63` (`100.0%`) | `20` | `20,345` (`13.5% smaller`, max `1,793`*) | `25,526` (`69.4% smaller`) |

\* Reproduce with `./scripts/bench_discovery.sh --combined`: on the 20-task fixture, 2/20 dense tasks exceed `1,500` tokens (`refactor require_auth`: `1,534`; `fix cancel_order`: `1,793`) because enabling `embeddings = true` also expands up to 8 semantic `PartialMatch` candidates. On the separate **6-task / 8-target wording-mismatch fixture** (`./scripts/bench_discovery.sh --semantic`), recall rises from **`1/8` (`12.5%`)** (`hybrid = true, embeddings = false`) to **`6/8` (`75.0%`)** (`hybrid = true, embeddings = true`; `4,007` total / `881` max MCP tokens). See [docs/configuration.md](docs/configuration.md#offline-behavior-of-embeddings) for the hashing-based encoder limitation and trade-off.

**Isolated real-agent check (OpenCode v2.6.7 + JSON-RPC tee wrapper):** On all 3/4 tasks where OpenCode reached `trace`, it called `get_task_context` once (`686`, `1,139`, and `672` MCP tokens) and made **`0` follow-up `Read` calls**. Note that OpenCode's own built-in preamble adds ~102k tokens per step, so `76.7% smaller` reflects **simulated discovery-layer tokens** (request + MCP response + `±6`-line snippet reads vs. full-file reads), and `39.4% smaller` is the directly measured MCP payload reduction — not an end-to-end billed-API-token guarantee. Full breakdown: [docs/tools.md#simulation-vs-measured](docs/tools.md#simulation-vs-measured).

**Real-repo benchmark (`benchmarks/`, 20 tasks each across 3 OSS repos; audited Zod ground truth at `43ef188`):** `spf13/cobra` (Go): **97.8% recall (44/45)**; `pallets/flask` (Python): **89.5% recall (34/38)**; `colinhacks/zod` (TypeScript): **75.8% (25/33) Tree-sitter-only** vs. **81.8% (27/33) SCIP-enabled** (`90,163` `scip_resolved` edges). Two of three languages meet ≥ 85%; Zod is 3.2 pp shy. See [docs/benchmarking.md](docs/benchmarking.md) and [docs/scip.md](docs/scip.md#zod-typescript-scip-findings) for exact breakdowns and baseline framing.

> **Database note:** Per-project state remains in `.trace/trace.db` for backward compatibility, while cross-repo topology lives separately in `.trace/topology.sqlite`. See [docs/configuration.md](docs/configuration.md#4-where-trace-stores-data) for backup and reset instructions.

---

## What trace Provides

### 1. Structural Code Intelligence

Instead of scanning text with regexes, agents query pre-indexed AST definitions, imports, routes, call edges, and type/field references across **19 languages**:

- **Fast navigation:** Jump straight to file/line ranges via `get_symbol_outline`, `find_symbol`, `find_callers`, `find_callees`, `get_imports`, `find_importers`, and `list_routes`.
- **Change impact & cycle analysis:** Compute transitive reverse callers across the call graph with `find_impact`, detect circular module dependencies with `find_cycles`, and inspect repository language/directory topology with `get_repo_overview`.

### 2. Architectural Guardrails & Rules

Define boundaries once in `.architectural-rules.json` (or `.architectural-rules.yaml` / `trace.toml`) and enforce them inside agent workflows and CI:

- **Pre-edit plan verification:** Agents call `eval_plan` against candidate files and planned changes before touching code.
- **Rich rule types:** Enforce `forbidden_imports`, `required_imports`, `forbidden_symbols`, `frozen` paths, `allowed_importers` (module encapsulation), `max_lines` / `max_symbols` complexity limits, `forbid_cycles`, and regex-based `forbidden_patterns`.
- **Rule discovery & enforcement:** `trace init` automatically generates starter rules into `.architectural-rules.json` from detected repository boundaries, and `trace check` (with `--strict`, `--cycles`, `--vouch`) enforces them locally, in git hooks, or in CI.

### 3. Decisions, Session Memory & Cross-Agent Checkpoints

- **Architectural Decision Records (ADRs):** Record and query rationale (`record_decision`, `search_decisions`) stored as version-controlled Markdown files under `docs/decisions/` (or `docs/adr/`) so future sessions know *why* a design exists.
- **Cross-agent volatile checkpoints (`trace_checkpoint`):** Agents save scoped execution plans, completed/remaining items, modified file lists, and open questions to `.trace/checkpoint.json` and `.trace/checkpoints/<scope>.json`.
- **Git lockout & stale-state reconciliation:** If commits or manual edits occur between agent turns, `trace` flags modified checkpoints as locked out, generates unified git hunk/symbol diffs, and lets a human or agent clear the lock with `vouch` (`trace checkpoint vouch` or `trace_checkpoint(action="vouch")`).
- **Persistent session history:** Record what changed and why (`record_session`), browse recent repository activity (`get_recent_history`, `get_file_history`), and prune old entries with `trace history prune`.

---

## Benchmarks

Query performance measured on a synthetic **5,000-file / 200,000-symbol / 1,000,000-call-edge** corpus (`trace v2.6.9` vs `v2.7.0+` in-memory index engine):

| Query | v2.6.9 | v2.7.0+ | Speedup |
| :--- | :--- | :--- | :--- |
| `find_callees` | 135 ms | 3.7 µs | **36,000×** |
| `find_callers` | 9.7 ms | 73 µs | **130×** |
| Symbol miss (lookup non-existent name) | 6.5 ms | 52 ns | **125,000×** |
| Exact `definitions` lookup | 4.5 ms | 1.6 µs | **2,800×** |
| Qualified `Type::method` lookup | 47.8 ms | 2.2 ms | **21×** |
| Fuzzy symbol search | 34.7 ms | 5.4 ms | **6×** |
| Substring symbol search | 27.5 ms | 4.4 ms | **6×** |
| Exact symbol search | 28.8 ms | 7.0 ms | **4×** |

Indexing throughput on a **23,000-file / 800 MB** repository (12 CPU cores):

| Phase | Time |
| :--- | :--- |
| Cold initial index | ~17 s |
| Warm startup reload | ~1 s |
| Incremental refresh (`scan_incremental`) | ~60 ms |

---

## Supported Languages (18)

`trace` extracts symbols, calls, imports, and HTTP/framework routes using Tree-sitter parsers for:

| Compiled | Systems & JVM | Scripting & Web |
| :--- | :--- | :--- |
| **Rust**, **Go**, **Swift** | **C**, **C++**, **C#** | **TypeScript**, **TSX**, **JavaScript** |
| **Dart**, **Elixir** | **Java**, **Kotlin**, **Scala** | **Python**, **Ruby**, **PHP**, **Lua** |

See [Concepts — Supported Languages](docs/concepts.md#5-supported-languages) for parser and extraction details.

---

## MCP Tools, Resources, and Prompts

`trace serve` exposes **20 MCP tools**, **5 live MCP resources**, and **3 prompt templates** across MCP protocol versions `2025-11-25`, `2025-06-18`, `2025-03-26`, and `2024-11-05`.

### Tools (20)

| Category | Tool | Purpose |
| :--- | :--- | :--- |
| **Find Code (10)** | `get_symbol_outline` | List all classes, functions, structs, and methods in a file |
| | `find_symbol` | Search symbols by exact, qualified, substring, or fuzzy match |
| | `find_callers` | Find every call site referencing a symbol |
| | `find_callees` | List symbols called by a given function or method |
| | `get_imports` | Inspect outgoing imports from a file |
| | `find_importers` | Find all files importing a module or path |
| | `list_routes` | Discover HTTP/API routes extracted from source files |
| | `find_impact` | Compute transitive callers and affected files before modifying a symbol |
| | `find_cycles` | Detect circular dependency chains across modules/files |
| | `get_repo_overview` | Summarize file counts, languages, symbols, routes, and key directories |
| **Guardrails (2)** | `eval_plan` | Validate candidate files and actions against your architectural rules |
| | `list_rules` | Inspect active rules, frozen paths, and cycle constraints |
| **Decisions (2)** | `search_decisions` | Full-text search across recorded ADRs in `docs/decisions/` / `docs/adr/` |
| | `record_decision` | Write a new dated Architecture Decision Record |
| **Checkpoints & Memory (4)** | `trace_checkpoint` | Save, resume, list, complete, or vouch cross-agent execution state |
| | `record_session` | Store persistent session summaries, touched files, and notes |
| | `get_recent_history` | Read recent recorded sessions across the project |
| | `get_file_history` | Retrieve prior session context tied to a specific file |
| **Index (2)** | `scan_incremental` | Re-parse only files changed since the last scan |
| | `scan_repo` | Perform a full parallel re-index of the repository |

### MCP Resources (5) & Prompts (3)

| Type | Identifier | Description |
| :--- | :--- | :--- |
| **Resource** | `trace://checkpoint` | Current active checkpoint state, progress, and lockout warnings |
| **Resource** | `trace://rules` | Parsed active rules configuration |
| **Resource** | `trace://routes` | Indexed route map across the codebase |
| **Resource** | `trace://overview` | High-level codebase architecture summary |
| **Resource** | `trace://decisions` | Index of recorded architectural decisions |
| **Prompt** | `resume-handoff` | Guided workflow to pick up an interrupted task from `trace_checkpoint` |
| **Prompt** | `plan-change` | Guided workflow combining impact analysis, ADRs, and `eval_plan` |
| **Prompt** | `architecture-audit` | Guided audit of cycles, oversized files, and boundary rules |

For full parameter schemas and response examples, see [docs/tools.md](docs/tools.md).

---

## CLI Commands

| Command | Description |
| :--- | :--- |
| `trace init` | Initialize `.trace/` directory, starter rule files, and gitignore defaults |
| `trace status` | Display index health, counts, active checkpoint status, and background daemon state |
| `trace scan` | Index or re-scan the repository (`--full` to rebuild from scratch) |
| `trace check` | Evaluate rules (`--strict` on warnings, `--cycles` for dependency cycles, `--vouch` to verify/clear) |
| `trace doctor` | Run diagnostics on `.trace/`, SQLite integrity, rule syntax, and agent registrations |
| `trace checkpoint` | Manage handoffs from the terminal: `status`, `list`, `vouch`, or `clear` |
| `trace history prune` | Prune old checkpoint history and stale session records |
| `trace setup` | Auto-configure MCP entries (`--root`, `--project-rules`, `--dry-run`, `--remove`) |
| `trace list-agents` | Show detected AI clients and current MCP configuration status |
| `trace service` | Manage the per-project background watcher service (`install`, `uninstall`, `status`) |
| `trace serve` | Run the stdio MCP server for an AI client |
| `trace daemon` | Start the standalone background file-watching indexer daemon |
| `trace completions` | Generate shell completions (`bash`, `zsh`, `fish`, `powershell`, `elvish`) |
| `trace man` | Print the generated manual page |

Full flag reference and exit codes: [docs/cli.md](docs/cli.md).

---

## Install

### Installer Script (Linux & macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/ayoubzulfiqar/trace/main/install.sh | sh
```

See [docs/configuration.md](docs/configuration.md#5-installer-options) for `TRACE_VERSION`, `TRACE_INSTALL_DIR`, `TRACE_PACKAGE`, and `TRACE_NO_SETUP`.

### Linux Packages (v3.0.1)

```sh
# Debian / Ubuntu
sudo apt install ./trace_3.0.1-1_amd64.deb

# Fedora / RHEL / openSUSE
sudo dnf install ./trace-3.0.1-1.x86_64.rpm

# Arch Linux
sudo pacman -U trace-3.0.1-1-x86_64.pkg.tar.zst
```

### Cargo / From Source

```sh
cargo install --locked --git https://github.com/ayoubzulfiqar/trace
```

---

## Supported Agents (9)

`trace setup` automatically configures MCP server registration for:

- **Claude Code** & **Claude Desktop**
- **Cursor** & **Windsurf**
- **Gemini CLI** & **VS Code**
- **OpenCode**, **Codex CLI**, & **Hermes Agent**

Use `trace setup --project-rules` to write agent rule snippets and `AGENTS.md` guidance directly into a repository. Details in [docs/agents.md](docs/agents.md).

---

## Documentation

| Guide | Topics Covered |
| :--- | :--- |
| [docs/USAGE.md](docs/USAGE.md) | Day-to-day workflows for developers and agents |
| [docs/tools.md](docs/tools.md) | All 20 MCP tools, 5 resources, and 3 prompts |
| [docs/cli.md](docs/cli.md) | CLI commands, flags, exit codes, and daemon setup |
| [docs/rules.md](docs/rules.md) | Authoring `.architectural-rules.json` / `trace.toml` guardrails & CI gates |
| [docs/decisions.md](docs/decisions.md) | Architecture Decision Records (ADRs) workflow |
| [docs/memory.md](docs/memory.md) | Cross-agent volatile checkpoints vs persistent session memory |
| [docs/agents.md](docs/agents.md) | Client configuration & project-rules integration |
| [docs/concepts.md](docs/concepts.md) | Root discovery, storage layout (`.trace/`), and language support |
| [docs/configuration.md](docs/configuration.md) | Environment variables and installer overrides |

---

## Development

Prerequisites: Rust **1.90+** (edition 2021). Run formatting, strict lints, and the full test suite before committing:

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

See [CHANGELOG.md](CHANGELOG.md), [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [LICENSE](LICENSE) for release history, contribution guidelines, security reporting, and licensing.
