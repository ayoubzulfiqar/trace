# Real-Agent Token Validation Loop

Measures end-to-end API-reported tokens (`usage.input_tokens + usage.output_tokens`) for a minimal custom agent loop with **no 102k-token IDE preamble**.

## Prerequisites

- **`ANTHROPIC_API_KEY`** environment variable set in your shell.
- **`trace`** binary installed on `PATH` (or passed via `--trace-bin`).
- A repository fixture (e.g. `benchmarks/repos/cobra` or a local project).

> **Cost warning:** A live run makes real Anthropic API calls and **bills your account**. Approximate cost for the 4 fixture tasks (both `trace_enabled=true` and `trace_enabled=false`) is **~$0.50** on Claude Sonnet.

## Commands

```bash
# Dry-run: check API key presence, `trace` on PATH, and `get_task_context` in MCP tools/list (no API call)
python3 benchmarks/agent_loop/validate_tokens.py --repo benchmarks/repos/cobra --dry-run

# Live billed measurement
ANTHROPIC_API_KEY=sk-... python3 benchmarks/agent_loop/validate_tokens.py --repo benchmarks/repos/cobra
```

## Expected output format

One row per task per mode with `input_tokens`, `output_tokens`, and `trace_enabled` boolean:

```json
{
  "model": "claude-sonnet-4-20250514",
  "rows": [
    {
      "task": "rename verify_token",
      "trace_enabled": true,
      "input_tokens": 1240,
      "output_tokens": 185,
      "total_tokens": 1425,
      "tool_calls": 1
    },
    {
      "task": "rename verify_token",
      "trace_enabled": false,
      "input_tokens": 6810,
      "output_tokens": 210,
      "total_tokens": 7020,
      "tool_calls": 4
    }
  ]
}
```
