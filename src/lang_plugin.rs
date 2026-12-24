//! Phase 4: Language plugin mechanism and registry.
//!
//! Each supported language registers a [`LanguagePlugin`] describing its
//! Tree-sitter grammar, file extensions/names, scope separator, node-kind
//! mapping, and optional SCIP indexer command. All 18 original languages plus
//! Terraform (HCL) are registered through this single registry so adding a
//! new language never requires forking the core scanner or query engine.

use crate::tree_sitter_detector::Lang;
use std::sync::LazyLock;
use tree_sitter::Language;

/// Declarative summary of Tree-sitter node kinds a language plugin handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeKindMap {
    /// AST node kinds that declare symbols (functions, types, resources, ...).
    pub declarations: &'static [&'static str],
    /// AST node kinds that represent calls or cross-symbol references.
    pub references: &'static [&'static str],
    /// AST node kinds that introduce module/source imports.
    pub imports: &'static [&'static str],
}

/// Plugin interface implemented by every registered language.
pub trait LanguagePlugin: Send + Sync {
    fn lang(&self) -> Lang;
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn filenames(&self) -> &'static [&'static str] {
        &[]
    }
    fn scope_separator(&self) -> &'static str;
    fn grammar(&self) -> Language;
    fn node_kinds(&self) -> NodeKindMap;
    /// Optional default SCIP indexer binary/command (e.g. `scip-typescript index`).
    fn scip_indexer(&self) -> Option<&'static str> {
        None
    }
}

/// Built-in static plugin backed by descriptor fields and a grammar constructor.
struct BuiltinPlugin {
    lang: Lang,
    id: &'static str,
    name: &'static str,
    exts: &'static [&'static str],
    filenames: &'static [&'static str],
    sep: &'static str,
    grammar: fn() -> Language,
    node_kinds: NodeKindMap,
    scip_indexer: Option<&'static str>,
}

impl LanguagePlugin for BuiltinPlugin {
    fn lang(&self) -> Lang {
        self.lang
    }
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> &'static str {
        self.name
    }
    fn extensions(&self) -> &'static [&'static str] {
        self.exts
    }
    fn filenames(&self) -> &'static [&'static str] {
        self.filenames
    }
    fn scope_separator(&self) -> &'static str {
        self.sep
    }
    fn grammar(&self) -> Language {
        (self.grammar)()
    }
    fn node_kinds(&self) -> NodeKindMap {
        self.node_kinds
    }
    fn scip_indexer(&self) -> Option<&'static str> {
        self.scip_indexer
    }
}

/// Registry holding all installed language plugins.
pub struct LanguageRegistry {
    plugins: Vec<Box<dyn LanguagePlugin>>,
}

impl LanguageRegistry {
    /// Build a registry containing the 18 core languages plus Terraform (HCL).
    pub fn with_builtins() -> Self {
        let mut reg = Self {
            plugins: Vec::with_capacity(19),
        };
        for spec in BUILTINS {
            reg.register(Box::new(BuiltinPlugin {
                lang: spec.lang,
                id: spec.id,
                name: spec.name,
                exts: spec.exts,
                filenames: spec.filenames,
                sep: spec.sep,
                grammar: spec.grammar,
                node_kinds: spec.node_kinds,
                scip_indexer: spec.scip_indexer,
            }));
        }
        reg
    }

    /// Register a language plugin.
    pub fn register(&mut self, plugin: Box<dyn LanguagePlugin>) {
        self.plugins.push(plugin);
    }

    /// All registered plugins in display order.
    pub fn all(&self) -> &[Box<dyn LanguagePlugin>] {
        &self.plugins
    }

    /// Look up a plugin by [`Lang`].
    pub fn by_lang(&self, lang: Lang) -> &dyn LanguagePlugin {
        self.plugins
            .iter()
            .find(|p| p.lang() == lang)
            .map(AsRef::as_ref)
            .expect("every Lang has a registered plugin")
    }

    /// Look up a plugin by file extension (case-insensitive, without dot).
    pub fn by_ext(&self, ext: &str) -> Option<&dyn LanguagePlugin> {
        self.plugins
            .iter()
            .find(|p| p.extensions().iter().any(|e| e.eq_ignore_ascii_case(ext)))
            .map(AsRef::as_ref)
    }

