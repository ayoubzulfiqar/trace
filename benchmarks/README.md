# Real-Repository Benchmarks

This directory holds ground-truth discovery task sets for real open-source repositories across three languages. Cloned repositories live under `benchmarks/repos/` (gitignored); task definitions are committed here for reproducibility.

## Corpus

| Repo | Language | Commit | Tasks | Categories |
| --- | --- | --- | ---: | --- |
| `pallets/flask` | Python | `49943b5` | 20 | 4 rename, 4 add_field, 4 bug_fix, 4 refactor, 4 add_endpoint |
| `spf13/cobra` | Go | `7e34714` | 20 | 4 rename, 4 add_field, 4 bug_fix, 4 refactor, 4 add_endpoint |
| `colinhacks/zod` | TypeScript | `43ef188` | 20 | 4 rename, 4 add_field, 4 bug_fix, 4 refactor, 4 add_endpoint |

## Task-Selection Methodology

- Tasks represent realistic change requests naming a concrete symbol and file (e.g. `"Rename find_best_app to resolve_default_app in src/flask/cli.py"`).
- Ground-truth `expected_symbols` are hand-annotated independently from `trace`'s index by inspecting actual source definitions and call sites in each repository.
- Each corpus contains 20 tasks with 4 tasks from each category: `rename`, `add_field`, `bug_fix`, `refactor`, and `add_endpoint` (CLI endpoints/commands for Cobra, validators/helpers for Zod).

## How to Reproduce

```bash
mkdir -p benchmarks/repos
git clone --depth 1 https://github.com/pallets/flask.git benchmarks/repos/flask
git clone --depth 1 https://github.com/spf13/cobra.git benchmarks/repos/cobra
git clone --depth 1 https://github.com/colinhacks/zod.git benchmarks/repos/zod

cargo build --release --bin trace
./target/release/trace bench --fixture benchmarks/repos/flask --tasks benchmarks/flask/tasks.json --json
./target/release/trace bench --fixture benchmarks/repos/cobra --tasks benchmarks/cobra/tasks.json --json
./target/release/trace bench --fixture benchmarks/repos/zod --tasks benchmarks/zod/tasks.json --json
```
