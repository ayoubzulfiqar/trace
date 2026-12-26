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

| Repo | Language | Commit | Tasks | Recall | MCP tokens (ind → ctx) | Payload reduction | Max tokens/call |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| `spf13/cobra` | Go | `7e34714` | 20 | **42/45 (93.3%)** | 115,380 → 29,811 | **74.2%** | 1,996 |
| `pallets/flask` | Python | `49943b5` | 20 | 25/38 (65.8%) | 204,332 → 33,220 | 83.7% | 1,999 |
| `colinhacks/zod` | TypeScript | `43ef188` | 20 | 17/35 (48.6%) | 436,460 → 34,087 | 92.2% | 1,983 |

### Honest gap analysis

`spf13/cobra` meets the ≥ 90% recall and ≥ 25% payload-reduction target on real code. `pallets/flask` (65.8%) and `colinhacks/zod` (48.6%) do **not** yet meet 90% recall. Inspection of missed tasks revealed three concrete ranking issues that the 2,739-LOC synthetic fixture did not expose:

1. **Duplicate `<module>` entries consume the token budget** (e.g. `src/flask/app.py <module>` appeared 9 times in `Add trace_id field to AppContext`, pushing out `AppContext` itself).
2. **`tests/` and `bench/` files outrank the explicitly named source file** (e.g. `packages/bench/*` and `*.test.ts` filled all top slots on Zod's `ZodError` and `datetime` tasks).
3. **Generic task words drown exact identifier matches** (e.g. `"JSON"` in `routes_command` matched `test_jsonify_*` functions across Flask's test suite).

These findings should be addressed in the ranking model before making broad cross-language recall claims on real repositories.

## Full 6-package / 20-task synthetic harness

`scripts/bench_discovery.sh` runs the standardized 6-package, 16-file (2,739 LOC), 20-task benchmark comparing `get_task_context` against 6 individual MCP tool calls per task. Pass `--new-signals` to inspect the `retrieval_signals` breakdown when `[retrieval] hybrid = true`:

```bash
./scripts/bench_discovery.sh
./scripts/bench_discovery.sh --new-signals
```
