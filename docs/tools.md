# Tool reference

The 38 tools trace defines over MCP (23 core tools registered by default; 15 gated behind feature flags in `.trace/config.toml`; plus 6 built-in MCP resources and prompts): what each one is for, what you pass it, and what comes back. Your agent calls these; you rarely do.

[Documentation index](README.md) · [Getting started](USAGE.md) · [How it works](concepts.md) · [CLI reference](cli.md)

Every tool returns JSON. Paths are relative to the project root (absolute paths inside the project are accepted, paths outside it are refused). Failures come back as readable errors, so an agent can correct itself instead of crashing.

## Contents

| Group | Tools |
|---|---|
| [1. Code structure](#1-code-structure) | `get_symbol_outline`, `find_symbol`, `find_callers`, `find_callees`, `get_imports`, `find_importers`, `list_routes`, `find_impact`, `find_cycles`, `get_repo_overview`, `get_task_context` |
| [6. Cross-repo topology](#6-cross-repo-topology) | `list_projects`, `find_cross_repo_callers`, `get_cross_repo_impact` |
| [2. Guardrails](#2-guardrails) | `eval_plan`, `list_rules`, `check_edit_safe`, `check_duplication`, `check_rename`, `check_architecture_drift` |
| [3. Decisions](#3-decisions) | `search_decisions`, `record_decision` |
| [4. Session memory & checkpoints](#4-session-memory) | `trace_checkpoint`, `record_session`, `get_recent_history`, `get_file_history` |
| [5. Index control](#5-index-control) | `scan_incremental`, `scan_repo` |
| [7. Infrastructure & config awareness](#7-infrastructure--config-awareness) | `list_infra`, `get_infra_impact`, `find_service_endpoint` |
| [8. Risk & branch diff](#8-risk--branch-diff) | `assess_change_risk`, `compare_branches` |
| [9. Developer experience & telemetry](#9-developer-experience--telemetry) | `audit_config`, `analyze_perf` |

[6. Choosing the right tool](#6-choosing-the-right-tool) · [7. Errors](#7-errors)

### Feature-flag registration gating

To keep agent tool selection accurate, `tools/list` only registers optional tool groups when their feature flag is enabled in `.trace/config.toml`. With all flags off (the default), **22 core tools** are exposed. Enabling a flag adds its tools without changing any existing tool signature.

| Config flag | Tools registered when `true` |
| --- | --- |
| *(always on — 23 core tools)* | `get_symbol_outline`, `find_symbol`, `find_callers`, `find_callees`, `get_imports`, `find_importers`, `list_routes`, `find_impact`, `find_cycles`, `get_repo_overview`, `get_task_context`, `audit_config`, `eval_plan`, `list_rules`, `search_decisions`, `record_decision`, `find_decisions_for_symbol`, `record_session`, `get_recent_history`, `get_file_history`, `trace_checkpoint`, `scan_repo`, `scan_incremental` |
| `[topology] enabled = true` | `list_projects`, `find_cross_repo_callers`, `get_cross_repo_impact` |
| `[guardrails] pre_edit_gate = true` | `check_edit_safe`, `check_rename`, `check_architecture_drift` |
| `[guardrails] duplicate_detection = true` | `check_duplication` |
| `[infra] enabled = true` | `list_infra`, `get_infra_impact`, `find_service_endpoint`, `get_column_impact` |
| `[risk] enabled = true` | `assess_change_risk`, `compare_branches`, `get_uncovered_callers` |
| `[telemetry] enabled = true` | `analyze_perf` |

---

## 1. Code structure

### `get_symbol_outline`

Everything defined in one file, without reading the file.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `path` **(required)** | string | — | The source file |
| `kinds` | array | all | Keep only these kinds, e.g. `["function", "method"]` |

Returns the file's language, its line count, and each symbol with kind, parent, line span, visibility and signature.

```json
{"file":"src/root.rs","language":"Rust","lines":257,"symbols":[
  {"name":"resolve","kind":"function","line":29,"end_line":34,"exported":true,
   "signature":"pub fn resolve(explicit: Option<PathBuf>, cwd: &Path) -> Option<PathBuf>"},
  {"name":"RepoPath","kind":"struct","line":74,"end_line":79,"exported":true,
   "signature":"pub struct RepoPath"}]}
```

**Use it when** the agent needs to know what is in a file before editing it. A 2,000-line file costs a few hundred tokens this way instead of tens of thousands.

Works for every [supported language](concepts.md#5-supported-languages), and a file that does not compile still yields what could be parsed.

Symbol kinds: `module`, `class`, `struct`, `enum`, `interface`, `trait`, `function`, `method`, `constant`, `variable`, `type_alias`, `macro`.

### `find_symbol`

Find where something is defined, anywhere in the project.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `query` **(required)** | string | — | Name, prefix, fragment, or qualified name (`Store::open`, `Service.run`) |
| `kind` | string | any | One of the symbol kinds above |
| `exported_only` | boolean | `false` | Only public/exported symbols |
| `path_prefix` | string | — | Only files under this path |
| `limit` | integer | 20 (max 200) | Maximum results |

Matching is ranked, so a half-remembered name still works: exact match first, then same name in different case, then `Type::name`, then prefix, then substring, and finally a fuzzy subsequence anchored on the first letter (`gso` finds `get_symbol_outline`). Exported and top-level symbols get a small bonus.

```json
{"query":"resolve","total":22,"truncated":true,"symbols":[
  {"name":"resolve","kind":"function","file":"src/root.rs","line":29,"exported":true,
   "signature":"pub fn resolve(explicit: Option<PathBuf>, cwd: &Path) -> Option<PathBuf>"},
  {"name":"resolve","kind":"method","parent":"Resolver","qualified_name":"Resolver::resolve",
   "file":"src/structural.rs","line":3285,"exported":true,
   "signature":"pub fn resolve(&self, imp: &Import) -> Option<String>"}]}
```

`total` counts every match; `truncated` says whether `limit` cut the list.

**Use it when** you know a name but not a location. Replaces a repository-wide grep, and does not match comments or strings.

### `find_callers`

Every place a function or method is called.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol` **(required)** | string | — | Name, optionally qualified (`Store::open`) |
| `limit` | integer | 50 (max 500) | Maximum results |

```json
{"symbol":"listUsers","total":1,"files":1,"truncated":false,
 "definitions":[{"qualified_name":"listUsers","kind":"function","file":"src/services/users.ts","line":3}],
 "callers":[{"caller":"<module>","file":"src/controllers/users.ts","line":8,"confidence":"name"}]}
```

Each caller carries a `confidence` and an additive `resolution_tier` (`"scip_resolved"`, `"tree_sitter"`, or `"manifest_only"`):

| Field / Value | Meaning |
|---|---|
| `confidence: exact` | Name and receiver both match the qualified query |
| `confidence: name` | The name matches, and the query did not ask for a particular type |
| `confidence: possible` | Called through a receiver whose type is not statically known |
| `resolution_tier: scip_resolved` | Compiler-verified edge ingested via `trace scip ingest` (ranked first). **Manual-only:** repeated ingests replace edges for that language idempotently; the daemon watcher does not auto-run external SCIP indexers on file edits. |
| `resolution_tier: tree_sitter` | Default AST edge extracted by Tree-sitter |
| `resolution_tier: manifest_only` | Edge inferred only from project manifest metadata |

`caller` is the enclosing function; `<module>` means top-level code. `via` names the receiver the call went through.

**Use it when** deciding whether a change is safe: who breaks if this signature changes, and is this function dead code?

### `find_callees`

The other direction: what a function calls.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol` **(required)** | string | — | Name, optionally qualified |
| `file` | string | — | Only the definition in this file, when the name is used in several |
| `limit` | integer | 100 (max 500) | Maximum results |

```json
{"symbol":"Server::ensure_index","total":39,"truncated":true,"callees":[
  {"callee":"load","caller":"Server::ensure_index","file":"src/mcp.rs","line":226,
   "via":"self.ready","defined_at":["src/invariant.rs:197"]}]}
```

`defined_at` lists the definitions in this repository that the call may reach; calls into third-party libraries have none. Each callee also includes an additive `resolution_tier` field (`"scip_resolved"`, `"tree_sitter"`, or `"manifest_only"`).

**Use it when** tracing what a function actually does, or finding its dependencies before moving it.

### `get_imports`

What one file imports, and where each import resolves.

| Argument | Type | Meaning |
|---|---|---|
| `path` **(required)** | string | The source file |

```json
{"file":"src/adr.rs","language":"Rust","imports":[
  {"module":"crate::model","line":12,"names":["Decision","DecisionStatus"],"resolved":"src/model.rs"},
  {"module":"serde","line":13,"names":["Deserialize","Serialize"]}]}
```

`resolved` appears only for imports that land on a file in this repository; its absence means the import is external.

**Use it when** you need a file's dependencies, or want to know whether an import is internal or third-party.

### `find_importers`

Reverse dependencies.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `target` **(required)** | string | — | A repository file, a directory, or a module name (`crate::db`, `react`, `os.path`) |
| `limit` | integer | 100 (max 1000) | Maximum results |

```json
{"target":"src/store.rs","total":2,"truncated":false,"importers":[
  {"file":"src/lib.rs","line":33,"module":"self::store","resolved":"src/store.rs"},
  {"file":"src/mcp.rs","line":23,"module":"crate::store::TraceStore","resolved":"src/store.rs"}]}
```

Passing a directory finds importers of anything beneath it. Passing an external package name (`react`) finds every file using that package.

**Use it when** planning to move, rename or delete a file, or auditing where a dependency is used.

### `list_routes`

Every HTTP route the project declares.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `method` | string | all | `GET`, `POST`, … |
| `path_contains` | string | — | Substring the route path must contain |
| `file_prefix` | string | — | Only routes declared under this path |
| `limit` | integer | 200 (max 2000) | Maximum results |

```json
{"total":2,"truncated":false,"routes":[
  {"method":"GET","path":"/users","handler":"","file":"src/controllers/users.ts","line":7},
  {"method":"DELETE","path":"/users/:id","handler":"","file":"src/controllers/users.ts","line":11}]}
```

Recognised frameworks, by language:

| Language | Frameworks |
|---|---|
| Rust | Axum, Actix, Rocket |
| TypeScript, JavaScript | Express, Fastify, Hono, NestJS, Next.js (app router and pages API) |
| Python | FastAPI, Flask, Django `urls.py` |
| Go | net/http (including Go 1.22 `"GET /path"` patterns), Gin, Echo, Chi |
| Java, Kotlin | Spring MVC, JAX-RS |
| C# | ASP.NET attribute routing, minimal APIs |
| Ruby | Rails (`resources` expanded, `namespace`/`scope` prefixes), Sinatra |
| PHP | Laravel, Symfony attributes |
| Elixir | Phoenix (including nested `scope`) |
| Swift | Vapor |

`handler` is empty when the handler is an inline closure — the route's file and line still locate it.

**Use it when** you need the API surface: which endpoints exist, which file serves one, whether a path is already taken.

### `find_impact`

Transitive blast radius of a symbol or repository file up to `depth` hops (`1..=6`, default `3`). Returns impacted files, callers, and affected HTTP routes.

### `find_cycles`

Detect circular import chains across repository files (optionally filtered by `path_prefix`).

### `get_repo_overview`

Directory-level module breakdown, language counts, and most-imported hub files.

### `get_task_context`

One-shot discovery tool replacing a chain of sequential symbol/caller/callee/importer lookups. Extracts candidate symbols and paths lexically from `task_description` (no LLM call), queries the structural graph, ranks by centrality, git recency, and `.architectural-rules.json` proximity, and returns a compact token-bounded payload.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `task_description` **(required)** | string | — | Natural-language task description naming files, symbols, or behaviors |
| `scope` | string | — | Optional path prefix restricting results to a directory or file |
| `max_tokens` | integer | `2000` (`64..=32000`) | Approximate token budget; lowest-ranked entries are dropped when exceeded |

Returns:

```json
{
  "summary": "Found 6 relevant symbol(s) across 3 file(s) ...",
  "entries": [
    {
      "file": "src/tokens.rs",
      "symbol": "verify_token",
      "line_range": [2, 5],
      "kind": "function",
      "rationale": "exact match for `verify_token`",
      "relevance_score": 0.91
    }
  ],
  "suggested_next_tools": ["find_impact", "get_symbol_outline", "eval_plan"],
  "truncated": false
}
```

Pair with the built-in MCP prompt `explain_task_context`.

**Additive opt-in fields on `get_task_context`:**

- `entries[].resolution_tier` (optional): `"scip_resolved"`, `"tree_sitter"`, or `"manifest_only"` for entries derived from graph edges.
- `entries[].retrieval_signals` (when `[retrieval] hybrid = true`, attached to the top 7 entries only to keep dense payloads under 1,500 tokens): `{ "b": number, "g": number, "s": number, "l": number }` (2-decimal rounded; `b` = BM25, `g` = graph, `s` = semantic, `l` = learned usefulness).
- `risk_summary` (when `[risk] enabled = true`): `{ "level": "low|medium|high|critical", "factors": { "blast_radius", "complexity", "churn_90d", "test_coverage", "coupling" }, "recommendations": string[] }` derived from the top-ranked symbol.
- When `[infra] enabled = true` and `task_description` mentions infrastructure/service keywords (e.g. `deployment`, `endpoint`, `route`, `docker`, `kubernetes`, `terraform`, `pipeline`), matching infra nodes are included in `entries`.

### Simulation vs. measured

`scripts/bench_discovery.sh` reports two figures across a 6-package, 16-file (2,739 LOC), 20-task fixture (with `MAX_PER_FILE_BUCKET_HEADROOM = 6`):

- **MCP payload tokens:** `23,531 -> 14,262` (`39.4% smaller`, `713` avg / `1,374` max per call).
- **Simulated discovery-turn tokens:** `Agt(ctx) = 19,443` vs `Agt(ind) = 83,530` (`76.7% smaller`, `63/63 = 100.0%` ground-truth recall), summing request tokens + MCP response tokens + targeted snippet `Read`s (`±6` lines).

**Real-agent validation (isolated OpenCode v2.6.7 + tee-logged `trace` MCP):**

Using an isolated `XDG_CONFIG_HOME` containing only `trace` (zero global plugins, skills, or other MCP servers) and a JSON-RPC tee wrapper recording every actual `tools/call`:

| Task | `get_task_context` called? | Follow-up `Read`s | `trace` MCP tokens | Sim `Agt(ctx)` / `Agt(ind)` | OpenCode `input` / `output` / `cache_read` | Steps |
|---|---|---:|---:|---:|---:|---:|
| `rename verify_token` | **Yes** (`rc=0`) | `0` | `686` | `991 / 5,028` | `4,189 / 925 / 201,728` | `2` |
| `refactor require_auth` | **Yes** (`rc=1` post-call) | `0` | `1,139` | `1,556 / 3,769` | not emitted (`rc=1`) | `0` |
| `fix refund_charge` | **Yes** (`rc=0`) | `0` | `672` | `1,057 / 5,122` | `103,409 / 3,992 / 104,320` | `2` |
| `add field to TokenClaims` | No (`rc=1` pre-call) | `0` | `0` | `882 / 2,266` | not emitted (`rc=1`) | `0` |

Exact MCP calls logged by the tee wrapper:

- `get_task_context({"task_description": "Rename verify_token in packages/auth/src/tokens.rs"})` → `686` tokens
- `get_task_context({"task_description": "Refactor require_auth to return claims in packages/auth/src/middleware.rs"})` → `1,139` tokens
- `get_task_context({"task_description": "Fix refund_charge idempotency in packages/billing/src/ledger.rs"})` → `672` tokens

`claude` (2.1.318) was unauthenticated (`Not logged in`) and `codex` (0.179.0) failed OAuth token refresh.

**Honest takeaway:** On all 3 tasks where OpenCode reached `trace`, it called `get_task_context` once, made **`0` follow-up `Read` calls**, and consumed `672`–`1,139` MCP payload tokens (matching the harness closely). However, **OpenCode's own built-in preamble adds ~102k tokens per step** (cached or uncached) that cannot be stripped via `XDG_CONFIG_HOME`, so raw billed API tokens are dominated by the host agent rather than `trace`. Accordingly, treat `76.7% smaller` strictly as a **simulated discovery-layer token estimate** and `39.4% smaller` as the directly measured MCP payload reduction — **not** an end-to-end billed-token guarantee.

## 6. Cross-repo topology

Requires `[topology] enabled = true` in `.trace/config.toml`, `.trace/topology.json`, and a scanned `.trace/topology.sqlite` (see [docs/topology.md](topology.md)).

### Tool availability in shared-graph connected mode

When connected to a published read-only snapshot via `trace connect`:

- **Available (read-only from `snapshot.sqlite`):** `get_task_context`, `get_symbol_outline`, `find_symbol`, `find_callers`, `find_callees`, `get_imports`, `find_importers`, `list_routes`, `find_impact`, `find_cycles`, `get_repo_overview`.
- **Not available in connected mode (require local daemon + `.trace/topology.sqlite`):** `list_projects`, `find_cross_repo_callers`, `get_cross_repo_impact` — these return an explicit error instructing you to run `trace disconnect`.

### `list_projects`

No arguments. Lists all registered projects with root markers, existence, file/symbol counts, and index freshness.

### `find_cross_repo_callers`

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol` **(required)** | string | — | Symbol name (optionally qualified) to search across registered projects |
| `project` | string | — | Optional defining project name filter |

Returns definitions and callers across all projects, prioritizing `manifest_linked` cross-repo callers.

### `get_cross_repo_impact`

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol` **(required)** | string | — | Symbol name whose transitive cross-repo impact to compute |

Returns definitions, `impacted_projects`, callers, and relevant manifest `dependency_edges`.

## 2. Guardrails

### `eval_plan`

Check a change against the project's rules **before** it is written.

| Argument | Type | Meaning |
|---|---|---|
| `files_to_touch` **(required)** | array | Each entry is a path (checks the file as it is on disk) or `{"path": …, "content": …}` (checks proposed content that does not exist yet) |

```json
{"violations":[{"rule_id":"controllers-use-services","kind":"forbidden_import",
  "message":"Controllers must go through the service layer.","severity":"error",
  "file":"src/controllers/orders.ts","line":1,
  "detail":"forbidden import '../db/pool (pool)' (matches 'src/db')"}],
 "errors":1,"warnings":0,"infos":0,"allowed":false,
 "files_evaluated":1,"rules_loaded":1,"rules_source":".architectural-rules.json",
 "summary":"BLOCKED: 1 error(s), 0 warning(s)"}
```

`allowed` is false only when there is at least one `error`. Warnings and infos are reported and still allowed. With no rules defined, everything is allowed and `summary` says so.

**Use it when** an agent is about to create or modify files. Passing `content` is the point of the tool: the violation is caught while the code is still a proposal.

### `list_rules`

The rules themselves.

| Argument | Type | Meaning |
|---|---|---|
| `path` | string | Only rules that apply to this file |

```json
{"source":".architectural-rules.json","total":1,"rules":[
  {"id":"controllers-use-services","target_path":["src/controllers/**"],"exclude_paths":[],
   "forbidden_imports":["src/db"],"required_imports":[],"forbidden_symbols":[],"frozen":false,
   "message":"Controllers must go through the service layer.","severity":"error","tags":[]}]}
```

**Use it when** an agent starts work in an unfamiliar directory, or after `eval_plan` blocks something and the agent needs the full rule to find a legal alternative.

Writing rules: [Architectural rules](rules.md).

### `check_edit_safe`

Synchronously evaluate a file (optionally with proposed full file content) against architectural rules using the same rule engine as `trace check`, and persist the latest verdict to `trace://guardrails/status` (`.trace/guardrail_status.json`).

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `file` **(required)** | string | — | Repository-relative file path |
| `proposed_change` | string | — | Optional proposed full file content |

Returns `{ verdict: "allow" | "warn" | "block", violations: [...], file, timestamp }`. When `verdict` is `"block"`, a clear message is also written to `stderr`.

### `check_duplication`

Find existing symbols with the same name (case-insensitive) or high structural signature similarity. Requires `[guardrails] duplicate_detection = true`.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol_name` **(required)** | string | — | Symbol name to check for duplicates |
| `file` | string | — | Optional file path to compare signatures against |

### `check_rename`

Return all definitions, callers, and field references (with `resolution_tier`) affected by renaming `old_name`, plus collisions if `new_name` already exists.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `old_name` **(required)** | string | — | Existing symbol name |
| `new_name` | string | — | Proposed replacement name (checked for collisions) |

### `check_architecture_drift`

Group current architectural rule violations by file and report violations introduced vs. removed over the last `days` of git history (returns `trend: "unavailable"` on non-git repos).

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `days` | integer | `30` (`1..=365`) | Lookback window in days |

See [Active guardrails](guardrails.md).

## 7. Infrastructure & config awareness

Requires `[infra] enabled = true` in `.trace/config.toml`. See [docs/infra.md](infra.md).

### `list_infra`

No arguments. Lists all parsed `ContainerImage`, `ContainerConfig`, `K8sResource`, `Pipeline`, `Endpoint`, and `Schema` nodes and edges (`exposes`, `mounts`, `depends_on`, `provisions`, `routes_to`).

### `get_infra_impact`

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `file` **(required)** | string | — | Source or infrastructure file path |

Returns infrastructure nodes (`Deployment`, `Service`, `ContainerConfig`, `Endpoint`) affected by changing `file`.

### `find_service_endpoint`

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `path` **(required)** | string | — | HTTP route path or fragment (e.g. `/users/{id}`) |

Returns the exposing service name, endpoint, handler file, and line.

## 8. Risk & branch diff

Requires `[risk] enabled = true` in `.trace/config.toml`. See [docs/risk.md](risk.md).

### `assess_change_risk`

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `symbol_or_file` **(required)** | string | — | Symbol name or repository file path |

Returns `{ level: "low" | "medium" | "high" | "critical", factors: { blast_radius, complexity, churn_90d, test_coverage, coupling }, recommendations: string[] }`. Compiler-verified `scip_resolved` edges weigh more heavily in `coupling`.

### `compare_branches`

Offline symbol-level diff between two git branches using `git merge-base`, annotating modified symbols with blast radius and risk level.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `base` **(required)** | string | — | Base git branch or ref (e.g. `main`) |
| `head` **(required)** | string | — | Head git branch or ref (e.g. `feature/auth`) |

Returns added, modified, and removed symbols grouped by file.

## 9. Developer experience & telemetry

### `audit_config`

No arguments. Scans `CLAUDE.md`, `AGENTS.md`, `.cursorrules`, `.cursor/rules/`, `.aider.conf.yml`, and `opencode.json` for dead file paths, oversized configs (`> 500` lines), unknown MCP tool names, and duplicate instructions. Returns `{ file, issue, severity, suggestion }[]`. CLI equivalent: `trace audit-config`.

### `analyze_perf`

Reads local rolling telemetry from `trace_telemetry` (last 10,000 entries in `.trace/trace.db`; never phones home). Requires `[telemetry] enabled = true`.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `slowest` | integer | — (`1..=100`) | When set, returns the N slowest recent queries instead of per-tool `p50`/`p95`/`max`/`count`/`error_rate` |

## 3. Decisions

### `search_decisions`

Search the project's Architecture Decision Records.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `query` | string | — | Keywords or an ADR number; omit to list everything |
| `status` | string | any | `proposed`, `accepted`, `superseded`, `deprecated`, `rejected`, `retired` |
| `limit` | integer | 10 (max 100) | Maximum results |
| `include_body` | boolean | `true` | Include context, decision and consequences |

```json
{"query":"database","total":1,"results":[
  {"id":"0001","title":"Use the service layer for database access","status":"Accepted",
   "date":"2026-09-23","path":"docs/decisions/0001-use-the-service-layer-for-database-access.md",
   "score":18.62,"tags":["architecture","database"],
   "context":"Controllers were calling the connection pool directly, …",
   "decision":"All database access goes through src/services. …",
   "consequences":"One more indirection per endpoint; …"}]}
```

Results are ranked by relevance; title and tag matches outrank body matches.

**Use it when** about to change an established pattern. The answer to "why is it done this way?" is usually here.

### `record_decision`

Write a new decision record.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `title` **(required)** | string | — | Short and imperative: "Use SQLite for local state" |
| `decision` **(required)** | string | — | What was decided |
| `context` | string | — | The forces and the problem behind it |
| `consequences` | string | — | Trade-offs, follow-ups, risks |
| `status` | string | `accepted` | `proposed`, `accepted`, `deprecated`, `rejected` |
| `tags` | array | — | Free-form labels |
| `supersedes` | string | — | Number of the record this replaces (`"3"` or `"0003"`) |

```json
{"id":"0002","title":"Move database access into a repository layer","status":"Accepted",
 "date":"2026-09-23","path":"docs/decisions/0002-move-database-access-into-a-repository-layer.md",
 "supersedes":"0001"}
```

The result is a Markdown file in your repository that you review and commit like any other change. `supersedes` also rewrites the old record's status.

**Use it when** a choice was weighed and will outlive the session: a library, a boundary, a data model, a rejected alternative.

Full format and workflow: [Decision records](decisions.md).

## 4. Session memory

### `trace_checkpoint`

Volatile cross-agent execution checkpoint stored in `.trace/checkpoint.json` (separate from permanent SQLite session history) so an agent interrupted by a rate limit or quota lockout can hand off cleanly to another agent or provider.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `action` **(required)** | string | — | `"resume"`, `"save"`, `"complete"`, `"list"`, or `"vouch"` |
| `task_id` | string | auto-generated | Task slug or identifier |
| `goal` | string | — | Concise description of the overall task (required when starting a new checkpoint) |
| `status` | string | `"in_progress"` | `"in_progress"`, `"blocked"`, or `"completed"` |
| `last_agent` | string | MCP client name | Identifier of the agent/model writing the checkpoint |
| `accomplished` | array | — | Completed steps/files (strings or `{"step": …, "files": […]}`) |
| `vouch_status` | string | `"unverified"` | `"unverified"`, `"vouched"`, or `"failed"` |
| `dead_ends` | array | — | Failed approaches or constraints discovered |
| `next_step` | object | — | `{"file": …, "instruction": …, "line_hint": …}` |
| `summary` | string | synthesized | Milestone summary recorded to permanent history on `"complete"` |
| `replace` | boolean | `false` | Replace `accomplished`/`dead_ends` instead of appending on `"save"` |

- **`resume`**: Loads `.trace/checkpoint.json` (or switches to a parked `task_id`, quarantining corrupt JSON if needed, or returning `{"has_active_checkpoint": false, "status": "idle"}`), attaches compact codebase map (`code_context`, prioritized around `next_step.line_hint`), matching architectural rules (`rules_context`), relevant accepted ADRs (`decisions_context`), and runs **Git Lockout Reconciliation** (`git status --porcelain` + `git diff --stat`, `dirty_diff_preview` hunks + `dirty_symbols`, content fingerprints, untracked file summaries, branch/`HEAD` drift, and automatic `eval_plan` checks reporting `dirty_violations` on `uncheckpointed_dirty_files`).
- **`save`**: Incrementally creates or updates `.trace/checkpoint.json` (and parks parallel `task_id`s in `.trace/checkpoints/`), tracking `handoff_count` and refreshing `updated_at` (ISO-8601 UTC).
- **`vouch`**: Verifies referenced and dirty files against architectural rules and syntax parsing, stamping `vouch_status` (`"vouched"` or `"failed"`).
- **`list`**: Lists the active checkpoint and any parked checkpoints in `.trace/checkpoints/`.
- **`complete`**: Records a milestone summary, touched files, and handoff metrics into permanent session history (`trace.db`) and clears the active/parked checkpoint.

**Use it** at every session start (`resume`), after every file edit or test run (`save`), and once verified (`complete`).

### `record_session`

Log what this session did.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `summary` **(required)** | string | — | What was done and why, including open follow-ups |
| `agent_name` | string | the MCP client's name | Which agent is writing |
| `session_id` | string | generated | Pass a previous id to update that record instead of adding one |
| `touched_files` | array | — | Paths, or `{"path": …, "reason": …}` |

```json
{"session_id":"20260923T120312-3178f09086","agent_name":"Claude Code","recorded_files":1}
```

**Use it when** work is finished or interrupted. The reason attached to each file is what makes the log worth reading later.

### `get_recent_history`

What happened in earlier sessions.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `limit` | integer | 10 (max 100) | Maximum sessions |
| `agent_name` | string | all | Only sessions from this agent |
| `include_files` | boolean | `true` | Include touched files |

```json
{"total_sessions":1,"history":[
  {"session_id":"20260923T120312-3178f09086","agent_name":"Claude Code",
   "summary":"Moved the user list endpoint onto the service layer. Still open: the delete endpoint.",
   "timestamp_ms":1790146992174,"age":"just now",
   "touched_files":[{"path":"src/controllers/users.ts","reason":"call listUsers() instead of pool.query"}]}]}
```

**Use it when** a session starts, or after the agent's context has been compacted.

### `get_file_history`

Why this particular file was changed.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `path` **(required)** | string | — | The file |
| `limit` | integer | 20 (max 200) | Maximum sessions |

```json
{"file":"src/controllers/users.ts","sessions":[
  {"session_id":"20260923T120312-3178f09086","agent_name":"Claude Code",
   "summary":"Moved the user list endpoint onto the service layer. …",
   "timestamp_ms":1790146992174,"reason":"call listUsers() instead of pool.query","age":"just now"}]}
```

**Use it when** a file looks strange. Git says what changed; this says why an agent changed it.

## 5. Index control

You should not normally need either tool — the index refreshes itself before every query.

### `scan_incremental`

Refresh now, re-parsing only what changed.

Takes no arguments.

```json
{"scan":{"files_total":3,"reparsed":0,"skipped":3,"touched":0,"removed":0,
         "oversized":0,"errors":0,"elapsed_ms":3},
 "index":{"files":3,"symbols":4,"imports":4,"call_edges":9,"routes":2,
          "files_with_parse_errors":0,"languages":{"TypeScript":3}}}
```

| Field | Meaning |
|---|---|
| `reparsed` | Files whose content changed and were parsed again |
| `skipped` | Files served from cache |
| `touched` | Files whose timestamp moved but whose content was identical |
| `removed` | Index entries dropped because the file is gone |
| `oversized` | Files past the 2 MB limit |

**Use it when** files were changed outside the editor (a branch switch, a code generator) and you want the numbers immediately.

### `scan_repo`

Re-parse every file, ignoring the cache. Takes no arguments; returns the same shape as `scan_incremental`.

**Use it when** you suspect the index is wrong. This is the tool equivalent of `trace scan --full`.

## 6. Choosing the right tool

| The question | The tool |
|---|---|
| "What is in this file?" | `get_symbol_outline` |
| "Where is `X` defined?" | `find_symbol` |
| "What breaks if I change `X`?" | `find_callers`, `find_impact` |
| "What does `X` depend on?" | `find_callees`, `get_imports` |
| "Are there circular imports?" | `find_cycles` |
| "How is this codebase structured?" | `get_repo_overview` |
| "Who uses this file or package?" | `find_importers` |
| "What endpoints exist?" | `list_routes` |
| "Am I allowed to write this?" | `eval_plan` |
| "What are the rules here?" | `list_rules` |
| "Why is it built this way?" | `search_decisions` |
| "We just decided something." | `record_decision` |
| "Where did the last agent stop?" | `trace_checkpoint` (`resume` / `list`) |
| "Did my edits pass rules and parsing?" | `trace_checkpoint` (`vouch`) |
| "What happened last time?" | `get_recent_history`, `get_file_history` |
| "What did I just do?" | `trace_checkpoint` (`save` / `complete`), `record_session` |

### MCP Resources & Prompts

- **Resources (`resources/list`, `resources/read`):** `trace://checkpoint`, `trace://rules`, `trace://routes`, `trace://overview`, `trace://decisions`, `trace://guardrails/status`
- **Prompts (`prompts/list`, `prompts/get`):** `resume-handoff`, `plan-change`, `architecture-audit`, `explain_task_context`

## 7. Errors

A tool that cannot answer returns a normal result marked as an error, with an explanation the agent can act on:

| Error | Cause | Fix |
|---|---|---|
| `path escapes the project root` | The path pointed outside the project | Use a path inside the root |
| `no such file in the index` | The file is not indexed | Check the path; see [what gets skipped](concepts.md#6-what-gets-skipped) |
| `symbol not found` | No definition of that name | Try `find_symbol` with a fragment |
| `cannot supersede "N"` | No decision with that number | List them with `search_decisions` |
| `project tools are unavailable …` | The root is your home directory or `/` | [Pin a project root](agents.md#5-agents-that-need-a-pinned-root) |

Nothing is ever a crash: a failing tool leaves the server and the other tools working.
