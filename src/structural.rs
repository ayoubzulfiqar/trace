//! Structural graph — what the repository *contains*, extracted deterministically.
//!
//! Layer 1 of the three-layer architecture:
//!   Structural Graph    — files, symbols, imports, call edges, routes (this module)
//!   Constraint Engine   — architectural invariants (invariant.rs)
//!   Architecture Memory — decisions and history (adr.rs / store.rs)
//!
//! Everything here is OBSERVED, not inferred. Each file is parsed exactly once
//! with an error-tolerant tree-sitter grammar and a single walk produces every
//! fact: symbols (with their container, span, signature and visibility),
//! imports, call edges attributed to the enclosing callable, and HTTP routes.
//! Route discovery is framework-convention based and uses lexical patterns
//! where the convention lives in string literals.

use crate::model::normalize_rel;
use crate::tree_sitter_detector::Lang;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, OnceLock};
use tree_sitter::{Node, Parser, Tree};

// ── Types ──────────────────────────────────────────────────────────────────────

/// How a symbol's existence was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ObservationSource {
    /// Read from a syntax tree node.
    Ast,
    /// Recovered lexically after the parser gave up.
    LexicalFallback,
    /// Matched by a lexical pattern.
    #[default]
    Lexical,
}

/// The kind of a structural symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Class,
    Struct,
    Enum,
    Interface,
    Trait,
    Function,
    Method,
    Constant,
    Variable,
    TypeAlias,
    Macro,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Module => "module",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Interface => "interface",
            SymbolKind::Trait => "trait",
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Constant => "constant",
            SymbolKind::Variable => "variable",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Macro => "macro",
        }
    }

    /// Parse a kind name, accepting common aliases (`fn`, `func`, `type`…).
    pub fn parse(value: &str) -> Option<SymbolKind> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "module" | "mod" | "namespace" | "package" => SymbolKind::Module,
            "class" | "record" => SymbolKind::Class,
            "struct" | "union" => SymbolKind::Struct,
            "enum" => SymbolKind::Enum,
            "interface" | "protocol" => SymbolKind::Interface,
            "trait" => SymbolKind::Trait,
            "function" | "fn" | "func" | "def" => SymbolKind::Function,
            "method" => SymbolKind::Method,
            "constant" | "const" | "static" => SymbolKind::Constant,
            "variable" | "var" | "let" => SymbolKind::Variable,
            "type_alias" | "typealias" | "type" | "alias" => SymbolKind::TypeAlias,
            "macro" => SymbolKind::Macro,
            _ => return None,
        })
    }

    /// Functions and methods — things that appear as callers in call edges.
    pub fn is_callable(self) -> bool {
        matches!(self, SymbolKind::Function | SymbolKind::Method)
    }
}

impl std::fmt::Display for SymbolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One structural symbol extracted from a file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Shared per file; implied by the containing [`FileFacts`] and therefore
    /// not serialised (restored by [`FileFacts::set_path`]).
    #[serde(default, skip_serializing)]
    pub file: Arc<str>,
    /// 1-based line of the symbol's name.
    #[serde(default)]
    pub line: usize,
    /// 1-based last line of the declaration.
    #[serde(default)]
    pub end_line: usize,
    /// Qualified path of the enclosing container (module, class, impl, trait).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Visible outside its module/file (`pub`, `export`, `public`, capitalised
    /// Go identifier, non-underscore Python name).
    #[serde(default)]
    pub exported: bool,
    /// The declaration header with the body stripped, whitespace-collapsed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signature: String,
    #[serde(default)]
    pub observation_source: ObservationSource,
    /// Marker for synthetic grammar nodes (`module`, `anonymous`, `lambda`, `comprehension`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic_kind: Option<String>,
}

/// Classify synthetic grammar node names that carry no real symbol identity.
pub fn detect_synthetic_kind(name: &str) -> Option<&'static str> {
    match name.trim() {
        "<module>" => Some("module"),
        "<anonymous>" => Some("anonymous"),
        "<lambda>" => Some("lambda"),
        "<comprehension>" => Some("comprehension"),
        other if other.starts_with('<') && other.ends_with('>') && other.len() > 2 => {
            Some("synthetic")
        }
        _ => None,
    }
}

/// Classification of a repository file by conventional directory/filename role.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    #[default]
    Source,
    Test,
    Bench,
    Example,
    Docs,
}

impl SourceClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Test => "test",
            Self::Bench => "bench",
            Self::Example => "example",
            Self::Docs => "docs",
        }
    }

    pub const fn is_source(self) -> bool {
        matches!(self, Self::Source)
    }
}

/// Classify a repository-relative path into `source` / `test` / `bench` / `example` / `docs`.
pub fn classify_source_class(rel: &str) -> SourceClass {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let fname = parts.last().copied().unwrap_or("");

    // Bench first (so `benchmarks/` or `bench_foo.py` isn't treated as generic source).
    if parts
        .iter()
        .any(|p| matches!(*p, "bench" | "benches" | "benchmark" | "benchmarks"))
        || fname.contains("_bench.")
        || fname.contains("_benchmark.")
        || fname.contains(".bench.")
        || fname.contains(".benchmark.")
        || fname.starts_with("bench_")
    {
        return SourceClass::Bench;
    }
    if parts
        .iter()
        .any(|p| matches!(*p, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || fname.contains("_test.")
        || fname.contains(".test.")
        || fname.contains("_spec.")
        || fname.contains(".spec.")
        || fname.starts_with("test_")
    {
        return SourceClass::Test;
    }
    if parts
        .iter()
        .any(|p| matches!(*p, "example" | "examples" | "demo" | "demos" | "sample" | "samples"))
    {
        return SourceClass::Example;
    }
    if parts
        .iter()
        .any(|p| matches!(*p, "docs" | "doc" | "documentation"))
        || fname.ends_with(".md")
        || fname.ends_with(".rst")
        || fname.ends_with(".txt")
    {
        return SourceClass::Docs;
    }
    SourceClass::Source
}

impl Symbol {
    /// True if this symbol is a synthetic grammar node (`<module>`, `<anonymous>`, etc.).
    pub fn is_synthetic(&self) -> bool {
        self.synthetic_kind.is_some() || detect_synthetic_kind(&self.name).is_some()
    }

    /// `Parent::name` (Rust) or `Parent.name` (everything else).
    pub fn qualified_name(&self) -> String {
        match &self.parent {
            Some(parent) => {
                let sep = Lang::from_path(&self.file)
                    .map(Lang::scope_separator)
                    .unwrap_or(".");
                format!("{parent}{sep}{}", self.name)
            }
            None => self.name.clone(),
        }
    }
}

/// A file-level import edge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Import {
    #[serde(default, skip_serializing)]
    pub from_file: Arc<str>,
    /// The imported module/path as written (`crate::db`, `./models`, `os.path`).
    pub to_module: String,
    /// Individually imported names (`{A, B}` in Rust/TS, `import A, B` in Python).
    #[serde(default)]
    pub names: Vec<String>,
    /// 1-based line of the import statement.
    #[serde(default)]
    pub line: usize,
    /// Local names this import binds, each with the full path it stands for
    /// (`use std::process;` binds `process` → `std::process`;
    /// `import * as cp from 'child_process'` binds `cp` → `child_process`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<(String, String)>,
}

impl Import {
    /// Import paths with relative prefixes made absolute, for rule matching:
    /// Rust `self::`/`super::` become `crate::…`, Python leading dots become
    /// the package path, ECMAScript relative specifiers become repository
    /// paths (without extension). Empty when nothing is relative.
    pub fn absolute_paths(&self) -> Vec<String> {
        match Lang::from_path(&self.from_file) {
            Some(Lang::Rust) => self
                .full_paths()
                .iter()
                .filter_map(|p| rust_absolute_path(&self.from_file, p))
                .collect(),
            Some(Lang::Python) => {
                let Some(base) = python_absolute_module(&self.from_file, &self.to_module) else {
                    return Vec::new();
                };
                let mut out = vec![base.clone()];
                for name in self.names.iter().filter(|n| *n != "*") {
                    out.push(if base.is_empty() {
                        name.clone()
                    } else {
                        format!("{base}.{name}")
                    });
                }
                out.retain(|p| !p.is_empty());
                out
            }
            Some(Lang::TypeScript | Lang::Tsx | Lang::JavaScript) => {
                let spec = self.to_module.as_str();
                if spec.starts_with("./") || spec.starts_with("../") {
                    resolve_relative(parent_dir(&self.from_file), spec)
                        .into_iter()
                        .collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Fully qualified paths this import brings in scope. Rust and Python
    /// imports compose (`use a::{b, c}` → `a::b`, `a::c`); ECMAScript, Go and
    /// Java imports name a module/package, so only the module itself counts.
    pub fn full_paths(&self) -> Vec<String> {
        let lang = Lang::from_path(&self.from_file);
        let sep = match lang {
            Some(Lang::Rust) => "::",
            Some(Lang::Python) => ".",
            _ => return vec![self.to_module.clone()],
        };
        if self.names.is_empty() {
            return vec![self.to_module.clone()];
        }
        let mut out = Vec::with_capacity(self.names.len() + 1);
        for name in &self.names {
            let joined = if name == "self" {
                self.to_module.clone()
            } else if self.to_module.is_empty() || self.to_module.ends_with('.') {
                format!("{}{name}", self.to_module)
            } else {
                format!("{}{sep}{name}", self.to_module)
            };
            let joined = joined
                .strip_suffix("::self")
                .map(str::to_string)
                .unwrap_or(joined);
            if !joined.is_empty() && !out.contains(&joined) {
                out.push(joined);
            }
        }
        if !self.to_module.is_empty() && !out.contains(&self.to_module) {
            out.push(self.to_module.clone());
        }
        out
    }
}

/// An HTTP route extracted from source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Route {
    pub method: String,
    pub path: String,
    pub handler: String,
    #[serde(default, skip_serializing)]
    pub file: Arc<str>,
    #[serde(default)]
    pub line: usize,
}

/// How a reference/call edge was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionTier {
    /// Heuristic AST edge extracted by Tree-sitter (default).
    #[default]
    TreeSitter,
    /// Compiler-verified edge ingested from a SCIP index.
    ScipResolved,
    /// Edge inferred only from project manifest metadata.
    ManifestOnly,
}

impl ResolutionTier {
    pub fn as_str(self) -> &'static str {
        match self {
            ResolutionTier::TreeSitter => "tree_sitter",
            ResolutionTier::ScipResolved => "scip_resolved",
            ResolutionTier::ManifestOnly => "manifest_only",
        }
    }

    pub fn is_default(&self) -> bool {
        matches!(self, ResolutionTier::TreeSitter)
    }
}

impl std::fmt::Display for ResolutionTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A call edge: `caller` in `from_file` calls `callee`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CallEdge {
    #[serde(default, skip_serializing)]
    pub from_file: Arc<str>,
    /// Qualified name of the enclosing callable, or `<module>` for top-level code.
    pub caller: String,
    /// The called name (last path segment).
    pub callee: String,
    /// Receiver or path the callee was reached through (`self`, `Foo`, `fmt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualifier: Option<String>,
    #[serde(default)]
    pub line: usize,
    /// Confidence tier for how this edge was resolved.
    #[serde(default, skip_serializing_if = "ResolutionTier::is_default")]
    pub resolution_tier: ResolutionTier,
}

/// A type/field reference edge: `owner` in `from_file` references `target`
/// (and optionally accesses `field`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FieldRef {
    #[serde(default, skip_serializing)]
    pub from_file: Arc<str>,
    /// Qualified name of the enclosing callable/type, or `<module>`.
    pub owner: String,
    /// Referenced type, struct, or receiver name.
    pub target: String,
    /// Optional accessed field name (e.g. `exp_secs`, `order_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default)]
    pub line: usize,
    /// Confidence tier for how this edge was resolved.
    #[serde(default, skip_serializing_if = "ResolutionTier::is_default")]
    pub resolution_tier: ResolutionTier,
}

/// Caller name used for code that runs outside any function.
pub const MODULE_SCOPE: &str = "<module>";

/// Everything one file contributes to the structural graph.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FileFacts {
    #[serde(default)]
    pub language: Option<Lang>,
    #[serde(default)]
    pub symbols: Vec<Symbol>,
    #[serde(default)]
    pub imports: Vec<Import>,
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub call_edges: Vec<CallEdge>,
    /// Type and struct-field references extracted from AST or SCIP.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_refs: Vec<FieldRef>,
    /// The parser recovered from syntax errors; facts may be incomplete.
    #[serde(default)]
    pub has_parse_errors: bool,
    /// File role classification (`source` / `test` / `bench` / `example` / `docs`).
    #[serde(default)]
    pub source_class: SourceClass,
}

impl FileFacts {
    /// Point every fact at `rel` through one shared allocation.
    pub fn set_path(&mut self, rel: &str) {
        let path: Arc<str> = Arc::from(rel);
        for s in &mut self.symbols {
            s.file = Arc::clone(&path);
        }
        for i in &mut self.imports {
            i.from_file = Arc::clone(&path);
        }
        for r in &mut self.routes {
            r.file = Arc::clone(&path);
        }
        for e in &mut self.call_edges {
            e.from_file = Arc::clone(&path);
        }
        for f in &mut self.field_refs {
            f.from_file = Arc::clone(&path);
        }
    }
}

/// Bump when extractor semantics change: every cached extraction with an
/// older version is re-parsed on the next refresh.
pub const STRUCTURAL_EXTRACTOR_VERSION: u32 = 6;

/// Max file size to parse (2 MB). Bigger files are almost always generated.
pub const MAX_FILE_BYTES: u64 = 2_000_000;

/// Directory names never descended into, at any depth, on top of
/// `.gitignore` rules. (Hidden directories are skipped by the walker anyway.)
pub const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    ".jj",
    ".trace",
    ".next",
    ".nuxt",
    ".svelte-kit",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".turbo",
    ".cache",
    ".gradle",
    ".idea",
    ".vscode-test",
    ".metals",
    ".claude",
    // Vendored dependencies and build products that are not hidden.
    "Pods",
    "DerivedData",
    "_build",
];

/// Names that are build output only in context (`build/` next to a
/// `package.json`) but legitimate source elsewhere (a Java package `build`).
/// Skipped at the project root or beside a build manifest.
pub const BUILD_OUTPUT_DIRS: &[&str] = &[
    "target", "dist", "build", "out", "coverage", "vendor", "obj", "deps",
];

/// Generated only in a .NET project, where they always are. `bin` holds real
/// tools in plenty of other projects, so it is not skipped on its own.
pub const DOTNET_OUTPUT_DIRS: &[&str] = &["bin", "obj"];

/// Project files that identify a .NET project. They are named after the
/// project, so only their extension can be matched.
pub const DOTNET_PROJECT_EXTS: &[&str] = &["csproj", "fsproj", "vbproj", "sln", "slnx"];

/// Files marking a directory as a package/build root.
pub const BUILD_MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "composer.json",
    "Gemfile",
    "mix.exs",
    "pubspec.yaml",
    "build.sbt",
    "Package.swift",
    "CMakeLists.txt",
];

/// Is this extension scannable by a structural extractor?
pub fn is_scannable_ext(ext: &str) -> bool {
    Lang::from_ext(ext).is_some()
}

// ── Extraction entry points ────────────────────────────────────────────────────

/// Extract every structural fact from one file. The language is chosen from
/// the path's extension; unsupported files yield empty facts.
pub fn extract_file(rel: &str, text: &str) -> FileFacts {
    match Lang::from_path(rel) {
        Some(lang) => extract_with_lang(rel, lang, text),
        None => FileFacts::default(),
    }
}

/// Extract facts from `text` using an explicit language.
pub fn extract_with_lang(rel: &str, lang: Lang, text: &str) -> FileFacts {
    let mut ex = Extractor::new(lang, rel, text);
    if let Some(tree) = parse(lang, text) {
        let root = tree.root_node();
        ex.facts.has_parse_errors = root.has_error();
        ex.run(root);
        ex.apply_export_list();
    }
    let path = Arc::clone(&ex.path);
    let mut facts = ex.facts;
    extract_routes(lang, &path, text, &mut facts.routes);
    facts.language = Some(lang);
    facts.source_class = classify_source_class(rel);
    facts
}

thread_local! {
    static PARSERS: RefCell<HashMap<Lang, Parser>> = RefCell::new(HashMap::new());
}

/// Parse with a thread-local parser per language (parsers are reusable and
/// comparatively expensive to create).
fn parse(lang: Lang, text: &str) -> Option<Tree> {
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let parser = match parsers.entry(lang) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut parser = Parser::new();
                parser.set_language(&lang.grammar()).ok()?;
                v.insert(parser)
            }
        };
        parser.parse(text, None)
    })
}

// ── The single-pass extractor ──────────────────────────────────────────────────
//
// The walk is iterative: visitors do their per-node work immediately and
// *schedule* follow-up work (children to visit, scopes/callers to pop) on an
// explicit stack. No input — minified bundles, 10k-deep literals — can
// overflow the thread stack, which matters because extraction also runs on
// the daemon's connection threads.

/// Bound on tree depth that is still visited (bounds work, not stack).
const MAX_DEPTH: usize = 4_000;

/// Visit flag: the node is the declaration of an `export` statement.
const EXPORTED: u8 = 1;
/// Visit flag: the declarator belongs to a `const` declaration.
const CONST_DECL: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    /// Namespaces/modules: functions inside are plain functions.
    Module,
    /// Types (class, impl, trait, interface): functions inside are methods.
    Type,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Plain,
    /// Rust trait: members inherit the trait's visibility.
    Trait,
    /// Java/TS interface: members are implicitly public.
    Interface,
}

struct Scope {
    name: String,
    kind: ScopeKind,
    container: Container,
    exported: bool,
    /// Route prefix declared on the container (Spring/JAX-RS class mapping).
    route_prefix: Option<String>,
}

enum Task<'t> {
    Visit {
        node: Node<'t>,
        depth: usize,
        flags: u8,
    },
    PopScope,
    PopCaller,
}

/// Scheduling handle passed to visitors. Tasks run in the order they are
/// scheduled, after the current visitor returns and before any task that was
/// already pending.
struct Queue<'q, 't> {
    tasks: &'q mut Vec<Task<'t>>,
    depth: usize,
}

impl<'t> Queue<'_, 't> {
    fn visit(&mut self, node: Node<'t>) {
        self.visit_with(node, 0);
    }

    fn visit_with(&mut self, node: Node<'t>, flags: u8) {
        self.tasks.push(Task::Visit {
            node,
            depth: self.depth + 1,
            flags,
        });
    }

    fn children(&mut self, node: Node<'t>) {
        self.children_with(node, 0);
    }

    fn children_with(&mut self, node: Node<'t>, flags: u8) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.visit_with(child, flags);
        }
    }

    /// Visit a function's body (or all its children when it has none).
    fn body_of(&mut self, func: Node<'t>) {
        match func.child_by_field_name("body") {
            Some(body) => self.visit(body),
            None => self.children(func),
        }
    }

    fn pop_scope(&mut self) {
        self.tasks.push(Task::PopScope);
    }

    fn pop_caller(&mut self) {
        self.tasks.push(Task::PopCaller);
    }
}

struct Extractor<'a> {
    lang: Lang,
    path: Arc<str>,
    src: &'a [u8],
    facts: FileFacts,
    scopes: Vec<Scope>,
    callers: Vec<String>,
    /// Names exported by `export { a, b }` / `export default a` statements.
    exported_names: std::collections::HashSet<String>,
}

impl<'a> Extractor<'a> {
    fn new(lang: Lang, rel: &'a str, text: &'a str) -> Self {
        Extractor {
            lang,
            path: Arc::from(rel),
            src: text.as_bytes(),
            facts: FileFacts::default(),
            scopes: Vec::new(),
            callers: Vec::new(),
            exported_names: std::collections::HashSet::new(),
        }
    }

    /// Mark top-level symbols named in `export { … }` statements as exported.
    fn apply_export_list(&mut self) {
        if self.exported_names.is_empty() {
            return;
        }
        for sym in &mut self.facts.symbols {
            if sym.parent.is_none() && self.exported_names.contains(&sym.name) {
                sym.exported = true;
            }
        }
    }

