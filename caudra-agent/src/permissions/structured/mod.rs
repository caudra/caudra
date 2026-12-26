use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use caudra_config::ToolKey;
use caudra_storage::id::SpaceId;
use caudra_storage::permission_patterns::PatternDefinition;
use caudra_storage::permission_state::{
    BROWSE_DIRECT, BROWSE_RECURSION_ATTRIBUTE, BROWSE_RECURSIVE, FILESYSTEM_BROWSE_CONTRACTS,
};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value, json};
use thiserror::Error;

use super::command_pattern::{PatternFault, grade_command_pattern};
use super::{COMPUTER_OWN_TERMINAL_ATTRIBUTE, CONFINED_READ_ATTRIBUTE};
use crate::mcp::kind::McpCallFacts;
use crate::tools::{PermissionIntent, PermissionScopes};

pub use caudra_storage::permission_state::{
    PermissionArgumentConstraint, PermissionCapabilityFamily, PermissionExecutorKind,
    PermissionLifetime, PermissionResourceAccess, PermissionResourceConstraint,
    PermissionResourceKind, PermissionResourceSelector, PermissionRuleRecord, PermissionSubject,
    SelectedPermissionArgument, StructuredPermissionEffect, StructuredPermissionRule,
};

mod arguments;
mod composition;
mod matching;
mod opacity;
mod options;
mod presentation;
mod resources;
#[path = "../review.rs"]
pub mod review;
pub(crate) use arguments::hex_encode;
pub use arguments::{
    SelectedInputError, argument_constraint_matches, canonical_json, canonical_json_sha256,
    escape_json_pointer_segment, json_pointer, selected_input, selected_input_digest,
    selected_input_pointer,
};
#[cfg(test)]
use matching::{SelectorWidth, resource_decision, selector_matches, selector_width};
pub use matching::{
    evaluate_structured_permission_rules, permission_rule_covers_request,
    permission_rule_covers_resource, permission_rule_intersects_request,
    permission_rules_cover_request, permission_rules_resource_standing,
    resource_constraint_matches,
};
use matching::{
    filesystem_subtree_digest, is_filesystem_browse_subject, is_filesystem_read_access,
    is_filesystem_read_subject, normalized_filesystem_path, resource_value_digest, strict_http_url,
    url_origin_digest, url_subtree_digest, url_subtree_roots,
};
pub(in crate::permissions) use matching::{
    is_filesystem_read_kind, kind_noun, trusted_command_observation, trusted_shell_request,
};
pub use opacity::{OPACITY_ATTRIBUTE, ScriptLanguage, ShellOpacity, UnknownShellOpacity};
pub(super) use options::BROAD_SHELL_PHRASE;
use options::rule_options;
pub use options::{
    ALL_PROJECTS_HISTORY, BOARD_RESOURCE, COMMAND_EXACT_PREFIX, COMMAND_GROUP_PREFIX,
    COMMAND_PATTERN_PREFIX, COMMAND_TEMPLATE_PREFIX, COMPOSABLE_SHELL_OPTIONS, COMPUTER_OPTION,
    ComputerAction, MCP_SERVER_READS_OPTION, MCP_SERVER_RESOURCE, READ_ONLY_MCP_TOOL_OPTION,
    SESSION_HISTORY_READS_OPTION, SESSION_HISTORY_RESOURCE,
};
#[cfg(test)]
use options::{
    EXACT_COMMAND_CHIP, MAX_URL_LADDER_RUNGS, OUTSIDE_HOME_PHRASE, URL_ORIGIN_OPTION_ID,
    URL_SUBTREE_OPTION_ID,
};
pub use presentation::{
    AutoNote, AutopilotNote, EngineFlag, PromptReason, update_presentation_coverage,
};
use presentation::{action_summary, listed_commands, presentation_for, safe_summary};
pub use resources::filesystem_permission_resource;
#[cfg(test)]
use resources::filesystem_resource_flags;
use resources::{
    GIT_METADATA_DIR, attribute_kind, exact_resource_constraints, legacy_authority_profile,
    mcp_tool_resource, pinned_digest, resource_constraint, resources_for, risk_for,
    subject_and_executor,
};

