# SCIP Live Validation — Rust

- **Maturity:** `experimental`
- **Indexer:** `rust-analyzer`

## Install indexer

```bash
rustup component add rust-analyzer
```

## Run & ingest

```bash
rust-analyzer scip .
trace scip ingest index.scip --lang rust
```

## Verify

`trace scip status` must show `rust` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `rust` to `stable` until the overload-disambiguation fixture test passes on a machine with `rust-analyzer` installed.
