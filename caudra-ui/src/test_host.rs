//! The host a test's tabs open their sessions on, as a running TUI opens them on its embedded
//! host, and what a tab hands it.

use std::collections::VecDeque;
#[cfg(unix)]
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use arc_swap::ArcSwap;
#[cfg(unix)]
use caudra_acp::AttachedSession;
#[cfg(unix)]
use caudra_acp::native::{LinkControllers, NativeLink, OperationIds, attach};
use caudra_acp::{
    AcpAccounts, AcpHost, AcpParams, AcpRuntime, AcpRuntimeGuard, Open, SharedMcp, TabAutomations,
    TabChannel, TabMcp, TabParams,
};
#[cfg(unix)]
use caudra_acp::{ConnectionPolicy, PolicySource, RemotePolicy};
#[cfg(unix)]
use caudra_agent::AgentMode;
use caudra_agent::agent::aside::{AsideThread, SessionAsides};
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::automation::catalog::Frontend;
use caudra_agent::context::RequestPrefix;
use caudra_agent::headless::{AdoptionPolicy, PickHold, TabRuntime};
use caudra_agent::memory::compactor::Ledger;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::PlanEntry;
use caudra_agent::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, ControlCapabilities, ControlError,
    ControlReply, RunControl, SessionCommand, SessionControl, SessionController, SessionRequest,
    TaskControl, TaskFuture, TaskOperation, TaskTarget, UnsupportedControl, WorkflowControl,
    WorkflowFuture,
};
use caudra_agent::session::turn::ModelSlot;
use caudra_agent::tools::{PathLocks, ToolRegistry};
use caudra_agent::{AgentConfig, AgentEvent, Envelope, McpConfigErrors};
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_providers::provider::Provider;
use caudra_providers::{CacheKey, Model, ThinkingConfig, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::id::SessionRef;
#[cfg(unix)]
use caudra_storage::sessions::PermissionMode;
use caudra_storage::sessions::SessionLease;
#[cfg(unix)]
use caudra_storage::sessions::StoredMode;
use caudra_workflow::WorkflowRequest;
use flume::{Receiver, RecvTimeoutError, Sender};
#[cfg(unix)]
use smol::net::unix::UnixStream;

use crate::agent::AgentHandles;
use crate::app::App;
use crate::components::test_model;
use crate::event_loop::LoopAsks;
use crate::{AppSession, TabOpener};

const TABS_ONLY: &str = "a test host opens only the sessions its tabs hand it";
const NO_ASIDES: &str = "the app must ask a test's runtime its side questions";
const HOST_STOPPED: &str = "the test's host stopped";
#[cfg(unix)]
const REMOTE_CONTROLLER: &str = "a tab of another process";
#[cfg(unix)]
const UNNAMED_SESSION: &str = "the host opened a session it named nothing";
/// Picks how a test's tabs reach the sessions they show: [`NATIVE_HOST`] has the host own each
/// and the tab join it across a native channel, anything else hands the tab its slot in place.
#[cfg(unix)]
const HOST_ENV: &str = "CAUDRA_UI_TEST_HOST";
#[cfg(unix)]
const NATIVE_HOST: &str = "native";

/// Makes the guard each session a tab opens stops its runtime through.
pub(crate) type StopGuards = Arc<dyn Fn() -> Box<dyn AcpRuntimeGuard> + Send + Sync>;

/// A runtime whose stop waits until the test lifts the barrier, telling the test it got there.
struct StopBarrier {
    reached: Sender<()>,
    lifted: Receiver<()>,
}

impl AcpRuntimeGuard for StopBarrier {
    fn shutdown(&mut self) -> Result<(), String> {
        let _ = self.reached.send(());
        let _ = self.lifted.recv();
        Ok(())
    }
}

/// Guards whose stops each wait at one barrier until the returned sender drops, and where each
/// stop says it reached the barrier.
pub(crate) fn stop_barrier() -> (StopGuards, Receiver<()>, Sender<()>) {
    let (reached_tx, reached) = flume::unbounded();
    let (lift, lifted) = flume::bounded(0);
    let guards: StopGuards = Arc::new(move || {
        Box::new(StopBarrier {
            reached: reached_tx.clone(),
            lifted: lifted.clone(),
        })
    });
    (guards, reached, lift)
}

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

/// Opens tabs' sessions in slots of a host of their own over `storage`, as the TUI's embedded
/// host runs them, which runs while the opener does. The host's stop closes every slot, so
/// whoever holds the opener holds it until the tabs it opened are gone, as the TUI's host
/// outlives its tabs.
pub(crate) fn opener(storage: StateDir, model: Model) -> TabOpener {
    let host = serving_host(storage, model);
    slots(move || Ok(Arc::clone(&host)))
}

/// Opens each tab's session in a slot of the host `host` names while it runs: in place, or
/// owned by the host and joined across a native channel when [`HOST_ENV`] says [`NATIVE_HOST`].
fn slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
) -> TabOpener {
    #[cfg(unix)]
    if std::env::var(HOST_ENV).as_deref() == Ok(NATIVE_HOST) {
        return native_slots(host, None);
    }
    in_place_slots(host)
}

