//! What a workflow discovery reports: every script that could be launched,
//! every file that could not, and the shape of a launch.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::snapshot::SourceKind;

/// The extensions a workflow script's file may have: TypeScript, or JavaScript, which is
/// TypeScript too.
pub const SCRIPT_EXTENSIONS: [&str; 2] = ["ts", "js"];
/// The extension of the Rhai workflows earlier releases ran.
pub const RHAI_EXTENSION: &str = "rhai";
/// Why discovery refuses a `.rhai` file.
pub const RHAI_REFUSED: &str =
    "Rhai workflows no longer run. Rewrite this one in TypeScript: https://caudra.ai/docs/workflows/#write-one";

/// Whether `file_name` is where the script named `name` may live: `name.ts` or `name.js`.
pub fn is_script_file_of(name: &str, file_name: &str) -> bool {
    file_name
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|extension| SCRIPT_EXTENSIONS.contains(&extension))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub phases: Vec<String>,
    pub source_kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub digest: String,
    pub trusted: bool,
    /// Scopes holding a same-named script this entry takes precedence over.
    #[serde(default)]
    pub shadowed: Vec<SourceKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidEntry {
    pub path: String,
    pub source_kind: SourceKind,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCatalog {
    #[serde(default)]
    pub entries: Vec<CatalogEntry>,
    #[serde(default)]
    pub invalid: Vec<InvalidEntry>,
    /// Where a project script goes. Absent when the session has no project
    /// root, so a writer knows not to invent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<PathBuf>,
    /// Where a user script goes, resolved for this build and platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchRequest {
    pub name: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_budget: Option<u32>,
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("review.ts" => true; "typescript")]
    #[test_case("review.js" => true; "javascript")]
    #[test_case("review.rhai" => false; "rhai")]
    #[test_case("review.d.ts" => false; "declarations")]
    #[test_case("reviews.ts" => false; "longer_name")]
    #[test_case("review" => false; "no_extension")]
    fn a_script_lives_in_its_name_with_a_script_extension(file_name: &str) -> bool {
        is_script_file_of("review", file_name)
    }
}
