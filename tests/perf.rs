//! Query performance on a large synthetic graph.
//!
//! Ignored by default (a timing is not a correctness property). Run with:
//!
//! ```text
//! cargo test --release --test perf -- --ignored --nocapture
//! ```

use std::sync::Arc;
use std::time::Instant;
use trace::structural::{CallEdge, FileFacts, StructuralGraph, Symbol, SymbolKind, SymbolQuery};
use trace::tree_sitter_detector::Lang;

/// ~5k files, 200k symbols, 1M call edges: a large monorepo.
const FILES: usize = 5_000;
const SYMBOLS_PER_FILE: usize = 40;
const CALLS_PER_FILE: usize = 200;

fn synthetic_graph() -> StructuralGraph {
    let mut graph = StructuralGraph::new();
    for f in 0..FILES {
        let rel = format!("src/pkg{}/module{f}.rs", f % 50);
        let path: Arc<str> = Arc::from(rel.as_str());
        let mut facts = FileFacts {
            language: Some(Lang::Rust),
            ..Default::default()
        };
        for s in 0..SYMBOLS_PER_FILE {
            let parent = (s % 4 == 0).then(|| format!("Type{}", s % 7));
            facts.symbols.push(Symbol {
                name: format!("handler_{}_{s}", f % 997),
                kind: if parent.is_some() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
                file: Arc::clone(&path),
                line: s + 1,
                end_line: s + 4,
                parent,
                exported: s % 3 == 0,
                signature: format!("fn handler_{}_{s}(a: u32) -> u32", f % 997),
                observation_source: Default::default(),
                synthetic_kind: None,
            });
        }
        for c in 0..CALLS_PER_FILE {
            facts.call_edges.push(CallEdge {
                from_file: Arc::clone(&path),
                caller: format!("handler_{}_{}", f % 997, c % SYMBOLS_PER_FILE),
                callee: format!("callee_{}", c % 1_500),
                qualifier: (c % 5 == 0).then(|| format!("Type{}", c % 7)),
                line: c + 1,
                resolution_tier: Default::default(),
            });
        }
        graph.merge_file(&rel, facts);
    }
    graph
}

fn time<T>(label: &str, iterations: usize, mut f: impl FnMut() -> T) -> T {
    let start = Instant::now();
    let mut last = f();
    for _ in 1..iterations {
        last = f();
    }
    println!(
        "  {label:<44} {:>10.3?}",
        start.elapsed() / iterations as u32
    );
    last
}

#[test]
#[ignore = "performance measurement, not a correctness check"]
fn query_performance() {
    let build = Instant::now();
    let graph = synthetic_graph();
    let stats = graph.stats();
    println!(
        "\nsynthetic graph: {} files, {} symbols, {} call edges (built in {:.2?})",
        stats.files,
        stats.symbols,
        stats.call_edges,
        build.elapsed()
    );

    // Each lookup table is built by the first query that needs it. Measure
    // those builds on their own rather than smearing them across whichever
    // query happens to come first.
    println!("\nbuilding the lookup tables (once per change to the file set):");
    for (label, build) in [
        (
            "callees of a name",
            &(|g: &StructuralGraph| {
                assert!(!g.find_callers("callee_1").is_empty());
            }) as &dyn Fn(&StructuralGraph),
        ),
        ("calls from a name", &|g: &StructuralGraph| {
            assert!(!g.find_callees("handler_1_1", None).is_empty());
        }),
        ("symbol definitions", &|g: &StructuralGraph| {
            assert!(!g.definitions("handler_1_1").is_empty());
        }),
    ] {
        let start = Instant::now();
        build(&graph);
        println!("  {label:<44} {:>10.3?}", start.elapsed());
    }

    println!("\nqueries (mean of 20):");
    let exact = time("find_symbols exact name", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "handler_500_10",
            limit: 20,
            ..Default::default()
        })
    });
    assert!(!exact.is_empty(), "exact query must hit");

    let prefix = time("find_symbols prefix", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "handler_500",
            limit: 20,
            ..Default::default()
        })
    });
    assert!(!prefix.is_empty(), "prefix query must hit");

    time("find_symbols substring", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "ndler_500_1",
            limit: 20,
            ..Default::default()
        })
    });
    time("find_symbols fuzzy (subsequence)", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "h5001",
            limit: 20,
            ..Default::default()
        })
    });
    time("find_symbols qualified", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "Type3::handler_500_12",
            limit: 20,
            ..Default::default()
        })
    });
    time("find_symbols under a path prefix", 20, || {
        graph.find_symbols(&SymbolQuery {
            text: "handler",
            path_prefix: Some("src/pkg7"),
            limit: 20,
            ..Default::default()
        })
    });

    let callers = time("find_callers unqualified", 20, || {
        graph.find_callers("callee_100")
    });
    assert!(!callers.is_empty(), "callers query must hit");
    time("find_callers qualified", 20, || {
        graph.find_callers("Type2::callee_100")
    });
    time("find_callers miss", 20, || {
        graph.find_callers("nope_at_all")
    });

    let callees = time("find_callees", 20, || {
        graph.find_callees("handler_500_10", None)
    });
    assert!(!callees.is_empty(), "callees query must hit");
    time("find_callees scoped to one file", 20, || {
        graph.find_callees("handler_500_10", Some("src/pkg0/module500.rs"))
    });

    time("definitions", 20, || graph.definitions("handler_500_10"));
    time("stats", 20, || graph.stats());
    println!();
}
