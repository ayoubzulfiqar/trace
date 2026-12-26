# SCIP Live Validation — Kotlin

- **Maturity:** `experimental`
- **Indexer:** `scip-java`

## Install indexer

```bash
cs install scip-java
```

## Run & ingest

```bash
scip-java index
trace scip ingest index.scip --lang kotlin
```

## Verify

`trace scip status` must show `kotlin` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `kotlin` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-java` installed.
