# Real-Agent Token Validation

## Status

**Not yet measured against a live LLM API in this environment.** Neither `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, nor `GEMINI_API_KEY` is configured on this machine, so no billed API calls were executed.

Per project honesty rules, the **76.7% discovery-turn token reduction** reported in [README.md](../README.md) remains explicitly labeled as **simulated** (request + MCP payload + `±6`-line snippet reads vs. full-file reads), and the **39.4% smaller MCP payload** remains the directly measured local MCP metric.

## Harness

A runnable minimal agent loop is committed at [`benchmarks/agent_loop/validate_tokens.py`](../benchmarks/agent_loop/validate_tokens.py):

- `with_trace`: exposes only `get_task_context` and `read_file`.
- `without_trace`: exposes only `list_files` and `read_file`.
- Records exact API-reported `usage.input_tokens + usage.output_tokens` and tool-call counts across 4 fixture tasks.
- Avoids large IDE system preambles (e.g. OpenCode's ~102k-token step preamble) so the measured delta reflects discovery cost directly.

## How to Run

```bash
# Offline wiring check
python3 benchmarks/agent_loop/validate_tokens.py --repo /path/to/fixture --dry-run

# Live measurement (requires API key)
ANTHROPIC_API_KEY=sk-... python3 benchmarks/agent_loop/validate_tokens.py --repo /path/to/fixture
```

Once run on a live API key, replace the placeholder table below with the measured output and update `README.md`:

| Task | Model | Tokens (without trace) | Tokens (with trace) | Reduction |
| --- | --- | ---: | ---: | ---: |
| *(pending live API run)* | — | — | — | — |
