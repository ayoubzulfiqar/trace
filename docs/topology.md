# Cross-repo topology

`trace` is single-repo and local-first by default. Cross-repo topology is an **opt-in** mode that lets one `trace` instance answer symbol, caller, and impact queries across multiple repositories from a shared `.trace/topology.sqlite` database while each repository keeps its own `.trace/trace.db`.

## Enabling topology

1. Enable the feature flag in `<workspace-root>/.trace/config.toml`:

   ```toml
   [topology]
   enabled = true
   ```

2. Scaffold `.trace/topology.json` by detecting project root markers (`Cargo.toml`, `go.mod`, `package.json`, `pyproject.toml`, `pom.xml`, `build.gradle`, `composer.json`, `Gemfile`, `mix.exs`, etc.) in sibling directories:

   ```bash
   trace topology init
   ```

   This writes `.trace/topology.json`:

   ```json
   {
     "version": 1,
     "projects": [
       { "name": "api", "path": "../api", "root_marker": "go.mod" },
       { "name": "web", "path": "../web", "root_marker": "package.json" }
     ]
   }
   ```

3. Index all registered projects into `.trace/topology.sqlite`:

   ```bash
   trace topology scan
   ```

   Pass `--json` for machine-readable statistics. Subsequent scans are incremental: unchanged files (matched by content hash) are skipped and deleted files are removed in place without duplicating rows.

## Dependency resolution

During `trace topology scan`, `trace` inspects project manifests to link cross-project dependencies:

- `package.json` (`dependencies`, `devDependencies`, `peerDependencies`, `file:` paths, and matching workspace package names)
- `go.mod` (`module`, `require`, and local `replace` directives)
- `Cargo.toml` (`path` dependencies and matching crate names)
- `pyproject.toml` (`[project].dependencies`)

Manifest-derived dependency edges carry `confidence = "manifest_only"` and `resolution_tier = "manifest_only"`. This means the edge reflects a package-level dependency declared in a manifest (`package.json`, `go.mod`, `Cargo.toml`, `pyproject.toml`), **not** a compiler-verified symbol resolution:

- A `manifest_only` edge tells you project A declares a dependency on project B, so downstream impact conservatively propagates to A.
- Cross-repo call sites reported by `find_cross_repo_callers` and `get_cross_repo_impact` use `confidence = "manifest_linked"` when the calling project declares a manifest dependency on the defining project, while keeping the underlying edge's `resolution_tier` (currently `tree_sitter`).
- Treat `manifest_only` and `manifest_linked` results as high-signal leads rather than compiler-proven guarantees (for example, re-exports, dynamic dispatch, or duplicate symbol names across packages are not disambiguated).

## MCP tools

When `[topology] enabled = true`:

- `list_projects()` — lists registered projects, root markers, existence, file/symbol counts, and index freshness.
- `find_cross_repo_callers(symbol, project?)` — returns definitions and callers across all registered projects, prioritizing `manifest_linked` cross-repo callers.
- `get_cross_repo_impact(symbol)` — computes transitive impacted projects and callers following call edges and manifest dependency edges.

When topology is enabled, the background daemon watcher also incrementally refreshes `.trace/topology.sqlite` on its watch interval while clients are connected.

## Database separation and backup / reset

| Database | Scope | Safe to delete? |
|---|---|---|
| `<project>/.trace/trace.db` | Single-repo index cache, sessions, events, checkpoint metrics | Yes — costs a re-index and loses session history |
| `<workspace>/.trace/topology.sqlite` | Cross-repo symbols, call edges, imports, manifest dependency edges | Yes — rebuild anytime with `trace topology scan` |

To reset only the topology index without touching any project's history:

```bash
rm -f .trace/topology.sqlite .trace/topology.sqlite-wal .trace/topology.sqlite-shm
trace topology scan
```