/// [`opener`], its tabs joining sessions the host owns across a native channel when `native`,
/// else handed their slots in place, whatever [`HOST_ENV`] says.
#[cfg(unix)]
pub(crate) fn opener_hosted(storage: StateDir, model: Model, native: bool) -> TabOpener {
    let host = serving_host(storage, model);
    let host = move || Ok(Arc::clone(&host));
    match native {
        true => native_slots(host, None),
        false => in_place_slots(host),
    }
}

/// [`opener_on`], its tabs joining sessions `host` owns across native channels held to
/// `policy`, whatever [`HOST_ENV`] says.
#[cfg(unix)]
pub(crate) fn joined_opener_on(host: &Arc<AcpHost>, policy: Option<PolicySource>) -> TabOpener {
    let host = Arc::downgrade(host);
    native_slots(move || host.upgrade().ok_or(HOST_STOPPED), policy)
}

/// A link's policy whose sessions run at most in `cap`.
#[cfg(unix)]
pub(crate) fn capped(cap: PermissionMode) -> PolicySource {
    Arc::new(move || RemotePolicy {
        connection: ConnectionPolicy {
            allow_new_sessions: false,
            roots: Vec::new(),
            max_permission_mode: cap.clone(),
        },
        paused: false,
        enabled: true,
    })
}

/// Hands each tab the slot of the host `host` names its session runs in, in place.
fn in_place_slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
) -> TabOpener {
    Arc::new(move |open, tab| {
        let opening = host().map(|host| host.open_native(open, tab));
        Box::pin(async move {
            opening
                .map_err(str::to_owned)?
                .await
                .map_err(|error| error.to_string())
        })
    })
}

/// Runs each tab's session in a slot of the host `host` names, which the host owns as a server
/// owns a session moved to it: no tab of the host's runs it, and the host serves it to its
/// clients. The tab joins it over a native channel, as a tab of another process does, and
/// keeps a copy built from what the channel carries, held to `policy`. Releasing the tab closes
/// the slot, as the test's host outlives none of its tabs.
#[cfg(unix)]
fn native_slots(
    host: impl Fn() -> Result<Arc<AcpHost>, &'static str> + Send + Sync + 'static,
    policy: Option<PolicySource>,
) -> TabOpener {
    let ids = Arc::new(OperationIds::default());
    Arc::new(move |open, tab| {
        let mode = opening_mode(&open);
        let private = matches!(&open, Open::Attach { lease, .. } if lease.is_private());
        let (hosted, tab) = hosted(tab);
        let host = host();
        let (ids, policy) = (Arc::clone(&ids), policy.clone());
        Box::pin(async move {
            let host = host.map_err(str::to_owned)?;
            let mut slot = host
                .open_native(open, hosted)
                .await
                .map_err(|error| error.to_string())?;
            let owned = slot.session.take();
            let session = slot.events.snapshot.session_id.ok_or(UNNAMED_SESSION)?;
            let served = host
                .publisher()
                .publish(session, mode)
                .await
                .map_err(|error| error.to_string())?;
            let joined = host
                .open_native(Open::Running { session }, TabParams::default())
                .await
                .map_err(|error| error.to_string())?;
            let link = NativeLink::admit(joined, policy)?;
            let (tab_end, host_end) = UnixStream::pair().map_err(|error| error.to_string())?;
            smol::spawn(async move {
                link.serve(
                    &LinkControllers::default(),
                    REMOTE_CONTROLLER.into(),
                    host_end.clone(),
                    host_end,
                )
                .await;
                drop((served, slot));
            })
            .detach();
            let mut attachment = attach(tab_end.clone(), tab_end, &tab, ids).await?;
            if private {
                hide(attachment.control.as_ref()).await?;
            }
            attachment.session = match (attachment.session.take(), owned) {
                (Some(channel), Some(owned)) => Some(AttachedSession::across(channel, owned)),
                (channel, owned) => channel.or(owned),
            };
            Ok(attachment)
        })
    })
}

