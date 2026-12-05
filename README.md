# trace

**Your codebase, as facts an AI agent can look up.**

An AI agent working in your repository has to guess. It reads file after file to
find out what exists, it does not know your conventions, and it forgets
everything between sessions. trace fixes all three: it keeps an always-current
map of your code, the rules it must follow, and a record of what happened last
time — and serves them to any agent over the [Model Context
Protocol](https://modelcontextprotocol.io).

It runs entirely on your machine. No API keys, no network, no model inside.

**Documentation:** [Start here](docs/USAGE.md) · [All docs](docs/README.md) · [Tools](docs/tools.md) · [Commands](docs/cli.md) · [Rules](docs/rules.md) · [Changelog](CHANGELOG.md) · `man trace`

## Quick start

```bash
curl -fsSL https://raw.githubusercontent.com/ayoubzulfiqar/trace/main/install.sh | sh
cd ~/code/my-app && trace status
```

The installer sets up your agents for you. Restart the agent and it has 20 new
tools. That's it — there is nothing to configure and no index to build by hand.

## What it gives an agent

**1. Answers instead of guesses.** The agent asks a question and gets a fact:

| It wants to know | It asks | It gets |
|---|---|---|
| What's in this file? | `get_symbol_outline` | Every definition, with line numbers and signatures |
| Where is `createUser`? | `find_symbol` | File and line, ranked, even from a half-remembered name |
| What breaks if I change this? | `find_callers` | Every call site, with how sure it is |
| Who uses this file? | `find_importers` | Every importer |
| What endpoints exist? | `list_routes` | Method, path, handler, location |

A 2,000-line file costs a few hundred tokens this way instead of tens of
thousands.

**2. Guardrails it can't talk its way around.** You write the rule once:

```json
{ "rules": [{
  "id": "controllers-use-services",
  "target_path": "src/controllers/**",
  "forbidden_imports": ["src/db"],
  "message": "Controllers must go through the service layer.",
  "severity": "deny"
}]}
```

The agent calls `eval_plan` before it writes, and is told no — with the reason,
so it finds a legal way instead. The same check runs in CI as `trace check`.
See [Architectural rules](docs/rules.md).

**3. A memory.** `record_decision` writes an ADR into your repository so "why is
it like this?" has an answer next month. `trace_checkpoint` keeps volatile
in-flight progress in `.trace/checkpoint.json` (and reconciles uncommitted git
changes on `resume`) so another agent can take over seamlessly after a rate
limit or lockout. `record_session` logs what was done and what is unfinished,
so the next session starts informed instead of starting over. See
[Decisions](docs/decisions.md) and [Session memory](docs/memory.md).

## Speed

Asking "who calls this?" used to mean walking every call edge in the repository
— so the answer got slower as parts of the codebase that had nothing to do with
it grew. 2.7.0 looks names up instead. Measured on a synthetic graph of 5,000
files, 200,000 symbols and 1,000,000 call edges
(`cargo test --release --test perf -- --ignored`):

| Question the agent asks | 2.6.9 | 2.7.0 | Faster by |
|---|---|---|---|
| What does this call? (`find_callees`) | 135 ms | 3.7 µs | 36,000× |
| Who calls this? (`find_callers`) | 9.7 ms | 73 µs | 130× |
| …when nothing matches | 6.5 ms | 52 ns | 125,000× |
| Where is this defined? (`definitions`) | 4.5 ms | 1.6 µs | 2,800× |
| Find `Type::method` | 47.8 ms | 2.2 ms | 21× |
| Find by fuzzy name | 34.7 ms | 5.4 ms | 6× |
| Find by part of a name | 27.5 ms | 4.4 ms | 6× |
| Find by exact name | 28.8 ms | 7.0 ms | 4× |

Ranked name search still looks at every symbol, because it reports an exact
match count — so the work per symbol got cheap instead: no allocation per
candidate, and a 64-bit character-set filter that rejects most of them without
reading them.

Indexing keeps up on its own. On a 23,000-file, 800 MB repository (1.3M symbols,
1.8M call edges) with 12 cores:

| | Time | Why |
|---|---|---|
| First index | ~17 s | Every file parsed once, in parallel |
| Restart | ~1 s | Read back from SQLite; only what changed while it was down is re-parsed |
| Keeping current | ~60 ms | Unchanged files are never opened; a touched file is hashed, not re-parsed |

You never trigger this. trace refreshes itself before answering, so the index is
never stale and there are no manual rescans.

## Languages

Eighteen, every one with symbols, imports and call edges:

**Rust · Python · TypeScript · TSX · JavaScript · Go · Java · C · C++ · C# ·
Ruby · PHP · Kotlin · Swift · Scala · Dart · Elixir · Lua**

HTTP routes are read from the frameworks that dominate each one — Axum, Express,
NestJS, Next.js, FastAPI, Flask, Django, Gin, Spring, ASP.NET, Rails, Laravel,
Symfony, Phoenix, Vapor and more. Full table: [How it works](docs/concepts.md#5-supported-languages).

## The 20 tools

| Group | Tools |
|---|---|
| Find code | `get_symbol_outline` `find_symbol` `find_callers` `find_callees` `get_imports` `find_importers` `list_routes` `find_impact` `find_cycles` `get_repo_overview` |
| Check rules | `eval_plan` `list_rules` |
| Decisions | `search_decisions` `record_decision` |
| Memory | `trace_checkpoint` `record_session` `get_recent_history` `get_file_history` |
| Index | `scan_incremental` `scan_repo` |

Arguments, real responses and when to use each: [Tool reference](docs/tools.md).

## Install

**The one-liner above** works on Linux, macOS and Windows through Git Bash. It
picks the right build, checks its SHA-256, installs it, and registers trace with
the agents it finds. Re-run it to upgrade. Options such as `TRACE_VERSION`,
`TRACE_INSTALL_DIR` and `TRACE_NO_SETUP`:
[Configuration](docs/configuration.md#5-installer-options).

**Linux packages** — these also install the man page and shell completions:

| Distribution | Install |
|---|---|
| Debian / Ubuntu | `sudo apt install ./trace_2.9.0-1_amd64.deb` |
| Fedora | `sudo dnf install ./trace-2.9.0-1.x86_64.rpm` |
| Arch | `sudo pacman -U trace-2.9.0-1-x86_64.pkg.tar.zst` |

Download them from the [releases page](https://github.com/ayoubzulfiqar/trace/releases), or let the installer do it with `TRACE_PACKAGE=1`. Both amd64 and arm64 are built for Debian and Fedora.

**From source** (Rust 1.90+ and a C compiler):

```bash
git clone https://github.com/ayoubzulfiqar/trace.git && cd trace
cargo install --path . --locked
```

## Connecting agents

```bash
trace setup        # find installed agents and register trace with each
trace list-agents  # show what was detected, change nothing
```

Claude Code, Claude Desktop, Cursor, Windsurf, Gemini CLI, VS Code, OpenCode,
Codex CLI and Hermes are detected automatically. Your config is backed up first,
comments and key order survive, and your own customisations are kept.

Desktop agents that start without a working directory need the project named:
`trace setup --root ~/code/my-app`. Per-agent details and manual setup:
[Connecting agents](docs/agents.md).

## Commands

| Command | What it does |
|---|---|
| `trace status` | What trace sees in this project |
| `trace scan` | Index now and print the numbers (agents do this for you) |
| `trace check` | Enforce your rules — for CI and git hooks |
| `trace setup` | Register with your agents |
| `trace serve` | Speak MCP over stdio (agents run this, not you) |

Every command and flag, with exit codes: [CLI reference](docs/cli.md).

## Development

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Releases and the Debian/Fedora/Arch packages are built by CI on every `v*` tag.
How the code is laid out and how to add a language, tool or rule type:
[CONTRIBUTING.md](CONTRIBUTING.md). Security notes: [SECURITY.md](SECURITY.md).
Licensed under [MIT](LICENSE).
