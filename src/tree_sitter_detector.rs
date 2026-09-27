//! Language registry — the single source of truth mapping file extensions to
//! tree-sitter grammars. The scanner, the extractors, and the MCP tools all
//! consult this table, so "supported" means exactly one thing everywhere.
//!
//! Adding a language is one [`Spec`] row plus a visitor in
//! [`crate::structural`]; everything else (scanning, stats, tool errors,
//! completions) follows from the table.

use serde::{Deserialize, Serialize};
use tree_sitter::Language;

/// A language with a structural extractor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Rust,
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    Java,
    C,
    Cpp,
    CSharp,
    Ruby,
    Php,
    Kotlin,
    Swift,
    Scala,
    Dart,
    Elixir,
    Lua,
}

/// One row of the registry.
struct Spec {
    lang: Lang,
    /// Human-readable name, also the key in index statistics.
    name: &'static str,
    /// Extensions, lowercase and without the dot.
    exts: &'static [&'static str],
    /// Whole file names that imply this language whatever their extension.
    filenames: &'static [&'static str],
    /// Separator between a container and its member in qualified names.
    sep: &'static str,
    grammar: fn() -> Language,
}

/// The registry. Order is display order.
#[rustfmt::skip]
const SPECS: &[Spec] = &[
    Spec { lang: Lang::Rust, name: "Rust", exts: &["rs"], filenames: &[], sep: "::",
           grammar: || tree_sitter_rust::LANGUAGE.into() },
    Spec { lang: Lang::Python, name: "Python", exts: &["py", "pyi"], filenames: &[], sep: ".",
           grammar: || tree_sitter_python::LANGUAGE.into() },
    Spec { lang: Lang::TypeScript, name: "TypeScript", exts: &["ts", "mts", "cts"], filenames: &[], sep: ".",
           grammar: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into() },
    Spec { lang: Lang::Tsx, name: "TSX", exts: &["tsx"], filenames: &[], sep: ".",
           grammar: || tree_sitter_typescript::LANGUAGE_TSX.into() },
    Spec { lang: Lang::JavaScript, name: "JavaScript", exts: &["js", "jsx", "mjs", "cjs"], filenames: &[], sep: ".",
           grammar: || tree_sitter_javascript::LANGUAGE.into() },
    Spec { lang: Lang::Go, name: "Go", exts: &["go"], filenames: &[], sep: ".",
           grammar: || tree_sitter_go::LANGUAGE.into() },
    Spec { lang: Lang::Java, name: "Java", exts: &["java"], filenames: &[], sep: ".",
           grammar: || tree_sitter_java::LANGUAGE.into() },
    Spec { lang: Lang::C, name: "C", exts: &["c"], filenames: &[], sep: "::",
           grammar: || tree_sitter_c::LANGUAGE.into() },
    // `.h` belongs to the C++ grammar: it accepts C, so a C++ header parses
    // correctly and a C header loses nothing.
    Spec { lang: Lang::Cpp, name: "C++", exts: &["cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h"], filenames: &[], sep: "::",
           grammar: || tree_sitter_cpp::LANGUAGE.into() },
    Spec { lang: Lang::CSharp, name: "C#", exts: &["cs"], filenames: &[], sep: ".",
           grammar: || tree_sitter_c_sharp::LANGUAGE.into() },
    Spec { lang: Lang::Ruby, name: "Ruby", exts: &["rb", "rake", "gemspec"],
           filenames: &["Rakefile", "Gemfile", "Guardfile", "Capfile", "Vagrantfile", "Podfile", "Brewfile"],
           sep: "#", grammar: || tree_sitter_ruby::LANGUAGE.into() },
    Spec { lang: Lang::Php, name: "PHP", exts: &["php", "phtml"], filenames: &[], sep: "::",
           grammar: || tree_sitter_php::LANGUAGE_PHP.into() },
    Spec { lang: Lang::Kotlin, name: "Kotlin", exts: &["kt", "kts"], filenames: &[], sep: ".",
           grammar: || tree_sitter_kotlin_ng::LANGUAGE.into() },
    Spec { lang: Lang::Swift, name: "Swift", exts: &["swift"], filenames: &[], sep: ".",
           grammar: || tree_sitter_swift::LANGUAGE.into() },
    Spec { lang: Lang::Scala, name: "Scala", exts: &["scala", "sc"], filenames: &[], sep: ".",
           grammar: || tree_sitter_scala::LANGUAGE.into() },
    Spec { lang: Lang::Dart, name: "Dart", exts: &["dart"], filenames: &[], sep: ".",
           grammar: || tree_sitter_dart::LANGUAGE.into() },
    Spec { lang: Lang::Elixir, name: "Elixir", exts: &["ex", "exs"], filenames: &[], sep: ".",
           grammar: || tree_sitter_elixir::LANGUAGE.into() },
    Spec { lang: Lang::Lua, name: "Lua", exts: &["lua"], filenames: &[], sep: ".",
           grammar: || tree_sitter_lua::LANGUAGE.into() },
];

