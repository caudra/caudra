#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

mod activity;
mod agent_open;
mod anchor;
mod asks;
mod auth;
mod btw;
mod catalog;
mod cd;
mod changes;
mod child_work;
mod claims;
mod commands;
mod compose;
#[cfg(test)]
mod conformance;
mod controls;
mod dispatch;
#[cfg(all(test, unix))]
mod e2e;
mod editors;
pub mod elicitation;
mod errors;
mod estimate;
mod fork;
mod goal_state;
mod holder;
mod implement;
mod laid_out;
mod lifecycle;
mod listing;
mod mcp_resources;
mod mcp_servers;
pub mod methods;
pub mod native;
mod notices;
mod observe;
mod outbound;
mod owner;
mod ownership;
mod paste;
pub mod permissions;
mod plan_drafts;
mod policy;
mod prompt_queue;
mod rename;
mod restore;
mod rewind;
mod server;
mod session;
mod shell_control;
mod structured;
mod tabs;
mod task_output;
mod task_queue;
mod tasks;
#[cfg(all(test, unix))]
mod test_link;
#[cfg(test)]
mod test_support;
mod transcript;
pub mod translate;
mod transport;
mod turn;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(test)]
use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::command::CustomCommand;
use caudra_agent::library::Library;
use caudra_agent::peers::PeerHost;
use caudra_agent::permissions::PluginRuleStore;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::changes::ChangeStores;
use caudra_agent::session::hooks::SessionHooks;
use caudra_agent::session::turn::PromptSlotSource;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::{AgentConfig, PermissionsConfig};
use caudra_config::decisions::DecisionsConfig;
use caudra_config::{AutopilotConfig, HooksConfig, ModelPolicy, SnapshotsConfig};
use caudra_providers::model::Model;
#[cfg(debug_assertions)]
use caudra_providers::provider::Provider;
use caudra_providers::{ThinkingConfig, Timeouts};
use caudra_storage::sessions::PermissionMode;
#[cfg(test)]
use flume::Sender;

#[cfg(test)]
use caudra_agent::headless::PickHold;
#[cfg(test)]
use lifecycle::{StartHook, ThreadHook};
#[cfg(test)]
use server::JoinHook;

pub use activity::{ActivityChange, ActivitySink, SessionActivity};
pub use auth::{AcpProviderAccounts, check_credentials};
pub use btw::IncognitoSteps;
pub use catalog::ListedModels;
pub use changes::reported_edit_counts;
pub use claims::{Activity, IdleClose, WorktreeClaim};
pub use errors::{OBSERVING, error_text, still_stopping_notice};
pub use holder::{HolderStatus, session_holder};
pub use lifecycle::{FinishDelete, PrepareDelete, STOP_WITHIN};
pub use native::HostLua;
pub use outbound::ConnectionId;
pub use owner::{AttachedSession, NativeAttachment, NativeReads, SessionView, StopFence};
pub use ownership::{NewSession, NewSessionError, OwnerModel};
pub use policy::{ConnectionPolicy, PolicySource, RemotePolicy};
pub use server::{AcpHost, ForkRunner, Open, SharedMcp, SharedMcpStart, TabMcp, TabParams, host};
pub use tabs::{Publication, PublishError, Publisher, TabChannel, TabFuture, TabOpen};

pub struct AcpParams {
    /// The model a session opens on until a sign-in resolves it again.
    pub model: Model,
    pub timeouts: Timeouts,
    /// The level a session that stored none opens on, before the one last chosen for its model.
    pub thinking: Option<ThinkingConfig>,
    pub system_prompt_profile_override: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub model_policy: Arc<ModelPolicy>,
    pub runtime_resolver: AcpRuntimeResolver,
    pub provider_accounts: Arc<dyn AcpProviderAccounts>,
    /// The tools a session registers, by name and kind, which show a stored
    /// session read without starting it as a running session shows it.
    pub stored_tools: Arc<ToolRegistry>,
    #[cfg(test)]
    pub(crate) start_steps: Option<StartHook>,
    #[cfg(test)]
    pub(crate) start_threads: Option<ThreadHook>,
    /// The stack each session start runs on, in place of the real one.
    #[cfg(test)]
    pub(crate) start_stack: Option<usize>,
    /// Hears each session that was still stopping once its stop ended.
    #[cfg(test)]
    pub(crate) stopped: Option<Sender<SessionId>>,
    /// Runs off the loop as a native client's admitted join of a session is about to subscribe.
    #[cfg(test)]
    pub(crate) joining: Option<JoinHook>,
    /// Holds each session's loop where a test armed it.
    #[cfg(test)]
    pub(crate) pick_hold: Option<Arc<PickHold>>,
}

pub type AcpRuntimeResolver = Arc<dyn Fn(PathBuf) -> Result<AcpRuntime, String> + Send + Sync>;

pub trait AcpRuntimeGuard: Send {
    fn shutdown(&mut self) -> Result<(), String>;
}

#[derive(Default)]
pub struct AcpRuntime {
    pub config: AgentConfig,
    pub permissions_config: PermissionsConfig,
    pub decisions_config: DecisionsConfig,
    pub seed_permission_mode: Option<PermissionMode>,
    pub snapshots: SnapshotsConfig,
    /// Where a session spawned here records its file changes.
    pub change_stores: ChangeStores,
    /// Collected for each session on its own model and mode. Without one a
    /// session has no plugin prompt slots.
    pub prompt_slots: Option<Arc<dyn PromptSlotSource>>,
    /// Hears each session's turns and tool calls, such as the session's own plugin autocmds.
    pub session_hooks: Option<Arc<dyn SessionHooks>>,
    /// Runs what only the session's own plugins run for a controller across a link. Without
    /// it the host refuses those asks.
    pub host_lua: Option<Arc<dyn HostLua>>,
    /// Built from this session's own config, so one project's `builtin_skills.pstack` never
    /// reaches another session's profiles.
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub plugin_rules: Arc<PluginRuleStore>,
    pub registry: Arc<ToolRegistry>,
    pub guard: Option<Box<dyn AcpRuntimeGuard>>,
    /// The `[hooks]` settings of the session's project.
    pub hooks: HooksConfig,
    /// The limits every autopilot engagement of the session runs under.
    pub autopilot: AutopilotConfig,
    /// The process's agent messaging, which a local session registers with for the
    /// peer tools and peer wakes.
    pub peer_host: Option<Arc<PeerHost>>,
    /// The custom commands the session offers as slash commands, discovered as it opens and
    /// again whenever its `library` changes.
    pub custom_commands: Arc<[CustomCommand]>,
    /// Where the session reads its skills, profiles and commands again when they change:
    /// `None` keeps what it opened with.
    pub library: Option<Library>,
    /// Answers in place of the provider the session's model names.
    #[cfg(debug_assertions)]
    pub provider: Option<Arc<dyn Provider>>,
}

pub fn run(params: AcpParams) -> color_eyre::Result<()> {
    smol::block_on(server::serve(params))
}

/// A panic elsewhere must not wedge the protocol: the guarded data is plain
/// bookkeeping that stays consistent between statements.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
