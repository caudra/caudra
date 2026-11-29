mod bash;
mod bazel;
mod c;
mod cmake;
mod common;
mod containerfile;
mod cpp;
mod csharp;
mod css;
mod dart;
mod elixir;
mod gleam;
mod go;
mod hcl;
mod html;
mod java;
mod json;
mod kotlin;
mod lua;
mod make;
mod markdown;
mod nix;
mod objc;
mod php;
mod proto;
mod python;
mod ruby;
mod rust;
mod scala;
mod sql;
mod swift;
mod tlaplus;
mod toml;
mod typescript;
mod typst;
mod xml;
mod yaml;
mod zig;

use workcell_syntax_runtime::Node;

use super::{Language, model::ParsedSkeleton, traversal::Context};
use common::{ExtractResult, LanguageSpec, extract_default};

const DECLARATOR_FIELD: &str = "declarator";
const NAME_FIELD: &str = "name";
const OPERAND_FIELD: &str = "operand";
const OPERATOR_FIELD: &str = "operator";
const TARGET_FIELD: &str = "target";
/// Every field an extractor looks up with `Node::child_by_field_name`, the only lookups whose
/// native answers the syntax guest checks. `Context::field` reads the fields a cursor reports and
/// needs no check.
pub(super) const LOOKED_UP_FIELDS: &[&str] = &[
    DECLARATOR_FIELD,
    NAME_FIELD,
    OPERAND_FIELD,
    OPERATOR_FIELD,
    TARGET_FIELD,
];

pub(super) fn extract(
    language: Language,
    root: Node<'_>,
    context: &Context<'_>,
) -> ExtractResult<ParsedSkeleton> {
    match language {
        Language::Html => html::extract(root, context),
        Language::Markdown => markdown::extract(root, context),
        Language::BazelBuild => bazel::extract_build(root, context),
        Language::BazelModule => bazel::extract_module(root, context),
        Language::BazelBzl => bazel::extract_bzl(root, context),
        Language::Nix => nix::extract(root, context),
        Language::Toml => toml::extract(root, context),
        Language::Yaml => yaml::extract(root, context),
        Language::Css => css::extract(root, context),
        Language::Json => json::extract(root, context),
        Language::Hcl => hcl::extract(root, context),
        Language::Containerfile => containerfile::extract(root, context),
        Language::Make => make::extract(root, context),
        Language::Xml => xml::extract(root, context),
        Language::TlaPlus => tlaplus::extract(root, context),
        Language::Typst => typst::extract(root, context),
        _ => extract_default(root, context, spec(language)),
    }
}

fn spec(language: Language) -> LanguageSpec {
    match language {
        Language::Rust => rust::spec(),
        Language::Python => python::spec(),
        Language::TypeScript | Language::Tsx | Language::JavaScript => typescript::spec(),
        Language::Gleam => gleam::spec(),
        Language::Go => go::spec(),
        Language::Java => java::spec(),
        Language::C => c::spec(),
        Language::Cpp | Language::Cuda => cpp::spec(),
        Language::ObjC => objc::spec(),
        Language::CSharp => csharp::spec(),
        Language::Ruby => ruby::spec(),
        Language::Php => php::spec(),
        Language::Swift => swift::spec(),
        Language::Kotlin => kotlin::spec(),
        Language::Scala => scala::spec(),
        Language::Bash => bash::spec(),
        Language::Lua => lua::spec(),
        Language::Elixir => elixir::spec(),
        Language::Zig => zig::spec(),
        Language::Dart => dart::spec(),
        Language::Sql => sql::spec(),
        Language::CMake => cmake::spec(),
        Language::Protobuf => proto::spec(),
        Language::Html
        | Language::Markdown
        | Language::BazelBuild
        | Language::BazelModule
        | Language::BazelBzl
        | Language::Nix
        | Language::Toml
        | Language::Yaml
        | Language::Css
        | Language::Json
        | Language::Hcl
        | Language::Containerfile
        | Language::Make
        | Language::Xml
        | Language::TlaPlus
        | Language::Typst => unreachable!("custom extractor requested as a default extractor"),
    }
}
