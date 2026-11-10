use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_config::decisions::DecisionsConfig;
use caudra_config::{ModelPolicy, SnapshotsConfig};
use caudra_providers::Timeouts;
use caudra_providers::model::Model;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::{PermissionMode, StoredMode};
use caudra_workspace::WorkspaceSession;
use flume::Sender;

#[cfg(debug_assertions)]
use super::PickHold;
use super::{ClientImplement, RemoteEnvironment, RunStarts, SubmissionRefusal};
use crate::agent::change_recording::RecorderSlot;
use crate::autopilot::AutopilotHandle;
use crate::decisions::Decisions;
use crate::permissions::{PermissionManager, PluginRuleStore};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::PromptProfileCatalog;
use crate::session::changes::{ChangeStores, ReconcileReport, RestoreReport};
use crate::session::control::{Controller, VacateHook};
use crate::session::peer_steward::PeerHold;
use crate::session::restore_guard::RestoreGuard;
use crate::session::scheduler::DeliveryReport;
use crate::session::turn::ModelSlot;
use crate::session::{ClientAutomations, PlanEntry, SessionResourceSlot};
use crate::tools::PathLocks;
use crate::tools::native::plan::PlanTarget;
use crate::{
    AgentConfig, AgentMode, GoalHandle, ImageSource, McpHandle, PermissionsConfig, ToolOutputLines,
};

pub struct HeadlessParams {
    pub model: Model,
    pub config: AgentConfig,
    pub permissions_config: PermissionsConfig,
    pub decisions_config: DecisionsConfig,
    pub seed_permission_mode: Option<PermissionMode>,
    pub snapshots: SnapshotsConfig,
    pub change_stores: ChangeStores,
    pub timeouts: Timeouts,
    pub prompt: String,
    pub thinking: crate::ThinkingConfig,
    pub images: Vec<ImageSource>,
    pub prompt_slots: ResolvedSlots,
    pub system_prompt_profile: Option<Arc<crate::prompt::profile::SystemPromptProfile>>,
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub excluded_tools: Vec<&'static str>,
    pub mcp_handle: Option<McpHandle>,
    pub initial_wd: PathBuf,
    pub fast: bool,
    pub model_policy: Arc<ModelPolicy>,
    pub plugin_rules: Arc<PluginRuleStore>,
    pub goal: GoalHandle,
    pub remote_environment: Option<RemoteEnvironment>,
    pub workspace_session: Option<WorkspaceSession>,
    pub remote_project_context: Option<Arc<crate::remote_project_context::RemoteProjectContext>>,
    /// The directory Caudra itself runs in. Set only in a sandbox session,
    /// where `{cwd}` names a path inside the VM and this one does not.
    pub host_cwd: Option<PathBuf>,
    pub local_documents: Option<Arc<LocalDocumentStore>>,
    /// The run's autopilot, which answers the prompts no one is present for.
    pub autopilot: Option<AutopilotHandle>,
}