    /// Walk the whole tree.
    fn run(&mut self, root: Node) {
        let mut stack = vec![Task::Visit {
            node: root,
            depth: 0,
            flags: 0,
        }];
        let mut scheduled = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::PopScope => {
                    self.scopes.pop();
                }
                Task::PopCaller => {
                    self.callers.pop();
                }
                Task::Visit { node, depth, flags } => {
                    if depth > MAX_DEPTH {
                        continue;
                    }
                    let mut q = Queue {
                        tasks: &mut scheduled,
                        depth,
                    };
                    match self.lang {
                        Lang::Rust => self.visit_rust(node, &mut q),
                        Lang::Python => self.visit_python(node, &mut q),
                        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
                            self.visit_es(node, flags, &mut q)
                        }
                        Lang::Go => self.visit_go(node, &mut q),
                        Lang::Java => self.visit_java(node, &mut q),
                        Lang::C | Lang::Cpp => self.visit_c(node, &mut q),
                        Lang::CSharp => self.visit_cs(node, &mut q),
                        Lang::Ruby => self.visit_ruby(node, &mut q),
                        Lang::Php => self.visit_php(node, &mut q),
                        Lang::Kotlin => self.visit_kotlin(node, &mut q),
                        Lang::Swift => self.visit_swift(node, &mut q),
                        Lang::Scala => self.visit_scala(node, &mut q),
                        Lang::Dart => self.visit_dart(node, &mut q),
                        Lang::Elixir => self.visit_elixir(node, &mut q),
                        Lang::Lua => self.visit_lua(node, &mut q),
                        Lang::Terraform => self.visit_terraform(node, &mut q),
                    }
                    stack.extend(scheduled.drain(..).rev());
                }
            }
        }
    }

    fn text(&self, node: Node) -> &'a str {
        node.utf8_text(self.src).unwrap_or("")
    }

    fn field_text(&self, node: Node, field: &str) -> Option<&'a str> {
        node.child_by_field_name(field).map(|n| self.text(n))
    }

    fn sep(&self) -> &'static str {
        self.lang.scope_separator()
    }

    fn parent_path(&self) -> Option<String> {
        if self.scopes.is_empty() {
            None
        } else {
            Some(
                self.scopes
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(self.sep()),
            )
        }
    }

    fn qualify(&self, name: &str) -> String {
        match self.parent_path() {
            Some(parent) => format!("{parent}{}{name}", self.sep()),
            None => name.to_string(),
        }
    }

    /// Qualified name for a callable declared at the current position; nested
    /// functions are qualified by their enclosing function.
    fn caller_name(&self, name: &str) -> String {
        match self.callers.last() {
            Some(outer) => format!("{outer}{}{name}", self.sep()),
            None => self.qualify(name),
        }
    }

    /// Make `caller` the innermost callable while `node`'s subtree is visited.
    fn enter_callable<'t>(
        &mut self,
        caller: String,
        q: &mut Queue<'_, 't>,
        body: impl FnOnce(&mut Queue<'_, 't>),
    ) {
        self.callers.push(caller);
        body(q);
        q.pop_caller();
    }

    fn in_type_scope(&self) -> bool {
        matches!(self.scopes.last(), Some(s) if s.kind == ScopeKind::Type)
    }

    fn container(&self) -> Container {
        self.scopes
            .last()
            .map(|s| s.container)
            .unwrap_or(Container::Plain)
    }

    fn scope_exported(&self) -> bool {
        self.scopes.last().map(|s| s.exported).unwrap_or(true)
    }

    fn at_top_level(&self) -> bool {
        self.callers.is_empty()
    }

    fn push_scope(&mut self, name: &str, kind: ScopeKind, container: Container, exported: bool) {
        self.scopes.push(Scope {
            name: name.to_string(),
            kind,
            container,
            exported,
            route_prefix: None,
        });
    }

    fn push_symbol(
        &mut self,
        decl: Node,
        name_node: Node,
        name: &str,
        kind: SymbolKind,
        exported: bool,
        signature_end: Option<usize>,
    ) {
        if name.is_empty() {
            return;
        }
        let signature = self.signature(decl, signature_end);
        let synthetic_kind = detect_synthetic_kind(name).map(str::to_string);
        self.facts.symbols.push(Symbol {
            name: name.to_string(),
            kind,
            file: Arc::clone(&self.path),
            line: name_node.start_position().row + 1,
            end_line: decl.end_position().row + 1,
            parent: self.parent_path(),
            exported,
            signature,
            observation_source: ObservationSource::Ast,
            synthetic_kind,
        });
    }

    fn push_import(&mut self, node: Node, to_module: &str, names: Vec<String>) {
        self.push_import_bound(node, to_module, names, Vec::new());
    }

    fn push_import_bound(
        &mut self,
        node: Node,
        to_module: &str,
        names: Vec<String>,
        bindings: Vec<(String, String)>,
    ) {
        let to_module = to_module.trim();
        if to_module.is_empty() && names.is_empty() {
            return;
        }
        self.facts.imports.push(Import {
            from_file: Arc::clone(&self.path),
            to_module: to_module.to_string(),
            names,
            line: node.start_position().row + 1,
            bindings: bindings
                .into_iter()
                .filter(|(local, full)| !local.is_empty() && !full.is_empty() && local != "_")
                .collect(),
        });
    }

    fn push_call(&mut self, node: Node, callee: &str, qualifier: Option<&str>) {
        let callee = callee.trim();
        if callee.is_empty() {
            return;
        }
        let caller = self
            .callers
            .last()
            .cloned()
            .unwrap_or_else(|| MODULE_SCOPE.to_string());
        self.facts.call_edges.push(CallEdge {
            from_file: Arc::clone(&self.path),
            caller,
            callee: callee.to_string(),
            qualifier: qualifier
                .map(|q| strip_turbofish(&compact_expr(q)))
                .filter(|q| !q.is_empty()),
            line: node.start_position().row + 1,
            resolution_tier: ResolutionTier::TreeSitter,
        });
    }

    fn push_field_ref(&mut self, node: Node, target: &str, field: Option<&str>) {
        let target = target.trim();
        if target.is_empty() {
            return;
        }
        let owner = self
            .callers
            .last()
            .cloned()
            .unwrap_or_else(|| MODULE_SCOPE.to_string());
        self.facts.field_refs.push(FieldRef {
            from_file: Arc::clone(&self.path),
            owner,
            target: target.to_string(),
            field: field
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_string),
            line: node.start_position().row + 1,
            resolution_tier: ResolutionTier::TreeSitter,
        });
    }

    /// Collect referenced `type_identifier` names inside a Rust signature node
    /// (parameters, return type, struct fields) using an iterative walk.
    fn collect_rust_type_refs(&mut self, root: Node) {
        const BUILTINS: &[&str] = &[
            "Self", "String", "Option", "Result", "Vec", "Box", "Arc", "Rc", "HashMap", "BTreeMap",
            "HashSet", "BTreeSet", "Path", "PathBuf", "str", "bool", "char", "usize", "isize",
            "u8", "u16", "u32", "u64", "u128", "i8", "i16", "i32", "i64", "i128", "f32", "f64",
        ];
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(n) = stack.pop() {
            if n.kind() == "type_identifier" {
                let name = self.text(n);
                if !name.is_empty() && !BUILTINS.contains(&name) && seen.insert(name.to_string()) {
                    self.push_field_ref(n, name, None);
                }
            }
            let mut cursor = n.walk();
            for child in n.named_children(&mut cursor) {
                stack.push(child);
            }
        }
    }

    /// Declaration header: from the node start up to `end` (usually the body),
    /// whitespace-collapsed and capped.
    fn signature(&self, node: Node, end: Option<usize>) -> String {
        let start = node.start_byte();
        let end = end
            .or_else(|| node.child_by_field_name("body").map(|b| b.start_byte()))
            .unwrap_or_else(|| node.end_byte())
            .clamp(start, node.end_byte().max(start));
        let raw = String::from_utf8_lossy(&self.src[start..end]);
        let mut out = String::with_capacity(raw.len().min(256));
        let mut last_space = false;
        for ch in raw.chars() {
            if ch.is_whitespace() {
                if !last_space && !out.is_empty() {
                    out.push(' ');
                }
                last_space = true;
            } else {
                out.push(ch);
                last_space = false;
            }
            if out.len() > 240 {
                break;
            }
        }
        let mut out = out
            .trim_end_matches(|c: char| c.is_whitespace() || c == '{' || c == ':' || c == '=')
            .to_string();
        if out.chars().count() > 200 {
            out = out.chars().take(199).collect::<String>() + "…";
        }
        out
    }

    /// Byte offset of the first `{` inside `node`, if any.
    fn first_brace(&self, node: Node) -> Option<usize> {
        self.text(node).find('{').map(|i| node.start_byte() + i)
    }

    // ── Rust ───────────────────────────────────────────────────────────────

    fn visit_rust<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "function_item" | "function_signature_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return q.children(node);
                };
                let name = self.text(name_node);
                if self.at_top_level() {
                    let in_type = self.in_type_scope();
                    let kind = if in_type {
                        SymbolKind::Method
                    } else {
                        SymbolKind::Function
                    };
                    // Trait items are public whenever the trait is.
                    let exported = has_child(node, "visibility_modifier")
                        || (self.container() == Container::Trait && self.scope_exported());
                    self.push_symbol(node, name_node, name, kind, exported, None);
                }
                if self.at_top_level() {
                    let caller = self.caller_name(name);
                    self.callers.push(caller);
                    if let Some(params) = node.child_by_field_name("parameters") {
                        self.collect_rust_type_refs(params);
                    }
                    if let Some(ret) = node.child_by_field_name("return_type") {
                        self.collect_rust_type_refs(ret);
                    }
                    self.callers.pop();
                }
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
            }
            "struct_item" | "union_item" | "enum_item" | "type_item" | "macro_definition" => {
                if !self.at_top_level() {
                    return;
                }
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let kind = match node.kind() {
                    "enum_item" => SymbolKind::Enum,
                    "type_item" => SymbolKind::TypeAlias,
                    "macro_definition" => SymbolKind::Macro,
                    _ => SymbolKind::Struct,
                };
                let exported = has_child(node, "visibility_modifier")
                    || (kind == SymbolKind::Macro && self.rust_has_macro_export(node));
                let end = match kind {
                    SymbolKind::TypeAlias | SymbolKind::Macro => None,
                    _ => node.child_by_field_name("body").map(|b| b.start_byte()),
                };
                let name = self.text(name_node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    exported,
                    end.or(Some(node.end_byte())),
                );
            }
            "const_item" | "static_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                if self.at_top_level() {
                    let end = node.child_by_field_name("value").map(|v| v.start_byte());
                    let exported = has_child(node, "visibility_modifier");
                    self.push_symbol(node, name_node, name, SymbolKind::Constant, exported, end);
                }
                if let Some(value) = node.child_by_field_name("value") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(value));
                }
            }
            "trait_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let exported = has_child(node, "visibility_modifier");
                if self.at_top_level() {
                    self.push_symbol(node, name_node, name, SymbolKind::Trait, exported, None);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.push_scope(name, ScopeKind::Type, Container::Trait, exported);
                    q.visit(body);
                    q.pop_scope();
                }
            }
            "impl_item" => {
                let Some(body) = node.child_by_field_name("body") else {
                    return;
                };
                let ty = node
                    .child_by_field_name("type")
                    .map(|t| self.rust_type_name(t))
                    .unwrap_or_default();
                if ty.is_empty() {
                    return q.visit(body);
                }
                self.push_scope(&ty, ScopeKind::Type, Container::Plain, true);
                q.visit(body);
                q.pop_scope();
            }
            "mod_item" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                if self.at_top_level() {
                    let exported = has_child(node, "visibility_modifier");
                    self.push_symbol(node, name_node, name, SymbolKind::Module, exported, None);
                }
                match node.child_by_field_name("body") {
                    Some(body) => {
                        self.push_scope(name, ScopeKind::Module, Container::Plain, true);
                        q.visit(body);
                        q.pop_scope();
                    }
                    // `mod foo;` depends on the module file (`foo.rs`/`foo/mod.rs`).
                    None if self.scopes.is_empty() => {
                        let module = format!("self::{name}");
                        self.push_import(node, &module, Vec::new());
                    }
                    None => {}
                }
            }
            "use_declaration" => self.rust_use(node),
            "extern_crate_declaration" => {
                if let Some(name) = self.field_text(node, "name") {
                    let local = self.field_text(node, "alias").unwrap_or(name);
                    self.push_import_bound(
                        node,
                        name,
                        Vec::new(),
                        vec![(local.into(), name.into())],
                    );
                }
            }
            "struct_expression" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let ty = self.rust_type_name(name_node);
                    if !ty.is_empty() {
                        self.push_field_ref(name_node, &ty, None);
                    }
                }
                q.children(node);
            }
            "field_expression" => {
                if let (Some(val), Some(fld)) = (
                    node.child_by_field_name("value"),
                    node.child_by_field_name("field"),
                ) {
                    let recv = self.text(val).trim();
                    let field = self.text(fld).trim();
                    if !recv.is_empty() && !field.is_empty() {
                        self.push_field_ref(node, recv, Some(field));
                    }
                }
                q.children(node);
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some((callee, qualifier)) = self.rust_callee(func) {
                        self.push_call(node, callee, qualifier);
                    }
                }
                q.children(node);
            }
            // Macro arguments are unparsed token trees: recover `f(..)`,
            // `a::f(..)` and `x.f(..)` calls lexically.
            "token_tree" => {
                self.rust_token_tree_calls(node);
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "token_tree" {
                        q.visit(child);
                    }
                }
            }
            "attribute_item"
            | "inner_attribute_item"
            | "line_comment"
            | "block_comment"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal" => {}
            _ => q.children(node),
        }
    }

    fn rust_token_tree_calls(&mut self, tree: Node) {
        const KEYWORDS: &[&str] = &[
            "if", "while", "match", "for", "loop", "return", "in", "as", "let", "fn", "mut", "ref",
            "move", "else", "async", "await", "unsafe", "where", "impl", "dyn", "break",
            "continue",
        ];
        let mut cursor = tree.walk();
        let children: Vec<Node> = tree.children(&mut cursor).collect();
        for i in 0..children.len() {
            let node = children[i];
            if node.kind() != "identifier" {
                continue;
            }
            let Some(next) = children.get(i + 1) else {
                continue;
            };
            if next.kind() != "token_tree" || !self.text(*next).starts_with('(') {
                continue;
            }
            let callee = self.text(node);
            if KEYWORDS.contains(&callee) {
                continue;
            }
            let qualifier = if i >= 2 && children[i - 1].kind() == "." {
                matches!(children[i - 2].kind(), "identifier" | "self")
                    .then(|| self.text(children[i - 2]).to_string())
            } else {
                let mut parts: Vec<&str> = Vec::new();
                let mut j = i;
                while j >= 2
                    && children[j - 1].kind() == "::"
                    && matches!(
                        children[j - 2].kind(),
                        "identifier" | "self" | "super" | "crate"
                    )
                {
                    parts.push(self.text(children[j - 2]));
                    j -= 2;
                }
                parts.reverse();
                (!parts.is_empty()).then(|| parts.join("::"))
            };
            self.push_call(node, callee, qualifier.as_deref());
        }
    }

    fn rust_has_macro_export(&self, node: Node) -> bool {
        let mut prev = node.prev_named_sibling();
        while let Some(p) = prev {
            if p.kind() != "attribute_item" {
                break;
            }
            if self.text(p).contains("macro_export") {
                return true;
            }
            prev = p.prev_named_sibling();
        }
        false
    }

    /// `Foo<T>` → `Foo`, `&mut a::Foo` → `Foo`.
    fn rust_type_name(&self, mut node: Node) -> String {
        loop {
            match node.kind() {
                "type_identifier" | "identifier" | "primitive_type" => {
                    return self.text(node).to_string()
                }
                "generic_type" | "reference_type" | "pointer_type" => {
                    match node.child_by_field_name("type") {
                        Some(inner) => node = inner,
                        None => return String::new(),
                    }
                }
                "scoped_type_identifier" | "scoped_identifier" => {
                    return self
                        .field_text(node, "name")
                        .unwrap_or_default()
                        .to_string()
                }
                _ => {
                    let text = self.text(node);
                    return text.split('<').next().unwrap_or(text).trim().to_string();
                }
            }
        }
    }

    fn rust_callee(&self, mut func: Node) -> Option<(&'a str, Option<&'a str>)> {
        loop {
            return match func.kind() {
                "identifier" => Some((self.text(func), None)),
                "scoped_identifier" => {
                    let name = self.field_text(func, "name")?;
                    Some((name, self.field_text(func, "path")))
                }
                "field_expression" => {
                    let field = self.field_text(func, "field")?;
                    Some((field, self.field_text(func, "value")))
                }
                "generic_function" => {
                    func = func.child_by_field_name("function")?;
                    continue;
                }
                _ => None,
            };
        }
    }

    fn rust_use(&mut self, node: Node) {
        let Some(arg) = node.child_by_field_name("argument") else {
            return;
        };
        // `a::b::C` binds `C`; `a::b::self` binds `b`.
        let binding = |full: &str, alias: Option<&str>| -> Option<(String, String)> {
            let full = full.strip_suffix("::self").unwrap_or(full);
            if full.ends_with('*') || full.is_empty() {
                return None;
            }
            let local = alias.unwrap_or_else(|| full.rsplit("::").next().unwrap_or(full));
            Some((local.to_string(), full.to_string()))
        };
        match arg.kind() {
            "scoped_use_list" | "use_list" => {
                let prefix = if arg.kind() == "use_list" {
                    ""
                } else {
                    self.field_text(arg, "path").unwrap_or("")
                };
                let mut leaves = Vec::new();
                let list = if arg.kind() == "use_list" {
                    Some(arg)
                } else {
                    arg.child_by_field_name("list")
                };
                if let Some(list) = list {
                    self.rust_use_leaves(list, "", &mut leaves, 0);
                }
                let bindings = leaves
                    .iter()
                    .filter_map(|(leaf, alias)| {
                        let full = if prefix.is_empty() {
                            leaf.clone()
                        } else if leaf == "self" {
                            prefix.to_string()
                        } else {
                            format!("{prefix}::{leaf}")
                        };
                        binding(&full, alias.as_deref())
                    })
                    .collect();
                let names = leaves.into_iter().map(|(leaf, _)| leaf).collect();
                self.push_import_bound(node, prefix, names, bindings);
            }
            "use_wildcard" => {
                let text = self.text(arg);
                let module = text.trim_end_matches('*').trim_end_matches("::");
                self.push_import(node, module, vec!["*".to_string()]);
            }
            "use_as_clause" => {
                let path = self.field_text(arg, "path").unwrap_or("");
                let alias = self.field_text(arg, "alias");
                let bindings = binding(path, alias).into_iter().collect();
                self.push_import_bound(node, path, Vec::new(), bindings);
            }
            _ => {
                let text = self.text(arg);
                let bindings = binding(text, None).into_iter().collect();
                self.push_import_bound(node, text, Vec::new(), bindings);
            }
        }
    }

    /// Flatten a use tree into (path relative to the tree root, alias).
    fn rust_use_leaves(
        &self,
        list: Node,
        prefix: &str,
        out: &mut Vec<(String, Option<String>)>,
        depth: usize,
    ) {
        if depth > 32 {
            return;
        }
        let join = |a: &str, b: &str| {
            if a.is_empty() {
                b.to_string()
            } else {
                format!("{a}::{b}")
            }
        };
        let mut cursor = list.walk();
        for child in list.named_children(&mut cursor) {
            match child.kind() {
                "identifier" | "self" | "crate" | "super" | "scoped_identifier" => {
                    out.push((join(prefix, self.text(child)), None))
                }
                "use_as_clause" => {
                    if let Some(path) = self.field_text(child, "path") {
                        let alias = self.field_text(child, "alias").map(str::to_string);
                        out.push((join(prefix, path), alias));
                    }
                }
                "use_wildcard" => out.push((join(prefix, self.text(child)), None)),
                "scoped_use_list" => {
                    let nested = join(prefix, self.field_text(child, "path").unwrap_or(""));
                    if let Some(inner) = child.child_by_field_name("list") {
                        self.rust_use_leaves(inner, &nested, out, depth + 1);
                    }
                }
                "use_list" => self.rust_use_leaves(child, prefix, out, depth + 1),
                _ => {}
            }
        }
    }

    // ── TypeScript / JavaScript ────────────────────────────────────────────

    fn visit_es<'t>(&mut self, node: Node<'t>, flags: u8, q: &mut Queue<'_, 't>) {
        let exported = flags & EXPORTED != 0;
        match node.kind() {
            "import_statement" => self.es_import(node),
            "export_statement" => {
                if let Some(source) = node.child_by_field_name("source") {
                    return self.es_reexport(node, source);
                }
                if let Some(decl) = node.child_by_field_name("declaration") {
                    return q.visit_with(decl, EXPORTED);
                }
                if let Some(value) = node.child_by_field_name("value") {
                    if value.kind() == "identifier" {
                        self.exported_names.insert(self.text(value).to_string());
                    }
                    return q.visit_with(value, EXPORTED);
                }
                // `export { a, b as c }` marks local declarations exported.
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "export_clause" {
                        let mut c2 = child.walk();
                        for spec in child.named_children(&mut c2) {
                            if let Some(name) = self.field_text(spec, "name") {
                                self.exported_names.insert(name.to_string());
                            }
                        }
                    }
                }
            }
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return q.children(node);
                };
                let name = self.text(name_node);
                if self.at_top_level() {
                    let exported = exported || self.es_module_exported();
                    self.push_symbol(node, name_node, name, SymbolKind::Function, exported, None);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let name_node = node.child_by_field_name("name");
                let name = name_node.map(|n| self.text(n)).unwrap_or("default");
                let exported = exported || self.es_module_exported();
                if let (true, Some(name_node)) = (self.at_top_level(), name_node) {
                    let end = node.child_by_field_name("body").map(|b| b.start_byte());
                    self.push_symbol(node, name_node, name, SymbolKind::Class, exported, end);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.push_scope(name, ScopeKind::Type, Container::Plain, exported);
                    q.children(body);
                    q.pop_scope();
                }
            }
            "interface_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                if !self.at_top_level() {
                    return;
                }
                let name = self.text(name_node);
                let exported = exported || self.es_module_exported();
                let end = node.child_by_field_name("body").map(|b| b.start_byte());
                self.push_symbol(node, name_node, name, SymbolKind::Interface, exported, end);
                if let Some(body) = node.child_by_field_name("body") {
                    self.push_scope(name, ScopeKind::Type, Container::Interface, exported);
                    q.children(body);
                    q.pop_scope();
                }
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return q.children(node);
                };
                let name = self.text(name_node);
                if self.at_top_level() && self.in_type_scope() {
                    let exported = !name.starts_with('#') && !self.es_is_private_member(node);
                    self.push_symbol(node, name_node, name, SymbolKind::Method, exported, None);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
            }
            "public_field_definition" | "field_definition" => {
                let name_node = node
                    .child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("property"));
                match (name_node, node.child_by_field_name("value")) {
                    (Some(name_node), Some(value)) if is_es_function(value.kind()) => {
                        let name = self.text(name_node);
                        if self.at_top_level() && self.in_type_scope() {
                            let exported =
                                !name.starts_with('#') && !self.es_is_private_member(node);
                            let end = value.child_by_field_name("body").map(|b| b.start_byte());
                            self.push_symbol(
                                node,
                                name_node,
                                name,
                                SymbolKind::Method,
                                exported,
                                end,
                            );
                        }
                        let caller = self.caller_name(name);
                        self.enter_callable(caller, q, |q| q.body_of(value));
                    }
                    (_, Some(value)) => q.visit(value),
                    _ => {}
                }
            }
            "type_alias_declaration" | "enum_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                if !self.at_top_level() {
                    return;
                }
                let kind = if node.kind() == "enum_declaration" {
                    SymbolKind::Enum
                } else {
                    SymbolKind::TypeAlias
                };
                let exported = exported || self.es_module_exported();
                let end = match kind {
                    SymbolKind::Enum => node.child_by_field_name("body").map(|b| b.start_byte()),
                    _ => None,
                };
                let name = self.text(name_node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    exported,
                    end.or(Some(node.end_byte())),
                );
            }
            "internal_module" | "module" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return q.children(node);
                };
                let name = string_literal_value(self.text(name_node));
                let exported = exported || self.es_module_exported();
                if self.at_top_level() {
                    self.push_symbol(node, name_node, &name, SymbolKind::Module, exported, None);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.push_scope(&name, ScopeKind::Module, Container::Plain, exported);
                    q.children(body);
                    q.pop_scope();
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                let is_const = node.child(0).is_some_and(|c| c.kind() == "const");
                let flags = (flags & EXPORTED) | if is_const { CONST_DECL } else { 0 };
                q.children_with(node, flags);
            }
            "variable_declarator" => self.es_declarator(node, flags, q),
            "call_expression" => {
                self.es_call(node);
                q.children(node);
            }
            "new_expression" => {
                if let Some(ctor) = node.child_by_field_name("constructor") {
                    match ctor.kind() {
                        "identifier" => {
                            let name = self.text(ctor);
                            self.push_call(node, name, Some("new"));
                        }
                        "member_expression" => {
                            if let Some(prop) = self.field_text(ctor, "property") {
                                self.push_call(node, prop, Some("new"));
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "pair" => match (
                node.child_by_field_name("key"),
                node.child_by_field_name("value"),
            ) {
                (Some(key), Some(value)) if is_es_function(value.kind()) => {
                    let name = string_literal_value(self.text(key));
                    let caller = self.caller_name(&name);
                    self.enter_callable(caller, q, |q| q.body_of(value));
                }
                _ => q.children(node),
            },
            "function_expression" | "function" | "generator_function" => {
                match node.child_by_field_name("name") {
                    Some(name_node) => {
                        let caller = self.caller_name(self.text(name_node));
                        self.enter_callable(caller, q, |q| q.body_of(node));
                    }
                    None => q.children(node),
                }
            }
            "comment" | "string" | "regex" | "html_comment" => {}
            _ => q.children(node),
        }
    }

    /// Declarations inside an exported namespace are visible through it.
    fn es_module_exported(&self) -> bool {
        matches!(self.scopes.last(), Some(s) if s.kind == ScopeKind::Module && s.exported)
    }

    fn es_is_private_member(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let private = node.children(&mut cursor).any(|c| {
            c.kind() == "accessibility_modifier" && matches!(self.text(c), "private" | "protected")
        });
        private
    }

    fn es_declarator<'t>(&mut self, decl: Node<'t>, flags: u8, q: &mut Queue<'_, 't>) {
        let value = decl.child_by_field_name("value");
        if let Some(value) = value {
            if self.es_require_declarator(decl, value) {
                return;
            }
        }
        let Some(name_node) = decl
            .child_by_field_name("name")
            .filter(|n| n.kind() == "identifier")
        else {
            if let Some(value) = value {
                q.visit(value);
            }
            return;
        };
        let name = self.text(name_node);
        let exported = flags & EXPORTED != 0 || self.es_module_exported();
        match value {
            Some(value) if is_es_function(value.kind()) => {
                if self.at_top_level() {
                    let end = value.child_by_field_name("body").map(|b| b.start_byte());
                    self.push_symbol(decl, name_node, name, SymbolKind::Function, exported, end);
                }
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.body_of(value));
            }
            Some(value) if value.kind() == "class" => {
                if self.at_top_level() {
                    let end = value.child_by_field_name("body").map(|b| b.start_byte());
                    self.push_symbol(decl, name_node, name, SymbolKind::Class, exported, end);
                }
                if let Some(body) = value.child_by_field_name("body") {
                    self.push_scope(name, ScopeKind::Type, Container::Plain, exported);
                    q.children(body);
                    q.pop_scope();
                }
            }
            _ => {
                // A module-level binding is part of the file's structure
                // whether or not it is exported — `const router =
                // express.Router()` is exactly what someone searches for.
                if self.at_top_level() {
                    let kind = if flags & CONST_DECL != 0 {
                        SymbolKind::Constant
                    } else {
                        SymbolKind::Variable
                    };
                    let end = value.map(|v| v.start_byte());
                    self.push_symbol(decl, name_node, name, kind, exported, end);
                }
                if let Some(value) = value {
                    q.visit(value);
                }
            }
        }
    }

    fn es_reexport(&mut self, node: Node, source: Node) {
        let module = string_literal_value(self.text(source));
        let mut names = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "export_clause" => {
                    let mut c2 = child.walk();
                    for spec in child.named_children(&mut c2) {
                        if let Some(n) = self.field_text(spec, "name") {
                            names.push(string_literal_value(n));
                        }
                    }
                }
                "namespace_export" => names.push("*".to_string()),
                _ => {}
            }
        }
        if names.is_empty() {
            names.push("*".to_string());
        }
        self.push_import(node, &module, names);
    }

    fn es_import(&mut self, node: Node) {
        let source = node.child_by_field_name("source").or_else(|| {
            let mut cursor = node.walk();
            let clause = node
                .named_children(&mut cursor)
                .find(|c| c.kind() == "import_require_clause");
            clause.and_then(|c| c.child_by_field_name("source"))
        });
        let Some(source) = source else {
            return;
        };
        let module = string_literal_value(self.text(source));
        let mut names = Vec::new();
        let mut bindings = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                // TS `import x = require('y')`
                "import_require_clause" => {
                    let mut c2 = child.walk();
                    let local = child
                        .named_children(&mut c2)
                        .find(|c| c.kind() == "identifier");
                    if let Some(local) = local {
                        bindings.push((self.text(local).to_string(), module.clone()));
                    }
                }
                "import_clause" => {
                    let mut c2 = child.walk();
                    for part in child.named_children(&mut c2) {
                        match part.kind() {
                            "identifier" => {
                                names.push("default".to_string());
                                bindings.push((self.text(part).to_string(), module.clone()));
                            }
                            "namespace_import" => {
                                names.push("*".to_string());
                                let mut c3 = part.walk();
                                let local = part
                                    .named_children(&mut c3)
                                    .find(|c| c.kind() == "identifier");
                                if let Some(local) = local {
                                    bindings.push((self.text(local).to_string(), module.clone()));
                                }
                            }
                            "named_imports" => {
                                let mut c3 = part.walk();
                                for spec in part.named_children(&mut c3) {
                                    if let Some(n) = self.field_text(spec, "name") {
                                        let name = string_literal_value(n);
                                        let local = self
                                            .field_text(spec, "alias")
                                            .map(string_literal_value);
                                        bindings.push((
                                            local.unwrap_or_else(|| name.clone()),
                                            format!("{module}.{name}"),
                                        ));
                                        names.push(name);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        self.push_import_bound(node, &module, names, bindings);
    }

    /// `const x = require('m')` / `const { a, b: c } = require('m')`.
    fn es_require_declarator(&mut self, decl: Node, value: Node) -> bool {
        let is_require = value.kind() == "call_expression"
            && value
                .child_by_field_name("function")
                .is_some_and(|f| f.kind() == "identifier" && self.text(f) == "require");
        let Some(module) = is_require
            .then(|| self.es_first_string_arg(value))
            .flatten()
        else {
            return false;
        };
        let mut bindings = Vec::new();
        if let Some(pattern) = decl.child_by_field_name("name") {
            match pattern.kind() {
                "identifier" => bindings.push((self.text(pattern).to_string(), module.clone())),
                "object_pattern" => {
                    let mut cursor = pattern.walk();
                    for prop in pattern.named_children(&mut cursor) {
                        match prop.kind() {
                            "shorthand_property_identifier_pattern" => {
                                let name = self.text(prop);
                                bindings.push((name.to_string(), format!("{module}.{name}")));
                            }
                            "pair_pattern" => {
                                let key = prop.child_by_field_name("key").map(|k| self.text(k));
                                let local = prop.child_by_field_name("value").map(|v| self.text(v));
                                if let (Some(key), Some(local)) = (key, local) {
                                    bindings.push((local.to_string(), format!("{module}.{key}")));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        self.push_import_bound(value, &module, Vec::new(), bindings);
        true
    }

    fn es_call(&mut self, node: Node) {
        let Some(func) = node.child_by_field_name("function") else {
            return;
        };
        match func.kind() {
            "identifier" => {
                let name = self.text(func);
                if name == "require" {
                    if let Some(module) = self.es_first_string_arg(node) {
                        self.push_import(node, &module, Vec::new());
                    }
                    return;
                }
                self.push_call(node, name, None);
            }
            "import" => {
                if let Some(module) = self.es_first_string_arg(node) {
                    self.push_import(node, &module, Vec::new());
                }
            }
            "member_expression" => {
                if let Some(prop) = self.field_text(func, "property") {
                    let object = self.field_text(func, "object");
                    self.push_call(node, prop, object);
                }
            }
            _ => {}
        }
    }

    fn es_first_string_arg(&self, call: Node) -> Option<String> {
        let args = call.child_by_field_name("arguments")?;
        let first = args.named_child(0)?;
        match first.kind() {
            "string" => Some(string_literal_value(self.text(first))),
            "template_string" if !self.text(first).contains("${") => {
                Some(string_literal_value(self.text(first)))
            }
            _ => None,
        }
    }

    // ── Python ─────────────────────────────────────────────────────────────

    fn visit_python<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import_statement" => {
                let mut cursor = node.walk();
                // `import a.b` binds `a`; `import a.b as c` binds `c` → `a.b`.
                let modules: Vec<(String, (String, String))> = node
                    .children_by_field_name("name", &mut cursor)
                    .filter_map(|n| match n.kind() {
                        "aliased_import" => {
                            let module = self.field_text(n, "name")?.to_string();
                            let alias = self.field_text(n, "alias")?.to_string();
                            Some((module.clone(), (alias, module)))
                        }
                        _ => {
                            let module = self.text(n).to_string();
                            let top = module.split('.').next().unwrap_or(&module).to_string();
                            Some((module, (top.clone(), top)))
                        }
                    })
                    .collect();
                for (module, binding) in modules {
                    self.push_import_bound(node, &module, Vec::new(), vec![binding]);
                }
            }
            "import_from_statement" => {
                let module = self
                    .field_text(node, "module_name")
                    .unwrap_or("")
                    .to_string();
                let pairs: Vec<(String, String)> = {
                    let mut cursor = node.walk();
                    node.children_by_field_name("name", &mut cursor)
                        .filter_map(|n| match n.kind() {
                            "aliased_import" => Some((
                                self.field_text(n, "name")?.to_string(),
                                self.field_text(n, "alias")?.to_string(),
                            )),
                            _ => {
                                let name = self.text(n).to_string();
                                Some((name.clone(), name))
                            }
                        })
                        .collect()
                };
                let sep = if module.is_empty() || module.ends_with('.') {
                    ""
                } else {
                    "."
                };
                let bindings = pairs
                    .iter()
                    .map(|(name, local)| (local.clone(), format!("{module}{sep}{name}")))
                    .collect();
                let mut names: Vec<String> = pairs.into_iter().map(|(name, _)| name).collect();
                if has_child(node, "wildcard_import") {
                    names.push("*".to_string());
                }
                self.push_import_bound(node, &module, names, bindings);
            }
            "class_definition" => self.py_class(node, q),
            "function_definition" => self.py_function(node, node, q),
            "decorated_definition" => {
                // Decorators themselves are skipped: `@app.get(...)` is
                // configuration, not a call made by any function.
                if let Some(def) = node.child_by_field_name("definition") {
                    match def.kind() {
                        "function_definition" => self.py_function(def, node, q),
                        "class_definition" => self.py_class(def, q),
                        _ => q.visit(def),
                    }
                }
            }
            // Module-level bindings and class attributes are declarations;
            // assignments inside a function body are locals, which
            // `at_top_level` excludes.
            "assignment" if self.at_top_level() => {
                if let Some(left) = node.child_by_field_name("left") {
                    let name = self.text(left);
                    if left.kind() == "identifier" {
                        let kind = if is_upper_snake(name) {
                            SymbolKind::Constant
                        } else {
                            SymbolKind::Variable
                        };
                        let end = node.child_by_field_name("right").map(|r| r.start_byte());
                        self.push_symbol(node, left, name, kind, python_exported(name), end);
                    }
                }
                q.children(node);
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    match func.kind() {
                        "identifier" => {
                            let name = self.text(func);
                            self.push_call(node, name, None);
                        }
                        "attribute" => {
                            if let Some(attr) = self.field_text(func, "attribute") {
                                let object = self.field_text(func, "object");
                                self.push_call(node, attr, object);
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "comment" | "string" | "decorator" => {}
            _ => q.children(node),
        }
    }

    fn py_class<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let name = self.text(name_node);
        let exported = python_exported(name);
        if self.at_top_level() {
            self.push_symbol(node, name_node, name, SymbolKind::Class, exported, None);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.push_scope(name, ScopeKind::Type, Container::Plain, exported);
            q.visit(body);
            q.pop_scope();
        }
    }

    /// `decl` is the decorated definition when there is one (for the span and
    /// signature), else the function itself.
    fn py_function<'t>(&mut self, node: Node<'t>, decl: Node<'t>, q: &mut Queue<'_, 't>) {
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let name = self.text(name_node);
        if self.at_top_level() {
            let kind = if self.in_type_scope() {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            };
            let end = node.child_by_field_name("body").map(|b| b.start_byte());
            self.push_symbol(decl, name_node, name, kind, python_exported(name), end);
        }
        if let Some(body) = node.child_by_field_name("body") {
            let caller = self.caller_name(name);
            self.enter_callable(caller, q, |q| q.visit(body));
        }
    }

    // ── Go ─────────────────────────────────────────────────────────────────

    fn visit_go<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import_declaration" | "import_spec_list" => {
                let mut specs = Vec::new();
                collect_kinds(node, &["import_spec"], 1, &mut specs);
                for spec in specs {
                    if let Some(path) = self.field_text(spec, "path") {
                        let module = string_literal_value(path);
                        let local = match self.field_text(spec, "name") {
                            Some(alias) => alias.to_string(),
                            None => module.rsplit('/').next().unwrap_or(&module).to_string(),
                        };
                        let bindings = if local == "." {
                            Vec::new()
                        } else {
                            vec![(local, module.clone())]
                        };
                        self.push_import_bound(spec, &module, Vec::new(), bindings);
                    }
                }
            }
            "type_declaration" => {
                let mut cursor = node.walk();
                let specs: Vec<Node> = node
                    .named_children(&mut cursor)
                    .filter(|s| matches!(s.kind(), "type_spec" | "type_alias"))
                    .collect();
                for spec in specs {
                    self.go_type_spec(spec);
                }
            }
            "function_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    SymbolKind::Function,
                    go_exported(name),
                    None,
                );
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
            }
            "method_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let receiver = node
                    .child_by_field_name("receiver")
                    .and_then(|r| self.go_receiver_type(r))
                    .unwrap_or_default();
                if !receiver.is_empty() {
                    self.push_scope(
                        &receiver,
                        ScopeKind::Type,
                        Container::Plain,
                        go_exported(&receiver),
                    );
                }
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    SymbolKind::Method,
                    go_exported(name),
                    None,
                );
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
                if !receiver.is_empty() {
                    q.pop_scope();
                }
            }
            "const_declaration" | "var_declaration" if self.at_top_level() => {
                let kind = if node.kind() == "const_declaration" {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let mut specs = Vec::new();
                collect_kinds(node, &["const_spec", "var_spec"], 2, &mut specs);
                for spec in specs {
                    let mut cursor = spec.walk();
                    let names: Vec<Node> =
                        spec.children_by_field_name("name", &mut cursor).collect();
                    let end = spec.child_by_field_name("value").map(|v| v.start_byte());
                    for name_node in names {
                        let name = self.text(name_node);
                        if name != "_" {
                            self.push_symbol(spec, name_node, name, kind, go_exported(name), end);
                        }
                    }
                    if let Some(value) = spec.child_by_field_name("value") {
                        q.visit(value);
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    match func.kind() {
                        "identifier" => {
                            let name = self.text(func);
                            self.push_call(node, name, None);
                        }
                        "selector_expression" => {
                            if let Some(field) = self.field_text(func, "field") {
                                let operand = self.field_text(func, "operand");
                                self.push_call(node, field, operand);
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "comment" | "interpreted_string_literal" | "raw_string_literal" => {}
            _ => q.children(node),
        }
    }

    fn go_type_spec(&mut self, spec: Node) {
        let Some(name_node) = spec.child_by_field_name("name") else {
            return;
        };
        let name = self.text(name_node);
        let ty = spec.child_by_field_name("type");
        let kind = match (spec.kind(), ty.map(|t| t.kind())) {
            ("type_spec", Some("struct_type")) => SymbolKind::Struct,
            ("type_spec", Some("interface_type")) => SymbolKind::Interface,
            _ => SymbolKind::TypeAlias,
        };
        let exported = go_exported(name);
        let end = match kind {
            SymbolKind::Struct | SymbolKind::Interface => self.first_brace(spec),
            _ => None,
        };
        self.push_symbol(spec, name_node, name, kind, exported, end);
        if let (SymbolKind::Interface, Some(ty)) = (kind, ty) {
            self.push_scope(name, ScopeKind::Type, Container::Interface, exported);
            let mut cursor = ty.walk();
            let elems: Vec<Node> = ty
                .named_children(&mut cursor)
                .filter(|e| e.kind() == "method_elem")
                .collect();
            for elem in elems {
                if let Some(m) = elem.child_by_field_name("name") {
                    let mname = self.text(m);
                    self.push_symbol(
                        elem,
                        m,
                        mname,
                        SymbolKind::Method,
                        go_exported(mname),
                        Some(elem.end_byte()),
                    );
                }
            }
            self.scopes.pop();
        }
    }

    fn go_receiver_type(&self, receiver: Node) -> Option<String> {
        let mut cursor = receiver.walk();
        let param = receiver
            .named_children(&mut cursor)
            .find(|c| c.kind() == "parameter_declaration")?;
        let mut ty = param.child_by_field_name("type")?;
        loop {
            match ty.kind() {
                "pointer_type" => ty = ty.named_child(0)?,
                "generic_type" => ty = ty.child_by_field_name("type")?,
                _ => break,
            }
        }
        Some(self.text(ty).to_string())
    }

    // ── PHP ────────────────────────────────────────────────────────────────

    fn visit_php<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "namespace_definition" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    q.children(node);
                    return;
                };
                let name = compact_expr(self.text(name_node));
                self.push_symbol(
                    node,
                    name_node,
                    &name,
                    SymbolKind::Module,
                    true,
                    Some(name_node.end_byte()),
                );
                self.push_scope(&name, ScopeKind::Module, Container::Plain, true);
                // `namespace App;` with no block covers the rest of the file,
                // so that scope deliberately outlives this node.
                if let Some(body) = node.child_by_field_name("body") {
                    q.visit(body);
                    q.pop_scope();
                }
            }
            "namespace_use_declaration" => self.php_use(node),
            "require_expression"
            | "require_once_expression"
            | "include_expression"
            | "include_once_expression" => {
                // `require __DIR__ . '/boot.php'` — take the literal part.
                let text = self.text(node);
                if let Some(path) = php_literal_path(text) {
                    self.push_import(node, &path, Vec::new());
                }
            }
            "class_declaration"
            | "interface_declaration"
            | "trait_declaration"
            | "enum_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let (kind, container) = match node.kind() {
                    "interface_declaration" => (SymbolKind::Interface, Container::Interface),
                    "trait_declaration" => (SymbolKind::Trait, Container::Plain),
                    "enum_declaration" => (SymbolKind::Enum, Container::Plain),
                    _ => (SymbolKind::Class, Container::Plain),
                };
                self.push_symbol(node, name_node, name, kind, true, self.first_brace(node));
                let prefix = self.php_class_route_prefix(node);
                self.push_scope(name, ScopeKind::Type, container, true);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.route_prefix = prefix;
                }
                q.body_of(node);
                q.pop_scope();
            }
            "method_declaration" | "function_definition" | "function_static_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("return_type")
                    .or_else(|| node.child_by_field_name("parameters"))
                    .map(|n| n.end_byte());
                self.push_symbol(node, name_node, name, kind, self.php_is_public(node), end);
                self.php_routes(node, name);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.body_of(node));
            }
            "property_declaration" => {
                let exported = self.php_is_public(node);
                let mut elements = Vec::new();
                collect_kinds(node, &["property_element"], 1, &mut elements);
                for element in elements {
                    let Some(variable) = element.named_child(0) else {
                        continue;
                    };
                    let name = self.text(variable).trim_start_matches('$');
                    self.push_symbol(
                        node,
                        variable,
                        name,
                        SymbolKind::Variable,
                        exported,
                        Some(element.end_byte()),
                    );
                }
            }
            "const_declaration" | "enum_case" => {
                let exported = self.php_is_public(node);
                let mut elements = Vec::new();
                collect_kinds(node, &["const_element"], 1, &mut elements);
                if elements.is_empty() {
                    // An enum case carries its name directly.
                    if let Some(name_node) = node.child_by_field_name("name") {
                        let name = self.text(name_node);
                        self.push_symbol(
                            node,
                            name_node,
                            name,
                            SymbolKind::Constant,
                            true,
                            Some(node.end_byte()),
                        );
                    }
                    return;
                }
                for element in elements {
                    let Some(name_node) = element.named_child(0) else {
                        continue;
                    };
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::Constant,
                        exported,
                        Some(element.end_byte()),
                    );
                }
            }
            "function_call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    let name = compact_expr(self.text(function));
                    let (scope, simple) = match name.rsplit_once('\\') {
                        Some((scope, simple)) => (Some(scope.to_string()), simple.to_string()),
                        None => (None, name),
                    };
                    self.push_call(node, &simple, scope.as_deref());
                    // `require`-style calls are not function calls.
                    if matches!(simple.as_str(), "define") {
                        if let Some(path) = self.php_first_string(node) {
                            self.push_symbol(
                                node,
                                function,
                                &path,
                                SymbolKind::Constant,
                                true,
                                Some(node.end_byte()),
                            );
                        }
                    }
                }
                q.children(node);
            }
            "member_call_expression" | "nullsafe_member_call_expression" => {
                if let Some(name) = self.field_text(node, "name") {
                    let object = self.field_text(node, "object").map(compact_expr);
                    self.push_call(node, name, object.as_deref());
                }
                q.children(node);
            }
            "scoped_call_expression" => {
                if let Some(name) = self.field_text(node, "name") {
                    let scope = self.field_text(node, "scope").map(compact_expr);
                    self.push_call(node, name, scope.as_deref());
                }
                q.children(node);
            }
            "object_creation_expression" => {
                let mut cursor = node.walk();
                let class = node
                    .named_children(&mut cursor)
                    .find(|c| matches!(c.kind(), "name" | "qualified_name"));
                if let Some(class) = class {
                    let text = compact_expr(self.text(class));
                    let simple = text.rsplit('\\').next().unwrap_or(&text).to_string();
                    self.push_call(node, &simple, Some("new"));
                }
                q.children(node);
            }
            "comment" | "string" | "encapsed_string" | "heredoc" | "shell_command_expression" => {}
            _ => q.children(node),
        }
    }

    /// `use App\Models\User;`, `use App\Services\{Mailer, Billing};`,
    /// `use App\Models\User as U;`
    fn php_use(&mut self, node: Node) {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        let group_prefix = children
            .iter()
            .find(|c| c.kind() == "namespace_name")
            .map(|c| compact_expr(self.text(*c)));
        let mut clauses = Vec::new();
        collect_kinds(node, &["namespace_use_clause"], 2, &mut clauses);
        for clause in clauses {
            // `use A\\B as C` puts the local name in an `alias` field.
            let alias_node = clause.child_by_field_name("alias");
            let mut inner = clause.walk();
            let target = clause
                .named_children(&mut inner)
                .filter(|c| matches!(c.kind(), "qualified_name" | "name"))
                .find(|c| Some(c.id()) != alias_node.map(|a| a.id()))
                .map(|c| compact_expr(self.text(c)));
            let Some(target) = target else { continue };
            let full = match &group_prefix {
                Some(prefix) if !target.starts_with(prefix.as_str()) => {
                    format!("{prefix}\\{target}")
                }
                _ => target.clone(),
            };
            let local = alias_node
                .map(|a| self.text(a).to_string())
                .unwrap_or_else(|| full.rsplit('\\').next().unwrap_or(&full).to_string());
            self.push_import_bound(node, &full, Vec::new(), vec![(local, full.clone())]);
        }
    }

    fn php_first_string(&self, call: Node) -> Option<String> {
        let args = call.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        for arg in args.named_children(&mut cursor) {
            let text = self.text(arg).trim();
            if text.starts_with('\'') || text.starts_with('"') {
                return Some(string_literal_value(text));
            }
            if let Some(inner) = arg.named_child(0) {
                let text = self.text(inner).trim();
                if text.starts_with('\'') || text.starts_with('"') {
                    return Some(string_literal_value(text));
                }
            }
        }
        None
    }

    /// PHP members default to public.
    fn php_is_public(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let visibility = node
            .named_children(&mut cursor)
            .find(|c| c.kind() == "visibility_modifier")
            .map(|c| self.text(c).to_string());
        match visibility {
            Some(modifier) => modifier == "public",
            None => true,
        }
    }

    /// Symfony puts a route prefix on the controller class:
    /// `#[Route('/api/users')]`.
    fn php_class_route_prefix(&self, node: Node) -> Option<String> {
        let mut cursor = node.walk();
        let attributes: Vec<Node> = node
            .named_children(&mut cursor)
            .filter(|c| c.kind() == "attribute_list")
            .collect();
        for list in attributes {
            let text = self.text(list);
            if let Some(route) = php_attribute_route(text) {
                return Some(route.1);
            }
        }
        None
    }

    /// Symfony attribute routing: `#[Route('/users/{id}', methods: ['GET'])]`.
    fn php_routes(&mut self, method: Node, name: &str) {
        let prefix = self
            .scopes
            .last()
            .and_then(|s| s.route_prefix.clone())
            .unwrap_or_default();
        let mut cursor = method.walk();
        let lists: Vec<Node> = method
            .named_children(&mut cursor)
            .filter(|c| c.kind() == "attribute_list")
            .collect();
        for list in lists {
            let Some((verbs, path)) = php_attribute_route(self.text(list)) else {
                continue;
            };
            for verb in verbs {
                self.facts.routes.push(Route {
                    method: verb,
                    path: join_route(&prefix, &path),
                    handler: self.qualify(name),
                    file: Arc::clone(&self.path),
                    line: method.start_position().row + 1,
                });
            }
        }
    }

    // ── Ruby ───────────────────────────────────────────────────────────────

    fn visit_ruby<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "module" | "class" | "singleton_class" => {
                let name = match node.child_by_field_name("name") {
                    Some(name_node) => compact_expr(self.text(name_node)),
                    // `class << self` reopens the current type.
                    None => {
                        q.children(node);
                        return;
                    }
                };
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let kind = if node.kind() == "module" {
                    SymbolKind::Module
                } else {
                    SymbolKind::Class
                };
                let end = node
                    .child_by_field_name("superclass")
                    .map(|s| s.end_byte())
                    .or(Some(name_node.end_byte()));
                self.push_symbol(node, name_node, &name, kind, true, end);
                let scope_kind = if node.kind() == "module" {
                    ScopeKind::Module
                } else {
                    ScopeKind::Type
                };
                self.push_scope(&name, scope_kind, Container::Plain, true);
                q.body_of(node);
                q.pop_scope();
            }
            "method" | "singleton_method" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() || node.kind() == "singleton_method" {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("parameters")
                    .map(|p| p.end_byte())
                    .or(Some(name_node.end_byte()));
                self.push_symbol(node, name_node, name, kind, self.ruby_is_public(node), end);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.body_of(node));
            }
            // `MAX = 10` at class or module level.
            "assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    if left.kind() == "constant" && self.at_top_level() {
                        let name = self.text(left);
                        let end = node.child_by_field_name("right").map(|r| r.start_byte());
                        self.push_symbol(node, left, name, SymbolKind::Constant, true, end);
                    }
                }
                q.children(node);
            }
            "call" => {
                let Some(method_node) = node.child_by_field_name("method") else {
                    q.children(node);
                    return;
                };
                let method = self.text(method_node);
                match method {
                    "require" | "require_relative" | "load" | "autoload" => {
                        if let Some(module) = self.ruby_first_string(node) {
                            self.push_import(node, &module, Vec::new());
                        }
                    }
                    // `attr_accessor :name` declares readers and writers.
                    "attr_accessor" | "attr_reader" | "attr_writer" => {
                        for name in self.ruby_symbol_args(node) {
                            self.push_symbol(
                                node,
                                method_node,
                                &name,
                                SymbolKind::Variable,
                                true,
                                Some(node.end_byte()),
                            );
                        }
                    }
                    // `include Comparable` / `extend Forwardable` are mixins:
                    // dependency edges a rule can see.
                    "include" | "extend" | "prepend" => {
                        let mut cursor = node.walk();
                        let constants: Vec<String> = node
                            .child_by_field_name("arguments")
                            .into_iter()
                            .flat_map(|args| {
                                args.named_children(&mut cursor)
                                    .filter(|a| matches!(a.kind(), "constant" | "scope_resolution"))
                                    .map(|a| compact_expr(self.text(a)))
                                    .collect::<Vec<_>>()
                            })
                            .collect();
                        for module in constants {
                            self.push_import(node, &module, Vec::new());
                        }
                    }
                    _ => {}
                }
                let receiver = self.field_text(node, "receiver").map(compact_expr);
                self.push_call(node, method, receiver.as_deref());
                q.children(node);
            }
            "comment" | "string" | "heredoc_body" | "regex" => {}
            _ => q.children(node),
        }
    }

    /// The first string argument of a call, unquoted.
    fn ruby_first_string(&self, call: Node) -> Option<String> {
        let args = call.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        let first = args
            .named_children(&mut cursor)
            .find(|a| a.kind() == "string")?;
        Some(string_literal_value(self.text(first)))
    }

    /// `attr_accessor :a, :b` → ["a", "b"].
    fn ruby_symbol_args(&self, call: Node) -> Vec<String> {
        let Some(args) = call.child_by_field_name("arguments") else {
            return Vec::new();
        };
        let mut cursor = args.walk();
        args.named_children(&mut cursor)
            .filter_map(|arg| match arg.kind() {
                "simple_symbol" => Some(self.text(arg).trim_start_matches(':').to_string()),
                "string" => Some(string_literal_value(self.text(arg))),
                _ => None,
            })
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// A bare `private` or `protected` switches the default visibility for the
    /// methods that follow it in the body.
    fn ruby_is_public(&self, node: Node) -> bool {
        let mut sibling = node.prev_named_sibling();
        while let Some(current) = sibling {
            if matches!(current.kind(), "identifier" | "call") {
                match self.text(current) {
                    "private" | "protected" => return false,
                    "public" => return true,
                    _ => {}
                }
            }
            sibling = current.prev_named_sibling();
        }
        true
    }

    // ── Kotlin ─────────────────────────────────────────────────────────────

    fn visit_kotlin<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import" => {
                let path = compact_expr(self.text(node))
                    .trim_start_matches("import")
                    .trim()
                    .to_string();
                if path.is_empty() {
                    return;
                }
                let bindings = if path.ends_with('*') {
                    Vec::new()
                } else {
                    let local = path.rsplit('.').next().unwrap_or(&path).to_string();
                    vec![(local, path.clone())]
                };
                self.push_import_bound(node, &path, Vec::new(), bindings);
            }
            "class_declaration" | "object_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let enum_body = node
                    .named_children(&mut node.walk())
                    .any(|c| c.kind() == "enum_class_body");
                let (kind, container) = if has_child(node, "interface") {
                    (SymbolKind::Interface, Container::Interface)
                } else if enum_body {
                    (SymbolKind::Enum, Container::Plain)
                } else {
                    (SymbolKind::Class, Container::Plain)
                };
                let exported = self.kotlin_is_public(node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    exported,
                    self.first_brace(node).or(Some(node.end_byte())),
                );
                self.push_scope(name, ScopeKind::Type, container, exported);
                // `class Store(val db: Db)` declares properties in its header.
                if let Some(constructor) = child_of_kind(node, "primary_constructor") {
                    self.kotlin_constructor_properties(constructor);
                }
                q.children(node);
                q.pop_scope();
            }
            // Companion members are reached through the enclosing type, so they
            // belong to its scope rather than a nested one.
            "companion_object" => q.children(node),
            "function_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("body")
                    .map(|b| b.start_byte())
                    .or_else(|| self.first_brace(node));
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    self.kotlin_is_public(node),
                    end,
                );
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.children(node));
            }
            "property_declaration" => {
                // A `val` inside a function body is a local, not a declaration.
                if !self.at_top_level() {
                    q.children(node);
                    return;
                }
                let text = self.text(node);
                let kind = if text.contains("const val") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let mut declarations = Vec::new();
                collect_kinds(node, &["variable_declaration"], 1, &mut declarations);
                let exported = self.kotlin_is_public(node);
                for declaration in declarations {
                    if let Some(name_node) = declaration.named_child(0) {
                        let name = self.text(name_node);
                        self.push_symbol(
                            node,
                            name_node,
                            name,
                            kind,
                            exported,
                            Some(declaration.end_byte()),
                        );
                    }
                }
                q.children(node);
            }
            "enum_entry" => {
                if let Some(name_node) = node.named_child(0) {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::Constant,
                        true,
                        Some(node.end_byte()),
                    );
                }
            }
            "call_expression" => {
                if let Some(target) = node.named_child(0) {
                    match target.kind() {
                        "identifier" => {
                            let name = self.text(target);
                            self.push_call(node, name, None);
                        }
                        "navigation_expression" => {
                            let receiver =
                                target.named_child(0).map(|n| compact_expr(self.text(n)));
                            if let Some(callee) = target.named_child(1) {
                                self.push_call(
                                    node,
                                    self.text(callee),
                                    receiver.as_deref().filter(|r| !r.is_empty()),
                                );
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "line_comment" | "multiline_comment" | "string_literal" | "character_literal" => {}
            _ => q.children(node),
        }
    }

    /// `class Store(private val db: Db)` — constructor parameters declared
    /// `val`/`var` are properties of the type.
    fn kotlin_constructor_properties(&mut self, constructor: Node) {
        let mut parameters = Vec::new();
        collect_kinds(constructor, &["class_parameter"], 2, &mut parameters);
        for parameter in parameters {
            let text = self.text(parameter);
            if !text.contains("val ") && !text.contains("var ") {
                continue;
            }
            let Some(name_node) = parameter
                .named_children(&mut parameter.walk())
                .find(|c| c.kind() == "identifier")
            else {
                continue;
            };
            let name = self.text(name_node);
            let exported = !text.contains("private") && !text.contains("internal");
            self.push_symbol(
                parameter,
                name_node,
                name,
                SymbolKind::Variable,
                exported,
                Some(parameter.end_byte()),
            );
        }
    }

    /// Kotlin declarations are public unless a modifier says otherwise.
    fn kotlin_is_public(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let modifiers = node
            .named_children(&mut cursor)
            .find(|c| c.kind() == "modifiers");
        match modifiers {
            Some(modifiers) => {
                let text = self.text(modifiers);
                !text.contains("private")
                    && !text.contains("internal")
                    && !text.contains("protected")
            }
            None => true,
        }
    }

    // ── Swift ──────────────────────────────────────────────────────────────

    fn visit_swift<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import_declaration" => {
                let module = compact_expr(self.text(node))
                    .trim_start_matches("import")
                    .trim()
                    .rsplit(' ')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                if !module.is_empty() {
                    self.push_import(node, &module, Vec::new());
                }
            }
            "protocol_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let exported = self.swift_is_public(node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    SymbolKind::Interface,
                    exported,
                    self.first_brace(node),
                );
                self.push_scope(name, ScopeKind::Type, Container::Interface, exported);
                q.body_of(node);
                q.pop_scope();
            }
            "class_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                // The grammar uses one node for class, struct, actor, enum and
                // extension; the keyword decides which.
                let name = compact_expr(self.text(name_node));
                let extension = has_child(node, "extension");
                let kind = if has_child(node, "struct") {
                    SymbolKind::Struct
                } else if has_child(node, "enum") {
                    SymbolKind::Enum
                } else {
                    SymbolKind::Class
                };
                let exported = self.swift_is_public(node);
                // An extension adds to an existing type rather than declaring
                // one, so it contributes members, not a symbol.
                if !extension {
                    self.push_symbol(
                        node,
                        name_node,
                        &name,
                        kind,
                        exported,
                        self.first_brace(node),
                    );
                }
                self.push_scope(&name, ScopeKind::Type, Container::Plain, exported);
                q.body_of(node);
                q.pop_scope();
            }
            "function_declaration"
            | "protocol_function_declaration"
            | "init_declaration"
            | "deinit_declaration" => {
                let name = match node.child_by_field_name("name") {
                    Some(name_node) => (self.text(name_node), name_node),
                    None if node.kind() == "init_declaration" => ("init", node),
                    None => return,
                };
                let (name, name_node) = name;
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("body")
                    .map(|b| b.start_byte())
                    .or_else(|| self.first_brace(node));
                self.push_symbol(node, name_node, name, kind, self.swift_is_public(node), end);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.children(node));
            }
            "property_declaration" => {
                if !self.at_top_level() {
                    q.children(node);
                    return;
                }
                // `let` or `var` is held by the binding pattern.
                let binding = child_of_kind(node, "value_binding_pattern")
                    .map(|b| self.text(b))
                    .unwrap_or_default();
                let kind = if binding.contains("let") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let exported = self.swift_is_public(node);
                let mut patterns = Vec::new();
                collect_kinds(node, &["pattern"], 2, &mut patterns);
                for pattern in patterns {
                    let Some(name_node) = pattern.child_by_field_name("bound_identifier") else {
                        continue;
                    };
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        kind,
                        exported,
                        Some(pattern.end_byte()),
                    );
                }
                q.children(node);
            }
            "enum_entry" => {
                let mut cursor = node.walk();
                let names: Vec<Node> = node
                    .named_children(&mut cursor)
                    .filter(|c| c.kind() == "simple_identifier")
                    .collect();
                for name_node in names {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::Constant,
                        true,
                        Some(node.end_byte()),
                    );
                }
            }
            "call_expression" => {
                if let Some(target) = node.named_child(0) {
                    match target.kind() {
                        "simple_identifier" => {
                            let name = self.text(target);
                            self.push_call(node, name, None);
                        }
                        "navigation_expression" => {
                            let receiver = target
                                .child_by_field_name("target")
                                .map(|n| compact_expr(self.text(n)));
                            let callee = target
                                .child_by_field_name("suffix")
                                .and_then(|s| s.child_by_field_name("suffix"))
                                .map(|n| self.text(n));
                            if let Some(callee) = callee {
                                self.push_call(
                                    node,
                                    callee,
                                    receiver.as_deref().filter(|r| !r.is_empty()),
                                );
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "comment" | "multiline_comment" | "line_string_literal" | "raw_string_literal" => {}
            _ => q.children(node),
        }
    }

    /// Swift defaults to `internal`; only `public` and `open` leave the module.
    fn swift_is_public(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let modifiers = node
            .named_children(&mut cursor)
            .find(|c| c.kind() == "modifiers");
        match modifiers {
            Some(modifiers) => {
                let text = self.text(modifiers);
                text.contains("public") || text.contains("open")
            }
            // A member of a protocol is part of its contract.
            None => self.container() == Container::Interface,
        }
    }

    // ── Scala ──────────────────────────────────────────────────────────────

    fn visit_scala<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "package_clause" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    q.children(node);
                    return;
                };
                let name = compact_expr(self.text(name_node));
                self.push_symbol(
                    node,
                    name_node,
                    &name,
                    SymbolKind::Module,
                    true,
                    Some(name_node.end_byte()),
                );
                self.push_scope(&name, ScopeKind::Module, Container::Plain, true);
                // `package a.b` without a block covers the rest of the file.
                if let Some(body) = node.child_by_field_name("body") {
                    q.visit(body);
                    q.pop_scope();
                }
            }
            "import_declaration" => {
                let mut cursor = node.walk();
                let mut path = Vec::new();
                let mut names = Vec::new();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "namespace_selectors" => {
                            let mut inner = child.walk();
                            names.extend(
                                child
                                    .named_children(&mut inner)
                                    .map(|n| self.text(n).to_string()),
                            );
                        }
                        "wildcard" => names.push("*".to_string()),
                        _ => path.push(compact_expr(self.text(child))),
                    }
                }
                let module = path.join(".");
                if module.is_empty() && names.is_empty() {
                    return;
                }
                let bindings = if names.is_empty() {
                    let local = module.rsplit('.').next().unwrap_or(&module).to_string();
                    vec![(local, module.clone())]
                } else {
                    names
                        .iter()
                        .map(|n| (n.clone(), format!("{module}.{n}")))
                        .collect()
                };
                self.push_import_bound(node, &module, names, bindings);
            }
            "class_definition" | "object_definition" | "trait_definition" | "enum_definition" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let (kind, container) = match node.kind() {
                    "trait_definition" => (SymbolKind::Trait, Container::Trait),
                    "enum_definition" => (SymbolKind::Enum, Container::Plain),
                    _ => (SymbolKind::Class, Container::Plain),
                };
                let exported = self.scala_is_public(node);
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    exported,
                    node.child_by_field_name("body")
                        .map(|b| b.start_byte())
                        .or(Some(node.end_byte())),
                );
                self.push_scope(name, ScopeKind::Type, container, exported);
                q.children(node);
                q.pop_scope();
            }
            "function_definition" | "function_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("body")
                    .map(|b| b.start_byte())
                    .or(Some(node.end_byte()));
                self.push_symbol(node, name_node, name, kind, self.scala_is_public(node), end);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.children(node));
            }
            "val_definition" | "val_declaration" | "var_definition" | "var_declaration" => {
                let kind = if node.kind().starts_with("val") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let exported = self.scala_is_public(node);
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    let name = self.text(pattern);
                    if pattern.kind() == "identifier" {
                        self.push_symbol(
                            node,
                            pattern,
                            name,
                            kind,
                            exported,
                            node.child_by_field_name("value").map(|v| v.start_byte()),
                        );
                    }
                }
                q.children(node);
            }
            "type_definition" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::TypeAlias,
                        self.scala_is_public(node),
                        Some(node.end_byte()),
                    );
                }
            }
            "call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    match function.kind() {
                        "identifier" | "operator_identifier" => {
                            let name = self.text(function);
                            self.push_call(node, name, None);
                        }
                        "field_expression" => {
                            let callee = self
                                .field_text(function, "field")
                                .or_else(|| function.named_child(1).map(|n| self.text(n)));
                            let receiver = self
                                .field_text(function, "value")
                                .or_else(|| function.named_child(0).map(|n| self.text(n)))
                                .map(compact_expr);
                            if let Some(callee) = callee {
                                self.push_call(
                                    node,
                                    callee,
                                    receiver.as_deref().filter(|r| !r.is_empty()),
                                );
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "comment" | "block_comment" | "string" | "interpolated_string_expression" => {}
            _ => q.children(node),
        }
    }

    /// Scala defaults to public.
    fn scala_is_public(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let modifiers = node
            .named_children(&mut cursor)
            .find(|c| c.kind() == "modifiers");
        match modifiers {
            Some(modifiers) => !self.text(modifiers).contains("private"),
            None => true,
        }
    }

    // ── Dart ───────────────────────────────────────────────────────────────

    fn visit_dart<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import_or_export" => {
                let text = compact_expr(self.text(node));
                let Some(uri) = dart_import_uri(&text) else {
                    return;
                };
                let alias = text
                    .split_once(" as ")
                    .map(|(_, rest)| {
                        rest.trim()
                            .trim_end_matches(';')
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_string()
                    })
                    .filter(|a| !a.is_empty());
                let bindings = alias.map(|a| vec![(a, uri.clone())]).unwrap_or_default();
                self.push_import_bound(node, &uri, Vec::new(), bindings);
            }
            "class_declaration"
            | "mixin_declaration"
            | "extension_declaration"
            | "enum_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    q.children(node);
                    return;
                };
                let name = self.text(name_node);
                let kind = match node.kind() {
                    "mixin_declaration" => SymbolKind::Trait,
                    "enum_declaration" => SymbolKind::Enum,
                    _ => SymbolKind::Class,
                };
                let exported = dart_is_public(name);
                // An extension adds members to an existing type.
                if node.kind() != "extension_declaration" {
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        kind,
                        exported,
                        self.first_brace(node),
                    );
                }
                self.push_scope(name, ScopeKind::Type, Container::Plain, exported);
                q.body_of(node);
                q.pop_scope();
            }
            // A method is a signature plus a body; a top-level function is the
            // same signature without a class around it.
            "method_declaration"
            | "function_signature"
            | "getter_signature"
            | "setter_signature"
            | "constructor_signature"
            | "factory_constructor_signature" => {
                // A method is `method_declaration > method_signature >
                // function_signature`: only the outermost node declares it.
                if matches!(
                    node.parent().map(|p| p.kind()),
                    Some("method_signature") | Some("method_declaration")
                ) {
                    q.children(node);
                    return;
                }
                let signature = if node.kind() == "method_declaration" {
                    node.child_by_field_name("signature")
                        .and_then(|s| s.named_child(0))
                        .unwrap_or(node)
                } else {
                    node
                };
                let Some(name_node) = signature
                    .child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("name"))
                else {
                    q.children(node);
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("body")
                    .map(|b| b.start_byte())
                    .or_else(|| self.first_brace(node))
                    .or(Some(node.end_byte()));
                self.push_symbol(node, name_node, name, kind, dart_is_public(name), end);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.children(node));
            }
            // A top-level function's body is its signature's sibling rather
            // than its child, so the body attributes its own calls. A method's
            // body follows a `method_signature` and is reached through its
            // declaration instead.
            "function_body"
                if node
                    .prev_named_sibling()
                    .is_some_and(|p| p.kind() == "function_signature") =>
            {
                let name = node
                    .prev_named_sibling()
                    .and_then(|s| s.child_by_field_name("name"))
                    .map(|n| self.text(n))
                    .unwrap_or_default();
                if name.is_empty() {
                    q.children(node);
                    return;
                }
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.children(node));
            }
            "initialized_identifier" | "static_final_declaration" => {
                let name_node = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0));
                let Some(name_node) = name_node else { return };
                let name = self.text(name_node);
                let parent_text = node
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|p| self.text(p))
                    .unwrap_or_default();
                let kind = if parent_text.contains("const ") || parent_text.contains("final ") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    kind,
                    dart_is_public(name),
                    Some(node.end_byte()),
                );
            }
            "enum_constant" => {
                if let Some(name_node) = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))
                {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::Constant,
                        true,
                        Some(node.end_byte()),
                    );
                }
            }
            "call_expression" | "new_expression" => {
                let function = node
                    .child_by_field_name("function")
                    .or_else(|| node.named_child(0));
                if let Some(function) = function {
                    match function.kind() {
                        "identifier" => {
                            let name = self.text(function);
                            self.push_call(node, name, None);
                        }
                        "member_expression" | "selector" | "type" => {
                            let text = compact_expr(self.text(function));
                            match text.rsplit_once('.') {
                                Some((receiver, callee)) => {
                                    self.push_call(node, callee, Some(receiver))
                                }
                                None => self.push_call(node, &text, None),
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "comment" | "documentation_comment" | "string_literal" => {}
            _ => q.children(node),
        }
    }

    // ── Elixir ─────────────────────────────────────────────────────────────
    //
    // Everything in Elixir is a call, including `defmodule` and `def`, so the
    // visitor reads the target name to decide what a call declares.

    fn visit_elixir<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "call" => {
                let target = node.child_by_field_name("target");
                let form = target.map(|t| self.text(t)).unwrap_or_default();
                match form {
                    "defmodule" | "defprotocol" | "defimpl" => {
                        let Some(name_node) = self.elixir_first_argument(node) else {
                            q.children(node);
                            return;
                        };
                        let name = compact_expr(self.text(name_node));
                        let kind = if form == "defprotocol" {
                            SymbolKind::Interface
                        } else {
                            SymbolKind::Module
                        };
                        self.push_symbol(
                            node,
                            name_node,
                            &name,
                            kind,
                            true,
                            Some(name_node.end_byte()),
                        );
                        self.push_scope(&name, ScopeKind::Module, Container::Plain, true);
                        q.children(node);
                        q.pop_scope();
                    }
                    "def" | "defp" | "defmacro" | "defmacrop" | "defdelegate" | "defguard" => {
                        let Some(head) = self.elixir_first_argument(node) else {
                            q.children(node);
                            return;
                        };
                        // `def list(arg)` is a call; `def list` is a bare name.
                        let (name_node, name) = match head.child_by_field_name("target") {
                            Some(inner) => (inner, self.text(inner).to_string()),
                            None => (head, compact_expr(self.text(head))),
                        };
                        let kind = if form.starts_with("defmacro") {
                            SymbolKind::Macro
                        } else {
                            SymbolKind::Function
                        };
                        let exported = !form.ends_with('p');
                        self.push_symbol(
                            node,
                            name_node,
                            &name,
                            kind,
                            exported,
                            Some(head.end_byte()),
                        );
                        let caller = self.caller_name(&name);
                        // Visit everything but the head: `def list(arg)` is
                        // itself a call node, and it is not a call site.
                        self.enter_callable(caller, q, |q| {
                            let mut cursor = node.walk();
                            let body: Vec<Node> = node
                                .named_children(&mut cursor)
                                .filter(|c| c.kind() != "arguments")
                                .collect();
                            for child in body {
                                q.visit(child);
                            }
                        });
                    }
                    "alias" | "import" | "require" | "use" => {
                        let mut cursor = node.walk();
                        let aliases: Vec<String> = child_of_kind(node, "arguments")
                            .into_iter()
                            .flat_map(|args| {
                                args.named_children(&mut cursor)
                                    .filter(|a| matches!(a.kind(), "alias" | "identifier"))
                                    .map(|a| compact_expr(self.text(a)))
                                    .collect::<Vec<_>>()
                            })
                            .collect();
                        for module in aliases {
                            let local = module.rsplit('.').next().unwrap_or(&module).to_string();
                            self.push_import_bound(
                                node,
                                &module,
                                Vec::new(),
                                vec![(local, module.clone())],
                            );
                        }
                        q.children(node);
                    }
                    "defstruct" | "defexception" => {}
                    _ => {
                        match target.map(|t| t.kind()) {
                            // `Repo.all(x)`
                            Some("dot") => {
                                let dot = target.expect("matched above");
                                let receiver = dot
                                    .child_by_field_name("left")
                                    .map(|n| compact_expr(self.text(n)));
                                if let Some(callee) = dot.child_by_field_name("right") {
                                    self.push_call(
                                        node,
                                        self.text(callee),
                                        receiver.as_deref().filter(|r| !r.is_empty()),
                                    );
                                }
                            }
                            Some("identifier") => {
                                self.push_call(node, form, None);
                            }
                            _ => {}
                        }
                        q.children(node);
                    }
                }
            }
            // `@max 10` is a module attribute.
            "unary_operator" => {
                let text = self.text(node);
                if let Some(rest) = text.strip_prefix('@') {
                    let name = rest
                        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .next()
                        .unwrap_or_default();
                    // `@doc` and friends are documentation, not state.
                    if !name.is_empty()
                        && !matches!(
                            name,
                            "doc"
                                | "moduledoc"
                                | "typedoc"
                                | "spec"
                                | "type"
                                | "opaque"
                                | "behaviour"
                                | "impl"
                                | "derive"
                                | "enforce_keys"
                        )
                    {
                        self.push_symbol(
                            node,
                            node,
                            name,
                            SymbolKind::Constant,
                            false,
                            Some(node.end_byte()),
                        );
                        // `@max 10` parses as a call named `max`; only its
                        // value can hold real call sites.
                        if let Some(operand) = node.child_by_field_name("operand") {
                            if let Some(arguments) = child_of_kind(operand, "arguments") {
                                q.visit(arguments);
                            }
                            return;
                        }
                    }
                }
                q.children(node);
            }
            "comment" | "string" | "charlist" | "sigil" => {}
            _ => q.children(node),
        }
    }

    fn elixir_first_argument<'t>(&self, call: Node<'t>) -> Option<Node<'t>> {
        child_of_kind(call, "arguments")?.named_child(0)
    }

    // ── Lua ────────────────────────────────────────────────────────────────

    fn visit_terraform<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "block" => {
                let mut cursor = node.walk();
                let mut block_type = "";
                let mut labels: Vec<String> = Vec::new();
                let mut body_node = None;
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "identifier" if block_type.is_empty() => {
                            block_type = self.text(child);
                        }
                        "string_lit" => {
                            let raw = self.text(child).trim_matches('"').to_string();
                            labels.push(raw);
                        }
                        "body" => {
                            body_node = Some(child);
                        }
                        _ => {}
                    }
                }
                let (sym_kind, sym_name, caller_label) = match (block_type, labels.as_slice()) {
                    ("resource", [rtype, rname]) => (
                        Some(SymbolKind::Struct),
                        format!("{rtype}.{rname}"),
                        format!("{rtype}.{rname}"),
                    ),
                    ("data", [dtype, dname]) => (
                        Some(SymbolKind::Struct),
                        format!("data.{dtype}.{dname}"),
                        format!("data.{dtype}.{dname}"),
                    ),
                    ("module", [mname]) => (
                        Some(SymbolKind::Module),
                        format!("module.{mname}"),
                        format!("module.{mname}"),
                    ),
                    ("variable", [vname]) => (
                        Some(SymbolKind::Variable),
                        format!("var.{vname}"),
                        format!("var.{vname}"),
                    ),
                    ("output", [oname]) => (
                        Some(SymbolKind::Constant),
                        format!("output.{oname}"),
                        format!("output.{oname}"),
                    ),
                    ("locals", _) => (None, String::new(), "locals".to_string()),
                    _ => (None, String::new(), String::new()),
                };
                if let Some(kind) = sym_kind {
                    self.push_symbol(node, node, &sym_name, kind, true, None);
                }
                if let Some(body) = body_node {
                    if !caller_label.is_empty() {
                        self.enter_callable(caller_label, q, |q| q.children(body));
                    } else {
                        q.children(body);
                    }
                }
            }
            "attribute" if self.callers.last().is_some_and(|c| c.starts_with("module.")) => {
                let is_source = node
                    .named_child(0)
                    .is_some_and(|k| self.text(k).trim() == "source");
                if is_source {
                    if let Some(val_node) = node.named_child(1) {
                        let raw = self.text(val_node).trim().trim_matches('"');
                        if !raw.is_empty() {
                            self.push_import(node, raw, Vec::new());
                        }
                    }
                } else {
                    q.children(node);
                }
            }
            "expression" => {
                // Capture HCL traversals like `aws_s3_bucket.logs.arn`, `var.region`, `module.vpc.id`.
                let raw = self.text(node).trim();
                let mut cursor = node.walk();
                let (first_is_var, has_get_attr) = {
                    let mut children = node.named_children(&mut cursor);
                    let first = children
                        .next()
                        .is_some_and(|c| c.kind() == "variable_expr");
                    let attr = children.any(|c| c.kind() == "get_attr");
                    (first, attr)
                };
                if first_is_var && has_get_attr && !raw.contains('\n') && !raw.contains(' ') {
                    if let Some((qual, leaf)) = raw.rsplit_once('.') {
                        if !qual.is_empty() && !leaf.is_empty() {
                            self.push_call(node, leaf, Some(qual));
                        }
                    }
                    return;
                }
                q.children(node);
            }
            _ => q.children(node),
        }
    }

    fn visit_lua<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "function_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let local = self.lua_is_local(node);
                let (table, name, name_node) = match name_node.kind() {
                    "dot_index_expression" => (
                        self.field_text(name_node, "table").map(compact_expr),
                        self.field_text(name_node, "field").unwrap_or_default(),
                        name_node.child_by_field_name("field").unwrap_or(name_node),
                    ),
                    "method_index_expression" => (
                        self.field_text(name_node, "table").map(compact_expr),
                        self.field_text(name_node, "method").unwrap_or_default(),
                        name_node.child_by_field_name("method").unwrap_or(name_node),
                    ),
                    _ => (None, self.text(name_node), name_node),
                };
                if name.is_empty() {
                    return;
                }
                let pushed = table.is_some();
                if let Some(table) = &table {
                    self.push_scope(table, ScopeKind::Type, Container::Plain, true);
                }
                let kind = if pushed {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                let end = node
                    .child_by_field_name("parameters")
                    .map(|p| p.end_byte())
                    .or(Some(name_node.end_byte()));
                self.push_symbol(node, name_node, name, kind, !local, end);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.body_of(node));
                if pushed {
                    q.pop_scope();
                }
            }
            "assignment_statement" => {
                let local = self.lua_is_local(node);
                if self.at_top_level() {
                    let mut names = Vec::new();
                    collect_kinds(node, &["variable_list"], 1, &mut names);
                    for list in names {
                        let mut cursor = list.walk();
                        let targets: Vec<Node> = list
                            .named_children(&mut cursor)
                            .filter(|c| c.kind() == "identifier")
                            .collect();
                        for target in targets {
                            let name = self.text(target);
                            let kind = if is_upper_snake(name) {
                                SymbolKind::Constant
                            } else {
                                SymbolKind::Variable
                            };
                            self.push_symbol(
                                node,
                                target,
                                name,
                                kind,
                                !local,
                                Some(target.end_byte()),
                            );
                        }
                    }
                }
                q.children(node);
            }
            "function_call" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    q.children(node);
                    return;
                };
                match name_node.kind() {
                    "identifier" => {
                        let name = self.text(name_node);
                        if matches!(name, "require" | "dofile" | "loadfile") {
                            if let Some(module) = self.lua_first_string(node) {
                                self.push_import(node, &module, Vec::new());
                            }
                        }
                        self.push_call(node, name, None);
                    }
                    "dot_index_expression" | "method_index_expression" => {
                        let receiver = self.field_text(name_node, "table").map(compact_expr);
                        let callee = self
                            .field_text(name_node, "field")
                            .or_else(|| self.field_text(name_node, "method"));
                        if let Some(callee) = callee {
                            self.push_call(
                                node,
                                callee,
                                receiver.as_deref().filter(|r| !r.is_empty()),
                            );
                        }
                    }
                    _ => {}
                }
                q.children(node);
            }
            "comment" | "string" => {}
            _ => q.children(node),
        }
    }

    /// Is this declaration preceded by `local`? The keyword is not part of the
    /// declaration node, and its parent is the whole chunk.
    fn lua_is_local(&self, node: Node) -> bool {
        if self.text(node).starts_with("local") {
            return true;
        }
        let before = std::str::from_utf8(&self.src[..node.start_byte()]).unwrap_or("");
        before.trim_end().ends_with("local")
    }

    fn lua_first_string(&self, call: Node) -> Option<String> {
        let args = call.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        let first = args
            .named_children(&mut cursor)
            .find(|a| a.kind() == "string")?;
        Some(string_literal_value(self.text(first)))
    }

    // ── C# ─────────────────────────────────────────────────────────────────

    fn visit_cs<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "using_directive" => {
                let alias_node = node.child_by_field_name("name");
                let alias = alias_node.map(|n| self.text(n));
                // `using X;`, `using X.Y.Z;`, `using A = X.Y;` — the target is
                // the last name that is not the alias.
                let mut cursor = node.walk();
                let mut target = None;
                for child in node.named_children(&mut cursor) {
                    if !matches!(child.kind(), "identifier" | "qualified_name") {
                        continue;
                    }
                    if Some(child.id()) == alias_node.map(|n| n.id()) {
                        continue;
                    }
                    target = Some(self.text(child).to_string());
                }
                let Some(path) = target else { return };
                let local = alias
                    .map(str::to_string)
                    .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(&path).to_string());
                self.push_import_bound(node, &path, Vec::new(), vec![(local, path.clone())]);
            }
            "namespace_declaration" | "file_scoped_namespace_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = compact_expr(self.text(name_node));
                self.push_symbol(
                    node,
                    name_node,
                    &name,
                    SymbolKind::Module,
                    true,
                    self.first_brace(node).or(Some(name_node.end_byte())),
                );
                self.push_scope(&name, ScopeKind::Module, Container::Plain, true);
                // A file-scoped `namespace App;` has no body: its scope
                // deliberately outlives this node and covers the rest of the
                // file, so there is nothing to pop.
                if let Some(body) = node.child_by_field_name("body") {
                    q.visit(body);
                    q.pop_scope();
                }
            }
            "class_declaration"
            | "interface_declaration"
            | "record_declaration"
            | "record_struct_declaration"
            | "struct_declaration"
            | "enum_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let (kind, container) = match node.kind() {
                    "interface_declaration" => (SymbolKind::Interface, Container::Interface),
                    "enum_declaration" => (SymbolKind::Enum, Container::Plain),
                    "struct_declaration" | "record_struct_declaration" => {
                        (SymbolKind::Struct, Container::Plain)
                    }
                    _ => (SymbolKind::Class, Container::Plain),
                };
                let exported = self.cs_is_public(node);
                let end = node
                    .child_by_field_name("body")
                    .map(|b| b.start_byte())
                    .or(Some(node.end_byte()));
                self.push_symbol(node, name_node, name, kind, exported, end);
                let prefix = self.cs_route_prefix(node);
                self.push_scope(name, ScopeKind::Type, container, exported);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.route_prefix = prefix;
                }
                match node.child_by_field_name("body") {
                    Some(body) => q.visit(body),
                    None => q.children(node),
                }
                q.pop_scope();
            }
            "method_declaration"
            | "constructor_declaration"
            | "destructor_declaration"
            | "operator_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let kind = if self.in_type_scope() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                self.push_symbol(node, name_node, name, kind, self.cs_is_public(node), None);
                self.cs_routes(node, name);
                let caller = self.caller_name(name);
                self.enter_callable(caller, q, |q| q.body_of(node));
            }
            "property_declaration" | "event_declaration" | "indexer_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let end = node
                    .child_by_field_name("accessors")
                    .map(|a| a.start_byte())
                    .or(Some(node.end_byte()));
                self.push_symbol(
                    node,
                    name_node,
                    name,
                    SymbolKind::Variable,
                    self.cs_is_public(node),
                    end,
                );
                q.children(node);
            }
            "field_declaration" | "event_field_declaration" => {
                let kind = if self.cs_has_modifier(node, "const") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let exported = self.cs_is_public(node);
                let mut declarators = Vec::new();
                collect_kinds(node, &["variable_declarator"], 2, &mut declarators);
                for declarator in declarators {
                    if let Some(name_node) = declarator.child_by_field_name("name") {
                        let name = self.text(name_node);
                        self.push_symbol(
                            node,
                            name_node,
                            name,
                            kind,
                            exported,
                            Some(declarator.end_byte()),
                        );
                    }
                }
                q.children(node);
            }
            "enum_member_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::Constant,
                        true,
                        Some(node.end_byte()),
                    );
                }
            }
            "delegate_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = self.text(name_node);
                    self.push_symbol(
                        node,
                        name_node,
                        name,
                        SymbolKind::TypeAlias,
                        self.cs_is_public(node),
                        Some(node.end_byte()),
                    );
                }
            }
            "invocation_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    match func.kind() {
                        "identifier" | "generic_name" => {
                            let name = self.cs_simple_name(func);
                            self.push_call(node, &name, None);
                        }
                        "member_access_expression" => {
                            if let Some(name_node) = func.child_by_field_name("name") {
                                let name = self.cs_simple_name(name_node);
                                let receiver = self
                                    .field_text(func, "expression")
                                    .map(compact_expr)
                                    .unwrap_or_default();
                                self.push_call(
                                    node,
                                    &name,
                                    (!receiver.is_empty()).then_some(receiver.as_str()),
                                );
                                self.cs_minimal_api_route(node, &name);
                            }
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            "object_creation_expression" => {
                if let Some(ty) = self.field_text(node, "type") {
                    let ty = ty.split('<').next().unwrap_or(ty);
                    let ty = ty.rsplit('.').next().unwrap_or(ty).trim();
                    self.push_call(node, ty, Some("new"));
                }
                q.children(node);
            }
            "comment"
            | "string_literal"
            | "verbatim_string_literal"
            | "raw_string_literal"
            | "character_literal" => {}
            _ => q.children(node),
        }
    }

    /// `List<T>` → `List`, `Foo` → `Foo`.
    fn cs_simple_name(&self, node: Node) -> String {
        let text = self.text(node);
        text.split('<').next().unwrap_or(text).trim().to_string()
    }

    fn cs_has_modifier(&self, node: Node, wanted: &str) -> bool {
        let mut cursor = node.walk();
        let found = node
            .named_children(&mut cursor)
            .any(|c| c.kind() == "modifier" && self.text(c) == wanted);
        found
    }

    /// C# defaults to `internal` at namespace level and `private` inside a
    /// type, so only an explicit `public` counts as visible.
    fn cs_is_public(&self, node: Node) -> bool {
        self.cs_has_modifier(node, "public")
            || (self.container() == Container::Interface && !self.cs_has_modifier(node, "private"))
    }

    /// `[Attr(...)]` attributes on a declaration, by short name.
    fn cs_attributes<'t>(&self, node: Node<'t>) -> Vec<(String, Node<'t>)> {
        let mut cursor = node.walk();
        let lists: Vec<Node> = node
            .named_children(&mut cursor)
            .filter(|c| c.kind() == "attribute_list")
            .collect();
        let mut out = Vec::new();
        for list in lists {
            let mut inner = list.walk();
            for attribute in list.named_children(&mut inner) {
                if attribute.kind() != "attribute" {
                    continue;
                }
                if let Some(name) = self.field_text(attribute, "name") {
                    let short = name.rsplit('.').next().unwrap_or(name);
                    out.push((short.to_string(), attribute));
                }
            }
        }
        out
    }

    /// The first positional string argument of an attribute — the route
    /// template. A named argument (`Name = "x"`) is not one.
    fn cs_attribute_string(&self, attribute: Node) -> Option<String> {
        // The argument list is not a named field in this grammar.
        let mut outer = attribute.walk();
        let args = attribute
            .named_children(&mut outer)
            .find(|c| c.kind() == "attribute_argument_list")?;
        let mut cursor = args.walk();
        for arg in args.named_children(&mut cursor) {
            let text = self.text(arg).trim();
            if text.contains('=') {
                continue;
            }
            let text = text.trim_start_matches('@').trim_start_matches('$');
            if text.starts_with('"') {
                return Some(string_literal_value(text));
            }
        }
        None
    }

    fn cs_route_prefix(&self, node: Node) -> Option<String> {
        self.cs_attributes(node)
            .into_iter()
            .find(|(name, _)| name == "Route" || name == "RoutePrefix")
            .and_then(|(_, attribute)| self.cs_attribute_string(attribute))
            // `[Route("api/[controller]")]` is filled in from the class name.
            .map(|path| path.replace("[controller]", ""))
    }

    /// ASP.NET attribute routing: `[HttpGet("{id}")]` under a class `[Route]`.
    fn cs_routes(&mut self, method: Node, name: &str) {
        let prefix = self
            .scopes
            .last()
            .and_then(|s| s.route_prefix.clone())
            .unwrap_or_default();
        let attributes = self.cs_attributes(method);
        for (attribute_name, attribute) in &attributes {
            let verb = match attribute_name.as_str() {
                "HttpGet" => "GET",
                "HttpPost" => "POST",
                "HttpPut" => "PUT",
                "HttpPatch" => "PATCH",
                "HttpDelete" => "DELETE",
                "HttpHead" => "HEAD",
                "HttpOptions" => "OPTIONS",
                "Route" => "ANY",
                _ => continue,
            };
            let path = self.cs_attribute_string(*attribute).unwrap_or_default();
            self.facts.routes.push(Route {
                method: verb.to_string(),
                path: join_route(&prefix, &path),
                handler: self.qualify(name),
                file: Arc::clone(&self.path),
                line: method.start_position().row + 1,
            });
        }
    }

    /// Minimal APIs: `app.MapGet("/users", handler)`.
    fn cs_minimal_api_route(&mut self, call: Node, name: &str) {
        let verb = match name {
            "MapGet" => "GET",
            "MapPost" => "POST",
            "MapPut" => "PUT",
            "MapPatch" => "PATCH",
            "MapDelete" => "DELETE",
            _ => return,
        };
        let Some(args) = call.child_by_field_name("arguments") else {
            return;
        };
        let mut cursor = args.walk();
        let Some(first) = args.named_children(&mut cursor).next() else {
            return;
        };
        let text = self.text(first).trim().trim_start_matches('@');
        if !text.starts_with('"') {
            return;
        }
        let handler = self
            .callers
            .last()
            .cloned()
            .unwrap_or_else(|| MODULE_SCOPE.to_string());
        self.facts.routes.push(Route {
            method: verb.to_string(),
            path: string_literal_value(text),
            handler,
            file: Arc::clone(&self.path),
            line: call.start_position().row + 1,
        });
    }

    // ── C / C++ ────────────────────────────────────────────────────────────
    //
    // One visitor for both: every C construct is also a C++ construct, and
    // `.h` files are parsed with the C++ grammar because it accepts C.

    fn visit_c<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "preproc_include" => {
                if let Some(path) = node.child_by_field_name("path") {
                    // `<stdio.h>` and `"util.h"` both reduce to the path; a
                    // system header simply resolves to nothing.
                    let raw = self.text(path);
                    let module = raw.trim_start_matches('<').trim_end_matches('>');
                    let module = string_literal_value(module);
                    self.push_import(node, &module, Vec::new());
                }
            }
            "preproc_def" | "preproc_function_def" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let kind = if node.kind() == "preproc_function_def" {
                    SymbolKind::Macro
                } else {
                    SymbolKind::Constant
                };
                let name = self.text(name_node);
                let end = node.child_by_field_name("value").map(|v| v.start_byte());
                self.push_symbol(node, name_node, name, kind, true, end);
            }
            // `using namespace a::b;` and `using a::b::C;` are dependency
            // edges, so rules about forbidden imports can see them.
            "using_declaration" => {
                let text = compact_expr(self.text(node));
                let path = text
                    .trim_start_matches("using")
                    .trim()
                    .trim_start_matches("namespace")
                    .trim()
                    .trim_end_matches(';')
                    .trim();
                if !path.is_empty() {
                    self.push_import(node, path, Vec::new());
                }
            }
            "namespace_definition" => {
                let name = self
                    .field_text(node, "name")
                    .map(compact_expr)
                    .unwrap_or_default();
                if let Some(name_node) = node.child_by_field_name("name") {
                    self.push_symbol(
                        node,
                        name_node,
                        &name,
                        SymbolKind::Module,
                        true,
                        self.first_brace(node),
                    );
                }
                // An anonymous namespace is internal linkage, not a scope worth
                // qualifying members with.
                if name.is_empty() {
                    q.children(node);
                    return;
                }
                self.push_scope(&name, ScopeKind::Module, Container::Plain, true);
                q.body_of(node);
                q.pop_scope();
            }
            "type_definition" => self.c_typedef(node, q),
            "struct_specifier" | "class_specifier" | "union_specifier" => self.c_type(node, q),
            "enum_specifier" => self.c_enum(node),
            // The name lives on the wrapped declaration.
            "template_declaration" => q.children(node),
            "function_definition" => self.c_function(node, q),
            // Inside a class body this is a member: a method declaration, or a
            // field. Elsewhere it is a prototype or a global.
            "field_declaration" | "declaration" => self.c_declaration(node, q),
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    match func.kind() {
                        "identifier" | "field_identifier" => {
                            let name = self.text(func);
                            self.push_call(node, name, None);
                        }
                        "field_expression" => {
                            if let Some(field) = self.field_text(func, "field") {
                                let receiver = self.field_text(func, "argument");
                                self.push_call(node, field, receiver);
                            }
                        }
                        "qualified_identifier" => {
                            let (scope, name) = self.c_qualified(func);
                            self.push_call(node, &name, scope.as_deref());
                        }
                        _ => {}
                    }
                }
                q.children(node);
            }
            // `Type name(args);` is a constructor call, not a declaration.
            "new_expression" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    let name = compact_expr(self.text(ty));
                    let (scope, simple) = match name.rsplit_once("::") {
                        Some((scope, simple)) => (Some(scope.to_string()), simple.to_string()),
                        None => (None, name),
                    };
                    self.push_call(node, &simple, scope.as_deref());
                }
                q.children(node);
            }
            "comment" | "string_literal" | "raw_string_literal" | "char_literal"
            | "system_lib_string" | "preproc_arg" => {}
            _ => q.children(node),
        }
    }

    /// `typedef struct {...} Name;` / `typedef int Alias;`
    fn c_typedef<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        let Some(declarator) = node.child_by_field_name("declarator") else {
            return;
        };
        let Some((name_node, _)) = self.c_declarator_name(declarator) else {
            return;
        };
        let name = self.text(name_node);
        let ty = node.child_by_field_name("type");
        let kind = match ty.map(|t| t.kind()) {
            Some("struct_specifier") | Some("union_specifier") => SymbolKind::Struct,
            Some("class_specifier") => SymbolKind::Class,
            Some("enum_specifier") => SymbolKind::Enum,
            _ => SymbolKind::TypeAlias,
        };
        let end = self.first_brace(node).or(Some(node.end_byte()));
        self.push_symbol(node, name_node, name, kind, !self.c_is_static(node), end);
        // A tagged body (`typedef struct Point {...} Point`) still declares its
        // own members; visit it without re-declaring the alias.
        if let Some(ty) = ty {
            if matches!(
                ty.kind(),
                "struct_specifier" | "union_specifier" | "class_specifier"
            ) {
                self.c_type_body(ty, name, q);
            } else if ty.kind() == "enum_specifier" {
                self.c_enum_members(ty, None);
            }
        }
    }

    /// A struct/class/union declaration, with its members.
    fn c_type<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        let Some(name_node) = node.child_by_field_name("name") else {
            // An anonymous aggregate inside a typedef or variable declaration.
            q.children(node);
            return;
        };
        let name = self.text(name_node);
        let kind = match node.kind() {
            "class_specifier" => SymbolKind::Class,
            _ => SymbolKind::Struct,
        };
        self.push_symbol(
            node,
            name_node,
            name,
            kind,
            !self.c_is_static(node),
            self.first_brace(node),
        );
        self.c_type_body(node, name, q);
    }

    /// Visit a type's members with the type pushed as their container.
    fn c_type_body<'t>(&mut self, node: Node<'t>, name: &str, q: &mut Queue<'_, 't>) {
        if node.child_by_field_name("body").is_none() {
            return;
        }
        self.push_scope(name, ScopeKind::Type, Container::Plain, true);
        q.body_of(node);
        q.pop_scope();
    }

    fn c_enum(&mut self, node: Node) {
        let Some(name_node) = node.child_by_field_name("name") else {
            self.c_enum_members(node, None);
            return;
        };
        let name = self.text(name_node);
        self.push_symbol(
            node,
            name_node,
            name,
            SymbolKind::Enum,
            !self.c_is_static(node),
            self.first_brace(node),
        );
        // `enum class` scopes its enumerators; a plain `enum` leaks them into
        // the surrounding scope.
        let scoped = has_child(node, "class") || has_child(node, "struct");
        self.c_enum_members(node, scoped.then_some(name));
    }

    fn c_enum_members(&mut self, node: Node, scope: Option<&str>) {
        let Some(body) = node.child_by_field_name("body") else {
            return;
        };
        if let Some(scope) = scope {
            self.push_scope(scope, ScopeKind::Type, Container::Plain, true);
        }
        let mut members = Vec::new();
        collect_kinds(body, &["enumerator"], 1, &mut members);
        for member in members {
            if let Some(name_node) = member.child_by_field_name("name") {
                let name = self.text(name_node);
                self.push_symbol(
                    member,
                    name_node,
                    name,
                    SymbolKind::Constant,
                    true,
                    Some(member.end_byte()),
                );
            }
        }
        if scope.is_some() {
            self.scopes.pop();
        }
    }

    /// A function or method definition, including an out-of-line `T::m` body.
    fn c_function<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        let Some(declarator) = node.child_by_field_name("declarator") else {
            return;
        };
        let Some((name_node, _)) = self.c_declarator_name(declarator) else {
            q.children(node);
            return;
        };
        let (scope, name) = if name_node.kind() == "qualified_identifier" {
            let (scope, name) = self.c_qualified(name_node);
            (scope, name)
        } else {
            (None, self.text(name_node).to_string())
        };
        // The name node for a qualified definition is the whole path; point the
        // symbol at its last segment.
        let name_node = self.c_last_name_node(name_node);
        let pushed_scope = scope.is_some();
        if let Some(scope) = &scope {
            self.push_scope(scope, ScopeKind::Type, Container::Plain, true);
        }
        let kind = if pushed_scope || self.in_type_scope() {
            SymbolKind::Method
        } else {
            SymbolKind::Function
        };
        let exported = self.c_visibility(node);
        self.push_symbol(node, name_node, &name, kind, exported, None);
        let caller = self.caller_name(&name);
        self.enter_callable(caller, q, |q| q.body_of(node));
        if pushed_scope {
            q.pop_scope();
        }
    }

    /// A member declaration inside a type, or a prototype/global outside one.
    fn c_declaration<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        let in_type = self.in_type_scope();
        let mut declarators = Vec::new();
        collect_kinds(
            node,
            &[
                "function_declarator",
                "init_declarator",
                "pointer_declarator",
                "array_declarator",
                "reference_declarator",
                "identifier",
                "field_identifier",
            ],
            1,
            &mut declarators,
        );
        let is_const = self.text(node).starts_with("const") || self.text(node).contains(" const ");
        for declarator in declarators {
            let Some((name_node, is_function)) = self.c_declarator_name(declarator) else {
                continue;
            };
            let name = self.text(self.c_last_name_node(name_node)).to_string();
            if name.is_empty() {
                continue;
            }
            let kind = match (is_function, in_type, is_const) {
                (true, true, _) => SymbolKind::Method,
                (true, false, _) => SymbolKind::Function,
                (false, _, true) => SymbolKind::Constant,
                (false, _, false) => SymbolKind::Variable,
            };
            // A prototype in a header is the interface others compile against;
            // in a .c file it is a forward declaration the definition repeats.
            if is_function && !in_type && !self.c_is_header() {
                continue;
            }
            // Locals are not part of a file's structure.
            if !is_function && !in_type && !self.at_top_level() {
                continue;
            }
            self.push_symbol(
                node,
                name_node,
                &name,
                kind,
                self.c_visibility(node),
                Some(node.end_byte()),
            );
        }
        q.children(node);
    }

    /// Peel pointer/array/reference/init/parenthesised declarators down to the
    /// declared name, reporting whether a function declarator was on the way.
    fn c_declarator_name<'t>(&self, node: Node<'t>) -> Option<(Node<'t>, bool)> {
        let mut node = node;
        let mut is_function = false;
        for _ in 0..16 {
            match node.kind() {
                "identifier"
                | "field_identifier"
                | "type_identifier"
                | "qualified_identifier"
                | "destructor_name"
                | "operator_name" => return Some((node, is_function)),
                "function_declarator" => {
                    is_function = true;
                    node = node.child_by_field_name("declarator")?;
                }
                "pointer_declarator"
                | "array_declarator"
                | "reference_declarator"
                | "init_declarator"
                | "parenthesized_declarator"
                | "attributed_declarator" => {
                    node = node
                        .child_by_field_name("declarator")
                        .or_else(|| node.named_child(0))?;
                }
                _ => return None,
            }
        }
        None
    }

    /// `a::b::C` → (Some("a::b"), "C").
    fn c_qualified(&self, node: Node) -> (Option<String>, String) {
        let text = compact_expr(self.text(node));
        match text.rsplit_once("::") {
            Some((scope, name)) if !scope.is_empty() && !name.is_empty() => {
                (Some(scope.to_string()), name.to_string())
            }
            _ => (None, text),
        }
    }

    /// The innermost name node of a (possibly qualified) declarator.
    fn c_last_name_node<'t>(&self, node: Node<'t>) -> Node<'t> {
        let mut node = node;
        while node.kind() == "qualified_identifier" {
            match node.child_by_field_name("name") {
                Some(name) => node = name,
                None => break,
            }
        }
        node
    }

    fn c_is_static(&self, node: Node) -> bool {
        let mut cursor = node.walk();
        let found = node
            .children(&mut cursor)
            .any(|c| c.kind() == "storage_class_specifier" && self.text(c) == "static");
        found
    }

    fn c_is_header(&self) -> bool {
        matches!(
            self.path.rsplit_once('.').map(|(_, ext)| ext),
            Some("h" | "hpp" | "hh" | "hxx" | "H")
        )
    }

    /// `static` means internal linkage; inside a type, the access specifier in
    /// effect decides, defaulting to public for a struct and private for a
    /// class.
    fn c_visibility(&self, node: Node) -> bool {
        if self.c_is_static(node) {
            return false;
        }
        if !self.in_type_scope() {
            return true;
        }
        let default_public = matches!(
            node.parent().and_then(|p| p.parent()).map(|p| p.kind()),
            Some("struct_specifier" | "union_specifier")
        );
        let mut sibling = node.prev_named_sibling();
        while let Some(current) = sibling {
            if current.kind() == "access_specifier" {
                return self.text(current).starts_with("public");
            }
            sibling = current.prev_named_sibling();
        }
        default_public
    }

    // ── Java ───────────────────────────────────────────────────────────────

    fn visit_java<'t>(&mut self, node: Node<'t>, q: &mut Queue<'_, 't>) {
        match node.kind() {
            "import_declaration" => {
                let mut cursor = node.walk();
                let mut path = String::new();
                let mut wildcard = false;
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "scoped_identifier" | "identifier" => path = self.text(child).to_string(),
                        "asterisk" => wildcard = true,
                        _ => {}
                    }
                }
                let bindings = if wildcard {
                    path.push_str(".*");
                    Vec::new()
                } else {
                    let local = path.rsplit('.').next().unwrap_or(&path).to_string();
                    vec![(local, path.clone())]
                };
                self.push_import_bound(node, &path, Vec::new(), bindings);
            }
            "class_declaration"
            | "record_declaration"
            | "enum_declaration"
            | "interface_declaration"
            | "annotation_type_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                let (kind, container) = match node.kind() {
                    "interface_declaration" | "annotation_type_declaration" => {
                        (SymbolKind::Interface, Container::Interface)
                    }
                    "enum_declaration" => (SymbolKind::Enum, Container::Plain),
                    _ => (SymbolKind::Class, Container::Plain),
                };
                let exported = self.java_is_public(node);
                if self.at_top_level() {
                    let end = node.child_by_field_name("body").map(|b| b.start_byte());
                    self.push_symbol(node, name_node, name, kind, exported, end);
                }
                let prefix = java_modifiers(node).and_then(|m| self.java_class_route_prefix(m));
                if let Some(body) = node.child_by_field_name("body") {
                    self.push_scope(name, ScopeKind::Type, container, exported);
                    self.scopes.last_mut().unwrap().route_prefix = prefix;
                    q.children(body);
                    q.pop_scope();
                }
            }
            "method_declaration"
            | "constructor_declaration"
            | "compact_constructor_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    return;
                };
                let name = self.text(name_node);
                if self.at_top_level() {
                    let exported = self.java_is_public(node);
                    self.push_symbol(node, name_node, name, SymbolKind::Method, exported, None);
                    self.java_routes(node, name);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    let caller = self.caller_name(name);
                    self.enter_callable(caller, q, |q| q.visit(body));
                }
            }
            "method_invocation" => {
                if let Some(name) = self.field_text(node, "name") {
                    let object = self.field_text(node, "object");
                    self.push_call(node, name, object);
                }
                q.children(node);
            }
            "object_creation_expression" => {
                if let Some(ty) = self.field_text(node, "type") {
                    let ty = ty.split('<').next().unwrap_or(ty);
                    let ty = ty.rsplit('.').next().unwrap_or(ty);
                    self.push_call(node, ty, Some("new"));
                }
                q.children(node);
            }
            "line_comment" | "block_comment" | "string_literal" | "modifiers" => {}
            _ => q.children(node),
        }
    }

    fn java_is_public(&self, node: Node) -> bool {
        self.container() == Container::Interface
            || java_modifiers(node)
                .map(|m| self.text(m).split_whitespace().any(|w| w == "public"))
                .unwrap_or(false)
    }

    fn java_annotations<'t>(&self, modifiers: Node<'t>) -> Vec<(String, Node<'t>)> {
        let mut cursor = modifiers.walk();
        let annotations = modifiers
            .named_children(&mut cursor)
            .filter(|c| matches!(c.kind(), "annotation" | "marker_annotation"))
            .filter_map(|ann| {
                let name = self.field_text(ann, "name")?;
                let short = name.rsplit('.').next().unwrap_or(name).to_string();
                Some((short, ann))
            })
            .collect();
        annotations
    }

    /// The string value of an annotation's `value`/`path` (or sole) argument.
    fn java_annotation_path(&self, ann: Node) -> Option<String> {
        let args = ann.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        for arg in args.named_children(&mut cursor) {
            match arg.kind() {
                "string_literal" => return Some(string_literal_value(self.text(arg))),
                "element_value_array_initializer" => {
                    let first = arg.named_child(0)?;
                    return Some(string_literal_value(self.text(first)));
                }
                "element_value_pair" => {
                    let key = self.field_text(arg, "key").unwrap_or("");
                    if matches!(key, "value" | "path") {
                        let value = arg.child_by_field_name("value")?;
                        let value = if value.kind() == "element_value_array_initializer" {
                            value.named_child(0)?
                        } else {
                            value
                        };
                        return Some(string_literal_value(self.text(value)));
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn java_request_method(&self, ann: Node) -> Option<String> {
        let args = ann.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        for arg in args.named_children(&mut cursor) {
            if arg.kind() == "element_value_pair" && self.field_text(arg, "key") == Some("method") {
                let value = self.text(arg.child_by_field_name("value")?);
                let first = value
                    .trim_matches(|c| c == '{' || c == '}')
                    .split(',')
                    .next()?
                    .trim();
                return Some(first.rsplit('.').next().unwrap_or(first).to_uppercase());
            }
        }
        None
    }

    fn java_class_route_prefix(&self, modifiers: Node) -> Option<String> {
        self.java_annotations(modifiers)
            .into_iter()
            .find(|(name, _)| name == "RequestMapping" || name == "Path")
            .and_then(|(_, ann)| self.java_annotation_path(ann))
    }

    fn java_routes(&mut self, method: Node, name: &str) {
        let Some(modifiers) = java_modifiers(method) else {
            return;
        };
        let annotations = self.java_annotations(modifiers);
        let prefix = self
            .scopes
            .last()
            .and_then(|s| s.route_prefix.clone())
            .unwrap_or_default();
        let jaxrs_path = annotations
            .iter()
            .find(|(n, _)| n == "Path")
            .and_then(|(_, a)| self.java_annotation_path(*a));
        for (ann_name, ann) in &annotations {
            let (verb, path) = match ann_name.as_str() {
                "GetMapping" | "PostMapping" | "PutMapping" | "PatchMapping" | "DeleteMapping" => (
                    ann_name.trim_end_matches("Mapping").to_uppercase(),
                    self.java_annotation_path(*ann).unwrap_or_default(),
                ),
                "RequestMapping" => (
                    self.java_request_method(*ann)
                        .unwrap_or_else(|| "ANY".into()),
                    self.java_annotation_path(*ann).unwrap_or_default(),
                ),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => {
                    (ann_name.clone(), jaxrs_path.clone().unwrap_or_default())
                }
                _ => continue,
            };
            self.facts.routes.push(Route {
                method: verb,
                path: join_route(&prefix, &path),
                handler: self.qualify(name),
                file: Arc::clone(&self.path),
                line: method.start_position().row + 1,
            });
        }
    }
}

fn java_modifiers(node: Node) -> Option<Node> {
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .find(|c| c.kind() == "modifiers");
    found
}

// ── Extraction helpers ─────────────────────────────────────────────────────────

/// The first child of `node` with this kind. Several grammars expose a
/// construct's parts as plain children rather than named fields.
fn child_of_kind<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    let found = node.named_children(&mut cursor).find(|c| c.kind() == kind);
    found
}

fn has_child(node: Node, kind: &str) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|c| c.kind() == kind);
    found
}

fn collect_kinds<'t>(node: Node<'t>, kinds: &[&str], depth: usize, out: &mut Vec<Node<'t>>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            out.push(child);
        } else if depth > 0 {
            collect_kinds(child, kinds, depth - 1, out);
        }
    }
}

