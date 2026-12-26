# Changelog

All notable changes to trace are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [3.1.0] — 2026-12-26

### Added

- **Real-repo benchmark (`benchmarks/`):** Extended `trace bench --fixture <repo> --tasks <path> --json` (and merged persisted SCIP edges when `[scip] enabled = true`). Added 20-task suites for `spf13/cobra` (Go), `pallets/flask` (Python), and `colinhacks/zod` (TypeScript, audited at `43ef188` with live `scip-typescript` results).
- **Tool surface consolidation:** Gated optional MCP tools in `tools/list` behind `.trace/config.toml` flags (`23` core tools when all flags are off; `38` total when all flags are enabled). Added gating table to `docs/tools.md`.
- **SCIP expansion & status gate:** Enabled Java, Go, Rust, C#, and Kotlin alongside TypeScript and Python in `src/scip_ingest.rs` with `ScipMaturity` labels, `trace scip status [--strict]` exit-code gating, per-language live-validation guides under `docs/scip/`, and overload-disambiguation fixture tests.
- **Shared team graph hardening:** Bundled read-only `topology.sqlite` snapshots in `trace publish`, enabled connected-mode topology queries without re-indexing, added `[shared_graph] role = "engineer" | "reviewer" | "security"` ranking views, and added a GitHub Actions publish recipe in `docs/shared-graph.md`.
- **Team decision memory:** Added `adr::find_decisions_for_symbol`, attached linked ADR metadata on `get_task_context` entries when ADRs exist, added `adr_status` + superseded/high-churn recommendations in `assess_change_risk`, and registered MCP tool `find_decisions_for_symbol`.
- **CI/CD gate & PR bot:** Added `--format github-actions` inline annotations and `--max-blast-radius` to `trace check`, reusable workflow `.github/workflows/trace-check-reusable.yml`, `docs/examples/gitlab-ci.yml`, `docs/ci-gate.md`, and Python PR bot `scripts/pr_bot/pr_bot.py`.
- **Real test-coverage awareness (schema v6):** Added idempotent `symbol_line_coverage` table, `trace coverage import <path>` (`lcov.info`, pytest-cov `coverage.json`, Cobertura `coverage.xml`), `coverage: Option<f64>` in `RiskSummary`, and flag-gated `get_uncovered_callers(symbol)`.
- **Pilot data-flow edges:** Added `src/dataflow.rs` for `.sql` / `schema.prisma` schemas and Python FastAPI/SQLAlchemy (`writes_to`, `reads_from`, `flows_to`), flag-gated `get_column_impact(column)`, and column write fan-out recommendations in `assess_change_risk`.
- **VS Code preview extension:** Added `editors/vscode/` (status bar, hover callers/callees, Find Callers/Callees commands over `trace serve`).
- **Validation gates & daemon stale-binary detection:** Added `benchmarks/agent_loop/validate_tokens.py` (`--dry-run`), `[features] neural-embeddings` gate and `[retrieval] embeddings_backend`, `docs/validation-status.md`, and 60-second daemon binary SHA mismatch warnings persisted to `trace://guardrails/status`.
- **Budget-boundary slack inclusion:** Added `BUDGET_SLACK_TOKENS = 50` swap rule in `fill_budget_with_slack` (evicting only strictly lower-scored already-included entries).

### Fixed

