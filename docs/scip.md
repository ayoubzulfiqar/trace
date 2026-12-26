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

Running `scip-typescript index --no-progress-bar packages/zod` against `colinhacks/zod` (`43ef188`) produced a 16 MB `index.scip` (`337` documents, `20,182` definitions, **`90,163` `scip_resolved` edges**). On the 20-task Zod benchmark, recall stayed **`24/35 (68.6%)`** (same as Tree-sitter-only; `validateFallback` was newly recovered while `getParsedType` fell past the 2,000-token budget; baseline individual payload grew `436,460 → 1,992,039` while `get_task_context` stayed `35,392` = **98.2% smaller**, max `1,989/call`).

Inspection of `scip_edges` exposed three concrete TypeScript SCIP patterns that `extract_scip_edges` does not yet resolve cleanly:

1. **Nested closure/helper attribution:** `scip-typescript` resolved `cleanRegex` callers correctly to `packages/zod/src/v4/core/schemas.ts`, but `extract_scip_edges` attributes occurrences to the nearest top-level exported definition (`$ZodUnion`, `$ZodOptional`, `$ZodNullable`) rather than the nested helper functions (`handleUnionResults`, `handleOptionalResult`).
2. **Object-literal property definitions leaking as callers:** Local anonymous property descriptors (e.g. `checks0:`, `value1:`, `path3:`) are emitted as SCIP definitions inside test/schema files and picked up as enclosing caller names.
3. **Namespace/barrel re-exports (`objectUtil.mergeShapes`):** `mergeShapes` returned `0` `scip_edges` rows because namespace-exported/re-exported helper references use descriptor paths that are not yet matched back to the local symbol name.