fn is_es_function(kind: &str) -> bool {
    matches!(
        kind,
        "arrow_function" | "function_expression" | "function" | "generator_function"
    )
}

fn python_exported(name: &str) -> bool {
    !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__"))
}

fn go_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

fn is_upper_snake(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Strip quotes/backticks (and Python string prefixes) from a literal.
pub fn string_literal_value(raw: &str) -> String {
    let raw = raw.trim();
    // Python prefixes (`r"`, `b'`, `rb"`, `f"`…) only count when a quote follows.
    let prefix = raw
        .find(['"', '\''])
        .filter(|&i| i <= 2 && raw[..i].chars().all(|c| "rRbBuUfF".contains(c)))
        .unwrap_or(0);
    let raw = &raw[prefix..];
    for q in ["\"\"\"", "'''", "\"", "'", "`"] {
        if raw.len() >= 2 * q.len() && raw.starts_with(q) && raw.ends_with(q) {
            return raw[q.len()..raw.len() - q.len()].to_string();
        }
    }
    raw.to_string()
}

/// Collapse whitespace in an expression and cap its length.
/// Drop turbofish generic arguments: `Vec::<u8>` → `Vec`.
fn strip_turbofish(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len());
    let mut rest = expr;
    while let Some(i) = rest.find("::<") {
        out.push_str(&rest[..i]);
        let mut depth = 0usize;
        let mut end = rest.len();
        for (j, ch) in rest[i + 2..].char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i + 2 + j + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn compact_expr(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len().min(96));
    for ch in expr.chars() {
        if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    if out.chars().count() > 80 {
        let tail: String = out
            .chars()
            .rev()
            .take(79)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        out = format!("…{tail}");
    }
    out
}

fn join_route(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    let joined = match (prefix.is_empty(), path.is_empty()) {
        (true, true) => "/".to_string(),
        (true, false) => format!("/{path}"),
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}/{path}"),
    };
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

/// Byte offset → 1-based line, in O(log n).
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    fn line(&self, offset: usize) -> usize {
        self.starts.partition_point(|&s| s <= offset)
    }
}

/// The text inside the parentheses that open just before `start`, i.e. from
/// `start` up to (excluding) the matching `)`. Bounded to keep regex routes
/// cheap on huge files.
fn balanced_segment(text: &str, start: usize) -> &str {
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut i = start;
    let limit = (start + 4_000).min(bytes.len());
    let mut quote: Option<u8> = None;
    while i < limit {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 1;
                } else if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' | b'`' => quote = Some(b),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    let end = i.min(bytes.len());
    text.get(start..end).unwrap_or("")
}

/// Last top-level identifier argument in an argument list segment — the
/// handler in `app.get("/x", auth, handler)`.
fn last_identifier_arg(segment: &str) -> String {
    static IDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_$][\w$.:]*$").unwrap());
    let mut depth = 0i32;
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in segment.chars() {
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => {
                quote = Some(ch);
                current.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                current.push(ch);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
        .iter()
        .rev()
        .map(|p| p.trim())
        .find(|p| IDENT.is_match(p))
        .unwrap_or("")
        .to_string()
}

// ── Routes (framework conventions) ─────────────────────────────────────────────

/// Line numbers computed only when a route is actually found.
struct LazyLines<'t> {
    text: &'t str,
    index: std::cell::OnceCell<LineIndex>,
}

impl LazyLines<'_> {
    fn line(&self, offset: usize) -> usize {
        self.index
            .get_or_init(|| LineIndex::new(self.text))
            .line(offset)
    }
}

fn extract_routes(lang: Lang, rel: &Arc<str>, text: &str, routes: &mut Vec<Route>) {
    let lines = LazyLines {
        text,
        index: std::cell::OnceCell::new(),
    };
    match lang {
        Lang::Rust => rust_routes(rel, text, routes, &lines),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => es_routes(rel, text, routes, &lines),
        Lang::Python => python_routes(rel, text, routes, &lines),
        Lang::Go => go_routes(rel, text, routes, &lines),
        Lang::Ruby => ruby_routes(rel, text, routes, &lines),
        // Symfony attribute routes come from the AST walk; these are Laravel's.
        Lang::Php => php_routes_text(rel, text, routes, &lines),
        Lang::Kotlin => kotlin_routes(rel, text, routes, &lines),
        Lang::Swift => swift_routes(rel, text, routes, &lines),
        Lang::Elixir => elixir_routes(rel, text, routes, &lines),
        // Java and C# routes come from attributes during the AST walk. The rest
        // have no dominant in-source convention to key on: Scala and Dart
        // declare routes in configuration or not at all, and Lua's web
        // frameworks share no shape.
        Lang::Java
        | Lang::CSharp
        | Lang::C
        | Lang::Cpp
        | Lang::Scala
        | Lang::Dart
        | Lang::Lua
        | Lang::Terraform => {}
    }
}

fn push_route(
    routes: &mut Vec<Route>,
    rel: &Arc<str>,
    method: &str,
    path: &str,
    handler: &str,
    line: usize,
) {
    routes.push(Route {
        method: method.to_ascii_uppercase(),
        path: path.to_string(),
        handler: handler.to_string(),
        file: Arc::clone(rel),
        line,
    });
}

fn rust_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    static AXUM_ROUTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\.route\s*\(\s*"([^"]*)"\s*,"#).unwrap());
    static AXUM_VERB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^\w])(get|post|put|patch|delete|head|options|trace|any)(?:_service)?\s*\(\s*([A-Za-z_][\w:]*)\s*\)").unwrap()
    });
    static ACTIX_VERB_TO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(get|post|put|patch|delete|head)\s*\(\s*\)\s*\.\s*to\s*\(\s*([A-Za-z_][\w:]*)")
            .unwrap()
    });
    static ATTR_ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"#\[\s*(?:[\w:]+::)?(get|post|put|patch|delete|head|options)\s*\(\s*"([^"]*)""#,
        )
        .unwrap()
    });
    static ATTR_MULTI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"#\[\s*(?:[\w:]+::)?route\s*\(\s*"([^"]*)"([^\]]*)\]"#).unwrap()
    });
    static ATTR_METHOD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"method\s*=\s*"(\w+)""#).unwrap());
    static NEXT_FN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)").unwrap()
    });

    if text.contains(".route") {
        for cap in AXUM_ROUTE.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let segment = balanced_segment(text, whole.end());
            let line = lines.line(whole.start());
            for vh in AXUM_VERB.captures_iter(segment) {
                push_route(routes, rel, &vh[1], &cap[1], &vh[2], line);
            }
            for vh in ACTIX_VERB_TO.captures_iter(segment) {
                push_route(routes, rel, &vh[1], &cap[1], &vh[2], line);
            }
        }
    }
    if text.contains("#[") {
        for cap in ATTR_ROUTE.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let handler = NEXT_FN
                .captures(&text[whole.end()..])
                .map(|c| c[1].to_string())
                .unwrap_or_default();
            push_route(
                routes,
                rel,
                &cap[1],
                &cap[2],
                &handler,
                lines.line(whole.start()),
            );
        }
        for cap in ATTR_MULTI.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let handler = NEXT_FN
                .captures(&text[whole.end()..])
                .map(|c| c[1].to_string())
                .unwrap_or_default();
            let line = lines.line(whole.start());
            let methods: Vec<String> = ATTR_METHOD
                .captures_iter(&cap[2])
                .map(|m| m[1].to_string())
                .collect();
            if methods.is_empty() {
                push_route(routes, rel, "ANY", &cap[1], &handler, line);
            }
            for m in methods {
                push_route(routes, rel, &m, &cap[1], &handler, line);
            }
        }
    }
}

fn es_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    static EXPRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(?:app|router|server|fastify|hono|routes?|[A-Za-z_$][\w$]*(?:Router|App|Routes|router|app))\s*\.\s*(get|post|put|patch|delete|all|options|head)\s*\(\s*(['"`])([/*][^'"`]*)['"`]\s*,"#).unwrap()
    });
    static NEST_VERB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"@(Get|Post|Put|Patch|Delete|All|Options|Head)\s*\(\s*(?:(['"`])([^'"`]*)['"`])?[^)]*\)"#).unwrap()
    });
    static NEST_CONTROLLER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"@Controller\s*\(\s*(?:(['"`])([^'"`]*)['"`])?"#).unwrap());
    static NEST_HANDLER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\s*@[\w.]+(?:\s*\([^)]*\))?)*\s*(?:(?:public|private|protected|static|async|override)\s+)*([A-Za-z_$][\w$]*)\s*[(<]").unwrap()
    });
    static NEXT_EXPORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"export\s+(?:async\s+)?(?:function\s+|const\s+|let\s+)(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b").unwrap()
    });

    if text.contains('.') {
        for cap in EXPRESS.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let segment = balanced_segment(text, whole.end());
            let handler = last_identifier_arg(segment);
            push_route(
                routes,
                rel,
                &cap[1],
                &cap[3],
                &handler,
                lines.line(whole.start()),
            );
        }
    }
    if text.contains('@') {
        let controllers: Vec<(usize, String)> = NEST_CONTROLLER
            .captures_iter(text)
            .map(|c| {
                (
                    c.get(0).unwrap().start(),
                    c.get(3)
                        .or(c.get(2))
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default(),
                )
            })
            .collect();
        for cap in NEST_VERB.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let prefix = controllers
                .iter()
                .rev()
                .find(|(pos, _)| *pos < whole.start())
                .map(|(_, p)| p.as_str())
                .unwrap_or("");
            let sub = cap.get(3).map(|m| m.as_str()).unwrap_or("");
            let handler = NEST_HANDLER
                .captures(&text[whole.end()..])
                .map(|c| c[1].to_string())
                .unwrap_or_default();
            push_route(
                routes,
                rel,
                &cap[1],
                &join_route(prefix, sub),
                &handler,
                lines.line(whole.start()),
            );
        }
    }
    if let Some(route_path) = next_app_route_path(rel) {
        for cap in NEXT_EXPORT.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            push_route(
                routes,
                rel,
                &cap[1],
                &route_path,
                &cap[1],
                lines.line(whole.start()),
            );
        }
    } else if let Some(route_path) = next_pages_api_path(rel) {
        if text.contains("export default") {
            push_route(routes, rel, "ANY", &route_path, "default", 1);
        }
    }
}

/// `src/app/api/users/[id]/route.ts` → `/api/users/[id]`.
fn next_app_route_path(rel: &str) -> Option<String> {
    let stem = rel.rsplit_once('/')?;
    if !stem.1.starts_with("route.") {
        return None;
    }
    let dir = stem.0;
    let after = if dir == "app" || dir.starts_with("app/") {
        &dir[3..]
    } else {
        let idx = dir
            .find("/app/")
            .or_else(|| dir.ends_with("/app").then(|| dir.len() - 4))?;
        &dir[idx + 4..]
    };
    let segments: Vec<&str> = after
        .split('/')
        .filter(|s| {
            !s.is_empty() && !(s.starts_with('(') && s.ends_with(')')) && !s.starts_with('@')
        })
        .collect();
    Some(format!("/{}", segments.join("/")))
}

/// `pages/api/users/index.ts` → `/api/users`.
fn next_pages_api_path(rel: &str) -> Option<String> {
    let idx = if rel.starts_with("pages/api/") {
        0
    } else {
        rel.find("/pages/api/")? + 1
    };
    let tail = &rel[idx + "pages".len()..];
    let without_ext = tail.rsplit_once('.').map(|(a, _)| a).unwrap_or(tail);
    let path = without_ext.trim_end_matches("/index");
    Some(path.to_string())
}

fn python_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    static DECORATOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"@\s*[A-Za-z_][\w.]*\s*\.\s*(get|post|put|patch|delete|head|options|route|api_route|websocket)\s*\(\s*(?:path\s*=\s*)?[rbuRBU]*(['"])([^'"]*)['"]"#).unwrap()
    });
    static METHODS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"methods\s*=\s*[\[(]([^\])]*)[\])]"#).unwrap());
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"['"](\w+)['"]"#).unwrap());
    static HANDLER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[^\n]*\n(?:\s*@[^\n]*\n)*\s*(?:async\s+)?def\s+([A-Za-z_]\w*)").unwrap()
    });
    static DJANGO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b(?:re_)?path\s*\(\s*r?(['"])([^'"]*)['"]\s*,\s*([A-Za-z_][\w.]*)"#).unwrap()
    });

    if text.contains('@') {
        for cap in DECORATOR.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            let line = lines.line(whole.start());
            let segment = balanced_segment(text, whole.end());
            let rest_start = (whole.end() + segment.len()).min(text.len());
            let handler = HANDLER
                .captures(&text[rest_start..])
                .map(|c| c[1].to_string())
                .unwrap_or_default();
            let verb = &cap[1];
            let methods: Vec<String> = match verb {
                "route" | "api_route" => METHODS
                    .captures(segment)
                    .map(|m| {
                        QUOTED
                            .captures_iter(&m[1])
                            .map(|q| q[1].to_string())
                            .collect()
                    })
                    .filter(|v: &Vec<String>| !v.is_empty())
                    .unwrap_or_else(|| vec!["GET".to_string()]),
                "websocket" => vec!["WS".to_string()],
                other => vec![other.to_string()],
            };
            for method in methods {
                push_route(routes, rel, &method, &cap[3], &handler, line);
            }
        }
    }
    if rel.ends_with("urls.py") {
        for cap in DJANGO.captures_iter(text) {
            let whole = cap.get(0).unwrap();
            push_route(
                routes,
                rel,
                "ANY",
                &join_route("", &cap[2]),
                &cap[3],
                lines.line(whole.start()),
            );
        }
    }
}

fn go_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    static HANDLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\.\s*(?:HandleFunc|Handle)\s*\(\s*"([^"]*)"\s*,"#).unwrap());
    static VERB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\b[A-Za-z_]\w*\s*\.\s*(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|Any|Get|Post|Put|Patch|Delete|Head|Options)\s*\(\s*"(/[^"]*)"\s*,"#).unwrap()
    });
    for cap in HANDLE.captures_iter(text) {
        let whole = cap.get(0).unwrap();
        let handler = last_identifier_arg(balanced_segment(text, whole.end()));
        let pattern = &cap[1];
        // Go 1.22 patterns: "GET /items/{id}".
        let (method, path) = match pattern.split_once(' ') {
            Some((m, p)) if m.chars().all(|c| c.is_ascii_uppercase()) => (m, p.trim()),
            _ => ("ANY", pattern),
        };
        push_route(
            routes,
            rel,
            method,
            path,
            &handler,
            lines.line(whole.start()),
        );
    }
    for cap in VERB.captures_iter(text) {
        let whole = cap.get(0).unwrap();
        let handler = last_identifier_arg(balanced_segment(text, whole.end()));
        push_route(
            routes,
            rel,
            &cap[1],
            &cap[2],
            &handler,
            lines.line(whole.start()),
        );
    }
}

/// A leading underscore is Dart's privacy marker.
fn dart_is_public(name: &str) -> bool {
    !name.starts_with('_')
}

/// The quoted URI of a Dart import or export.
fn dart_import_uri(text: &str) -> Option<String> {
    let start = text.find(['\'', '"'])?;
    let quote = text.as_bytes()[start];
    let rest = &text[start + 1..];
    let end = rest.find(quote as char)?;
    let uri = &rest[..end];
    (!uri.is_empty()).then(|| uri.to_string())
}

/// `App.Accounts.User` → `app/accounts/user`: Elixir modules are CamelCase,
/// their files snake_case.
fn elixir_module_path(module: &str) -> String {
    let mut out = String::with_capacity(module.len() + 8);
    for (index, segment) in module.split('.').enumerate() {
        if index > 0 {
            out.push('/');
        }
        let mut previous_lower = false;
        for ch in segment.chars() {
            if ch.is_uppercase() {
                if previous_lower {
                    out.push('_');
                }
                out.extend(ch.to_lowercase());
                previous_lower = false;
            } else {
                out.push(ch);
                previous_lower = ch.is_lowercase() || ch.is_numeric();
            }
        }
    }
    out
}

/// Spring on Kotlin: `@GetMapping("/users")` above a `fun`, under the
/// controller's `@RequestMapping`. The annotations are separate nodes from the
/// declaration they apply to in this grammar, so they are read from the text.
fn kotlin_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    let mut prefix = String::new();
    let mut pending: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let offset = line.as_ptr() as usize - text.as_ptr() as usize;
        let code = strip_line_comment(line, b'/').trim();
        if let Some(rest) = code.strip_prefix("@RequestMapping") {
            if let Some(path) = first_quoted(rest) {
                prefix = path.to_string();
            }
            continue;
        }
        let verb = ["Get", "Post", "Put", "Patch", "Delete"]
            .into_iter()
            .find(|verb| code.starts_with(&format!("@{verb}Mapping")));
        if let Some(verb) = verb {
            let path = first_quoted(code).unwrap_or("").to_string();
            pending.push((verb.to_ascii_uppercase(), path));
            continue;
        }
        if pending.is_empty() {
            continue;
        }
        // The first `fun` after the annotations is the handler.
        let Some(at) = code.find("fun ") else {
            continue;
        };
        if at > 0 && !code[..at].chars().all(|c| c.is_alphabetic() || c == ' ') {
            continue;
        }
        let handler: String = code[at + 4..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        for (verb, path) in pending.drain(..) {
            push_route(
                routes,
                rel,
                &verb,
                &join_route(&prefix, &path),
                &handler,
                lines.line(offset),
            );
        }
    }
}

/// Vapor: `app.get("users", ":id") { … }`. Only the framework's own receivers
/// count, so a `cache.get("key")` is not mistaken for a route.
fn swift_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?m)\b(app|routes|route|builder|group|protected)\s*\.\s*(get|post|put|patch|delete)\s*\(([^)]*)\)"#,
        )
        .expect("valid regex")
    });
    for capture in ROUTE.captures_iter(text) {
        let verb = capture.get(2).map(|m| m.as_str()).unwrap_or_default();
        let arguments = capture.get(3).map(|m| m.as_str()).unwrap_or_default();
        let segments: Vec<&str> = arguments
            .split(',')
            .filter_map(|argument| first_quoted(argument))
            .collect();
        if segments.is_empty() {
            continue;
        }
        let whole = capture.get(0).expect("group 0 always matches");
        push_route(
            routes,
            rel,
            &verb.to_ascii_uppercase(),
            &format!("/{}", segments.join("/")),
            "",
            lines.line(whole.start()),
        );
    }
}

/// Phoenix: `get "/users", UserController, :index` inside `scope "/api" do`.
fn elixir_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    const VERBS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];
    let mut depth = 0usize;
    let mut prefixes: Vec<(usize, String)> = Vec::new();
    for line in text.lines() {
        let offset = line.as_ptr() as usize - text.as_ptr() as usize;
        let code = strip_line_comment(line, b'#').trim();
        if code == "end" {
            depth = depth.saturating_sub(1);
            prefixes.retain(|(at, _)| *at < depth);
            continue;
        }
        if let Some(rest) = code.strip_prefix("scope ") {
            if code.ends_with(" do") {
                if let Some(path) = first_quoted(rest) {
                    prefixes.push((depth, path.to_string()));
                }
                depth += 1;
            }
            continue;
        }
        if code.ends_with(" do") || code.ends_with("do") && code.len() == 2 {
            depth += 1;
            continue;
        }
        let Some((verb, rest)) = code.split_once(char::is_whitespace) else {
            continue;
        };
        if !VERBS.contains(&verb) {
            continue;
        }
        let Some(path) = first_quoted(rest) else {
            continue;
        };
        // `get "/users", UserController, :index`
        let mut parts = rest.split(',').skip(1).map(str::trim);
        let controller = parts.next().unwrap_or("").trim();
        let action = parts.next().unwrap_or("").trim_start_matches(':').trim();
        let handler = match (controller.is_empty(), action.is_empty()) {
            (true, _) => String::new(),
            (false, true) => controller.to_string(),
            (false, false) => format!("{controller}.{action}"),
        };
        let prefix = prefixes
            .iter()
            .fold(String::new(), |acc, (_, p)| join_route(&acc, p));
        push_route(
            routes,
            rel,
            &verb.to_ascii_uppercase(),
            &join_route(&prefix, path),
            &handler,
            lines.line(offset),
        );
    }
}

/// The first single- or double-quoted run in `text`.
fn first_quoted(text: &str) -> Option<&str> {
    let start = text.find(['\'', '"'])?;
    let quote = text.as_bytes()[start];
    let rest = &text[start + 1..];
    let end = rest.find(quote as char)?;
    Some(&rest[..end])
}

/// Drop a trailing line comment, ignoring a marker inside a quoted string —
/// `to: "users#index"` is a handler, not a comment.
fn strip_line_comment(line: &str, marker: u8) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            Some(open) => {
                if byte == b'\\' {
                    i += 2;
                    continue;
                }
                if byte == open {
                    quote = None;
                }
            }
            None => {
                if byte == b'\'' || byte == b'"' {
                    quote = Some(byte);
                } else if byte == marker {
                    return &line[..i];
                }
            }
        }
        i += 1;
    }
    line
}

/// The literal part of a `require`/`include` expression: the quoted string,
/// with a `__DIR__ .` prefix dropped.
fn php_literal_path(text: &str) -> Option<String> {
    let path = php_first_quoted(text)?;
    let path = path.trim_start_matches('/');
    (!path.is_empty()).then(|| path.to_string())
}

/// The first quoted string in `text`, which may be empty — a Symfony route of
/// `''` means the class prefix itself.
fn php_first_quoted(text: &str) -> Option<&str> {
    let start = text.find(['\'', '"'])?;
    let quote = text.as_bytes()[start];
    let rest = &text[start + 1..];
    let end = rest.find(quote as char)?;
    Some(&rest[..end])
}

/// `#[Route('/users/{id}', methods: ['GET', 'POST'])]` → (verbs, path).
fn php_attribute_route(text: &str) -> Option<(Vec<String>, String)> {
    let after = text.split_once("Route(")?.1;
    let path = php_first_quoted(after)?.to_string();
    let verbs: Vec<String> = match after.split_once("methods:") {
        Some((_, rest)) => rest
            .split(']')
            .next()
            .unwrap_or("")
            .split(',')
            .filter_map(|v| {
                let v = v.trim().trim_matches(|c| c == '[' || c == '\'' || c == '"');
                (!v.is_empty()).then(|| v.to_ascii_uppercase())
            })
            .collect(),
        None => Vec::new(),
    };
    Some((
        if verbs.is_empty() {
            vec!["ANY".to_string()]
        } else {
            verbs
        },
        path,
    ))
}

/// Laravel: `Route::get('/users', [UserController::class, 'index'])`, including
/// the chained forms (`Route::middleware('auth')->get(...)`) and routes nested
/// inside a `Route::prefix(...)->group(...)`.
fn php_routes_text(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    const VERBS: &[&str] = &[
        "get", "post", "put", "patch", "delete", "options", "any", "match",
    ];
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(\w+)\s*\(\s*['"]([^'"]*)['"]\s*(?:,\s*(\[[^\]]*\]|['"][^'"]*['"]))?"#)
            .expect("valid regex")
    });
    const MARKER: &str = "Route::";
    for (at, _) in text.match_indices(MARKER) {
        let after = at + MARKER.len();
        let rest = &text[after..];
        // One statement's worth: a chain can carry the verb several calls in,
        // and a nested `Route::` is handled by its own match.
        let stop = rest
            .find(';')
            .unwrap_or(rest.len())
            .min(rest.find(MARKER).unwrap_or(rest.len()));
        for capture in CALL.captures_iter(&rest[..stop]) {
            let verb = capture.get(1).map(|m| m.as_str()).unwrap_or_default();
            if !VERBS.contains(&verb) {
                continue;
            }
            let path = capture.get(2).map(|m| m.as_str()).unwrap_or_default();
            let handler = capture
                .get(3)
                .map(|m| php_route_handler(m.as_str()))
                .unwrap_or_default();
            let whole = capture.get(0).expect("group 0 always matches");
            push_route(
                routes,
                rel,
                &verb.to_ascii_uppercase(),
                path,
                &handler,
                lines.line(after + whole.start()),
            );
        }
    }
}

/// `[UserController::class, 'index']` → `UserController@index`;
/// `'UserController@store'` → itself.
fn php_route_handler(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(inner) = raw.strip_prefix('[') {
        let inner = inner.trim_end_matches(']');
        let mut parts = inner.split(',');
        let class = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches("::class")
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .to_string();
        let action = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(|c| c == '\'' || c == '"');
        if action.is_empty() {
            return class;
        }
        return format!("{class}@{action}");
    }
    raw.trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Rails and Sinatra: `get "/users", to: "users#index"`, `resources :orders`,
/// and the `namespace`/`scope` blocks that prefix them.
fn ruby_routes(rel: &Arc<str>, text: &str, routes: &mut Vec<Route>, lines: &LazyLines) {
    const VERBS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];
    // Block nesting, so a route inside `namespace :api do` carries its prefix.
    let mut depth = 0usize;
    let mut prefixes: Vec<(usize, String)> = Vec::new();
    for line in text.lines() {
        let offset = line.as_ptr() as usize - text.as_ptr() as usize;
        let code = strip_line_comment(line, b'#').trim();
        let trimmed = line.trim();
        if trimmed == "end" || trimmed.starts_with("end ") {
            depth = depth.saturating_sub(1);
            prefixes.retain(|(at, _)| *at < depth);
            continue;
        }
        let opens_block = code.ends_with(" do") || code.ends_with("do") && code.len() == 2;
        if let Some(rest) = code
            .strip_prefix("namespace ")
            .or_else(|| code.strip_prefix("scope "))
        {
            if opens_block {
                let segment = rest
                    .split([',', ' '])
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .trim_matches(|c| c == '\'' || c == '"' || c == ':');
                if !segment.is_empty() {
                    prefixes.push((depth, segment.to_string()));
                }
                depth += 1;
                continue;
            }
        }
        let prefix = prefixes
            .iter()
            .fold(String::new(), |acc, (_, p)| join_route(&acc, p));

        // `resources :orders` expands to the seven conventional routes.
        if let Some(rest) = code
            .strip_prefix("resources ")
            .or(code.strip_prefix("resource "))
        {
            let name = rest
                .split([',', ' '])
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .trim_matches(|c: char| c == ':' || c == '\'' || c == '"');
            if !name.is_empty() {
                let base = join_route(&prefix, name);
                for (verb, path, action) in [
                    ("GET", base.clone(), "index"),
                    ("POST", base.clone(), "create"),
                    ("GET", format!("{base}/new"), "new"),
                    ("GET", format!("{base}/:id"), "show"),
                    ("GET", format!("{base}/:id/edit"), "edit"),
                    ("PATCH", format!("{base}/:id"), "update"),
                    ("DELETE", format!("{base}/:id"), "destroy"),
                ] {
                    push_route(
                        routes,
                        rel,
                        verb,
                        &path,
                        &format!("{name}#{action}"),
                        lines.line(offset),
                    );
                }
            }
            if opens_block {
                depth += 1;
            }
            continue;
        }
        if code.starts_with("root ") {
            let handler = code.split(['\'', '"']).nth(1).unwrap_or_default();
            push_route(
                routes,
                rel,
                "GET",
                &join_route(&prefix, "/"),
                handler,
                lines.line(offset),
            );
            continue;
        }
        let Some((verb, rest)) = code.split_once(char::is_whitespace) else {
            if opens_block {
                depth += 1;
            }
            continue;
        };
        if opens_block {
            depth += 1;
        }
        let verb_lower = verb.trim_end_matches('(').to_ascii_lowercase();
        if !VERBS.contains(&verb_lower.as_str()) {
            continue;
        }
        let rest = rest.trim().trim_start_matches('(');
        let Some(path) = rest
            .strip_prefix('\'')
            .and_then(|r| r.split('\'').next())
            .or_else(|| rest.strip_prefix('"').and_then(|r| r.split('"').next()))
        else {
            continue;
        };
        // `to: "users#index"`, `=> "users#create"`, or a block body.
        let handler = rest
            .split_once("to:")
            .map(|(_, h)| h)
            .or_else(|| rest.split_once("=>").map(|(_, h)| h))
            .and_then(|h| {
                let h = h.trim();
                h.strip_prefix('\'')
                    .and_then(|r| r.split('\'').next())
                    .or_else(|| h.strip_prefix('"').and_then(|r| r.split('"').next()))
            })
            .unwrap_or("");
        push_route(
            routes,
            rel,
            &verb_lower.to_uppercase(),
            &join_route(&prefix, path),
            handler,
            lines.line(offset),
        );
    }
}

// ── The graph ──────────────────────────────────────────────────────────────────

/// One indexed file: its change-detection fingerprint plus extracted facts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexedFile {
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    pub size: u64,
    /// 64-bit FNV-1a content hash — lets a touched-but-unchanged file skip
    /// re-parsing.
    pub hash: u64,
    pub facts: FileFacts,
}

/// The full structural graph for one repository.
///
/// `files` is private so that every mutation goes through a method that drops
/// [`QueryIndex`]: a lookup table that silently goes stale is worse than no
/// lookup table at all.
#[derive(Debug, Clone, Default)]
pub struct StructuralGraph {
    files: BTreeMap<String, IndexedFile>,
    /// Go modules found during the walk: (directory, module path from go.mod).
    pub go_modules: Vec<(String, String)>,
    /// Exact-name lookup tables, built on first use after a change.
    index: QueryIndex,
}

/// Where one fact lives: the file's ordinal position in
/// [`StructuralGraph::files`] iteration order, plus its position in that
/// file's symbol or call-edge list.
///
/// Ordinals rather than paths, so resolving a hit costs no string comparison.
/// They are only valid while the file set is unchanged, which is exactly when
/// the index is dropped.
#[derive(Debug, Clone, Copy)]
struct Loc {
    file: u32,
    idx: u32,
}

/// FNV-1a, for the index's short identifier keys. The tables hash every
/// symbol name and call edge in the repository, where SipHash's per-key setup
/// dominates the work.
#[derive(Debug, Clone, Copy)]
struct NameHasher(u64);

impl Default for NameHasher {
    fn default() -> Self {
        NameHasher(0xCBF2_9CE4_8422_2325)
    }
}

impl std::hash::Hasher for NameHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        self.0 = h;
    }
}

type NameMap<V> = HashMap<Box<str>, V, std::hash::BuildHasherDefault<NameHasher>>;

/// Exact-name lookup tables over the whole graph.
///
/// Without these, every `find_callers` walked all call edges and every
/// `definitions` walked all symbols. Each table is built on first use and all
/// of them are dropped by any change to the file set, so a session that only
/// searches symbols never pays to index call edges.
#[derive(Debug, Clone, Default)]
struct QueryIndex {
    paths: OnceLock<Vec<Box<str>>>,
    /// One character set per symbol, flat in file order.
    masks: OnceLock<Vec<u64>>,
    /// Symbol name (as written) → definitions.
    symbols: OnceLock<NameMap<Vec<Loc>>>,
    /// Call edge callee → call sites.
    by_callee: OnceLock<NameMap<Vec<Loc>>>,
    /// Last segment of a call edge's caller → calls made from it.
    by_caller: OnceLock<NameMap<Vec<Loc>>>,
    /// Resolved import target → import statements pointing at it.
    resolved_importers: OnceLock<NameMap<Vec<Loc>>>,
}

/// A 64-bit set of the characters in a name.
///
/// Every scoring tier — exact, prefix, substring, subsequence — needs every
/// character of the needle to appear in the name, so a missing bit is a
/// definite miss. That makes this a sound filter for rejecting a candidate
/// without reading it.
fn char_mask(s: &str) -> u64 {
    let mut mask = 0u64;
    for c in s.chars().flat_map(char::to_lowercase) {
        mask |= 1u64 << (c as u32 % 64);
    }
    mask
}

/// Group every key a file contributes by name, recording where it came from.
fn build_locs<'a, I: Iterator<Item = &'a str>>(
    files: &'a BTreeMap<String, IndexedFile>,
    keys: impl Fn(&'a FileFacts) -> I,
) -> NameMap<Vec<Loc>> {
    let mut map: NameMap<Vec<Loc>> = NameMap::default();
    for (ordinal, file) in files.values().enumerate() {
        for (idx, key) in keys(&file.facts).enumerate() {
            let loc = Loc {
                file: ordinal as u32,
                idx: idx as u32,
            };
            // Probe before inserting: `entry` would need an owned key, which
            // means an allocation per fact rather than per distinct name.
            match map.get_mut(key) {
                Some(locs) => locs.push(loc),
                None => {
                    map.insert(key.into(), vec![loc]);
                }
            }
        }
    }
    map
}

/// Aggregate counts over the graph.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GraphStats {
    pub files: usize,
    pub symbols: usize,
    pub imports: usize,
    pub call_edges: usize,
    pub routes: usize,
    pub files_with_parse_errors: usize,
    pub languages: BTreeMap<String, usize>,
}

/// Parameters for [`StructuralGraph::find_symbols`].
#[derive(Debug, Clone, Default)]
pub struct SymbolQuery<'q> {
    pub text: &'q str,
    pub kind: Option<SymbolKind>,
    pub exported_only: bool,
    pub path_prefix: Option<&'q str>,
    pub limit: usize,
    /// When `false` (default), synthetic nodes (`<module>`, `<anonymous>`, `<lambda>`, `<comprehension>`) are omitted.
    pub include_synthetic: bool,
}

/// How confidently a call edge matches a caller query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallMatch {
    /// Name and receiver/type both match.
    Exact,
    /// Name matches; the receiver is a value whose type is unknown.
    Possible,
    /// Name matches and no qualifier was requested.
    Name,
}

/// One impacted file in [`ImpactReport`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImpactedFile {
    pub file: String,
    pub depth: usize,
    pub via: String,
}

/// One impacted caller in [`ImpactReport`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ImpactedCaller {
    pub caller: String,
    pub file: String,
    pub line: usize,
    pub depth: usize,
}

/// Transitive blast radius for a symbol or repository file.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ImpactReport {
    pub target: String,
    pub is_file: bool,
    pub max_depth: usize,
    pub definitions: Vec<Symbol>,
    pub impacted_files: Vec<ImpactedFile>,
    pub impacted_callers: Vec<ImpactedCaller>,
    pub affected_routes: Vec<Route>,
}

/// Summary of one directory module in [`RepoOverview`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DirectorySummary {
    pub path: String,
    pub files: usize,
    pub symbols: usize,
    pub routes: usize,
}

/// A highly-imported hub file in [`RepoOverview`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HubFile {
    pub file: String,
    pub importers: usize,
}

/// High-level structural summary of the repository.
#[derive(Debug, Clone, Serialize, Default)]
pub struct RepoOverview {
    pub stats: GraphStats,
    pub directories: Vec<DirectorySummary>,
    pub top_hubs: Vec<HubFile>,
}

/// One importer found by [`StructuralGraph::find_importers`].
#[derive(Debug, Clone)]
pub struct ImporterHit<'g> {
    pub import: &'g Import,
    pub resolved: Option<String>,
}

impl StructuralGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert (or replace) one file's facts, without fingerprint data.
    pub fn merge_file(&mut self, rel: &str, mut facts: FileFacts) {
        facts.set_path(rel);
        self.insert_file(
            rel.to_string(),
            IndexedFile {
                facts,
                ..Default::default()
            },
        );
    }

    /// One indexed file, if it is in the graph.
    pub fn file(&self, rel: &str) -> Option<&IndexedFile> {
        self.files.get(rel)
    }

    pub fn contains_file(&self, rel: &str) -> bool {
        self.files.contains_key(rel)
    }

    /// Is any indexed file inside directory `dir`? Answered by a range scan
    /// rather than a walk of every path.
    pub fn has_files_under(&self, dir: &str) -> bool {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        self.files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Indexed paths, in sorted order.
    pub fn file_paths(&self) -> impl Iterator<Item = &str> + '_ {
        self.files.keys().map(String::as_str)
    }

    /// Every indexed file with its path, in sorted order.
    pub fn files(&self) -> impl Iterator<Item = (&str, &IndexedFile)> + '_ {
        self.files.iter().map(|(rel, f)| (rel.as_str(), f))
    }

    /// Insert or replace one file, invalidating the lookup tables.
    pub fn insert_file(&mut self, rel: String, entry: IndexedFile) {
        self.files.insert(rel, entry);
        self.index = QueryIndex::default();
    }

    /// Drop one file, invalidating the lookup tables.
    pub fn remove_file(&mut self, rel: &str) -> bool {
        let removed = self.files.remove(rel).is_some();
        if removed {
            self.index = QueryIndex::default();
        }
        removed
    }

    /// Replace the whole graph (loading the persisted cache).
    pub fn replace_files(&mut self, entries: impl IntoIterator<Item = (String, IndexedFile)>) {
        self.files = entries.into_iter().collect();
        self.index = QueryIndex::default();
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.index = QueryIndex::default();
    }

    /// Record that a file was touched but its content is unchanged. This moves
    /// no facts, so the lookup tables stay valid.
    pub fn set_fingerprint(&mut self, rel: &str, mtime_ns: i64, size: u64) {
        if let Some(entry) = self.files.get_mut(rel) {
            entry.mtime_ns = mtime_ns;
            entry.size = size;
        }
    }

    /// Definitions of `name`, or `None` when the repository has none.
    fn symbol_locs(&self, name: &str) -> Option<&[Loc]> {
        self.index
            .symbols
            .get_or_init(|| {
                build_locs(&self.files, |facts| {
                    facts.symbols.iter().map(|s| s.name.as_str())
                })
            })
            .get(name)
            .map(Vec::as_slice)
    }

    /// Call sites of `callee`.
    fn callee_locs(&self, callee: &str) -> Option<&[Loc]> {
        self.index
            .by_callee
            .get_or_init(|| {
                build_locs(&self.files, |facts| {
                    facts.call_edges.iter().map(|e| e.callee.as_str())
                })
            })
            .get(callee)
            .map(Vec::as_slice)
    }

    /// Calls made from callables whose last name segment is `caller`.
    fn caller_locs(&self, caller: &str) -> Option<&[Loc]> {
        self.index
            .by_caller
            .get_or_init(|| {
                build_locs(&self.files, |facts| {
                    facts.call_edges.iter().map(|e| last_segment(&e.caller))
                })
            })
            .get(caller)
            .map(Vec::as_slice)
    }

    /// Character sets for every symbol, flat in file order.
    fn symbol_masks(&self) -> &[u64] {
        self.index.masks.get_or_init(|| {
            let mut masks =
                Vec::with_capacity(self.files.values().map(|f| f.facts.symbols.len()).sum());
            let mut qualified = String::new();
            for file in self.files.values() {
                for sym in &file.facts.symbols {
                    // Masked over the qualified name, so a qualified query is
                    // filtered on the parent too — and a name without a parent
                    // holds no `:` and is rejected outright.
                    match &sym.parent {
                        Some(parent) => {
                            qualified.clear();
                            push_normalized(&mut qualified, parent);
                            qualified.push_str("::");
                            push_normalized(&mut qualified, &sym.name);
                            masks.push(char_mask(&qualified));
                        }
                        None => masks.push(char_mask(&sym.name)),
                    }
                }
            }
            masks
        })
    }

    fn paths(&self) -> &[Box<str>] {
        self.index
            .paths
            .get_or_init(|| self.files.keys().map(|rel| rel.as_str().into()).collect())
    }

    fn resolved_importers_map(&self) -> &NameMap<Vec<Loc>> {
        self.index.resolved_importers.get_or_init(|| {
            let resolver = Resolver::new(self);
            let mut map: NameMap<Vec<Loc>> = NameMap::default();
            for (ordinal, file) in self.files.values().enumerate() {
                for (idx, imp) in file.facts.imports.iter().enumerate() {
                    let Some(resolved) = resolver.resolve(imp) else {
                        continue;
                    };
                    let loc = Loc {
                        file: ordinal as u32,
                        idx: idx as u32,
                    };
                    match map.get_mut(resolved.as_str()) {
                        Some(locs) => locs.push(loc),
                        None => {
                            map.insert(resolved.into_boxed_str(), vec![loc]);
                        }
                    }
                }
            }
            map
        })
    }

    fn imports_at<'g>(&'g self, locs: &'g [Loc]) -> impl Iterator<Item = &'g Import> {
        self.resolve_locs(locs, |facts, idx| facts.imports.get(idx))
    }

    /// Resolve recorded positions back to facts.
    ///
    /// Two strategies, because neither wins everywhere: looking each hit up by
    /// path costs a map probe per hit, while walking the files in lockstep with
    /// the (ascending) hits costs one pass over the whole file set. Few hits
    /// take the probe; many take the merge join.
    fn resolve_locs<'g, T: 'g>(
        &'g self,
        locs: &'g [Loc],
        pick: impl Fn(&'g FileFacts, usize) -> Option<&'g T> + 'g,
    ) -> Box<dyn Iterator<Item = &'g T> + 'g> {
        const PROBE_COST: usize = 16;
        if locs.len().saturating_mul(PROBE_COST) < self.files.len() {
            let paths = self.paths();
            return Box::new(locs.iter().filter_map(move |loc| {
                let file = self.files.get(&**paths.get(loc.file as usize)?)?;
                pick(&file.facts, loc.idx as usize)
            }));
        }
        let mut files = self.files.values().enumerate();
        let mut current = files.next();
        Box::new(locs.iter().filter_map(move |loc| {
            loop {
                let (ordinal, file) = current?;
                match (ordinal as u32).cmp(&loc.file) {
                    std::cmp::Ordering::Equal => {
                        return pick(&file.facts, loc.idx as usize);
                    }
                    // Behind: advance. Ahead: the index disagrees with the
                    // file set, which invalidation is supposed to prevent.
                    std::cmp::Ordering::Less => current = files.next(),
                    std::cmp::Ordering::Greater => return None,
                }
            }
        }))
    }

    fn symbols_at<'g>(&'g self, locs: &'g [Loc]) -> impl Iterator<Item = &'g Symbol> {
        self.resolve_locs(locs, |facts, idx| facts.symbols.get(idx))
    }

    fn edges_at<'g>(&'g self, locs: &'g [Loc]) -> impl Iterator<Item = &'g CallEdge> {
        self.resolve_locs(locs, |facts, idx| facts.call_edges.get(idx))
    }

    pub fn symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.files.values().flat_map(|f| f.facts.symbols.iter())
    }

    pub fn imports(&self) -> impl Iterator<Item = &Import> {
        self.files.values().flat_map(|f| f.facts.imports.iter())
    }

    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.files.values().flat_map(|f| f.facts.routes.iter())
    }

    pub fn call_edges(&self) -> impl Iterator<Item = &CallEdge> {
        self.files.values().flat_map(|f| f.facts.call_edges.iter())
    }

    pub fn field_refs(&self) -> impl Iterator<Item = &FieldRef> {
        self.files.values().flat_map(|f| f.facts.field_refs.iter())
    }

    /// Find type/field references targeting `name` (by type name or last path segment).
    pub fn find_field_refs(&self, target: &str) -> Vec<&FieldRef> {
        let (_, simple) = split_qualified(target.trim());
        self.field_refs()
            .filter(|f| {
                f.target == target
                    || f.target == simple
                    || last_segment(&f.target) == simple
                    || f.field.as_deref() == Some(simple)
            })
            .collect()
    }

    pub fn stats(&self) -> GraphStats {
        let mut stats = GraphStats {
            files: self.files.len(),
            ..Default::default()
        };
        for file in self.files.values() {
            let f = &file.facts;
            stats.symbols += f.symbols.len();
            stats.imports += f.imports.len();
            stats.call_edges += f.call_edges.len();
            stats.routes += f.routes.len();
            if f.has_parse_errors {
                stats.files_with_parse_errors += 1;
            }
            if let Some(lang) = f.language {
                *stats.languages.entry(lang.name().to_string()).or_default() += 1;
            }
        }
        stats
    }

    /// Ranked symbol search: exact > case-insensitive > prefix > substring >
    /// subsequence. Qualified queries (`Type::method`, `Class.method`) match
    /// against the qualified name.
    pub fn find_symbols(&self, query: &SymbolQuery) -> Vec<(&Symbol, u32)> {
        let text = query.text.trim();
        let needle = normalize_qualified(text);
        let qualified = needle.contains("::");
        let needle_mask = char_mask(&needle);
        // A ranked search has to see every symbol to report an exact match
        // count, so the work per candidate is what matters: the mask array is
        // 8 bytes per symbol and rejects most of them without reading the
        // symbol at all.
        let masks = self.symbol_masks();
        // Reused across symbols so a qualified search allocates once, not once
        // per candidate.
        let mut hay = String::new();
        let mut hits: Vec<(&Symbol, u32)> = Vec::new();
        let mut offset = 0usize;
        for file in self.files.values() {
            let symbols = &file.facts.symbols;
            let file_masks = masks.get(offset..offset + symbols.len());
            offset += symbols.len();
            for (i, sym) in symbols.iter().enumerate() {
                if !query.include_synthetic && sym.is_synthetic() {
                    continue;
                }
                if let Some(mask) = file_masks.and_then(|m| m.get(i)) {
                    if needle_mask & !mask != 0 {
                        continue;
                    }
                }
                if !query.kind.is_none_or(|k| sym.kind == k) {
                    continue;
                }
                if query.exported_only && !sym.exported {
                    continue;
                }
                if !query
                    .path_prefix
                    .is_none_or(|p| path_has_prefix(&sym.file, p))
                {
                    continue;
                }
                if needle.is_empty() {
                    hits.push((sym, 1));
                    continue;
                }
                let score = if qualified {
                    // A needle containing `::` can only match a qualified name,
                    // and only members have one: a bare name holds no separator.
                    let Some(parent) = sym.parent.as_deref() else {
                        continue;
                    };
                    hay.clear();
                    push_normalized(&mut hay, parent);
                    hay.push_str("::");
                    push_normalized(&mut hay, &sym.name);
                    match_score(&hay, &needle)
                } else {
                    match_score(&sym.name, &needle)
                };
                let Some(score) = score else { continue };
                let bonus = u32::from(sym.exported) * 3 + u32::from(sym.parent.is_none());
                hits.push((sym, score + bonus));
            }
        }
        hits.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.name.len().cmp(&b.0.name.len()))
                .then_with(|| a.0.file.cmp(&b.0.file))
                .then_with(|| a.0.line.cmp(&b.0.line))
        });
        if query.limit > 0 {
            hits.truncate(query.limit);
        }
        hits
    }

    /// Where a (possibly qualified) name is defined.
    pub fn definitions(&self, name: &str) -> Vec<&Symbol> {
        let (qualifier, simple) = split_qualified(name);
        let Some(locs) = self.symbol_locs(simple) else {
            return Vec::new();
        };
        self.symbols_at(locs)
            .filter(|s| match qualifier {
                None => true,
                Some(q) => s
                    .parent
                    .as_deref()
                    .map(|p| last_segment(p) == last_segment(q))
                    .unwrap_or(false),
            })
            .collect()
    }

    /// Every call site of `symbol`. A qualified query (`Type::method`) keeps
    /// calls through that type, through `self`/`this` inside it, and through
    /// values of unknown type; calls through a *different* type are dropped.
    pub fn find_callers(&self, symbol: &str) -> Vec<(&CallEdge, CallMatch)> {
        let (qualifier, name) = split_qualified(symbol);
        let Some(locs) = self.callee_locs(name) else {
            return Vec::new();
        };
        self.edges_at(locs)
            .filter_map(|e| match qualifier {
                None => Some((e, CallMatch::Name)),
                Some(q) => classify_call(e, q).map(|m| (e, m)),
            })
            .collect()
    }

    /// Everything called from inside callables named `symbol`.
    pub fn find_callees(&self, symbol: &str, file: Option<&str>) -> Vec<&CallEdge> {
        let wanted = normalize_qualified(symbol);
        let qualified = wanted.contains("::");
        let wanted_last = last_segment(&wanted);
        let suffix = format!("::{wanted}");
        // Every match — qualified or not — shares the caller's last segment,
        // which is exactly how the table is keyed.
        let Some(locs) = self.caller_locs(wanted_last) else {
            return Vec::new();
        };
        self.edges_at(locs)
            .filter(|e| file.is_none_or(|f| &*e.from_file == f))
            .filter(|e| {
                if !qualified {
                    return true;
                }
                let caller = normalize_qualified(&e.caller);
                caller == wanted || caller.ends_with(&suffix)
            })
            .collect()
    }

    /// Files importing `target`, which is either a repository file path
    /// (matched through import resolution) or a module name (matched on
    /// path-segment boundaries: `crate::db` matches `crate::db::pool`, not
    /// `crate::dbx`).
    pub fn find_importers(&self, target: &str) -> Vec<ImporterHit<'_>> {
        let target = normalize_rel(target);
        let resolver = Resolver::new(self);
        let is_file = self.files.contains_key(&target);
        let is_dir = !is_file && self.has_files_under(&target);
        let mut hits = Vec::new();
        if is_file {
            let map = self.resolved_importers_map();
            if let Some(locs) = map.get(target.as_str()) {
                for imp in self.imports_at(locs) {
                    hits.push(ImporterHit {
                        import: imp,
                        resolved: Some(target.clone()),
                    });
                }
            }
            let dir_key = format!("{}/", parent_dir(&target));
            if dir_key != "/" {
                if let Some(locs) = map.get(dir_key.as_str()) {
                    for imp in self.imports_at(locs) {
                        hits.push(ImporterHit {
                            import: imp,
                            resolved: Some(dir_key.clone()),
                        });
                    }
                }
            }
            return hits;
        }
        for imp in self.imports() {
            if is_dir {
                let Some(resolved) = resolver.resolve(imp) else {
                    continue;
                };
                let dir = target.trim_end_matches('/');
                if resolved.trim_end_matches('/') == dir || resolved.starts_with(&format!("{dir}/"))
                {
                    hits.push(ImporterHit {
                        import: imp,
                        resolved: Some(resolved),
                    });
                }
            } else if imp.full_paths().iter().any(|p| module_matches(&target, p)) {
                hits.push(ImporterHit {
                    import: imp,
                    resolved: resolver.resolve(imp),
                });
            }
        }
        hits
    }

    /// Circular import chains across repository files, deterministically ordered
    /// and deduplicated (each cycle is rotated so its smallest path comes first).
    pub fn find_cycles(&self) -> Vec<Vec<String>> {
        let resolver = Resolver::new(self);
        let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (rel, file) in &self.files {
            let mut targets = Vec::new();
            for imp in &file.facts.imports {
                if let Some(resolved) = resolver.resolve(imp) {
                    if let Some((key, _)) = self.files.get_key_value(resolved.as_str()) {
                        if !targets.contains(&key.as_str()) {
                            targets.push(key.as_str());
                        }
                    }
                }
            }
            targets.sort_unstable();
            adj.insert(rel.as_str(), targets);
        }

        // Iterative Tarjan SCC so deep import graphs cannot overflow the stack.
        let mut index_counter = 0usize;
        let mut indices: HashMap<&str, usize> = HashMap::new();
        let mut lowlink: HashMap<&str, usize> = HashMap::new();
        let mut on_stack: HashSet<&str> = HashSet::new();
        let mut scc_stack: Vec<&str> = Vec::new();
        let mut sccs: Vec<Vec<&str>> = Vec::new();

        for &start in adj.keys() {
            if indices.contains_key(start) {
                continue;
            }
            let mut frames: Vec<(&str, usize)> = vec![(start, 0)];
            indices.insert(start, index_counter);
            lowlink.insert(start, index_counter);
            index_counter += 1;
            scc_stack.push(start);
            on_stack.insert(start);

            while let Some((v, next_i)) = frames.pop() {
                let neighbors = adj.get(v).map(Vec::as_slice).unwrap_or(&[]);
                if next_i < neighbors.len() {
                    let w = neighbors[next_i];
                    frames.push((v, next_i + 1));
                    if !indices.contains_key(w) {
                        indices.insert(w, index_counter);
                        lowlink.insert(w, index_counter);
                        index_counter += 1;
                        scc_stack.push(w);
                        on_stack.insert(w);
                        frames.push((w, 0));
                    } else if on_stack.contains(w) {
                        let w_idx = indices[w];
                        if let Some(lv) = lowlink.get_mut(v) {
                            *lv = (*lv).min(w_idx);
                        }
                    }
                } else {
                    if let Some(&(parent, _)) = frames.last() {
                        let lv = lowlink[v];
                        if let Some(lp) = lowlink.get_mut(parent) {
                            *lp = (*lp).min(lv);
                        }
                    }
                    if lowlink[v] == indices[v] {
                        let mut comp = Vec::new();
                        while let Some(w) = scc_stack.pop() {
                            on_stack.remove(w);
                            comp.push(w);
                            if w == v {
                                break;
                            }
                        }
                        if comp.len() > 1
                            || comp
                                .first()
                                .is_some_and(|n| adj.get(n).is_some_and(|ns| ns.contains(n)))
                        {
                            comp.sort_unstable();
                            sccs.push(comp);
                        }
                    }
                }
            }
        }

        // Extract one short canonical cycle per SCC (and bounded sub-cycles).
        let mut cycles: Vec<Vec<String>> = Vec::new();
        for comp in sccs {
            let member: HashSet<&str> = comp.iter().copied().collect();
            let root = comp[0];
            // Iterative BFS from root's neighbors inside the SCC back to root.
            let mut queue = std::collections::VecDeque::new();
            let mut parent_map: HashMap<&str, &str> = HashMap::new();
            for &nxt in adj.get(root).map(Vec::as_slice).unwrap_or(&[]) {
                if !member.contains(nxt) {
                    continue;
                }
                if nxt == root {
                    cycles.push(vec![root.to_string(), root.to_string()]);
                    break;
                }
                if parent_map.insert(nxt, root).is_none() {
                    queue.push_back(nxt);
                }
            }
            let mut found = None;
            while let Some(curr) = queue.pop_front() {
                for &nxt in adj.get(curr).map(Vec::as_slice).unwrap_or(&[]) {
                    if !member.contains(nxt) {
                        continue;
                    }
                    if nxt == root {
                        found = Some(curr);
                        break;
                    }
                    if parent_map.insert(nxt, curr).is_none() {
                        queue.push_back(nxt);
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            if let Some(end) = found {
                let mut path = vec![root.to_string()];
                let mut rev = Vec::new();
                let mut cur = end;
                while cur != root {
                    rev.push(cur.to_string());
                    cur = parent_map[cur];
                }
                rev.reverse();
                path.extend(rev);
                path.push(root.to_string());
                cycles.push(path);
            }
        }
        cycles.sort();
        cycles.dedup();
        cycles
    }

    /// Transitive blast radius for a symbol or repository file up to `max_depth` hops.
    pub fn find_impact(&self, target: &str, max_depth: usize) -> ImpactReport {
        let depth_cap = max_depth.clamp(1, 6);
        let norm = normalize_rel(target);
        let is_file = self.files.contains_key(&norm);
        let defs: Vec<Symbol> = if is_file {
            self.files
                .get(&norm)
                .map(|f| f.facts.symbols.clone())
                .unwrap_or_default()
        } else {
            self.definitions(target).into_iter().cloned().collect()
        };

        let mut file_depths: BTreeMap<String, (usize, String)> = BTreeMap::new();
        let mut file_queue: std::collections::VecDeque<(String, usize)> =
            std::collections::VecDeque::new();
        if is_file {
            file_queue.push_back((norm.clone(), 0));
        } else {
            for d in &defs {
                file_queue.push_back((d.file.to_string(), 0));
            }
        }

        // BFS over file importers.
        let mut seen_files: HashSet<String> = HashSet::new();
        while let Some((file, depth)) = file_queue.pop_front() {
            if !seen_files.insert(file.clone()) || depth >= depth_cap {
                continue;
            }
            for hit in self.find_importers(&file) {
                let imp_file = hit.import.from_file.to_string();
                let next_depth = depth + 1;
                file_depths
                    .entry(imp_file.clone())
                    .or_insert_with(|| (next_depth, format!("imports {file}")));
                if !seen_files.contains(&imp_file) && next_depth < depth_cap {
                    file_queue.push_back((imp_file, next_depth));
                }
            }
        }

        // BFS over symbol callers.
        let mut impacted_callers = Vec::new();
        let mut seen_callers: HashSet<(String, String, usize)> = HashSet::new();
        let mut sym_queue: std::collections::VecDeque<(String, usize)> =
            std::collections::VecDeque::new();
        if !is_file {
            sym_queue.push_back((target.trim().to_string(), 0));
        } else {
            for d in defs.iter().filter(|d| d.kind.is_callable()).take(20) {
                sym_queue.push_back((d.qualified_name(), 0));
            }
        }
        let mut expanded_syms: HashSet<String> = HashSet::new();
        while let Some((sym, depth)) = sym_queue.pop_front() {
            if !expanded_syms.insert(sym.clone()) || depth >= depth_cap {
                continue;
            }
            for (edge, _) in self.find_callers(&sym) {
                let next_depth = depth + 1;
                let caller_file = edge.from_file.to_string();
                file_depths
                    .entry(caller_file.clone())
                    .or_insert_with(|| (next_depth, format!("calls {sym}")));
                if seen_callers.insert((edge.caller.clone(), caller_file.clone(), edge.line)) {
                    impacted_callers.push(ImpactedCaller {
                        caller: edge.caller.clone(),
                        file: caller_file,
                        line: edge.line,
                        depth: next_depth,
                    });
                }
                if next_depth < depth_cap && edge.caller != "<module>" {
                    sym_queue.push_back((edge.caller.clone(), next_depth));
                }
            }
        }

        let mut impacted_files: Vec<ImpactedFile> = file_depths
            .into_iter()
            .filter(|(f, _)| !is_file || f != &norm)
            .map(|(file, (depth, via))| ImpactedFile { file, depth, via })
            .collect();
        impacted_files.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.file.cmp(&b.file)));
        impacted_callers.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });

        let impacted_set: HashSet<&str> = impacted_files
            .iter()
            .map(|f| f.file.as_str())
            .chain(is_file.then_some(norm.as_str()))
            .chain(defs.iter().map(|d| &*d.file))
            .collect();
        let affected_routes: Vec<Route> = self
            .routes()
            .filter(|r| impacted_set.contains(&*r.file))
            .cloned()
            .collect();

        ImpactReport {
            target: if is_file { norm } else { target.to_string() },
            is_file,
            max_depth: depth_cap,
            definitions: defs,
            impacted_files,
            impacted_callers,
            affected_routes,
        }
    }

    /// Directory-level summary and most-imported hub files across the repository.
    pub fn repo_overview(&self, max_dirs: usize) -> RepoOverview {
        let stats = self.stats();
        let mut dir_counts: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
        for (rel, file) in &self.files {
            let dir = match rel.split_once('/') {
                Some((top, rest)) => match rest.split_once('/') {
                    Some((sub, _)) => format!("{top}/{sub}"),
                    None => top.to_string(),
                },
                None => ".".to_string(),
            };
            let entry = dir_counts.entry(dir).or_default();
            entry.0 += 1;
            entry.1 += file.facts.symbols.len();
            entry.2 += file.facts.routes.len();
        }
        let mut directories: Vec<DirectorySummary> = dir_counts
            .into_iter()
            .map(|(path, (files, symbols, routes))| DirectorySummary {
                path,
                files,
                symbols,
                routes,
            })
            .collect();
        directories.sort_by(|a, b| {
            b.files
                .cmp(&a.files)
                .then_with(|| b.symbols.cmp(&a.symbols))
                .then_with(|| a.path.cmp(&b.path))
        });
        directories.truncate(max_dirs.max(1));

        let mut importer_counts: Vec<HubFile> = self
            .resolved_importers_map()
            .iter()
            .filter(|(k, _)| self.files.contains_key(&***k))
            .map(|(file, locs)| HubFile {
                file: file.to_string(),
                importers: locs.len(),
            })
            .collect();
        importer_counts.sort_by(|a, b| {
            b.importers
                .cmp(&a.importers)
                .then_with(|| a.file.cmp(&b.file))
        });
        importer_counts.truncate(10);

        RepoOverview {
            stats,
            directories,
            top_hubs: importer_counts,
        }
    }
}

/// The definitions a call edge plausibly targets, judged by its receiver:
/// `self`/`this` calls resolve to methods of the caller's own type,
/// `Type::f` to members of `Type`, `new X` to classes, `module.f` /
/// `crate::m::f` to functions in a file or directory named like the module,
/// value receivers to methods, and unqualified calls to free functions
/// (plus constructors and methods of the caller's type).
pub fn call_targets<'g>(edge: &CallEdge, candidates: &[&'g Symbol]) -> Vec<&'g Symbol> {
    let container = split_qualified(&edge.caller).0.map(last_segment);
    fn parent_last(s: &Symbol) -> Option<&str> {
        s.parent.as_deref().map(last_segment)
    }
    let is_type = |k: SymbolKind| matches!(k, SymbolKind::Class | SymbolKind::Struct);
    let in_module = |s: &Symbol, module: &str| {
        let (dir, file) = s.file.rsplit_once('/').unwrap_or(("", &s.file));
        let stem = file.split('.').next().unwrap_or(file);
        let dir_name = dir.rsplit('/').next().unwrap_or(dir);
        stem == module || dir_name == module || parent_last(s) == Some(module)
    };
    candidates
        .iter()
        .copied()
        .filter(|s| s.name == edge.callee)
        .filter(|s| match edge.qualifier.as_deref() {
            None => {
                (s.kind == SymbolKind::Function && s.parent.is_none())
                    || is_type(s.kind)
                    || (s.kind == SymbolKind::Method
                        && container.is_some()
                        && parent_last(s) == container)
            }
            // `super.f()`: an inherited method, i.e. one not on the caller's type.
            Some("super") => s.kind == SymbolKind::Method && parent_last(s) != container,
            Some("self" | "Self" | "this" | "cls") => {
                s.kind == SymbolKind::Method && container.is_some() && parent_last(s) == container
            }
            Some("new") => is_type(s.kind),
            Some(q) => {
                let seg = last_segment(q);
                let root = q.split(['.', ':', '(', '[']).next().unwrap_or(q);
                if seg.chars().next().is_some_and(char::is_uppercase) {
                    s.kind.is_callable() && parent_last(s) == Some(seg)
                } else if root.chars().next().is_some_and(char::is_uppercase) {
                    // `Type.field.method()`: receiver type unknown.
                    s.kind == SymbolKind::Method
                } else {
                    s.kind == SymbolKind::Method
                        || (s.kind == SymbolKind::Function && in_module(s, seg))
                }
            }
        })
        .collect()
}

fn classify_call(edge: &CallEdge, qualifier: &str) -> Option<CallMatch> {
    let wanted = last_segment(qualifier);
    let Some(q) = edge.qualifier.as_deref() else {
        // Unqualified call: a free function, or a method called implicitly.
        return Some(CallMatch::Possible);
    };
    if last_segment(q) == wanted {
        return Some(CallMatch::Exact);
    }
    if q == "super" {
        // The parent type is unknown here.
        return Some(CallMatch::Possible);
    }
    if matches!(q, "self" | "Self" | "this" | "cls") {
        let container = split_qualified(&edge.caller).0.map(last_segment);
        return (container == Some(wanted)).then_some(CallMatch::Exact);
    }
    if q == "new" {
        return None;
    }
    let root = q.split(['.', ':', '(', '[']).next().unwrap_or(q);
    let type_like = root.chars().next().is_some_and(char::is_uppercase) || q.contains("::");
    if type_like {
        None
    } else {
        Some(CallMatch::Possible)
    }
}

/// Scoring for symbol search (higher is better); `None` means no match.
///
/// Every tier is allocation free: this runs once per candidate symbol, so a
/// single `to_lowercase()` here is one allocation per symbol per query.
fn match_score(hay: &str, needle: &str) -> Option<u32> {
    if hay == needle {
        return Some(100);
    }
    if eq_fold(hay, needle) {
        return Some(90);
    }
    // `hay` ends with `::needle` — a member matched by its own name.
    if hay.len() > needle.len() + 2
        && hay.ends_with(needle)
        && hay[..hay.len() - needle.len()].ends_with("::")
    {
        return Some(85);
    }
    if starts_with_fold(hay, needle) {
        return Some(70);
    }
    if contains_fold(hay, needle) {
        return Some(50);
    }
    // Subsequence ("gso" → "get_symbol_outline"), anchored at the first char.
    if subsequence_fold(hay, needle) {
        return Some(20);
    }
    None
}

/// Case-folded characters of `s`, without allocating.
fn fold_chars(s: &str) -> impl Iterator<Item = char> + Clone + '_ {
    s.chars().flat_map(char::to_lowercase)
}

/// Case-insensitive equality.
fn eq_fold(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    fold_chars(a).eq(fold_chars(b))
}

/// Case-insensitive `starts_with`.
fn starts_with_fold(hay: &str, needle: &str) -> bool {
    if hay.is_ascii() && needle.is_ascii() {
        return hay.len() >= needle.len()
            && hay.as_bytes()[..needle.len()].eq_ignore_ascii_case(needle.as_bytes());
    }
    let mut hay = fold_chars(hay);
    for n in fold_chars(needle) {
        match hay.next() {
            Some(c) if c == n => {}
            _ => return false,
        }
    }
    true
}

/// Case-insensitive `contains`.
fn contains_fold(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle.is_ascii() {
        let (h, n) = (hay.as_bytes(), needle.as_bytes());
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    // Non-ASCII identifiers are rare enough to fold eagerly.
    let h: Vec<char> = fold_chars(hay).collect();
    let n: Vec<char> = fold_chars(needle).collect();
    h.len() >= n.len() && h.windows(n.len()).any(|w| w == n.as_slice())
}

/// Case-insensitive subsequence, anchored at the first character.
fn subsequence_fold(hay: &str, needle: &str) -> bool {
    let mut chars = fold_chars(hay);
    let mut first = true;
    for n in fold_chars(needle) {
        loop {
            match chars.next() {
                Some(c) if c == n => break,
                Some(_) if first => return false,
                Some(_) => continue,
                None => return false,
            }
        }
        first = false;
    }
    true
}

/// Append `name` with `::`, `.`, `#` and `->` all written as `::`.
fn push_normalized(out: &mut String, name: &str) {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b':' if bytes.get(i + 1) == Some(&b':') => {
                out.push_str("::");
                i += 2;
            }
            b'-' if bytes.get(i + 1) == Some(&b'>') => {
                out.push_str("::");
                i += 2;
            }
            b'.' | b'#' => {
                out.push_str("::");
                i += 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(bytes[i], b'.' | b'#')
                    && !(bytes[i] == b':' && bytes.get(i + 1) == Some(&b':'))
                    && !(bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'>'))
                {
                    i += 1;
                }
                out.push_str(&name[start..i]);
            }
        }
    }
}

/// Is `path` inside directory (or equal to file) `prefix`, on a segment
/// boundary? (`src/api` covers `src/api/x.rs`, not `src/api_v2/x.rs`.)
pub fn path_has_prefix(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    prefix.is_empty()
        || path == prefix
        || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// Normalise `a.b`, `a::b`, `a#b`, `a->b` to `a::b`.
pub fn normalize_qualified(name: &str) -> String {
    name.trim().replace("->", "::").replace(['.', '#'], "::")
}

/// Split `Type::method` / `obj.method` into (qualifier, name).
///
/// One reverse pass: this runs per call edge in the hot query paths, where
/// three separate `rfind`s meant three passes over every caller name.
pub fn split_qualified(name: &str) -> (Option<&str>, &str) {
    let name = name.trim();
    let bytes = name.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        // The rightmost separator wins, and a separator at either end means
        // the name is not qualified.
        let cut = match bytes[i] {
            b'.' | b'#' => i,
            b':' if i > 0 && bytes[i - 1] == b':' => i - 1,
            _ => continue,
        };
        return if cut > 0 && i + 1 < bytes.len() {
            (Some(&name[..cut]), &name[i + 1..])
        } else {
            (None, name)
        };
    }
    (None, name)
}

fn last_segment(path: &str) -> &str {
    split_qualified(path).1
}

/// Does module `pattern` cover `path` on a segment boundary?
/// `crate::db` covers `crate::db` and `crate::db::pool` but not `crate::dbx`;
/// `react` covers `react/jsx-runtime`; `os` covers `os.path`.
pub fn module_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if path == pattern {
        return true;
    }
    match path.strip_prefix(pattern) {
        Some(rest) => {
            pattern.ends_with(['/', ':', '.'])
                || rest.starts_with("::")
                || rest.starts_with('.')
                || rest.starts_with('/')
        }
        None => false,
    }
}

/// Module path of a Rust file inside its crate (`src/a/b.rs` → `[a, b]`,
/// `src/a/mod.rs` → `[a]`, `src/lib.rs` → `[]`).
fn rust_module_segments(file: &str) -> Option<Vec<String>> {
    let src = rust_crate_src(file)?;
    let rel = file.get(src.len() + 1..)?.strip_suffix(".rs")?;
    let mut segs: Vec<String> = rel.split('/').map(str::to_string).collect();
    match segs.last().map(String::as_str) {
        Some("mod") => {
            segs.pop();
        }
        Some("lib" | "main") if segs.len() == 1 => {
            segs.pop();
        }
        _ => {}
    }
    Some(segs)
}

/// `self::x` / `super::x` (relative to `file`) → `crate::…::x`.
fn rust_absolute_path(file: &str, path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split("::").collect();
    if !matches!(segs.first(), Some(&"self") | Some(&"super")) {
        return None;
    }
    let mut module = rust_module_segments(file)?;
    let mut rest = segs.as_slice();
    if rest.first() == Some(&"self") {
        rest = &rest[1..];
    }
    while rest.first() == Some(&"super") {
        module.pop()?;
        rest = &rest[1..];
    }
    let mut out = vec!["crate".to_string()];
    out.extend(module);
    out.extend(rest.iter().map(|s| s.to_string()));
    Some(out.join("::"))
}

/// Python relative module (`..db`) from `file` → dotted package path.
fn python_absolute_module(file: &str, module: &str) -> Option<String> {
    let dots = module.chars().take_while(|c| *c == '.').count();
    if dots == 0 {
        return None;
    }
    let mut package: Vec<&str> = parent_dir(file)
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for _ in 1..dots {
        package.pop()?;
    }
    let rest = &module[dots..];
    if !rest.is_empty() {
        package.extend(rest.split('.'));
    }
    Some(package.join("."))
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn join_path(dir: &str, rest: &str) -> String {
    match (dir.is_empty(), rest.is_empty()) {
        (true, _) => rest.to_string(),
        (_, true) => dir.to_string(),
        _ => format!("{dir}/{rest}"),
    }
}

/// Resolve `spec` (containing `.`/`..` segments) against `dir`; `None` when it
/// escapes the repository root.
fn resolve_relative(dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

// ── Import resolution ──────────────────────────────────────────────────────────

/// Maps imports to repository files. Go packages resolve to directories
/// (with a trailing `/`).
pub struct Resolver<'g> {
    graph: &'g StructuralGraph,
    by_basename: OnceLock<HashMap<&'g str, Vec<&'g str>>>,
}

impl<'g> Resolver<'g> {
    pub fn new(graph: &'g StructuralGraph) -> Self {
        Resolver {
            graph,
            by_basename: OnceLock::new(),
        }
    }

    fn exists(&self, path: &str) -> bool {
        self.graph.files.contains_key(path)
    }

    fn first_existing(&self, candidates: impl IntoIterator<Item = String>) -> Option<String> {
        candidates.into_iter().find(|c| self.exists(c))
    }

    pub fn resolve(&self, imp: &Import) -> Option<String> {
        match Lang::from_path(&imp.from_file)? {
            Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
                self.resolve_es(&imp.from_file, &imp.to_module)
            }
            Lang::Python => self.resolve_python(&imp.from_file, &imp.to_module, &imp.names),
            Lang::Rust => self.resolve_rust(&imp.from_file, imp),
            Lang::Go => self.resolve_go(&imp.to_module),
            Lang::Java => self.resolve_java(&imp.to_module),
            Lang::C | Lang::Cpp => self.resolve_c(&imp.from_file, &imp.to_module),
            Lang::CSharp => self.resolve_dotted(&imp.to_module, &["cs"]),
            Lang::Ruby => self.resolve_ruby(&imp.from_file, &imp.to_module),
            Lang::Php => self.resolve_php(&imp.from_file, &imp.to_module),
            Lang::Kotlin => self.resolve_dotted(&imp.to_module, &["kt", "kts"]),
            Lang::Scala => self.resolve_dotted(&imp.to_module, &["scala"]),
            // Swift imports name a module, never a file in the repository.
            Lang::Swift => None,
            Lang::Dart => self.resolve_dart(&imp.from_file, &imp.to_module),
            Lang::Elixir => self.resolve_elixir(&imp.to_module),
            Lang::Lua => self.resolve_lua(&imp.from_file, &imp.to_module),
            Lang::Terraform => None,
        }
    }

    fn resolve_es(&self, from: &str, spec: &str) -> Option<String> {
        const EXTS: &[&str] = &["ts", "tsx", "d.ts", "mts", "cts", "js", "jsx", "mjs", "cjs"];
        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            let base = resolve_relative(parent_dir(from), spec)?;
            return self.resolve_es_base(&base, EXTS);
        }
        // Conventional path aliases: `@/x` and `~/x` → `src/x` (or `x`).
        let rest = spec
            .strip_prefix("@/")
            .or_else(|| spec.strip_prefix("~/"))?;
        self.resolve_es_base(&format!("src/{rest}"), EXTS)
            .or_else(|| self.resolve_es_base(rest, EXTS))
    }

    fn resolve_es_base(&self, base: &str, exts: &[&str]) -> Option<String> {
        if self.exists(base) {
            return Some(base.to_string());
        }
        // TS ESM style: `./util.js` refers to `util.ts`.
        for (js, ts_variants) in [
            (".js", &["ts", "tsx"][..]),
            (".jsx", &["tsx"][..]),
            (".mjs", &["mts"][..]),
            (".cjs", &["cts"][..]),
        ] {
            if let Some(stem) = base.strip_suffix(js) {
                if let Some(found) =
                    self.first_existing(ts_variants.iter().map(|e| format!("{stem}.{e}")))
                {
                    return Some(found);
                }
            }
        }
        self.first_existing(exts.iter().map(|e| format!("{base}.{e}")))
            .or_else(|| self.first_existing(exts.iter().map(|e| format!("{base}/index.{e}"))))
    }

    fn resolve_python(&self, from: &str, module: &str, names: &[String]) -> Option<String> {
        let dots = module.chars().take_while(|c| *c == '.').count();
        let rest = &module[dots..];
        let path = rest.replace('.', "/");
        let module_candidates = |base: &str| {
            vec![
                format!("{base}.py"),
                format!("{base}/__init__.py"),
                format!("{base}.pyi"),
                format!("{base}/__init__.pyi"),
            ]
        };
        if dots > 0 {
            let mut dir = parent_dir(from).to_string();
            for _ in 1..dots {
                dir = parent_dir(&dir).to_string();
            }
            if path.is_empty() {
                // `from . import sibling` — the names may be submodules.
                for name in names {
                    if let Some(found) =
                        self.first_existing(module_candidates(&join_path(&dir, name)))
                    {
                        return Some(found);
                    }
                }
                return self.first_existing([join_path(&dir, "__init__.py")]);
            }
            return self.first_existing(module_candidates(&join_path(&dir, &path)));
        }
        if path.is_empty() {
            return None;
        }
        self.first_existing(module_candidates(&path))
            .or_else(|| self.first_existing(module_candidates(&format!("src/{path}"))))
    }

    fn resolve_rust(&self, from: &str, imp: &Import) -> Option<String> {
        // Try the most specific path first so `use crate::a::{b}` can resolve
        // to `a/b.rs` when `b` is a module.
        let mut paths = imp.full_paths();
        paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
        paths
            .into_iter()
            .find_map(|p| self.resolve_rust_path(from, &p))
    }

    fn resolve_rust_path(&self, from: &str, path: &str) -> Option<String> {
        let segs: Vec<&str> = path
            .split("::")
            .filter(|s| !s.is_empty() && *s != "*")
            .collect();
        let (base, rest): (String, &[&str]) = match segs.first().copied() {
            Some("crate") => (rust_crate_src(from)?, &segs[1..]),
            Some("self") => (rust_module_dir(from), &segs[1..]),
            Some("super") => {
                let mut dir = rust_module_dir(from);
                let mut i = 0;
                while segs.get(i) == Some(&"super") {
                    dir = parent_dir(&dir).to_string();
                    i += 1;
                }
                (dir, &segs[i..])
            }
            _ => return None,
        };
        for n in (1..=rest.len()).rev() {
            let p = join_path(&base, &rest[..n].join("/"));
            if let Some(found) = self.first_existing([format!("{p}.rs"), format!("{p}/mod.rs")]) {
                return Some(found);
            }
        }
        // Items defined directly in the crate root.
        if segs.first() == Some(&"crate") {
            return self.first_existing([join_path(&base, "lib.rs"), join_path(&base, "main.rs")]);
        }
        None
    }

    fn resolve_go(&self, spec: &str) -> Option<String> {
        for (dir, module) in &self.graph.go_modules {
            let rest = if spec == module {
                ""
            } else if let Some(rest) = spec
                .strip_prefix(module.as_str())
                .and_then(|r| r.strip_prefix('/'))
            {
                rest
            } else {
                continue;
            };
            let pkg = join_path(dir, rest);
            let prefix = if pkg.is_empty() {
                String::new()
            } else {
                format!("{pkg}/")
            };
            let has_go_file = self
                .graph
                .files
                .range(prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&prefix))
                .any(|(k, _)| !k[prefix.len()..].contains('/') && k.ends_with(".go"));
            if has_go_file {
                return Some(prefix);
            }
        }
        None
    }

    fn resolve_java(&self, spec: &str) -> Option<String> {
        self.resolve_dotted(spec, &["java"])
    }

    /// Every file indexed by its base name, for languages whose imports name a
    /// namespace rather than a path.
    fn basenames(&self) -> &HashMap<&'g str, Vec<&'g str>> {
        self.by_basename.get_or_init(|| {
            let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
            for path in self.graph.files.keys() {
                let base = path.rsplit('/').next().unwrap_or(path);
                map.entry(base).or_default().push(path.as_str());
            }
            map
        })
    }

    /// Map a dotted namespace path (`com.x.Foo`, `App.Data.User`) to the file
    /// declaring it, by matching the tail of the path against real paths.
    ///
    /// The source root (`src/main/java`, `lib`, …) does not have to be known,
    /// and leading namespace segments are dropped one at a time because a root
    /// namespace is often a project name rather than a directory. Matching on
    /// the bare file name is the last resort and only counts when it is
    /// unambiguous.
    fn resolve_dotted(&self, spec: &str, exts: &[&str]) -> Option<String> {
        let spec = spec.trim();
        if spec.is_empty() || spec.ends_with('*') {
            return None;
        }
        let index = self.basenames();
        let segs: Vec<&str> = spec.split('.').filter(|s| !s.is_empty()).collect();
        // `com.x.Foo`, or a member import naming `com.x.Foo.member`.
        for take in [segs.len(), segs.len().saturating_sub(1)] {
            if take == 0 {
                continue;
            }
            let parts = &segs[..take];
            for ext in exts {
                let base = format!("{}.{ext}", parts[take - 1]);
                let Some(candidates) = index.get(base.as_str()) else {
                    continue;
                };
                for skip in 0..parts.len() {
                    let path = format!("{}.{ext}", parts[skip..].join("/"));
                    let bare = skip + 1 == parts.len();
                    if bare && candidates.len() > 1 {
                        break;
                    }
                    if let Some(found) = candidates
                        .iter()
                        .find(|c| **c == path || c.ends_with(&format!("/{path}")))
                    {
                        return Some(found.to_string());
                    }
                }
            }
        }
        None
    }

    /// `require_relative "../lib/util"` resolves against the requiring file;
    /// `require "app/models/user"` against the load paths a project uses.
    fn resolve_ruby(&self, from: &str, spec: &str) -> Option<String> {
        if spec.is_empty() {
            return None;
        }
        let spec = spec.trim_end_matches(".rb");
        let relative = resolve_relative(parent_dir(from), spec);
        let bases = relative.into_iter().chain([
            spec.to_string(),
            format!("lib/{spec}"),
            format!("app/{spec}"),
            format!("app/models/{spec}"),
            format!("test/{spec}"),
            format!("spec/{spec}"),
        ]);
        self.first_existing(bases.flat_map(|base| {
            [
                format!("{base}.rb"),
                format!("{base}/{}.rb", base.rsplit('/').next().unwrap_or(&base)),
            ]
        }))
    }

    /// `use App\Models\User` follows the PSR-4 convention: the namespace maps
    /// to a directory under a source root. A `require` names a path instead.
    fn resolve_php(&self, from: &str, spec: &str) -> Option<String> {
        if spec.is_empty() {
            return None;
        }
        if spec.ends_with(".php") {
            let relative = resolve_relative(parent_dir(from), spec);
            return self.first_existing(
                relative
                    .into_iter()
                    .chain([spec.to_string(), join_path(parent_dir(from), spec)]),
            );
        }
        self.resolve_dotted(&spec.replace('\\', "."), &["php"])
    }

    /// `package:app/models/user.dart` lives under `lib/`; a relative URI
    /// resolves against the importing file.
    fn resolve_dart(&self, from: &str, spec: &str) -> Option<String> {
        if let Some(rest) = spec.strip_prefix("package:") {
            // `package:<name>/<path>` maps to `<name>`'s lib directory, which
            // in this repository is either `lib/` or a package subdirectory.
            let (package, path) = rest.split_once('/')?;
            return self.first_existing([
                format!("lib/{path}"),
                format!("{package}/lib/{path}"),
                format!("packages/{package}/lib/{path}"),
                path.to_string(),
            ]);
        }
        if spec.starts_with("dart:") {
            return None;
        }
        let relative = resolve_relative(parent_dir(from), spec);
        self.first_existing(
            relative
                .into_iter()
                .chain([spec.to_string(), format!("lib/{spec}")]),
        )
    }

    /// `App.Accounts.User` → `lib/app/accounts/user.ex`, plus the `test/` and
    /// `apps/*/lib` layouts an umbrella project uses.
    fn resolve_elixir(&self, module: &str) -> Option<String> {
        if module.is_empty() {
            return None;
        }
        let path = elixir_module_path(module);
        let candidates = [
            format!("lib/{path}.ex"),
            format!("lib/{path}.exs"),
            format!("{path}.ex"),
            format!("test/{path}.exs"),
        ];
        if let Some(found) = self.first_existing(candidates) {
            return Some(found);
        }
        // Umbrella apps nest another lib directory under apps/<app>.
        let suffix = format!("/lib/{path}.ex");
        self.graph
            .files
            .keys()
            .find(|candidate| candidate.ends_with(&suffix))
            .map(|candidate| candidate.to_string())
    }

    /// `require("lib.util")` and `require("lib/util")` both name `lib/util.lua`.
    fn resolve_lua(&self, from: &str, spec: &str) -> Option<String> {
        if spec.is_empty() {
            return None;
        }
        let path = spec.replace('.', "/");
        self.first_existing([
            format!("{path}.lua"),
            format!("{path}/init.lua"),
            join_path(parent_dir(from), &format!("{path}.lua")),
            format!("lua/{path}.lua"),
            format!("src/{path}.lua"),
        ])
    }

    /// `#include "a/b.h"`: relative to the including file first, then the
    /// repository root and the usual include roots.
    fn resolve_c(&self, from: &str, spec: &str) -> Option<String> {
        if spec.is_empty() {
            return None;
        }
        let relative = if spec.starts_with("./") || spec.starts_with("../") {
            resolve_relative(parent_dir(from), spec)
        } else {
            Some(join_path(parent_dir(from), spec))
        };
        self.first_existing(relative.into_iter().chain([
            spec.to_string(),
            format!("include/{spec}"),
            format!("src/{spec}"),
            format!("lib/{spec}"),
        ]))
    }
}

/// The `src` directory that owns a Rust file (`crates/x/src/a.rs` → `crates/x/src`).
fn rust_crate_src(from: &str) -> Option<String> {
    let parts: Vec<&str> = from.split('/').collect();
    let idx = parts[..parts.len().saturating_sub(1)]
        .iter()
        .rposition(|p| *p == "src")?;
    Some(parts[..=idx].join("/"))
}

/// Directory holding a Rust module's children (`src/a/b.rs` → `src/a/b`,
/// `src/a/mod.rs` → `src/a`).
fn rust_module_dir(from: &str) -> String {
    let (dir, file) = from.rsplit_once('/').unwrap_or(("", from));
    match file {
        "mod.rs" | "lib.rs" | "main.rs" => dir.to_string(),
        _ => join_path(dir, file.trim_end_matches(".rs")),
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn sym<'f>(facts: &'f FileFacts, name: &str) -> &'f Symbol {
        facts
            .symbols
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("symbol {name} not found in {:#?}", facts.symbols))
    }

    fn has_call(facts: &FileFacts, caller: &str, callee: &str) -> bool {
        facts
            .call_edges
            .iter()
            .any(|e| e.caller == caller && e.callee == callee)
    }

    // ── Rust ──

    #[test]
    fn rust_items_with_kinds_parents_and_visibility() {
        let code = r#"
pub struct User { name: String }
enum Private { A }
pub trait Repository { fn get(&self) -> u8; fn with_default(&self) {} }
impl User { pub fn new() -> Self { User::default() } fn secret(&self) {} }
pub const LIMIT: usize = 10;
pub type Id = u64;
mod inner { pub fn nested() {} }
#[macro_export]
macro_rules! shout { () => {} }
"#;
        let facts = extract_file("src/lib.rs", code);
        assert_eq!(sym(&facts, "User").kind, SymbolKind::Struct);
        assert!(sym(&facts, "User").exported);
        assert_eq!(sym(&facts, "Private").kind, SymbolKind::Enum);
        assert!(!sym(&facts, "Private").exported);
        assert_eq!(sym(&facts, "Repository").kind, SymbolKind::Trait);
        let get = sym(&facts, "get");
        assert_eq!(get.kind, SymbolKind::Method);
        assert_eq!(get.parent.as_deref(), Some("Repository"));
        assert!(get.exported, "trait methods are as public as the trait");
        let new = sym(&facts, "new");
        assert_eq!(new.kind, SymbolKind::Method);
        assert_eq!(new.parent.as_deref(), Some("User"));
        assert_eq!(new.qualified_name(), "User::new");
        assert!(new.exported);
        assert!(!sym(&facts, "secret").exported);
        assert_eq!(sym(&facts, "LIMIT").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "Id").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "inner").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "nested").parent.as_deref(), Some("inner"));
        assert_eq!(sym(&facts, "nested").kind, SymbolKind::Function);
        assert!(sym(&facts, "shout").exported);
        assert!(facts
            .symbols
            .iter()
            .all(|s| s.observation_source == ObservationSource::Ast));
    }

    #[test]
    fn rust_signature_and_span() {
        let code = "pub async fn handle(\n    req: Request,\n) -> Response {\n    todo!()\n}\n";
        let facts = extract_file("src/main.rs", code);
        let f = sym(&facts, "handle");
        assert_eq!(
            f.signature,
            "pub async fn handle( req: Request, ) -> Response"
        );
        assert_eq!(f.line, 1);
        assert_eq!(f.end_line, 5);
    }

    #[test]
    fn rust_use_trees_are_flattened() {
        let code = "use crate::model::User;\nuse std::{io::{self, Read}, path::Path as P};\nuse crate::db::*;\npub use foo::bar;\n";
        let facts = extract_file("src/lib.rs", code);
        assert_eq!(facts.imports.len(), 4);
        assert_eq!(facts.imports[0].to_module, "crate::model::User");
        assert_eq!(facts.imports[0].line, 1);
        let std_import = &facts.imports[1];
        assert_eq!(std_import.to_module, "std");
        let paths = std_import.full_paths();
        assert!(paths.contains(&"std::io".to_string()), "{paths:?}");
        assert!(paths.contains(&"std::io::Read".to_string()));
        assert!(paths.contains(&"std::path::Path".to_string()));
        assert_eq!(facts.imports[2].to_module, "crate::db");
        assert_eq!(facts.imports[2].names, vec!["*"]);
        assert_eq!(facts.imports[3].to_module, "foo::bar");
    }

    #[test]
    fn rust_call_edges_cover_functions_methods_and_paths() {
        let code = r#"
fn helper() {}
pub fn process() { helper(); crate::util::run::<u8>(); }
struct S;
impl S {
    fn go(&self) { self.step(); Self::build(); }
}
"#;
        let facts = extract_file("src/lib.rs", code);
        assert!(has_call(&facts, "process", "helper"));
        let run = facts.call_edges.iter().find(|e| e.callee == "run").unwrap();
        assert_eq!(run.qualifier.as_deref(), Some("crate::util"));
        assert_eq!(run.line, 3);
        assert!(has_call(&facts, "S::go", "step"));
        assert!(has_call(&facts, "S::go", "build"));
    }

    #[test]
    fn rust_parse_errors_are_tolerated() {
        let facts = extract_file("src/broken.rs", "pub fn ok() {}\npub fn broken( {\n");
        assert!(facts.has_parse_errors);
        assert!(facts.symbols.iter().any(|s| s.name == "ok"));
    }

    #[test]
    fn rust_methods_inside_impl_are_not_top_level_functions() {
        let facts = extract_file(
            "src/lib.rs",
            "pub struct Foo;\nimpl Foo { pub fn method(&self) {} }\n",
        );
        assert!(facts
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Function)
            .all(|s| s.name != "method"));
        assert_eq!(sym(&facts, "method").kind, SymbolKind::Method);
    }

    #[test]
    fn axum_and_actix_routes() {
        let code = r#"
let app = Router::new()
    .route("/users", get(list_users).post(create_user))
    .route("/users/{id}", axum::routing::delete(handlers::remove));
#[get("/health")]
pub async fn health() -> &'static str { "ok" }
"#;
        let facts = extract_file("src/main.rs", code);
        let find = |m: &str, p: &str| facts.routes.iter().find(|r| r.method == m && r.path == p);
        assert_eq!(find("GET", "/users").unwrap().handler, "list_users");
        assert_eq!(find("POST", "/users").unwrap().handler, "create_user");
        assert_eq!(
            find("DELETE", "/users/{id}").unwrap().handler,
            "handlers::remove"
        );
        let health = find("GET", "/health").unwrap();
        assert_eq!(health.handler, "health");
        assert_eq!(health.line, 5);
    }

    // ── TypeScript / JavaScript ──

    #[test]
    fn ts_functions_classes_and_members() {
        let code = r#"
export function main() { helper(); new Foo(); }
function helper() {}
export const handler = async (req) => { await svc.run(); };
const Comp = () => null;
export class Service extends Base {
  private secret = 1;
  constructor() { super(); }
  async run(): Promise<void> { this.go(); }
  private hidden() {}
  onClick = () => { track(); };
}
export interface Repo { find(id: string): void }
export type Alias = string;
export enum Color { Red }
export const LIMIT = 5;
"#;
        let facts = extract_file("src/app.ts", code);
        assert_eq!(sym(&facts, "main").kind, SymbolKind::Function);
        assert!(sym(&facts, "main").exported);
        assert!(!sym(&facts, "helper").exported);
        assert_eq!(sym(&facts, "handler").kind, SymbolKind::Function);
        assert!(sym(&facts, "handler").exported);
        assert_eq!(sym(&facts, "Comp").kind, SymbolKind::Function);
        assert_eq!(sym(&facts, "Service").kind, SymbolKind::Class);
        let run = sym(&facts, "run");
        assert_eq!(run.kind, SymbolKind::Method);
        assert_eq!(run.qualified_name(), "Service.run");
        assert!(run.exported);
        assert!(!sym(&facts, "hidden").exported);
        assert_eq!(sym(&facts, "onClick").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "Repo").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "find").parent.as_deref(), Some("Repo"));
        assert_eq!(sym(&facts, "Alias").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "Color").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "LIMIT").kind, SymbolKind::Constant);

        assert!(has_call(&facts, "main", "helper"));
        assert!(has_call(&facts, "main", "Foo"));
        assert!(has_call(&facts, "handler", "run"));
        assert!(has_call(&facts, "Service.run", "go"));
        assert!(has_call(&facts, "Service.onClick", "track"));
    }

    #[test]
    fn ts_imports_reexports_and_require() {
        let code = r#"
import Def, { A, B as C } from './models';
import * as ns from "lib";
export { x } from './re';
const fs = require('fs');
const lazy = await import('./lazy');
"#;
        let facts = extract_file("src/index.ts", code);
        let find = |m: &str| facts.imports.iter().find(|i| i.to_module == m).unwrap();
        assert_eq!(find("./models").names, vec!["default", "A", "B"]);
        assert_eq!(find("lib").names, vec!["*"]);
        assert_eq!(find("./re").names, vec!["x"]);
        assert_eq!(find("fs").line, 5);
        assert!(facts.imports.iter().any(|i| i.to_module == "./lazy"));
        assert!(!facts.call_edges.iter().any(|e| e.callee == "require"));
    }

    #[test]
    fn js_and_tsx_parse() {
        let facts = extract_file(
            "web/app.jsx",
            "export default function App() { return <div onClick={() => go()} />; }\n",
        );
        assert_eq!(sym(&facts, "App").kind, SymbolKind::Function);
        assert!(has_call(&facts, "App", "go"));
        let facts = extract_file(
            "web/app.tsx",
            "export const App = (): JSX.Element => <main>{render()}</main>;\n",
        );
        assert!(has_call(&facts, "App", "render"));
    }

    #[test]
    fn express_nest_and_next_routes() {
        let facts = extract_file("src/app.ts", "app.get('/api/users', auth, listUsers)\nrouter.post(\"/login\", (req, res) => {})\napp.get('env')\n");
        assert!(facts
            .routes
            .iter()
            .any(|r| r.path == "/api/users" && r.method == "GET" && r.handler == "listUsers"));
        assert!(facts
            .routes
            .iter()
            .any(|r| r.path == "/login" && r.method == "POST"));
        assert_eq!(facts.routes.len(), 2, "settings getters are not routes");

        let nest = "@Controller('users')\nexport class UsersController {\n  @Get(':id')\n  findOne() {}\n  @Post()\n  async create() {}\n}\n";
        let facts = extract_file("src/users.controller.ts", nest);
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "GET" && r.path == "/users/:id" && r.handler == "findOne"));
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "POST" && r.path == "/users" && r.handler == "create"));

        let next =
            "export async function GET(req: Request) {}\nexport const POST = async () => {};\n";
        let facts = extract_file("src/app/api/(admin)/users/[id]/route.ts", next);
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "GET" && r.path == "/api/users/[id]"));
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "POST" && r.path == "/api/users/[id]"));
    }

    // ── Python ──

    #[test]
    fn python_symbols_including_decorated_and_methods() {
        let code = r#"
import os, sys
import numpy as np
from ..pkg.mod import A, B as C
from x import *
MAX_SIZE = 10
@app.get("/items")
async def get_items(q: int) -> list:
    return helper(q)
class Svc(Base):
    def m(self):
        self.go(); os.path.join("a")
    @staticmethod
    def _private(): pass
def outer():
    def inner(): pass
    inner()
"#;
        let facts = extract_file("app/main.py", code);
        let get_items = sym(&facts, "get_items");
        assert_eq!(get_items.kind, SymbolKind::Function);
        assert_eq!(get_items.line, 8);
        assert_eq!(sym(&facts, "Svc").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "m").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "m").qualified_name(), "Svc.m");
        assert!(!sym(&facts, "_private").exported);
        assert_eq!(sym(&facts, "MAX_SIZE").kind, SymbolKind::Constant);
        assert!(
            !facts.symbols.iter().any(|s| s.name == "inner"),
            "nested defs are not outline symbols"
        );

        let modules: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(modules, vec!["os", "sys", "numpy", "..pkg.mod", "x"]);
        assert_eq!(facts.imports[3].names, vec!["A", "B"]);
        assert_eq!(facts.imports[4].names, vec!["*"]);

        assert!(has_call(&facts, "get_items", "helper"));
        assert!(has_call(&facts, "Svc.m", "go"));
        let join = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "join")
            .unwrap();
        assert_eq!(join.qualifier.as_deref(), Some("os.path"));
        assert!(has_call(&facts, "outer", "inner"));
    }

    #[test]
    fn fastapi_flask_routes_with_async_handlers() {
        let code = r#"
@app.get("/items")
async def get_items():
    return []

@bp.route("/login", methods=["GET", "POST"])
@login_required
def login():
    pass
"#;
        let facts = extract_file("src/main.py", code);
        let items = facts.routes.iter().find(|r| r.path == "/items").unwrap();
        assert_eq!(items.method, "GET");
        assert_eq!(items.handler, "get_items");
        assert!(facts
            .routes
            .iter()
            .any(|r| r.path == "/login" && r.method == "GET" && r.handler == "login"));
        assert!(facts
            .routes
            .iter()
            .any(|r| r.path == "/login" && r.method == "POST"));
    }

    // ── Go ──

    #[test]
    fn go_grouped_imports_types_and_methods() {
        let code = r#"package main
import "fmt"
import (
	f "os"
	"github.com/x/y/pkg/foo"
)
type User struct { Name string }
type Repo interface { Get() }
type ID = int
const Max = 10
var unexported = 1
func (u *User) Save() error { fmt.Println("x"); u.helper(); return nil }
func Process[T any](t T) { foo.Do() }
"#;
        let facts = extract_file("main.go", code);
        let modules: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(modules, vec!["fmt", "os", "github.com/x/y/pkg/foo"]);
        assert_eq!(sym(&facts, "User").kind, SymbolKind::Struct);
        assert_eq!(sym(&facts, "Repo").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "Get").parent.as_deref(), Some("Repo"));
        assert_eq!(sym(&facts, "ID").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "Max").kind, SymbolKind::Constant);
        assert!(!sym(&facts, "unexported").exported);
        let save = sym(&facts, "Save");
        assert_eq!(save.kind, SymbolKind::Method);
        assert_eq!(save.parent.as_deref(), Some("User"));
        assert_eq!(sym(&facts, "Process").kind, SymbolKind::Function);
        assert!(has_call(&facts, "User.Save", "Println"));
        assert!(has_call(&facts, "Process", "Do"));
    }

    #[test]
    fn go_routes() {
        let code = "package main\nfunc main() {\n  http.HandleFunc(\"GET /items/{id}\", getItem)\n  r.POST(\"/users\", auth, createUser)\n}\n";
        let facts = extract_file("main.go", code);
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "GET" && r.path == "/items/{id}" && r.handler == "getItem"));
        assert!(facts
            .routes
            .iter()
            .any(|r| r.method == "POST" && r.path == "/users" && r.handler == "createUser"));
    }

    // ── Java ──

    #[test]
    fn java_types_methods_calls_and_spring_routes() {
        let code = r#"package com.x;
import java.util.List;
import static org.junit.Assert.*;
@RestController
@RequestMapping("/api")
public class Svc {
  public Svc() { super(); }
  @GetMapping("/users/{id}")
  public User get(int id) { return repo.find(id); }
  @PostMapping(value = "/users")
  void post() { helper(); new Foo<Bar>(); }
  @RequestMapping(path = "/legacy", method = RequestMethod.PUT)
  public void legacy() {}
  interface Inner { void m(); }
  record R(int a) {}
}
"#;
        let facts = extract_file("src/main/java/com/x/Svc.java", code);
        let modules: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(modules, vec!["java.util.List", "org.junit.Assert.*"]);
        assert_eq!(sym(&facts, "Svc").kind, SymbolKind::Class);
        assert!(sym(&facts, "Svc").exported);
        assert_eq!(sym(&facts, "get").qualified_name(), "Svc.get");
        assert!(!sym(&facts, "post").exported);
        assert_eq!(sym(&facts, "Inner").kind, SymbolKind::Interface);
        assert!(sym(&facts, "m").exported, "interface members are public");
        assert_eq!(sym(&facts, "R").kind, SymbolKind::Class);
        assert!(has_call(&facts, "Svc.get", "find"));
        assert!(has_call(&facts, "Svc.post", "Foo"));
        let route = |m: &str, p: &str| facts.routes.iter().find(|r| r.method == m && r.path == p);
        assert_eq!(route("GET", "/api/users/{id}").unwrap().handler, "Svc.get");
        assert!(route("POST", "/api/users").is_some());
        assert!(route("PUT", "/api/legacy").is_some());
    }

    // ── PHP ──

    #[test]
    fn php_namespaces_classes_members_and_uses() {
        let code = r#"<?php
namespace App\Http;

use App\Models\User;
use App\Services\{Mailer, Billing};
use App\Support\Str as S;
require_once __DIR__ . '/../bootstrap.php';

const VERSION = '1.0';

interface Handler {
    public function handle();
}

trait Loggable {
    public function log($message) {}
}

abstract class Controller implements Handler {
    const MAX = 10;
    private User $user;
    protected $cache;

    public function handle() {
        return $this->user->name();
    }

    public static function make(): static {
        return new static();
    }

    private function audit() {
        Logger::write('x');
    }
}

function helper(int $a): int {
    return $a;
}
"#;
        let facts = extract_with_lang("app/Http/Controller.php", Lang::Php, code);
        assert_eq!(facts.language, Some(Lang::Php));

        assert_eq!(sym(&facts, "App\\Http").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "Handler").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "Loggable").kind, SymbolKind::Trait);
        assert_eq!(sym(&facts, "Controller").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "VERSION").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "MAX").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "user").kind, SymbolKind::Variable);
        assert_eq!(sym(&facts, "helper").kind, SymbolKind::Function);
        // `handle` is declared twice: on the interface and on the class.
        let handlers: Vec<(&str, SymbolKind)> = facts
            .symbols
            .iter()
            .filter(|s| s.name == "handle")
            .map(|s| (s.parent.as_deref().unwrap_or(""), s.kind))
            .collect();
        assert_eq!(
            handlers,
            vec![
                ("App\\Http::Handler", SymbolKind::Method),
                ("App\\Http::Controller", SymbolKind::Method),
            ]
        );

        // PHP members default to public; private and protected do not.
        assert!(facts
            .symbols
            .iter()
            .all(|s| s.name != "handle" || s.exported));
        assert!(!sym(&facts, "audit").exported);
        assert!(!sym(&facts, "user").exported);
        assert!(!sym(&facts, "cache").exported);

        let imports: Vec<(&str, Vec<&str>)> = facts
            .imports
            .iter()
            .map(|i| {
                (
                    i.to_module.as_str(),
                    i.bindings.iter().map(|(l, _)| l.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            imports,
            vec![
                ("App\\Models\\User", vec!["User"]),
                ("App\\Services\\Mailer", vec!["Mailer"]),
                ("App\\Services\\Billing", vec!["Billing"]),
                ("App\\Support\\Str", vec!["S"]),
                ("../bootstrap.php", vec![]),
            ],
            "a group use expands, and an alias binds the name it introduces"
        );

        assert!(has_call(&facts, "App\\Http::Controller::handle", "name"));
        assert!(has_call(&facts, "App\\Http::Controller::audit", "write"));
        let write = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "write")
            .expect("static call");
        assert_eq!(write.qualifier.as_deref(), Some("Logger"));
    }

    #[test]
    fn laravel_and_symfony_routes() {
        let laravel = extract_with_lang(
            "routes/web.php",
            Lang::Php,
            r#"<?php
Route::get('/users', [UserController::class, 'index']);
Route::post('/users', 'UserController@store');
Route::delete('/users/{id}', function ($id) { return $id; });
Route::middleware('auth')->get('/profile', [ProfileController::class, 'show']);
"#,
        );
        let routes: Vec<(&str, &str, &str)> = laravel
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                ("GET", "/users", "UserController@index"),
                ("POST", "/users", "UserController@store"),
                ("DELETE", "/users/{id}", ""),
                ("GET", "/profile", "ProfileController@show"),
            ]
        );

        let symfony = extract_with_lang(
            "src/Controller/UserController.php",
            Lang::Php,
            r#"<?php
namespace App\Controller;

#[Route('/api/users')]
class UserController
{
    #[Route('/{id}', methods: ['GET', 'HEAD'])]
    public function show(int $id) {}

    #[Route('', methods: ['POST'])]
    public function create() {}
}
"#,
        );
        let routes: Vec<(&str, &str, &str)> = symfony
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                (
                    "GET",
                    "/api/users/{id}",
                    "App\\Controller::UserController::show"
                ),
                (
                    "HEAD",
                    "/api/users/{id}",
                    "App\\Controller::UserController::show"
                ),
                (
                    "POST",
                    "/api/users",
                    "App\\Controller::UserController::create"
                ),
            ],
            "the class attribute prefixes each method's route"
        );
    }

    #[test]
    fn php_uses_resolve_through_psr4_layout() {
        let graph = graph_of(&[
            (
                "app/Http/Controller.php",
                "<?php\nuse App\\Models\\User;\nuse Illuminate\\Support\\Str;\nrequire_once 'bootstrap.php';\n",
            ),
            ("app/Models/User.php", "<?php\nnamespace App\\Models;\nclass User {}\n"),
            ("bootstrap.php", "<?php\n"),
        ]);
        let resolver = Resolver::new(&graph);
        let resolved: Vec<Option<String>> = graph
            .file("app/Http/Controller.php")
            .expect("indexed")
            .facts
            .imports
            .iter()
            .map(|i| resolver.resolve(i))
            .collect();
        assert_eq!(
            resolved,
            vec![
                Some("app/Models/User.php".to_string()),
                None,
                Some("bootstrap.php".to_string()),
            ],
            "a vendor namespace resolves to nothing"
        );
    }

    // ── Ruby ──

    #[test]
    fn ruby_modules_classes_methods_and_visibility() {
        let code = r#"
require 'json'
require_relative '../lib/util'

module Api
  class UsersController < ApplicationController
    include Loggable
    MAX_PAGE = 50
    attr_accessor :name, :email

    def index
      @users = User.all
      render json: @users
    end

    def self.build(config)
      new(config)
    end

    private

    def audit
      Logger.log('audited')
    end
  end
end
"#;
        let facts = extract_with_lang("app/controllers/users_controller.rb", Lang::Ruby, code);
        assert_eq!(facts.language, Some(Lang::Ruby));

        assert_eq!(sym(&facts, "Api").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "UsersController").kind, SymbolKind::Class);
        assert_eq!(
            sym(&facts, "UsersController").parent.as_deref(),
            Some("Api")
        );
        assert_eq!(sym(&facts, "MAX_PAGE").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "index").kind, SymbolKind::Method);
        assert_eq!(
            sym(&facts, "index").parent.as_deref(),
            Some("Api#UsersController"),
            "Ruby qualifies members with #"
        );
        assert_eq!(sym(&facts, "build").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "name").kind, SymbolKind::Variable);
        assert_eq!(sym(&facts, "email").kind, SymbolKind::Variable);

        assert!(sym(&facts, "index").exported);
        assert!(
            !sym(&facts, "audit").exported,
            "a bare `private` switches visibility for the methods after it"
        );

        let modules: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(modules, vec!["json", "../lib/util", "Loggable"]);

        assert!(has_call(&facts, "Api#UsersController#index", "all"));
        assert!(has_call(&facts, "Api#UsersController#index", "render"));
        assert!(has_call(&facts, "Api#UsersController#audit", "log"));
        let all = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "all")
            .expect("call to all");
        assert_eq!(all.qualifier.as_deref(), Some("User"));
    }

    #[test]
    fn rails_routes_with_namespaces_and_resources() {
        let code = r#"
Rails.application.routes.draw do
  root 'home#index'
  get '/health', to: 'system#health'
  post '/login' => 'sessions#create'

  namespace :api do
    scope '/v1' do
      get '/users', to: 'users#index'
      resources :orders
    end
  end

  delete '/logout', to: 'sessions#destroy'
end
"#;
        let facts = extract_with_lang("config/routes.rb", Lang::Ruby, code);
        let routes: Vec<(&str, &str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                ("GET", "/", "home#index"),
                ("GET", "/health", "system#health"),
                ("POST", "/login", "sessions#create"),
                ("GET", "/api/v1/users", "users#index"),
                ("GET", "/api/v1/orders", "orders#index"),
                ("POST", "/api/v1/orders", "orders#create"),
                ("GET", "/api/v1/orders/new", "orders#new"),
                ("GET", "/api/v1/orders/:id", "orders#show"),
                ("GET", "/api/v1/orders/:id/edit", "orders#edit"),
                ("PATCH", "/api/v1/orders/:id", "orders#update"),
                ("DELETE", "/api/v1/orders/:id", "orders#destroy"),
                ("DELETE", "/logout", "sessions#destroy"),
            ],
            "a nested block prefixes its routes, and the namespace closes with `end`"
        );
    }

    #[test]
    fn sinatra_style_blocks_are_routes_too() {
        let facts = extract_with_lang(
            "app.rb",
            Lang::Ruby,
            "get '/ping' do\n  'pong'\nend\n\npost \"/echo\" do\n  params[:body]\nend\n",
        );
        let routes: Vec<(&str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str()))
            .collect();
        assert_eq!(routes, vec![("GET", "/ping"), ("POST", "/echo")]);
    }

    #[test]
    fn ruby_requires_resolve_to_repository_files() {
        let graph = graph_of(&[
            (
                "app/models/user.rb",
                "require_relative '../../lib/util'\nrequire 'app/models/order'\nrequire 'json'\n",
            ),
            ("lib/util.rb", "module Util\nend\n"),
            ("app/models/order.rb", "class Order\nend\n"),
        ]);
        let resolver = Resolver::new(&graph);
        let resolved: Vec<Option<String>> = graph
            .file("app/models/user.rb")
            .expect("indexed")
            .facts
            .imports
            .iter()
            .map(|i| resolver.resolve(i))
            .collect();
        assert_eq!(
            resolved,
            vec![
                Some("lib/util.rb".to_string()),
                Some("app/models/order.rb".to_string()),
                None,
            ],
            "a gem resolves to nothing"
        );
    }

    // ── Kotlin ──

    #[test]
    fn kotlin_classes_interfaces_properties_and_calls() {
        let code = "package com.app.api\n\
\n\
import com.app.db.Pool\n\
import com.app.model.*\n\
\n\
interface UserService {\n\
    fun all(): List<User>\n\
}\n\
\n\
enum class Role {\n\
    ADMIN,\n\
    GUEST\n\
}\n\
\n\
class UserStore(private val db: Pool, val name: String) : UserService {\n\
    companion object {\n\
        const val MAX = 10\n\
    }\n\
\n\
    override fun all(): List<User> {\n\
        val rows = db.query(\"select 1\")\n\
        return Repo.wrap(rows)\n\
    }\n\
\n\
    private fun audit() {\n\
        helper()\n\
    }\n\
}\n\
\n\
object Registry {\n\
    val items = 0\n\
}\n\
\n\
fun topLevel(): Int = 1\n";
        let facts = extract_with_lang("src/main/kotlin/UserStore.kt", Lang::Kotlin, code);
        assert_eq!(facts.language, Some(Lang::Kotlin));
        assert!(!facts.has_parse_errors, "realistic Kotlin parses cleanly");

        assert_eq!(sym(&facts, "UserService").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "Role").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "ADMIN").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "UserStore").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "Registry").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "MAX").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "topLevel").kind, SymbolKind::Function);
        assert_eq!(sym(&facts, "all").kind, SymbolKind::Method);

        // A constructor `val` is a property of the type.
        assert_eq!(sym(&facts, "db").kind, SymbolKind::Variable);
        assert_eq!(sym(&facts, "db").parent.as_deref(), Some("UserStore"));
        assert!(!sym(&facts, "db").exported, "private val");
        assert!(sym(&facts, "name").exported);

        assert!(sym(&facts, "topLevel").exported);
        assert!(!sym(&facts, "audit").exported);
        // A companion member belongs to the enclosing type.
        assert_eq!(sym(&facts, "MAX").parent.as_deref(), Some("UserStore"));

        let imports: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(imports, vec!["com.app.db.Pool", "com.app.model.*"]);

        assert!(has_call(&facts, "UserStore.all", "query"));
        assert!(has_call(&facts, "UserStore.all", "wrap"));
        assert!(has_call(&facts, "UserStore.audit", "helper"));
        let wrap = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "wrap")
            .expect("call to wrap");
        assert_eq!(wrap.qualifier.as_deref(), Some("Repo"));
    }

    #[test]
    fn spring_routes_on_kotlin_controllers() {
        let code = "@RestController\n\
@RequestMapping(\"/api/users\")\n\
class UserController(private val service: UserService) {\n\
\n\
    @GetMapping\n\
    fun list(): List<User> = service.all()\n\
\n\
    @GetMapping(\"/{id}\")\n\
    fun get(@PathVariable id: Long): User = service.find(id)\n\
\n\
    @PostMapping(\"/\")\n\
    fun create(@RequestBody user: User): User {\n\
        return service.save(user)\n\
    }\n\
}\n";
        let facts = extract_with_lang("src/UserController.kt", Lang::Kotlin, code);
        let routes: Vec<(&str, &str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                ("GET", "/api/users", "list"),
                ("GET", "/api/users/{id}", "get"),
                ("POST", "/api/users", "create"),
            ]
        );
    }

    // ── Swift ──

    #[test]
    fn swift_protocols_types_extensions_and_calls() {
        let code = r#"
import Foundation

public protocol Service {
    func find(id: Int) -> User?
}

public final class UserStore: Service {
    public static let shared = UserStore()
    private var cache: [Int: User] = [:]

    public func find(id: Int) -> User? {
        Logger.log("looking up")
        return cache[id]
    }

    func helper() {
        self.find(id: 1)
    }
}

struct User {
    let id: Int
}

enum Role {
    case admin
    case guest
}

extension UserStore {
    func extra() {
        helper()
    }
}

func topLevel() -> Int { return 1 }
"#;
        let facts = extract_with_lang("Sources/App/UserStore.swift", Lang::Swift, code);
        assert_eq!(facts.language, Some(Lang::Swift));

        assert_eq!(sym(&facts, "Service").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "UserStore").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "User").kind, SymbolKind::Struct);
        assert_eq!(sym(&facts, "Role").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "admin").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "shared").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "cache").kind, SymbolKind::Variable);
        assert_eq!(sym(&facts, "topLevel").kind, SymbolKind::Function);

        // Swift defaults to internal: only `public` and `open` are exported.
        assert!(sym(&facts, "UserStore").exported);
        assert!(!sym(&facts, "helper").exported);
        assert!(!sym(&facts, "cache").exported);
        assert!(
            sym(&facts, "find").exported,
            "the protocol requirement is part of its contract"
        );

        // An extension contributes members to the type it extends.
        assert_eq!(sym(&facts, "extra").parent.as_deref(), Some("UserStore"));
        assert_eq!(
            facts
                .symbols
                .iter()
                .filter(|s| s.name == "UserStore")
                .count(),
            1,
            "an extension does not declare a second type"
        );

        assert_eq!(
            facts
                .imports
                .iter()
                .map(|i| i.to_module.as_str())
                .collect::<Vec<_>>(),
            vec!["Foundation"]
        );
        assert!(has_call(&facts, "UserStore.find", "log"));
        assert!(has_call(&facts, "UserStore.helper", "find"));
        assert!(has_call(&facts, "UserStore.extra", "helper"));
    }

    #[test]
    fn vapor_routes_only_from_framework_receivers() {
        let facts = extract_with_lang(
            "Sources/App/routes.swift",
            Lang::Swift,
            "func routes(_ app: Application) throws {\n    app.get(\"health\") { req in \"ok\" }\n    app.post(\"users\", \":id\") { req in try await create(req) }\n    let value = cache.get(\"some-key\")\n}\n",
        );
        let routes: Vec<(&str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![("GET", "/health"), ("POST", "/users/:id")],
            "a cache lookup is not a route"
        );
    }

    // ── Scala ──

    #[test]
    fn scala_traits_objects_and_calls() {
        let code = r#"
package app.api

import app.db.Pool
import app.db.{Row, Table}

trait Service {
  def find(id: Int): Option[User]
}

class UserStore(pool: Pool) extends Service {
  val max = 10
  private var cached = 0

  def find(id: Int): Option[User] = {
    pool.query("select 1")
    helper(id)
  }

  private def helper(id: Int) = id
}

object UserStore {
  def apply(): UserStore = new UserStore(null)
}

case class User(id: Int, name: String)
type Id = Int
"#;
        let facts = extract_with_lang("src/main/scala/app/api/UserStore.scala", Lang::Scala, code);
        assert_eq!(facts.language, Some(Lang::Scala));

        assert_eq!(sym(&facts, "app.api").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "Service").kind, SymbolKind::Trait);
        assert_eq!(sym(&facts, "UserStore").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "User").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "Id").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "max").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "cached").kind, SymbolKind::Variable);
        assert_eq!(
            sym(&facts, "find").parent.as_deref(),
            Some("app.api.Service"),
            "the package scopes the file's types"
        );
        assert!(!sym(&facts, "helper").exported);
        assert!(sym(&facts, "max").exported);

        let imports: Vec<(&str, Vec<&str>)> = facts
            .imports
            .iter()
            .map(|i| {
                (
                    i.to_module.as_str(),
                    i.names.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            imports,
            vec![("app.db.Pool", vec![]), ("app.db", vec!["Row", "Table"]),]
        );
        assert!(has_call(&facts, "app.api.UserStore.find", "query"));
        assert!(has_call(&facts, "app.api.UserStore.find", "helper"));
    }

    // ── Dart ──

    #[test]
    fn dart_classes_mixins_members_and_calls() {
        let code = r#"
import 'package:flutter/material.dart';
import '../models/user.dart' as models;
export 'src/api.dart';

const int maxRetries = 3;

abstract class Service {
  Future<User> find(int id);
}

class UserStore extends ChangeNotifier implements Service {
  final Map<int, User> _cache = {};
  static const key = 'users';

  UserStore(this._api);

  @override
  Future<User> find(int id) async {
    final user = await _api.get(id);
    _notify();
    return user;
  }

  void _notify() {
    notifyListeners();
  }
}

mixin Loggable {
  void log(String message) {}
}

enum Role { admin, guest }

void main() {
  UserStore(api).find(1);
}
"#;
        let facts = extract_with_lang("lib/store/user_store.dart", Lang::Dart, code);
        assert_eq!(facts.language, Some(Lang::Dart));

        assert_eq!(sym(&facts, "Service").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "UserStore").kind, SymbolKind::Class);
        assert_eq!(sym(&facts, "Loggable").kind, SymbolKind::Trait);
        assert_eq!(sym(&facts, "Role").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "find").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "find").parent.as_deref(), Some("Service"));
        assert_eq!(sym(&facts, "main").kind, SymbolKind::Function);

        // A leading underscore is Dart's privacy marker.
        assert!(sym(&facts, "find").exported);
        assert!(!sym(&facts, "_notify").exported);
        assert!(!sym(&facts, "_cache").exported);

        let imports: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(
            imports,
            vec![
                "package:flutter/material.dart",
                "../models/user.dart",
                "src/api.dart"
            ]
        );
        assert!(has_call(&facts, "UserStore.find", "get"));
        assert!(has_call(&facts, "UserStore._notify", "notifyListeners"));
        assert!(has_call(&facts, "main", "find"));
    }

    // ── Elixir ──

    #[test]
    fn elixir_modules_functions_attributes_and_calls() {
        let code = r#"
defmodule App.Accounts do
  alias App.Repo
  import Ecto.Query
  use GenServer

  @max_users 100

  def list_users(filter) do
    Repo.all(filter)
    helper(filter)
  end

  defp helper(value), do: value

  defmacro guarded(value), do: value
end

defprotocol App.Serializer do
  def serialize(value)
end
"#;
        let facts = extract_with_lang("lib/app/accounts.ex", Lang::Elixir, code);
        assert_eq!(facts.language, Some(Lang::Elixir));

        assert_eq!(sym(&facts, "App.Accounts").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "App.Serializer").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "list_users").kind, SymbolKind::Function);
        assert_eq!(
            sym(&facts, "list_users").parent.as_deref(),
            Some("App.Accounts")
        );
        assert_eq!(sym(&facts, "guarded").kind, SymbolKind::Macro);
        assert_eq!(sym(&facts, "max_users").kind, SymbolKind::Constant);

        assert!(sym(&facts, "list_users").exported);
        assert!(!sym(&facts, "helper").exported, "defp is private");

        let imports: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(imports, vec!["App.Repo", "Ecto.Query", "GenServer"]);

        assert!(has_call(&facts, "App.Accounts.list_users", "all"));
        assert!(has_call(&facts, "App.Accounts.list_users", "helper"));
        let all = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "all")
            .expect("call to all");
        assert_eq!(all.qualifier.as_deref(), Some("Repo"));
    }

    #[test]
    fn phoenix_router_scopes() {
        let code = r#"
defmodule AppWeb.Router do
  scope "/api", AppWeb do
    scope "/v1" do
      get "/users", UserController, :index
      post "/users", UserController, :create
    end
  end

  get "/health", HealthController, :show
end
"#;
        let facts = extract_with_lang("lib/app_web/router.ex", Lang::Elixir, code);
        let routes: Vec<(&str, &str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                ("GET", "/api/v1/users", "UserController.index"),
                ("POST", "/api/v1/users", "UserController.create"),
                ("GET", "/health", "HealthController.show"),
            ]
        );
    }

    // ── Lua ──

    #[test]
    fn lua_functions_tables_requires_and_calls() {
        let code = r#"
local util = require('lib.util')
local M = {}
MAX_SIZE = 10

function M.handler(request)
  local wrapped = util.wrap(request)
  helper(wrapped)
  return M:method(wrapped)
end

function M:method(value)
  return value
end

local function helper(value)
  return value
end

return M
"#;
        let facts = extract_with_lang("lua/handler.lua", Lang::Lua, code);
        assert_eq!(facts.language, Some(Lang::Lua));

        assert_eq!(sym(&facts, "handler").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "handler").parent.as_deref(), Some("M"));
        assert_eq!(sym(&facts, "method").kind, SymbolKind::Method);
        assert_eq!(sym(&facts, "helper").kind, SymbolKind::Function);
        assert_eq!(sym(&facts, "MAX_SIZE").kind, SymbolKind::Constant);
        assert!(
            !sym(&facts, "helper").exported,
            "a local function is file-local"
        );
        assert!(sym(&facts, "MAX_SIZE").exported, "a global is not local");

        assert_eq!(
            facts
                .imports
                .iter()
                .map(|i| i.to_module.as_str())
                .collect::<Vec<_>>(),
            vec!["lib.util"]
        );
        assert!(has_call(&facts, "M.handler", "wrap"));
        assert!(has_call(&facts, "M.handler", "helper"));
        assert!(has_call(&facts, "M.handler", "method"));
        let wrap = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "wrap")
            .expect("call to wrap");
        assert_eq!(wrap.qualifier.as_deref(), Some("util"));
    }

    #[test]
    fn imports_resolve_for_the_newer_languages() {
        let graph = graph_of(&[
            // Kotlin and Scala name a namespace that mirrors directories.
            ("src/api/Controller.kt", "import com.app.db.Pool\n"),
            ("src/com/app/db/Pool.kt", "package com.app.db\nclass Pool\n"),
            ("src/api/Store.scala", "import app.db.Table\n"),
            ("src/app/db/Table.scala", "package app.db\nclass Table\n"),
            // Dart: a package URI points into lib/, a relative one is relative.
            (
                "lib/store/user_store.dart",
                "import 'package:app/models/user.dart';\nimport '../api/client.dart';\nimport 'dart:async';\n",
            ),
            ("lib/models/user.dart", "class User {}\n"),
            ("lib/api/client.dart", "class Client {}\n"),
            // Elixir modules are CamelCase, their files snake_case.
            ("lib/app/accounts.ex", "defmodule App.Accounts do\n  alias App.Repo.UserQuery\nend\n"),
            ("lib/app/repo/user_query.ex", "defmodule App.Repo.UserQuery do\nend\n"),
            // Lua dots are path separators.
            ("lua/handler.lua", "local util = require('lib.util')\n"),
            ("lib/util.lua", "return {}\n"),
        ]);
        let resolver = Resolver::new(&graph);
        let resolved = |file: &str| -> Vec<Option<String>> {
            graph
                .file(file)
                .expect("indexed")
                .facts
                .imports
                .iter()
                .map(|i| resolver.resolve(i))
                .collect()
        };
        assert_eq!(
            resolved("src/api/Controller.kt"),
            vec![Some("src/com/app/db/Pool.kt".to_string())]
        );
        assert_eq!(
            resolved("src/api/Store.scala"),
            vec![Some("src/app/db/Table.scala".to_string())]
        );
        assert_eq!(
            resolved("lib/store/user_store.dart"),
            vec![
                Some("lib/models/user.dart".to_string()),
                Some("lib/api/client.dart".to_string()),
                None,
            ],
            "a dart: URI is part of the SDK"
        );
        assert_eq!(
            resolved("lib/app/accounts.ex"),
            vec![Some("lib/app/repo/user_query.ex".to_string())]
        );
        assert_eq!(
            resolved("lua/handler.lua"),
            vec![Some("lib/util.lua".to_string())]
        );
    }

    // ── C# ──

    #[test]
    fn csharp_types_members_usings_and_calls() {
        let code = r#"
using System;
using System.Collections.Generic;
using Data = App.Database;
using static System.Math;

namespace App.Api;

public interface IUserService {
    Task<User> Find(int id);
}

public class UsersController : ControllerBase {
    public const int MaxPageSize = 100;
    private readonly IUserService _service;
    public string Name { get; set; }

    public UsersController(IUserService service) {
        _service = service;
    }

    public async Task<User> Get(int id) {
        var user = await _service.Find(id);
        Console.WriteLine(user);
        return new User(id);
    }

    private void Audit() { }
}

public record User(int Id);
public struct Point { public int X; }
public enum Role { Admin, Guest }
public delegate void Notify(string message);
"#;
        let facts = extract_with_lang("src/Api/UsersController.cs", Lang::CSharp, code);
        assert_eq!(facts.language, Some(Lang::CSharp));

        assert_eq!(sym(&facts, "App.Api").kind, SymbolKind::Module);
        assert_eq!(sym(&facts, "IUserService").kind, SymbolKind::Interface);
        assert_eq!(sym(&facts, "UsersController").kind, SymbolKind::Class);
        assert_eq!(
            sym(&facts, "User").kind,
            SymbolKind::Class,
            "a record is a class"
        );
        assert_eq!(sym(&facts, "Point").kind, SymbolKind::Struct);
        assert_eq!(sym(&facts, "Role").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "Admin").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "Notify").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "MaxPageSize").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "_service").kind, SymbolKind::Variable);
        assert_eq!(sym(&facts, "Name").kind, SymbolKind::Variable, "a property");

        // A file-scoped namespace covers everything after it.
        assert_eq!(
            sym(&facts, "UsersController").parent.as_deref(),
            Some("App.Api")
        );
        assert_eq!(sym(&facts, "Get").kind, SymbolKind::Method);
        assert_eq!(
            sym(&facts, "Get").parent.as_deref(),
            Some("App.Api.UsersController")
        );
        assert!(sym(&facts, "Get").exported);
        assert!(!sym(&facts, "Audit").exported, "private is not exported");
        assert!(!sym(&facts, "_service").exported);
        assert!(
            sym(&facts, "Find").exported,
            "interface members are implicitly public"
        );

        let imports: Vec<(&str, Vec<(&str, &str)>)> = facts
            .imports
            .iter()
            .map(|i| {
                (
                    i.to_module.as_str(),
                    i.bindings
                        .iter()
                        .map(|(l, f)| (l.as_str(), f.as_str()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            imports,
            vec![
                ("System", vec![("System", "System")]),
                (
                    "System.Collections.Generic",
                    vec![("Generic", "System.Collections.Generic")]
                ),
                ("App.Database", vec![("Data", "App.Database")]),
                ("System.Math", vec![("Math", "System.Math")]),
            ],
            "an alias binds the local name it introduces"
        );

        assert!(has_call(&facts, "App.Api.UsersController.Get", "Find"));
        assert!(has_call(&facts, "App.Api.UsersController.Get", "WriteLine"));
        assert!(has_call(&facts, "App.Api.UsersController.Get", "User"));
        let find = facts
            .call_edges
            .iter()
            .find(|e| e.callee == "Find")
            .expect("call to Find");
        assert_eq!(find.qualifier.as_deref(), Some("_service"));
    }

    #[test]
    fn aspnet_attribute_and_minimal_api_routes() {
        let code = r#"
[ApiController]
[Route("api/users")]
public class UsersController : ControllerBase {
    [HttpGet]
    public IActionResult List() => Ok();

    [HttpGet("{id}", Name = "GetUser")]
    public IActionResult Get(int id) => Ok();

    [HttpPost]
    public IActionResult Create() => Ok();

    [HttpDelete("{id}/hard")]
    public IActionResult Remove(int id) => Ok();
}

public class Startup {
    public void Configure(WebApplication app) {
        app.MapGet("/health", () => "ok");
        app.MapPost("/webhooks/stripe", HandleStripe);
    }
}
"#;
        let facts = extract_with_lang("src/Controllers.cs", Lang::CSharp, code);
        let routes: Vec<(&str, &str, &str)> = facts
            .routes
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str(), r.handler.as_str()))
            .collect();
        assert_eq!(
            routes,
            vec![
                ("GET", "/api/users", "UsersController.List"),
                ("GET", "/api/users/{id}", "UsersController.Get"),
                ("POST", "/api/users", "UsersController.Create"),
                ("DELETE", "/api/users/{id}/hard", "UsersController.Remove"),
                ("GET", "/health", "Startup.Configure"),
                ("POST", "/webhooks/stripe", "Startup.Configure"),
            ]
        );
    }

    #[test]
    fn csharp_usings_resolve_to_repository_files() {
        let graph = graph_of(&[
            (
                "src/Api/UsersController.cs",
                "using App.Data;\nusing App.Data.UserStore;\nusing System.Text;\n",
            ),
            (
                "src/Data/UserStore.cs",
                "namespace App.Data;\npublic class UserStore {}\n",
            ),
        ]);
        let resolver = Resolver::new(&graph);
        let resolved: Vec<Option<String>> = graph
            .file("src/Api/UsersController.cs")
            .expect("indexed")
            .facts
            .imports
            .iter()
            .map(|i| resolver.resolve(i))
            .collect();
        assert_eq!(
            resolved,
            vec![None, Some("src/Data/UserStore.cs".to_string()), None,],
            "a namespace maps to the file declaring the type, not to the namespace itself"
        );
    }

    // ── C / C++ ──

    #[test]
    fn c_types_functions_macros_and_calls() {
        let code = r#"
#include <stdio.h>
#include "local/util.h"
#define MAX 10
#define SQUARE(x) ((x) * (x))
typedef struct Point { int x; int y; } Point;
typedef enum Color { RED, GREEN } Color;
typedef int Weight;
static int helper(int a) { return a; }
int process(Point *p) {
    helper(p->x);
    printf("%d", MAX);
    return 0;
}
"#;
        let facts = extract_with_lang("src/app.c", Lang::C, code);
        assert_eq!(facts.language, Some(Lang::C));

        assert_eq!(sym(&facts, "Point").kind, SymbolKind::Struct);
        assert_eq!(sym(&facts, "Color").kind, SymbolKind::Enum);
        assert_eq!(sym(&facts, "Weight").kind, SymbolKind::TypeAlias);
        assert_eq!(sym(&facts, "MAX").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "SQUARE").kind, SymbolKind::Macro);
        assert_eq!(sym(&facts, "RED").kind, SymbolKind::Constant);
        assert_eq!(sym(&facts, "process").kind, SymbolKind::Function);
        assert!(sym(&facts, "process").exported);
        assert!(
            !sym(&facts, "helper").exported,
            "static means internal linkage"
        );
        assert_eq!(
            sym(&facts, "process").signature,
            "int process(Point *p)",
            "the body is stripped"
        );

        let modules: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert_eq!(modules, vec!["stdio.h", "local/util.h"]);

        assert!(has_call(&facts, "process", "helper"));
        assert!(has_call(&facts, "process", "printf"));
        // A struct field read is not a call.
        assert!(!has_call(&facts, "process", "x"));
    }

    #[test]
    fn c_prototypes_count_only_in_headers() {
        let header = extract_with_lang("include/api.h", Lang::Cpp, "int api_run(int a);\n");
        assert_eq!(
            sym(&header, "api_run").kind,
            SymbolKind::Function,
            "a header prototype is the interface"
        );

        let source = extract_with_lang(
            "src/api.c",
            Lang::C,
            "static int helper(int a);\nstatic int helper(int a) { return a; }\n",
        );
        let helpers = source.symbols.iter().filter(|s| s.name == "helper").count();
        assert_eq!(
            helpers, 1,
            "a forward declaration must not duplicate its definition"
        );
    }

    #[test]
    fn cpp_namespaces_classes_members_and_out_of_line_definitions() {
        let code = r#"
#include <string>
using namespace app::util;
namespace app {
namespace db {

class Pool {
public:
    Pool();
    int query(const std::string& sql);
    static int opened;
private:
    int count_;
    void reset();
};

struct Row {
    int id;
    int value() const;
};

enum class Mode { Fast, Slow };

template <typename T>
T identity(T v) { return v; }

}  // namespace db
}  // namespace app

int app::db::Pool::query(const std::string& sql) {
    this->reset();
    helper();
    return app::db::count(sql);
}
"#;
        let facts = extract_with_lang("src/pool.cpp", Lang::Cpp, code);

        assert_eq!(sym(&facts, "Pool").kind, SymbolKind::Class);
        assert_eq!(
            sym(&facts, "Pool").parent.as_deref(),
            Some("app::db"),
            "nested namespaces qualify their types"
        );
        assert_eq!(sym(&facts, "Row").kind, SymbolKind::Struct);
        assert_eq!(sym(&facts, "Mode").kind, SymbolKind::Enum);
        assert_eq!(
            sym(&facts, "Fast").parent.as_deref(),
            Some("app::db::Mode"),
            "`enum class` scopes its enumerators"
        );
        assert_eq!(sym(&facts, "identity").kind, SymbolKind::Function);
        assert_eq!(sym(&facts, "app").kind, SymbolKind::Module);

        // Access specifiers decide visibility, defaulting to private for a
        // class and public for a struct.
        assert!(sym(&facts, "query").exported);
        assert_eq!(sym(&facts, "query").kind, SymbolKind::Method);
        assert!(!sym(&facts, "reset").exported);
        assert!(!sym(&facts, "count_").exported);
        assert!(sym(&facts, "value").exported, "struct members are public");
        assert!(sym(&facts, "id").exported);

        // Both the in-class declaration and the out-of-line definition are
        // methods of Pool, not free functions.
        let definitions: Vec<&Symbol> = facts
            .symbols
            .iter()
            .filter(|s| s.name == "query" && s.kind == SymbolKind::Method)
            .collect();
        assert_eq!(
            definitions.len(),
            2,
            "declaration and definition: {:?}",
            definitions.iter().map(|s| &s.parent).collect::<Vec<_>>()
        );
        assert!(
            definitions
                .iter()
                .all(|s| s.parent.as_deref() == Some("app::db::Pool")),
            "an out-of-line definition carries its class"
        );

        assert!(has_call(&facts, "app::db::Pool::query", "reset"));
        assert!(has_call(&facts, "app::db::Pool::query", "helper"));
        assert!(has_call(&facts, "app::db::Pool::query", "count"));
        let using: Vec<&str> = facts.imports.iter().map(|i| i.to_module.as_str()).collect();
        assert!(
            using.contains(&"app::util"),
            "using declarations: {using:?}"
        );
    }

    #[test]
    fn cpp_calls_record_their_receiver() {
        let facts = extract_with_lang(
            "src/main.cpp",
            Lang::Cpp,
            "void run() {\n  Pool p;\n  p.query(\"x\");\n  app::db::connect();\n  auto* q = new Pool();\n}\n",
        );
        let edge = |callee: &str| {
            facts
                .call_edges
                .iter()
                .find(|e| e.callee == callee)
                .unwrap_or_else(|| panic!("no call to {callee}: {:?}", facts.call_edges))
        };
        assert_eq!(edge("query").qualifier.as_deref(), Some("p"));
        assert_eq!(edge("connect").qualifier.as_deref(), Some("app::db"));
        assert_eq!(
            edge("Pool").qualifier,
            None,
            "`new Pool()` is a construction"
        );
    }

    #[test]
    fn c_includes_resolve_to_repository_headers() {
        let graph = graph_of(&[
            (
                "src/app.c",
                "#include \"util.h\"\n#include \"../include/api.h\"\n#include <stdio.h>\n",
            ),
            ("src/util.h", "int util(void);\n"),
            ("include/api.h", "int api(void);\n"),
        ]);
        let resolver = Resolver::new(&graph);
        let resolved: Vec<Option<String>> = graph
            .file("src/app.c")
            .expect("indexed")
            .facts
            .imports
            .iter()
            .map(|i| resolver.resolve(i))
            .collect();
        assert_eq!(
            resolved,
            vec![
                Some("src/util.h".to_string()),
                Some("include/api.h".to_string()),
                None,
            ],
            "a system header resolves to nothing"
        );
    }

    // ── Consistency across languages ──

    #[test]
    fn module_level_bindings_are_symbols_in_every_language() {
        // A binding at the top of a file is part of its structure, whether or
        // not it is exported and whatever case it is written in.
        let ts = extract_with_lang(
            "src/controllers/users.ts",
            Lang::TypeScript,
            "import express from \"express\";\nconst fs = require('fs');\nconst router = express.Router();\nexport const MAX_PAGE = 50;\nlet counter = 0;\nexport function handler() { const local = 1; return local; }\n",
        );
        let bindings: Vec<(&str, SymbolKind, bool)> = ts
            .symbols
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.exported))
            .collect();
        assert_eq!(
            bindings,
            vec![
                ("router", SymbolKind::Constant, false),
                ("MAX_PAGE", SymbolKind::Constant, true),
                ("counter", SymbolKind::Variable, false),
                ("handler", SymbolKind::Function, true),
            ],
            "a require is an import, not a variable; a local stays local"
        );

        let python = extract_with_lang(
            "app/config.py",
            Lang::Python,
            "import os\n\nMAX_RETRIES = 3\ndebug = False\n_private = 1\n\nclass Settings:\n    timeout = 30\n\n    def load(self):\n        cached = 1\n        return cached\n",
        );
        let bindings: Vec<(&str, SymbolKind, Option<&str>, bool)> = python
            .symbols
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.parent.as_deref(), s.exported))
            .collect();
        assert_eq!(
            bindings,
            vec![
                ("MAX_RETRIES", SymbolKind::Constant, None, true),
                ("debug", SymbolKind::Variable, None, true),
                ("_private", SymbolKind::Variable, None, false),
                ("Settings", SymbolKind::Class, None, true),
                ("timeout", SymbolKind::Variable, Some("Settings"), true),
                ("load", SymbolKind::Method, Some("Settings"), true),
            ],
            "class attributes belong to the class; locals are not declarations"
        );

        // Go and Rust already did this; keep them in the comparison so the
        // languages cannot drift apart again.
        let go = extract_with_lang(
            "main.go",
            Lang::Go,
            "package main\n\nconst Version = \"1\"\nvar counter int\n\nfunc main() {}\n",
        );
        assert_eq!(
            go.symbols
                .iter()
                .map(|s| (s.name.as_str(), s.kind))
                .collect::<Vec<_>>(),
            vec![
                ("Version", SymbolKind::Constant),
                ("counter", SymbolKind::Variable),
                ("main", SymbolKind::Function),
            ]
        );
        let rust = extract_with_lang(
            "src/lib.rs",
            Lang::Rust,
            "pub const LIMIT: usize = 10;\nstatic NAME: &str = \"x\";\n",
        );
        assert_eq!(
            rust.symbols
                .iter()
                .map(|s| (s.name.as_str(), s.kind, s.exported))
                .collect::<Vec<_>>(),
            vec![
                ("LIMIT", SymbolKind::Constant, true),
                ("NAME", SymbolKind::Constant, false),
            ]
        );
    }

    // ── Graph queries ──

    fn graph_of(files: &[(&str, &str)]) -> StructuralGraph {
        let mut graph = StructuralGraph::new();
        for (rel, text) in files {
            graph.merge_file(rel, extract_file(rel, text));
        }
        graph
    }

    #[test]
    fn find_callers_respects_qualifiers() {
        let graph = graph_of(&[
            ("src/a.rs", "struct Store; impl Store { fn open() {} fn save(&self) { self.open(); } }\nfn x() { Store::open(); Other::open(); store.open(); open(); }\n"),
        ]);
        let unqualified = graph.find_callers("open");
        assert_eq!(unqualified.len(), 5);
        let qualified = graph.find_callers("Store::open");
        let callers: Vec<(&str, Option<&str>)> = qualified
            .iter()
            .map(|(e, _)| (e.caller.as_str(), e.qualifier.as_deref()))
            .collect();
        assert!(callers.contains(&("Store::save", Some("self"))));
        assert!(callers.contains(&("x", Some("Store"))));
        assert!(callers.contains(&("x", Some("store"))));
        assert!(callers.contains(&("x", None)));
        assert!(
            !callers.contains(&("x", Some("Other"))),
            "a different type is not a caller"
        );
        let exact = qualified
            .iter()
            .filter(|(_, m)| *m == CallMatch::Exact)
            .count();
        assert_eq!(exact, 2);
    }

    #[test]
    fn find_callees_and_symbols() {
        let graph = graph_of(&[
            ("src/lib.rs", "pub fn get_symbol_outline() { parse(); render(); }\nfn parse() {}\nfn render() {}\npub struct Outline;\n"),
        ]);
        let callees: Vec<&str> = graph
            .find_callees("get_symbol_outline", None)
            .iter()
            .map(|e| e.callee.as_str())
            .collect();
        assert_eq!(callees, vec!["parse", "render"]);

        let hits = graph.find_symbols(&SymbolQuery {
            text: "outline",
            limit: 10,
            ..Default::default()
        });
        assert_eq!(
            hits[0].0.name, "Outline",
            "case-insensitive exact beats substring"
        );
        assert!(hits.iter().any(|(s, _)| s.name == "get_symbol_outline"));
        let fuzzy = graph.find_symbols(&SymbolQuery {
            text: "gso",
            limit: 10,
            ..Default::default()
        });
        assert_eq!(fuzzy[0].0.name, "get_symbol_outline");
        let typed = graph.find_symbols(&SymbolQuery {
            text: "",
            kind: Some(SymbolKind::Struct),
            limit: 10,
            ..Default::default()
        });
        assert_eq!(typed.len(), 1);
    }

    #[test]
    fn call_targets_use_the_receiver() {
        let graph = graph_of(&[
            ("src/store.rs", "pub struct Store;\nimpl Store { pub fn load(&self) {} pub fn open() {} fn save(&self) { self.load(); } }\npub fn load() {}\n"),
            ("src/rules.rs", "pub struct Rules;\nimpl Rules { pub fn load() {} }\n"),
            ("src/util.rs", "pub fn run() {}\n"),
            ("src/main.rs", "fn main() { Store::open(); Rules::load(); flag.load(); load(); crate::util::run(); util::run(); }\n"),
        ]);
        let symbols: Vec<&Symbol> = graph.symbols().collect();
        let targets = |caller: &str, callee: &str, qualifier: Option<&str>| -> Vec<String> {
            let edge = graph
                .call_edges()
                .find(|e| {
                    e.caller == caller && e.callee == callee && e.qualifier.as_deref() == qualifier
                })
                .unwrap_or_else(|| panic!("no edge {caller} -> {qualifier:?}.{callee}"));
            call_targets(edge, &symbols)
                .iter()
                .map(|s| s.qualified_name())
                .collect()
        };
        assert_eq!(
            targets("Store::save", "load", Some("self")),
            vec!["Store::load"]
        );
        assert_eq!(targets("main", "open", Some("Store")), vec!["Store::open"]);
        assert_eq!(targets("main", "load", Some("Rules")), vec!["Rules::load"]);
        assert_eq!(
            targets("main", "load", None),
            vec!["load"],
            "free function only"
        );
        let via_value = targets("main", "load", Some("flag"));
        assert!(
            via_value.contains(&"Store::load".to_string())
                && !via_value.contains(&"load".to_string())
        );
        assert_eq!(targets("main", "run", Some("crate::util")), vec!["run"]);
        assert_eq!(targets("main", "run", Some("util")), vec!["run"]);
    }

    #[test]
    fn calls_inside_rust_macros_are_recovered() {
        let code = "fn f() { println!(\"{}\", helper(x)); assert_eq!(a::b::c(1), self.m(2)); vec![Foo::new()]; if (x) {} }\n";
        let facts = extract_file("src/lib.rs", code);
        let calls: Vec<(String, Option<String>)> = facts
            .call_edges
            .iter()
            .map(|e| (e.callee.clone(), e.qualifier.clone()))
            .collect();
        assert!(calls.contains(&("helper".into(), None)), "{calls:?}");
        assert!(
            calls.contains(&("c".into(), Some("a::b".into()))),
            "{calls:?}"
        );
        assert!(
            calls.contains(&("m".into(), Some("self".into()))),
            "{calls:?}"
        );
        assert!(
            calls.contains(&("new".into(), Some("Foo".into()))),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|(c, _)| c == "if"));
    }

    #[test]
    fn rust_mod_declarations_are_module_imports() {
        let graph = graph_of(&[
            ("src/lib.rs", "pub mod store;\nmod inline { fn x() {} }\n"),
            ("src/store.rs", "pub fn open() {}\n"),
        ]);
        let importers = graph.find_importers("src/store.rs");
        assert_eq!(importers.len(), 1);
        assert_eq!(importers[0].import.to_module, "self::store");
        assert_eq!(
            graph.files["src/lib.rs"].facts.imports.len(),
            1,
            "inline modules are not imports"
        );
    }

    #[test]
    fn export_lists_mark_symbols_exported() {
        let facts = extract_file("src/a.ts", "function run() {}\nconst helper = () => 1;\nfunction hidden() {}\nexport { run, helper as h };\n");
        assert!(sym(&facts, "run").exported);
        assert!(sym(&facts, "helper").exported);
        assert!(!sym(&facts, "hidden").exported);
        let facts = extract_file("src/b.js", "function main() {}\nexport default main;\n");
        assert!(sym(&facts, "main").exported);
    }

    #[test]
    fn super_calls_are_not_exact_matches_for_the_subclass() {
        let graph = graph_of(&[(
            "src/a.ts",
            "class Base { save() {} }\nclass Child extends Base { save() { super.save(); } }\n",
        )]);
        let for_child = graph.find_callers("Child.save");
        assert!(
            for_child.iter().all(|(_, m)| *m != CallMatch::Exact),
            "{for_child:?}"
        );
        let for_base = graph.find_callers("Base.save");
        assert_eq!(for_base.len(), 1);
    }

    #[test]
    fn turbofish_qualifiers_are_normalised() {
        let facts = extract_file(
            "src/lib.rs",
            "fn f() { Vec::<u8>::new(); HashMap::<K, V>::with_capacity(1); }\n",
        );
        let quals: Vec<Option<&str>> = facts
            .call_edges
            .iter()
            .map(|e| e.qualifier.as_deref())
            .collect();
        assert_eq!(quals, vec![Some("Vec"), Some("HashMap")]);
        assert_eq!(strip_turbofish("a::<Vec<u8>>::b"), "a::b");
    }

    #[test]
    fn client_http_calls_are_not_routes() {
        let facts = extract_file(
            "web/users.ts",
            "api.get('/users/' + id);\naxios.get('/users');\nconst r = await api.get(`/x`);\n",
        );
        assert!(facts.routes.is_empty(), "{:?}", facts.routes);
    }

    #[test]
    fn path_prefixes_respect_segment_boundaries() {
        assert!(path_has_prefix("src/api/x.rs", "src/api"));
        assert!(path_has_prefix("src/api/x.rs", "src/api/"));
        assert!(path_has_prefix("src/api", "src/api"));
        assert!(!path_has_prefix("src/api_v2/x.rs", "src/api"));
        assert!(path_has_prefix("anything", ""));
    }

    #[test]
    fn absolute_paths_for_relative_imports() {
        let imp = |file: &str, module: &str, names: &[&str]| Import {
            from_file: Arc::from(file),
            to_module: module.to_string(),
            names: names.iter().map(|s| s.to_string()).collect(),
            line: 1,
            bindings: Vec::new(),
        };
        assert_eq!(
            imp("src/controllers/user.rs", "super::super::db::pool", &[]).absolute_paths(),
            vec!["crate::db::pool"]
        );
        assert_eq!(
            imp("src/a/mod.rs", "self::b", &[]).absolute_paths(),
            vec!["crate::a::b"]
        );
        assert!(
            imp("src/lib.rs", "super::x", &[])
                .absolute_paths()
                .is_empty(),
            "cannot climb above the crate"
        );
        assert_eq!(
            imp("app/api/views.py", "..db", &["session"]).absolute_paths(),
            vec!["app.db", "app.db.session"]
        );
        assert_eq!(
            imp("web/a/b.ts", "../db/pool", &[]).absolute_paths(),
            vec!["web/db/pool"]
        );
        assert!(imp("web/a/b.ts", "react", &[]).absolute_paths().is_empty());
    }

    #[test]
    fn imports_record_local_bindings() {
        let facts = extract_file(
            "src/a.rs",
            "use std::{io::{self, Read}, path::Path as P};\nuse std::process;\n",
        );
        let b: Vec<&(String, String)> = facts.imports.iter().flat_map(|i| &i.bindings).collect();
        assert!(b.contains(&&("io".into(), "std::io".into())), "{b:?}");
        assert!(b.contains(&&("Read".into(), "std::io::Read".into())));
        assert!(b.contains(&&("P".into(), "std::path::Path".into())));
        assert!(b.contains(&&("process".into(), "std::process".into())));
        let facts = extract_file(
            "main.go",
            "package main\nimport (\n f \"os\"\n \"net/http\"\n)\n",
        );
        let b: Vec<&(String, String)> = facts.imports.iter().flat_map(|i| &i.bindings).collect();
        assert_eq!(
            b,
            vec![
                &("f".to_string(), "os".to_string()),
                &("http".to_string(), "net/http".to_string())
            ]
        );
    }

    #[test]
    fn module_matching_respects_segment_boundaries() {
        assert!(module_matches("crate::db", "crate::db"));
        assert!(module_matches("crate::db", "crate::db::pool"));
        assert!(!module_matches("crate::db", "crate::dbx"));
        assert!(module_matches("react", "react/jsx-runtime"));
        assert!(!module_matches("react", "react-dom"));
        assert!(module_matches("os", "os.path"));
    }

    #[test]
    fn resolves_imports_across_languages() {
        let graph = graph_of(&[
            ("src/main.rs", "use crate::model::User;\nuse crate::store::{self, TraceStore};\nuse super::x;\n"),
            ("src/model.rs", ""),
            ("src/store/mod.rs", ""),
            ("web/index.ts", "import { a } from './util.js';\nimport b from '../shared';\nimport c from 'react';\n"),
            ("web/util.ts", ""),
            ("shared/index.tsx", ""),
            ("app/api/views.py", "from . import models\nfrom ..core.db import Session\nimport app.api.models\n"),
            ("app/api/models.py", ""),
            ("app/core/db.py", ""),
        ]);
        let r = Resolver::new(&graph);
        let resolved = |file: &str, idx: usize| r.resolve(&graph.files[file].facts.imports[idx]);
        assert_eq!(resolved("src/main.rs", 0).as_deref(), Some("src/model.rs"));
        assert_eq!(
            resolved("src/main.rs", 1).as_deref(),
            Some("src/store/mod.rs")
        );
        assert_eq!(resolved("web/index.ts", 0).as_deref(), Some("web/util.ts"));
        assert_eq!(
            resolved("web/index.ts", 1).as_deref(),
            Some("shared/index.tsx")
        );
        assert_eq!(resolved("web/index.ts", 2), None);
        assert_eq!(
            resolved("app/api/views.py", 0).as_deref(),
            Some("app/api/models.py")
        );
        assert_eq!(
            resolved("app/api/views.py", 1).as_deref(),
            Some("app/core/db.py")
        );
        assert_eq!(
            resolved("app/api/views.py", 2).as_deref(),
            Some("app/api/models.py")
        );

        let importers = graph.find_importers("app/api/models.py");
        assert_eq!(importers.len(), 2);
        let importers = graph.find_importers("react");
        assert_eq!(importers.len(), 1);
    }

    #[test]
    fn resolves_go_packages_and_java_classes() {
        let mut graph = graph_of(&[
            (
                "cmd/main.go",
                "package main\nimport \"example.com/app/internal/store\"\n",
            ),
            ("internal/store/store.go", "package store\n"),
            (
                "src/main/java/com/x/App.java",
                "import com.x.model.User;\nclass App {}\n",
            ),
            ("src/main/java/com/x/model/User.java", "class User {}\n"),
        ]);
        graph
            .go_modules
            .push((String::new(), "example.com/app".into()));
        let r = Resolver::new(&graph);
        let go = &graph.files["cmd/main.go"].facts.imports[0];
        assert_eq!(r.resolve(go).as_deref(), Some("internal/store/"));
        let java = &graph.files["src/main/java/com/x/App.java"].facts.imports[0];
        assert_eq!(
            r.resolve(java).as_deref(),
            Some("src/main/java/com/x/model/User.java")
        );
        assert_eq!(graph.find_importers("internal/store/store.go").len(), 1);
    }

    #[test]
    fn query_index_follows_every_change_to_the_file_set() {
        let mut graph = graph_of(&[("a.rs", "fn one() { helper(); }")]);
        assert_eq!(graph.find_callers("helper").len(), 1);
        assert_eq!(graph.definitions("one").len(), 1);

        // Added facts are visible to the next query.
        graph.merge_file("b.rs", extract_file("b.rs", "fn two() { helper(); }"));
        assert_eq!(graph.find_callers("helper").len(), 2);
        assert_eq!(graph.find_callees("two", None).len(), 1);

        // Removed facts disappear from it.
        assert!(graph.remove_file("a.rs"));
        assert_eq!(graph.find_callers("helper").len(), 1);
        assert!(graph.definitions("one").is_empty());
        assert_eq!(graph.definitions("two").len(), 1);
        assert!(!graph.remove_file("a.rs"), "removing twice is not a change");

        // A touched file moves no facts, so queries keep working.
        graph.set_fingerprint("b.rs", 42, 7);
        assert_eq!(graph.file("b.rs").expect("still indexed").mtime_ns, 42);
        assert_eq!(graph.find_callees("two", None).len(), 1);

        // Wholesale replacement and clearing too.
        graph.replace_files(vec![(
            "c.rs".to_string(),
            IndexedFile {
                facts: extract_file("c.rs", "fn three() { helper(); }"),
                ..Default::default()
            },
        )]);
        assert_eq!(graph.find_callers("helper").len(), 1);
        assert_eq!(graph.definitions("three").len(), 1);
        graph.clear();
        assert!(graph.find_callers("helper").is_empty());
        assert!(graph.definitions("three").is_empty());
        assert_eq!(graph.file_count(), 0);
    }

    #[test]
    fn indexed_queries_return_hits_in_file_order() {
        // Both resolution strategies must agree with a plain scan; the hit
        // count decides which one runs, so exercise a spread of them.
        let graph = graph_of(&[
            ("a.rs", "fn a1() { target(); }\nfn a2() { target(); }\n"),
            ("b.rs", "fn b1() { target(); }\n"),
            ("c.rs", "fn c1() { other(); }\n"),
            ("d.rs", "fn d1() { target(); }\n"),
        ]);
        let files: Vec<&str> = graph
            .find_callers("target")
            .iter()
            .map(|(e, _)| &*e.from_file)
            .collect();
        assert_eq!(files, vec!["a.rs", "a.rs", "b.rs", "d.rs"]);
        let mut scanned: Vec<&str> = graph
            .call_edges()
            .filter(|e| e.callee == "target")
            .map(|e| &*e.from_file)
            .collect();
        scanned.sort();
        assert_eq!(files, scanned, "index and scan must agree");
        assert!(graph.find_callers("nothing_here").is_empty());
    }

    #[test]
    fn has_files_under_matches_directories_only() {
        let graph = graph_of(&[
            ("src/api/handler.rs", "fn h() {}"),
            ("src/api_v2.rs", "fn v() {}"),
        ]);
        assert!(graph.has_files_under("src"));
        assert!(graph.has_files_under("src/api"));
        assert!(graph.has_files_under("src/api/"));
        assert!(!graph.has_files_under("src/ap"));
        assert!(!graph.has_files_under("srcx"));
        // A file is not a directory containing itself.
        assert!(!graph.has_files_under("src/api_v2.rs"));
    }

    #[test]
    fn symbol_prefilter_agrees_with_an_unfiltered_scan() {
        let graph = graph_of(&[
            (
                "src/store.rs",
                "pub struct Store;\nimpl Store { pub fn open(&self) {} fn close(&self) {} }\npub fn open() {}\nconst OPEN_LIMIT: usize = 1;\n",
            ),
            (
                "src/reopen.rs",
                "pub fn reopen_file() {}\npub fn get_symbol_outline() {}\n",
            ),
            (
                "app/service.py",
                "class Service:\n    def run(self):\n        pass\n\ndef ärger():\n    pass\n",
            ),
            ("app/main.go", "package main\nfunc Open() {}\nfunc helper() {}\n"),
        ]);

        // What the query would return with no prefilter at all.
        let reference = |needle: &str| -> Vec<(String, u32)> {
            let needle = normalize_qualified(needle.trim());
            let qualified = needle.contains("::");
            let mut hits: Vec<(&Symbol, u32)> = Vec::new();
            for sym in graph.symbols() {
                if needle.is_empty() {
                    hits.push((sym, 1));
                    continue;
                }
                let score = if qualified {
                    match sym.parent.as_deref() {
                        Some(parent) => {
                            let mut hay = String::new();
                            push_normalized(&mut hay, parent);
                            hay.push_str("::");
                            push_normalized(&mut hay, &sym.name);
                            match_score(&hay, &needle)
                        }
                        None => None,
                    }
                } else {
                    match_score(&sym.name, &needle)
                };
                if let Some(score) = score {
                    let bonus = u32::from(sym.exported) * 3 + u32::from(sym.parent.is_none());
                    hits.push((sym, score + bonus));
                }
            }
            hits.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| a.0.name.len().cmp(&b.0.name.len()))
                    .then_with(|| a.0.file.cmp(&b.0.file))
                    .then_with(|| a.0.line.cmp(&b.0.line))
            });
            hits.iter()
                .map(|(s, score)| (s.qualified_name(), *score))
                .collect()
        };

        for needle in [
            "open",
            "Open",
            "OPEN",
            "opn",
            "gso",
            "Store::open",
            "store.open",
            "Service.run",
            "Service::run",
            "ärger",
            "ÄRGER",
            "reopen",
            "_",
            "zzz",
            "",
            "   ",
        ] {
            let got: Vec<(String, u32)> = graph
                .find_symbols(&SymbolQuery {
                    text: needle,
                    ..Default::default()
                })
                .iter()
                .map(|(s, score)| (s.qualified_name(), *score))
                .collect();
            assert_eq!(got, reference(needle), "query {needle:?}");
        }
    }

    #[test]
    fn match_score_tiers_are_ordered() {
        // exact > case-insensitive > member suffix > prefix > substring > fuzzy
        assert_eq!(match_score("open", "open"), Some(100));
        assert_eq!(match_score("Open", "open"), Some(90));
        assert_eq!(match_score("Store::open", "open"), Some(85));
        assert_eq!(match_score("open_file", "open"), Some(70));
        assert_eq!(match_score("reopen_file", "open"), Some(50));
        assert_eq!(match_score("open_file", "opf"), Some(20));
        assert_eq!(match_score("get_symbol_outline", "gso"), Some(20));
        assert_eq!(match_score("close", "open"), None);
        assert_eq!(match_score("get_symbol_outline", "symbol"), Some(50));
        // The subsequence tier is anchored at the first character: a needle
        // that starts mid-name is not a fuzzy match.
        assert_eq!(match_score("get_symbol_outline", "so"), None);
        assert_eq!(match_score("xget_symbol", "gs"), None);
        // `::` before the needle is required for the member-suffix tier.
        assert_eq!(match_score("reopen", "open"), Some(50));
    }

    #[test]
    fn case_folding_helpers_handle_ascii_and_unicode() {
        assert!(eq_fold("Store", "store"));
        assert!(!eq_fold("Store", "stores"));
        assert!(eq_fold("ÄRGER", "ärger"), "non-ASCII equality folds");
        assert!(starts_with_fold("StoreOpen", "store"));
        assert!(starts_with_fold("Ärgerlich", "ärger"));
        assert!(!starts_with_fold("Store", "storeopen"));
        assert!(contains_fold("reOpenFile", "openfile"));
        assert!(contains_fold("vorÄrger", "ärger"));
        assert!(!contains_fold("open", "openfile"));
        assert!(contains_fold("anything", ""));
        assert!(subsequence_fold("get_symbol_outline", "GSO"));
        assert!(!subsequence_fold("get_symbol_outline", "xso"));
    }

    #[test]
    fn push_normalized_unifies_every_separator() {
        let mut out = String::new();
        push_normalized(&mut out, "a.b");
        out.push('|');
        push_normalized(&mut out, "a::b");
        out.push('|');
        push_normalized(&mut out, "a#b");
        out.push('|');
        push_normalized(&mut out, "a->b");
        out.push('|');
        push_normalized(&mut out, "plain");
        assert_eq!(out, "a::b|a::b|a::b|a::b|plain");
    }

    #[test]
    fn qualified_search_matches_members_across_separators() {
        let graph = graph_of(&[
            (
                "src/store.rs",
                "pub struct Store;
impl Store { pub fn open(&self) {} }
pub fn open() {}
",
            ),
            (
                "app/service.py",
                "class Service:
    def run(self):
        pass
",
            ),
        ]);
        // Rust members are written `Store::open`; `.` must find them too.
        for query in ["Store::open", "Store.open", "store::open"] {
            let hits = graph.find_symbols(&SymbolQuery {
                text: query,
                limit: 5,
                ..Default::default()
            });
            let top = hits.first().expect("qualified query matches");
            assert_eq!(top.0.name, "open", "{query}");
            assert_eq!(top.0.parent.as_deref(), Some("Store"), "{query}");
        }
        // Python members are written `Service.run`; `::` must find them too.
        for query in ["Service.run", "Service::run"] {
            let hits = graph.find_symbols(&SymbolQuery {
                text: query,
                limit: 5,
                ..Default::default()
            });
            assert_eq!(hits.first().expect("hit").0.name, "run", "{query}");
        }
        // A qualified query never matches a free function of the same name.
        let hits = graph.find_symbols(&SymbolQuery {
            text: "Store::open",
            limit: 10,
            ..Default::default()
        });
        assert!(
            hits.iter().all(|(s, _)| s.parent.is_some()),
            "free functions must not match a qualified query"
        );
    }

    #[test]
    fn split_and_normalize_qualified_names() {
        assert_eq!(split_qualified("Server::new"), (Some("Server"), "new"));
        assert_eq!(split_qualified("os.path.join"), (Some("os.path"), "join"));
        assert_eq!(split_qualified("plain"), (None, "plain"));
        assert_eq!(normalize_qualified("a.b#c"), "a::b::c");
    }

    #[test]
    fn string_literal_value_only_strips_real_prefixes() {
        assert_eq!(string_literal_value("\"./x\""), "./x");
        assert_eq!(string_literal_value("r'raw'"), "raw");
        assert_eq!(string_literal_value("rb\"bytes\""), "bytes");
        assert_eq!(string_literal_value("`tpl`"), "tpl");
        assert_eq!(string_literal_value("Button"), "Button");
        assert_eq!(string_literal_value("fetch"), "fetch");
        assert_eq!(string_literal_value("B"), "B");
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let code = format!("const x = {}1{};", "[".repeat(5000), "]".repeat(5000));
        let facts = extract_file("deep.js", &code);
        assert!(facts.symbols.is_empty() || facts.symbols.len() < 5);
    }

    #[test]
    fn find_cycles_impact_and_repo_overview_work() {
        let mut graph = StructuralGraph::new();
        graph.merge_file(
            "src/a.rs",
            extract_file(
                "src/a.rs",
                "use crate::b::b_fn;\npub fn a_fn() { b_fn(); }\n",
            ),
        );
        graph.merge_file(
            "src/b.rs",
            extract_file(
                "src/b.rs",
                "use crate::a::a_fn;\npub fn b_fn() { a_fn(); }\n",
            ),
        );
        graph.merge_file(
            "src/api.rs",
            extract_file(
                "src/api.rs",
                "use crate::a::a_fn;\npub fn handler() { a_fn(); }\n",
            ),
        );

        let cycles = graph.find_cycles();
        assert_eq!(cycles.len(), 1, "{cycles:?}");
        assert_eq!(cycles[0], vec!["src/a.rs", "src/b.rs", "src/a.rs"]);

        let impact = graph.find_impact("a_fn", 3);
        assert!(
            impact
                .impacted_callers
                .iter()
                .any(|c| c.caller == "handler" && c.file == "src/api.rs"),
            "{impact:?}"
        );
        assert!(
            impact.impacted_files.iter().any(|f| f.file == "src/api.rs"),
            "{impact:?}"
        );

        let overview = graph.repo_overview(10);
        assert_eq!(overview.stats.files, 3);
        assert!(!overview.directories.is_empty());
        assert_eq!(overview.top_hubs[0].file, "src/a.rs");
        assert_eq!(overview.top_hubs[0].importers, 2);
    }
}
