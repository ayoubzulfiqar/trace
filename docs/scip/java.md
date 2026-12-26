# SCIP Live Validation — Java

- **Maturity:** `experimental`
- **Indexer:** `scip-java`

## Install indexer

```bash
cs install scip-java
```

## Run & ingest

```bash
scip-java index
trace scip ingest index.scip --lang java
```

## Verify

`trace scip status` must show `java` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `java` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-java` installed.