/// Every supported language, in display order.
pub const ALL: &[Lang] = &[
    Lang::Rust,
    Lang::Python,
    Lang::TypeScript,
    Lang::Tsx,
    Lang::JavaScript,
    Lang::Go,
    Lang::Java,
    Lang::C,
    Lang::Cpp,
    Lang::CSharp,
    Lang::Ruby,
    Lang::Php,
    Lang::Kotlin,
    Lang::Swift,
    Lang::Scala,
    Lang::Dart,
    Lang::Elixir,
    Lang::Lua,
];

impl Lang {
    fn spec(self) -> &'static Spec {
        // The table is tiny and `spec_table_covers_every_language` proves the
        // lookup never fails.
        SPECS
            .iter()
            .find(|s| s.lang == self)
            .expect("every Lang has a registry row")
    }

    /// Map a file extension (case-insensitive, without the dot) to a language.
    pub fn from_ext(ext: &str) -> Option<Lang> {
        SPECS
            .iter()
            .find(|s| s.exts.iter().any(|e| e.eq_ignore_ascii_case(ext)))
            .map(|s| s.lang)
    }

    /// Map a path (relative or absolute) to a language: by whole file name
    /// first (`Rakefile`), then by extension.
    pub fn from_path(path: &str) -> Option<Lang> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        if let Some(spec) = SPECS.iter().find(|s| s.filenames.contains(&name)) {
            return Some(spec.lang);
        }
        let (_, ext) = name.rsplit_once('.')?;
        Lang::from_ext(ext)
    }

    /// File extensions handled by this language.
    pub fn extensions(self) -> &'static [&'static str] {
        self.spec().exts
    }

    /// Whole file names handled by this language.
    pub fn filenames(self) -> &'static [&'static str] {
        self.spec().filenames
    }

    /// Human-readable language name.
    pub fn name(self) -> &'static str {
        self.spec().name
    }

    /// The tree-sitter grammar for this language.
    pub fn grammar(self) -> Language {
        (self.spec().grammar)()
    }

    /// Separator used when qualifying a member with its container
    /// (`Type::method` in Rust, `Class.method` elsewhere). Queries accept
    /// either — see [`crate::structural::normalize_qualified`].
    pub fn scope_separator(self) -> &'static str {
        self.spec().sep
    }

    /// Is this one of the ECMAScript dialects?
    pub fn is_ecmascript(self) -> bool {
        matches!(self, Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
    }
}

impl std::fmt::Display for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Is this extension handled by a structural extractor?
pub fn is_supported_ext(ext: &str) -> bool {
    Lang::from_ext(ext).is_some()
}

/// Every whole file name that implies a language.
pub fn supported_filenames() -> impl Iterator<Item = &'static str> {
    SPECS.iter().flat_map(|s| s.filenames.iter().copied())
}

