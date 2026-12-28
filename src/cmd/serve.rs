use std::any::Any;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use caudra_acp::native::{LinkControllers, NativeLink};
use caudra_acp::{
    AcpHost, AcpParams, Activity, ActivityChange, ActivitySink, ConnectionPolicy,
    IdleClose as HostClose, IncognitoSteps, NativeAttachment, Open, PolicySource, RemotePolicy,
    TabParams, error_text,
};
use caudra_agent::incognito::{self, Update};
use caudra_agent::mcp::McpServerSet;
use caudra_agent::worktree::{Backend, CLOSING_WITHIN};
#[cfg(unix)]
use caudra_serve::TerminalHolders;
use caudra_serve::{
    Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, Activity as StatusActivity, Claim,
    Holders, HostClaim, HostSessions, IdleClose, IncognitoTurn, Instance, LOGIN_CODE_LIFETIME,
    LiveNodePolicy, Look, Messaging, NO_HUB_LINE, NO_SERVER_LINE, NativeJoin, NativeServing,
    PLAIN_HTTP, PairChoice, PairingId, PairingState, Projects, READY_LINE, RUNNING_LINE,
    ReadyScreen, Running, SIGNED_IN_LINE, STOPPED_LINE, ServeError, Server, SessionVisibility,
    Starting, StatusFeed, VERSION, colour, erase, find_interface, grant_node, invite_node,
    listed_stall, no_interface_line, no_pair_line, node_lines, pair_lines, pair_screen, pid_line,
    print_line, print_warning, remove_node, revoke_node, sessions_may_run, settled_pairing,
    show_starting,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::OpenSession;
use caudra_storage::{EphemeralRoot, StateDir, hold_instance, paths};
use color_eyre::Result;
use color_eyre::eyre::Context;
use futures_lite::future::Boxed;
use smol::{Timer, future};

use super::acp::{self, HostForks, IncognitoSetup, Served, ServedGuards};
#[cfg(unix)]
use super::held_terminals::{self, Stop};
use super::restart::Relaunch;
#[cfg(unix)]
use super::serve_keys;
use super::{Finish, HeldToExit, browser_open};
use crate::cli::{Cli, NodesAction};
use crate::docs;
use crate::setup;

/// Long enough for a server that is still starting to publish its address,
/// or one that is stopping to let go.
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const STOP_BUDGET: Duration = Duration::from_secs(5);
const VERSION_MISMATCH: u8 = 2;
const OTHER_VERSION: &str = "Pass --replace to serve this one instead.";
/// The last of [`CLOSING_WITHIN`], in which a removal whose closes outlast
/// the rest asks the host what its sessions there are doing, in case they
/// outlast it too. The sessions asked to leave answer whether they agree
/// before it begins, so the rest of the close fits in it.
const ASKING_WITHIN: Duration = Duration::from_secs(2);
const HOST_STOPPED: &str = "Caudra's session host has stopped";
const NO_INCOGNITO: &str = "This process runs no incognito chats";
const INCOGNITO_THREAD: &str = "caudra-incognito";
const QUIT: &str = "q";
const PAIR_QUIT_PROMPT: &str = "Waiting for the other device to sign in. Press Enter to quit: ";
const PAIR_CANCELLED: &str =
    "Signing out every device spent this link. Run caudra serve pair again for a fresh one.";
const RESTARTING_LINE: &str = "Caudra server stopped, restarting";
const NOT_RUNNING: &str = "No Caudra server runs. Start one with caudra serve.";
/// How long `caudra serve restart` waits for the restarted server. A stop
/// that finishes a worktree change may take longer.
const RESTART_BUDGET: Duration = Duration::from_secs(60);

/// The server's one ACP host, which every browser socket connects to until
/// the stop takes it. `stopping` is set before the stop takes it, so a
/// removal that finds no host, or a host that answers as it stops, hears the
/// host is stopping, never that it has nothing open.
pub(super) struct SharedHost {
    #[cfg(unix)]
    holders: Option<super::session_holder::Holders>,
    host: Mutex<Option<AcpHost>>,
    stopping: Arc<AtomicBool>,
    /// What every client is held to, when each one is a hub's.
    policy: Option<PolicySource>,
    /// Whether a TUI's hubs see only the tabs it has open.
    open_only: bool,
    /// Who the hubs' native clients are, across every link each opens.
    controllers: Arc<LinkControllers>,
    incognito: Option<IncognitoSetup>,
}

impl SharedHost {
    pub(super) fn new(host: AcpHost) -> Self {
        Self {
            #[cfg(unix)]
            holders: None,
            host: Mutex::new(Some(host)),
            stopping: Arc::default(),
            policy: None,
            open_only: false,
            controllers: Arc::default(),
            incognito: None,
        }
    }

    pub(super) fn with_incognito(self, incognito: IncognitoSetup) -> Self {
        Self {
            incognito: Some(incognito),
            ..self
        }
    }

    /// The host of `caudra node`, whose every client comes from a hub and is
    /// held to `policy`.
    pub(super) fn for_hubs(host: AcpHost, policy: LiveNodePolicy) -> Self {
        Self {
            policy: Some(Arc::new(move || {
                let current = policy.in_effect();
                RemotePolicy {
                    paused: current.paused,
                    enabled: current.enabled,
                    connection: ConnectionPolicy {
                        allow_new_sessions: current.policy.allow_new_sessions,
                        roots: current.session_roots(),
                        max_permission_mode: current.policy.max_permission_mode.clone(),
                    },
                }
            })),
            ..Self::new(host)
        }
    }

    pub(super) fn open_only(self) -> Self {
        Self {
            open_only: true,
            ..self
        }
    }

    fn host(&self) -> MutexGuard<'_, Option<AcpHost>> {
        self.host.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Opens a tab's session on the host, refused once the stop began.
    pub(super) fn open_native(
        &self,
        open: Open,
        tab: TabParams,
    ) -> Boxed<Result<NativeAttachment, String>> {
        let opening = if self.stopping() {
            None
        } else {
            self.host().as_ref().map(|host| host.open_native(open, tab))
        };
        Box::pin(async move {
            opening
                .ok_or_else(|| HOST_STOPPED.to_owned())?
                .await
                .map_err(|error| error_text(&error))
        })
    }
}

impl HostSessions for SharedHost {
    fn session_visibility(&self) -> SessionVisibility {
        if self.open_only {
            SessionVisibility::Only(
                self.open_sessions()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|session| session.id)
                    .collect(),
            )
        } else {
            SessionVisibility::All
        }
    }

    /// Asks the host without holding it, so a stop never waits on the answer,
    /// and counts an answer that comes once the stop began as none.
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        let asked = self.host().as_ref().map(AcpHost::sessions);
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut open = smol::block_on(asked?);
        #[cfg(unix)]
        if let Some(holders) = &self.holders {
            open.extend(holders.open().ok()?);
        }
        (!self.stopping()).then_some(open)
    }

    fn stopping(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        let Some(asked) = self.host().as_ref().map(|host| host.activity(sessions)) else {
            return Vec::new();
        };
        still_stopping(smol::block_on(asked).unwrap_or_default())
    }

    fn close_unclaimed(&self, session: SessionId, opener: u64) -> bool {
        let asked = self
            .host()
            .as_ref()
            .map(|host| host.close_unclaimed(session, opener.into()));
        asked.is_some_and(smol::block_on)
    }

    /// Claims through the host without holding it, as the asking does.
    fn claim(&self, root: &Path) -> Option<HostClaim> {
        if self.stopping() {
            return None;
        }
        let asked = self.host().as_ref().map(|host| host.claim(root));
        let claim = smol::block_on(asked?)?;
        #[cfg(unix)]
        let removal = self
            .holders
            .as_ref()
            .map(|hosts| hosts.claim(root))
            .transpose()
            .ok()?;
        let stopping = Arc::clone(&self.stopping);
        Some(HostClaim::new(move |sessions, destination| {
            if stopping.load(Ordering::SeqCst) {
                return IdleClose::Stopping;
            }
            #[cfg(unix)]
            let local;
            #[cfg(unix)]
            let sessions = match &removal {
                Some(removal) => match removal.release(sessions) {
                    Ok(ids) => {
                        local = ids;
                        local.as_slice()
                    }
                    Err(reason) => return reason,
                },
                None => sessions,
            };
            let agree_by = Instant::now() + CLOSING_WITHIN.saturating_sub(ASKING_WITHIN);
            closed_within(
                claim.close_idle(sessions, destination, agree_by),
                || claim.activity(sessions),
                sessions,
                CLOSING_WITHIN,
                ASKING_WITHIN,
            )
        }))
    }
}

