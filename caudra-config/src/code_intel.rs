//! `[code_intel]`: syntax diagnostics and approximate navigation for the web editor and, when asked
//! for, for agents.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{ConfigField, ConfigValue};

pub const CODE_INTEL_TABLE: &str = "code_intel";
pub const WEB_FIELD: &str = "web";
pub const EDIT_FEEDBACK_FIELD: &str = "edit_feedback";
pub const TOOL_FIELD: &str = "tool";
pub const MAX_FILES_FIELD: &str = "max_files";
pub const DEFAULT_MAX_FILES: usize = 20_000;
pub const MIN_MAX_FILES: usize = 1;
pub const MAX_MAX_FILES: usize = 200_000;

/// The `[code_intel]` table as written.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct CodeIntelFileConfig {
    pub web: Option<bool>,
    pub edit_feedback: Option<EditFeedback>,
    pub tool: Option<bool>,
    pub max_files: Option<usize>,
}

impl CodeIntelFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.web.is_some() {
            self.web = overlay.web;
        }
        if overlay.edit_feedback.is_some() {
            self.edit_feedback = overlay.edit_feedback;
        }
        if overlay.tool.is_some() {
            self.tool = overlay.tool;
        }
        if overlay.max_files.is_some() {
            self.max_files = overlay.max_files;
        }
    }
}

/// What `file_write`, `file_edit` and `file_apply_patch` add to their result about the code they
/// changed.
#[derive(Deserialize, Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EditFeedback {
    #[default]
    Off,
    /// Syntax errors the edit introduced or resolved.
    Syntax,
    /// Also the symbols it added, removed or changed, with caller counts.
    Symbols,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CodeIntelConfig {
    pub web: bool,
    pub edit_feedback: EditFeedback,
    pub tool: bool,
    pub max_files: usize,
}

impl Default for CodeIntelConfig {
    fn default() -> Self {
        Self {
            web: true,
            edit_feedback: EditFeedback::Off,
            tool: false,
            max_files: DEFAULT_MAX_FILES,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "invalid config: code_intel.{MAX_FILES_FIELD}: {0} must be from {MIN_MAX_FILES} to {MAX_MAX_FILES}"
)]
pub struct CodeIntelConfigError(usize);

impl CodeIntelConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: WEB_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(true),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Syntax diagnostics, completion, hover and navigation in the editor of `caudra serve`",
            ..ConfigField::SHARED
        },
        ConfigField {
            name: EDIT_FEEDBACK_FIELD,
            ty: "string",
            default: ConfigValue::Str("off"),
            min: None,
            max: None,
            env: None,
            choices: &["off", "syntax", "symbols"],
            description: "What `file_write`, `file_edit` and `file_apply_patch` tell the model about the code they changed, in local sessions: `syntax` reports the syntax errors an edit introduced, and `symbols` also the definitions it added, removed or changed",
            ..ConfigField::SHARED
        },
        ConfigField {
            name: TOOL_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Give the model the read-only `code_intel` tool in local sessions: diagnostics, definitions, references, hover and symbol search",
            ..ConfigField::SHARED
        },
        ConfigField {
            name: MAX_FILES_FIELD,
            ty: "usize",
            default: ConfigValue::U64(DEFAULT_MAX_FILES as u64),
            min: Some(MIN_MAX_FILES as u64),
            max: Some(MAX_MAX_FILES as u64),
            env: None,
            choices: &[],
            description: "Most source files to index per project. Past it, Caudra indexes part of the project and reports the coverage as incomplete",
            ..ConfigField::SHARED
        },
    ];

    pub(crate) fn from_file(file: CodeIntelFileConfig) -> Result<Self, CodeIntelConfigError> {
        let defaults = Self::default();
        let max_files = file.max_files.unwrap_or(defaults.max_files);
        if !(MIN_MAX_FILES..=MAX_MAX_FILES).contains(&max_files) {
            return Err(CodeIntelConfigError(max_files));
        }
        Ok(Self {
            web: file.web.unwrap_or(defaults.web),
            edit_feedback: file.edit_feedback.unwrap_or(defaults.edit_feedback),
            tool: file.tool.unwrap_or(defaults.tool),
            max_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CodeIntelConfig, CodeIntelConfigError, CodeIntelFileConfig, EditFeedback, MAX_MAX_FILES,
    };
    use test_case::test_case;

    #[test]
    fn an_empty_table_resolves_to_the_defaults() {
        assert_eq!(
            CodeIntelConfig::from_file(CodeIntelFileConfig::default()).unwrap(),
            CodeIntelConfig::default()
        );
    }

    #[test]
    fn an_overlay_replaces_only_what_it_sets() {
        let mut base: CodeIntelFileConfig =
            toml::from_str("web = false\nedit_feedback = \"syntax\"").unwrap();
        base.merge(toml::from_str("edit_feedback = \"symbols\"\nmax_files = 10").unwrap());
        let config = CodeIntelConfig::from_file(base).unwrap();
        assert!(!config.web);
        assert_eq!(config.edit_feedback, EditFeedback::Symbols);
        assert_eq!(config.max_files, 10);
    }

    #[test_case(0; "zero")]
    #[test_case(MAX_MAX_FILES + 1; "over_the_ceiling")]
    fn max_files_out_of_range_is_refused(max_files: usize) {
        assert_eq!(
            CodeIntelConfig::from_file(CodeIntelFileConfig {
                max_files: Some(max_files),
                ..CodeIntelFileConfig::default()
            }),
            Err(CodeIntelConfigError(max_files))
        );
    }
}
