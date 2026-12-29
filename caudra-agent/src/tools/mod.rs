//! Shared plumbing for tools. The registry itself lives in `registry.rs`; this file
//! holds the helpers every tool leans on: `ToolFilter` to enable/disable per caller,
//! `Deadline` so a parent tool can cap a child's timeout, the walker that skips `.git`,
//! and `sanitize_tool_input` which patches up small JSON mistakes models make (stray
//! quotes, camelCase keys, extra wrappers). Plan mode rejects writes to
//! anything but the plan file before they reach the tool.

pub mod execution;
mod file_tracker;
pub mod grep;
pub(crate) mod image_bytes;
pub mod json_repair;
pub mod native;
mod output_so_far;
mod path_locks;
pub mod profile_policy;
pub mod registry;
pub mod report;
pub mod schema;
pub mod shell_result;

pub use crate::agent::tool_dispatch::ResponseObservations;
pub use caudra_config::{
    CODE_TOOL_NAME, INTERNAL_COMPANION_TOOL_NAMES, all_builtin_tool_names, is_builtin_tool,
    is_tool_enabled,
};
pub use file_tracker::{FileReadTracker, STALE_READ_MSG, stale_read_message};
pub use output_so_far::{OUTPUT_SO_FAR_HEADING, output_so_far};
pub use path_locks::{PathGuards, PathLocks};
pub use registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, NotRead, ParseError, PartialOutputFilter,
    PermissionIntent, PermissionScopes, PlanModeAccess, RegisteredTool, RegistryError, Tool,
    ToolAudience, ToolDefinitions, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation, ToolRegistry, ToolSource,
};
pub use report::{ToolReport, ToolState, builtin_report};

use crate::AnswerBroker;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use ignore::WalkBuilder;
use serde_json::Value;

use crate::agent::budget::CallAllowance;
use crate::agent::change_recording::ChangeRecorder;
use crate::agent::{LoadedInstructions, SessionCallIds};
use crate::background::{JobScope, JobView, ShellLive};
use crate::cancel::{CancelMap, CancelToken};
use crate::code::CodeSession;
use crate::code::hosted::HostedCall;
use crate::context::ContextPublisher;
use crate::decisions::{DecisionFeature, Decisions, NoteAnchor, NoteDraft, NoteSink, PendingNote};
use crate::mcp::{McpSession, SEPARATOR as MCP_SEPARATOR};
use crate::permissions::{
    PermissionManager, PermissionPolicyError, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, SpaceBlock, filesystem_permission_resource,
};
use crate::secrets::SessionSecrets;
use crate::secrets::scope::SpaceShellEnv;
use crate::spaces::space_block;
use crate::template::Vars;
use crate::tools::native::plan::PlanTarget;
use crate::{
    AgentConfig, AgentMode, EventSender, SharedBuf, SubagentHistoryStore, SubagentProgress,
};
use caudra_config::limits::Refusal;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_config::{CODE_INTEL_TOOL_NAME, ModelPolicy, ProfileToolPolicy, ToolOutputLines};
use caudra_providers::RequestOptions;
use caudra_providers::calibration;
use caudra_providers::images::images_available;
use caudra_providers::provider::Provider;
use caudra_providers::{Model, TokenScale};
use caudra_storage::StateDir;
use caudra_storage::history_search::{HistoryRef, HistoryStream};
use caudra_storage::id::SessionRef;
use caudra_storage::spaces::limits::Limits;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_storage::usage_ledger::LedgerPurpose;

pub struct DescriptionContext<'a> {
    pub filter: &'a ToolFilter,
    pub audience: ToolAudience,
    /// Whose approved `read_only` vouches admit a plugin tool to a read-only
    /// agent and whose space leaves out the skills of closed folders, or `None`
    /// to admit no such tool and leave out no skill.
    pub permissions: Option<&'a PermissionManager>,
    /// What the agent's space allows, or `None` when the tools are described
    /// to no agent in particular.
    pub space: Option<&'a SpaceView>,
}

impl DescriptionContext<'_> {
    pub fn policy(&self) -> ToolPolicy {
        if self.audience == ToolAudience::RESEARCH_SUB || self.filter.is_read_only() {
            ToolPolicy::ReadOnly
        } else {
            ToolPolicy::Standard
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    #[default]
    Standard,
    ReadOnly,
}

impl ToolPolicy {
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly)
    }
}

#[derive(Debug, Clone, Default)]
pub enum ToolFilter {
    #[default]
    All,
    Only(Vec<String>),
    AllExcept(Vec<String>),
    ReadOnly(Box<ToolFilter>),
    /// Stricter than [`Self::ReadOnly`]: admits only calls whose own effect is
    /// [`ToolEffect::ReadOnly`], so no call orchestrates or keeps state
    /// either. A container in [`CHILD_GATED_TOOL_NAMES`] runs, and each call it
    /// makes is held to the same rule.
    Reads(Box<ToolFilter>),
}

impl ToolFilter {
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(allowed) => allowed.iter().any(|n| n == name),
            Self::AllExcept(blocked) => !blocked.iter().any(|n| n == name),
            Self::ReadOnly(inner) | Self::Reads(inner) => inner.matches(name),
        }
    }

    /// Only the tools of `names` that `ceiling` admits, each call held to
    /// [`Self::Reads`].
    pub fn reads_among(names: &[&str], ceiling: &Self) -> Self {
        Self::Only(names.iter().map(|name| (*name).to_owned()).collect())
            .intersect(ceiling)
            .reads_only()
    }

    pub fn reads_only(self) -> Self {
        match self {
            Self::ReadOnly(inner) | Self::Reads(inner) => Self::Reads(inner),
            filter => Self::Reads(Box::new(filter)),
        }
    }

    pub fn admits_only_reads(&self) -> bool {
        matches!(self, Self::Reads(_))
    }

    pub fn for_mode(self, mode: &AgentMode) -> Self {
        if mode.is_read_only() {
            self.read_only()
        } else {
            self
        }
    }

    pub fn for_mcp_mode(self, mode: &AgentMode) -> Self {
        if mode.is_planning() || mode.is_read_only() {
            self.read_only()
        } else {
            self
        }
    }

    fn read_only(self) -> Self {
        match self {
            Self::ReadOnly(_) | Self::Reads(_) => self,
            filter => Self::ReadOnly(Box::new(filter)),
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly(_) | Self::Reads(_))
    }

    pub fn excluding(self, names: &[&str]) -> Self {
        if names.is_empty() {
            return self;
        }
        match self {
            Self::All => Self::AllExcept(names.iter().map(|s| (*s).to_owned()).collect()),
            Self::Only(allowed) => Self::Only(
                allowed
                    .into_iter()
                    .filter(|n| !names.iter().any(|x| *x == n))
                    .collect(),
            ),
            Self::AllExcept(mut blocked) => {
                for &n in names {
                    if !blocked.iter().any(|b| b == n) {
                        blocked.push(n.to_owned());
                    }
                }
                Self::AllExcept(blocked)
            }
            Self::ReadOnly(inner) => Self::ReadOnly(Box::new(inner.excluding(names))),
            Self::Reads(inner) => Self::Reads(Box::new(inner.excluding(names))),
        }
    }

    pub fn with_internal_companions(self) -> Self {
        match self {
            Self::All => Self::All,
            Self::Only(mut allowed) => {
                for &name in INTERNAL_COMPANION_TOOL_NAMES {
                    if !allowed.iter().any(|allowed| allowed == name) {
                        allowed.push(name.into());
                    }
                }
                Self::Only(allowed)
            }
            Self::AllExcept(mut blocked) => {
                blocked.retain(|name| !INTERNAL_COMPANION_TOOL_NAMES.contains(&name.as_str()));
                Self::AllExcept(blocked)
            }
            Self::ReadOnly(inner) => Self::ReadOnly(Box::new(inner.with_internal_companions())),
            Self::Reads(inner) => Self::Reads(Box::new(inner.with_internal_companions())),
        }
    }

    pub fn intersect(self, inherited: &Self) -> Self {
        if self.admits_only_reads() || inherited.admits_only_reads() {
            return self
                .into_unrestricted()
                .intersect(inherited.unrestricted())
                .reads_only();
        }
        if let Self::ReadOnly(requested) = self {
            return Self::ReadOnly(Box::new(requested.intersect(inherited.unrestricted())));
        }
        if let Self::ReadOnly(inherited) = inherited {
            return Self::ReadOnly(Box::new(self.intersect(inherited)));
        }
        match (self, inherited) {
            (Self::All, inherited) => inherited.clone(),
            (requested, Self::All) => requested,
            (Self::Only(requested), Self::Only(inherited)) => Self::Only(
                requested
                    .into_iter()
                    .filter(|name| inherited.contains(name))
                    .collect(),
            ),
            (Self::Only(requested), Self::AllExcept(blocked)) => Self::Only(
                requested
                    .into_iter()
                    .filter(|name| !blocked.contains(name))
                    .collect(),
            ),
            (Self::AllExcept(blocked), Self::Only(inherited)) => Self::Only(
                inherited
                    .iter()
                    .filter(|name| !blocked.contains(name))
                    .cloned()
                    .collect(),
            ),
            (Self::AllExcept(mut blocked), Self::AllExcept(inherited)) => {
                for name in inherited {
                    if !blocked.contains(name) {
                        blocked.push(name.clone());
                    }
                }
                Self::AllExcept(blocked)
            }
            (Self::ReadOnly(_) | Self::Reads(_), _) | (_, Self::ReadOnly(_) | Self::Reads(_)) => {
                unreachable!()
            }
        }
    }

    fn unrestricted(&self) -> &Self {
        match self {
            Self::ReadOnly(inner) | Self::Reads(inner) => inner.unrestricted(),
            _ => self,
        }
    }

    fn into_unrestricted(self) -> Self {
        match self {
            Self::ReadOnly(inner) | Self::Reads(inner) => inner.into_unrestricted(),
            filter => filter,
        }
    }

    pub fn including(self, names: impl IntoIterator<Item = String>) -> Self {
        match self {
            Self::ReadOnly(inner) => return Self::ReadOnly(Box::new(inner.including(names))),
            Self::Reads(inner) => return Self::Reads(Box::new(inner.including(names))),
            _ => {}
        }
        let mut filter = self;
        match &mut filter {
            Self::All => {}
            Self::Only(allowed) => {
                for name in names {
                    if !allowed.contains(&name) {
                        allowed.push(name);
                    }
                }
            }
            Self::AllExcept(blocked) => {
                for name in names {
                    blocked.retain(|blocked| blocked != &name);
                }
            }
            Self::ReadOnly(_) | Self::Reads(_) => unreachable!(),
        }
        filter
    }

    pub fn from_config(config: &AgentConfig, model: &Model, extra_exclude: &[&str]) -> Self {
        Self::ceiling_from_config(config, extra_exclude).excluding(capability_exclusions(model))
    }

    pub fn ceiling_from_config(config: &AgentConfig, extra_exclude: &[&str]) -> Self {
        let base = if config.allowed_tools.is_empty() {
            Self::All
        } else {
            Self::Only(
                config
                    .allowed_tools
                    .iter()
                    .filter(|name| !name.contains(MCP_SEPARATOR))
                    .cloned()
                    .collect(),
            )
        };
        let mut exclude = extra_exclude.to_vec();
        exclude.extend(credential_exclusions());
        if !config.code_intel.tool {
            exclude.push(CODE_INTEL_TOOL_NAME);
        }
        exclude.extend(config.disabled_tools.iter().map(|s| s.as_str()));
        base.excluding(&exclude)
    }
}