    /// Look up a plugin by file path (whole filename first, then extension).
    pub fn by_path(&self, path: &str) -> Option<&dyn LanguagePlugin> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        if let Some(p) = self.plugins.iter().find(|p| p.filenames().contains(&name)) {
            return Some(p.as_ref());
        }
        let (_, ext) = name.rsplit_once('.')?;
        self.by_ext(ext)
    }

    /// Optional SCIP indexer command registered for `lang`.
    pub fn scip_indexer(&self, lang: Lang) -> Option<&'static str> {
        self.by_lang(lang).scip_indexer()
    }
}

struct BuiltinSpec {
    lang: Lang,
    id: &'static str,
    name: &'static str,
    exts: &'static [&'static str],
    filenames: &'static [&'static str],
    sep: &'static str,
    grammar: fn() -> Language,
    node_kinds: NodeKindMap,
    scip_indexer: Option<&'static str>,
}

const BUILTINS: &[BuiltinSpec] = &[
    BuiltinSpec {
        lang: Lang::Rust,
        id: "rust",
        name: "Rust",
        exts: &["rs"],
        filenames: &[],
        sep: "::",
        grammar: || tree_sitter_rust::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_item", "struct_item", "enum_item", "trait_item", "impl_item", "mod_item", "const_item", "type_item"],
            references: &["call_expression", "macro_invocation"],
            imports: &["use_declaration"],
        },
        scip_indexer: Some("rust-analyzer scip ."),
    },
    BuiltinSpec {
        lang: Lang::Python,
        id: "python",
        name: "Python",
        exts: &["py", "pyi"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_python::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_definition", "class_definition"],
            references: &["call"],
            imports: &["import_statement", "import_from_statement"],
        },
        scip_indexer: Some("scip-python index ."),
    },
    BuiltinSpec {
        lang: Lang::TypeScript,
        id: "typescript",
        name: "TypeScript",
        exts: &["ts", "mts", "cts"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_declaration", "class_declaration", "interface_declaration", "type_alias_declaration", "enum_declaration", "method_definition"],
            references: &["call_expression", "new_expression"],
            imports: &["import_statement"],
        },
        scip_indexer: Some("scip-typescript index"),
    },
    BuiltinSpec {
        lang: Lang::Tsx,
        id: "tsx",
        name: "TSX",
        exts: &["tsx"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_typescript::LANGUAGE_TSX.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_declaration", "class_declaration", "interface_declaration", "type_alias_declaration", "method_definition"],
            references: &["call_expression", "new_expression", "jsx_opening_element", "jsx_self_closing_element"],
            imports: &["import_statement"],
        },
        scip_indexer: Some("scip-typescript index"),
    },
    BuiltinSpec {
        lang: Lang::JavaScript,
        id: "javascript",
        name: "JavaScript",
        exts: &["js", "jsx", "mjs", "cjs"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_javascript::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_declaration", "class_declaration", "method_definition"],
            references: &["call_expression", "new_expression"],
            imports: &["import_statement"],
        },
        scip_indexer: Some("scip-typescript index"),
    },
    BuiltinSpec {
        lang: Lang::Go,
        id: "go",
        name: "Go",
        exts: &["go"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_go::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_declaration", "method_declaration", "type_declaration"],
            references: &["call_expression"],
            imports: &["import_declaration"],
        },
        scip_indexer: Some("scip-go"),
    },
    BuiltinSpec {
        lang: Lang::Java,
        id: "java",
        name: "Java",
        exts: &["java"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_java::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_declaration", "interface_declaration", "enum_declaration", "method_declaration", "constructor_declaration"],
            references: &["method_invocation", "object_creation_expression"],
            imports: &["import_declaration"],
        },
        scip_indexer: Some("scip-java index"),
    },
    BuiltinSpec {
        lang: Lang::C,
        id: "c",
        name: "C",
        exts: &["c"],
        filenames: &[],
        sep: "::",
        grammar: || tree_sitter_c::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_definition", "struct_specifier", "enum_specifier", "type_definition"],
            references: &["call_expression"],
            imports: &["preproc_include"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Cpp,
        id: "cpp",
        name: "C++",
        exts: &["cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h"],
        filenames: &[],
        sep: "::",
        grammar: || tree_sitter_cpp::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_definition", "class_specifier", "struct_specifier", "namespace_definition"],
            references: &["call_expression"],
            imports: &["preproc_include"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::CSharp,
        id: "csharp",
        name: "C#",
        exts: &["cs"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_c_sharp::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_declaration", "interface_declaration", "struct_declaration", "enum_declaration", "method_declaration"],
            references: &["invocation_expression", "object_creation_expression"],
            imports: &["using_directive"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Ruby,
        id: "ruby",
        name: "Ruby",
        exts: &["rb", "rake", "gemspec"],
        filenames: &[
            "Rakefile",
            "Gemfile",
            "Guardfile",
            "Capfile",
            "Vagrantfile",
            "Podfile",
            "Brewfile",
        ],
        sep: "#",
        grammar: || tree_sitter_ruby::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class", "module", "method", "singleton_method"],
            references: &["call", "method_call"],
            imports: &["call"],
        },
        scip_indexer: Some("scip-ruby"),
    },
    BuiltinSpec {
        lang: Lang::Php,
        id: "php",
        name: "PHP",
        exts: &["php", "phtml"],
        filenames: &[],
        sep: "::",
        grammar: || tree_sitter_php::LANGUAGE_PHP.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_declaration", "interface_declaration", "trait_declaration", "function_definition", "method_declaration"],
            references: &["function_call_expression", "member_call_expression", "scoped_call_expression"],
            imports: &["namespace_use_declaration"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Kotlin,
        id: "kotlin",
        name: "Kotlin",
        exts: &["kt", "kts"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_kotlin_ng::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_declaration", "object_declaration", "function_declaration"],
            references: &["call_expression"],
            imports: &["import_header"],
        },
        scip_indexer: Some("scip-java index"),
    },
    BuiltinSpec {
        lang: Lang::Swift,
        id: "swift",
        name: "Swift",
        exts: &["swift"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_swift::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_declaration", "protocol_declaration", "function_declaration"],
            references: &["call_expression"],
            imports: &["import_declaration"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Scala,
        id: "scala",
        name: "Scala",
        exts: &["scala", "sc"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_scala::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_definition", "object_definition", "trait_definition", "function_definition"],
            references: &["call_expression"],
            imports: &["import_declaration"],
        },
        scip_indexer: Some("scip-java index"),
    },
    BuiltinSpec {
        lang: Lang::Dart,
        id: "dart",
        name: "Dart",
        exts: &["dart"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_dart::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["class_definition", "mixin_declaration", "function_signature", "method_signature"],
            references: &["identifier"],
            imports: &["import_or_export"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Elixir,
        id: "elixir",
        name: "Elixir",
        exts: &["ex", "exs"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_elixir::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["call"],
            references: &["call"],
            imports: &["call"],
        },
        scip_indexer: None,
    },
    BuiltinSpec {
        lang: Lang::Lua,
        id: "lua",
        name: "Lua",
        exts: &["lua"],
        filenames: &[],
        sep: ".",
        grammar: || tree_sitter_lua::LANGUAGE.into(),
        node_kinds: NodeKindMap {
            declarations: &["function_declaration", "function_definition_statement"],
            references: &["function_call"],
            imports: &["function_call"],
        },
        scip_indexer: None,
    },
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
];

static REGISTRY: LazyLock<LanguageRegistry> = LazyLock::new(LanguageRegistry::with_builtins);

/// Global language plugin registry.
pub fn registry() -> &'static LanguageRegistry {
    &REGISTRY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_contains_all_19_languages_including_terraform() {
        let reg = registry();
        assert_eq!(reg.all().len(), 19);
        assert_eq!(reg.by_ext("tf").unwrap().lang(), Lang::Terraform);
        assert_eq!(reg.by_ext("hcl").unwrap().lang(), Lang::Terraform);
        assert_eq!(
            reg.scip_indexer(Lang::TypeScript),
            Some("scip-typescript index")
        );
        assert_eq!(reg.scip_indexer(Lang::Python), Some("scip-python index ."));
        assert_eq!(reg.scip_indexer(Lang::Terraform), None);
    }

    #[test]
    fn every_registered_plugin_has_valid_grammar_and_node_kinds() {
        for plugin in registry().all() {
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&plugin.grammar())
                .unwrap_or_else(|e| panic!("{}: incompatible grammar: {e}", plugin.name()));
            let nk = plugin.node_kinds();
            assert!(!nk.declarations.is_empty(), "{} declarations empty", plugin.name());
            assert!(!nk.references.is_empty(), "{} references empty", plugin.name());
        }
    }
}
