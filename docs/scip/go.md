# SCIP Live Validation — Go

- **Maturity:** `experimental`
- **Indexer:** `scip-go`

## Install indexer

```bash
go install github.com/sourcegraph/scip-go/cmd/scip-go@latest
```

## Run & ingest

```bash
scip-go
trace scip ingest index.scip --lang go
```

## Verify

`trace scip status` must show `go` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `go` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-go` installed.