/// What a front end showing the session in a tab of its own asks of the runtime beyond what a
/// headless or ACP session gets. The default is the headless behaviour.
#[derive(Clone, Default)]
pub struct TabRuntime {
    /// The engine every permission check screens with, which the front end shares among its
    /// sessions, in place of one the session builds from its decisions config.
    pub decisions: Option<Decisions>,
    /// The permissions the front end asks the user through, in place of ones the session
    /// builds from its permissions config. They come set up: the front end seeds their mode,
    /// decisions, autopilot, rules and remote policy, and publishes them with the record, so
    /// the session only checks with them and runs under their autopilot.
    pub permissions: Option<Arc<PermissionManager>>,
    /// The model the front end shows and switches, in place of the one the params name. The
    /// session runs on what the slot holds and switches models through it.
    pub model: Option<Arc<ArcSwap<ModelSlot>>>,
    /// The locks the front end's tools write files under, in place of fresh ones, so work it
    /// runs beside the session waits on the same files across the runtimes it outlives.
    pub path_locks: Option<Arc<PathLocks>>,
    /// How many lines of each tool's output the front end shows.
    pub tool_output_lines: ToolOutputLines,
    /// The slot the front end swaps the session's change recorder in whenever the session or
    /// its workspace changes. Each run records with what it holds as the run starts, in place
    /// of the recorder the session opened with.
    pub changes: Option<RecorderSlot>,
    /// Where the front end's readers find the session's history, answers and runtimes, which
    /// the session fills as it starts, in place of a slot of its own.
    pub resources: Option<SessionResourceSlot>,
    /// Where the session announces its run starts, which the front end subscribed to before the
    /// session opened, so it hears of a run the session starts as it opens.
    pub run_starts: RunStarts,
    /// The front end owns the MCP servers the session runs with, also those a local cd moves
    /// it to, so the session never shuts one down.
    pub shares_mcp: bool,
    /// Sends `QueueDrained` once the queue is empty after a run.
    pub announce_drain: bool,
    /// Tells the `code` tool's `render` the session has a host that shows HTML.
    pub render_html: bool,
    /// A history that fails to restore opens the session anyway: its start reports the
    /// failure as an `Error` event, and it never runs a turn over what it could not read.
    pub open_on_restore_error: bool,
    /// Builds the host tasks the session continues outside a turn start from.
    pub task_host: bool,
    /// Every run waits for its saved history before it commits peer messages, also when the
    /// front end registers the session's peer itself.
    pub peer_checkpoint: bool,
    /// The front end leaves the resume of a turn a restart cut off to the session: under `auto`
    /// it resumes the turn even without background tasks, and a main chat that waited on work
    /// none of which restarts.
    pub handed_resume: bool,
    /// Holds the session's workspace siblings still for a rewind, revert or unrevert, which
    /// refuses as busy while one of them works. A host running several sessions over one
    /// workspace supplies it.
    pub restore_guard: Option<Arc<dyn RestoreGuard>>,
    /// Decides how the session leaves a worktree being removed, in place of the runtime's rule
    /// that a session told to go closes: a tab moves in place, and only the front end knows
    /// whether another tab stays open.
    pub vacate_hook: Option<Arc<dyn VacateHook>>,
    /// Keeps the session's record only while it holds more than a session opening in this mode
    /// does, as a tab keeps it: a new session writes nothing until it has content, and a record
    /// the session wrote is deleted once it holds none while nothing runs or waits, unless its
    /// permissions were published against the row or its automations asked for it. `None`
    /// keeps every record, as headless and ACP sessions do.
    pub drops_empty: Option<StoredMode>,
    /// Where each rewind, revert or unrevert the runtime stored reports what it left, before
    /// it answers: a tab follows the conversation there and shows the notice.
    pub restore_reports: Option<Sender<RestoreReport>>,
    /// Where a runtime that writes the tab's record reports what reconciling it at start
    /// left, since such a tab reconciles nothing itself.
    pub reconcile_reports: Option<Sender<ReconcileReport>>,
    /// Where the session reports a delivery save that failed or recovered and work that failed
    /// to stop, which a tab tells its user.
    pub delivery_reports: Option<Sender<DeliveryReport>>,
    /// The plan the session plans in as the client holds it, which a run nobody prompted names
    /// instead of the plan the record binds: the client names the plan in every input it
    /// sends, and sends none for such a run.
    pub client_plan: Option<Arc<ArcSwapOption<PlanTarget>>>,
    /// The mode the client's goal runs in as it holds it: a goal's kickoff and its check-ins
    /// draft in it, with [`Self::client_plan`], once the client published one. Strangler step:
    /// RT5-10 deletes it with [`Self::client_plan`].
    pub client_mode: Option<Arc<ArcSwapOption<AgentMode>>>,
    /// What the client made of the plan its last run chose to implement, which the runtime
    /// waits for before it implements: the client checks and captures the plan, and leaves plan
    /// mode as the run starts. Strangler step: RT5-10 deletes it with [`Self::client_plan`].
    pub client_implement: Option<Arc<ArcSwapOption<ClientImplement>>>,
    /// The client that observes what the session's automations see itself, and says when a
    /// `next` delivery may take a turn.
    pub client_automations: Option<Arc<ClientAutomations>>,
    /// Why the front end refuses what a person submits now, such as a network change its
    /// sandbox is making, or a goal while a choice waits on a person.
    pub submission_refusal: Option<SubmissionRefusal>,
    /// Where the session tells the front end that another controller queued a person's
    /// prompt, and which one, so the front end names it and lifts the hold a cancel left on
    /// the next turn, as a prompt typed in the front end does.
    pub person_prompts: Option<Sender<Option<Controller>>>,
    /// Starts the session without background tasks, as a front end that exits once its work
    /// is done asks.
    pub without_background: bool,
    /// Whether a move into plan mode stops the session's background tasks and workflow runs.
    pub plan_entry: PlanEntry,
    /// What only the front end knows of whether the session's peer may take messages and work.
    pub peer_hold: Option<PeerHold>,
    /// The hold a test arms to act between the session picking its next run and arming it.
    #[cfg(debug_assertions)]
    pub pick_hold: Option<Arc<PickHold>>,
}
