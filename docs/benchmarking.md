# Benchmarking `trace`

## Built-in CLI (`trace bench`)

Run against the built-in multi-package fixture:

```bash
trace bench
trace bench --json
```

Run against your own repository by creating `.trace/bench_tasks.json` (or passing `--tasks <path>`):

```json
[
  {
    "label": "rename verify_token",
    "task_description": "Rename verify_token in src/auth/tokens.rs",
    "expected_symbols": ["verify_token", "require_auth"],
    "target_symbol": "verify_token",
    "target_file": "src/auth/tokens.rs",
    "category": "rename"
  }
]
```

Then run:

```bash
trace bench --fixture .
trace bench --fixture /path/to/repo --tasks benchmarks/<repo>/tasks.json --json
```

## Real-Repository Benchmark (3 repos, 3 languages, 20 tasks each)

Task definitions are committed under `benchmarks/<repo>/tasks.json` (4 each of `rename`, `add_field`, `bug_fix`, `refactor`, and `add_endpoint`). See [benchmarks/README.md](../benchmarks/README.md) for methodology and reproduction commands.

Measured on `trace 3.0.1` (`get_task_context` default mode, `max_tokens: 2000`, vs. 6-tool individual baseline) **before** and **after** fixing synthetic node deduplication, `source_class` filtering/weighting, and generic-word damping:

| Repo | Language | Recall (before) | Recall (after) | MCP payload (before → after) | Reduction | Max/call (after) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `spf13/cobra` | Go | 42/45 (93.3%) | **44/45 (97.8%)** | 29,811 → **19,577** | **83.0%** | 1,800 |
| `pallets/flask` | Python | 25/38 (65.8%) | **34/38 (89.5%)** | 33,220 → **22,185** | **89.1%** | 1,976 |
| `colinhacks/zod` | TypeScript | 17/35 (48.6%) | **24/35 (68.6%)** *(Tree-sitter & SCIP)* | 34,087 → **30,379** (TS) / **35,392** (SCIP) | **93.0%** (TS) / **98.2%** (SCIP) | 1,997 (TS) / 1,989 (SCIP) |

### Honest gap analysis

- `spf13/cobra` exceeds the ≥ 90% recall target (**97.8%**) with **83.0%** payload reduction.
- `pallets/flask` jumped **+23.7 pp** (65.8% → **89.5%**) while shrinking payload by 33.2%, sitting 0.5 pp shy of 90%.
- `colinhacks/zod` jumped **+20.0 pp** (48.6% → **68.6%**) with Tree-sitter-only and stayed **24/35 (68.6%)** with **90,163** live `scip-typescript` edges ingested (`1,992,039 → 35,392`, **98.2% smaller**). `scip-typescript` *did* resolve the cross-file callers (`$ZodUnion`, `$ZodOptional`, `$ZodNullable`), but `extract_scip_edges` attributed them to enclosing constructors instead of nested helper functions (`handleUnionResults`, `handleOptionalResult`), leaked property names (`checks0:`, `value1:`), and missed `objectUtil.mergeShapes`. See [docs/scip.md](scip.md#zod-typescript-scip-findings).

## Full 6-package / 20-task synthetic harness

`scripts/bench_discovery.sh` runs the standardized 6-package, 16-file (2,739 LOC), 20-task benchmark comparing `get_task_context` against 6 individual MCP tool calls per task. Pass `--new-signals` to inspect the `retrieval_signals` breakdown when `[retrieval] hybrid = true`:

```bash
./scripts/bench_discovery.sh
./scripts/bench_discovery.sh --new-signals
```
