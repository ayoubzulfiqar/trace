# SCIP Live Validation — C#

- **Maturity:** `experimental`
- **Indexer:** `scip-dotnet`

## Install indexer

```bash
dotnet tool install --global scip-dotnet
```

## Run & ingest

```bash
scip-dotnet index
trace scip ingest index.scip --lang csharp
```

## Verify

`trace scip status` must show `csharp` with `maturity = experimental` and `scip_edges > 0`.

> **Promotion gate:** Do not promote `csharp` to `stable` until the overload-disambiguation fixture test passes on a machine with `scip-dotnet` installed.
