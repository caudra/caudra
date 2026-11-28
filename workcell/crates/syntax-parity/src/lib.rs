//! Native tree-sitter, which no host crate links, for checking the syntax guest against it: each
//! grammar as native tree-sitter loads it, from the same crate versions the guest compiles.

use workcell_syntax_runtime::Grammar;

pub fn native(grammar: Grammar) -> tree_sitter::Language {
    match grammar {
        Grammar::Astro => tree_sitter_astro_next::LANGUAGE.into(),
        Grammar::Bash => tree_sitter_bash::LANGUAGE.into(),
        Grammar::C => tree_sitter_c::LANGUAGE.into(),
        Grammar::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Grammar::Cmake => tree_sitter_cmake::LANGUAGE.into(),
        Grammar::Containerfile => tree_sitter_containerfile::LANGUAGE.into(),
        Grammar::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Grammar::Css => tree_sitter_css::LANGUAGE.into(),
        Grammar::Cuda => tree_sitter_cuda::LANGUAGE.into(),
        Grammar::Dart => tree_sitter_dart::LANGUAGE.into(),
        Grammar::Elixir => tree_sitter_elixir::LANGUAGE.into(),
        Grammar::Gleam => tree_sitter_gleam::LANGUAGE.into(),
        Grammar::Go => tree_sitter_go::LANGUAGE.into(),
        Grammar::Hcl => tree_sitter_hcl::LANGUAGE.into(),
        Grammar::Html => tree_sitter_html::LANGUAGE.into(),
        Grammar::Java => tree_sitter_java::LANGUAGE.into(),
        Grammar::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Grammar::Json => tree_sitter_json::LANGUAGE.into(),
        Grammar::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
        Grammar::Lua => tree_sitter_lua::LANGUAGE.into(),
        Grammar::Make => tree_sitter_make::LANGUAGE.into(),
        Grammar::Markdown => tree_sitter_md::LANGUAGE.into(),
        Grammar::Nix => tree_sitter_nix::LANGUAGE.into(),
        Grammar::ObjectiveC => tree_sitter_objc::LANGUAGE.into(),
        Grammar::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Grammar::Proto => tree_sitter_proto::LANGUAGE.into(),
        Grammar::Python => tree_sitter_python::LANGUAGE.into(),
        Grammar::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        Grammar::Rust => tree_sitter_rust::LANGUAGE.into(),
        Grammar::Scala => tree_sitter_scala::LANGUAGE.into(),
        Grammar::Sql => tree_sitter_sequel::LANGUAGE.into(),
        Grammar::Starlark => tree_sitter_starlark::LANGUAGE.into(),
        Grammar::Swift => tree_sitter_swift::LANGUAGE.into(),
        Grammar::TlaPlus => tree_sitter_tlaplus::LANGUAGE.into(),
        Grammar::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        Grammar::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Grammar::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Grammar::Xml => tree_sitter_xml::LANGUAGE_XML.into(),
        Grammar::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        Grammar::Zig => tree_sitter_zig::LANGUAGE.into(),
    }
}