/// The sessions the host said are closed but not stopped yet.
fn still_stopping(said: Vec<(SessionId, Activity)>) -> Vec<SessionId> {
    said.into_iter()
        .filter_map(|(session, doing)| (doing == Activity::Stopping).then_some(session))
        .collect()
}

/// What the host answers about its closes of `asked` within `within`, an
/// answer that comes at any time before then counting. Should none come,
/// what the host said, asked within the last `asking` of it, each one it
/// still has open is doing. One it said nothing about counts as open.
fn closed_within<Asking>(
    closing: impl Future<Output = HostClose>,
    activity: impl FnOnce() -> Asking,
    asked: &[SessionId],
    within: Duration,
    asking: Duration,
) -> IdleClose
where
    Asking: Future<Output = Option<Vec<(SessionId, Activity)>>>,
{
    let began = Instant::now();
    let deadline = began + within;
    let answered = async { Ok(closing.await) };
    let said = async {
        Timer::at(began + within.saturating_sub(asking)).await;
        let said = answered_by(activity(), deadline).await;
        Timer::at(deadline).await;
        Err(said)
    };
    match smol::block_on(future::or(answered, said)) {
        Ok(HostClose::Closed) => IdleClose::Closed,
        Ok(HostClose::Moved(moved)) => IdleClose::Moved(moved),
        Ok(HostClose::Busy { working, stopping }) => IdleClose::Busy(Holders {
            working,
            stopping,
            open: Vec::new(),
        }),
        Ok(HostClose::Stopping) => IdleClose::Stopping,
        Err(Some(Some(activity))) if activity.is_empty() => IdleClose::Closed,
        Err(Some(Some(activity))) => IdleClose::StillClosing(holders(activity)),
        Err(Some(None)) => IdleClose::Stopping,
        Err(None) => IdleClose::StillClosing(Holders::open(asked.to_vec())),
    }
}

/// What `answering` answers by `deadline`, else `None`.
async fn answered_by<T>(answering: impl Future<Output = T>, deadline: Instant) -> Option<T> {
    let answered = async { Some(answering.await) };
    let ran_out = async {
        Timer::at(deadline).await;
        None
    };
    future::or(answered, ran_out).await
}

fn holders(activity: Vec<(SessionId, Activity)>) -> Holders {
    let mut holders = Holders::default();
    for (session, doing) in activity {
        match doing {
            Activity::Working => holders.working.push(session),
            Activity::Stopping => holders.stopping.push(session),
            Activity::Idle => holders.open.push(session),
        }
    }
    holders
}

pub(super) fn mobile(attachment: NativeAttachment) -> caudra_serve::MobileSession {
    let reads = attachment.reads;
    let question = attachment
        .events
        .snapshot
        .state
        .pending_asks
        .iter()
        .find_map(|ask| match &ask.envelope.event {
            caudra_agent::AgentEvent::Question(q) if reads.answers.is_pending(&q.request_id) => {
                Some((**q).clone())
            }
            _ => None,
        });
    caudra_serve::MobileSession {
        permissions: reads.permissions,
        answers: reads.answers,
        history: reads.shares.history,
        question,
    }
}

impl AcpConnector for SharedHost {
    #[cfg(unix)]
    fn held_mobile(
        &self,
        session: SessionId,
        request: serde_json::Value,
    ) -> Option<serde_json::Value> {
        if self.policy.is_some() || self.stopping() {
            return None;
        }
        self.holders.as_ref()?.mobile(session, request)
    }

    #[cfg(unix)]
    fn held_media(
        &self,
        hash: &caudra_storage::media::MediaHash,
        served: caudra_agent::session::live_media::Served,
        shown_in: Option<SessionId>,
    ) -> Option<Vec<SessionId>> {
        if self.policy.is_some() || self.stopping() {
            return None;
        }
        self.holders.as_ref()?.media(hash, served, shown_in, self)
    }

    fn session_hosts(
        &self,
        request: Option<caudra_serve::HostRequest>,
    ) -> Result<serde_json::Value, String> {
        #[cfg(unix)]
        if let Some(holders) = &self.holders {
            return holders.controls(request);
        }
        if request.is_some() {
            return Err("Session hosts are disabled".into());
        }
        Ok(serde_json::json!({"enabled":false,"hosts":[],"build":""}))
    }

    #[cfg(unix)]
    fn interactive(
        &self,
        input: AcpInput,
        output: AcpOutput,
        max_line: usize,
        controller: Option<String>,
    ) -> Option<u64> {
        if let Some(holders) = &self.holders {
            return super::session_holder::connect(
                holders.clone(),
                self.host().as_ref()?,
                input,
                output,
                max_line,
                controller,
            );
        }
        self.connect(input, output, max_line, controller)
    }

    fn connect(
        &self,
        input: AcpInput,
        output: AcpOutput,
        max_line: usize,
        controller: Option<String>,
    ) -> Option<u64> {
        let host = self.host();
        let connection =
            host.as_ref()?
                .connect_for(input, output, max_line, controller, self.policy.clone());
        Some(connection.into())
    }

    fn mobile_session(&self, session: SessionId) -> Boxed<Option<caudra_serve::MobileSession>> {
        let joining = self
            .host()
            .as_ref()
            .filter(|_| self.policy.is_none() && !self.stopping())
            .map(|host| host.open_native(Open::Running { session }, TabParams::default()));
        Box::pin(async move { Some(mobile(joining?.await.ok()?)) })
    }

    fn mcp_servers(&self) -> Boxed<Vec<McpServerSet>> {
        let asking = self.host().as_ref().map(AcpHost::mcp_servers);
        Box::pin(async move {
            match asking {
                Some(asking) => asking.await,
                None => Vec::new(),
            }
        })
    }

    fn recorded_edit_counts(
        &self,
        storage: &StateDir,
        session: SessionId,
        head: caudra_storage::id::ItemId,
    ) -> Option<(usize, usize, usize)> {
        caudra_acp::reported_edit_counts(storage, session, head)
    }

    fn connect_agent(
        &self,
        input: AcpInput,
        output: AcpOutput,
        max_line: usize,
        controller: String,
    ) -> Option<u64> {
        if self.stopping() {
            return None;
        }
        let host = self.host();
        let connection = host.as_ref()?.connect_agent_host(
            input,
            output,
            max_line,
            controller,
            self.policy.clone(),
        );
        Some(connection.into())
    }