- **Real-repo ranking Bug A (synthetic node deduplication):** Added `synthetic_kind` marker on `Symbol` and `detect_synthetic_kind()` for `<module>`, `<anonymous>`, `<lambda>`, and `<comprehension>`; excluded synthetic nodes from `find_symbol` by default (opt-in `include_synthetic: bool`), excluded them from `get_task_context` candidate seeding, and collapsed importer/file-only matches into a single low-priority file entry.
- **Real-repo ranking Bug B (`source_class` weighting/filtering):** Added `SourceClass` (`source`, `test`, `bench`, `example`, `docs`) and `classify_source_class()` on `FileFacts`; excluded non-source files from `get_task_context` by default unless the task mentions test/benchmark/example/docs, names a non-source file path, or sets `[retrieval] include_non_source = true`; applied `0.5×` damping to BM25 and graph scores for non-source files.
- **Real-repo ranking Bug C (generic-word damping):** Added ~35 built-in programming verb/noun stopwords (`CODE_STOPWORDS`) extensible via `[retrieval] extra_stopwords`; damped stopword weight by `0.3×` in BM25 and `local-subword-v1` embeddings; capped lexical/fallback `get_task_context` entries with no distinctive-token match at score `0.30`.
- **SCIP TypeScript extraction:** Attributed edges to the innermost `enclosing_range` symbol and filtered object-literal property definitions (`checks0:`, `Kind::Property`/`Field`/`Variable`) from enclosing callers (`0` leaks across `90,163` Zod SCIP edges).
- **Zod ground truth & `trace bench` SCIP parity:** Audited `benchmarks/zod/tasks.json` at `43ef188` (`35 → 33` symbols) and fixed `trace bench` to merge persisted `scip_edges` identically to MCP.
- **Real-repo benchmark impact:** `spf13/cobra` 42/45 (93.3%) → **44/45 (97.8%)**; `pallets/flask` 25/38 (65.8%) → **34/38 (89.5%)**; `colinhacks/zod` 17/35 (48.6%) → **25/33 (75.8%)** Tree-sitter / **27/33 (81.8%)** SCIP.

## [3.0.1] — 2026-12-25

### Added

- **Proactive context engine — Phase 1 (hybrid retrieval):**
  - Added `[retrieval]` (`hybrid`, `embeddings`, `learned_ranking`), `[guardrails]` (`pre_edit_gate`, `duplicate_detection`), `[infra]` (`enabled`), `[risk]` (`enabled`), and `[telemetry]` (`enabled`) flags in `.trace/config.toml` (all default to `false`).
  - Upgraded `.trace/trace.db` idempotently to schema v5 (`PRAGMA user_version = 5`), adding `bm25` (FTS5 `porter unicode61`), `symbol_embeddings`, `symbol_usefulness`, `symbol_test_coverage`, `file_churn`, and `trace_telemetry`.
  - Added `src/retrieval.rs` with RRF blending BM25, graph score, optional offline 256-dim dense-vector similarity (`local-subword-v1`, cached under `.trace/models/`), and bounded co-access usefulness boost (capped at `0.05`).
  - Added CLI commands `trace bm25 reindex`, `trace embeddings build`, and `trace usefulness reset`, additive `retrieval_signals` on `get_task_context` entries when `hybrid = true`, and `tests/retrieval.rs`.
- **Proactive context engine — Phase 2 (active guardrails):**
  - Added `src/guardrails.rs`, MCP tools `check_edit_safe`, `check_duplication`, `check_rename`, and `check_architecture_drift`, and MCP resource `trace://guardrails/status` (persisted to `.trace/guardrail_status.json`, writing to `stderr` on `block`).
  - Added `docs/guardrails.md` and `tests/guardrails.rs`.
- **Proactive context engine — Phase 3 (infrastructure & config awareness):**
  - Added `src/infra.rs` parsing `Dockerfile`, Kubernetes YAML, Terraform `provisions` edges, CI/CD pipelines (`.github/workflows/*.yml`, `.gitlab-ci.yml`, `Jenkinsfile`), and OpenAPI/GraphQL schemas with `exposes`, `mounts`, `depends_on`, `provisions`, and `routes_to` edges.
  - Added MCP tools `list_infra`, `get_infra_impact`, and `find_service_endpoint` (gated behind `[infra] enabled = true`), keyword-gated infra node inclusion in `get_task_context`, `docs/infra.md`, and `tests/infra.rs`.
- **Proactive context engine — Phase 4 (risk scoring & branch diff):**
  - Added `src/risk.rs` with convention-based `symbol_test_coverage`, 90-day local git `file_churn`, cyclomatic complexity proxy, SCIP-weighted coupling, `assess_change_risk`, offline `compare_branches(base, head)`, and additive `risk_summary` on `get_task_context` when `[risk] enabled = true`.
  - Added `docs/risk.md` and `tests/risk.rs`.
