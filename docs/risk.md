# Risk & coverage signals

Enabled via `.trace/config.toml`:

```toml
[risk]
enabled = false
```

## Signals & tables

- **Heuristic test coverage (`symbol_test_coverage`):** Detects test files by convention (`test`, `tests`, `_test.`, `_spec.`, `__tests__`, `spec/`, `test_`) and maps symbols referenced/imported by them.
- **Git churn (`file_churn`):** Counts commits touching each file over the last 90 days via local `git log`.
- **Complexity proxy:** Counts branching constructs (`if`, `else`, `match`, `for`, `while`, `&&`, `||`, etc.) in the symbol body.
- **Coupling:** Counts incoming/outgoing edges with compiler-verified `scip_resolved` edges weighted twice as heavily as Tree-sitter edges.

## MCP tools

- `assess_change_risk(symbol_or_file)` — returns `level` (`low | medium | high | critical`), `factors` (`blast_radius`, `complexity`, `churn_90d`, `test_coverage`, `coupling`), and actionable `recommendations` (including relevant ADRs).
- `compare_branches(base, head)` — computes a local symbol-level diff (`added`, `modified`, `removed`) from `git merge-base`, annotating modified symbols with blast radius and risk level.

When `[risk] enabled = true`, `get_task_context` attaches an optional `risk_summary` object derived from the top-ranked symbol.
