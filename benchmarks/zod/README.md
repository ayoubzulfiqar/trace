# Zod Benchmark Reproduction (Tree-sitter + SCIP)

## Install `scip-typescript`

```bash
npm install -g @sourcegraph/scip-typescript
# Or into a local temp prefix:
npm install --prefix /tmp/scip-ts-tool @sourcegraph/scip-typescript
```

## Generate & ingest SCIP index

```bash
cd benchmarks/repos/zod
scip-typescript index --no-progress-bar packages/zod
mkdir -p .trace
printf '[scip]\nenabled = true\n' > .trace/config.toml
trace scip ingest index.scip --lang typescript --root .
trace scip status --root .
```

## Run the benchmark

```bash
trace bench --fixture benchmarks/repos/zod --tasks benchmarks/zod/tasks.json --json
```

Measured on `colinhacks/zod` (`43ef188`):
- **Tree-sitter only:** `24/35 (68.6%)`, `436,460 → 30,379` tokens (`93.0%` smaller, max `1,997/call`)
- **SCIP enabled after fixes 1+2 (`90,163` `scip_resolved` edges, `0` property-suffix leaks):** `24/35 (68.6%)`, `2,214,064 → 35,460` tokens (`98.4%` smaller, max `1,993/call`)

See [`docs/scip.md`](../../docs/scip.md#zod-typescript-scip-findings) for why recall remained `68.6%` despite `90,163` resolved edges.