/// Has the host hide a session a private tab opened from its other clients, as the tab keeps
/// a session it runs itself from its hubs.
#[cfg(unix)]
async fn hide(control: &dyn SessionControl) -> Result<(), String> {
    let (reply, answer) = ControlReply::channel();
    control
        .request(
            SessionCommand::SetPrivate {
                private: true,
                reply,
            }
            .into(),
        )
        .map_err(|error| error.to_string())?;
    answer
        .recv_async()
        .await
        .unwrap_or(Err(ControlError::Closed))
        .map_err(|error| error.to_string())
}

/// The mode the session `open` names opens in, which the host runs its clients' prompts in
/// until one of them switches it.
#[cfg(unix)]
fn opening_mode(open: &Open) -> AgentMode {
    match open {
        Open::Attach {
            session,
            plan: Some(plan),
            ..
        } if session.meta.mode == Some(StoredMode::Plan) => AgentMode::planning(plan.clone()),
        _ => AgentMode::Build,
    }
}

/// Splits what a tab hands the host into what the host runs its session with, and what the
/// tab keeps to read the session's copy through. The host gets its own permissions, model slot
/// and file locks, and hears nothing the tab hears but across the channel: its reports, holds
/// and refusals reach the session as the channel carries them. No loop of the host's runs the
/// session, so the host asks none for restore holds or removals.
#[cfg(unix)]
fn hosted(tab: TabParams) -> (TabParams, TabParams) {
    let TabParams {
        runtime,
        prompt_slots,
        host_lua,
        mcp,
        change_stores,
        automations,
        automation_launch,
        autopilot,
        peer_host,
        workspace,
        resolver,
    } = tab;
    let hosted = TabRuntime {
        permissions: runtime
            .permissions
            .as_ref()
            .map(|permissions| Arc::new(permissions.fork())),
        model: runtime
            .model
            .as_ref()
            .map(|slot| Arc::new(ArcSwap::new(slot.load_full()))),
        path_locks: None,
        resources: None,
        run_starts: Default::default(),
        reconcile_reports: Default::default(),
        delivery_reports: Default::default(),
        person_prompts: Default::default(),
        client_automations: None,
        submission_refusal: None,
        controller: None,
        peer_hold: None,
        restore_guard: None,
        vacate_hook: None,
        ..runtime.clone()
    };
    (
        TabParams {
            runtime: hosted,
            prompt_slots,
            host_lua,
            mcp,
            change_stores,
            automations,
            automation_launch,
            autopilot,
            peer_host,
            workspace,
            resolver,
        },
        TabParams {
            runtime,
            ..TabParams::default()
        },
    )
}

/// A host over `storage` that serves each tab's session to its clients while the tab publishes
/// it.
pub(crate) fn serving_host(storage: StateDir, model: Model) -> Arc<AcpHost> {
    Arc::new(AcpHost::for_tabs(params(model), storage, None, None))
}

