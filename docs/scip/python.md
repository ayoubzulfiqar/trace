# SCIP Live Validation — Python

- **Maturity:** `experimental`
- **Indexer:** `scip-python`

## Install indexer

```bash
npm install -g @sourcegraph/scip-python
```

## Run & ingest

```bash
scip-python index .
trace scip ingest index.scip --lang python
```

## Verify

`trace scip status` must show `python` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `python` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-python` installed.
