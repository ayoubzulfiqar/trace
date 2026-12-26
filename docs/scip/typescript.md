# SCIP Live Validation — TypeScript

- **Maturity:** `experimental`
- **Indexer:** `scip-typescript`

## Install indexer

```bash
npm install -g @sourcegraph/scip-typescript
```

## Run & ingest

```bash
scip-typescript index
trace scip ingest index.scip --lang typescript
```

## Verify

`trace scip status` must show `typescript` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `typescript` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-typescript` installed.