    /// Joins the running `session` for a hub's native client, refused once the stop began,
    /// while the host does not serve the session, or while it runs above the link's cap. A
    /// `read_only` client only observes the session.
    fn join_native(
        &self,
        session: SessionId,
        controller: String,
        read_only: bool,
    ) -> Option<NativeJoin> {
        if self.stopping() {
            return None;
        }
        #[cfg(unix)]
        if let Some(join) = self
            .holders
            .as_ref()
            .and_then(|h| h.native(session, &controller, read_only))
        {
            return Some(join);
        }
        let joining = self
            .host()
            .as_ref()?
            .open_native(Open::Running { session }, TabParams::default());
        let policy = self.policy.clone();
        let controllers = Arc::clone(&self.controllers);
        Some(Box::pin(async move {
            let attachment = joining.await.map_err(|error| error_text(&error))?;
            let link = NativeLink::admit(attachment, policy, read_only)?;
            let serving: NativeServing = Box::new(move |input, output| {
                Box::pin(async move { link.serve(&controllers, controller, input, output).await })
            });
            Ok(serving)
        }))
    }

    fn runs_incognito(&self) -> bool {
        self.incognito.is_some() && !self.stopping()
    }

    fn incognito(&self, turn: IncognitoTurn) -> Result<(), String> {
        if self.stopping() {
            return Err(HOST_STOPPED.to_owned());
        }
        let setup = self.incognito.clone().ok_or(NO_INCOGNITO)?;
        thread::Builder::new()
            .name(INCOGNITO_THREAD.to_owned())
            .spawn(move || run_incognito(&setup, turn))
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// Stops every session, answering its prompts and releasing its lease.
    fn shutdown(&self) -> Result<(), AcpStopError> {
        self.stopping.store(true, Ordering::SeqCst);
        let Some(host) = self.host().take() else {
            return Ok(());
        };
        Ok(smol::block_on(host.shutdown())?)
    }
}

fn run_incognito(setup: &IncognitoSetup, turn: IncognitoTurn) {
    let IncognitoTurn {
        request,
        events,
        decisions,
        cancel,
        max_permission_mode,
    } = turn;
    match setup.host(Path::new(&request.cwd), max_permission_mode) {
        Ok((host, _runtime)) => {
            let steps = (request.version == incognito::VERSION).then(|| {
                let steps =
                    IncognitoSteps::new(Arc::clone(host.registry()), Path::new(&request.cwd));
                Box::new(steps) as Box<dyn incognito::Steps>
            });
            smol::block_on(incognito::run(
                host, request, events, decisions, cancel, steps,
            ));
        }
        Err(error) => {
            let message = format!("{error:#}");
            let _ = events.send(Update::Error { message });
        }
    }
}

/// The host `caudra serve` runs, which runs each fork its sessions adopt as a session of its own,
/// so the client that asked for the fork opens it there.
fn host_running_forks(
    params: AcpParams,
    storage: StateDir,
    activity: Option<ActivitySink>,
    forks: &HostForks,
) -> AcpHost {
    let host = caudra_acp::host(params, storage, activity);
    let _ = forks.set(Arc::new(host.fork_runner()));
    host
}

/// Hands what each hosted session does, and that it ended, to the status
/// stream.
pub(super) fn told_to(status: &StatusFeed) -> ActivitySink {
    let status = status.clone();
    Arc::new(move |change: ActivityChange| {
        let (session, doing) = match change {
            ActivityChange::Doing(activity) => {
                let doing = StatusActivity {
                    todos: activity.todos,
                    mode: activity.mode,
                    request: activity.request,
                    stall: activity.stall.map(listed_stall),
                    ..StatusActivity::new(activity.state, activity.subagents, activity.shells)
                };
                (activity.session, Some(doing))
            }
            ActivityChange::Ended { session } => (session, None),
        };
        match session.parse() {
            Ok(id) => match doing {
                Some(doing) => status.hosted(id, doing),
                None => status.ended(id),
            },
            Err(error) => {
                tracing::warn!(%error, session, "hosted session without a Caudra id")
            }
        }
    })
}

pub fn run(
    port: u16,
    bind: IpAddr,
    replace: bool,
    no_startup_link: bool,
    no_open: bool,
    cli: &Cli,
    held: &mut HeldToExit,
) -> Result<Finish> {
    let started = Instant::now();
    let relaunch = Relaunch::of_this_process();
    let opens = !no_startup_link && !no_open && browser_open::at_desktop();
    let storage = StateDir::resolve().context("resolve data directory")?;
    let instance = match Instance::claim(&storage, CLAIM_BUDGET)? {
        Claim::Won(instance) => instance,
        Claim::Running(running) if replace => {
            #[cfg(unix)]
            if caudra_storage::sessions::SessionDatabase::migration_required(&storage)? {
                let mut locks = caudra_storage::sessions::migration_lock_pids(&storage)?;
                locks.retain(|pid| *pid != running.record.pid);
                color_eyre::eyre::ensure!(
                    locks.is_empty(),
                    "Cannot replace Serve: database migration blocked by PIDs {locks:?}. Use `caudra serve restart` to check the session hosts first."
                );
            }
            Instance::replace(&storage, &running.record, STOP_BUDGET)?
        }
        Claim::Running(running) => return Ok(report_running(&running, opens).into()),
    };
    let terminal = io::stdout().is_terminal();
    let colour = colour(|name| env::var_os(name));
    if terminal {
        show_starting(colour, Starting::Server);
    }
    let hold = hold_instance(&storage).context("register this Caudra as running")?;
    let Served {
        params,
        storage,
        worktrees,
        guards:
            ServedGuards {
                ephemeral_root,
                logging,
                library: _library,
            },
        serve,
        browser,
        code_intel,
        link: _,
        connect,
        push,
        forks,
        peer_host,
        messaging,
        computers,
        incognito,
    } = acp::prepare(None, cli, storage, setup::MODE_SERVE, started)?;
    let provider_accounts = Arc::clone(&params.provider_accounts);
    let status = StatusFeed::default();
    let host = host_running_forks(params, storage.clone(), Some(told_to(&status)), &forks);
    let host = SharedHost::new(host).with_incognito(incognito);
    if serve.session_holders && (ephemeral_root.is_some() || !cfg!(unix)) {
        eprintln!("Session hosts require persistent state on Linux or macOS.");
    }
    #[cfg(unix)]
    let holder_storage = storage.clone();
    #[cfg(unix)]
    let host = SharedHost {
        holders: if ephemeral_root.is_none() {
            super::session_holder::Holders::adopt(&storage, serve.session_holders, status.clone())?
        } else {
            None
        },
        ..host
    };
    let host = Arc::new(host);
    let restarts = relaunch.as_ref().map(|binary| {
        let persistent = ephemeral_root.is_none().then(|| storage.clone());
        #[cfg(unix)]
        let hosts = host.holders.clone();
        #[cfg(unix)]
        let state = storage.clone();
        binary.restarts(persistent, move |consent| {
            #[cfg(unix)]
            return super::session_holder::prepare_migration(&state, hosts.as_ref(), consent)
                .map_err(|error| format!("{error:#}"));
            #[cfg(not(unix))]
            { let _ = consent; Err("Cannot verify the database locks. Stop other Caudra processes and restart manually.".into()) }
        })
    });
    #[cfg(unix)]
    let terminal_holders = TerminalHolders::of_server(&storage);
    let projects = Projects::new(
        storage,
        Backend::select(&worktrees, None),
        Arc::clone(&host) as Arc<dyn HostSessions>,
    )
    .browsing(
        browser,
        paths::cache_dir().context("resolve the cache directory")?,
    )
    .with_code_intel(code_intel);
    #[cfg(unix)]
    let projects = projects.holding_terminals(terminal_holders.clone());
    let added = env::current_dir()
        .ok()
        .and_then(|folder| projects.adopt_first(&folder));

    let access = Access {
        default_model: Some(Arc::new(move || provider_accounts.default_model())),
        allowed_hosts: serve.allowed_hosts,
        allowed_origins: serve.allowed_origins,
        connect,
        connect_network: None,
        messaging: Messaging {
            host: peer_host.as_deref().cloned(),
            config: messaging,
        },
        push,
        memory: true,
        restarts,
        computers,
    };
    let server = instance.serve(
        SocketAddr::new(bind, port),
        access,
        host,
        projects,
        status,
        docs::library,
    )?;
    if no_startup_link && !bind.is_loopback() {
        eprintln!("{PLAIN_HTTP}");
    }
    #[cfg(unix)]
    let keys = (terminal && !no_startup_link)
        .then(|| serve_keys::read(server.controls()))
        .flatten();
    #[cfg(unix)]
    let reads_keys = keys.is_some();
    #[cfg(not(unix))]
    let reads_keys = false;
    let look = match terminal {
        true => Look::Styled {
            colour,
            keys: reads_keys,
        },
        false => Look::Plain,
    };
    let ready = if no_startup_link {
        Ok(None)
    } else {
        server
            .ready_screen(look)
            .map(|ready| Some(opened_if(ready.added_project(added), opens)))
    };
    let cause = server.stop_cause();
    let served = served(server, ready, ephemeral_root, (logging, hold), held);
    #[cfg(unix)]
    drop(keys);
    #[cfg(unix)]
    super::session_holder::settle(&holder_storage, Stop::of(&cause));
    #[cfg(unix)]
    if let Some(holders) = terminal_holders {
        held_terminals::settle(holders.dir(), Stop::of(&cause));
    }
    if let Some(relaunch) = relaunch.filter(|_| cause.restarts()) {
        if let Err(error) = &served {
            tracing::warn!(%error, "the server stopped uncleanly; restarting it all the same");
            eprintln!("{error}");
        }
        print_line(RESTARTING_LINE);
        return Ok(Finish::Restart(relaunch.serving()));
    }
    served?;
    print_line(STOPPED_LINE);
    Ok(ExitCode::SUCCESS.into())
}

/// Restarts the running server in place and waits for it to answer again.
pub fn restart(migrate: bool) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let Some(running) = Instance::probe(&storage, CLAIM_BUDGET)? else {
        eprintln!("{NOT_RUNNING}");
        return Ok(ExitCode::FAILURE);
    };
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut result = if migrate {
        Instance::restart_with_migration(&storage, &running, RESTART_BUDGET)
    } else {
        Instance::restart(&storage, &running, RESTART_BUDGET)
    };
    #[cfg(unix)]
    if !migrate
        && let Err(ServeError::Refused { said, .. }) = &result
        && said.starts_with(super::session_holder::MIGRATION_OFFER)
        && super::prompt::interactive()
    {
        eprintln!("{said}");
        let answer = smol::block_on(super::prompt::ask(
            "Save and stop idle hosts, upgrade the database and reopen them? [y/N] ",
        ));
        if !answer.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "y" | "yes")) {
            return Ok(ExitCode::FAILURE);
        }
        result = Instance::restart_with_migration(&storage, &running, RESTART_BUDGET);
    }
    match result {
        Ok(restarted) => {
            println!(
                "Caudra server restarted: {} on Caudra {}",
                pid_line(restarted.pid),
                restarted.version
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(ServeError::Refused { said, .. }) if !said.is_empty() => {
            eprintln!("{said}");
            Ok(ExitCode::FAILURE)
        }
        Err(error) => Err(error.into()),
    }
}

/// Opens `ready`'s link in this desktop's browser when `opens`, and notes it
/// on the block, or says it could not.
fn opened_if(ready: ReadyScreen, opens: bool) -> ReadyScreen {
    if !opens {
        return ready;
    }
    match browser_open::open(ready.local_url()) {
        Ok(()) => ready.opened(),
        Err(error) => {
            print_warning(browser_open::not_opened(&error));
            ready
        }
    }
}

/// Shows `ready`, the ready line and its links, or the ready line alone
/// for `None`, then waits for the server to stop. Without links, stops it
/// at once. Either stop passes on as [`held_while_running`] says, before
/// the links' error.
fn served(
    server: Server,
    ready: Result<Option<ReadyScreen>, ServeError>,
    ephemeral_root: Option<EphemeralRoot>,
    guards: impl Any,
    held: &mut HeldToExit,
) -> Result<(), ServeError> {
    let (stopped, ready) = match ready {
        Ok(ready) => {
            match ready {
                Some(ready) => server.show_ready(ready),
                None => print_line(READY_LINE),
            }
            (server.wait(), Ok(()))
        }
        Err(error) => (server.stop(), Err(error)),
    };
    held_while_running(stopped, ephemeral_root, guards, held)?;
    ready
}

/// Passes on how the server stopped. A stop that may have left sessions
/// running hands `guards`, every sign that this Caudra runs, to `held`,
/// which `main` drops after its last flush, so no migration can start under
/// those sessions while the process still runs. It leaves `ephemeral_root`
/// behind, since they may write to it until the process is gone, for the
/// next ephemeral start to remove. A clean stop lets both go.
fn held_while_running(
    stopped: Result<(), ServeError>,
    ephemeral_root: Option<EphemeralRoot>,
    guards: impl Any,
    held: &mut HeldToExit,
) -> Result<(), ServeError> {
    if sessions_may_run(&stopped) {
        if let Some(root) = ephemeral_root {
            root.leave_behind();
        }
        held.hold(guards);
    }
    stopped
}

/// Shows the running server's sign-in links, all with one fresh login code.
/// On a terminal, the QR code of the likeliest one, or of `interface`, and
/// without `interface`, a numbered list to show another's, until a device
/// signs in with the code. Otherwise each link as a labelled line, or
/// `interface`'s alone.
pub fn pair(interface: Option<&str>) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let Some(running) = running_server(&storage)? else {
        return Ok(ExitCode::FAILURE);
    };
    let links = &running.pair_links;
    let shown = match interface {
        None => 0,
        Some(wanted) => match find_interface(links, wanted) {
            Some(shown) => shown,
            None => {
                eprintln!("{}", no_interface_line(wanted, links));
                return Ok(ExitCode::FAILURE);
            }
        },
    };
    if links.iter().all(PairChoice::is_loopback) {
        eprintln!("{}", no_pair_line(running.listens_beyond_loopback));
    }
    if !io::stdout().is_terminal() {
        let printed = if interface.is_some() {
            &links[shown..=shown]
        } else {
            links.as_slice()
        };
        println!("{}", pair_lines(printed));
        return Ok(ExitCode::SUCCESS);
    }
    let choices = interface.is_none() && links.len() > 1;
    if !choices && running.pairing.is_none() {
        println!("{}", pair_screen(links, shown, false));
        return Ok(ExitCode::SUCCESS);
    }
    choose(&storage, running, shown, choices)
}