- **Proactive context engine — Phase 5 (developer experience):**
  - Added `src/dx.rs`, built-in `trace bench [--fixture <path>] [--json]`, `trace audit-config [--root <dir>] [--json]`, MCP tools `audit_config` and `analyze_perf(slowest?)`, and opt-in local rolling `trace_telemetry` (last 10,000 entries, `[telemetry] enabled = false`).
  - Added `scripts/bench_discovery.sh --new-signals` to report `retrieval_signals` breakdowns when `[retrieval] hybrid = true`, `docs/benchmarking.md`, and `tests/dx.rs`.

- **Phase 1 — `get_task_context` orchestration tool & feature-flag config:**
  - Added `.trace/config.toml` loader (`src/config.rs`) with `[topology]`, `[scip]`, and `[shared_graph]` flags defaulting to `false`.
  - Added MCP tool `get_task_context(task_description, scope?, max_tokens?)` with lexical candidate extraction, graph expansion, composite scoring (match, centrality, git recency, `.architectural-rules.json` proximity), and token-budget truncation.
  - Added MCP prompt `explain_task_context` and integration test `tests/task_context.rs`.
- **Phase 2 — Cross-repo topology:**
  - Added `.trace/topology.json` support, `trace topology init` and `trace topology scan`, and separate `.trace/topology.sqlite` store with incremental per-project syncing.
  - Added manifest-based dependency resolution (`package.json`, `go.mod`, `Cargo.toml`, `pyproject.toml`) marking manifest-only edges with `confidence = "manifest_only"`.
  - Added MCP tools `list_projects`, `find_cross_repo_callers`, and `get_cross_repo_impact`, daemon watcher integration when enabled, `docs/topology.md`, and `tests/topology.rs`.
- **Phase 3 — SCIP ingestion (TypeScript & Python pilot):**
  - Integrated the official `scip` (`0.10`) and `protobuf` (`3.7`) Rust crates (`src/scip_ingest.rs`) instead of custom protobuf parsing.
  - Added thin per-language SCIP indexer registry with skip-with-reason semantics when an indexer binary is missing.
  - Added `resolution_tier` (`tree_sitter` default, `scip_resolved`, `manifest_only`) on `CallEdge`, schema v4 migration adding `scip_edges`, `trace scip ingest <path> --lang <lang>`, additive `resolution_tier` on `find_callers` / `find_callees`, and overload resolution test `tests/scip_ingest.rs`.
- **Phase 4 — Language plugin mechanism & Terraform (HCL):**
  - Added `LanguagePlugin` trait and `LanguageRegistry` (`src/lang_plugin.rs`) migrating all 18 existing languages with no behavior changes.
  - Added Terraform (HCL) support via `tree-sitter-hcl = "1.1"` extracting blocks/resources, module sources, and attribute references.
  - Added `docs/adding-a-language.md` and `tests/terraform_plugin.rs`.
- **Phase 5 — Shared team graph mode (experimental, opt-in):**
  - Added `trace publish`, `trace connect <location>`, and `trace disconnect` (`src/shared_graph.rs`) using portable SQLite snapshots (`VACUUM INTO`) + `manifest.json`, read-only serving (`SQLITE_OPEN_READ_ONLY`), shared-token auth check, and staleness fallback to local indexing.
  - Added `docs/shared-graph.md` and `tests/shared_graph.rs`.
- **Follow-up — benchmark validation & integration hardening:**
  - Replaced `scripts/bench_discovery.sh` with a 6-package, 16-file (2,739 LOC), 20-task harness reporting ground-truth recall, MCP payload tokens, and simulated agent total turn tokens (including follow-up `Read` calls). Measured baseline: recall `37/63` (`58.7%`), MCP tokens `23,531 -> 42,408` (`80.2% larger`), agent total tokens `83,530 -> 76,543` (`8.4% smaller`), exposing that same-file helper symbols currently crowd out cross-package callers under the 2,000-token budget.
  - Confirmed and tested idempotent replace-per-language SCIP ingest (`DELETE ... WHERE language = ?` inside transaction) and documented that SCIP ingest is manual-only (daemon does not auto-run external indexers).
  - Propagated `resolution_tier` additively into `get_task_context` edge entries and `get_cross_repo_impact` `dependency_edges`.
  - Integrated `get_task_context` with `.trace/topology.sqlite` when `[topology] enabled = true` (including cross-repo definitions, callers, and `get_cross_repo_impact` hint).
  - Made topology tools return an explicit local-daemon-required error in shared-graph connected mode.
  - Added deterministic tie-breaking plus 5-run determinism and non-git fallback tests in `tests/task_context.rs`.
  - Documented staleness threshold (`max_staleness_secs`, default `3600`s) in `docs/shared-graph.md`, `manifest_only` confidence semantics in `docs/topology.md`, and connected-mode tool availability in `docs/tools.md`.
