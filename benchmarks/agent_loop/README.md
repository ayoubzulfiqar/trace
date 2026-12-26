# Real-Agent Token Validation Loop

Measures end-to-end API-reported tokens (`usage.input_tokens + usage.output_tokens`) for a minimal custom agent loop with **no 102k-token IDE preamble**.

```bash
# Verify MCP wiring offline (no API key required)
python3 benchmarks/agent_loop/validate_tokens.py --repo /path/to/fixture --dry-run

# Measure live billed tokens with Anthropic
ANTHROPIC_API_KEY=sk-... python3 benchmarks/agent_loop/validate_tokens.py --repo /path/to/fixture
```
