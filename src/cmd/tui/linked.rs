use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use caudra_acp::native::{self, OperationIds};
use caudra_acp::{AcpHost, AcpParams, TabParams};
use caudra_agent::peers::PeerHost;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::worktree::Backend;
use caudra_config::{Config, Feature, FeatureDisabled};
use caudra_providers::{Model, Timeouts};
use caudra_serve::{
    AcpConnector, AttachError, CloseCode, HostSessions, Instance, LinkError, LinkPath, LinkPhase,
    LinkStore, LinkTransport, LinkedControl, LinkedProcess, LiveNodePolicy, NodeError, NodeParts,
    NodePolicy, Projects, Roots, StatusFeed, move_to_server, pairing_qr,
};
use caudra_storage::id::ControllerId;
use caudra_storage::{StateDir, paths};
use caudra_ui::{
    Access, AttachLister, ClientsSeen, HubPhase, LIVE_VIEW_OFFLINE, LIVE_VIEW_PRIVATE,
    LIVE_VIEW_READ_ONLY_UNSUPPORTED, LinkCondition, LinkControl, LinkStatus, LinkedHub, LinkedTabs,
    ModelsListed, ServerMover, SessionAddress, TabAttacher, TabHandoff,
};
use color_eyre::Result;
use futures_lite::io::split;

use crate::cmd::acp;
use crate::cmd::mobile::preferred_phone_link;
use crate::cmd::serve::{SharedHost, told_to};

const NATIVE_ONLY: &str = "This TUI serves only its open tabs";
const LINKING_UNAVAILABLE: &str = "TUI linking is unavailable";
const CONTROLLER_LABEL: &str = "TUI";
const PAIR_WAIT: Duration = Duration::from_secs(5);

/// What `/reload` keeps of a process's links: their switches, whether a
/// client ever connected, and the controller its remote tabs attach as.
pub(super) struct LinkState {
    enabled: bool,
    paused: bool,
    clients_seen: Arc<ClientsSeen>,
    controller: RemoteController,
}

impl Default for LinkState {
    fn default() -> Self {
        Self {
            enabled: true,
            paused: false,
            clients_seen: Arc::default(),
            controller: RemoteController::default(),
        }
    }
}

/// The controller this process's remote tabs attach as, one per process: a
/// host keeps one record of a controller's operations across every channel
/// it opens, so the ids it numbers them with never repeat.
#[derive(Clone)]
struct RemoteController {
    label: String,
    ids: Arc<OperationIds>,
}

impl Default for RemoteController {
    fn default() -> Self {
        Self {
            label: format!("{CONTROLLER_LABEL} {}", ControllerId::generate()),
            ids: Arc::default(),
        }
    }
}

/// Why a read-only channel did not open, in the words a commission's live view shows.
fn observe_refusal(error: AttachError) -> String {
    match error {
        AttachError::Link(LinkError::Closed(CloseCode::VersionMismatch)) => {
            LIVE_VIEW_READ_ONLY_UNSUPPORTED.to_owned()
        }
        AttachError::Link(LinkError::Closed(CloseCode::PolicyDenied)) => {
            LIVE_VIEW_PRIVATE.to_owned()
        }
        AttachError::Link(LinkError::Closed(CloseCode::LinkLost | CloseCode::LinkDisabled)) => {
            LIVE_VIEW_OFFLINE.to_owned()
        }
        error => error.to_string(),
    }
}

/// Opens remote tabs through the server of this machine's state as `controller`, a watching
/// tab on a read-only channel.
fn attacher(control: LinkedControl, controller: RemoteController) -> TabAttacher {
    Arc::new(
        move |address: SessionAddress, tab: TabParams, access: Access| {
            let observe = access == Access::Observe;
            let opening = control.open_native(
                address.node,
                address.session,
                controller.label.clone(),
                observe,
            );
            let ids = Arc::clone(&controller.ids);
            Box::pin(async move {
                let channel = opening.await.map_err(|error| {
                    if observe {
                        observe_refusal(error)
                    } else {
                        error.to_string()
                    }
                })?;
                let (input, output) = split(channel);
                native::attach(input, output, &tab, ids).await
            })
        },
    )
}

/// Lists what the server of this machine's state lets this process attach to, asking as
/// `controller`.
fn lister(control: LinkedControl, controller: &RemoteController) -> AttachLister {
    let label = controller.label.clone();
    Arc::new(move || {
        let listing = control.attachable(label.clone());
        Box::pin(async move { listing.await.map_err(|error| error.to_string()) })
    })
}