- **Follow-up — `get_task_context` ranking fix & re-benchmark:**
  - Inverted `src/task_context.rs` scoring so graph evidence strictly outranks same-file priors: `scip_resolved` caller → `tree_sitter` caller → callee → importer / cross-repo def → exact symbol-name match → `same_file_definition` prior. Removed the `0.78` score for the first 12 symbols of a matched file and stopped `same_file_definition` entries from polluting `seed_symbols`.
  - Added per-file source bucket caps (`MAX_PER_FILE_BUCKET = 3` for callers, callees, and same-file definitions) and strict top-down `max_tokens` budget filling (stops on first entry that exceeds budget, no backfilling).
  - Benchmark results on unchanged `scripts/bench_discovery.sh` (6 packages, 16 files, 2,739 LOC, 20 tasks):
    - **Before:** recall `37/63` (`58.7%`), agent total tokens `76,543 / 83,530` (`91.6%` of baseline, `8.4% smaller`), MCP payload `42,408` vs `23,531` (`80.2% larger`, `~2,120` avg/call).
    - **After ranking fix:** recall `55/63` (`87.3%`), agent total tokens `23,340 / 83,530` (`27.9%` of baseline, `72.1% smaller`), MCP payload `9,902` vs `23,531` (`57.9% smaller`, `495` avg / `1,212` max per call).
    - **After budget-aware cap (5 when headroom, 3 when tight):** recall `56/63` (`88.9%`), agent total tokens `24,558 / 83,530` (`29.4%` of baseline, `70.6% smaller`), MCP payload `12,306` vs `23,531` (`47.7% smaller`, `615` avg / `1,320` max per call).
    - **After type/field reference tracking (`field_reference` bucket):** recall `62/63` (`98.4%`, all 3 struct-field tasks at `100%`), agent total tokens `19,353 / 83,530` (`23.2%` of baseline, `76.8% smaller`), MCP payload `13,058` vs `23,531` (`44.5% smaller`, `653` avg / `1,320` max per call). Only residual miss: `send_order_confirmation` (6th callee in `create_order`).
    - **After bumping headroom cap to `6`:** recall `63/63` (`100.0%`, zero recall gaps), simulated discovery-turn tokens `19,443 / 83,530` (`23.3%` of baseline, `76.7% smaller`), MCP payload `14,262` vs `23,531` (`39.4% smaller`, `713` avg / `1,374` max per call).
  - **Real-agent validation (`docs/tools.md` "Simulation vs. measured"):** isolated OpenCode v2.6.7 with a JSON-RPC tee wrapper called `trace.get_task_context` directly on 3/4 tasks with `0` follow-up `Read` calls (`686`, `1,139`, `672` MCP tokens). OpenCode's own ~102k-token built-in preamble dominates billed API `input`/`cache_read` tokens, so `76.7% smaller` applies strictly to simulated discovery-layer tokens — not end-to-end billed API tokens.
  - Added regression test `caller_outranks_same_file_helper_and_budget_stops_strictly` in `src/task_context.rs`.

## [2.9.0] — 2026-12-05

Code intelligence graph queries, MCP resources and prompts, richer architectural invariants, multi-task checkpointing, and CLI workflow diagnostics.

### Added

- **Multi-task checkpoints, objective verification & handoff metrics:**
  - `trace_checkpoint` now supports `list` and `vouch` actions, parks parallel tasks under `.trace/checkpoints/<task_id>.json`, tracks `handoff_count` / `agents`, and records completion metrics in `trace.db` (`SCHEMA_V3` `checkpoint_history`).
  - `resume` includes bounded unified diff hunks (`dirty_diff_preview`) and overlapping symbol names (`dirty_symbols`).