const NATIVE_OWNER: &str = "caudra";
/// Trust domain for the first-party Workcell tools, whose contracts are the only
/// members of `PermissionCapabilityFamily::FilesystemRead`.
const WORKCELL_OWNER: &str = "workcell";
/// The Workcell contracts that only ever read: they emit `Read` or `Search`
/// access, never `Write`, so one subtree grant may serve all of them. Adding a
/// contract here widens stored authority, so it must never gain a writing tool.
const FILESYSTEM_READ_CONTRACTS: &[&str] = &[
    "file.read.v1",
    "file.glob.v1",
    "file.grep.v1",
    "file.index.v1",
    "source_code.context.v1",
    "source_code.refs.v1",
];
const MCP_CONTRACT: &str = "mcp.tools.call/v1";
const FILE_READ_TOOLS: &[&str] = &["file_read", "file_index", "read", "view_image"];
const DIRECTORY_READ_TOOLS: &[&str] = &["list"];
const FILE_SEARCH_TOOLS: &[&str] = &["file_glob", "file_grep", "glob", "grep"];
pub(in crate::permissions) const WORKDIR_ATTRIBUTE: &str = "workdir";
/// The computer a call acts in, by its ID, so a grant never reaches another computer that later
/// takes the same name.
pub const COMPUTER_ATTRIBUTE: &str = "computer";
/// What a call does in a computer, so a grant for one action never covers another.
pub const COMPUTER_ACTION_ATTRIBUTE: &str = "computer_action";
pub const SOURCE_NODE_ATTRIBUTE: &str = "source_node";
pub const TARGET_NODE_ATTRIBUTE: &str = "target_node";
pub const TRANSFER_KIND_ATTRIBUTE: &str = "transfer_kind";
pub const COMPUTER_CWD_ATTRIBUTE: &str = "computer_cwd";
/// The names of the variables a command in a computer is given, comma-separated.
pub const COMPUTER_ENV_ATTRIBUTE: &str = "computer_env";
/// How coverage names the builtin rule for confined read-only commands.
pub const CONFINED_READ_AUTHORITY: &str = "reads inside the project";
/// The executable-name-resolved form of a command, set by the shell tool.
/// Restrictive policy is matched against it as well as the reviewed text, so a
/// deny cannot be dodged by spelling the executable as a path.
pub const NORMALIZED_COMMAND_ATTRIBUTE: &str = "normalized_command";
pub const COMMAND_OBSERVATION_ATTRIBUTE: &str = "command_observation";
pub const COMMAND_OBSERVATION_BINDING_ATTRIBUTE: &str = "command_observation_binding";
pub(super) const POSSIBLE_WORKDIRS_ATTRIBUTE: &str = "possible_workdirs";
const PREPARED_COMMAND_BINDING_DOMAIN: &str = "caudra.prepared-command.v1";
/// JavaScript's `Number.MAX_SAFE_INTEGER`, past which the phone reads an integer as a neighbour.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRisk {
    Low,
    Medium,
    High,
    Critical,
    Unknown,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PermissionAuthorityProfile {
    #[default]
    ExactOnly,
    Filesystem {
        input_pointers: Vec<String>,
    },
    Url,
    Query,
    Shell,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionResource {
    pub kind: PermissionResourceKind,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<PermissionResourceAccess>,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub requires_prompt: bool,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        serialize_with = "serialize_resource_attributes",
        deserialize_with = "deserialize_resource_attributes"
    )]
    pub attributes: BTreeMap<String, String>,
}
/// One rung of a ladder of mutually exclusive authorities.
///
/// `key` names the ladder and `value` is the part that differs between its
/// rungs, so a renderer can show one row and move along it without parsing the
/// varying part back out of the description.
///
/// `resource` marks a ladder that speaks for a single resource of the request
/// rather than for all of it. Those rungs compose: one may be taken from every
/// such ladder and the chosen constraints merged into one rule. Ladders without
/// it stay mutually exclusive with everything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOptionGroup {
    pub key: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<usize>,
}
/// How far an authority reaches beyond what the request was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionCaution {
    /// Outside the repository the request came from.
    Warn,
    /// Outside the user's home directory entirely.
    Danger,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRuleOption {
    pub id: String,
    pub label: String,
    pub description: String,
    pub rule: StructuredPermissionRule,
    pub allowed_lifetimes: Vec<PermissionLifetime>,
    #[serde(default)]
    pub broad: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<PermissionOptionGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caution: Option<PermissionCaution>,
    /// How many recorded runs a suggested pattern was learned from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<usize>,
}
/// What one resource row contributes to a composed answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PermissionRowGrant {
    /// A rung the request offered for this resource.
    Offered(String),
    /// A pattern the user wrote for this resource.
    Written(String),
    Pattern {
        option_id: String,
        definition: Box<PatternDefinition>,
    },
}
/// One remembered row of a composed answer: the rung it chose, and how long
/// the rule filed for it lasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposedRow {
    pub grant: PermissionRowGrant,
    pub lifetime: PermissionLifetime,
}
impl ComposedRow {
    /// Every chosen rung remembered for one lifetime, the way the main view's
    /// choices remember them. `Once` remembers none of them.
    pub fn uniform(
        grants: Vec<Option<PermissionRowGrant>>,
        lifetime: &PermissionLifetime,
    ) -> Vec<Option<Self>> {
        grants
            .into_iter()
            .map(|grant| {
                grant
                    .filter(|_| *lifetime != PermissionLifetime::Once)
                    .map(|grant| Self {
                        grant,
                        lifetime: lifetime.clone(),
                    })
            })
            .collect()
    }