/// Opens what `host` runs as a tab of another process does: joined on the host, served over a
/// native channel, and kept as a copy on the tab's end, with no handle shared between the two.
#[cfg(unix)]
pub(crate) fn remote_opener(host: &Arc<AcpHost>) -> TabOpener {
    remote_opener_under(host, None)
}

/// [`remote_opener`], over links held to `policy`.
#[cfg(unix)]
pub(crate) fn remote_opener_under(host: &Arc<AcpHost>, policy: Option<PolicySource>) -> TabOpener {
    remote_opener_over(host, policy, Arc::default())
}

/// The links a [`remote_opener_cut`] opened, which the test drops as a network would.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct RemoteLinks(Mutex<Vec<UnixStream>>);

#[cfg(unix)]
impl RemoteLinks {
    /// Drops every link open now. A link opened after stays up.
    pub(crate) fn cut(&self) {
        for link in locked(&self.0).drain(..) {
            let _ = link.shutdown(Shutdown::Both);
        }
    }
}

/// [`remote_opener`], with the links it opens, for the test to drop.
#[cfg(unix)]
pub(crate) fn remote_opener_cut(host: &Arc<AcpHost>) -> (TabOpener, Arc<RemoteLinks>) {
    let links = Arc::new(RemoteLinks::default());
    (remote_opener_over(host, None, Arc::clone(&links)), links)
}

#[cfg(unix)]
fn remote_opener_over(
    host: &Arc<AcpHost>,
    policy: Option<PolicySource>,
    links: Arc<RemoteLinks>,
) -> TabOpener {
    let host = Arc::clone(host);
    let ids = Arc::new(OperationIds::default());
    Arc::new(move |open, tab| {
        let joining = host.open_native(open, TabParams::default());
        let (ids, policy, links) = (Arc::clone(&ids), policy.clone(), Arc::clone(&links));
        Box::pin(async move {
            let joined = joining.await.map_err(|error| error.to_string())?;
            let link = NativeLink::admit(joined, policy)?;
            let (tab_end, host_end) = UnixStream::pair().map_err(|error| error.to_string())?;
            locked(&links.0).push(tab_end.clone());
            smol::spawn(async move {
                link.serve(
                    &LinkControllers::default(),
                    REMOTE_CONTROLLER.into(),
                    host_end.clone(),
                    host_end,
                )
                .await;
            })
            .detach();
            attach(tab_end.clone(), tab_end, &tab, ids).await
        })
    })
}

/// A host over `storage` serving a TUI's tabs, which opens what its clients create or fork
/// through `tabs`.
pub(crate) fn tab_host(storage: StateDir, model: Model, tabs: TabChannel) -> Arc<AcpHost> {
    Arc::new(AcpHost::for_tabs(params(model), storage, None, Some(tabs)))
}

/// Opens tabs' sessions on `host` while it runs, leaving the test to shut it down.
pub(crate) fn opener_on(host: &Arc<AcpHost>) -> TabOpener {
    let host = Arc::downgrade(host);
    slots(move || host.upgrade().ok_or(HOST_STOPPED))
}

