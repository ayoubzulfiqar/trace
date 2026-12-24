# Adding a language to `trace`

`trace` registers every language through the plugin registry in [`src/lang_plugin.rs`](../src/lang_plugin.rs). All 18 original languages plus Terraform (HCL) are defined as plugins in one registry; the scanner, incremental cache, MCP tools, and CLI pick up registered languages automatically.

## 1. Add the Tree-sitter grammar crate

Add the grammar crate to `Cargo.toml`:

```toml
tree-sitter-hcl = "1.1"
```

Verify the grammar version is compatible with `tree-sitter = "0.25"`.

## 2. Add the `Lang` variant

In `src/tree_sitter_detector.rs`:

1. Add a variant to `pub enum Lang` (for example `Terraform`).
2. Add it to `pub const ALL`.

`Lang::from_ext`, `Lang::from_path`, `Lang::name`, `Lang::extensions`, `Lang::filenames`, `Lang::scope_separator`, and `Lang::grammar` all delegate to `lang_plugin::registry()`.

## 3. Register a `LanguagePlugin`

In `src/lang_plugin.rs`, add a `BuiltinSpec` row (or call `registry.register(Box::new(MyPlugin))`):

```rust
BuiltinSpec {
    lang: Lang::Terraform,
    id: "terraform",
    name: "Terraform",
    exts: &["tf", "tfvars", "hcl"],
    filenames: &[],
    sep: ".",
    grammar: || tree_sitter_hcl::LANGUAGE.into(),
    node_kinds: NodeKindMap {
        declarations: &["block"],
        references: &["expression", "variable_expr", "get_attr"],
        imports: &["attribute"],
    },
    scip_indexer: None,
},
```

Fields:

- `id` — canonical lowercase identifier used in config and SCIP registry lookups.
- `name` — display name reported in `scan` stats and `get_repo_overview`.
- `exts` / `filenames` — unique file extensions (without `.`) and extensionless filenames.
- `sep` — scope separator for qualified names (`.`, `::`, `#`).
- `grammar` — function returning the `tree_sitter::Language`.
- `node_kinds` — declarative mapping of declaration, reference, and import AST node kinds.
- `scip_indexer` — optional default external SCIP indexer command (e.g. `Some("scip-typescript index")`), or `None` when no SCIP indexer exists. Missing indexers are skipped gracefully at runtime.

## 4. Add the AST visitor

In `src/structural.rs`, match the new `Lang` variant inside `Extractor::run` and implement `visit_<lang>(&mut self, node, q)` to call:

- `self.push_symbol(...)` for declarations
- `self.push_import(...)` for imports / module sources
- `self.push_call(...)` for calls and cross-symbol references
- `self.enter_callable(...)` to attribute references to their enclosing declaration

## 5. Add a fixture test

Create a test that scans a minimal fixture file and asserts expected symbols and references are extracted, then run:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

The existing registry tests in `src/lang_plugin.rs` and `src/tree_sitter_detector.rs` automatically validate that every grammar loads, extensions are unique, and `ALL` matches the registry.