    /// How long the longest-lived row lasts; `Once` when no row is remembered.
    pub fn longest(rows: &[Option<Self>]) -> PermissionLifetime {
        rows.iter()
            .flatten()
            .map(|row| row.lifetime.clone())
            .max()
            .unwrap_or(PermissionLifetime::Once)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ComposedAnswerError {
    #[error("answer named {named} rows for {resources} resources")]
    RowCount { named: usize, resources: usize },
    #[error("request did not offer {0:?} for this command")]
    NotOffered(String),
    #[error("authority {0:?} does not allow the chosen lifetime")]
    LifetimeWithdrawn(String),
    #[error("a remembered row needs a lifetime beyond this call")]
    RememberedOnce,
    #[error("pattern for `{command}` is not usable: {fault}")]
    Pattern {
        command: String,
        fault: PatternFault,
    },
    #[error("chosen authority does not cover the command it was chosen for")]
    Uncovered,
    #[error("edited command template does not preserve a currently offered structure and context")]
    TemplateNotOffered,
    #[error("invalid command template: {0}")]
    Template(String),
}
/// Where a rule came from, so a resource that is already allowed can say which
/// authority allows it. The lifetime cannot answer that on its own: the builtin
/// confined-read rule is a `Conversation` rule and configured policy compiles to
/// a `Project` one, yet neither is something the user granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    Builtin,
    Config,
    Plugin,
    Conversation,
    Project,
    Global,
}
impl RuleOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Config => "config",
            Self::Plugin => "plugin",
            Self::Conversation => "conversation",
            Self::Project => "project",
            Self::Global => "global",
        }
    }
}
/// A rule paired with where it came from. Assembly is the only place that knows
/// the origin, so it is attached there rather than rediscovered later.
#[derive(Debug, Clone, PartialEq)]
pub struct PolicyRule {
    pub origin: RuleOrigin,
    pub rule: StructuredPermissionRule,
}
/// The authority that already settles a resource, for a prompt that has to say
/// why a command needs no answer of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceCoverage {
    pub origin: RuleOrigin,
    /// How the covering constraint names the resource, such as `rg *`.
    pub authority: String,
    /// An ask rule outranks the allow that reaches the resource, so it is asked
    /// about every time and `authority` names the ask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks: bool,
}
/// What the rule set says about one resource, and which authority said it.
///
/// An ask withholds authority without erasing it, so coverage is reported
/// whatever the decision: the prompt can still say the resource is covered and a
/// later grant can still sweep it.
pub struct ResourceStanding {
    pub decision: StructuredPermissionDecision,
    pub coverage: Option<ResourceCoverage>,
    /// The ask rule that decided the resource, present only when it was asked.
    pub asking: Option<ResourceCoverage>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionResourcePresentation {
    pub kind: PermissionResourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<PermissionResourceAccess>,
    pub summary: String,
    pub protected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<ResourceCoverage>,
}
impl PermissionResourcePresentation {
    pub fn covered(&self) -> bool {
        self.coverage.is_some()
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionAdvisory {
    pub flag: EngineFlag,
    pub probability: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionPresentation {
    pub action: String,
    pub risk: PermissionRisk,
    pub risk_summary: String,
    #[serde(default)]
    pub reason: PromptReason,
    pub resources: Vec<PermissionResourcePresentation>,
    /// Display-only, host-approved canonical project for available durable project grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<PermissionAdvisory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<AutoNote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autopilot: Option<AutopilotNote>,
    /// Where the call runs when that is not this machine, such as a computer and what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PermissionPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_block: Option<SpaceBlock>,
}
/// What the user can block in the whole space instead of refusing one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBlock {
    pub space: SpaceId,
    pub path: String,
    /// The name limits know the call by, such as `shell` or `mcp:github.create_issue`.
    pub tool: String,
}
/// What the prompt of a call to a computer's desktop shows of it: the screen around its target
/// with a marker, and the keys it presses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PermissionPreview {
    /// The PNG in base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    /// Where the PNG is saved, for a prompt that cannot show images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    #[serde(deserialize_with = "deserialize_tool_key")]
    pub tool: ToolKey,
    pub scopes: Vec<String>,
    pub subject: PermissionSubject,
    pub executor: PermissionExecutorKind,
    pub risk: PermissionRisk,
    pub resources: Vec<PermissionResource>,
    pub input: Value,
    pub input_digest: String,
    pub lifetime: PermissionLifetime,
    pub options: Vec<PermissionRuleOption>,
    pub presentation: PermissionPresentation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpCallFacts>,
}
/// What a rule set says about a request or one of its resources.
///
/// The declaration order is the precedence: a deny outranks an ask, an ask
/// outranks an allow, and any of them outranks silence. `NoMatch` is not an
/// allow — it means no rule spoke, and the caller decides what that means.
///
/// This order combines resources and breaks ties between equally specific
/// rules. It does not rank the rules themselves; `permission_rules_resource_decision`
/// does, because a narrow allow has to survive a broad ask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum StructuredPermissionDecision {
    #[default]
    NoMatch,
    Allow,
    Ask,
    Deny,
}
impl StructuredPermissionDecision {
    /// Folds in what another rule said. Authority only ever narrows, so this is
    /// associative and order-independent: the set decides, not the iteration.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        self.max(other)
    }