fn params(model: Model) -> AcpParams {
    AcpParams {
        model: model.clone(),
        timeouts: Timeouts::default(),
        thinking: Some(ThinkingConfig::default()),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::default(),
        runtime_resolver: Arc::new(|_, _| Err(TABS_ONLY.to_owned())),
        accounts: Arc::new(ModelAccounts(model)),
        stored_tools: Arc::default(),
    }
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
    /// The hold a test arms to act between the tab's session picking its next run and arming it.
    pub(crate) pick_hold: Option<Arc<PickHold>>,
    /// What the tab's sessions stop their runtime through, none unless a test says so.
    pub(crate) stop_guards: Option<StopGuards>,
    /// The loop the tab's runtimes ask for restore holds and hand removals back to, as the
    /// event loop's tabs ask theirs: one gone unless a test runs the tab in a loop.
    pub(crate) loop_asks: LoopAsks,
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
            pick_hold: None,
            stop_guards: None,
            loop_asks: LoopAsks::unheard(),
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
        let stop_guards = self.stop_guards.clone();
        let (restore_guard, vacate_hook) = self.loop_asks.tab_hooks(app.state.session.id);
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
                handed_resume: true,
                peer_hold: Some(app.peer_hold.clone()),
                restore_guard: Some(restore_guard),
                vacate_hook: Some(vacate_hook),
                drops_empty: Some(app.ui_config.default_mode),
                without_background: self.without_background,
                plan_entry: PlanEntry::Keep,
                mode_adoption: AdoptionPolicy::Deferred,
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
                    guard: stop_guards.as_ref().map(|guard| guard()),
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

/// A tab's session runtime reduced to its side conversations, which a test's app asks on as a
/// tab asks its own. What the runtime publishes waits until the test delivers it, as the event
/// loop delivers it between two frames, and every client attached hears it as it is published.
pub(crate) struct AsideHarness {
    asides: SessionAsides,
    host: Arc<WorkflowHostContext>,
    /// Kept so the runtime's weak sender stays open, as a running session keeps its stream.
    _session: Sender<Envelope>,
    published: Receiver<Envelope>,
    undelivered: Mutex<VecDeque<Envelope>>,
    clients: Mutex<Vec<Sender<Envelope>>>,
}

impl AsideHarness {
    fn relay(&self, envelope: Envelope) {
        for client in locked(&self.clients).iter() {
            let _ = client.send(envelope.clone());
        }
        locked(&self.undelivered).push_back(envelope);
    }

    fn relay_published(&self) {
        while let Ok(envelope) = self.published.try_recv() {
            self.relay(envelope);
        }
    }

    /// Everything published and not yet delivered, oldest first.
    pub(crate) fn take(&self) -> Vec<Envelope> {
        self.relay_published();
        locked(&self.undelivered).drain(..).collect()
    }

    /// Whether something `wanted` was published, waiting for it until `deadline`.
    pub(crate) fn await_event(
        &self,
        deadline: Instant,
        wanted: impl Fn(&AgentEvent) -> bool,
    ) -> bool {
        self.relay_published();
        if locked(&self.undelivered)
            .iter()
            .any(|envelope| wanted(&envelope.event))
        {
            return true;
        }
        while let Ok(envelope) = self.published.recv_deadline(deadline) {
            let found = wanted(&envelope.event);
            self.relay(envelope);
            if found {
                return true;
            }
        }
        false
    }

    /// Whether the last run started unwound, its calls off the permission broker, waiting for
    /// it until `deadline`.
    pub(crate) fn await_unwound(&self, deadline: Instant) -> bool {
        self.asides.unwound().is_some_and(|unwound| {
            matches!(
                unwound.recv_deadline(deadline),
                Err(RecvTimeoutError::Disconnected)
            )
        })
    }

    /// What a client attached now reads off the session's stream.
    pub(crate) fn attach(&self) -> Receiver<Envelope> {
        let (client, received) = flume::unbounded();
        locked(&self.clients).push(client);
        received
    }

    pub(crate) fn thread(
        &self,
        task_id: Option<&str>,
        clarifying: bool,
    ) -> Option<(u64, AsideThread)> {
        self.asides.thread(task_id, clarifying)
    }

    /// Binds the prefix side questions continue, as the session's next request would.
    pub(crate) fn bind(&self, prefix: Option<RequestPrefix>) {
        self.asides.source().bind(prefix);
    }
}

/// The runtime an [`AsideHarness`] stands in for, which answers side questions and leaves every
/// other request to `rest`, which nobody reads.
struct AsideControl {
    harness: Arc<AsideHarness>,
    rest: SessionController,
}

impl RunControl for AsideControl {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.rest.run_command(command)
    }
}

impl TaskControl for AsideControl {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        self.rest.task_control(target, operation)
    }
}

impl WorkflowControl for AsideControl {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        self.rest.workflow_control(request)
    }
}

impl AutomationControl for AsideControl {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        self.rest.automation_control(request)
    }

    fn automation_signal(&self, signal: SessionSignal) {
        self.rest.automation_signal(signal);
    }
}