- **Code intelligence & MCP protocol completeness:**
  - Added `find_impact`, `find_cycles`, and `get_repo_overview` tools (20 MCP tools total), backed by cached `resolved_importers_map` and iterative Tarjan SCC cycle detection in `StructuralGraph`.
  - Populated MCP `resources/list` + `resources/read` (`trace://checkpoint`, `trace://rules`, `trace://routes`, `trace://overview`, `trace://decisions`) and `prompts/list` + `prompts/get` (`resume-handoff`, `plan-change`, `architecture-audit`).
- **Richer architectural invariants:**
  - Added `allowed_importers`, `max_lines`, `max_symbols`, `forbid_cycles`, and `forbidden_patterns` to `ArchitecturalRule`, plus `invariant::suggest_rules`.
- **Daemon & CLI workflow tooling:**
  - Added background `trace-watcher` refresh in `trace daemon`, `trace init`, `trace doctor`, `trace history prune`, `trace check --cycles --vouch`, and `trace checkpoint list|vouch`.

## [2.8.0] — 2026-12-05

Cross-agent execution checkpointing, git lockout reconciliation, and CLI/bootstrap workflow support.

### Added

- **Cross-agent execution checkpointing (`trace_checkpoint`):** volatile in-flight task state stored atomically in `.trace/checkpoint.json` (separate from permanent SQLite session history), with advisory `.trace/checkpoint.lock` locking and corrupt-file quarantine.
  - `save`: incrementally records `task_id`, `goal`, `status`, `last_agent`, `accomplished` (merging files per step), `vouch_status`, `dead_ends`, `next_step`, `git_branch`, `head_sha`, and content fingerprints (`dirty_fingerprints`), refreshing ISO-8601 UTC `updated_at`.
  - `resume`: loads the active checkpoint, attaches compact codebase map context (prioritized around `next_step.line_hint`), matching architectural rules, and up to 3 accepted ADRs, and runs **Git Lockout Reconciliation** (`git status --porcelain -uall` + `git diff HEAD --stat`, untracked file summaries, content fingerprint drift, branch/`HEAD` drift, and automatic `eval_plan` checks reporting `dirty_violations`).
  - `complete`: archives a milestone summary and touched files into permanent `trace.db` session history and clears `.trace/checkpoint.json`.
- **CLI & agent workflow bootstrap:**
  - `trace checkpoint status` / `trace checkpoint clear` subcommands and active checkpoint output in `trace status`.
  - `trace setup --project-rules` to idempotently write or remove a marked trace workflow block in `AGENTS.md` (or existing `CLAUDE.md`).
  - Updated MCP `initialize` `INSTRUCTIONS` and documentation for the `resume` → incremental `save` → `complete` workflow.

### Changed

- Added single-load `invariant::rules_for_paths` (`PathRules`) so `resume` loads and compiles project rules once across all referenced files.

## [2.7.0] — 2026-09-27

Eleven more languages, query paths that no longer scan the whole graph, and the
gaps those two exposed.

### Added

- **Eleven languages, at parity with the existing six:** C, C++, C#, Ruby, PHP,
  Kotlin, Swift, Scala, Dart, Elixir and Lua. Each extracts symbols (with
  kinds, containers, line spans, visibility and body-free signatures), imports
  with the local names they bind, and call edges with their receiver — eighteen
  in total.
  - Visibility follows each language rather than a shared guess: `static` is
    internal linkage in C, a C++ member takes the access specifier in effect
    (defaulting to public in a struct and private in a class), C# defaults to
    internal and private, a bare `private` in Ruby switches the default for the
    methods after it, PHP members default to public, Kotlin and Scala default to
    public, Swift needs `public` or `open`, a leading underscore is privacy in
    Dart, `defp` is private in Elixir, and `local` is file-local in Lua.
  - Structures that do not exist elsewhere are handled directly: out-of-line
    `T::m` definitions and `enum class` scoping in C++, file-scoped namespaces
    in C#, `attr_accessor` in Ruby, group `use` declarations in PHP,
    constructor `val` properties and companion objects in Kotlin, extensions in
    Swift and Dart, and Elixir's uniform "everything is a call" shape.
  - **Routes** where a framework dominates: ASP.NET attribute routing and
    minimal APIs, Rails (with `resources` expanded and `namespace`/`scope`
    prefixes) and Sinatra, Laravel and Symfony attributes, Spring on Kotlin,
    Phoenix with nested `scope`, and Vapor.
  - **Import resolution** per language: namespaces for C#, Kotlin and Scala,
    includes for C and C++, PSR-4 for PHP, `require_relative` and load paths
    for Ruby, `package:` URIs for Dart, CamelCase-to-snake_case module paths
    for Elixir (including umbrella layouts), and dotted requires for Lua.
  - `.h` is parsed with the C++ grammar, which accepts C, so a C++ header no
    longer fails on `class`. Files can also be claimed by name rather than
    extension, so `Rakefile`, `Gemfile` and `Vagrantfile` are Ruby.