    pub(super) fn of(effect: &StructuredPermissionEffect) -> Self {
        match effect {
            StructuredPermissionEffect::Allow => Self::Allow,
            StructuredPermissionEffect::Ask => Self::Ask,
            StructuredPermissionEffect::Deny => Self::Deny,
        }
    }
}
static UNSAFE_PREVIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]")
        .expect("Unicode display categories")
});

pub fn safe_preview_text(text: &str) -> bool {
    !UNSAFE_PREVIEW.is_match(text)
}

fn safe_multiline_text(text: &str) -> bool {
    text.split(['\n', '\t']).all(safe_preview_text)
}

/// Whether a JavaScript client reads `number` as the same value: an integer past
/// `Number.MAX_SAFE_INTEGER` would show, and be approved, as a neighbour.
fn safe_preview_number(number: &Number) -> bool {
    number.is_f64()
        || number
            .as_i64()
            .map(i64::unsigned_abs)
            .or_else(|| number.as_u64())
            .is_some_and(|magnitude| magnitude <= MAX_SAFE_INTEGER)
}

fn safe_preview_value(value: &Value, safe_string: fn(&str) -> bool) -> bool {
    match value {
        Value::String(s) => safe_string(s),
        Value::Number(number) => safe_preview_number(number),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, v)| safe_preview_text(key) && safe_preview_value(v, safe_string)),
        Value::Array(items) => items.iter().all(|v| safe_preview_value(v, safe_string)),
        _ => true,
    }
}

/// Whether there are resources and each of them, as its attributes say, is in a computer.
pub fn all_in_computer<'a, V: 'a>(
    attributes: impl IntoIterator<Item = &'a BTreeMap<String, V>>,
) -> bool {
    let mut attributes = attributes.into_iter().peekable();
    attributes.peek().is_some()
        && attributes.all(|resource| resource.contains_key(COMPUTER_ATTRIBUTE))
}

impl PermissionRequest {
    /// Whether the call acts in a computer, as each of its resources says.
    pub fn in_computer(&self) -> bool {
        all_in_computer(self.resources.iter().map(|resource| &resource.attributes))
    }

    /// The targets the phone's in-app approval sheet may approve. The sheet shows the input, the
    /// scopes and each command in a block of its own, so those may hold line breaks and tabs;
    /// everything else stays one line.
    pub fn sheet_targets(&self) -> Option<Vec<Value>> {
        self.preview_targets(safe_multiline_text)
    }

