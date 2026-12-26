# Validation Status (Honest Ledger)

This document lists every capability that is **provisioned and unit/fixture-tested** in this repo vs. **not yet verified live**, along with the exact blocker and command to run live validation.

## Verified live / measured on this machine

| Check | Result | Command |
| --- | --- | --- |
| Synthetic 20-task benchmark | **63/63 (100.0%)**, MCP payload **39.4% smaller** (max `1,374`) | `./scripts/bench_discovery.sh` |
| Hybrid retrieval (`--new-signals`) | **63/63 (100.0%)**, MCP payload **29.8% smaller** (max `1,486`) | `./scripts/bench_discovery.sh --new-signals` |
| Real-repo benchmark — `spf13/cobra` (Go) | **44/45 (97.8%)**, **83.0% smaller payload** (max `1,800`) | `./target/release/trace bench --fixture benchmarks/repos/cobra --tasks benchmarks/cobra/tasks.json --json` |
| Real-repo benchmark — `pallets/flask` (Python) | **34/38 (89.5%)**, **89.1% smaller payload** (max `1,976`) | `./target/release/trace bench --fixture benchmarks/repos/flask --tasks benchmarks/flask/tasks.json --json` |
| Real-repo benchmark — `colinhacks/zod` (TypeScript) | **24/35 (68.6%)**, **93.0% smaller payload** (max `1,997`) | `./target/release/trace bench --fixture benchmarks/repos/zod --tasks benchmarks/zod/tasks.json --json` |
| Ranking Bug A/B/C regression tests | Passing | `cargo test --test ranking_fixes` |
| SCIP protobuf overload disambiguation (TS, Java, Go, Rust, C#, Kotlin) | Passing on protobuf fixtures | `cargo test --test scip_ingest` |
| Shared-graph bundled `topology.sqlite` + `role:security` | Passing | `cargo test --test shared_graph` |
| CI/CD gate (`--format github-actions`) | Exits `1` with inline `::error` annotation | `trace check --root <fixture> --format github-actions` |
| Coverage import (`lcov.info`) & `get_uncovered_callers` | Passing | `cargo test --test risk` |
| Data-flow pilot (FastAPI/SQLAlchemy/Postgres) | Passing | `cargo test --test dataflow` |

## Not yet run live (provisioned with gates)

| Validation | Blocker | Exact command to run |
| --- | --- | --- |
| Live billed real-agent token count (Phase 3.4) | No `ANTHROPIC_API_KEY` set in this environment | `ANTHROPIC_API_KEY=sk-... python3 benchmarks/agent_loop/validate_tokens.py --repo benchmarks/repos/cobra` (approx. cost `~$0.50`; see [`benchmarks/agent_loop/README.md`](../benchmarks/agent_loop/README.md)) |
| Live SCIP CLI indexing — TypeScript, Python, Java, Go, Rust, C#, Kotlin (Phase 1.2) | External indexers (`scip-typescript`, `scip-python`, `scip-java`, `scip-go`, `rust-analyzer`, `scip-dotnet`) not installed on this machine | See per-language guides under [`docs/scip/`](scip/) and verify with `trace scip status` |
| Neural embeddings (`bge-small-en-v1.5`, Phase 2.1) | `fastembed` / ONNX Runtime weights not linked into default offline build | Wire `dep:fastembed` under `[features] neural-embeddings` in `Cargo.toml` and run `cargo test --features neural-embeddings` |
| VS Code Marketplace publish & interactive UI test (Phase 3.1) | No VS Code Marketplace publisher credentials or GUI window | `cd editors/vscode && npx @vscode/vsce package` |
| GitHub PR bot live comment posting (Phase 3.3) | No live PR token/number in this environment | `GITHUB_TOKEN=... GITHUB_REPOSITORY=org/repo PR_NUMBER=N python3 scripts/pr_bot/pr_bot.py --repo . --checklist --post-github` |
