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

> **Honesty note:** No language is labeled `stable` until live end-to-end indexer runs (`scip-java`, `scip-go`, `rust-analyzer`, `scip-dotnet`, etc.) are executed and verified against real projects in CI. Today, overload-disambiguation merging and `resolution_tier = "scip_resolved"` propagation are verified via real `.scip` protobuf fixtures in `tests/scip_ingest.rs`.