    /// The targets a push notification may offer Allow once for. Its preview is one line, where a
    /// line break could hide part of a command, so no text may hold one.
    pub fn notification_targets(&self) -> Option<Vec<Value>> {
        self.preview_targets(safe_preview_text)
    }

    /// The exact targets and access modes a small text surface can represent. Unknown resource
    /// kinds need their own rendering.
    /// `safe_block` checks the text the surface shows as a block: input string values, scopes
    /// and command targets.
    fn preview_targets(&self, safe_block: fn(&str) -> bool) -> Option<Vec<Value>> {
        if self.resources.is_empty()
            || !self.input.is_object()
            || !safe_preview_value(&self.input, safe_block)
            || !safe_preview_text(&self.tool.to_string())
            || !safe_preview_text(&self.presentation.action)
            || self.scopes.iter().any(|s| !safe_block(s))
            || self.mcp.is_some()
            || !self.presentation.advisories.is_empty()
        {
            return None;
        }
        self.resources.iter().map(|resource| {
            let access = resource.access.as_ref()?;
            let safe_target = if matches!(resource.kind, PermissionResourceKind::Command) { safe_block } else { safe_preview_text };
            if resource.value.trim().is_empty() || !safe_target(&resource.value) || !matches!(resource.kind, PermissionResourceKind::File | PermissionResourceKind::Directory | PermissionResourceKind::Url | PermissionResourceKind::Query | PermissionResourceKind::Command) { return None; }
            let public = json!(resource);
            let attributes = public.get("attributes");
            if attributes.is_some_and(|a| !safe_preview_value(a, safe_preview_text)) { return None; }
            Some(json!({"access": access, "kind": kind_noun(&resource.kind), "target": resource.value, "attributes": attributes}))
        }).collect()
    }