/// One gate for every definitions builder (main loop, headless, Lua): a model
/// without vision never learns `view_image` exists, and no model is shown both
/// editors. Two overlapping mutating contracts are the surface small models
/// pick wrong from most often, so each model gets the one it was trained on
/// ([`Model::prefers_apply_patch`]) and never has to choose.
///
/// The combinations are enumerated rather than built, so the gate stays
/// allocation-free on a path that runs for every request.
pub fn capability_exclusions(model: &Model) -> &'static [&'static str] {
    match (model.supports_vision(), model.prefers_apply_patch()) {
        (true, true) => &[FILE_EDIT_TOOL_NAME],
        (true, false) => &[FILE_APPLY_PATCH_TOOL_NAME],
        (false, true) => &[VIEW_IMAGE_TOOL_NAME, FILE_EDIT_TOOL_NAME],
        (false, false) => &[VIEW_IMAGE_TOOL_NAME, FILE_APPLY_PATCH_TOOL_NAME],
    }
}

/// Excludes tools that need a credential the user may not have. Offering
/// `image_generate` to someone with no image backend signed in only buys a
/// tool call that always fails. Read every time rather than cached: signing
/// in mid-session is the expected recovery from that tool's own error.
pub fn credential_exclusions() -> &'static [&'static str] {
    exclusions_without(
        StateDir::resolve().is_ok_and(|dir| images_available(&dir, &ProvidersConfig::load())),
    )
}

/// Split from the lookup so the policy is testable without depending on
/// whether the machine running the tests happens to be logged in.
fn exclusions_without(images_available: bool) -> &'static [&'static str] {
    if images_available {
        &[]
    } else {
        &[IMAGE_GENERATE_TOOL_NAME]
    }
}

pub const BATCH_TOOL_NAME: &str = "batch";
/// No longer registered: `code` runs plain computation. Kept so a restored session's earlier
/// calls still draw as scripts.
pub const PYTHON_EXECUTION_TOOL_NAME: &str = "python_execution";
pub const EXECUTION_ENVIRONMENT_TOOL_NAME: &str = "execution_environment";
pub const FILE_APPLY_PATCH_TOOL_NAME: &str = "file_apply_patch";
pub const FILE_EDIT_TOOL_NAME: &str = "file_edit";
pub const FILE_GLOB_TOOL_NAME: &str = "file_glob";
pub const FILE_GREP_TOOL_NAME: &str = "file_grep";
pub const FILE_INDEX_TOOL_NAME: &str = "file_index";
pub const FILE_READ_TOOL_NAME: &str = "file_read";
pub const FILE_WRITE_TOOL_NAME: &str = "file_write";
pub const IMAGE_GENERATE_TOOL_NAME: &str = "image_generate";
pub const MEMORY_TOOL_NAME: &str = "memory";
pub const QUESTION_TOOL_NAME: &str = "question";
pub const REQUEST_SECRET_TOOL_NAME: &str = "request_secret";
pub const SHELL_TOOL_NAME: &str = "shell";
pub const SKILL_TOOL_NAME: &str = "skill";
pub const SOURCE_CODE_CONTEXT_TOOL_NAME: &str = "source_code_context";
pub const SOURCE_CODE_REFS_TOOL_NAME: &str = "source_code_refs";
pub const TASK_TOOL_NAME: &str = "task";
pub const TASK_CONTROL_TOOL_NAME: &str = "task_control";
pub const TODOWRITE_TOOL_NAME: &str = "todo_write";
pub const TOOL_OUTPUT_TOOL_NAME: &str = "tool_output";
pub const VIEW_IMAGE_TOOL_NAME: &str = "view_image";
pub const WEBFETCH_TOOL_NAME: &str = "webfetch";
pub const WEBSEARCH_TOOL_NAME: &str = "websearch";

/// Containers own nested tool calls: their result is the list of children
/// rather than output of their own. Callers use this to follow the children
/// and to keep the parent row from collapsing over them.
pub fn is_container_tool(name: &str) -> bool {
    matches!(name, TASK_TOOL_NAME | BATCH_TOOL_NAME)
}

/// Tools that only run other calls, each of which dispatch judges on its own,
/// so [`ToolFilter::Reads`] admits them and gates their calls instead. `task`
/// is not among them: the agent it starts has a mode of its own.
pub const CHILD_GATED_TOOL_NAMES: &[&str] = &[BATCH_TOOL_NAME, CODE_TOOL_NAME];

pub const PLAN_WRITE_RESTRICTED: &str = "write restricted to plan file in plan mode";
/// Why plan mode refused a plugin or MCP tool that registered no read-only
/// effect Caudra can trust, and how the user can vouch for it.
pub const PLAN_UNVOUCHED_RESTRICTED: &str = "write restricted to plan file in plan mode. To vouch that this tool changes nothing, mark it `read_only` in your global permissions.toml and approve it in /permissions";
pub const READ_ONLY_TOOL_RESTRICTED: &str = "tool is not available in strict read-only mode";
/// Appended when the tool is listed but this one call is refused, so the model
/// narrows the call instead of concluding the tool is gone. The prefix above
/// stays first: the Lua runtime matches on it.
pub const READ_ONLY_CALL_GUIDANCE: &str = "this agent may only make calls that change nothing";
pub const DOOM_LOOP_MESSAGE: &str = "You have called this tool with identical input 3 times in a row. You are stuck in a loop. Break out and try a different approach.";
pub(crate) const DOOM_LOOP_GUIDANCE: &str =
    "You are stuck in a loop. Break out and try a different approach.";
pub const DEADLINE_EXCEEDED: &str = "timeout exceeded";

#[derive(Clone, Copy, Debug, Default)]
pub enum Deadline {
    #[default]
    None,
    At(Instant),
}

impl Deadline {
    pub fn after(duration: Duration) -> Self {
        Self::At(Instant::now() + duration)
    }

    pub fn check(self) -> Result<(), String> {
        match self {
            Self::None => Ok(()),
            Self::At(instant) if instant.saturating_duration_since(Instant::now()).is_zero() => {
                Err(DEADLINE_EXCEEDED.into())
            }
            Self::At(_) => Ok(()),
        }
    }

    pub fn remaining(self) -> Result<Option<Duration>, String> {
        match self {
            Self::None => Ok(None),
            Self::At(instant) => {
                let remaining = instant.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    Err(DEADLINE_EXCEEDED.into())
                } else {
                    Ok(Some(remaining))
                }
            }
        }
    }

    pub fn cap_timeout(self, timeout_secs: u64) -> Result<u64, String> {
        match self {
            Self::None => Ok(timeout_secs),
            Self::At(instant) => {
                let remaining = instant.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    Err(DEADLINE_EXCEEDED.into())
                } else {
                    Ok(timeout_secs.min(remaining.as_secs().max(1)))
                }
            }
        }
    }
}

