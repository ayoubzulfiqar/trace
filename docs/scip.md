# SCIP Compiler-Verified Edge Ingestion

`trace` decodes `.scip` binary indexes through the official `scip` Rust crate and merges compiler-verified edges (`resolution_tier = "scip_resolved"`) into SQLite (`scip_edges`). When a SCIP indexer is absent or disabled, `trace` falls back cleanly to Tree-sitter edges (`resolution_tier = "tree_sitter"`).

Enable SCIP query merging in `.trace/config.toml`:

```toml
[scip]
enabled = true
```

Inspect registered indexers, installed status, maturity, and stored edge counts:

```bash
trace scip status
trace scip status --json
```

Ingest a `.scip` file manually:

```bash
trace scip ingest index.scip --lang java
```

## Language Maturity Matrix

| Language | Indexer | Enabled | Maturity | Validation status |
| --- | --- | :---: | --- | --- |
| TypeScript | `scip-typescript` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| Python | `scip-python` | yes | `experimental` | Registry enabled; live external CLI not tested in CI |
| Java | `scip-java` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| Go | `scip-go` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| Rust | `rust-analyzer scip .` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| C# | `scip-dotnet` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| Kotlin | `scip-java` | yes | `experimental` | Protobuf overload-disambiguation integration test passing; live external CLI not tested in CI |
| Ruby | `scip-ruby` | no | `unsupported` | Registered placeholder only |

> **Honesty note:** No language is labeled `stable` until live end-to-end indexer runs (`scip-java`, `scip-go`, `rust-analyzer`, `scip-dotnet`, etc.) are executed and verified against real projects in CI. Today, overload-disambiguation merging and `resolution_tier = "scip_resolved"` propagation are verified via real `.scip` protobuf fixtures in `tests/scip_ingest.rs`, plus a live `scip-typescript` run against `colinhacks/zod` (`90,163` `scip_resolved` edges ingested).

## Zod TypeScript SCIP findings

Running `scip-typescript index --no-progress-bar packages/zod` against `colinhacks/zod` (`43ef188`) produced a 16 MB `index.scip` (`337` documents, `20,182` definitions, **`90,163` `scip_resolved` edges**).

After fixing innermost `enclosing_range` attribution (`1e16334`) and filtering object-literal property definitions (`e11ecba`):
- **Property-suffix caller leaks (`checks0:`, `value1:`, `path3:`):** **`0`** across all `90,163` edges.
- **Unmodified 20-task Zod benchmark:** Recall **`24/35 (68.6%)`**, individual MCP tokens `2,214,064 → 35,460` (**`98.4%` smaller**, max `1,993/call`).

### Residual gap (honest analysis)

Recall stayed below 85% (`68.6%`) for two distinct reasons:

1. **Ground-truth mismatch from original Phase 1.1 grep authoring:** In `packages/zod/src/v4/core/schemas.ts`, `cleanRegex` is actually called inside `util.defineLazyInternal(inst, "pattern", ...)` within `$ZodUnion` (line 2516), `$ZodOptional` (line 3987), and `$ZodNullable` (line 4078) — **not** inside sibling functions `handleUnionResults` (line 2462) or `handleOptionalResult` (line 3965). SCIP resolved the real callers accurately; the unchanged `tasks.json` still lists the sibling function names.
2. **Namespace/barrel re-exports & high-fan-out truncation:** `objectUtil.mergeShapes` still yields `0` `scip_edges` rows, and high-fan-out `getParsedType` SCIP edges push its own definition past the 2,000-token budget.
