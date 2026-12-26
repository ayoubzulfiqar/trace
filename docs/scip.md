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

After fixing innermost `enclosing_range` attribution (`1e16334`), filtering object-literal property definitions (`e11ecba`), and auditing `benchmarks/zod/tasks.json` (`814d8e6`; see [corrections](../benchmarks/zod/README.md#corrections-ground-truth-audit-at-43ef188)):
- **Property-suffix caller leaks (`checks0:`, `value1:`, `path3:`):** **`0`** across all `90,163` edges.
- **Audited 20-task Zod benchmark:** Tree-sitter-only **`25/33 (75.8%)`** → SCIP enabled **`27/33 (81.8%)`** (`+6.0 pp`; `rename cleanRegex` jumped `1/3 → 3/3` and `rename escapeRegex` jumped `2/3 → 3/3`).

### Residual gaps

1. **Namespace/barrel re-exports:** `objectUtil.mergeShapes` still yields `0` `scip_edges` rows.
2. **High-fan-out ranking (not slack):** `getParsedType` SCIP displacement (`fix getParsedType null`: `2/2` Tree-sitter → `1/2` SCIP) is a **ranking** issue, not a `BUDGET_SLACK_TOKENS` issue (`BUDGET_SLACK_TOKENS = 50` left unchanged). Diagnostic output on `max_tokens = 2000`:
   - Returned payload: `2,078` estimated tokens (`34` entries, `truncated = true`, delta `-78`).
   - Lowest-ranked included entry: `ZodParsedType` (`kind = callee`, `score = 0.56`, `~56` tok).
   - Displaced `getParsedType` (`v3/helpers/util.ts`): rank `#57` (`score = 0.35`, `~64` tok, `tier = None`), strictly behind `0.81` `scip_resolved` callers and `0.56` callees (amplified by substring matches on `"typed"` and `"arrays"` in the task text).
   - Because `0.35 < 0.56`, the eviction rule rightly never fires — increasing `BUDGET_SLACK_TOKENS` would not recover `getParsedType`.