/// Hands sessions to the server of `state_dir`, which this process's sessions reach under
/// `node_key` once it runs them.
fn mover(state_dir: StateDir, node_key: String) -> ServerMover {
    Arc::new(move |session, when| {
        let (state_dir, node) = (state_dir.clone(), node_key.clone());
        Box::pin(async move {
            smol::unblock(move || move_to_server(&state_dir, session, when)).await?;
            Ok(SessionAddress { node, session })
        })
    })
}

impl LinkState {
    pub(super) fn follow(&mut self, process: &LinkedProcess) {
        let policy = process.policy().snapshot();
        self.enabled = policy.enabled;
        self.paused = policy.paused;
    }
}

/// The ACP host every TUI embeds, and the links that serve it to hubs while
/// linking is on.
pub(super) struct Embedded {
    pub(super) host: Arc<SharedHost>,
    pub(super) models_listed: ModelsListed,
    pub(super) process: Option<LinkedProcess>,
    pub(super) tabs: Option<LinkedTabs>,
    pub(super) attacher: Option<TabAttacher>,
    pub(super) lister: Option<AttachLister>,
    pub(super) mover: Option<ServerMover>,
}

/// Builds the host, then links it when `[experimental] serve` is on and the
/// link storage opens, with `peer_host`'s sessions sending mail through the
/// hub that holds it. Linking that fails leaves the host running unlinked.
pub(super) fn start(
    config: &Config,
    model: &Model,
    storage: &StateDir,
    hubs: &[String],
    state: &LinkState,
    peer_host: Option<&PeerHost>,
    warnings: &mut Vec<String>,
) -> Embedded {
    let handoff = TabHandoff::default();
    let status = StatusFeed::default();
    let host = AcpHost::for_tabs(
        host_params(config, model, storage),
        storage.clone(),
        Some(told_to(&status)),
        Some(handoff.channel()),
    );
    let models_listed: ModelsListed = Arc::new(host.models_listed());
    let unlinked = |host| Embedded {
        host: Arc::new(SharedHost::new(host)),
        models_listed: Arc::clone(&models_listed),
        process: None,
        tabs: None,
        attacher: None,
        lister: None,
        mover: None,
    };
    if !config.agent.features.enabled(Feature::Serve) {
        if !hubs.is_empty() {
            warnings.push(FeatureDisabled(Feature::Serve).to_string());
        }
        return unlinked(host);
    }
    let (store, policy) = match open(config, storage, state) {
        Ok(opened) => opened,
        Err(error) => {
            warnings.push(format!("{LINKING_UNAVAILABLE}: {error}"));
            return unlinked(host);
        }
    };
    let changed = handoff.link_updates();
    let tabs = handoff.attach(host.publisher());
    let host = Arc::new(SharedHost::for_hubs(host, policy.clone()).open_only());
    let linking = (store, policy);
    let process = match connect(config, storage, hubs, &host, linking, status, peer_host) {
        Ok(process) => process,
        Err(error) => {
            warnings.push(format!("{LINKING_UNAVAILABLE}: {error}"));
            return Embedded {
                host,
                models_listed,
                process: None,
                tabs: None,
                attacher: None,
                lister: None,
                mover: None,
            };
        }
    };
    let control = process.control();
    let mut watch = control.watch();
    let attacher = attacher(control.clone(), state.controller.clone());
    let lister = lister(control.clone(), &state.controller);
    let mover = mover(storage.clone(), control.node_key());
    let controls = Controls {
        control,
        clients_seen: Arc::clone(&state.clients_seen),
    };
    let tabs = tabs.with_controls(Arc::new(controls), async move {
        while watch.changed().await && changed() {}
    });
    Embedded {
        host,
        models_listed,
        process: Some(process),
        tabs: Some(tabs),
        attacher: Some(attacher),
        lister: Some(lister),
        mover: Some(mover),
    }
}

fn host_params(config: &Config, model: &Model, storage: &StateDir) -> AcpParams {
    AcpParams {
        model: model.clone(),
        timeouts: Timeouts {
            connect: config.provider.connect_timeout,
            stream: config.provider.stream_timeout,
        },
        thinking: Some(
            config
                .always_thinking
                .clone()
                .map(Into::into)
                .unwrap_or_default(),
        ),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::new(config.provider.model_policy.clone()),
        runtime_resolver: Arc::new(|_, _| Err(NATIVE_ONLY.to_owned())),
        accounts: acp::accounts(Some(&model.spec()), &config.provider, storage),
        stored_tools: Arc::clone(ToolRegistry::global_arc()),
    }
}

