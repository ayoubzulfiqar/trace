//! Language registry — delegates to [`crate::lang_plugin::registry()`] so the
//! scanner, extractors, and MCP tools share one source of truth.
//!
//! Adding a language means registering a [`crate::lang_plugin::LanguagePlugin`]
//! and adding its AST visitor in [`crate::structural`].

use crate::lang_plugin::registry;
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
    Terraform,
}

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
    Lang::Terraform,
];

impl Lang {
    /// Map a file extension (case-insensitive, without the dot) to a language.
    pub fn from_ext(ext: &str) -> Option<Lang> {
        registry().by_ext(ext).map(|p| p.lang())
    }

    /// Map a path (relative or absolute) to a language: by whole file name
    /// first (`Rakefile`), then by extension.
    pub fn from_path(path: &str) -> Option<Lang> {
        registry().by_path(path).map(|p| p.lang())
    }

    /// File extensions handled by this language.
    pub fn extensions(self) -> &'static [&'static str] {
        registry().by_lang(self).extensions()
    }

    /// Whole file names handled by this language.
    pub fn filenames(self) -> &'static [&'static str] {
        registry().by_lang(self).filenames()
    }

    /// Human-readable language name.
    pub fn name(self) -> &'static str {
        registry().by_lang(self).name()
    }

    /// The tree-sitter grammar for this language.
    pub fn grammar(self) -> Language {
        registry().by_lang(self).grammar()
    }

    /// Separator used when qualifying a member with its container
    /// (`Type::method` in Rust, `Class.method` elsewhere). Queries accept
    /// either — see [`crate::structural::normalize_qualified`].
    pub fn scope_separator(self) -> &'static str {
        registry().by_lang(self).scope_separator()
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
    registry()
        .all()
        .iter()
        .flat_map(|p| p.filenames().iter().copied())
}

/// Every supported extension, flattened.
pub fn supported_extensions() -> impl Iterator<Item = &'static str> {
    registry()
        .all()
        .iter()
        .flat_map(|p| p.extensions().iter().copied())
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
        assert_eq!(Lang::from_ext("tf"), Some(Lang::Terraform));
        assert_eq!(Lang::from_ext("hcl"), Some(Lang::Terraform));
        assert_eq!(Lang::from_ext("tfvars"), Some(Lang::Terraform));
    }

    #[test]
    fn extension_match_is_case_insensitive() {
        assert_eq!(Lang::from_ext("RS"), Some(Lang::Rust));
        assert_eq!(Lang::from_path("src/App.TSX"), Some(Lang::Tsx));
        assert_eq!(Lang::from_path("Main.Java"), Some(Lang::Java));
        assert_eq!(Lang::from_path("infra/main.TF"), Some(Lang::Terraform));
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
        assert_eq!(registry().all().len(), ALL.len(), "registry and ALL disagree");
        for lang in ALL {
            assert_eq!(
                registry().all().iter().filter(|p| p.lang() == *lang).count(),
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