- `tests/perf.rs`, a benchmark over a synthetic 5,000-file, 200,000-symbol,
  1,000,000-edge graph. Ignored by default: `cargo test --release --test perf --
  --ignored --nocapture`.

### Changed

- **Graph queries use name lookup tables instead of scanning everything.**
  `find_callers` walked every call edge in the repository and `definitions`
  walked every symbol, so the cost of asking "who calls this?" grew with the
  parts of the repository that had nothing to do with the answer. Each table is
  built by the first query that needs it and dropped by any change to the file
  set; `files` is private so a stale table is impossible rather than unlikely.
  On the benchmark graph: `find_callees` 135ms → 3.7µs, `find_callers` 9.7ms →
  73µs (a miss, 6.5ms → 52ns), `definitions` 4.5ms → 1.6µs.
- **Symbol search no longer allocates per candidate.** It cloned each name and
  lowercased every haystack; scoring now folds case through iterators with an
  ASCII fast path, and a 64-bit character-set filter rejects most candidates
  without reading them at all. `find_symbols` 29ms → 7ms exact, 48ms → 2.2ms
  qualified. A test compares the filter against an unfiltered scan, since a
  filter like that can only fail by dropping a real match.
- The language registry is one table with a row per language, rather than four
  parallel matches to keep in agreement.

### Fixed

- **Module-level bindings are symbols in every language.** TypeScript and
  JavaScript recorded only exported ones, so `const router = express.Router()`
  was invisible to `find_symbol`; Python recorded only UPPER_SNAKE names, so
  `debug = False` was invisible and class attributes were missing entirely. Go
  and Rust already did this, and a test now compares all four so they cannot
  drift apart again.
- **Generated output of the new ecosystems is skipped**: a C# project's `obj/`
  and `bin/` (the latter only next to a project or solution file, since `bin`
  holds real tools elsewhere), Elixir's `_build` and `deps`, CocoaPods' `Pods`
  and Xcode's `DerivedData`. `mix.exs`, `pubspec.yaml`, `build.sbt`,
  `Package.swift` and `CMakeLists.txt` now count as build manifests.
- **Release packaging:** the Arch job failed because `updpkgsums` ships in
  `pacman-contrib`, not `base-devel`; the CI build now pins the local tarball
  with `SKIP` instead. Both the Fedora and Arch smoke tests then failed on
  their post-install file checks, because container images refuse to extract
  man pages and docs (`tsflags=nodocs`, `NoExtract`) — the test now verifies the
  package payload read back out of the package instead of the installed
  filesystem.
- **A corrupt `trace.db` is repaired instead of disabling persistence.** It is
  moved aside as `trace.db.corrupt-<timestamp>` and replaced, so the index
  cache and session history keep working (previously every run fell back to an
  in-memory store).
- `trace scan --reset` discards the cached index and rebuilds it from scratch,
  keeping session history. The index database is compacted after a rebuild, or
  after a project loses a large share of its files, so freed space is returned
  to the filesystem.

### Removed

- The hidden `trace test` command, which only printed a note telling you to run
  `cargo test`.

## [2.6.9] — 2026-09-22

A ground-up audit and rewrite of the engine, protocol layer, transport and tooling.

### Breaking changes