fn open(
    config: &Config,
    storage: &StateDir,
    state: &LinkState,
) -> Result<(LinkStore, LiveNodePolicy)> {
    let store = LinkStore::open(storage.persistent_path()).map_err(NodeError::from)?;
    let policy = LiveNodePolicy::new(NodePolicy {
        allow_new_sessions: config.link.allow_new_sessions.unwrap_or(false),
        roots: Arc::new(Roots::new(&roots_or_launch_directory(
            &config.link.roots,
            &std::env::current_dir()?,
        ))?),
        max_permission_mode: config.link.max_permission_mode.clone(),
        services: config.link.services.clone(),
    });
    policy.set_enabled(state.enabled)?;
    policy.set_paused(state.paused)?;
    Ok((store, policy))
}

fn connect(
    config: &Config,
    storage: &StateDir,
    hubs: &[String],
    host: &Arc<SharedHost>,
    (store, policy): (LinkStore, LiveNodePolicy),
    status: StatusFeed,
    peer_host: Option<&PeerHost>,
) -> Result<LinkedProcess> {
    let projects = Projects::new(
        storage.clone(),
        Backend::select(&config.worktrees, None),
        Arc::clone(host) as Arc<dyn HostSessions>,
    )
    .browsing(
        config.agent.browser.executable.clone(),
        paths::cache_dir()?,
        config.agent.browser.allow_unsandboxed,
    )
    .with_code_intel(config.agent.code_intel.clone());
    Ok(LinkedProcess::tui(
        store,
        NodeParts {
            state_dir: storage.clone(),
            acp: Arc::clone(host) as Arc<dyn AcpConnector>,
            projects,
            status,
            policy,
            hubs: if hubs.is_empty() {
                config.link.hubs.clone()
            } else {
                hubs.to_vec()
            },
            auto_local: config.link.auto_local,
            label: None,
            peer_host: peer_host.cloned(),
            mail_hub: config.link.mail_hub.clone(),
            memory: config.agent.memory.global_dir.is_none(),
        },
    )?)
}

struct Controls {
    control: LinkedControl,
    clients_seen: Arc<ClientsSeen>,
}

impl LinkControl for Controls {
    fn phone_qr(&self) -> Option<String> {
        let storage = StateDir::resolve().ok()?;
        let server = Instance::pairing(&storage, PAIR_WAIT).ok()??;
        let link = preferred_phone_link(&server.pair_links)?;
        pairing_qr(&link.url)
    }
    fn status(&self) -> LinkStatus {
        let status = self.control.status();
        let snapshot = self.control.policy();
        let policy = &snapshot.policy;
        let condition = if !status.enabled {
            LinkCondition::Off
        } else if status.paused {
            LinkCondition::Paused
        } else if status
            .hubs
            .iter()
            .any(|hub| hub.phase == LinkPhase::Connected)
        {
            LinkCondition::Connected
        } else {
            LinkCondition::Offline
        };
        let hubs = status
            .hubs
            .into_iter()
            .map(|hub| LinkedHub {
                label: hub.label,
                phase: match hub.phase {
                    LinkPhase::Connecting => HubPhase::Connecting,
                    LinkPhase::Connected => HubPhase::Connected,
                    LinkPhase::Disabled => HubPhase::Off,
                    LinkPhase::Revoked => HubPhase::Revoked,
                    LinkPhase::Removed => HubPhase::Removed,
                    LinkPhase::Failed(error) => HubPhase::Failed(error),
                },
                clients: hub.clients,
                path: hub.path.map(LinkPath::label),
                transport: hub.transport.map(LinkTransport::label),
            })
            .collect();
        self.clients_seen.note(LinkStatus {
            condition,
            hubs,
            roots: policy.roots.paths().into_owned(),
            services: policy
                .services
                .iter()
                .map(|service| service.name().to_owned())
                .collect(),
            permission_cap: serde_json::to_value(&policy.max_permission_mode)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            allow_new_sessions: policy.allow_new_sessions,
            private: false,
            clients_seen: false,
        })
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.control
            .set_enabled(enabled)
            .map_err(|error| error.to_string())
    }

    fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.control
            .set_paused(paused)
            .map_err(|error| error.to_string())
    }

    fn list(&self) -> Result<String, String> {
        self.control.list().map_err(|error| error.to_string())
    }

    fn pair(&self, invitation: &str) -> Result<String, String> {
        self.control
            .pair(invitation)
            .map(|label| {
                format!("Paired with {label}. This TUI keeps its selected hubs and policy.")
            })
            .map_err(|error| error.to_string())
    }
}

/// A TUI's hubs start sessions in `[link] roots`, else in the directory it
/// was launched in, whichever directory its tabs or `/cd` move to later.
fn roots_or_launch_directory(configured: &[PathBuf], launch: &Path) -> Vec<PathBuf> {
    if configured.is_empty() {
        vec![launch.to_path_buf()]
    } else {
        configured.to_vec()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use caudra_config::{Feature, FeatureDisabled, FeatureFlags, RawConfig};
    use caudra_serve::HostSessions;
    #[cfg(unix)]
    use caudra_serve::{LinkStore, NodeError};
    use caudra_storage::StateDir;
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(unix)]
    use super::{Embedded, LINKING_UNAVAILABLE};
    use super::{LinkState, roots_or_launch_directory, start};
    use crate::cmd::tui::login_placeholder_model;

    const HUB: &str = "home";
    const UNLINKED: &str = "serve is off, so the TUI links to no hub";
    const HOST_ANSWERS: &str = "the embedded host runs, with nothing open";
    const LAUNCH: &str = "/work/launch";
    const FIRST: &str = "/work/first";
    const SECOND: &str = "/work/second";
    #[cfg(unix)]
    const GROUP_WRITABLE_MODE: u32 = 0o770;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;

    #[cfg(unix)]
    #[test_case(true; "one_warning_when_enabled")]
    #[test_case(false; "no_storage_access_when_disabled")]
    fn a_storage_refusal_leaves_the_tui_running_without_linking(enabled: bool) {
        let temp = TempDir::new().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(GROUP_WRITABLE_MODE)).unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let mut config = RawConfig::default().into_config(false).unwrap();
        config.agent.features = if enabled {
            FeatureFlags::NONE.with(Feature::Serve)
        } else {
            FeatureFlags::NONE
        };
        let refused = NodeError::from(LinkStore::open(storage.persistent_path()).err().unwrap());
        assert!(matches!(refused, NodeError::Storage(_)));
        let mut warnings = Vec::new();

        let Embedded { process, tabs, .. } = start(
            &config,
            &login_placeholder_model().unwrap(),
            &storage,
            &[],
            &super::LinkState::default(),
            None,
            &mut warnings,
        );

        assert!(process.is_none());
        assert!(tabs.is_none());
        assert_eq!(
            warnings,
            if enabled {
                vec![format!("{LINKING_UNAVAILABLE}: {refused}")]
            } else {
                Vec::new()
            }
        );
        assert_eq!(
            fs::metadata(temp.path()).unwrap().permissions().mode() & MODE_MASK,
            GROUP_WRITABLE_MODE
        );
    }

    #[test_case(&[], &[LAUNCH] ; "unset_roots_are_the_launch_directory")]
    #[test_case(&[FIRST, SECOND], &[FIRST, SECOND] ; "configured_roots_stay_as_configured")]
    fn a_tui_shares_its_configured_roots_or_its_launch_directory(
        configured: &[&str],
        shared: &[&str],
    ) {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();

        assert_eq!(
            roots_or_launch_directory(&paths(configured), Path::new(LAUNCH)),
            paths(shared)
        );
    }

    #[test]
    fn the_host_runs_unlinked_while_serve_is_off() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let mut config = RawConfig::default().into_config(false).unwrap();
        config.agent.features = FeatureFlags::NONE;
        let mut warnings = Vec::new();

        let embedded = start(
            &config,
            &login_placeholder_model().unwrap(),
            &storage,
            &[HUB.to_owned()],
            &LinkState::default(),
            None,
            &mut warnings,
        );

        assert!(embedded.process.is_none(), "{UNLINKED}");
        assert!(embedded.tabs.is_none(), "{UNLINKED}");
        assert_eq!(warnings, [FeatureDisabled(Feature::Serve).to_string()]);
        assert_eq!(
            embedded.host.open_sessions().map(|open| open.len()),
            Some(0),
            "{HOST_ANSWERS}"
        );
    }
}