/// A fresh pairing code from the published server, if present.
fn running_server(storage: &StateDir) -> Result<Option<Running>> {
    let running = Instance::pairing(storage, CLAIM_BUDGET)?;
    if running.is_none() {
        eprintln!("{NO_SERVER_LINE}");
    }
    Ok(running)
}

/// What reaches the pair screen: a line typed, the end of input, or what
/// became of a code.
enum Heard {
    Line(String),
    End,
    Settled(PairingId, PairingState),
}

/// What the pair screen does next.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Quit,
    /// Redraws the screen with this link shown.
    Show(usize),
    /// Shows a fresh code at this link's interface.
    Remint(usize),
    SignedIn {
        label: String,
        address: String,
    },
    Cancelled,
    /// Leaves the screen as it is: the news was about a code no longer shown.
    Keep,
}

/// What the pair screen does with `heard` while it shows link `shown` of
/// `links`, the code `current` names, and the numbered list with `choices`.
/// `expired` says the code ran out though no server told so.
fn step(
    heard: Heard,
    current: Option<&PairingId>,
    shown: usize,
    links: usize,
    choices: bool,
    expired: bool,
) -> Step {
    let answer = match heard {
        Heard::End => return Step::Quit,
        Heard::Settled(pairing, _) if current != Some(&pairing) => return Step::Keep,
        Heard::Settled(_, PairingState::Pending) => return Step::Keep,
        Heard::Settled(_, PairingState::SignedIn { label, address }) => {
            return Step::SignedIn { label, address };
        }
        Heard::Settled(_, PairingState::Cancelled) => return Step::Cancelled,
        Heard::Settled(_, PairingState::Expired) => return Step::Remint(shown),
        Heard::Line(answer) => answer,
    };
    let answer = answer.trim();
    if !choices || answer.is_empty() || answer.eq_ignore_ascii_case(QUIT) {
        return Step::Quit;
    }
    let picked = answer
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .filter(|index| *index < links)
        .unwrap_or(shown);
    match expired {
        true => Step::Remint(picked),
        false => Step::Show(picked),
    }
}

