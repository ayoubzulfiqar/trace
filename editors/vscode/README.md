# trace VS Code Extension (Preview)

Lightweight local-first extension that surfaces your `trace` code graph directly inside VS Code — **no AI agent required**.

## Features

- **Status bar** showing architectural violation count (updates on save; click to re-check)
- **Hover** on any symbol to see its callers and callees count and names
- **Commands**: `Trace: Find Callers`, `Trace: Find Callees`, `Trace: Check Architectural Violations`

## Usage & Packaging

Requires `trace` installed on `PATH` (or configured via `trace.binaryPath`) and `.trace/` initialized in the workspace.

```bash
cd editors/vscode
npx @vscode/vsce package
code --install-extension trace-code-graph-0.1.0.vsix
```

> **Note:** Marketplace publishing requires publisher credentials (`vsce publish`). This directory provides the ready-to-package preview extension.
