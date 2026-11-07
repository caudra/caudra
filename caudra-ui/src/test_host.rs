//! The host a test's tabs open their sessions on, as a running TUI opens them on its embedded
//! host, and what a tab hands it.

use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_acp::{
    AcpAccounts, AcpHost, AcpParams, AcpRuntime, Open, SharedMcp, TabAutomations, TabMcp, TabParams,
};
use caudra_agent::automation::catalog::Frontend;
use caudra_agent::headless::{Duty, PickHold, TabRuntime};
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::PlanEntry;
use caudra_agent::session::scheduler::AutomaticInput;
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::tools::{PathLocks, ToolRegistry};
use caudra_agent::{AgentConfig, McpConfigErrors};
use caudra_providers::provider::Provider;
use caudra_providers::{Model, ThinkingConfig, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::sessions::SessionLease;

use crate::agent::AgentHandles;
use crate::app::App;
use crate::components::test_model;
use crate::{AppSession, TabOpener};

const TABS_ONLY: &str = "a test host opens only the sessions its tabs hand it";

/// Signs in to every model, `0` the one sessions open on by default.
pub(crate) struct ModelAccounts(pub(crate) Model);

impl AcpAccounts for ModelAccounts {
    fn check(&self, _: &Model) -> Result<(), String> {
        Ok(())
    }

    fn default_model(&self) -> Result<Model, String> {
        Ok(self.0.clone())
    }

    fn model_specs(&self) -> Vec<String> {
        vec![self.0.spec()]
    }
}

/// Opens tabs' sessions on a host of their own over `storage`, which runs while the opener does.
pub(crate) fn opener(storage: StateDir, model: Model) -> TabOpener {
    let host = Arc::new(AcpHost::without_discovery(
        AcpParams {
            model: model.clone(),
            timeouts: Timeouts::default(),
            thinking: ThinkingConfig::default(),
            system_prompt_profile_override: None,
            permission_mode: None,
            model_policy: Arc::default(),
            runtime_resolver: Arc::new(|_, _| Err(TABS_ONLY.to_owned())),
            accounts: Arc::new(ModelAccounts(model)),
            stored_tools: Arc::default(),
        },
        storage,
    ));
    Arc::new(move |open, tab| {
        let opening = host.open_native(open, tab);
        Box::pin(async move { opening.await.map_err(|error| error.to_string()) })
    })
}

/// What the tab showing a test's app hands the host each time it opens a session there, as the
/// event loop's `tab_params` does. The host runs while the tab does.
pub(crate) struct Tab {
    pub(crate) opener: TabOpener,
    pub(crate) model_slot: Arc<ArcSwap<ModelSlot>>,
    pub(crate) permissions: Arc<PermissionManager>,
    pub(crate) prompt_profiles: Arc<PromptProfileCatalog>,
    pub(crate) registry: Arc<ToolRegistry>,
    pub(crate) without_background: bool,
    pub(crate) automations: TabAutomations,
    /// Who writes the tab's sessions, the tab as a running TUI does unless a test says so.
    pub(crate) persistence: Duty,
    /// The runs nobody prompted that the tab's sessions start themselves, the peer wakes as a
    /// running TUI starts them unless a test says so.
    pub(crate) runtime_starts: &'static [AutomaticInput],
    /// The hold a test arms to act between the tab's session picking its next run and arming it.
    pub(crate) pick_hold: Option<Arc<PickHold>>,
}

impl Tab {
    /// A tab over `storage` whose sessions run on `provider` under `app`'s permissions.
    pub(crate) fn new(storage: &StateDir, app: &App, provider: Arc<dyn Provider>) -> Self {
        Self {
            opener: opener(storage.clone(), test_model()),
            model_slot: Arc::new(ArcSwap::from_pointee(ModelSlot {
                model: test_model(),
                provider,
                home: None,
            })),
            permissions: Arc::clone(&app.permissions),
            prompt_profiles: Arc::default(),
            registry: Arc::clone(ToolRegistry::global_arc()),
            without_background: true,
            automations: TabAutomations {
                frontend: Frontend::Tui,
                armings: Vec::new(),
                user_config_dir: None,
            },
            persistence: Duty::Client,
            runtime_starts: &[AutomaticInput::Peer],
            pick_hold: None,
        }
    }

    pub(crate) fn params(
        &self,
        app: &App,
        config: AgentConfig,
        path_locks: Arc<PathLocks>,
    ) -> TabParams {
        let prompt_profiles =
            Arc::clone(&self.prompt_profiles).keeping(app.state.system_prompt_profile.as_ref());
        let registry = Arc::clone(&self.registry);
        TabParams {
            runtime: TabRuntime {
                permissions: Some(Arc::clone(&self.permissions)),
                model: Some(Arc::clone(&self.model_slot)),
                path_locks: Some(path_locks),
                changes: Some(Arc::clone(&app.change_recorder)),
                announce_drain: true,
                render_html: true,
                open_on_restore_error: true,
                task_host: true,
                peer_checkpoint: true,
                queue_tags: Duty::Client,
                persistence: self.persistence,
                scheduler: Duty::Client,
                runtime_starts: self.runtime_starts,
                peer_hold: Some(app.peer_hold.clone()),
                without_background: self.without_background,
                plan_entry: PlanEntry::Keep,
                pick_hold: self.pick_hold.clone(),
                ..TabRuntime::default()
            },
            mcp: Some(TabMcp {
                opened: no_servers(),
                start: Arc::new(|_| Box::pin(async { no_servers() })),
            }),
            automation_launch: self.automations.clone(),
            resolver: Some(Arc::new(move |_, _| {
                Ok(AcpRuntime {
                    config: config.clone(),
                    prompt_profiles: Arc::clone(&prompt_profiles),
                    registry: Arc::clone(&registry),
                    ..AcpRuntime::default()
                })
            })),
            ..TabParams::default()
        }
    }

    /// Opens `session` under `lease` in the tab showing `app`, with `config`.
    pub(crate) fn attach(
        &self,
        session: AppSession,
        lease: Arc<SessionLease>,
        app: &App,
        config: AgentConfig,
    ) -> AgentHandles {
        AgentHandles::attach(
            &self.opener,
            attaching(session, lease, app),
            self.params(app, config, Arc::default()),
            McpConfigErrors::new(PathBuf::new()),
        )
        .unwrap()
    }

    /// Opens `app`'s own session, with `config`.
    pub(crate) fn open_app(&self, app: &App, config: AgentConfig) -> AgentHandles {
        self.attach(app_session(app), lease(app), app, config)
    }
}

/// The MCP servers of a root without any, which a test's tab shares as a running TUI shares
/// its roots'.
fn no_servers() -> SharedMcp {
    SharedMcp {
        handle: None,
        hold: Arc::new(()),
    }
}

/// Attaches `session` under `lease` in the tab showing `app`.
pub(crate) fn attaching(session: AppSession, lease: Arc<SessionLease>, app: &App) -> Open {
    let cwd = PathBuf::from(&session.cwd);
    Open::Attach {
        session: Box::new(session),
        lease,
        cwd,
        plan: app.state.plan.target(),
    }
}

/// `app`'s session as the tab opens it, on the profile the tab resolved.
pub(crate) fn app_session(app: &App) -> AppSession {
    let mut session = AppSession::clone(&app.state.session);
    session.meta.system_prompt_profile = Some(app.state.system_prompt_profile_name.clone());
    session
}

pub(crate) fn lease(app: &App) -> Arc<SessionLease> {
    Arc::new(SessionLease::acquire(&app.storage, app.state.session.id).unwrap())
}
