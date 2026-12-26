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

Measured on `trace 3.0.1` (`get_task_context` default mode, `max_tokens: 2000`, vs. 6-tool individual baseline):

| Repo | Language | Mode | Recall | Individual tokens | `get_task_context` tokens | Max/call |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `spf13/cobra` | Go | Tree-sitter only | **44/45 (97.8%)** | 115,380 | 19,577 | 1,800 |
| `pallets/flask` | Python | Tree-sitter only | **34/38 (89.5%)** | 204,332 | 22,185 | 1,976 |
| `colinhacks/zod` | TypeScript | Tree-sitter only | 25/33 (75.8%) | 436,460 | 30,426 | 1,997 |
| `colinhacks/zod` | TypeScript | SCIP enabled (`90,163` edges) | **27/33 (81.8%)** | 2,214,064 | 35,460 | 1,993 |

> Context cost stayed flat at ~35k tokens. The individual-tool baseline grew because SCIP now resolves more callers per query, which increases the number of files an agent would need to read if using individual tools. The 98.4% reduction is arithmetically correct but reflects a larger baseline, not a better tool.

### Three-language status (`≥ 85%`?)

**Not all three are ≥ 85% yet:**
- `spf13/cobra` (Go): **97.8%** (meets ≥ 85%)
- `pallets/flask` (Python): **89.5%** (meets ≥ 85%)
- `colinhacks/zod` (TypeScript): **81.8%** with SCIP (**75.8%** Tree-sitter-only) — **3.2 pp shy of 85%**

### Per-task Zod comparison (audited ground truth at `43ef188`)

After auditing `benchmarks/zod/tasks.json` (see [benchmarks/zod/README.md](../benchmarks/zod/README.md#corrections-ground-truth-audit-at-43ef188)):

- **Moved from miss to hit with SCIP:**
  - `rename cleanRegex`: `1/3` (Tree-sitter) → **`3/3`** (SCIP recovered `$ZodUnion`, `$ZodOptional`)
  - `rename escapeRegex`: `2/3` (Tree-sitter) → **`3/3`** (SCIP recovered `$ZodEnum`)
- **Displaced by budget with SCIP:**
  - `fix getParsedType null`: `2/2` (Tree-sitter) → `1/2` (SCIP pushed `getParsedType` past the 2,000-token budget)
- **Remaining misses (both modes):** `ZodIntersection`, `ZodCatch`, `ZodString`, `_safeEncodeAsync`, `_encode`

## Full 6-package / 20-task synthetic harness

`scripts/bench_discovery.sh` runs the standardized 6-package, 16-file (2,739 LOC), 20-task benchmark comparing `get_task_context` against 6 individual MCP tool calls per task. Pass `--new-signals` to inspect the `retrieval_signals` breakdown when `[retrieval] hybrid = true`:

```bash
./scripts/bench_discovery.sh
./scripts/bench_discovery.sh --new-signals
```