/// Reads each line typed, then the end of input, into `heard`.
fn read_lines(heard: &Sender<Heard>) {
    loop {
        let mut line = String::new();
        let read = match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => Heard::End,
            Ok(_) => Heard::Line(line),
        };
        let ended = matches!(read, Heard::End);
        if heard.send(read).is_err() || ended {
            return;
        }
    }
}

/// Tells `heard` what becomes of the code `running` shows, once it settles.
fn watch(running: &Running, heard: &Sender<Heard>) {
    let Some(pairing) = running.pairing.clone() else {
        return;
    };
    let record = running.record.clone();
    let heard = heard.clone();
    thread::spawn(move || match settled_pairing(&record, &pairing) {
        Ok(state) => {
            let _ = heard.send(Heard::Settled(pairing, state));
        }
        Err(error) => tracing::debug!(%error, "stopped watching the sign-in code"),
    });
}

/// Shows `shown`'s screen until a device signs in with its code, or the user
/// quits with Enter, `q`, or the end of input. With `choices`, redraws it in
/// place with the link each number they type picks. Mints a fresh code once
/// the shown one expired.
fn choose(
    storage: &StateDir,
    mut running: Running,
    mut shown: usize,
    choices: bool,
) -> Result<ExitCode> {
    let (heard, hearing) = mpsc::channel();
    let typed = heard.clone();
    thread::spawn(move || read_lines(&typed));
    watch(&running, &heard);
    let mut minted = Instant::now();
    let mut stdout = io::stdout();
    loop {
        let mut screen = pair_screen(&running.pair_links, shown, choices);
        if !choices {
            screen.push_str(&format!("\n{PAIR_QUIT_PROMPT}"));
        }
        write!(stdout, "{screen}")?;
        stdout.flush()?;
        let (next, typed) = loop {
            let Ok(next) = hearing.recv() else {
                return Ok(ExitCode::SUCCESS);
            };
            let typed = match &next {
                Heard::Line(line) => Some(line.trim_end().to_owned()),
                Heard::End | Heard::Settled(..) => None,
            };
            let expired = running.pairing.is_none() && minted.elapsed() >= LOGIN_CODE_LIFETIME;
            match step(
                next,
                running.pairing.as_ref(),
                shown,
                running.pair_links.len(),
                choices,
                expired,
            ) {
                Step::Keep => {}
                next => break (next, typed),
            }
        };
        if typed.is_none() {
            writeln!(stdout)?;
        }
        if next != Step::Quit {
            erase(
                &mut stdout,
                &format!("{screen}{}", typed.unwrap_or_default()),
            )?;
        }
        match next {
            Step::Quit => return Ok(ExitCode::SUCCESS),
            Step::Show(picked) => shown = picked,
            Step::Remint(picked) => {
                let interface = running.pair_links[picked].interface.clone();
                let Some(fresh) = running_server(storage)? else {
                    return Ok(ExitCode::FAILURE);
                };
                running = fresh;
                minted = Instant::now();
                shown = find_interface(&running.pair_links, &interface).unwrap_or_default();
                watch(&running, &heard);
            }
            Step::SignedIn { label, address } => {
                println!("{SIGNED_IN_LINE}: {label} from {address}");
                return Ok(ExitCode::SUCCESS);
            }
            Step::Cancelled => {
                eprintln!("{PAIR_CANCELLED}");
                return Ok(ExitCode::FAILURE);
            }
            Step::Keep => {}
        }
    }
}

/// Prints a `caudra link` command for each address the running server is
/// reachable at, all for one fresh invitation that pairs one node.
pub fn pair_node() -> Result<ExitCode> {
    let Some(running) = running_hub()? else {
        return Ok(ExitCode::FAILURE);
    };
    println!("{}", invite_node(&running)?);
    Ok(ExitCode::SUCCESS)
}

pub fn nodes(action: NodesAction) -> Result<ExitCode> {
    let Some(running) = running_hub()? else {
        return Ok(ExitCode::FAILURE);
    };
    let printed = match action {
        NodesAction::List => node_lines(&running)?,
        NodesAction::Grant { id, scopes, .. } => grant_node(&running, &id, &scopes)?,
        NodesAction::Remove { id } => remove_node(&running, &id)?,
        NodesAction::Revoke { id } => revoke_node(&running, &id)?,
    };
    println!("{printed}");
    Ok(ExitCode::SUCCESS)
}

/// The server running for this state, or `None` once it said none runs.
pub(super) fn running_hub() -> Result<Option<Running>> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    match Instance::claim(&storage, CLAIM_BUDGET)? {
        Claim::Won(_) => {
            eprintln!("{NO_HUB_LINE}");
            Ok(None)
        }
        Claim::Running(running) => Ok(Some(running)),
    }
}