    pub fn from_legacy(
        id: String,
        tool: ToolKey,
        scopes: Vec<String>,
        input: Value,
        cwd: &Path,
        force_prompt: bool,
    ) -> Self {
        let (subject, executor) = subject_and_executor(&tool);
        Self::from_legacy_with_identity(
            id,
            tool,
            scopes,
            input,
            cwd,
            force_prompt,
            subject,
            executor,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn from_legacy_with_identity(
        id: String,
        tool: ToolKey,
        scopes: Vec<String>,
        input: Value,
        cwd: &Path,
        force_prompt: bool,
        subject: PermissionSubject,
        executor: PermissionExecutorKind,
    ) -> Self {
        let risk = risk_for(&tool, force_prompt);
        let resources = resources_for(&tool, &scopes, &input, cwd, force_prompt);
        let authority = legacy_authority_profile(&tool);
        Self::from_parts(
            id, tool, scopes, input, cwd, subject, executor, risk, resources, &authority, None,
        )
    }
    pub fn from_intent(
        id: String,
        tool: ToolKey,
        intent: &PermissionIntent,
        input: Value,
        cwd: &Path,
    ) -> Self {
        let (subject, executor) = subject_and_executor(&tool);
        Self::from_intent_with_identity(id, tool, intent, input, cwd, subject, executor)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn from_intent_with_identity(
        id: String,
        tool: ToolKey,
        intent: &PermissionIntent,
        input: Value,
        cwd: &Path,
        subject: PermissionSubject,
        executor: PermissionExecutorKind,
    ) -> Self {
        let mut request = Self::from_parts(
            id,
            tool,
            intent.scopes.scopes.clone(),
            input,
            cwd,
            subject,
            executor,
            intent.risk.clone(),
            intent.resources.clone(),
            &intent.authority,
            intent.mcp.clone(),
        );
        let presentation = &mut request.presentation;
        if let Some(action) = &intent.action {
            presentation.action = action_summary(action);
        }
        presentation.place.clone_from(&intent.place);
        presentation.preview.clone_from(&intent.preview);
        presentation.space_block.clone_from(&intent.space_block);
        request
    }
    /// Shows the call as its caller wrote it, such as a `code` module call, instead of the
    /// tool's own summary.
    pub fn with_action(mut self, action: &str) -> Self {
        self.presentation.action = action_summary(action);
        self
    }
    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        id: String,
        tool: ToolKey,
        scopes: Vec<String>,
        input: Value,
        cwd: &Path,
        subject: PermissionSubject,
        executor: PermissionExecutorKind,
        risk: PermissionRisk,
        resources: Vec<PermissionResource>,
        authority: &PermissionAuthorityProfile,
        mcp: Option<McpCallFacts>,
    ) -> Self {
        let input_digest = canonical_json_sha256(&input);
        let options = rule_options(
            &tool,
            &subject,
            &executor,
            &resources,
            &input,
            &input_digest,
            cwd,
            authority,
            mcp.as_ref().is_some_and(|facts| facts.read_only),
        );
        let presentation = presentation_for(&tool, &risk, &resources, mcp.as_ref());
        Self {
            id,
            tool,
            scopes,
            subject,
            executor,
            risk,
            resources,
            input,
            input_digest,
            lifetime: PermissionLifetime::Once,
            options,
            presentation,
            mcp,
        }
    }
}
/// The intent of a call to an MCP tool with `input`, whose one resource is
/// the tool. A call its server says always asks is forced and Critical, a
/// recognised server's read-only tool Low, and any other High.
pub fn mcp_permission_intent(
    tool: &ToolKey,
    input: &Value,
    facts: Option<McpCallFacts>,
) -> PermissionIntent {
    let scope = canonical_json(input);
    let scopes = if facts.as_ref().is_some_and(McpCallFacts::always_asks) {
        PermissionScopes::force_prompt(scope)
    } else {
        PermissionScopes::single(scope)
    };
    let risk = match &facts {
        Some(facts) if facts.read_only && !scopes.force_prompt => PermissionRisk::Low,
        _ => risk_for(tool, scopes.force_prompt),
    };
    PermissionIntent {
        scopes,
        resources: vec![mcp_tool_resource(tool)],
        risk,
        authority: legacy_authority_profile(tool),
        mcp: facts,
        action: None,
        place: None,
        preview: None,
        space_block: None,
    }
}
pub fn prepared_command_binding(resource_value: &str, input: &Value) -> String {
    canonical_json_sha256(&json!([
        PREPARED_COMMAND_BINDING_DOMAIN,
        resource_value,
        input
    ]))
}

fn serialize_resource_attributes<S>(
    attributes: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    attributes
        .iter()
        .filter(|(name, _)| {
            !matches!(
                name.as_str(),
                COMMAND_OBSERVATION_ATTRIBUTE | COMMAND_OBSERVATION_BINDING_ATTRIBUTE
            )
        })
        .collect::<BTreeMap<_, _>>()
        .serialize(serializer)
}

fn deserialize_resource_attributes<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut attributes = BTreeMap::<String, String>::deserialize(deserializer)?;
    attributes.remove(COMMAND_OBSERVATION_ATTRIBUTE);
    attributes.remove(COMMAND_OBSERVATION_BINDING_ATTRIBUTE);
    Ok(attributes)
}

fn deserialize_tool_key<'de, D>(deserializer: D) -> Result<ToolKey, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    ToolKey::parse(&value).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preview_tests {
    use std::path::Path;

    use caudra_config::ToolKey;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{MAX_SAFE_INTEGER, PermissionRequest, PermissionResourceKind};

    const CALL: &str = "call";
    const SHELL: &str = "bash";
    const PROJECT: &str = "/repo";
    const COMMAND: &str = "pwd";
    const MULTI_LINE_COMMAND: &str = "cd src\npwd";
    const WORKDIR: &str = "workdir";

    fn shell_request(
        input: Value,
        scope: &str,
        kind: PermissionResourceKind,
        target: &str,
    ) -> PermissionRequest {
        let mut request = PermissionRequest::from_legacy(
            CALL.into(),
            ToolKey::native(SHELL),
            vec![scope.into()],
            input,
            Path::new(PROJECT),
            false,
        );
        request.resources[0].kind = kind;
        request.resources[0].value = target.into();
        request
    }

    fn assert_previews(request: &PermissionRequest, sheet: bool, notification: bool) {
        assert_eq!(request.sheet_targets().is_some(), sheet);
        assert_eq!(request.notification_targets().is_some(), notification);
    }