- **MCP output shapes changed.**
  - Symbol kinds are lowercase (`function`, `method`, `struct`, …).
  - Symbols carry `parent`, `qualified_name`, `end_line`, `exported` and `signature`.
  - `get_imports` reports `module` / `names` / `line` / `resolved`.
  - `find_callers` reports `caller` / `file` / `line` / `confidence`.
  - `eval_plan` reports `kind` per violation plus `infos`, `new_files`, `rejected_files`, `config_error` and a human `summary`.
- **Rules are validated.** Unknown fields, duplicate ids, invalid globs and unknown severities are errors, and an invalid rules file blocks every plan instead of being silently ignored.
- **`trace serve`, `daemon` and `scan`** take an optional root (default: `$TRACE_ROOT`, then root discovery) instead of defaulting to `.`. `/` and `$HOME` are refused as roots.
- **Services are per project.** `trace service install|uninstall|status [ROOT]` manage `trace-<id>.service` / `com.trace.daemon.<id>`. Remove a unit left by an old release by hand: `systemctl --user disable --now trace.service`.
- **Daemon sockets** moved to `~/.trace/project-<id>/daemon-<version>.sock`. Daemons started by 1.x keep running on their old sockets; stop them once with `pkill -f "trace daemon"`.
- **The index cache format changed**; the first run re-indexes each project.
- **Minimum supported Rust is 1.90.**

### Added

- **Tools:** `find_symbol`, `find_callees`, `find_importers`, `list_routes`, `list_rules`, `record_session` and `get_file_history`, for 16 in total.
- **Symbols:**
  - The Rust, TypeScript/TSX, JavaScript, Python, Go and Java extractors produce full outlines: methods with their containers, constants, type aliases, modules, macros, visibility and body-free signatures.
- **Call graph:**
  - Call edges cover every language, including calls inside Rust macro arguments.
  - `find_callers` is receiver-aware; `find_callees` resolves each callee's definition.
- **Imports:**
  - Resolution to repository files covers Rust paths and `mod` declarations, ECMAScript relative/`@/` paths (`.js` → `.ts`, `index`), Python packages, Go modules via `go.mod`, and Java classes.
  - Import bindings are recorded, so aliases can be expanded.
- **HTTP routes:** Axum, Actix, Rocket, Express/Fastify/Hono, NestJS, Next.js (app and pages router), FastAPI, Flask, Django, net/http (Go 1.22 patterns), Gin/Echo/Chi, Spring (with class-level mappings) and JAX-RS.
- **Persistent, incremental index:**
  - The walk is parallel and honours `.gitignore`, `.ignore` and `.traceignore`.
  - Change detection uses `(mtime, size)` plus a content hash, and a racy-timestamp guard re-checks files modified just before a scan.
  - The index is cached in SQLite and refreshed automatically before queries.
- **Guardrails:**
  - `required_imports` is enforced, and `frozen` paths and `exclude_paths` were added.
  - Severities `deny`/`warn`/`info` (with aliases) are accepted.
  - Matching sees through import aliases and relative imports.
  - `eval_plan` accepts proposed file content.
- **ADRs:**
  - Search is relevance-ranked, and records can be superseded (with bidirectional links).
  - Existing adr-tools and MADR records are read from all conventional directories.
  - Number allocation is race-free.
- **MCP protocol:**
  - Versions 2025-11-25, 2025-06-18, 2025-03-26 and 2024-11-05 are negotiated.
  - Tools have full input schemas and annotations; results include `structuredContent`, errors come back as `isError` results, and handler panics are isolated.
  - `ping`, batches and `instructions` are supported.
- **Daemon:**
  - One persistent line-framed connection per agent, single-instance locking, and an idle timeout for on-demand daemons.
  - The shim reconnects and replays the handshake after a daemon crash, answering each request exactly once.
  - Sockets live in per-user private directories.
- **CLI:** `trace check` (rules enforcement for CI and git hooks, with exit codes), `trace status`, `trace scan --full/--json`, `trace completions <shell>`, `trace man` and `trace setup --dry-run/--remove/--root`.
- **Agent setup:**
  - Claude Code, Gemini CLI, VS Code and Codex CLI join Claude Desktop, Cursor, Windsurf, OpenCode (now with its correct schema) and Hermes Agent.
  - Edits are atomic and backed up, and they preserve formatting and user customisations.