/// Prints the running server's sign-in link, and when `opens`, opens it in
/// this desktop's browser.
fn report_running(running: &Running, opens: bool) -> ExitCode {
    let record = &running.record;
    println!(
        "{RUNNING_LINE}\n{}\n{}",
        running.login_url,
        pid_line(record.pid)
    );
    if opens && let Err(error) = browser_open::open(&running.login_url) {
        eprintln!("{}", browser_open::not_opened(&error));
    }
    if record.version == VERSION {
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "It runs Caudra {}, and this is Caudra {VERSION}. {OTHER_VERSION}",
        record.version
    );
    ExitCode::from(VERSION_MISMATCH)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    use std::io;
    use std::net::Ipv4Addr;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::thread;

    use caudra_acp::{AcpProviderAccounts, AcpRuntime, AcpRuntimeResolver};
    use caudra_providers::Timeouts;
    use caudra_providers::model::Model;
    use caudra_storage::try_instance_lock;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o700;

    const STOP_REFUSED: &str = "a session would not stop";
    const STOP_THREAD_FAILED: &str = "no thread to stop the sessions on";
    const NO_LOGIN_LINK: &str = "no login link could be made";
    const LEFT_RUNNING: &str = "a session that did not stop ran without the signs that Caudra runs";
    const HELD_PAST_EXIT: &str = "the process kept a sign that Caudra runs after main let go";
    const REMOVED_UNDER_SESSIONS: &str =
        "the ephemeral root went while a session that did not stop could write to it";
    const LEFT_BEHIND: &str = "a clean stop left its ephemeral root behind";
    const NOT_A_SERVER: &str = "the state directory already had a server";
    const STOP_DEADLINE: Duration = Duration::from_secs(10);
    const ANY_LINE: usize = usize::MAX;
    const MODEL_SPEC: &str = "openai/gpt-5";
    const NO_HOST_CLAIM: &str = "a running host must take a claim";
    const READ_AS_NONE_OPEN: &str = "a stopping host must never read as having nothing open";
    const CLAIMED_WHILE_STOPPING: &str = "a stopping host must take no new claim";
    const CLOSED_WHILE_STOPPING: &str = "a stopping host must close nothing for a removal";
    const HEARD_WITHIN: Duration = Duration::from_secs(5);
    const NOT_RESOLVING: &str = "the claim never began resolving its path";
    const CONNECT_WAITED: &str = "a connect must not wait on a claim resolving its path";
    const SHORT_WAIT: Duration = Duration::from_millis(20);
    const WAITED_PAST: &str = "a removal must stop waiting on closes once its wait runs out";
    const CLOSE_IN_TIME_REFUSED: &str =
        "a close that ends before the wait runs out must count as closed";

    const LINKS: usize = 3;
    const SHOWN: usize = 1;
    const LABEL: &str = "Firefox on Android";
    const ADDRESS: &str = "192.168.1.9:51000";

    fn pairing(name: &str) -> PairingId {
        PairingId::try_from(format!("{name:A<43}")).unwrap()
    }

    #[test_case("\n", true, false, Step::Quit ; "enter_quits")]
    #[test_case("q\n", true, false, Step::Quit ; "q_quits")]
    #[test_case("3\n", true, false, Step::Show(2) ; "number_shows_its_link")]
    #[test_case("9\n", true, false, Step::Show(SHOWN) ; "number_past_the_list_keeps_the_link")]
    #[test_case("x\n", true, false, Step::Show(SHOWN) ; "other_text_keeps_the_link")]
    #[test_case("3\n", true, true, Step::Remint(2) ; "number_after_the_code_expired_mints_another")]
    #[test_case("3\n", false, false, Step::Quit ; "any_line_quits_without_choices")]
    fn a_typed_line_quits_or_picks_a_link(line: &str, choices: bool, expired: bool, next: Step) {
        let shown = pairing("shown");

        let heard = step(
            Heard::Line(line.to_owned()),
            Some(&shown),
            SHOWN,
            LINKS,
            choices,
            expired,
        );

        assert_eq!(heard, next);
    }

    #[test_case("shown", PairingState::SignedIn { label: LABEL.to_owned(), address: ADDRESS.to_owned() }, Step::SignedIn { label: LABEL.to_owned(), address: ADDRESS.to_owned() } ; "sign_in_ends_it")]
    #[test_case("shown", PairingState::Expired, Step::Remint(SHOWN) ; "expiry_mints_another_at_the_same_link")]
    #[test_case("shown", PairingState::Cancelled, Step::Cancelled ; "sign_out_of_every_device_ends_it")]
    #[test_case("shown", PairingState::Pending, Step::Keep ; "pending_changes_nothing")]
    #[test_case("superseded", PairingState::Expired, Step::Keep ; "a_code_no_longer_shown_changes_nothing")]
    fn the_shown_code_settling_ends_or_renews_the_screen(
        settled: &str,
        state: PairingState,
        next: Step,
    ) {
        let shown = pairing("shown");

        let heard = step(
            Heard::Settled(pairing(settled), state),
            Some(&shown),
            SHOWN,
            LINKS,
            true,
            false,
        );

        assert_eq!(heard, next);
    }

    #[test]
    fn the_end_of_input_quits() {
        assert_eq!(
            step(Heard::End, None, SHOWN, LINKS, true, false),
            Step::Quit
        );
    }

    /// Provider accounts that are signed in, never the machine's.
    struct SignedIn;

    impl AcpProviderAccounts for SignedIn {
        fn check(&self, _model: &Model) -> Result<(), String> {
            Ok(())
        }

        fn default_model(&self) -> Result<Model, String> {
            Model::from_spec(MODEL_SPEC).map_err(|error| error.to_string())
        }

        fn model_specs(&self) -> Vec<String> {
            vec![MODEL_SPEC.to_owned()]
        }
    }

    /// The host `caudra serve` shares, with no session open, keeping its
    /// state in `storage`.
    fn idle_host(storage: StateDir) -> SharedHost {
        SharedHost::new(caudra_acp::host(idle_params(), storage, None))
    }

    fn idle_params() -> AcpParams {
        let runtime_resolver: AcpRuntimeResolver = Arc::new(|_| Ok(AcpRuntime::default()));
        AcpParams {
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            timeouts: Timeouts::default(),
            thinking: Some(Default::default()),
            system_prompt_profile_override: None,
            permission_mode: None,
            model_policy: Arc::default(),
            runtime_resolver,
            provider_accounts: Arc::new(SignedIn),
            stored_tools: Arc::default(),
        }
    }

    #[cfg(unix)]
    mod forks {
        use caudra_acp::HostLua;
        use caudra_acp::native::FORK_ADOPTION_INTENT;
        use caudra_agent::StoredSession;
        use caudra_agent::session::control::ForkedSession;
        use caudra_lua::EventHandle;
        use caudra_storage::sessions::SessionLease;
        use test_case::test_case;

        use super::*;
        use crate::cmd::node::e2e::isolated;

        /// A session stored in `storage` working in `cwd`, as a fork of a session hands it
        /// over, under its lease.
        fn stored_fork(storage: &StateDir, cwd: &Path) -> ForkedSession {
            let mut session = StoredSession::new(MODEL_SPEC, &cwd.to_string_lossy());
            session.save(storage).unwrap();
            ForkedSession {
                lease: Arc::new(SessionLease::acquire(storage, session.id).unwrap()),
                session,
                draft: None,
                warning: None,
            }
        }

        /// R-4FORKSERVE: a fork a session of `caudra serve` adopts runs on its host, which
        /// answers the session the fork became, so the client that asked for it opens it there.
        /// A session of `caudra acp`, whose host runs no forks, refuses it saying it needs a
        /// front end (R-4RLUA).
        #[test_case(true ; "serve")]
        #[test_case(false ; "acp")]
        fn only_serve_runs_the_forks_its_sessions_adopt(serves: bool) {
            isolated(|| {
                let storage = StateDir::resolve().unwrap();
                let project = TempDir::new().unwrap();
                let forks = HostForks::default();
                let host = SharedHost::new(match serves {
                    true => host_running_forks(idle_params(), storage.clone(), None, &forks),
                    false => caudra_acp::host(idle_params(), storage.clone(), None),
                });
                let fork = stored_fork(&storage, project.path());
                let id = fork.session.id;
                let lua = acp::SessionLua {
                    lua: EventHandle::inert(),
                    forks,
                };

                let adopted = smol::block_on(lua.adopt_fork(fork));
                let open: Vec<SessionId> = host
                    .open_sessions()
                    .unwrap()
                    .iter()
                    .map(|open| open.id)
                    .collect();
                host.shutdown().unwrap();

                let expected = match serves {
                    true => (Ok(id), vec![id]),
                    false => (
                        Err(format!("{FORK_ADOPTION_INTENT} {}", acp::NO_FORK_FRONT_END)),
                        Vec::new(),
                    ),
                };
                assert_eq!((adopted, open), expected);
            });
        }
    }

    /// From the moment the stop begins, before it takes the host, and after,
    /// each removal hears the host is stopping: its listing never reads as
    /// nothing open, it gets no claim, and a claim it holds closes nothing.
    #[test]
    fn a_host_whose_stop_began_tells_every_removal_so() {
        let temp = TempDir::new().unwrap();
        let host = idle_host(StateDir::from_path(temp.path().to_owned()));
        let claim = host.claim(temp.path()).expect(NO_HOST_CLAIM);
        assert_eq!(host.open_sessions().map(|open| open.len()), Some(0));

        host.stopping.store(true, Ordering::SeqCst);

        assert!(host.open_sessions().is_none(), "{READ_AS_NONE_OPEN}");
        assert!(
            host.claim(temp.path()).is_none(),
            "{CLAIMED_WHILE_STOPPING}"
        );
        assert_eq!(
            claim.close_idle(&[], None),
            IdleClose::Stopping,
            "{CLOSED_WHILE_STOPPING}"
        );
        drop(claim);
        host.shutdown().unwrap();
        assert!(host.open_sessions().is_none(), "{READ_AS_NONE_OPEN}");
        assert!(
            host.claim(temp.path()).is_none(),
            "{CLAIMED_WHILE_STOPPING}"
        );
    }

    /// A claim resolving its worktree's path leaves the host free, so a
    /// browser that connects meanwhile is served at once.
    #[test]
    fn a_connect_while_a_claim_resolves_its_path_is_served_at_once() {
        let temp = TempDir::new().unwrap();
        let host = idle_host(StateDir::from_path(temp.path().to_owned()));
        let (entered, resolving) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        host.host().as_mut().unwrap().resolving_claims(move || {
            let _ = entered.send(());
            let _ = released.lock().unwrap().recv();
        });
        let (connected, served) = mpsc::channel();

        let (claimed, served_at_once) = thread::scope(|scope| {
            let claiming = scope.spawn(|| host.claim(temp.path()));
            resolving.recv_timeout(HEARD_WITHIN).expect(NOT_RESOLVING);
            scope.spawn(|| {
                host.connect(
                    Box::new(smol::io::empty()),
                    Box::new(smol::io::sink()),
                    ANY_LINE,
                    None,
                );
                let _ = connected.send(());
            });
            let served_at_once = served.recv_timeout(HEARD_WITHIN).is_ok();
            let _ = release.send(());
            (claiming.join().unwrap(), served_at_once)
        });

        assert!(served_at_once, "{CONNECT_WAITED}");
        assert!(claimed.is_some(), "{NO_HOST_CLAIM}");
        drop(claimed);
        host.shutdown().unwrap();
    }

    /// What a removal hears once its closes outlast its wait.
    enum Late {
        /// The host says what each is doing.
        Says(Vec<Activity>),
        /// The host says nothing in time either.
        Silent,
    }

    /// A removal whose closes outlast its wait hears what the host says
    /// each session still open there is doing, so one whose answer that it
    /// is busy came too late is named as busy, never as stopping. Each the
    /// host says nothing about in time counts as open, and none left open
    /// as closed.
    #[test_case(Late::Says(vec![Activity::Working, Activity::Stopping]) ; "busy_and_stopping")]
    #[test_case(Late::Says(vec![Activity::Idle]) ; "idle")]
    #[test_case(Late::Says(Vec::new()) ; "none_left")]
    #[test_case(Late::Silent ; "silent")]
    fn closes_that_outlast_the_wait_name_what_the_host_says(late: Late) {
        let asked: Vec<SessionId> = match &late {
            Late::Says(doing) => doing.iter().map(|_| SessionId::generate()).collect(),
            Late::Silent => vec![SessionId::generate()],
        };
        let doing_so = |doing: &[Activity], so: Activity| -> Vec<SessionId> {
            asked
                .iter()
                .zip(doing)
                .filter(|(_, doing)| **doing == so)
                .map(|(id, _)| *id)
                .collect()
        };
        let expected = match &late {
            Late::Says(doing) if doing.is_empty() => IdleClose::Closed,
            Late::Says(doing) => IdleClose::StillClosing(Holders {
                working: doing_so(doing, Activity::Working),
                stopping: doing_so(doing, Activity::Stopping),
                open: doing_so(doing, Activity::Idle),
            }),
            Late::Silent => IdleClose::StillClosing(Holders::open(asked.clone())),
        };
        let says = match late {
            Late::Says(doing) => Some(asked.iter().copied().zip(doing).collect::<Vec<_>>()),
            Late::Silent => None,
        };
        let (answered, answer) = mpsc::channel();
        let closing = asked.clone();
        thread::spawn(move || {
            let heard = closed_within(
                future::pending(),
                move || async move {
                    match says {
                        Some(says) => Some(says),
                        None => future::pending().await,
                    }
                },
                &closing,
                SHORT_WAIT,
                SHORT_WAIT,
            );
            let _ = answered.send(heard);
        });

        assert_eq!(
            answer.recv_timeout(HEARD_WITHIN),
            Ok(expected),
            "{WAITED_PAST}"
        );
    }

    /// A close that ends once the host was asked what its sessions are
    /// doing, but before the wait runs out, counts as closed, though the
    /// host said it was still stopping.
    #[test]
    fn only_sessions_the_host_says_still_stop_are_stopping() {
        let [working, stopping, idle] = [(); 3].map(|()| SessionId::generate());

        let said = vec![
            (working, Activity::Working),
            (stopping, Activity::Stopping),
            (idle, Activity::Idle),
        ];

        assert_eq!(still_stopping(said), [stopping]);
    }

    #[test]
    fn a_close_that_ends_in_the_last_of_the_wait_counts_as_closed() {
        let id = SessionId::generate();
        let (release, released) = smol::channel::bounded::<()>(1);
        let closing = async move {
            let _ = released.recv().await;
            HostClose::Closed
        };
        let activity = move || {
            let _ = release.try_send(());
            future::ready(Some(vec![(id, Activity::Stopping)]))
        };

        let heard = closed_within(
            closing,
            activity,
            &[id],
            HEARD_WITHIN,
            HEARD_WITHIN.saturating_sub(SHORT_WAIT),
        );

        assert_eq!(heard, IdleClose::Closed, "{CLOSE_IN_TIME_REFUSED}");
    }

    #[test]
    fn a_move_answered_in_time_names_the_sessions_that_moved() {
        let moved = SessionId::generate();
        let closed = SessionId::generate();

        let heard = closed_within(
            future::ready(HostClose::Moved(vec![moved])),
            future::pending,
            &[moved, closed],
            HEARD_WITHIN,
            HEARD_WITHIN,
        );

        assert_eq!(heard, IdleClose::Moved(vec![moved]));
    }

    #[test]
    fn a_busy_answer_in_time_names_who_holds_the_worktree() {
        let (working, stopping) = (SessionId::generate(), SessionId::generate());
        let busy = HostClose::Busy {
            working: vec![working],
            stopping: vec![stopping],
        };

        let heard = closed_within(
            future::ready(busy),
            future::pending,
            &[working, stopping],
            HEARD_WITHIN,
            HEARD_WITHIN,
        );

        assert_eq!(
            heard,
            IdleClose::Busy(Holders {
                working: vec![working],
                stopping: vec![stopping],
                open: Vec::new(),
            })
        );
    }

    /// Stands in for a host whose sessions stop, or do not.
    struct Host {
        stops: bool,
    }

    impl HostSessions for Host {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }
    }

    impl AcpConnector for Host {
        fn connect(
            &self,
            _input: AcpInput,
            _output: AcpOutput,
            _max_line: usize,
            _controller: Option<String>,
        ) -> Option<u64> {
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            if self.stops {
                Ok(())
            } else {
                Err(STOP_REFUSED.into())
            }
        }
    }

    /// An ephemeral root under `parent`, without making this process
    /// ephemeral, and where it is.
    fn ephemeral_root(parent: &Path) -> (EphemeralRoot, PathBuf) {
        let (_, root) =
            StateDir::ephemeral_in(&StateDir::from_path(parent.to_owned()), parent).unwrap();
        let path = root.path().to_owned();
        (root, path)
    }

    /// Serves a state directory with `host`, with `ready` its links, asks
    /// it to stop as `caudra serve --replace` does, and returns how it
    /// stopped, what it left for `main`, its state directory, and where its
    /// ephemeral root was. The replace runs on a thread of its own and is
    /// never waited for, so a stop that keeps the serve lock costs the test
    /// no replace budget.
    fn stop_server(
        temp: &TempDir,
        host: Host,
        ready: Result<(), ServeError>,
    ) -> (Result<(), ServeError>, HeldToExit, StateDir, PathBuf) {
        #[cfg(unix)]
        fs::set_permissions(temp.path(), Permissions::from_mode(PRIVATE_MODE)).unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let (root, root_path) = ephemeral_root(temp.path());
        let hold = hold_instance(&storage).unwrap();
        let Claim::Won(instance) = Instance::claim(&storage, CLAIM_BUDGET).unwrap() else {
            panic!("{NOT_A_SERVER}");
        };
        let host = Arc::new(host);
        let projects = Projects::new(
            storage.clone(),
            Backend::git(None),
            Arc::clone(&host) as Arc<dyn HostSessions>,
        );
        let server = instance
            .serve(
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
                Access::default(),
                host,
                projects,
                StatusFeed::default(),
                docs::library,
            )
            .unwrap();
        let Claim::Running(running) = Instance::claim(&storage, CLAIM_BUDGET).unwrap() else {
            panic!("{NOT_A_SERVER}");
        };
        let replacing = storage.clone();
        thread::spawn(move || Instance::replace(&replacing, &running.record, STOP_BUDGET));
        let mut held = HeldToExit::default();
        let ready = ready.and_then(|()| server.ready_screen(Look::Plain).map(Some));
        let stopped = served(server, ready, Some(root), hold, &mut held);
        (stopped, held, storage, root_path)
    }

    fn instances_held(storage: &StateDir) -> bool {
        try_instance_lock(storage).unwrap().is_none()
    }

    /// Whether a guard under `parent` outlives a server that stopped as
    /// `stopped` says until `main` lets go, and whether its ephemeral root
    /// outlives that.
    fn left_after(stopped: Result<(), ServeError>, parent: &Path) -> (bool, bool) {
        let guard = TempDir::new_in(parent).unwrap();
        let guard_path = guard.path().to_owned();
        let (root, root_path) = ephemeral_root(parent);
        let mut held = HeldToExit::default();
        let _passed_on = held_while_running(stopped, Some(root), guard, &mut held);
        let guard_kept = guard_path.exists();
        drop(held);
        assert!(!guard_path.exists(), "{HELD_PAST_EXIT}");
        (guard_kept, root_path.exists())
    }

    #[test]
    fn failed_stop_keeps_the_signs_of_a_running_caudra_and_leaves_its_state_behind() {
        let temp = TempDir::new().unwrap();

        let (stopped, held, storage, root) = stop_server(&temp, Host { stops: false }, Ok(()));

        assert!(
            matches!(&stopped, Err(ServeError::AcpStop(error)) if error.to_string() == STOP_REFUSED),
            "{stopped:?}"
        );
        assert!(instances_held(&storage), "{LEFT_RUNNING}");
        drop(held);
        assert!(!instances_held(&storage), "{HELD_PAST_EXIT}");
        assert!(root.exists(), "{REMOVED_UNDER_SESSIONS}");
    }

    #[test]
    fn clean_stop_lets_every_guard_go() {
        let temp = TempDir::new().unwrap();

        let (stopped, _held, storage, root) = stop_server(&temp, Host { stops: true }, Ok(()));

        assert!(stopped.is_ok(), "{stopped:?}");
        assert!(!instances_held(&storage));
        assert!(!root.exists(), "{LEFT_BEHIND}");
    }

    /// A server whose login link cannot be made stops at once, and that stop
    /// passes on as any other does: one that may have left sessions running
    /// keeps every sign that Caudra runs and its state, and fails as it
    /// did; a clean one lets both go, and fails for the link.
    #[test_case(false ; "sessions_that_refused_to_stop")]
    #[test_case(true ; "sessions_that_stopped")]
    fn a_server_without_a_login_link_stops_as_any_other(stops: bool) {
        let temp = TempDir::new().unwrap();
        let no_link = ServeError::Io(io::Error::other(NO_LOGIN_LINK));

        let (stopped, held, storage, root) = stop_server(&temp, Host { stops }, Err(no_link));

        let failed_for = |error: &ServeError, expected: &str| error.to_string().contains(expected);
        let expected = if stops { NO_LOGIN_LINK } else { STOP_REFUSED };
        assert!(
            stopped
                .as_ref()
                .is_err_and(|error| failed_for(error, expected)),
            "{stopped:?}"
        );
        assert_eq!(instances_held(&storage), !stops, "{LEFT_RUNNING}");
        assert_eq!(root.exists(), !stops, "{REMOVED_UNDER_SESSIONS}");
        drop(held);
        assert!(!instances_held(&storage), "{HELD_PAST_EXIT}");
    }

    #[test_case(ServeError::Io(io::Error::other(STOP_THREAD_FAILED)); "a_stop_thread_that_never_started")]
    #[test_case(ServeError::AcpStop(STOP_REFUSED.into()); "sessions_that_refused_to_stop")]
    #[test_case(ServeError::AcpStopTimedOut { deadline: STOP_DEADLINE }; "sessions_still_stopping_at_the_deadline")]
    #[test_case(ServeError::WorkStillRunning { budget: STOP_DEADLINE }; "server_work_still_running_at_its_budget")]
    #[test_case(ServeError::ChangesUnfinished; "a_worktree_change_left_unfinished")]
    fn every_failed_stop_keeps_the_guards_until_exit_and_the_state_after(error: ServeError) {
        let temp = TempDir::new().unwrap();

        assert_eq!(
            left_after(Err(error), temp.path()),
            (true, true),
            "{REMOVED_UNDER_SESSIONS}"
        );
        assert_eq!(
            left_after(Ok(()), temp.path()),
            (false, false),
            "{LEFT_BEHIND}"
        );
    }
}