impl SessionControl for AsideControl {
    fn capabilities(&self) -> ControlCapabilities {
        self.rest.capabilities()
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        let SessionRequest::Command(SessionCommand::Aside(request)) = request else {
            return self.rest.request(request);
        };
        self.harness.asides.apply(request);
        self.harness.relay_published();
        Ok(())
    }
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Gives `app` a session runtime that answers side questions over the conversation, tasks and
/// prompt `app` holds, calling `host`'s tools, as the tab's own runtime answers them. It keeps
/// no thread yet.
pub(crate) fn install_asides(app: &mut App, host: Arc<WorkflowHostContext>) -> Arc<AsideHarness> {
    let (session, published) = flume::unbounded();
    let asides = SessionAsides::for_tests(
        Arc::clone(&host),
        Arc::clone(app.shared_history.get_or_insert_with(Arc::default)),
        session.downgrade(),
        Ledger {
            state: app.storage.clone(),
            cwd: app.state.session.cwd.clone(),
        },
        app.context_store.clone().unwrap_or_default(),
        app.subagent_history.clone().unwrap_or_default(),
    );
    let session_ref = SessionRef::from(app.state.session.id);
    asides
        .source()
        .bind(app.btw_prompt.as_ref().and_then(|prompt| {
            let prompt = prompt.load();
            (!prompt.system.is_empty()).then(|| prompt.prefix(CacheKey::session(&session_ref)))
        }));
    let harness = Arc::new(AsideHarness {
        asides,
        host,
        _session: session,
        published,
        undelivered: Mutex::default(),
        clients: Mutex::default(),
    });
    let (rest, _) = SessionController::channel(ControlCapabilities::matching(|capability| {
        matches!(capability, UnsupportedControl::AsideThreads)
    }));
    app.session_runtime = Some(Arc::new(AsideControl {
        harness: Arc::clone(&harness),
        rest,
    }));
    app.btw.harness = Some(Arc::clone(&harness));
    harness
}

/// [`install_asides`] again with the host `app`'s runtime calls, so it reads what `app` holds now.
pub(crate) fn reinstall_asides(app: &mut App) -> Arc<AsideHarness> {
    let host = Arc::clone(&app.btw.harness.as_ref().expect(NO_ASIDES).host);
    install_asides(app, host)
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::app::tests::{PendingProvider, test_app};

    const NOT_A_COPY: &str = "a native slots tab must read a copy of its session";
    const SLOT_KEPT: &str = "a native slots tab must close its host's slot as it lets go";
    const NOT_SERVED: &str = "a native slots tab's host must own and serve the session it shows";

    /// A native slots tab reads the copy the channel builds, and releasing it closes the slot
    /// the host runs the session in, so the session is free once the tab let go.
    #[test]
    fn a_native_slots_tab_reads_a_copy_and_releases_its_slot() {
        let mut app = test_app();
        let host = serving_host(app.storage.clone(), test_model());
        let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
        tab.opener = native_slots(move || Ok(Arc::clone(&host)), None);
        let handles = tab.open_app(&app, AgentConfig::default());
        handles.attach_app(&mut app);
        let copied = !app.runtime_in_process;
        smol::block_on(handles.release());
        let free = SessionLease::acquire(&app.storage, app.state.session.id);

        assert!(copied, "{NOT_A_COPY}");
        assert!(free.is_ok(), "{SLOT_KEPT}");
    }

    /// The session a native slots tab shows is one its host owns and serves, which any other
    /// client of the host may join beside the tab, as a server serves a session moved to it.
    #[test]
    fn a_native_slots_tab_joins_a_session_its_host_serves() {
        let mut app = test_app();
        let host = serving_host(app.storage.clone(), test_model());
        let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
        let serving = Arc::clone(&host);
        tab.opener = native_slots(move || Ok(Arc::clone(&serving)), None);
        let handles = tab.open_app(&app, AgentConfig::default());
        handles.attach_app(&mut app);
        let session = app.state.session.id;

        let other =
            smol::block_on(host.open_native(Open::Running { session }, TabParams::default()));
        smol::block_on(handles.release());

        assert!(other.is_ok(), "{NOT_SERVED}");
    }
}
