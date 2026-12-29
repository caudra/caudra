#[cfg(test)]
use caudra_storage::StateDir;

mod command_arity;
#[allow(dead_code)]
pub(crate) mod command_pattern;
pub mod command_readings;
pub mod executables;
pub mod pattern_matching;
pub mod pattern_recognition;
mod sed_script;
mod structured;
pub use caudra_storage::permission_state::{
    PermissionReview, PermissionReviewResource, PermissionReviewSource,
};
pub use caudra_storage::sessions::PermissionMode;
pub use command_pattern::{PatternFault, PatternGrade, PatternParts, grade_command_pattern};
pub use sed_script::{sed_only_prints, sed_written_files};
pub(crate) use structured::TRANSFER_KIND_ATTRIBUTE;
pub(crate) use structured::hex_encode;
pub use structured::{
    ALL_PROJECTS_HISTORY, AutoNote, AutopilotNote, BOARD_RESOURCE, COMMAND_EXACT_PREFIX,
    COMMAND_GROUP_PREFIX, COMMAND_OBSERVATION_ATTRIBUTE, COMMAND_OBSERVATION_BINDING_ATTRIBUTE,
    COMMAND_PATTERN_PREFIX, COMMAND_TEMPLATE_PREFIX, COMPOSABLE_SHELL_OPTIONS,
    COMPUTER_ACTION_ATTRIBUTE, COMPUTER_ATTRIBUTE, COMPUTER_CWD_ATTRIBUTE, COMPUTER_ENV_ATTRIBUTE,
    COMPUTER_OPTION, CONFINED_READ_AUTHORITY, ComposedAnswerError, ComposedRow, ComputerAction,
    EngineFlag, MCP_SERVER_READS_OPTION, MCP_SERVER_RESOURCE, NORMALIZED_COMMAND_ATTRIBUTE,
    OPACITY_ATTRIBUTE, PermissionAdvisory, PermissionArgumentConstraint,
    PermissionAuthorityProfile, PermissionCapabilityFamily, PermissionCaution,
    PermissionExecutorKind, PermissionLifetime, PermissionOptionGroup, PermissionPresentation,
    PermissionPreview, PermissionRequest, PermissionResource, PermissionResourceAccess,
    PermissionResourceConstraint, PermissionResourceKind, PermissionResourcePresentation,
    PermissionResourceSelector, PermissionRisk, PermissionRowGrant, PermissionRuleOption,
    PermissionRuleRecord, PermissionSubject, PolicyRule, PromptReason, READ_ONLY_MCP_TOOL_OPTION,
    ResourceCoverage, ResourceStanding, RuleOrigin, SESSION_HISTORY_READS_OPTION,
    SESSION_HISTORY_RESOURCE, SOURCE_NODE_ATTRIBUTE, ScriptLanguage, SelectedInputError,
    SelectedPermissionArgument, ShellOpacity, SpaceBlock, StructuredPermissionDecision,
    StructuredPermissionEffect, StructuredPermissionRule, TARGET_NODE_ATTRIBUTE,
    UnknownShellOpacity, all_in_computer, argument_constraint_matches, canonical_json,
    canonical_json_sha256, escape_json_pointer_segment, evaluate_structured_permission_rules,
    filesystem_permission_resource, json_pointer, mcp_permission_intent,
    permission_rule_covers_request, permission_rule_covers_resource,
    permission_rule_intersects_request, permission_rules_cover_request,
    permission_rules_resource_standing, prepared_command_binding, resource_constraint_matches,
    selected_input, selected_input_digest, selected_input_pointer, update_presentation_coverage,
};
pub use structured::{review, safe_preview_text};

pub mod editor;
mod manager;
pub(crate) use manager::PassiveDecisionRevision;
pub use manager::{PermissionManager, PermissionProjectFilter, RevokedRuleScope};
mod policy;
pub(crate) use policy::check_limits;
pub use policy::{
    ActivePolicyRule, COMPUTER_OWN_TERMINAL_ATTRIBUTE, COMPUTER_OWN_TERMINAL_VALUE,
    CONFINED_READ_ATTRIBUTE, CONFINED_READ_VALUE, CURRENT_PROJECT_ATTRIBUTE, CURRENT_PROJECT_VALUE,
    PERMISSION_DENIED_PREFIX, PermissionPolicyError, PluginRuleStore, VerifiedLocalSourceLocator,
};
use policy::{
    ConfiguredPolicy, SharedPermissionState, builtin_rules, code_run_rule, configured_policy,
    project_read_rules, shared_policy,
};
#[cfg(test)]
use policy::{builtin_structured_rules, configured_selector, is_shell_tool};
mod broker;
use broker::{
    PendingDecision, PendingPermission, PendingRegistration, PermissionBroker, remove_pending,
};
mod decisions;
#[cfg(test)]
pub(crate) use decisions::decision_state;
mod enforce;
#[cfg(test)]
use enforce::RequestCoverage;
pub use enforce::{PermissionError, UnaskedStanding};
mod answer;
use answer::lifetime_name;
pub use answer::{
    DECISION_SOURCE_AUTO, DECISION_SOURCE_AUTOPILOT_DENY, DECISION_SOURCE_AUTOPILOT_ONCE,
    DECISION_SOURCE_RULE, DECISION_SOURCE_USER_ABORT, DECISION_SOURCE_USER_ALWAYS,
    DECISION_SOURCE_USER_ONCE, DECISION_SOURCE_USER_SESSION, DECISION_SOURCE_YOLO,
    DEFAULT_DENY_GUIDANCE, PERMISSION_NOT_SAVED, PermissionAnswer,
};
mod diagnostics;
use diagnostics::{
    PERMISSION_LOG_TARGET, PROMPT_LOG_MAX_RESOURCES, answer_log_fields, prompt_forcing_reason,
    subject_kind_and_contract, uncovered_resource_summary,
};
#[cfg(test)]
use diagnostics::{
    PROMPT_LOG_MAX_VALUE_CHARS, PROMPT_REASON_ASK_RULE, PROMPT_REASON_FORCED,
    PROMPT_REASON_PROTECTED, PROMPT_REASON_UNCOVERED,
};
mod paths;
mod read_only_vouch;
pub use read_only_vouch::ReadOnlyVouch;
mod tool_guard;
pub(crate) use tool_guard::guard_tool_call;
#[cfg(test)]
pub(crate) use tool_guard::testing;
pub use tool_guard::{
    GuardCall, GuardDenial, TOOL_GUARD_DENIED_PREFIX, TOOL_GUARD_TIMEOUT, ToolGuard,
};
mod read_roots;
pub use read_roots::ReadRoots;
pub mod rebind;
mod repository;
pub use repository::{RefusedSetting, needed_settings, opened_by_git};
mod walls;
pub use paths::{
    BOUNDARY_UNVERIFIABLE_PREFIX, normalize_scope_path, physical_boundary_check, scope_matches,
    shell_permission_scope,
};
use paths::{SUBTREE_SCOPE_SUFFIX, bash_scope_parts, normalize_configured_selector};
pub use walls::entered_process;
pub(crate) use walls::{
    changeable, changeable_by_agents, check_new_folder, check_picked_folder, readable,
};

#[cfg(test)]
mod tests;
