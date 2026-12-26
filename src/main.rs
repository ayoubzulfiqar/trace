use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use serde_json::json;
use std::path::PathBuf;
use std::process::ExitCode;
use trace::invariant::{self, PlannedFile, Severity};
use trace::mcp::{Refresh, Server};

const LONG_ABOUT: &str = "\
Architectural memory engine — an MCP server for codebase structure, guardrails, decisions and session history.

trace gives AI coding agents structured, always-fresh knowledge of a repository (symbols, call graph, \
imports, HTTP routes), the project's architectural rules, its decision records (ADRs) and a log of \
earlier agent sessions. Register it once with `trace setup`; agents then launch `trace serve`, which \
connects them to one shared per-project daemon.";

const EXAMPLES: &str = "\
Examples:
  trace setup                          Register the MCP server with installed AI agents
  trace status                         Show index, rules, decisions and daemon state
  trace scan .                         Index the current project and print statistics
  trace check --strict                 Enforce architectural rules (non-zero exit on violations)
  git diff --name-only | xargs trace check
  trace service install ~/code/app     Keep a project's daemon running at login
  trace completions zsh > ~/.zfunc/_trace

Guide: https://github.com/ayoubzulfiqar/trace/blob/main/docs/USAGE.md";

#[derive(Parser)]
#[command(
    name = "trace",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("TRACE_GIT_SHA"), ")"),
    about = "Architectural memory engine — an MCP server for codebase structure, guardrails, decisions and session history",
    long_about = LONG_ABOUT,
    after_help = "Guide: https://github.com/ayoubzulfiqar/trace/blob/main/docs/USAGE.md",
    after_long_help = EXAMPLES
)]
struct Cli {
    #[command(subcommand)]
    cmd: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Serve MCP over stdio (proxies to the shared per-project daemon)
    Serve {
        /// Project root (default: $TRACE_ROOT, else discovered from the current directory)
        root: Option<PathBuf>,
        /// Serve in this process instead of through the daemon
        #[arg(long)]
        inline: bool,
    },
    /// Run the per-project background daemon (Unix socket)
    #[cfg_attr(not(unix), command(hide = true))]
    Daemon {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Exit after this many seconds without connections (0 = never)
        #[arg(long, default_value_t = 0)]
        idle_timeout: u64,
    },
    /// Index a repository (incrementally) and print statistics
    Scan {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Re-parse every file instead of only changed ones
        #[arg(long)]
        full: bool,
        /// Discard the cached index and rebuild it from scratch
        #[arg(long, conflicts_with = "full")]
        reset: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Check files against the architectural rules; exits 1 on blocking violations (CI / git hooks)
    Check {
        /// Files to check (default: every source file in the project)
        files: Vec<String>,
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Also fail on warnings
        #[arg(long)]
        strict: bool,
        /// Also check for circular module imports
        #[arg(long)]
        cycles: bool,
        /// Fail if any symbol in the checked files has transitive blast radius above this threshold
        #[arg(long)]
        max_blast_radius: Option<usize>,
        /// Output format: text, json, or github-actions
        #[arg(long, default_value = "text")]
        format: String,
        /// Stamp vouch_status on the active checkpoint based on the check result
        #[arg(long)]
        vouch: bool,
        /// Machine-readable output (shorthand for --format json)
        #[arg(long)]
        json: bool,
    },
    /// Show project, index, rules, decisions, history and daemon status
    Status {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Initialize trace in a repository (scan, starter architectural rules, project agent rules)
    Init {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Preview changes without writing files
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Diagnose project root, index cache, checkpoint health, rules, git and agent setup
    Doctor {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Manage execution history in .trace/trace.db
    History {
        #[command(subcommand)]
        action: HistoryAction,
    },
    /// Register trace with installed AI agents
    Setup {
        /// Show what would change without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Remove the trace entry from every agent instead
        #[arg(long)]
        remove: bool,
        /// Pin a project root in the registered command (default: agents' working directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Write (or remove) the recommended trace workflow block in AGENTS.md / CLAUDE.md
        #[arg(long)]
        project_rules: bool,
    },
    /// Inspect or clear the active cross-agent execution checkpoint
    Checkpoint {
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// List discovered AI agents and whether trace is configured (read-only)
    ListAgents,
    /// Manage the per-project system service (systemd user unit / launchd agent)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Cross-repo topology indexing (.trace/topology.json and .trace/topology.sqlite)
    Topology {
        #[command(subcommand)]
        action: TopologyAction,
    },
    /// SCIP compiler-verified index ingestion and status
    Scip {
        #[command(subcommand)]
        action: ScipAction,
    },
    /// [Experimental] Publish a portable read-only SQLite snapshot + manifest
    Publish {
        /// Output directory for snapshot.sqlite and manifest.json (default: [shared_graph].location)
        #[arg(long)]
        to: Option<PathBuf>,
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Optional shared secret token recorded as a hash in manifest.json
        #[arg(long)]
        token: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// [Experimental] Connect this workspace to a published read-only graph snapshot
    Connect {
        /// Directory containing snapshot.sqlite and manifest.json
        location: PathBuf,
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Fall back to local indexing when snapshot is older than this many seconds
        #[arg(long)]
        max_staleness_secs: Option<u64>,
        /// Optional shared secret token matching the published manifest
        #[arg(long)]
        token: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// [Experimental] Disconnect from a shared graph snapshot and revert to local-only mode
    Disconnect {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Manage the SQLite FTS5 BM25 retrieval index
    Bm25 {
        #[command(subcommand)]
        action: Bm25Action,
    },
    /// Manage local offline symbol embeddings (.trace/models/)
    Embeddings {
        #[command(subcommand)]
        action: EmbeddingsAction,
    },
    /// Manage learned symbol usefulness counters
    Usefulness {
        #[command(subcommand)]
        action: UsefulnessAction,
    },
    /// Run the built-in discovery benchmark on the default fixture or a custom repo
    Bench {
        /// Optional path to a repo containing `.trace/bench_tasks.json` (or paired with `--tasks`)
        #[arg(long)]
        fixture: Option<PathBuf>,
        /// Optional explicit path to a tasks JSON file
        #[arg(long)]
        tasks: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Import real line-level test coverage reports (lcov.info, coverage.json, coverage.xml)
    Coverage {
        #[command(subcommand)]
        action: CoverageAction,
    },
    /// Audit agent configuration files (CLAUDE.md, AGENTS.md, .cursorrules, opencode.json, ...)
    AuditConfig {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Print a shell completion script (bash, zsh, fish, elvish, powershell)
    Completions {
        /// Target shell
        shell: clap_complete::Shell,
    },
    /// Print the man page (roff) to stdout
    Man,
}

#[derive(Subcommand)]
enum CheckpointAction {
    /// Show the active volatile checkpoint and uncommitted git state
    Status {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// List active and parked checkpoints
    List {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Verify the active checkpoint against architectural rules and syntax parsing
    Vouch {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Clear the active volatile checkpoint (.trace/checkpoint.json)
    Clear {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum HistoryAction {
    /// Prune recorded sessions and events older than N days
    Prune {
        /// Retention window in days
        #[arg(long, default_value_t = 30)]
        days: u64,
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install and start a service running the daemon for a project
    Install {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
    },
    /// Stop and remove the project's service
    Uninstall {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
    },
    /// Show whether the project's service is installed and running
    Status {
        /// Project root (default: discovered from the current directory)
        root: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TopologyAction {
    /// Scaffold .trace/topology.json by detecting root markers in sibling directories
    Init {
        /// Workspace root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Index all registered projects into .trace/topology.sqlite
    Scan {
        /// Workspace root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum CoverageAction {
    /// Import lcov.info, pytest-cov coverage.json, or Cobertura coverage.xml
    Import {
        /// Path to the coverage report file
        path: PathBuf,
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ScipAction {
    /// Ingest a .scip protobuf index file
    Ingest {
        /// Path to the .scip index file
        path: PathBuf,
        /// Source language (typescript, python, java, go, rust, csharp, kotlin)
        #[arg(long)]
        lang: String,
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Show installed SCIP indexers, maturity labels, and persisted SCIP edge counts
    Status {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Fail on any stable language with zero SCIP edges even if its indexer is not on PATH
        #[arg(long)]
        strict: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Bm25Action {
    /// Rebuild the FTS5 BM25 table from the current structural index
    Reindex {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum EmbeddingsAction {
    /// Precompute local offline dense embeddings into symbol_embeddings
    Build {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum UsefulnessAction {
    /// Clear all recorded co-access usefulness counters
    Reset {
        /// Project root (default: discovered from the current directory)
        #[arg(long)]
        root: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

/// Resolve the project root: explicit argument, then `$TRACE_ROOT`, then
/// upward discovery from the current directory, then the current directory.
fn resolve_root(explicit: Option<PathBuf>) -> Result<PathBuf> {
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    let explicit = explicit.or_else(|| {
        std::env::var_os("TRACE_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    match explicit {
        Some(path) => {
            let abs = if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            };
            if !abs.is_dir() {
                bail!(
                    "project root {} does not exist or is not a directory",
                    abs.display()
                );
            }
            Ok(abs.canonicalize()?)
        }
        None => Ok(trace::root::resolve(None, &cwd).unwrap_or(cwd)),
    }
}

/// CLI subcommands should die quietly on a closed pipe (`trace ... | head`)
/// like any Unix tool; the servers keep Rust's default (SIGPIPE ignored, so
/// a vanished client surfaces as a write error instead of killing them).
#[cfg(unix)]
fn restore_default_sigpipe() {
    // SAFETY: called before any threads are spawned; only resets a disposition.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    #[cfg(unix)]
    if !matches!(cli.cmd, Commands::Serve { .. } | Commands::Daemon { .. }) {
        restore_default_sigpipe();
    }
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Commands::Serve { root, inline } => {
            let root = resolve_root(root)?;
            eprintln!(
                "trace {} MCP server — root: {}",
                env!("CARGO_PKG_VERSION"),
                root.display()
            );
            if inline {
                trace::daemon::run_stdio(root)?;
            } else {
                trace::daemon::run_shim(root)?;
            }
        }
        Commands::Daemon { root, idle_timeout } => {
            let root = resolve_root(root)?;
            #[cfg(unix)]
            {
                let timeout =
                    (idle_timeout > 0).then(|| std::time::Duration::from_secs(idle_timeout));
                trace::daemon::run_daemon(root, timeout)?;
            }
            #[cfg(not(unix))]
            {
                let _ = (root, idle_timeout);
                bail!("daemon mode needs Unix sockets (Linux/macOS); `trace serve` runs inline on this platform");
            }
        }
        Commands::Scan {
            root,
            full,
            reset,
            json,
        } => return scan(resolve_root(root)?, full, reset, json),
        Commands::Check {
            files,
            root,
            strict,
            cycles,
            max_blast_radius,
            format,
            vouch,
            json,
        } => {
            return check(
                resolve_root(root)?,
                files,
                strict,
                cycles,
                max_blast_radius,
                if json { "json".to_string() } else { format },
                vouch,
            )
        }
        Commands::Status { root, json } => return status(resolve_root(root)?, json),
        Commands::Init {
            root,
            dry_run,
            json,
        } => return init_cmd(resolve_root(root)?, dry_run, json),
        Commands::Doctor { root, json } => return doctor(resolve_root(root)?, json),
        Commands::History { action } => match action {
            HistoryAction::Prune { days, root, json } => {
                return history_prune(resolve_root(root)?, days, json)
            }
        },
        Commands::Setup {
            dry_run,
            remove,
            root,
            project_rules,
        } => {
            let root = root.map(|r| resolve_root(Some(r))).transpose()?;
            trace::setup::run(&trace::setup::SetupOptions {
                dry_run,
                remove,
                root,
                project_rules,
            })?;
        }
        Commands::Checkpoint { action } => match action {
            CheckpointAction::Status { root, json } => {
                return checkpoint_status(&resolve_root(root)?, json)
            }
            CheckpointAction::List { root, json } => {
                return checkpoint_list(&resolve_root(root)?, json)
            }
            CheckpointAction::Vouch { root, json } => {
                return checkpoint_vouch(&resolve_root(root)?, json)
            }
            CheckpointAction::Clear { root, json } => {
                return checkpoint_clear(&resolve_root(root)?, json)
            }
        },
        Commands::ListAgents => trace::setup::list_agents()?,
        Commands::Service { action } => match action {
            ServiceAction::Install { root } => trace::service::install(&resolve_root(root)?)?,
            ServiceAction::Uninstall { root } => trace::service::uninstall(&resolve_root(root)?)?,
            ServiceAction::Status { root } => trace::service::status(&resolve_root(root)?)?,
        },
        Commands::Topology { action } => match action {
            TopologyAction::Init { root, json } => {
                return topology_init(resolve_root(root)?, json)
            }
            TopologyAction::Scan { root, json } => {
                return topology_scan(resolve_root(root)?, json)
            }
        },
        Commands::Scip { action } => match action {
            ScipAction::Ingest {
                path,
                lang,
                root,
                json,
            } => return scip_ingest_cmd(resolve_root(root)?, path, lang, json),
            ScipAction::Status { root, strict, json } => {
                return scip_status_cmd(resolve_root(root)?, strict, json)
            }
        },
        Commands::Publish {
            to,
            root,
            token,
            json,
        } => return publish_cmd(resolve_root(root)?, to, token, json),
        Commands::Connect {
            location,
            root,
            max_staleness_secs,
            token,
            json,
        } => return connect_cmd(resolve_root(root)?, location, max_staleness_secs, token, json),
        Commands::Disconnect { root, json } => return disconnect_cmd(resolve_root(root)?, json),
        Commands::Bm25 { action } => match action {
            Bm25Action::Reindex { root, json } => {
                return bm25_reindex_cmd(resolve_root(root)?, json)
            }
        },
        Commands::Embeddings { action } => match action {
            EmbeddingsAction::Build { root, json } => {
                return embeddings_build_cmd(resolve_root(root)?, json)
            }
        },
        Commands::Usefulness { action } => match action {
            UsefulnessAction::Reset { root, json } => {
                return usefulness_reset_cmd(resolve_root(root)?, json)
            }
        },
        Commands::Bench {
            fixture,
            tasks,
            json,
        } => return bench_cmd(fixture, tasks, json),
        Commands::Coverage { action } => match action {
            CoverageAction::Import { path, root, json } => {
                return coverage_import_cmd(resolve_root(root)?, path, json)
            }
        },
        Commands::AuditConfig { root, json } => {
            return audit_config_cmd(resolve_root(root)?, json)
        }
        Commands::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "trace", &mut std::io::stdout());
        }
        Commands::Man => {
            clap_mangen::Man::new(Cli::command()).render(&mut std::io::stdout())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn scan(root: PathBuf, full: bool, reset: bool, as_json: bool) -> Result<ExitCode> {
    let server = Server::new(root.clone());
    if let Some(reason) = server.blocked_reason() {
        bail!("{reason}");
    }
    if !as_json {
        eprintln!("Scanning {} ...", root.display());
    }
    let mode = match (reset, full) {
        (true, _) => Refresh::Reset,
        (_, true) => Refresh::Full,
        _ => Refresh::Now,
    };
    let stats = server
        .ensure_index(mode)
        .map_err(anyhow::Error::msg)?
        .unwrap_or_default();
    let index = server.index_stats();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "scan": stats, "index": index }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "Scan complete: {} files ({} parsed, {} unchanged, {} touched, {} removed), {} errors, {}ms",
        stats.files_total, stats.reparsed, stats.skipped, stats.touched, stats.removed, stats.errors, stats.elapsed_ms
    );
    if stats.oversized > 0 {
        println!("  Skipped {} file(s) over the size limit", stats.oversized);
    }
    println!("  Symbols:    {}", index.symbols);
    println!("  Imports:    {}", index.imports);
    println!("  Call edges: {}", index.call_edges);
    println!("  Routes:     {}", index.routes);
    if !index.languages.is_empty() {
        let langs: Vec<String> = index
            .languages
            .iter()
            .map(|(l, n)| format!("{l} {n}"))
            .collect();
        println!("  Languages:  {}", langs.join(", "));
    }
    if index.files_with_parse_errors > 0 {
        println!(
            "  {} file(s) had syntax errors (facts may be partial)",
            index.files_with_parse_errors
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn check(
    root: PathBuf,
    files: Vec<String>,
    strict: bool,
    check_cycles: bool,
    max_blast_radius: Option<usize>,
    format: String,
    vouch: bool,
) -> Result<ExitCode> {
    let cwd = std::env::current_dir()?;
    let planned: Vec<PlannedFile> = if files.is_empty() {
        trace::scan::collect_files(&root)
            .files
            .into_iter()
            .map(|f| PlannedFile::path(f.rel))
            .collect()
    } else {
        files
            .into_iter()
            .map(|f| {
                // Paths are relative to the current directory when they exist there.
                let local = cwd.join(&f);
                PlannedFile::path(if local.exists() {
                    local.to_string_lossy().into_owned()
                } else {
                    f
                })
            })
            .collect()
    };
    let result = invariant::eval_plan(&root, &planned);
    let cycles = if check_cycles {
        let server = Server::new(root.clone());
        server.graph_cycles().map_err(anyhow::Error::msg)?
    } else {
        Vec::new()
    };
    let mut blast_exceedances: Vec<(String, String, usize)> = Vec::new();
    if let Some(limit) = max_blast_radius {
        let (graph, _) = trace::scan::scan_repo(&root);
        for pf in &planned {
            let rel = pf
                .path
                .strip_prefix(&root.to_string_lossy().into_owned())
                .unwrap_or(&pf.path)
                .trim_start_matches('/')
                .replace('\\', "/");
            if let Some(idx) = graph.file(&rel) {
                for sym in &idx.facts.symbols {
                    let radius = graph.find_impact(&sym.name, 3).impacted_files.len();
                    if radius > limit {
                        blast_exceedances.push((rel.clone(), sym.name.clone(), radius));
                    }
                }
            }
        }
    }
    let failed = !result.allowed
        || (strict && result.warnings > 0)
        || !cycles.is_empty()
        || !blast_exceedances.is_empty();

    if vouch {
        if let Ok(Some(_)) = trace::checkpoint::load_checkpoint(&root) {
            let status = if failed {
                trace::checkpoint::VouchStatus::Failed
            } else {
                trace::checkpoint::VouchStatus::Vouched
            };
            let _ = trace::checkpoint::save_checkpoint(
                &root,
                trace::checkpoint::SaveCheckpointInput {
                    vouch_status: Some(status),
                    ..Default::default()
                },
            );
        }
    }

    match format.as_str() {
        "json" => {
            let mut out = serde_json::to_value(&result)?;
            if check_cycles {
                out["cycles"] = json!(cycles);
            }
            if max_blast_radius.is_some() {
                out["blast_radius_exceeded"] = json!(blast_exceedances
                    .iter()
                    .map(|(f, s, r)| json!({ "file": f, "symbol": s, "blast_radius": r }))
                    .collect::<Vec<_>>());
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        "github-actions" => {
            for v in &result.violations {
                let level = match v.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Info => "notice",
                };
                let line_attr = v.line.map(|l| format!(",line={l}")).unwrap_or_default();
                let file_attr = if v.file.is_empty() {
                    String::new()
                } else {
                    format!("file={}{line_attr},", v.file)
                };
                let msg = if v.message.is_empty() {
                    v.detail.clone()
                } else {
                    format!("{} — {}", v.detail, v.message)
                }
                .replace('\n', " ");
                println!("::{level} {file_attr}title=trace[{}]::{}", v.rule_id, msg);
            }
            for cycle in &cycles {
                println!("::error title=trace[cycle]::{}", cycle.join(" -> "));
            }
            for (file, sym, radius) in &blast_exceedances {
                println!(
                    "::error file={file},title=trace[blast-radius]::Symbol `{sym}` blast radius {radius} exceeds threshold {}",
                    max_blast_radius.unwrap_or(0)
                );
            }
            if failed {
                println!(
                    "::error title=trace[summary]::{} error(s), {} warning(s), {} cycle(s), {} blast-radius violation(s)",
                    result.errors,
                    result.warnings,
                    cycles.len(),
                    blast_exceedances.len()
                );
            }
        }
        _ => {
            for v in &result.violations {
                let location = match v.line {
                    Some(line) if !v.file.is_empty() => format!("{}:{line}", v.file),
                    _ if !v.file.is_empty() => v.file.clone(),
                    _ => "(config)".to_string(),
                };
                let severity = match v.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Info => "info",
                };
                let message = if v.message.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", v.message)
                };
                println!(
                    "{location}: {severity}[{}]: {}{message}",
                    v.rule_id, v.detail
                );
            }
            for cycle in &cycles {
                println!("cycle: {}", cycle.join(" -> "));
            }
            for (file, sym, radius) in &blast_exceedances {
                println!(
                    "{file}: error[blast-radius]: `{sym}` blast radius {radius} exceeds threshold {}",
                    max_blast_radius.unwrap_or(0)
                );
            }
            for rejected in &result.rejected_files {
                eprintln!("skipped: {rejected}");
            }
            if result.rules_loaded == 0
                && result.config_error.is_none()
                && !check_cycles
                && max_blast_radius.is_none()
            {
                println!("No architectural rules defined (.architectural-rules.json/.yaml or [[rules]] in trace.toml).");
            } else {
                println!(
                    "{}: {} error(s), {} warning(s), {} info across {} file(s) and {} rule(s){}{}",
                    if failed { "FAILED" } else { "OK" },
                    result.errors,
                    result.warnings,
                    result.infos,
                    result.files_evaluated,
                    result.rules_loaded,
                    if check_cycles {
                        format!(", {} cycle(s)", cycles.len())
                    } else {
                        String::new()
                    },
                    if max_blast_radius.is_some() {
                        format!(", {} blast-radius violation(s)", blast_exceedances.len())
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn status(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let server = Server::new(root.clone());
    let blocked = server.blocked_reason().map(str::to_string);
    let (indexed_files, sessions) = server.store_counts();
    let cp_stats = server.checkpoint_stats();
    let rules = invariant::RulesConfig::load(&root);
    let decisions = trace::adr::list_decisions(&root);
    let daemon = trace::daemon::daemon_status(&root);
    let checkpoint = trace::checkpoint::load_checkpoint(&root).ok().flatten();
    let rules_json = match &rules {
        Ok(loaded) => json!({
            "source": loaded.source.as_ref().map(|p| p.display().to_string()),
            "count": loaded.config.rules.len(),
        }),
        Err(e) => json!({ "error": e }),
    };
    let checkpoint_json = checkpoint.as_ref().map(|cp| {
        json!({
            "task_id": cp.task_id,
            "goal": cp.goal,
            "status": cp.status,
            "vouch_status": cp.vouch_status,
            "updated_at": cp.updated_at,
            "last_agent": cp.last_agent,
            "handoff_count": cp.handoff_count,
        })
    });
    let report = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "root": root.display().to_string(),
        "blocked": blocked,
        "state_dir": root.join(".trace").display().to_string(),
        "indexed_files": indexed_files,
        "sessions": sessions,
        "checkpoint_stats": cp_stats,
        "rules": rules_json,
        "decisions": decisions.len(),
        "decisions_dir": trace::adr::decisions_dir(&root).display().to_string(),
        "checkpoint": checkpoint_json,
        "daemon": {
            "running": daemon.running,
            "pid": daemon.pid,
            "socket": daemon.socket.display().to_string(),
        },
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(ExitCode::SUCCESS);
    }
    println!("trace {}", env!("CARGO_PKG_VERSION"));
    println!("  Project root:  {}", root.display());
    if let Some(reason) = &blocked {
        println!("  ⚠ {reason}");
    }
    println!(
        "  Indexed files: {indexed_files} (cached in {}/trace.db)",
        root.join(".trace").display()
    );
    match &rules {
        Ok(loaded) => match &loaded.source {
            Some(src) => println!(
                "  Rules:         {} from {}",
                loaded.config.rules.len(),
                src.display()
            ),
            None => println!("  Rules:         none defined"),
        },
        Err(e) => println!("  Rules:         INVALID — {e}"),
    }
    println!(
        "  Decisions:     {} in {}",
        decisions.len(),
        trace::adr::decisions_dir(&root).display()
    );
    println!(
        "  Sessions:      {sessions} (completed checkpoints: {}, handoffs: {})",
        cp_stats.completed_tasks, cp_stats.total_handoffs
    );
    match &checkpoint {
        Some(cp) => println!(
            "  Checkpoint:    {} ({:?}, {:?}) — {}",
            cp.task_id, cp.status, cp.vouch_status, cp.goal
        ),
        None => println!("  Checkpoint:    none active"),
    }
    if daemon.running {
        let pid = daemon
            .pid
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default();
        println!(
            "  Daemon:        running{pid} on {}",
            daemon.socket.display()
        );
    } else {
        println!("  Daemon:        not running (starts on demand with `trace serve`)");
    }
    Ok(ExitCode::SUCCESS)
}

fn checkpoint_status_value(root: &std::path::Path) -> Result<serde_json::Value> {
    let outcome =
        trace::checkpoint::load_checkpoint_or_quarantine(root).map_err(anyhow::Error::msg)?;
    let git = trace::checkpoint::reconcile_with_checkpoint(root, outcome.checkpoint.as_ref());
    Ok(json!({
        "has_active_checkpoint": outcome.checkpoint.is_some(),
        "checkpoint": outcome.checkpoint,
        "recovered_corrupt_checkpoint": outcome.quarantined_corrupt,
        "git_available": git.git_available,
        "uncheckpointed_dirty_files": git.uncheckpointed_dirty_files,
        "diff_summary": git.diff_summary,
        "git_drift": git.git_drift,
    }))
}

fn checkpoint_status(root: &std::path::Path, as_json: bool) -> Result<ExitCode> {
    let value = checkpoint_status_value(root)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(moved) = value["recovered_corrupt_checkpoint"].as_str() {
        println!("⚠ Quarantined corrupt checkpoint to {moved}");
    }
    if value["has_active_checkpoint"].as_bool() == Some(true) {
        let cp = &value["checkpoint"];
        println!(
            "Checkpoint: {} ({}, {})",
            cp["task_id"].as_str().unwrap_or(""),
            cp["status"].as_str().unwrap_or(""),
            cp["vouch_status"].as_str().unwrap_or(""),
        );
        println!("  Goal:       {}", cp["goal"].as_str().unwrap_or(""));
        println!("  Updated at: {}", cp["updated_at"].as_str().unwrap_or(""));
        if let Some(agent) = cp["last_agent"].as_str() {
            println!("  Last agent: {agent}");
        }
        if let Some(next) = cp.get("next_step").filter(|v| !v.is_null()) {
            println!(
                "  Next step:  {} — {}",
                next["file"].as_str().unwrap_or(""),
                next["instruction"].as_str().unwrap_or("")
            );
        }
    } else {
        println!("No active checkpoint.");
    }
    if let Some(dirty) = value["uncheckpointed_dirty_files"].as_array() {
        if !dirty.is_empty() {
            println!("  Uncheckpointed dirty files ({}):", dirty.len());
            for f in dirty {
                println!(
                    "    [{}] {}",
                    f["git_status"].as_str().unwrap_or("?"),
                    f["path"].as_str().unwrap_or("")
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn checkpoint_list(root: &std::path::Path, as_json: bool) -> Result<ExitCode> {
    let items = trace::checkpoint::list_checkpoints(root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "total": items.len(), "checkpoints": items }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if items.is_empty() {
        println!("No checkpoints found.");
        return Ok(ExitCode::SUCCESS);
    }
    for item in items {
        let marker = if item.active { "*" } else { " " };
        println!(
            "{marker} {} ({:?}, {:?}, handoffs={}) — {}",
            item.task_id, item.status, item.vouch_status, item.handoff_count, item.goal
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn checkpoint_vouch(root: &std::path::Path, as_json: bool) -> Result<ExitCode> {
    let report = trace::checkpoint::vouch_checkpoint(root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Checkpoint '{}': {:?} ({} file(s), {} error(s), {} warning(s), {} parse error(s))",
            report.task_id,
            report.vouch_status,
            report.files_checked,
            report.errors,
            report.warnings,
            report.parse_errors
        );
        for reason in &report.failure_reasons {
            println!("  - {reason}");
        }
    }
    Ok(if report.allowed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn history_prune(root: PathBuf, days: u64, as_json: bool) -> Result<ExitCode> {
    let server = Server::new(root);
    let max_age_ms = (days as i64).saturating_mul(86_400_000);
    let pruned = server
        .prune_history(max_age_ms)
        .map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "pruned_sessions": pruned, "days": days }))?
        );
    } else {
        println!("Pruned {pruned} session(s) older than {days} day(s).");
    }
    Ok(ExitCode::SUCCESS)
}

fn doctor_report(root: &std::path::Path) -> serde_json::Value {
    let server = Server::new(root.to_path_buf());
    let blocked = server.blocked_reason().map(str::to_string);
    let (indexed_files, sessions) = server.store_counts();
    let cp_stats = server.checkpoint_stats();
    let rules = invariant::RulesConfig::load(root);
    let cp_outcome = trace::checkpoint::load_checkpoint_or_quarantine(root);
    let git = trace::checkpoint::reconcile_with_checkpoint(
        root,
        cp_outcome.as_ref().ok().and_then(|o| o.checkpoint.as_ref()),
    );
    let daemon = trace::daemon::daemon_status(root);
    let trace_dir_ok = root.join(".trace").is_dir();
    let rules_ok = rules.is_ok();
    let cp_ok = cp_outcome
        .as_ref()
        .is_ok_and(|o| o.quarantined_corrupt.is_none());
    let healthy = blocked.is_none() && rules_ok && cp_ok;

    json!({
        "healthy": healthy,
        "root": root.display().to_string(),
        "blocked": blocked,
        "trace_dir_present": trace_dir_ok,
        "indexed_files": indexed_files,
        "sessions": sessions,
        "checkpoint_stats": cp_stats,
        "rules_valid": rules_ok,
        "rules_error": rules.as_ref().err(),
        "checkpoint_valid": cp_ok,
        "active_checkpoint": cp_outcome.as_ref().ok().and_then(|o| o.checkpoint.as_ref().map(|c| c.task_id.clone())),
        "git_available": git.git_available,
        "uncheckpointed_dirty_files": git.uncheckpointed_dirty_files.len(),
        "daemon_running": daemon.running,
    })
}

fn doctor(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let report = doctor_report(&root);
    let healthy = report["healthy"].as_bool() == Some(true);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "trace doctor — {}",
            if healthy { "OK" } else { "ISSUES FOUND" }
        );
        println!("  Root:       {}", report["root"].as_str().unwrap_or(""));
        println!("  Index:      {} file(s)", report["indexed_files"]);
        println!(
            "  Rules:      {}",
            if report["rules_valid"].as_bool() == Some(true) {
                "valid"
            } else {
                report["rules_error"].as_str().unwrap_or("invalid")
            }
        );
        println!(
            "  Checkpoint: {}",
            report["active_checkpoint"]
                .as_str()
                .unwrap_or("none active")
        );
        println!(
            "  Git:        {} ({} dirty)",
            if report["git_available"].as_bool() == Some(true) {
                "available"
            } else {
                "not a git repo"
            },
            report["uncheckpointed_dirty_files"]
        );
        println!(
            "  Daemon:     {}",
            if report["daemon_running"].as_bool() == Some(true) {
                "running"
            } else {
                "not running"
            }
        );
    }
    Ok(if healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn init_project(root: &std::path::Path, dry_run: bool) -> Result<serde_json::Value> {
    let server = Server::new(root.to_path_buf());
    if let Some(reason) = server.blocked_reason() {
        bail!("{reason}");
    }
    let scan_stats = if dry_run {
        None
    } else {
        server
            .ensure_index(Refresh::Now)
            .map_err(anyhow::Error::msg)?
    };

    let existing_rules = invariant::RulesConfig::load(root).map_err(anyhow::Error::msg)?;
    let mut rules_written = None;
    if existing_rules.source.is_none() {
        let suggested = invariant::suggest_rules(root);
        let rules_path = root.join(".architectural-rules.json");
        if !suggested.rules.is_empty() && !dry_run {
            let content = serde_json::to_string_pretty(&suggested)?;
            std::fs::write(&rules_path, format!("{content}\n"))?;
        }
        if !suggested.rules.is_empty() {
            rules_written = Some(json!({
                "path": rules_path.display().to_string(),
                "rules_count": suggested.rules.len(),
                "dry_run": dry_run,
            }));
        }
    }

    let (rules_file, change) = trace::setup::apply_project_rules(root, dry_run, false)?;
    Ok(json!({
        "root": root.display().to_string(),
        "dry_run": dry_run,
        "scan": scan_stats,
        "suggested_rules": rules_written,
        "project_rules_file": rules_file.display().to_string(),
        "project_rules_change": format!("{change:?}"),
    }))
}

fn init_cmd(root: PathBuf, dry_run: bool, as_json: bool) -> Result<ExitCode> {
    let result = init_project(&root, dry_run)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("Initialized trace in {}", root.display());
        if let Some(r) = result.get("suggested_rules").filter(|v| !v.is_null()) {
            println!(
                "  Starter rules: {} ({} rule(s))",
                r["path"].as_str().unwrap_or(""),
                r["rules_count"]
            );
        }
        println!(
            "  Agent rules:   {} ({})",
            result["project_rules_file"].as_str().unwrap_or(""),
            result["project_rules_change"].as_str().unwrap_or("")
        );
        println!("  Next: run `trace setup` to register trace with your installed AI agents.");
    }
    Ok(ExitCode::SUCCESS)
}

fn topology_init(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let (path, manifest) = trace::topology::init_topology(&root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "path": path.display().to_string(),
                "manifest": manifest,
            }))?
        );
    } else {
        println!(
            "Wrote {} with {} project(s):",
            path.display(),
            manifest.projects.len()
        );
        for p in &manifest.projects {
            let marker = p.root_marker.as_deref().unwrap_or("none");
            println!("  - {} ({}) [{}]", p.name, p.path, marker);
        }
        println!("Enable with `[topology] enabled = true` in .trace/config.toml, then run `trace topology scan`.");
    }
    Ok(ExitCode::SUCCESS)
}

fn topology_scan(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let stats = trace::topology::scan_topology(&root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&stats)?);
    } else {
        println!(
            "Topology scan complete: {} project(s) scanned ({} missing), {} files ({} updated, {} removed), {} symbols, {} call edges, {} dependency edges",
            stats.projects_scanned,
            stats.projects_missing,
            stats.files_total,
            stats.files_updated,
            stats.files_removed,
            stats.symbols_total,
            stats.call_edges_total,
            stats.dependency_edges
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn scip_status_cmd(root: PathBuf, strict: bool, as_json: bool) -> Result<ExitCode> {
    let rows = trace::scip_ingest::scip_status(&root);
    let gate = trace::scip_ingest::evaluate_scip_status_gate(&rows, strict);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        println!(
            "{:<12} {:<16} {:<10} {:<13} {:>6}",
            "Language", "Indexer", "Installed", "Maturity", "Edges"
        );
        println!("{}", "-".repeat(61));
        for r in &rows {
            println!(
                "{:<12} {:<16} {:<10} {:<13} {:>6}",
                r.language,
                r.indexer,
                if r.installed { "yes" } else { "no" },
                r.maturity.as_str(),
                r.scip_edges
            );
        }
    }
    if !gate.warn_missing.is_empty() {
        eprintln!(
            "warning: stable SCIP language(s) have zero scip_resolved edges (indexer not on PATH): {}",
            gate.warn_missing.join(", ")
        );
    }
    if !gate.fail.is_empty() {
        eprintln!(
            "error: stable SCIP language(s) have zero scip_resolved edges: {}",
            gate.fail.join(", ")
        );
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

fn scip_ingest_cmd(root: PathBuf, path: PathBuf, lang: String, as_json: bool) -> Result<ExitCode> {
    let resolved = trace::scip_ingest::resolve_scip_path(&root, &path);
    let report = trace::scip_ingest::ingest_scip_file(&root, &resolved, &lang)
        .map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "SCIP ingest complete ({}): {} document(s), {} definition(s), {} edge(s) stored with resolution_tier=scip_resolved",
            report.language, report.documents_seen, report.definitions_seen, report.edges_ingested
        );
        if !trace::config::TraceConfig::load(&root).is_ok_and(|c| c.scip.enabled) {
            println!("Note: set `[scip] enabled = true` in .trace/config.toml to merge SCIP edges into queries.");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn publish_cmd(
    root: PathBuf,
    to: Option<PathBuf>,
    token: Option<String>,
    as_json: bool,
) -> Result<ExitCode> {
    let cfg = trace::config::TraceConfig::load(&root).map_err(anyhow::Error::msg)?;
    let dest = to
        .or_else(|| cfg.shared_graph.location.as_deref().map(PathBuf::from))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "missing destination directory: pass `--to <dir>` or set `[shared_graph].location` in .trace/config.toml"
            )
        })?;
    let effective_token = token.or(cfg.shared_graph.auth_token);
    let report = trace::shared_graph::publish_snapshot(&root, &dest, effective_token.as_deref())
        .map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Published snapshot to {} ({} files, {} symbols, hash {})",
            report.location,
            report.manifest.file_count,
            report.manifest.symbol_count,
            report.manifest.snapshot_hash
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn connect_cmd(
    root: PathBuf,
    location: PathBuf,
    max_staleness_secs: Option<u64>,
    token: Option<String>,
    as_json: bool,
) -> Result<ExitCode> {
    let manifest =
        trace::shared_graph::connect(&root, &location, max_staleness_secs, token)
            .map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "connected": true,
                "location": location.display().to_string(),
                "manifest": manifest,
            }))?
        );
    } else {
        println!(
            "Connected to shared snapshot at {} ({} files, {} symbols, hash {})",
            location.display(),
            manifest.file_count,
            manifest.symbol_count,
            manifest.snapshot_hash
        );
        println!("Note: shared team graph mode is experimental.");
    }
    Ok(ExitCode::SUCCESS)
}

fn disconnect_cmd(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let cfg_path = trace::shared_graph::disconnect(&root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "connected": false,
                "config": cfg_path.display().to_string(),
            }))?
        );
    } else {
        println!("Disconnected from shared graph snapshot; reverted to local-only mode.");
    }
    Ok(ExitCode::SUCCESS)
}

fn bm25_reindex_cmd(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let (graph, _) = trace::scan::scan_repo(&root);
    let count = trace::retrieval::reindex_bm25(&root, &graph).map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "indexed_symbols": count }))?);
    } else {
        println!("BM25 FTS5 index rebuilt: {count} symbol(s).");
    }
    Ok(ExitCode::SUCCESS)
}

fn embeddings_build_cmd(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let (graph, _) = trace::scan::scan_repo(&root);
    let (count, meta_path) =
        trace::retrieval::build_embeddings(&root, &graph).map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "embedded_symbols": count,
                "model": trace::retrieval::LOCAL_EMBEDDING_MODEL,
                "cache_metadata": meta_path,
            }))?
        );
    } else {
        println!(
            "Local embeddings built ({}): {count} symbol(s) cached at {meta_path}.",
            trace::retrieval::LOCAL_EMBEDDING_MODEL
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn usefulness_reset_cmd(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let deleted = trace::retrieval::reset_usefulness(&root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "deleted": deleted }))?);
    } else {
        println!("Cleared {deleted} usefulness record(s).");
    }
    Ok(ExitCode::SUCCESS)
}

fn coverage_import_cmd(root: PathBuf, path: PathBuf, as_json: bool) -> Result<ExitCode> {
    let report =
        trace::risk::import_coverage_report(&root, &path).map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Imported {} coverage: {} file(s), {} line(s) stored in symbol_line_coverage",
            report.format, report.files_seen, report.lines_stored
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn bench_cmd(fixture: Option<PathBuf>, tasks: Option<PathBuf>, as_json: bool) -> Result<ExitCode> {
    let report = trace::dx::run_bench_with_tasks(fixture.as_deref(), tasks.as_deref())
        .map_err(anyhow::Error::msg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "trace bench — fixture: {} ({} tasks)",
        report.fixture, report.tasks
    );
    println!(
        "{:<28} {:>6} {:>9} {:>9}",
        "Task", "Recall", "MCP(ctx)", "MCP(ind)"
    );
    println!("{}", "-".repeat(56));
    for r in &report.rows {
        println!(
            "{:<28} {:>6} {:>9} {:>9}",
            r.task,
            format!("{}/{}", r.recall_hits, r.recall_total),
            r.mcp_ctx_tokens,
            r.mcp_ind_tokens
        );
    }
    println!("{}", "-".repeat(56));
    println!(
        "Recall: {}/{} ({:.1}%), MCP tokens: {} -> {} ({:.1}% smaller, max {}/call)",
        report.recall_hits,
        report.recall_total,
        report.recall_pct,
        report.mcp_ind_tokens,
        report.mcp_ctx_tokens,
        report.payload_reduction_pct,
        report.max_mcp_ctx_tokens
    );
    Ok(ExitCode::SUCCESS)
}

fn audit_config_cmd(root: PathBuf, as_json: bool) -> Result<ExitCode> {
    let findings = trace::dx::audit_config(&root);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "total": findings.len(),
                "findings": findings,
            }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if findings.is_empty() {
        println!("No agent-config drift issues found.");
        return Ok(ExitCode::SUCCESS);
    }
    for f in &findings {
        println!("[{}] {}: {} — {}", f.severity, f.file, f.issue, f.suggestion);
    }
    Ok(ExitCode::SUCCESS)
}

fn checkpoint_clear(root: &std::path::Path, as_json: bool) -> Result<ExitCode> {
    let cleared = trace::checkpoint::clear_checkpoint(root).map_err(anyhow::Error::msg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "cleared": cleared }))?
        );
    } else if cleared {
        println!("Cleared active checkpoint (.trace/checkpoint.json).");
    } else {
        println!("No active checkpoint to clear.");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use trace::checkpoint::{save_checkpoint, SaveCheckpointInput};

    #[test]
    fn cli_checkpoint_status_and_clear_work() {
        let dir = tempfile::TempDir::new().unwrap();
        let empty = checkpoint_status_value(dir.path()).unwrap();
        assert_eq!(empty["has_active_checkpoint"], false);

        save_checkpoint(
            dir.path(),
            SaveCheckpointInput {
                task_id: Some("cli-task".into()),
                goal: Some("Verify CLI".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let active = checkpoint_status_value(dir.path()).unwrap();
        assert_eq!(active["has_active_checkpoint"], true);
        assert_eq!(active["checkpoint"]["task_id"], "cli-task");

        assert!(trace::checkpoint::clear_checkpoint(dir.path()).unwrap());
        let after = checkpoint_status_value(dir.path()).unwrap();
        assert_eq!(after["has_active_checkpoint"], false);
    }

    #[test]
    fn cli_doctor_and_init_project_work() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src/controllers")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/db")).unwrap();
        std::fs::create_dir_all(dir.path().join("src/services")).unwrap();
        std::fs::write(dir.path().join("src/db/pool.rs"), "pub fn q() {}\n").unwrap();
        std::fs::write(
            dir.path().join("src/controllers/api.rs"),
            "pub fn index() {}\n",
        )
        .unwrap();

        let init_res = init_project(dir.path(), false).unwrap();
        assert!(dir.path().join(".architectural-rules.json").is_file());
        assert!(dir.path().join("AGENTS.md").is_file());
        assert!(init_res["suggested_rules"]["rules_count"].as_u64().unwrap() >= 1);

        let doc = doctor_report(dir.path());
        assert_eq!(doc["healthy"], true);
        assert_eq!(doc["rules_valid"], true);
        assert!(doc["indexed_files"].as_u64().unwrap() >= 2);
    }
}