/// A duration for somewhere too narrow to spare the spaces, so `1m 30s` reads
/// `1m30s`. Shared so a timeout says the same thing wherever it is shown.
pub fn humanize_duration(duration: Duration) -> String {
    caudra_hooks::duration::format(duration)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

pub fn timeout_annotation(timeout: Duration) -> String {
    format!("{} timeout", humanize_duration(timeout))
}

pub type LocalToolResult = BoxFuture<'static, Result<String, String>>;
pub type TypedLocalToolResult = BoxFuture<'static, Result<String, ToolError>>;
type LocalToolHandler = Arc<dyn Fn(Value, ToolContext) -> TypedLocalToolResult + Send + Sync>;

#[derive(Clone)]
pub struct LocalToolEntry {
    handler: LocalToolHandler,
    pub effect: ToolEffect,
    required: bool,
}

impl LocalToolEntry {
    pub fn required_output(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn is_required(&self) -> bool {
        self.required
    }

    pub fn call(&self, input: Value, ctx: ToolContext) -> TypedLocalToolResult {
        (self.handler)(input, ctx)
    }
}

pub type LocalToolFn = LocalToolEntry;
pub type LocalTools = Arc<HashMap<String, LocalToolEntry>>;

/// Coerces a closure into a [`LocalToolFn`]; the bound gives the boxed
/// future a coercion target that `Arc::new` alone does not.
pub fn local_tool<F>(f: F) -> LocalToolEntry
where
    F: Fn(Value, ToolContext) -> LocalToolResult + Send + Sync + 'static,
{
    audited_local_tool(ToolEffect::Unknown, f)
}

/// A failure from this handler is accounted as [`ToolFailure::Other`]; use
/// [`typed_local_tool`] when the handler knows why it failed.
pub fn audited_local_tool<F>(effect: ToolEffect, f: F) -> LocalToolEntry
where
    F: Fn(Value, ToolContext) -> LocalToolResult + Send + Sync + 'static,
{
    typed_local_tool(effect, move |input, ctx| {
        let call = f(input, ctx);
        Box::pin(async move { call.await.map_err(ToolError::from) })
    })
}

pub fn typed_local_tool<F>(effect: ToolEffect, f: F) -> LocalToolEntry
where
    F: Fn(Value, ToolContext) -> TypedLocalToolResult + Send + Sync + 'static,
{
    LocalToolEntry {
        handler: Arc::new(f),
        effect,
        required: false,
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub background: Option<crate::background::BackgroundTasks>,
    pub jobs: Option<JobScope>,
    /// Jobs this context may list and inspect but never owns, such as a side
    /// question's view of its session's. [`Self::job_scope`] never reads it.
    pub job_view: Option<JobView>,
    pub steering_observations: Option<ResponseObservations>,
    pub steering_order: Vec<usize>,
    pub provider: Arc<dyn Provider>,
    pub model: Arc<Model>,
    pub chat_provider: Arc<dyn Provider>,
    pub chat_model: Arc<Model>,
    pub event_tx: EventSender,
    pub mode: AgentMode,
    /// The session's plan, which outlives planning. Read it through
    /// [`ToolContext::session_plan`], where a planning mode's target wins.
    pub plan: Option<PlanTarget>,
    /// The session this run belongs to. A subagent inherits its parent's,
    /// so a tool can always tell which conversation it is serving. `None`
    /// when there is no session at all, like the `caudra index` one-shot.
    pub session_id: Option<SessionRef>,
    /// The space this run works in. A subagent inherits its parent's, with
    /// the limits given to it alone added.
    pub space: SpaceContext,
    /// The session tree's secrets, which its local shell commands receive. Shared with
    /// subagents. `None` without a session.
    pub secrets: Option<SessionSecrets>,
    pub task_environment: Vars,
    pub context_publisher: Option<ContextPublisher>,
    pub tool_output_store: Option<Arc<ToolOutputStore>>,
    pub tool_use_id: Option<String>,
    /// The history item of the call this context serves, once its
    /// conversation holds it. `None` for a call started before its response
    /// was whole.
    pub call_ref: Option<HistoryRef>,
    /// The conversation this agent's calls are kept in: the main one, or a
    /// subagent's, by its task id.
    pub stream: HistoryStream,
    pub root_tool_use_id: Option<String>,
    /// The tool result in this conversation that acknowledges owned job admission.
    /// Unlike the display root, this never names a call in a parent agent's history.
    pub local_root_tool_use_id: Option<String>,
    pub answers: Option<Arc<AnswerBroker>>,
    pub loaded_instructions: LoadedInstructions,
    pub cancel: CancelToken,
    pub mcp: Option<McpSession>,
    /// The variables this agent's `code` runs keep.
    pub code: CodeSession,
    /// The `code` module call this tool call serves, `None` for a call the model made itself.
    pub hosted: Option<HostedCall>,
    pub deadline: Deadline,
    pub config: AgentConfig,
    pub tool_output_lines: ToolOutputLines,
    pub permissions: Arc<PermissionManager>,
    pub timeouts: caudra_providers::Timeouts,
    pub file_tracker: Arc<FileReadTracker>,
    /// Serializes tool calls that declare the same file. Unlike `file_tracker`,
    /// a subagent inherits its parent's handle: staleness is per-agent, but two
    /// concurrent agents must not write one file at once.
    pub path_locks: Arc<PathLocks>,
    /// Every call id the session tree went by. Inherited by subagents like
    /// `path_locks`, since one map stores every agent's outputs by call id.
    pub call_ids: Arc<SessionCallIds>,
    /// Records what each call changes in the session directory. Inherited by
    /// subagents like `path_locks`, and `None` where recording is off or
    /// nothing reverts files, such as local headless runs.
    pub changes: Option<ChangeRecorder>,
    pub prompt_slots: Arc<crate::prompt::ResolvedSlots>,
    pub prompt_profiles: Arc<crate::prompt::profile::PromptProfileCatalog>,
    pub default_task_prompt_profile_name: Arc<str>,
    pub opts: RequestOptions,
    pub subagent_cancels: Arc<CancelMap<String>>,
    pub subagent_history: SubagentHistoryStore,
    pub registry: Arc<ToolRegistry>,
    pub audience: ToolAudience,
    pub tool_filter: ToolFilter,
    pub tool_ceiling: ToolFilter,
    pub profile_tool_policy: Arc<ProfileToolPolicy>,
    pub local_tools: LocalTools,
    pub tool_name_aliases: Option<caudra_providers::ToolNameAliases>,
    pub json_repair: Arc<json_repair::RepairState>,
    /// Streams a dispatched child's live bufs and annotations back to the
    /// caller (`caudra.agent.call_tool` with `on_live_buf`/`on_annotation`).
    /// Never inherited: `to_tool_context` clears it, and each caller sets
    /// it for its own call only.
    pub live_sink: Option<flume::Sender<ToolLive>>,
    /// Where the executor of a tracked shell attaches its live output. Set by
    /// dispatch for that one execution only, whether or not a sink watches it.
    pub shell_live: Option<ShellLive>,
    pub model_policy: Arc<ModelPolicy>,
    /// The `batch` children this response started before the message asking
    /// for them was whole. Set for the turn's own context only: a child that
    /// could start children of its own would keep the store alive through the
    /// context it inherited.
    pub speculative: Option<Arc<crate::agent::speculative::SpeculativeRuns>>,
    /// The open todos and latest request that output pointers judge a cut
    /// result's omitted lines against, redacted and bounded. Set only while
    /// that feature is on, and cleared for batch children and nested dispatch.
    pub decision_focus: Option<Value>,
    /// Once spent, dispatch and the `code` gateway refuse this run's calls.
    pub call_allowance: CallAllowance,
}

impl ToolContext {
    pub fn is_incognito(&self) -> bool {
        self.opts.purpose == Some(LedgerPurpose::Incognito.storage_name())
    }

    /// Why a call was refused before it ran, read from its own cancellation and
    /// deadline rather than from the refusal's text.
    pub fn refusal_failure(&self) -> ToolFailure {
        if self.cancel.is_cancelled() {
            ToolFailure::Cancelled
        } else if self.deadline.check().is_err() {
            ToolFailure::Timeout
        } else {
            ToolFailure::Other
        }
    }

    /// Why a call is refused because one of the files or directories it
    /// names lies outside the session's read roots, when its run is held to
    /// them. A link counts by where it resolves.
    pub fn outside_read_roots(&self, intent: &PermissionIntent) -> Option<&'static str> {
        let refusal = self.call_allowance.outside_refusal()?;
        let roots = self.permissions.read_roots();
        intent
            .resources
            .iter()
            .any(|resource| {
                matches!(
                    resource.kind,
                    PermissionResourceKind::File | PermissionResourceKind::Directory
                ) && !roots.admits(Path::new(&resource.value))
            })
            .then_some(refusal)
    }

    /// `intent` as the prompt of a `tool` call shows it, a module call the way its snippet wrote
    /// it.
    pub(crate) fn in_prompt(&self, tool: &str, mut intent: PermissionIntent) -> PermissionIntent {
        if let Some(hosted) = &self.hosted {
            intent.action = Some(hosted.called_as.clone());
        }
        intent.space_block = self.space_block(tool);
        intent
    }

    /// The name limits know a `tool` call by, a module call by its module's.
    pub(crate) fn limited_as<'a>(&'a self, tool: &'a str) -> &'a str {
        let hosted = self.hosted.as_ref().filter(|hosted| hosted.is_for(tool));
        hosted.map_or(tool, HostedCall::guarded)
    }

    /// What the prompt of a `tool` call offers to block in the space.
    pub(crate) fn space_block(&self, tool: &str) -> Option<SpaceBlock> {
        space_block(&self.space, self.limited_as(tool))
    }

    /// The `[agent.shell_env]` this agent's local shell commands receive.
    pub fn shell_env(&self) -> SpaceShellEnv {
        SpaceShellEnv::of(&self.config.shell_env, &self.space)
    }

    /// This context for a subagent called `name` that is also held to
    /// `limits`.
    pub(crate) fn held_to(&self, name: &str, limits: Limits) -> Result<Self, Refusal> {
        let space = self.space.with_limits(name, limits)?;
        Ok(Self {
            model_policy: Arc::new(self.model_policy.within(&space)),
            permissions: Arc::new(self.permissions.held_to(&space)),
            mcp: self.mcp.clone().map(|mcp| mcp.within(&space)),
            space,
            ..self.clone()
        })
    }

    /// Refuses the file a call names as `named` when the agent's space does
    /// not open it, for calls that look at a file before they ask for it.
    pub async fn check_open(&self, named: &str) -> Result<(), ToolError> {
        self.check_file(
            named,
            PermissionResourceKind::File,
            PermissionResourceAccess::Read,
            |permissions, file| permissions.check_walls(slice::from_ref(&file)),
        )
        .await
    }

    /// Refuses `access` to the file, or to the directory with all that is in
    /// it, that a call names as `named` where the file tools would be refused
    /// it, for calls that never ask for it.
    pub(crate) async fn check_unasked(
        &self,
        named: &str,
        kind: PermissionResourceKind,
        access: PermissionResourceAccess,
    ) -> Result<(), ToolError> {
        self.check_file(named, kind, access, PermissionManager::check_file)
            .await
    }

    async fn check_file(
        &self,
        named: &str,
        kind: PermissionResourceKind,
        access: PermissionResourceAccess,
        check: fn(&PermissionManager, PermissionResource) -> Result<(), PermissionPolicyError>,
    ) -> Result<(), ToolError> {
        let cwd = self.permissions.project_cwd();
        let Ok(path) = resolve_path(named, &cwd) else {
            return Ok(());
        };
        let file = filesystem_permission_resource(kind, Path::new(&path), access, &cwd);
        let permissions = Arc::clone(&self.permissions);
        smol::unblock(move || check(&permissions, file))
            .await
            .map_err(|error| ToolError::new(ToolFailure::Denied, error.to_string()))
    }

    pub fn job_scope(&self) -> Option<JobScope> {
        self.jobs
            .clone()
            .or_else(|| self.background.as_ref().map(|tasks| tasks.main_scope()))
    }

    /// What one estimated token is worth on the model that will read this
    /// call's result.
    pub fn token_scale(&self) -> TokenScale {
        calibration::scale(&self.model)
    }

    /// The plan this context's tools act on and its children inherit: the
    /// mode's own target while planning, the session binding otherwise.
    pub fn session_plan(&self) -> Option<PlanTarget> {
        self.mode.plan_target().or_else(|| self.plan.clone())
    }

    /// Whether [`Self::session_plan`] has one, without cloning it.
    pub fn has_session_plan(&self) -> bool {
        self.mode.has_session_plan(self.plan.as_ref())
    }

    pub fn mark_tool_result_repairable(&self) {
        if let Some(observations) = &self.steering_observations {
            observations.mark_repairable();
        }
    }

    pub fn resolve_tool_name_alias<'a>(&'a self, name: &'a str) -> &'a str {
        self.tool_name_aliases
            .as_ref()
            .and_then(|aliases| aliases.get(name))
            .map_or(name, String::as_str)
    }

    pub fn policy(&self) -> ToolPolicy {
        if self.mode.is_read_only() || self.audience == ToolAudience::RESEARCH_SUB {
            ToolPolicy::ReadOnly
        } else {
            ToolPolicy::Standard
        }
    }

    /// Reports what a decision feature did inside this call, for a row after
    /// its card. A context outside any call has no card to anchor it to.
    pub fn emit_decision(&self, draft: NoteDraft) {
        if let Some(sink) = self.note_sink() {
            sink.emit(draft);
        }
    }

    /// Where a decision surface inside this call places its rows: after the
    /// call's card. A context outside any call has none.
    pub fn note_sink(&self) -> Option<NoteSink> {
        let id = self.tool_use_id.clone()?;
        Some(NoteSink::new(self.event_tx.clone(), NoteAnchor::Tool(id)))
    }

    /// Shows on this call's card that `feature` is asking the engine, until
    /// the guard emits its note or drops.
    pub fn begin_decision(&self, decisions: &Decisions, feature: DecisionFeature) -> PendingNote {
        match self.note_sink() {
            Some(sink) => sink.begin(decisions, feature),
            None => PendingNote::unanchored(feature),
        }
    }
}

/// Live progress of a dispatched child tool, streamed while it runs.
pub enum ToolLive {
    Buf(Arc<SharedBuf>),
    Annotation(String),
    Usage(String),
    Progress(SubagentProgress),
}

pub fn expand_tilde(path: &str) -> Result<String, String> {
    if let Some(rest) = path.strip_prefix("~/") {
        let home = HOME.as_deref().ok_or("cannot expand ~: HOME not set")?;
        Ok(home.join(rest).to_string_lossy().into_owned())
    } else if path == "~" {
        let home = HOME.as_deref().ok_or("cannot expand ~: HOME not set")?;
        Ok(home.to_string_lossy().into_owned())
    } else {
        Ok(path.to_owned())
    }
}

/// `path` as a session reads it: `~` expanded, a relative one under `cwd`, the
/// session's directory, which one process serving sessions in many
/// directories cannot take from its own.
pub fn resolve_path(path: &str, cwd: &Path) -> Result<String, String> {
    Ok(cwd.join(expand_tilde(path)?).to_string_lossy().into_owned())
}

static HOME: LazyLock<Option<PathBuf>> = LazyLock::new(caudra_storage::paths::home);

/// The directory a test session works in, for calls that name no path.
#[cfg(test)]
pub(crate) const TEST_ROOT: &str = "/project";

/// `path` as a session's tool output names it: relative under `root`, the
/// session's directory, then under `~`, else absolute.
pub fn relative_path(path: &str, root: &Path) -> String {
    let p = Path::new(path);
    if let Ok(rel) = p.strip_prefix(root) {
        return format_rel("", ".", rel);
    }
    if let Some(home) = HOME.as_deref()
        && let Ok(rel) = p.strip_prefix(home)
    {
        return format_rel("~/", "~", rel);
    }
    path.to_string()
}

fn format_rel(prefix: &str, fallback: &str, rel: &Path) -> String {
    let s = rel.to_string_lossy();
    if s.is_empty() {
        fallback.into()
    } else {
        format!("{prefix}{s}")
    }
}

/// Convenience wrapper that always respects gitignore.
pub fn walk_builder(root: &str, patterns: &[&str]) -> Result<WalkBuilder, String> {
    walk_builder_opts(root, patterns, true)
}

/// `.git` is always excluded, even when `gitignore` is false.
pub fn walk_builder_opts(
    root: &str,
    patterns: &[&str],
    gitignore: bool,
) -> Result<WalkBuilder, String> {
    let mut ob = ignore::overrides::OverrideBuilder::new(root);
    ob.add("!.git").expect("!.git is a valid glob");

    for p in patterns {
        ob.add(p)
            .map_err(|e| format!("invalid glob pattern: {e}"))?;
    }

    let overrides = ob
        .build()
        .map_err(|e| format!("invalid glob pattern: {e}"))?;

    let mut wb = WalkBuilder::new(root);
    wb.hidden(false).overrides(overrides);
    if !gitignore {
        wb.ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false);
    }
    Ok(wb)
}

pub fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

pub(crate) fn truncate_bytes(line: &str, max_bytes: usize) -> String {
    if line.len() > max_bytes {
        let boundary = line.floor_char_boundary(max_bytes);
        format!("{}...", &line[..boundary])
    } else {
        line.to_owned()
    }
}

pub fn truncate_output(text: String, max_lines: usize, max_bytes: usize) -> String {
    const TRUNCATED_MARKER: &str = "[truncated]";
    let mut lines = text.lines();
    let mut result = String::new();
    let mut truncated = false;

    for _ in 0..max_lines {
        let Some(line) = lines.next() else { break };
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(line);
        if result.len() > max_bytes {
            let boundary = result.floor_char_boundary(max_bytes);
            result.truncate(boundary);
            truncated = true;
            break;
        }
    }

    if !truncated && lines.next().is_some() {
        truncated = true;
    }

    if truncated {
        result.push('\n');
        result.push_str(TRUNCATED_MARKER);
    }
    result
}

use caudra_providers::{CacheKey, Message, ProviderEvent, StreamResponse};

pub(crate) struct NullProvider;

impl Provider for NullProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, crate::AgentError>> {
        Box::pin(async { unreachable!() })
    }

    fn list_models(
        &self,
    ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, crate::AgentError>> {
        Box::pin(async { unreachable!() })
    }
}

pub fn standalone_tool_ctx(
    mode: &AgentMode,
    event_tx: &EventSender,
    cancel: CancelToken,
    permissions: Arc<PermissionManager>,
    file_tracker: Arc<FileReadTracker>,
    answers: Option<Arc<AnswerBroker>>,
    registry: Arc<ToolRegistry>,
) -> ToolContext {
    static PROVIDER: LazyLock<Arc<dyn Provider>> = LazyLock::new(|| Arc::new(NullProvider));
    static MODEL: LazyLock<Arc<Model>> =
        LazyLock::new(|| Arc::new(Model::from_spec("anthropic/claude-sonnet-4-20250514").unwrap()));
    ToolContext {
        provider: Arc::clone(&PROVIDER),
        job_view: None,
        steering_observations: None,
        steering_order: Vec::new(),
        speculative: None,
        decision_focus: None,
        call_allowance: CallAllowance::default(),
        model: Arc::clone(&MODEL),
        chat_provider: Arc::clone(&PROVIDER),
        chat_model: Arc::clone(&MODEL),
        event_tx: event_tx.clone(),
        mode: mode.clone(),
        plan: None,
        session_id: None,
        space: SpaceContext::detached(),
        secrets: None,
        task_environment: crate::template::env_vars(),
        context_publisher: None,
        tool_output_store: None,
        tool_use_id: None,
        call_ref: None,
        stream: HistoryStream::Main,
        root_tool_use_id: None,
        local_root_tool_use_id: None,
        answers,
        loaded_instructions: LoadedInstructions::new(),
        cancel,
        mcp: None,
        code: CodeSession::default(),
        hosted: None,
        deadline: Deadline::None,
        config: AgentConfig::default(),
        tool_output_lines: ToolOutputLines::default(),
        permissions,
        timeouts: caudra_providers::Timeouts::default(),
        file_tracker,
        // Every caller is a one-shot or a test, so nothing shares these.
        path_locks: PathLocks::fresh(),
        call_ids: Arc::default(),
        changes: None,
        prompt_slots: Arc::new(crate::prompt::ResolvedSlots::default()),
        prompt_profiles: Arc::new(crate::prompt::profile::PromptProfileCatalog::default()),
        default_task_prompt_profile_name: Arc::from(crate::prompt::profile::BUILTIN_PROFILE_NAME),
        opts: RequestOptions::default(),
        subagent_cancels: Arc::new(CancelMap::new()),
        subagent_history: SubagentHistoryStore::default(),
        registry,
        audience: ToolAudience::MAIN,
        tool_filter: ToolFilter::All,
        tool_ceiling: ToolFilter::All,
        profile_tool_policy: Arc::default(),
        local_tools: LocalTools::default(),
        tool_name_aliases: None,
        json_repair: Arc::new(json_repair::RepairState::default()),
        live_sink: None,
        model_policy: Arc::new(ModelPolicy::default()),
        background: None,
        jobs: None,
        shell_live: None,
    }
}

/// Minimal ToolContext for CLI one-shot tool execution (e.g. `caudra index`).
/// Allows everything, sends events to a dummy channel, uses no model.
pub fn cli_tool_ctx(project_cwd: &Path) -> ToolContext {
    let (tx, _rx) = flume::unbounded::<crate::Envelope>();
    let event_tx = crate::EventSender::new(tx, 0);
    standalone_tool_ctx(
        &AgentMode::Build,
        &event_tx,
        CancelToken::none(),
        Arc::new(PermissionManager::new_nonpersistent(
            caudra_config::PermissionsConfig {
                default: caudra_config::DefaultEffect::Allow,
                rules: vec![],
                ..Default::default()
            },
            project_cwd.to_path_buf(),
            Arc::default(),
        )),
        Arc::new(FileReadTracker::new()),
        None,
        Arc::clone(ToolRegistry::global_arc()),
    )
}

pub mod test_support {
    use std::borrow::Cow;

    use caudra_providers::Billing;
    use caudra_providers::provider_accounts::{
        ProviderAccountTier, RoutedProviderAccount, SelectionMode,
    };
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;

    use crate::{Envelope, EventSender, StoredSession, ToolOutput};

    use super::*;

    pub const GUARDED_TOOL_NAME: &str = "guarded_mock";
    /// The provider account [`api_key_account`] names.
    pub const SERVING_ACCOUNT: &str = "work-api";
    /// The provider account [`subscription_account`] names.
    pub const SUBSCRIPTION_ACCOUNT: &str = "personal-plan";
    const SERVING_POOL_SIZE: usize = 2;
    const OUTPUT_OWNER_MODEL: &str = "test/model";
    const OUTPUT_OWNER_CWD: &str = "/project";

    /// A provider account of `provider` that signs in with an API key, as
    /// routing reports it on the response it served.
    pub fn api_key_account(provider: &str) -> RoutedProviderAccount {
        routed_account(provider, SERVING_ACCOUNT, Billing::Api)
    }

    /// A provider account of `provider` whose subscription covers what it
    /// serves.
    pub fn subscription_account(provider: &str) -> RoutedProviderAccount {
        routed_account(provider, SUBSCRIPTION_ACCOUNT, Billing::Subscription)
    }

    fn routed_account(provider: &str, name: &str, billing: Billing) -> RoutedProviderAccount {
        RoutedProviderAccount {
            provider: provider.to_owned(),
            name: name.to_owned(),
            billing,
            mode: SelectionMode::Auto,
            left_percent: None,
            tightest_window: None,
            tier: ProviderAccountTier::Healthy,
            pool_size: SERVING_POOL_SIZE,
        }
    }

    /// Saves the session row that a test's tool outputs belong to.
    pub fn save_output_owner(state_dir: &StateDir, session: SessionId) {
        let mut stored = StoredSession::new(OUTPUT_OWNER_MODEL, OUTPUT_OWNER_CWD);
        stored.id = session;
        stored
            .save(state_dir)
            .expect("save the output owner session");
    }

    pub struct GuardedMock;

    struct GuardedInvocation;

    impl registry::ToolInvocation for GuardedInvocation {
        fn start_header(&self, _root: &Path) -> registry::HeaderFuture {
            registry::HeaderFuture::Ready(registry::HeaderResult::plain("mock".into()))
        }
        fn permission_scopes<'a>(
            &'a self,
            _ctx: &'a ToolContext,
        ) -> registry::BoxFuture<'a, Option<registry::PermissionScopes>> {
            Box::pin(std::future::ready(Some(
                registry::PermissionScopes::single("guarded".into()),
            )))
        }
        fn execute<'a>(self: Box<Self>, _ctx: &'a ToolContext) -> registry::ExecFuture<'a> {
            Box::pin(async {
                registry::ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain("ok".into())))
            })
        }
    }

    impl registry::Tool for GuardedMock {
        fn name(&self) -> &str {
            GUARDED_TOOL_NAME
        }
        fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
            "guarded mock".into()
        }
        fn schema(&self) -> Value {
            serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn parse(
            &self,
            _input: &Value,
        ) -> Result<Box<dyn registry::ToolInvocation>, registry::ParseError> {
            Ok(Box::new(GuardedInvocation))
        }
    }

    pub const MOCK_TOOL_OUTPUT: &str = "mock";

    /// A tool whose name and audience the caller chooses, so a test can pin one
    /// to a real deferred builtin name and watch what the split does with it.
    pub struct NamedMock(&'static str, ToolAudience);

    struct NamedInvocation;

    impl registry::ToolInvocation for NamedInvocation {
        fn start_header(&self, _root: &Path) -> registry::HeaderFuture {
            registry::HeaderFuture::Ready(registry::HeaderResult::plain(MOCK_TOOL_OUTPUT.into()))
        }
        fn execute<'a>(self: Box<Self>, _ctx: &'a ToolContext) -> registry::ExecFuture<'a> {
            Box::pin(async {
                registry::ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain(
                    MOCK_TOOL_OUTPUT.into(),
                )))
            })
        }
    }

    impl registry::Tool for NamedMock {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
            MOCK_TOOL_OUTPUT.into()
        }
        fn schema(&self) -> Value {
            serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
        }
        fn audience(&self) -> ToolAudience {
            self.1
        }
        fn parse(
            &self,
            _input: &Value,
        ) -> Result<Box<dyn registry::ToolInvocation>, registry::ParseError> {
            Ok(Box::new(NamedInvocation))
        }
    }

    impl NamedMock {
        pub fn new(name: &'static str, audience: ToolAudience) -> Self {
            Self(name, audience)
        }

        pub fn source() -> registry::ToolSource {
            registry::ToolSource::Native {
                owner: Arc::from(MOCK_TOOL_OUTPUT),
                contract: Arc::from(MOCK_TOOL_OUTPUT),
                trusted: true,
            }
        }
    }

    static TEST_PERMISSIONS: LazyLock<Arc<PermissionManager>> = LazyLock::new(|| {
        Arc::new(PermissionManager::new_nonpersistent(
            caudra_config::PermissionsConfig {
                default: caudra_config::DefaultEffect::Allow,
                rules: vec![],
                ..Default::default()
            },
            std::path::PathBuf::from("/tmp"),
            Arc::default(),
        ))
    });

    pub fn stub_ctx_with(
        mode: &AgentMode,
        event_tx: Option<&EventSender>,
        tool_use_id: Option<&str>,
    ) -> ToolContext {
        let fallback_tx;
        let event_tx = match event_tx {
            Some(tx) => tx,
            None => {
                fallback_tx = EventSender::new(flume::unbounded::<Envelope>().0, 0);
                &fallback_tx
            }
        };
        let mut ctx = standalone_tool_ctx(
            mode,
            event_tx,
            CancelToken::none(),
            Arc::clone(&TEST_PERMISSIONS),
            Arc::new(FileReadTracker::new()),
            None,
            Arc::new(ToolRegistry::new()),
        );
        ctx.tool_use_id = tool_use_id.map(String::from);
        ctx
    }

    pub fn stub_ctx(mode: &AgentMode) -> ToolContext {
        stub_ctx_with(mode, None, None)
    }

    /// Capture leaf names and response-wide repairability for cross-crate
    /// dispatch tests without exposing the runtime's pattern fingerprints.
    pub fn observe_tool_calls(
        ctx: &mut ToolContext,
        window: usize,
    ) -> impl FnOnce() -> (Vec<String>, bool) + use<> {
        let observations = ResponseObservations::new(window);
        ctx.steering_observations = Some(observations.clone());
        move || {
            let (facts, all_repairable) = observations.take();
            (
                facts.into_iter().map(|fact| fact.name).collect(),
                all_repairable,
            )
        }
    }

    #[cfg(test)]
    pub(crate) fn stub_ctx_with_permissions(
        mode: &AgentMode,
        permissions: Arc<PermissionManager>,
    ) -> ToolContext {
        let (tx, _rx) = flume::unbounded::<crate::Envelope>();
        let event_tx = EventSender::new(tx, 0);
        let mut ctx = standalone_tool_ctx(
            mode,
            &event_tx,
            CancelToken::none(),
            permissions,
            Arc::new(FileReadTracker::new()),
            None,
            Arc::new(ToolRegistry::new()),
        );
        ctx.tool_use_id = None;
        ctx
    }

    /// A context whose session runs in `cwd` under the configured `rules`,
    /// wherever the test process runs.
    #[cfg(test)]
    pub(crate) fn stub_ctx_in(
        cwd: &Path,
        rules: Vec<caudra_config::PermissionRule>,
    ) -> ToolContext {
        stub_ctx_with_permissions(
            &AgentMode::Build,
            Arc::new(PermissionManager::new_nonpersistent(
                caudra_config::PermissionsConfig {
                    rules,
                    ..Default::default()
                },
                cwd.to_path_buf(),
                Arc::default(),
            )),
        )
    }

    /// A manager that holds every call to `guard`, then applies `default`.
    #[cfg(test)]
    pub(crate) fn guarded_permissions(
        guard: Arc<dyn crate::permissions::ToolGuard>,
        default: caudra_config::DefaultEffect,
    ) -> Arc<PermissionManager> {
        let plugins = Arc::new(crate::permissions::PluginRuleStore::default());
        plugins.set_guard(guard);
        Arc::new(PermissionManager::new_nonpersistent(
            caudra_config::PermissionsConfig {
                default,
                ..Default::default()
            },
            std::path::PathBuf::from(TEST_ROOT),
            plugins,
        ))
    }

    /// A context with a user to ask: its permission prompts go out on `event_tx`, for a test to
    /// answer through `permissions`.
    pub fn stub_ctx_asking(
        mode: &AgentMode,
        permissions: Arc<PermissionManager>,
        event_tx: &EventSender,
    ) -> ToolContext {
        standalone_tool_ctx(
            mode,
            event_tx,
            CancelToken::none(),
            permissions,
            Arc::new(FileReadTracker::new()),
            Some(Arc::default()),
            Arc::new(ToolRegistry::new()),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs::{self, File};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::AgentEvent;
    use crate::decisions::{DecisionFeature, NoteOutcome};
    use caudra_config::decisions::FeatureMode;

    const LINE_LIMIT: usize = 500;
    const DECISION_SUMMARY: &str = "moved 3 of 12 rows up";
    const DECISION_TOOL_USE_ID: &str = "toolu_decision";

    #[test_case(true  ; "vision_model_keeps_view_image")]
    #[test_case(false ; "text_only_model_loses_view_image")]
    fn from_config_gates_view_image_on_vision(vision: bool) {
        let mut model = Model::from_spec("anthropic/claude-opus-4-8").unwrap();
        model.supports_vision_override = Some(vision);
        let filter = ToolFilter::from_config(&AgentConfig::default(), &model, &[]);
        assert_eq!(filter.matches(VIEW_IMAGE_TOOL_NAME), vision);
        assert!(
            filter.matches(FILE_READ_TOOL_NAME),
            "unrelated tools stay enabled"
        );
    }

    /// Never both: the model that has to choose between two mutating editors
    /// is the one that picks wrong.
    #[test_case("openai/gpt-5.6-sol", FILE_APPLY_PATCH_TOOL_NAME, FILE_EDIT_TOOL_NAME ; "gpt gets apply_patch")]
    #[test_case("anthropic/claude-opus-4-8", FILE_EDIT_TOOL_NAME, FILE_APPLY_PATCH_TOOL_NAME ; "claude gets edit")]
    #[test_case("llama-cpp/qwen3.8-27b", FILE_EDIT_TOOL_NAME, FILE_APPLY_PATCH_TOOL_NAME ; "an openai shaped local server gets edit")]
    fn exactly_one_editor_reaches_the_model(spec: &str, offered: &str, withheld: &str) {
        let model = Model::from_spec(spec).unwrap();
        let filter = ToolFilter::from_config(&AgentConfig::default(), &model, &[]);

        assert!(filter.matches(offered), "{spec} lost its editor");
        assert!(!filter.matches(withheld), "{spec} was offered both editors");
        assert!(
            filter.matches(FILE_WRITE_TOOL_NAME),
            "file_write serves both contracts and stays"
        );
    }

    #[test_case(true  ; "signed_in_user_is_offered_image_generate")]
    #[test_case(false ; "signed_out_user_never_learns_it_exists")]
    fn image_generate_is_gated_on_an_image_backend(available: bool) {
        let excluded = exclusions_without(available);
        assert_eq!(
            excluded.contains(&IMAGE_GENERATE_TOOL_NAME),
            !available,
            "a tool that can only fail must not be advertised"
        );
    }

    #[test_case(false ; "off_by_default")]
    #[test_case(true ; "offered_when_turned_on")]
    fn code_intel_is_offered_only_when_configured(enabled: bool) {
        let mut config = AgentConfig::default();
        config.code_intel.tool = enabled;
        let filter = ToolFilter::ceiling_from_config(&config, &[]);
        assert_eq!(filter.matches(CODE_INTEL_TOOL_NAME), enabled);
        assert!(filter.matches(SOURCE_CODE_REFS_TOOL_NAME));
    }

    #[test]
    fn config_filter_does_not_grant_infrastructure_by_name() {
        let model = Model::from_spec("anthropic/claude-opus-4-8").unwrap();
        let config = AgentConfig {
            allowed_tools: vec![FILE_READ_TOOL_NAME.into()],
            disabled_tools: INTERNAL_COMPANION_TOOL_NAMES
                .iter()
                .map(|name| (*name).into())
                .collect(),
            ..Default::default()
        };

        let filter = ToolFilter::from_config(&config, &model, INTERNAL_COMPANION_TOOL_NAMES);

        assert!(filter.matches(FILE_READ_TOOL_NAME));
        assert!(!filter.matches(TOOL_OUTPUT_TOOL_NAME));
        assert!(!filter.matches(SHELL_TOOL_NAME));
        assert!(is_tool_enabled(
            &config.disabled_tools,
            TOOL_OUTPUT_TOOL_NAME
        ));
    }

    #[test_case("probe_tool", true ; "plugin_tool")]
    #[test_case("ProbeTool", true ; "plugin_tool_with_capitals")]
    #[test_case("github.create_issue", false ; "mcp_tool_is_left_to_the_mcp_session")]
    fn ceiling_keeps_every_allowed_registry_name(name: &str, kept: bool) {
        let config = AgentConfig {
            allowed_tools: vec![SHELL_TOOL_NAME.into(), name.into()],
            ..Default::default()
        };
        let filter = ToolFilter::ceiling_from_config(&config, &[]);
        assert_eq!(filter.matches(name), kept);
        assert!(filter.matches(SHELL_TOOL_NAME));
    }

    #[test]
    fn explicit_empty_filter_stays_no_tools() {
        let filter = ToolFilter::Only(Vec::new());

        assert!(!filter.matches(TOOL_OUTPUT_TOOL_NAME));
        assert!(!filter.matches(FILE_READ_TOOL_NAME));
    }

    #[test]
    fn filter_intersection_cannot_restore_parent_exclusions() {
        let child = ToolFilter::Only(vec![FILE_READ_TOOL_NAME.into(), SHELL_TOOL_NAME.into()]);
        let parent = ToolFilter::Only(vec![FILE_READ_TOOL_NAME.into(), TASK_TOOL_NAME.into()]);
        let filter = child.intersect(&parent);
        assert!(filter.matches(FILE_READ_TOOL_NAME));
        assert!(!filter.matches(SHELL_TOOL_NAME));
        assert!(!filter.matches(TASK_TOOL_NAME));

        let filter = ToolFilter::AllExcept(vec![SHELL_TOOL_NAME.into()])
            .intersect(&ToolFilter::AllExcept(vec![FILE_WRITE_TOOL_NAME.into()]));
        assert!(filter.matches(FILE_READ_TOOL_NAME));
        assert!(!filter.matches(SHELL_TOOL_NAME));
        assert!(!filter.matches(FILE_WRITE_TOOL_NAME));
    }

    fn reads_of_read_and_shell() -> ToolFilter {
        ToolFilter::Only(vec![FILE_READ_TOOL_NAME.into(), SHELL_TOOL_NAME.into()]).reads_only()
    }

    #[test_case(reads_of_read_and_shell(), ToolFilter::All ; "over_all")]
    #[test_case(reads_of_read_and_shell(), ToolFilter::All.for_mode(&AgentMode::ReadOnly) ; "over_read_only")]
    #[test_case(ToolFilter::All.for_mode(&AgentMode::ReadOnly), reads_of_read_and_shell() ; "under_read_only")]
    #[test_case(ToolFilter::All, reads_of_read_and_shell() ; "inherited")]
    fn the_strictest_level_survives_an_intersection(requested: ToolFilter, inherited: ToolFilter) {
        let filter = requested
            .intersect(&inherited)
            .excluding(&[SHELL_TOOL_NAME])
            .for_mode(&AgentMode::ReadOnly);

        assert!(filter.admits_only_reads());
        assert!(filter.is_read_only());
        assert!(filter.matches(FILE_READ_TOOL_NAME));
        assert!(!filter.matches(SHELL_TOOL_NAME));
        assert!(!filter.matches(FILE_WRITE_TOOL_NAME));
    }

    #[test]
    fn session_local_tools_can_extend_an_inherited_filter() {
        let filter = ToolFilter::Only(vec![FILE_READ_TOOL_NAME.into()])
            .including(["structured_output".into()]);
        assert!(filter.matches(FILE_READ_TOOL_NAME));
        assert!(filter.matches("structured_output"));
        assert!(!filter.matches(SHELL_TOOL_NAME));
    }

    #[test]
    fn the_managed_output_companion_is_a_builtin_name() {
        assert!(is_builtin_tool(TOOL_OUTPUT_TOOL_NAME));
        assert!(all_builtin_tool_names().contains(&TOOL_OUTPUT_TOOL_NAME));
    }

    #[test_case(30,  "30s timeout"   ; "seconds_only")]
    #[test_case(120, "2m timeout"    ; "minutes_only")]
    #[test_case(90,  "1m30s timeout" ; "mixed")]
    fn timeout_annotation_cases(secs: u64, expected: &str) {
        assert_eq!(timeout_annotation(Duration::from_secs(secs)), expected);
    }

    /// Sub-second input is what separates this from `timeout_annotation`,
    /// which only ever sees whole seconds.
    #[test_case(600_000, "10m"     ; "a_round_timeout_is_one_unit")]
    #[test_case(120_000, "2m"      ; "minutes_only")]
    #[test_case(5_000,   "5s"      ; "seconds_only")]
    #[test_case(1_500,   "1s500ms" ; "a_tail_keeps_its_millis")]
    #[test_case(250,     "250ms"   ; "under_a_second_stays_millis")]
    fn humanize_duration_cases(millis: u64, expected: &str) {
        assert_eq!(humanize_duration(Duration::from_millis(millis)), expected);
    }

    #[test_case(Deadline::None,                          120, 120 ; "none_passes_through")]
    #[test_case(Deadline::after(Duration::from_secs(60)), 10,  10  ; "requested_under_remaining")]
    fn cap_timeout_ok(deadline: Deadline, requested: u64, expected: u64) {
        assert_eq!(deadline.cap_timeout(requested).unwrap(), expected);
    }

    #[test]
    fn cap_timeout_clamps_to_remaining() {
        let clamped = Deadline::after(Duration::from_secs(3600))
            .cap_timeout(7200)
            .unwrap();
        assert!(clamped <= 3600, "expected <= 3600, got {clamped}");
    }

    #[test]
    fn cap_timeout_expired() {
        let expired = Deadline::At(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());
        assert_eq!(expired.cap_timeout(120).unwrap_err(), DEADLINE_EXCEEDED);
    }

    #[test_case("short",                            "short"                             ; "short_passthrough")]
    #[test_case(&"x".repeat(LINE_LIMIT),       &"x".repeat(LINE_LIMIT)        ; "exact_boundary")]
    #[test_case(&"x".repeat(LINE_LIMIT + 500), &format!("{}...", "x".repeat(LINE_LIMIT)) ; "long_truncated")]
    #[test_case(&format!("{}\u{1F600}", "a".repeat(LINE_LIMIT - 1)), &format!("{}...", "a".repeat(LINE_LIMIT - 1)) ; "multibyte_char_boundary")]
    #[test_case(&format!("{}\u{0430}tail", "a".repeat(LINE_LIMIT - 1)), &format!("{}...", "a".repeat(LINE_LIMIT - 1)) ; "two_byte_char_boundary")]
    fn truncate_bytes_cases(input: &str, expected: &str) {
        let result = truncate_bytes(input, LINE_LIMIT);
        assert_eq!(result, expected);
    }

    #[test]
    fn truncate_output_respects_line_and_byte_limits() {
        const MAX_LINES: usize = 2000;
        const MAX_BYTES: usize = 50 * 1024;

        let many_lines: String = (0..MAX_LINES + 500)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let result = truncate_output(many_lines, MAX_LINES, MAX_BYTES);
        assert!(result.ends_with("[truncated]"));

        let many_bytes = "x".repeat(MAX_BYTES + 1000);
        let result = truncate_output(many_bytes, MAX_LINES, MAX_BYTES);
        assert!(result.ends_with("[truncated]"));
    }

    #[test]
    fn grep_search_finds_filters_and_skips_binary() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "hello world\ngoodbye world").unwrap();
        fs::write(dir.path().join("b.rs"), "hello rust").unwrap();
        fs::write(dir.path().join("bin.dat"), b"hello \x00 binary").unwrap();
        let dir_str = dir.path().to_string_lossy().to_string();

        let params = grep::GrepParams::new("hello".into(), dir_str.clone());
        let (_, entries) = grep::grep_search(params).unwrap();
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"a.txt"));
        assert!(paths.contains(&"b.rs"));
        assert!(!paths.contains(&"bin.dat"));

        let mut params = grep::GrepParams::new("hello".into(), dir_str.clone());
        params.include = Some("*.rs".into());
        let (_, entries) = grep::grep_search(params).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "b.rs");

        let params = grep::GrepParams::new("zzzznotfound".into(), dir_str);
        let (_, entries) = grep::grep_search(params).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn grep_search_single_file_preserves_filename() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("demo.rs");
        fs::write(&file, "fn main() {}\n").unwrap();

        let params = grep::GrepParams::new("fn main".into(), file.to_string_lossy().into());
        let (_, entries) = grep::grep_search(params).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "demo.rs");
    }

    #[test]
    fn grep_search_invalid_regex_returns_error() {
        let dir = TempDir::new().unwrap();
        let params = grep::GrepParams::new("[invalid".into(), dir.path().to_string_lossy().into());
        let err = grep::grep_search(params).unwrap_err();
        assert!(err.contains(grep::INVALID_REGEX), "got: {err}");
    }

    #[test]
    fn grep_search_multiline_groups_spanning_lines() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("span.rs"), "fn foo() {\n    bar\n}\n").unwrap();

        let params =
            grep::GrepParams::new("(?s)foo.*\\n}".into(), dir.path().to_string_lossy().into());
        let (_, entries) = grep::grep_search(params).unwrap();
        assert_eq!(entries.len(), 1);
        let lines = &entries[0].groups[0].lines;
        assert!(lines.iter().any(|l| l.text.contains("foo") && l.is_match));
    }

    #[test]
    fn grep_search_context_lines_surround_matches() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("ctx.rs"),
            "l1\nl2\nA\nl4\nl5\nl6\nl7\nl8\nB\nl10\n",
        )
        .unwrap();

        let mut params = grep::GrepParams::new("A|B".into(), dir.path().to_string_lossy().into());
        params.context_before = 1;
        params.context_after = 1;
        let (_, entries) = grep::grep_search(params).unwrap();
        assert_eq!(entries[0].groups.len(), 2);

        let g0 = &entries[0].groups[0].lines;
        assert!(g0.iter().any(|l| l.text == "l2" && !l.is_match));
        assert!(g0.iter().any(|l| l.text == "A" && l.is_match));

        let g1 = &entries[0].groups[1].lines;
        assert!(g1.iter().any(|l| l.text == "B" && l.is_match));
        assert!(g1.iter().any(|l| l.text == "l10" && !l.is_match));
    }

    #[test]
    fn grep_search_parallel_stable_under_repeated_calls() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let tied_mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        for i in 0..20u32 {
            let path = root.join(format!("f{i:03}.rs"));
            fs::write(&path, format!("needle {i}\n")).unwrap();
            let f = File::options().write(true).open(&path).unwrap();
            f.set_modified(tied_mtime).unwrap();
        }
        let path_str = root.to_string_lossy().to_string();

        let mut reference: Option<Vec<(String, usize, bool)>> = None;
        for _ in 0..20 {
            let mut params = grep::GrepParams::new("needle".into(), path_str.clone());
            params.limit = 1000;
            let (_, entries) = grep::grep_search(params).unwrap();

            let flat: Vec<(String, usize, bool)> = entries
                .iter()
                .flat_map(|e| {
                    e.groups.iter().flat_map(|g| {
                        g.lines
                            .iter()
                            .map(|l| (e.path.clone(), l.line_nr, l.is_match))
                    })
                })
                .collect();
            match &reference {
                None => reference = Some(flat),
                Some(prev) => assert_eq!(flat, *prev),
            }
        }
    }

    #[test]
    fn grep_search_limit_truncates_groups_after_sort() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for i in 0..10u32 {
            fs::write(root.join(format!("m_{i}.rs")), "hit\n").unwrap();
        }

        let mut params = grep::GrepParams::new("hit".into(), root.to_string_lossy().into());
        params.limit = 3;
        let (_, entries) = grep::grep_search(params).unwrap();

        let total_groups: usize = entries.iter().map(|e| e.groups.len()).sum();
        assert_eq!(total_groups, 3);
    }

    #[test]
    fn walk_builder_excludes_dot_git_shows_dotfiles_and_filters_globs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/config"), "stuff").unwrap();
        fs::write(root.join(".git/objects/abc123"), "blob").unwrap();
        fs::write(root.join(".env"), "SECRET=42").unwrap();
        fs::write(root.join("lib.rs"), "pub fn foo() {}").unwrap();
        fs::write(root.join("main.py"), "print('hi')").unwrap();

        let root_str = root.to_string_lossy();
        let collect = |patterns: &[&str]| -> Vec<String> {
            walk_builder(&root_str, patterns)
                .unwrap()
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|ft| ft.is_file()))
                .map(|e| {
                    e.path()
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        };

        let all = collect(&[]);
        assert!(all.contains(&"lib.rs".into()));
        assert!(all.contains(&".env".into()), "dotfiles must be shown");
        assert!(
            !all.iter().any(|p| p.starts_with(".git")),
            ".git must be excluded"
        );

        let rs_only = collect(&["*.rs"]);
        assert!(rs_only.contains(&"lib.rs".into()));
        assert!(!rs_only.contains(&"main.py".into()), "glob must filter");
        assert!(!rs_only.iter().any(|p| p.starts_with(".git")));
    }

    #[test]
    fn relative_path_cases() {
        let cwd = env::current_dir().unwrap();
        let home = caudra_storage::paths::home().unwrap();

        let cases: &[(&str, &str)] = &[
            (&format!("{}/src/main.rs", cwd.display()), "src/main.rs"),
            (&cwd.to_string_lossy(), "."),
            (
                &format!("{}/.config/something.toml", home.display()),
                "~/.config/something.toml",
            ),
            ("/etc/hosts", "/etc/hosts"),
        ];
        for (input, expected) in cases {
            assert_eq!(relative_path(input, &cwd), *expected, "input: {input}");
        }

        let no_partial = format!("{}sibling/file.txt", home.display());
        assert_eq!(relative_path(&no_partial, &cwd), no_partial);
    }

    #[test]
    fn resolve_path_cases() {
        let cwd = env::current_dir().unwrap();
        let home = caudra_storage::paths::home().unwrap();

        assert_eq!(
            resolve_path("~/foo/bar", &cwd).unwrap(),
            home.join("foo/bar").to_string_lossy()
        );
        assert_eq!(resolve_path("~", &cwd).unwrap(), home.to_string_lossy());
        assert_eq!(expand_tilde("src/main.rs").unwrap(), "src/main.rs");
        assert_eq!(expand_tilde("~other/file.rs").unwrap(), "~other/file.rs");
        assert_eq!(
            resolve_path("src/main.rs", &cwd).unwrap(),
            cwd.join("src/main.rs").to_string_lossy()
        );

        // `/etc/hosts` is absolute on Unix (passed through unchanged) but
        // root-relative on Windows (no drive prefix, so `is_relative()` is
        // true and it gets joined with cwd, producing e.g. `C:\etc\hosts`).
        #[cfg(windows)]
        {
            #[allow(clippy::join_absolute_paths)]
            let expected = cwd.join("/etc/hosts");
            assert_eq!(
                resolve_path("/etc/hosts", &cwd).unwrap(),
                expected.to_string_lossy()
            );
        }
        #[cfg(not(windows))]
        assert_eq!(resolve_path("/etc/hosts", &cwd).unwrap(), "/etc/hosts");
    }

    #[test]
    fn walk_builder_opts_gitignore_false_includes_ignored() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root)
            .status()
            .unwrap();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        fs::write(root.join("test.log"), "log data").unwrap();
        fs::write(root.join("test.txt"), "text data").unwrap();

        let root_str = root.to_string_lossy();

        let collect = |wb: WalkBuilder| -> Vec<String> {
            wb.build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|ft| ft.is_file()))
                .map(|e| e.into_path().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        };

        let with_ignored = collect(walk_builder_opts(&root_str, &[], false).unwrap());
        assert!(
            with_ignored.iter().any(|p| p.ends_with("test.log")),
            "gitignore=false should include test.log, got: {with_ignored:?}"
        );
        assert!(
            with_ignored.iter().any(|p| p.ends_with("test.txt")),
            "gitignore=false should include test.txt, got: {with_ignored:?}"
        );

        let without_ignored = collect(walk_builder_opts(&root_str, &[], true).unwrap());
        assert!(
            !without_ignored.iter().any(|p| p.ends_with("test.log")),
            "gitignore=true should exclude test.log, got: {without_ignored:?}"
        );
        assert!(
            without_ignored.iter().any(|p| p.ends_with("test.txt")),
            "gitignore=true should include test.txt, got: {without_ignored:?}"
        );

        assert!(
            !with_ignored.iter().any(|p| p.contains(".git/")),
            ".git/ must be excluded even with gitignore=false, got: {with_ignored:?}"
        );
    }

    #[test]
    fn walk_builder_invalid_pattern_returns_error() {
        let tmp = TempDir::new().unwrap();
        let root_str = tmp.path().to_string_lossy();
        let err = walk_builder(&root_str, &["["]).unwrap_err();
        assert!(
            err.contains("invalid glob pattern"),
            "expected 'invalid glob pattern', got: {err}"
        );
    }

    #[test]
    fn all_builtin_names_no_duplicates() {
        let names = all_builtin_tool_names();
        let mut seen = std::collections::HashSet::new();
        for name in &names {
            assert!(seen.insert(name), "duplicate builtin tool name: {name}");
        }
    }

    #[test_case(Some(DECISION_TOOL_USE_ID); "a_call_anchors_the_note_to_its_card")]
    #[test_case(None; "no_call_sends_nothing")]
    fn emit_decision_anchors_the_note_to_the_call(tool_use_id: Option<&str>) {
        let (tx, rx) = flume::unbounded();
        let event_tx = EventSender::new(tx, 0);
        let ctx = test_support::stub_ctx_with(&AgentMode::Build, Some(&event_tx), tool_use_id);
        ctx.emit_decision(NoteDraft {
            feature: DecisionFeature::SourceCodeContext,
            mode: FeatureMode::Enforce,
            outcome: NoteOutcome::Acted,
            summary: DECISION_SUMMARY.into(),
            details: Vec::new(),
            screening: None,
        });
        let anchors: Vec<NoteAnchor> = rx
            .try_iter()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::Decision(note) => Some(note.anchor),
                _ => None,
            })
            .collect();
        let expected: Vec<NoteAnchor> = tool_use_id
            .map(|id| NoteAnchor::Tool(id.into()))
            .into_iter()
            .collect();
        assert_eq!(anchors, expected);
    }
}