- **Packaging:**
  - Native Linux packages are built inside each distribution: Debian (`.deb`, amd64/arm64), Fedora (`.rpm`, x86_64/aarch64) and Arch Linux (`.pkg.tar.zst`, plus a `PKGBUILD`).
  - Every package ships the man page and shell completions.
  - Releases publish `.sha256` files and `SHA256SUMS`.
- **Installer:**
  - POSIX `sh` (works with dash), with checksum verification and curl/wget.
  - `TRACE_PACKAGE=1` installs the native package, and `TRACE_INSTALL_DIR` sets the install directory.
- **CI:** fmt, clippy, tests on Linux/macOS/Windows, an MSRV check and installer lint.
- **Docs:** a complete [usage guide](docs/USAGE.md) and [examples](docs/examples/).

### Fixed

- **MCP protocol:**
  - The server answered notifications with errors and announced protocol version `"0.1"`.
  - Tool input schemas were empty.
- **Index:**
  - `find_callers` always returned nothing: call edges were never collected and the server index was never built.
  - `scan_incremental` re-parsed everything and reported the wrong statistics.
  - Queries during the initial index could see an empty graph.
- **Transport:**
  - Daemon and shim truncated messages over 64 KB.
  - A panic poisoned the server lock.
  - Concurrent shims could delete each other's socket.
  - The shim emitted blank lines for notifications.
- **Extraction:**
  - TypeScript function declarations and arrow-function constants, grouped Go imports and decorated Python functions were missed.
  - `.mts`/`.cts` files were never indexed.
  - Symlink loops and deeply nested code (stack overflow) crashed indexing.
- **Guardrails:**
  - Prefix matching produced false positives (`crate::db` matched `crate::dbx`; `User` matched `UserService`).
  - The documented `deny`/`warn` severities made the rules file unparseable, silently disabling all rules.
- **ADRs:**
  - Invalid dates (`2026-00-15`).
  - Titles broke the YAML front matter.
  - Paths were relative to the working directory instead of the project.
  - Concurrent records could share a number.
  - A reference like `0001-…-v2` superseded the wrong record.
- **Storage and setup:**
  - Concurrent first opens of a database failed with "database is locked".
  - Old sessions left orphaned file records.
  - The index cache was never used.
  - Setup wrote the wrong schema for OpenCode and missed the macOS Claude Desktop path.
- **Services:**
  - Services were written but never enabled or started, unit paths were unquoted, and macOS uninstall used a literal `$(id -u)`.
- **Installer:**
  - It failed under `sh` on Debian/Ubuntu and installed a service for the current directory.

### Security

- Every path argument is confined to the project root (`..`, absolute paths and symlinks are checked); previously `/etc/passwd` could be read.
- Daemon sockets are created `0600` inside per-user `0700` directories whose ownership is verified, replacing a predictable shared `/tmp` path.
- Service units and plists reject control characters in paths.

## [1.6.9]

- Daemon mode with a Unix-socket listener and stdio shim; system service management (systemd/launchd).
- `trace setup` and `trace list-agents` with agent auto-discovery and a discovery registry.
- One-line installer and a cross-platform release workflow (Linux, macOS, Windows).
- SQLite WAL mode for concurrent access.

## Earlier releases

- The initial MCP server: tree-sitter/syn structural extraction, `.architectural-rules.json` constraint engine, Markdown ADRs, and SQLite execution memory.

[3.0.1]: https://github.com/ayoubzulfiqar/trace/releases/tag/v3.0.1
[2.9.0]: https://github.com/ayoubzulfiqar/trace/releases/tag/v2.9.0
[2.8.0]: https://github.com/ayoubzulfiqar/trace/releases/tag/v2.8.0
[2.7.0]: https://github.com/ayoubzulfiqar/trace/releases/tag/v2.7.0
[2.6.9]: https://github.com/ayoubzulfiqar/trace/releases/tag/v2.6.9
[1.6.9]: https://github.com/ayoubzulfiqar/trace/releases/tag/v1.6.9
