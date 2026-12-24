# Benchmarking `trace`

## Built-in CLI (`trace bench`)

Run against the built-in multi-package fixture:

```bash
trace bench
trace bench --json
```

Run against your own repository by creating `.trace/bench_tasks.json`:

```json
[
  {
    "label": "rename verify_token",
    "task_description": "Rename verify_token in src/auth/tokens.rs",
    "expected_symbols": ["verify_token", "require_auth"],
    "target_symbol": "verify_token",
    "target_file": "src/auth/tokens.rs"
  }
]
```

Then run:

```bash
trace bench --fixture .
```

## Full 6-package / 20-task harness

`scripts/bench_discovery.sh` runs the standardized 6-package, 16-file (2,739 LOC), 20-task benchmark comparing `get_task_context` against 6 individual MCP tool calls per task. Pass `--new-signals` to inspect the `retrieval_signals` breakdown when `[retrieval] hybrid = true`:

```bash
./scripts/bench_discovery.sh
./scripts/bench_discovery.sh --new-signals
```