/// Every supported extension, flattened.
pub fn supported_extensions() -> impl Iterator<Item = &'static str> {
    SPECS.iter().flat_map(|s| s.exts.iter().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_extension() {
        assert_eq!(Lang::from_ext("rs"), Some(Lang::Rust));
        assert_eq!(Lang::from_ext("ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_ext("mts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_ext("tsx"), Some(Lang::Tsx));
        assert_eq!(Lang::from_ext("cjs"), Some(Lang::JavaScript));
        assert_eq!(Lang::from_ext("py"), Some(Lang::Python));
        assert_eq!(Lang::from_ext("go"), Some(Lang::Go));
        assert_eq!(Lang::from_ext("java"), Some(Lang::Java));
        assert_eq!(Lang::from_ext("c"), Some(Lang::C));
        assert_eq!(Lang::from_ext("cpp"), Some(Lang::Cpp));
        assert_eq!(Lang::from_ext("cc"), Some(Lang::Cpp));
        // A header is parsed as C++ whichever language wrote it.
        assert_eq!(Lang::from_ext("h"), Some(Lang::Cpp));
        assert_eq!(Lang::from_ext("hpp"), Some(Lang::Cpp));
        assert_eq!(Lang::from_ext("cs"), Some(Lang::CSharp));
        assert_eq!(Lang::from_ext("rb"), Some(Lang::Ruby));
        assert_eq!(Lang::from_ext("php"), Some(Lang::Php));
        assert_eq!(Lang::from_ext("kt"), Some(Lang::Kotlin));
        assert_eq!(Lang::from_ext("kts"), Some(Lang::Kotlin));
        assert_eq!(Lang::from_ext("swift"), Some(Lang::Swift));
        assert_eq!(Lang::from_ext("scala"), Some(Lang::Scala));
        assert_eq!(Lang::from_ext("dart"), Some(Lang::Dart));
        assert_eq!(Lang::from_ext("ex"), Some(Lang::Elixir));
        assert_eq!(Lang::from_ext("exs"), Some(Lang::Elixir));
        assert_eq!(Lang::from_ext("lua"), Some(Lang::Lua));
    }

    #[test]
    fn extension_match_is_case_insensitive() {
        assert_eq!(Lang::from_ext("RS"), Some(Lang::Rust));
        assert_eq!(Lang::from_path("src/App.TSX"), Some(Lang::Tsx));
        assert_eq!(Lang::from_path("Main.Java"), Some(Lang::Java));
    }

    #[test]
    fn unknown_extension_returns_none() {
        assert_eq!(Lang::from_ext("xyz"), None);
        assert_eq!(Lang::from_path("Makefile"), None);
        assert!(!is_supported_ext("md"));
    }

    #[test]
    fn from_path_uses_last_component() {
        assert_eq!(Lang::from_path("a.b/c/main.go"), Some(Lang::Go));
        assert_eq!(Lang::from_path("dir.rs/README"), None);
    }

    #[test]
    fn extensionless_ruby_files_are_detected_by_name() {
        assert_eq!(Lang::from_path("Rakefile"), Some(Lang::Ruby));
        assert_eq!(Lang::from_path("app/Gemfile"), Some(Lang::Ruby));
        assert_eq!(Lang::from_path("Vagrantfile"), Some(Lang::Ruby));
        assert_eq!(Lang::from_path("db/migrate.rake"), Some(Lang::Ruby));
        // The convention is capitalised; `gemfile` is not it.
        assert_eq!(Lang::from_path("gemfile"), None);
    }

    #[test]
    fn every_grammar_loads_into_a_parser() {
        for lang in ALL {
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&lang.grammar())
                .unwrap_or_else(|e| panic!("{lang}: incompatible grammar: {e}"));
        }
    }

    #[test]
    fn spec_table_covers_every_language() {
        assert_eq!(SPECS.len(), ALL.len(), "SPECS and ALL disagree");
        for lang in ALL {
            assert_eq!(
                SPECS.iter().filter(|s| s.lang == *lang).count(),
                1,
                "{lang} must have exactly one registry row"
            );
            assert!(!lang.name().is_empty());
            assert!(!lang.extensions().is_empty(), "{lang} claims no extensions");
        }
    }

    #[test]
    fn extensions_are_unique_across_languages() {
        let mut names = std::collections::HashSet::new();
        for name in supported_filenames() {
            assert!(names.insert(name), "file name {name} claimed twice");
        }
        let mut seen = std::collections::HashSet::new();
        for ext in supported_extensions() {
            assert_eq!(ext, ext.to_ascii_lowercase(), "{ext} must be lowercase");
            assert!(seen.insert(ext), "extension {ext} claimed twice");
        }
    }
}
