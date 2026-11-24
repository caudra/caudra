use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::{ModelPolicy, SnapshotsConfig};
use caudra_providers::Timeouts;
use caudra_providers::model::Model;
use caudra_storage::id::ControllerId;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::{PermissionMode, StoredMode};
use caudra_workspace::WorkspaceSession;

#[cfg(test)]
use super::ForwardHold;
#[cfg(debug_assertions)]
use super::PickHold;
use super::{Adoption, AdoptionPolicy, Broadcast, RemoteEnvironment, RunStarts, SubmissionRefusal};
use crate::agent::change_recording::RecorderSlot;
use crate::autopilot::AutopilotHandle;
use crate::decisions::Decisions;
use crate::peers::PeerHost;
use crate::permissions::{PermissionManager, PluginRuleStore};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::PromptProfileCatalog;
use crate::session::changes::{ChangeStores, ReconcileReport};
use crate::session::control::{Controller, VacateHook};
use crate::session::hooks::SessionHooks;
use crate::session::peer_steward::PeerHold;
use crate::session::restore_guard::RestoreGuard;
use crate::session::scheduler::DeliveryReport;
use crate::session::turn::ModelSlot;
use crate::session::{ClientAutomations, PlanEntry, SessionResourceSlot};
use crate::task_guidance::GuidanceEnd;
use crate::tools::PathLocks;
use crate::{AgentConfig, GoalHandle, ImageSource, McpHandle, PermissionsConfig, ToolOutputLines};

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
    /// What hears the run's turn and tool calls.
    pub session_hooks: Option<Arc<dyn SessionHooks>>,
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
    /// What the run messages other sessions through, while it does.
    pub peer_host: Option<Arc<PeerHost>>,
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
    /// The id the front end numbers the session's next run with, which the session's own first
    /// run takes too, so a tab that takes a session up in place hears the runs it starts.
    pub first_run_id: u64,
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
    /// Where a runtime that writes the tab's record reports what reconciling it at start
    /// left, since such a tab reconciles nothing itself.
    pub reconcile_reports: Broadcast<ReconcileReport>,
    /// Where the session reports a delivery save that failed or recovered and work that failed
    /// to stop, which a tab tells its user.
    pub delivery_reports: Broadcast<DeliveryReport>,
    /// Where the session reports the selection it put in force between runs.
    pub adoptions: Broadcast<Adoption>,
    /// The client that observes what the session's automations see itself, and says when a
    /// `next` delivery may take a turn.
    pub client_automations: Option<Arc<ClientAutomations>>,
    /// Why the front end refuses what a person submits now, such as a network change its
    /// sandbox is making, or a goal while a choice waits on a person.
    pub submission_refusal: Option<SubmissionRefusal>,
    /// Where the session tells the front end that another controller queued a person's
    /// prompt, and which one, so the front end names it and lifts the hold a cancel left on
    /// the next turn, as a prompt typed in the front end does.
    pub person_prompts: Broadcast<Option<Controller>>,
    /// Starts the session without background tasks, as a front end that exits once its work
    /// is done asks.
    pub without_background: bool,
    /// Whether a move into plan mode stops the session's background tasks and workflow runs.
    pub plan_entry: PlanEntry,
    /// When a mode selection takes over: a tab leaves the runs nobody prompted in the mode in
    /// force and calls off none of them.
    pub mode_adoption: AdoptionPolicy,
    /// The front end selects the mode itself as it starts, so a reopened session restores only
    /// the mode in force from its record, not the selection.
    pub selects_own_mode: bool,
    /// The front end that opens the session as its controller: its goal runs wait until it
    /// first says whether runs nobody prompted may go, as by then it bound the session and put
    /// its mode in force, and it decides what the session implements from the start.
    pub controller: Option<ControllerId>,
    /// What only the front end knows of whether the session's peer may take messages and work.
    pub peer_hold: Option<PeerHold>,
    /// What becomes of a user's guidance a task never read: a front end that lists what it
    /// withdraws takes it back, and anything else hands it back to the agent.
    pub guidance_end: GuidanceEnd,
    /// The hold a test arms to act between the session picking its next run and arming it, or
    /// before the session claims from its queue.
    #[cfg(debug_assertions)]
    pub pick_hold: Option<Arc<PickHold>>,
    /// The hold a test arms before the session starts, to stage a run while
    /// its event forwarder is behind.
    #[cfg(test)]
    pub(super) forward_hold: Option<Arc<ForwardHold>>,
}