    #[test_case(json!({"command": COMMAND}), true, true; "single_line_command")]
    #[test_case(json!({"command": MULTI_LINE_COMMAND}), true, false; "multi_line_command")]
    #[test_case(json!({"command": "printf 'a\tb'"}), true, false; "tab_in_command")]
    #[test_case(json!({"command": "pw\rd"}), false, false; "carriage_return_in_command")]
    #[test_case(json!({"command": "pw\u{200b}d"}), false, false; "format_character_in_command")]
    #[test_case(json!({"comm\nand": COMMAND}), false, false; "line_break_in_key")]
    fn only_the_sheet_shows_line_breaks_and_tabs_in_input_values(
        input: Value,
        sheet: bool,
        notification: bool,
    ) {
        let request = shell_request(input, COMMAND, PermissionResourceKind::Command, COMMAND);
        assert_previews(&request, sheet, notification);
    }

    #[test_case(COMMAND, PermissionResourceKind::Command, MULTI_LINE_COMMAND, true, false; "multi_line_command_target")]
    #[test_case(COMMAND, PermissionResourceKind::Command, "printf 'a\tb'", true, false; "tab_in_command_target")]
    #[test_case(COMMAND, PermissionResourceKind::Command, "pw\rd", false, false; "carriage_return_in_command_target")]
    #[test_case(COMMAND, PermissionResourceKind::Command, "pw\u{200b}d", false, false; "format_character_in_command_target")]
    #[test_case(COMMAND, PermissionResourceKind::File, "src/main.rs", true, true; "single_line_file_target")]
    #[test_case(COMMAND, PermissionResourceKind::File, "src\nmain.rs", false, false; "multi_line_file_target")]
    #[test_case(MULTI_LINE_COMMAND, PermissionResourceKind::Command, COMMAND, true, false; "multi_line_scope")]
    #[test_case("pw\rd", PermissionResourceKind::Command, COMMAND, false, false; "carriage_return_in_scope")]
    fn only_the_sheet_shows_line_breaks_and_tabs_in_commands_and_scopes(
        scope: &str,
        kind: PermissionResourceKind,
        target: &str,
        sheet: bool,
        notification: bool,
    ) {
        let request = shell_request(json!({"command": COMMAND}), scope, kind, target);
        assert_previews(&request, sheet, notification);
    }

    #[test_case('\u{034f}'; "combining_grapheme_joiner")]
    #[test_case('\u{115f}'; "hangul_choseong_filler")]
    #[test_case('\u{1160}'; "hangul_jungseong_filler")]
    #[test_case('\u{3164}'; "hangul_filler")]
    #[test_case('\u{ffa0}'; "halfwidth_hangul_filler")]
    #[test_case('\u{180b}'; "mongolian_variation_selector")]
    #[test_case('\u{180f}'; "mongolian_variation_selector_four")]
    #[test_case('\u{fe00}'; "variation_selector")]
    #[test_case('\u{fe0f}'; "last_variation_selector")]
    #[test_case('\u{e0100}'; "variation_selector_supplement")]
    #[test_case('\u{e01ef}'; "last_variation_selector_supplement")]
    fn invisible_characters_force_review(invisible: char) {
        let command = format!("pw{invisible}d");
        let request = shell_request(
            json!({"command": command}),
            COMMAND,
            PermissionResourceKind::Command,
            COMMAND,
        );
        assert_previews(&request, false, false);
    }

    #[test_case(json!(MAX_SAFE_INTEGER), true; "largest_safe_integer")]
    #[test_case(json!(-(MAX_SAFE_INTEGER as i64)), true; "smallest_safe_integer")]
    #[test_case(json!(MAX_SAFE_INTEGER + 1), false; "integer_past_safe")]
    #[test_case(json!(-(MAX_SAFE_INTEGER as i64) - 1), false; "negative_integer_past_safe")]
    #[test_case(json!(u64::MAX), false; "largest_unsigned_integer")]
    #[test_case(json!([MAX_SAFE_INTEGER + 1]), false; "nested_integer_past_safe")]
    #[test_case(json!(1.5), true; "fraction")]
    fn integers_a_phone_cannot_read_exactly_force_review(timeout: Value, shown: bool) {
        let request = shell_request(
            json!({"command": COMMAND, "timeoutSec": timeout}),
            COMMAND,
            PermissionResourceKind::Command,
            COMMAND,
        );
        assert_previews(&request, shown, shown);
    }

    #[test]
    fn command_attributes_stay_one_line() {
        let mut request = shell_request(
            json!({"command": COMMAND}),
            COMMAND,
            PermissionResourceKind::Command,
            COMMAND,
        );
        request.resources[0]
            .attributes
            .insert(WORKDIR.into(), "/repo\nsrc".into());
        assert_previews(&request, false, false);
    }
}
