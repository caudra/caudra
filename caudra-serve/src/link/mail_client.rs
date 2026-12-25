//! Clients of the hub that holds this machine's mail. `caudra message` sends
//! one command to the server of this machine while it runs and `[link]
//! mail_hub` names no other, else to the paired hub `mail_hub` names, or the
//! only one, over a link of its own that carries the command and closes. A
//! process that serves no hub keeps a [`MailLink`] that carries only mail,
//! while the link limits in force serve mail.

use std::future;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::peers::mail::{
    CommandAnswer, HUB_LOST, MailActor, MailCommand, MailError, MailFrame, read_frame, write_frame,
};
use caudra_agent::peers::setup::HubReach;
use caudra_agent::peers::{NO_HUB, NO_HUB_STATUS, PeerHost};
use caudra_config::{LinkConfig, LinkService};
use caudra_link::control::{Counter, Hello, MAIL_ACTOR_FEATURE, ProcessKind};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, LinkOptions, OpenHeader, Session,
};
use caudra_storage::id::{MailTokenId, SubscriptionId};
use caudra_storage::spaces::GENERAL;
use caudra_storage::{StateDir, try_serve_lock};
use http::{Method, StatusCode};
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::dial::{Backoff, Hub, HubEnd, LinkStore, Tried, dial, dial_paired};
#[cfg(unix)]
use super::headless::local_socket;
use super::headless::{NodeError, chosen};
use super::hello;
use super::limits::{LimitDefaults, NodeLimits, closed_policy};
use super::mail::{NO_WELCOME, attach_mail, mail_hub, mail_only_policy};
use super::policy::{LiveNodePolicy, PolicySnapshot};
use crate::ServeError;
use crate::client::Client;
use crate::instance::{ServeRecord, read_record, record_path};
use crate::mail_stream::{
    INVALID_FILTER, NOT_SUBSCRIBE_TOKEN, SUBSCRIPTION_NOT_FOUND, SUBSCRIPTION_PATH,
    SUBSCRIPTIONS_PATH, SubscriptionFilter, SubscriptionView, TOO_MANY_SUBSCRIPTIONS,
};
use crate::mail_tokens::{
    ChangeToken, CreateToken, CreatedToken, MailPause, PAUSE_PATH, RESUME_PATH, TokenView,
};

/// Longer than the hub's own forward deadline, so a send it forwards answers first.
const MAIL_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_ID: u64 = 1;
const FIRST_EPOCH: u64 = 1;
/// How long a process that serves no hub waits as it starts for its first
/// try at the hub that holds its mail, before it runs without one.
pub(super) const FIRST_TRY_WAIT: Duration = Duration::from_secs(1);
const MAIL_THREAD: &str = "caudra-mail";
const MAIL_WORKERS: usize = 1;
/// What a process that serves no hub takes where the link limits leave a
/// key unset. Only their services matter to it.
const MAIL_DEFAULTS: LimitDefaults = LimitDefaults {
    allow_new_sessions: false,
    roots: Vec::new(),
    replace_roots: false,
};
pub const NOT_THE_HUB: &str = "Ingress tokens live on the hub that takes the webhooks, and no Caudra server runs on this machine. Start caudra serve here, or run the command on the hub's machine";
pub const MAIL_OFF: &str = "The Caudra server of this machine routes no mail because its mail router did not start. Its output says why. Fix that, then restart it with caudra serve --replace";
pub const HUB_BEFORE_SPACES: &str = "The hub that holds this machine's mail runs an older Caudra that knows no spaces, so only sessions in General can use it. Update Caudra on the hub's machine and restart its server";
pub const NO_SUCH_TOKEN: &str =
    "The hub has no ingress token with that id. caudra message tokens list shows its tokens";
pub const NOT_A_SUBSCRIBE_TOKEN: &str = "Only a subscribe token holds subscriptions. Create one with caudra message tokens create --subscribe";
pub const SUBSCRIPTIONS_FULL: &str =
    "The token holds 4 subscriptions already. Remove one with caudra message subscriptions remove";
pub const NO_SUCH_SUBSCRIPTION: &str =
    "The token has no subscription with that id. caudra message subscriptions list shows them";
pub const BAD_FILTER: &str = "The hub refused the filter: name event kinds, topic patterns, and messaging names or agent ids";
/// What the CLI says for each reason the hub refuses a subscription change.
const SUBSCRIPTION_REFUSALS: [(&str, &str); 4] = [
    (NOT_SUBSCRIBE_TOKEN, NOT_A_SUBSCRIBE_TOKEN),
    (TOO_MANY_SUBSCRIPTIONS, SUBSCRIPTIONS_FULL),
    (SUBSCRIPTION_NOT_FOUND, NO_SUCH_SUBSCRIPTION),
    (INVALID_FILTER, BAD_FILTER),
];

/// Why a command reached no hub, or what failed on the way.
#[derive(Debug, thiserror::Error)]
pub enum MailHubError {
    #[error("{NO_HUB}")]
    NoHub,
    /// `[link] mail_hub` names no hub, or several hubs leave the choice open.
    #[error("{0}")]
    Unchosen(&'static str),
    #[error("could not reach hub {hub}: {source}")]
    Unreachable { hub: String, source: LinkError },
    #[error("the mail channel to hub {hub} failed: {source}")]
    Channel { hub: String, source: MailError },
    #[error("hub {0} did not answer within {MAIL_COMMAND_TIMEOUT:?}")]
    Silent(String),
    #[error("{NOT_THE_HUB}")]
    NotTheHub,
    #[error("{MAIL_OFF}")]
    MailOff,
    #[error("{HUB_BEFORE_SPACES}")]
    HubBeforeSpaces,
    #[error("{NO_SUCH_TOKEN}")]
    NoSuchToken,
    /// The hub refused a subscription change, for the reason it says.
    #[error("{0}")]
    Subscription(&'static str),
    #[error(transparent)]
    Node(#[from] NodeError),
    #[error(transparent)]
    Serve(ServeError),
}

impl From<ServeError> for MailHubError {
    fn from(error: ServeError) -> Self {
        match error {
            ServeError::Refused { status, .. } if status == StatusCode::SERVICE_UNAVAILABLE => {
                Self::MailOff
            }
            ServeError::Refused { status, .. } if status == StatusCode::NOT_FOUND => {
                Self::NoSuchToken
            }
            error => Self::Serve(error),
        }
    }
}

/// The server of `state_dir` while it runs and has published where.
pub(crate) fn local_hub(state_dir: &StateDir) -> Result<Option<ServeRecord>, ServeError> {
    if try_serve_lock(state_dir)?.is_some() {
        return Ok(None);
    }
    read_record(&record_path(state_dir))
}

/// The server of `state_dir`, which keeps the ingress tokens of its own
/// hub, while it runs.
fn token_hub(state_dir: &StateDir) -> Result<ServeRecord, MailHubError> {
    local_hub(state_dir)?.ok_or(MailHubError::NotTheHub)
}

/// The ingress tokens of the hub this machine's server runs, without their secrets.
pub fn mail_tokens(state_dir: &StateDir) -> Result<Vec<TokenView>, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.mail_tokens(&record, MAIL_COMMAND_TIMEOUT)?)
}

/// Creates an ingress token on this machine's hub, answering its secret once.
pub fn create_mail_token(
    state_dir: &StateDir,
    request: &CreateToken,
) -> Result<CreatedToken, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.create_mail_token(&record, request, MAIL_COMMAND_TIMEOUT)?)
}

pub fn change_mail_token(
    state_dir: &StateDir,
    id: &MailTokenId,
    change: &ChangeToken,
) -> Result<TokenView, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.change_mail_token(&record, id, change, MAIL_COMMAND_TIMEOUT)?)
}

pub fn revoke_mail_token(state_dir: &StateDir, id: &MailTokenId) -> Result<(), MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.revoke_mail_token(&record, id, MAIL_COMMAND_TIMEOUT)?)
}

/// The subscriptions of the subscribe token `token` on this machine's hub.
pub fn mail_subscriptions(
    state_dir: &StateDir,
    token: &MailTokenId,
) -> Result<Vec<SubscriptionView>, MailHubError> {
    let record = token_hub(state_dir)?;
    let path = SUBSCRIPTIONS_PATH.replace("{id}", &token.to_string());
    Client::new()?
        .json(
            &record,
            Method::GET,
            &path,
            None::<&()>,
            MAIL_COMMAND_TIMEOUT,
        )
        .map_err(subscription_refusal)
}

/// Opens a subscription for `token` that streams the events `filter`
/// selects from the newest on.
pub fn create_mail_subscription(
    state_dir: &StateDir,
    token: &MailTokenId,
    filter: &SubscriptionFilter,
) -> Result<SubscriptionView, MailHubError> {
    let record = token_hub(state_dir)?;
    let path = SUBSCRIPTIONS_PATH.replace("{id}", &token.to_string());
    Client::new()?
        .json(
            &record,
            Method::POST,
            &path,
            Some(filter),
            MAIL_COMMAND_TIMEOUT,
        )
        .map_err(subscription_refusal)
}

pub fn remove_mail_subscription(
    state_dir: &StateDir,
    token: &MailTokenId,
    id: &SubscriptionId,
) -> Result<(), MailHubError> {
    let record = token_hub(state_dir)?;
    let path = SUBSCRIPTION_PATH
        .replace("{id}", &token.to_string())
        .replace("{subscription}", &id.to_string());
    Client::new()?
        .send_empty(&record, Method::DELETE, &path, MAIL_COMMAND_TIMEOUT)
        .map_err(subscription_refusal)
}

fn subscription_refusal(error: ServeError) -> MailHubError {
    let refusal = match &error {
        ServeError::Refused { said, .. } => {
            serde_json::from_str::<Value>(said).ok().and_then(|said| {
                SUBSCRIPTION_REFUSALS
                    .iter()
                    .find(|(reason, _)| said["reason"] == *reason)
                    .map(|(_, message)| *message)
            })
        }
        _ => None,
    };
    refusal.map_or_else(|| error.into(), MailHubError::Subscription)
}

/// Pauses or resumes mail on the hub this machine's server runs.
pub fn pause_mail(state_dir: &StateDir, paused: bool) -> Result<MailPause, MailHubError> {
    let record = token_hub(state_dir)?;
    let path = if paused { PAUSE_PATH } else { RESUME_PATH };
    Ok(Client::new()?.json(
        &record,
        Method::POST,
        path,
        None::<&()>,
        MAIL_COMMAND_TIMEOUT,
    )?)
}

/// Sends `command` to the hub that holds this machine's mail, as `link`
/// chooses it, and answers what the hub said.
pub fn mail_command(
    state_dir: &StateDir,
    link: &LinkConfig,
    command: MailCommand,
) -> Result<CommandAnswer, MailHubError> {
    if link.mail_hub.is_none()
        && link.auto_local
        && let Some(record) = local_hub(state_dir)?
    {
        let client = Client::new()?;
        return local_command(command, |command| {
            client.mail_command(&record, command, MAIL_COMMAND_TIMEOUT)
        });
    }
    let store = Arc::new(LinkStore::open(state_dir.persistent_path()).map_err(NodeError::from)?);
    let hubs = chosen(&store, &link.hubs, false, state_dir)?;
    let (id, label) = match mail_hub(&hubs, link.mail_hub.as_deref(), false) {
        Ok(Some(Hub::Paired { id, label })) => (id.clone(), label.clone()),
        Ok(_) => return Err(MailHubError::NoHub),
        Err(reason) => return Err(MailHubError::Unchosen(reason)),
    };
    Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(ServeError::from)?
        .block_on(paired_command(store, &id, label, command))
}

/// What the server of this machine answers to `command` over `send`. One of a
/// build before spaces cannot read whose command it is, and runs nothing then.
fn local_command(
    command: MailCommand,
    send: impl Fn(&MailCommand) -> Result<CommandAnswer, ServeError>,
) -> Result<CommandAnswer, MailHubError> {
    match send(&command) {
        Err(ServeError::Refused { status, .. }) if status == StatusCode::UNPROCESSABLE_ENTITY => {
            Ok(send(&without_spaces(command)?)?)
        }
        answered => Ok(answered?),
    }
}

/// `command` as a hub of a build before spaces reads it. Everything such a hub
/// has is in General.
fn without_spaces(command: MailCommand) -> Result<MailCommand, MailHubError> {
    match command {
        MailCommand::As {
            actor: MailActor::Session { space, .. },
            ..
        } if space != GENERAL => Err(MailHubError::HubBeforeSpaces),
        MailCommand::As { request, .. } => Ok(*request),
        command => Ok(command),
    }
}

/// The hub that holds this machine's mail, as [`mail_command`] chooses it,
/// and the status it tells `actor`, or why none answered, for the setup check.
pub fn hub_reach(state_dir: &StateDir, link: &LinkConfig, actor: MailActor) -> HubReach {
    let local =
        link.mail_hub.is_none() && link.auto_local && matches!(local_hub(state_dir), Ok(Some(_)));
    let status = MailCommand::As {
        actor,
        request: Box::new(MailCommand::Status),
    };
    match mail_command(state_dir, link, status) {
        Ok(CommandAnswer::Status { status }) if local => HubReach::Local { status: *status },
        Ok(CommandAnswer::Status { status }) => HubReach::Paired { status: *status },
        Ok(_) => HubReach::Failed {
            reason: NO_HUB_STATUS.to_owned(),
        },
        Err(MailHubError::NoHub) => HubReach::Missing,
        Err(error) => HubReach::Failed {
            reason: error.to_string(),
        },
    }
}

async fn paired_command(
    store: Arc<LinkStore>,
    id: &str,
    label: String,
    command: MailCommand,
) -> Result<CommandAnswer, MailHubError> {
    let session = match dial_paired(&store, id).await.map_err(NodeError::from)? {
        Tried::Linked(linked) => linked.session,
        Tried::Ended(HubEnd::Revoked) => return Err(NodeError::RevokedHub(label).into()),
        Tried::Ended(HubEnd::Removed) => return Err(NodeError::RemovedHub(label).into()),
        Tried::Ended(_) => return Err(NodeError::NoSuchHub(label).into()),
        Tried::Unreachable(source) => {
            return Err(MailHubError::Unreachable { hub: label, source });
        }
    };
    let instance = random_id().map_err(|source| MailHubError::Unreachable {
        hub: label.clone(),
        source,
    })?;
    let options = mail_only_options(&store, instance, FIRST_EPOCH);
    command_over(session, options, label, command).await
}

/// Runs `command` on the hub `label` over the link `session` opens under
/// `options`, and closes it.
pub(super) async fn command_over(
    session: Session,
    options: LinkOptions,
    label: String,
    command: MailCommand,
) -> Result<CommandAnswer, MailHubError> {
    let unreachable = |source| MailHubError::Unreachable {
        hub: label.clone(),
        source,
    };
    let controller = options.hello.instance.to_string();
    let (link, driver) = Link::start(session, options).map_err(unreachable)?;
    let driven = tokio::spawn(driver);
    let answered = time::timeout(MAIL_COMMAND_TIMEOUT, async {
        let hub = link.ready().await.map_err(unreachable)?.peer;
        let command = if hub.features.contains(MAIL_ACTOR_FEATURE) {
            command
        } else {
            without_spaces(command)?
        };
        let header = OpenHeader::new(
            ChannelKind::Mail,
            random_id().map_err(unreachable)?.to_string(),
            controller,
        );
        let mut channel = link.open(header).await.map_err(unreachable)?;
        ask(&mut channel, command)
            .await
            .map_err(|source| MailHubError::Channel {
                hub: label.clone(),
                source,
            })
    })
    .await;
    link.close(CloseCode::Normal);
    let _ = driven.await;
    answered.unwrap_or_else(|_| Err(MailHubError::Silent(label.clone())))
}

/// What a link that carries only mail says and takes: its hello lists the
/// mail service alone, and it takes no channel the hub opens.
pub(super) fn mail_only_options(store: &LinkStore, instance: Locator, epoch: u64) -> LinkOptions {
    LinkOptions {
        addresses: Vec::new(),
        hello: Hello {
            policy: mail_only_policy(),
            ..hello(store.identity().public(), instance, ProcessKind::Headless)
        },
        link_epoch: Counter(epoch),
        authorize: Arc::new(|_| Err(LinkError::Closed(CloseCode::PolicyDenied))),
    }
}

/// The link a process that serves no hub keeps to the hub that holds this
/// machine's mail: `--print`, SDK sessions, `caudra acp`, and a TUI that does
/// not link. It carries only the mail channel, and dials again with backoff
/// while it lives, so a hub that starts later takes the process's mail from
/// then on. It follows the link limits in force: it closes the channel once
/// they leave out mail, or do not read, and dials again once they serve it.
/// Dropping it ends the link.
pub struct MailLink {
    runtime: Option<Runtime>,
    policy: LiveNodePolicy,
}

impl MailLink {
    /// A session holder belongs to this server. Never select a paired hub,
    /// even if Serve is down when the holder starts.
    #[cfg(unix)]
    pub fn for_session_holder(state_dir: &StateDir, host: &PeerHost) -> Option<Self> {
        let started = Instant::now();
        let store = LinkStore::open(state_dir.persistent_path())
            .inspect_err(|error| tracing::warn!(%error, "messaging could not open the link store"))
            .ok()?;
        let hub = Hub::Local(local_socket(state_dir));
        Self::connect(Arc::new(store), hub, host, started)
    }

    /// Links `host` to the hub that holds this machine's mail, as `link`
    /// chooses it, and waits at most [`FIRST_TRY_WAIT`] for the first try.
    /// `None`, logged, while no hub holds the mail.
    pub fn start(state_dir: &StateDir, link: &LinkConfig, host: &PeerHost) -> Option<Self> {
        let started = Instant::now();
        let (store, hub) = match held_by(state_dir, link) {
            Ok(Some(held)) => held,
            Ok(None) => {
                tracing::info!("messaging has no hub to link to");
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "messaging has no hub");
                return None;
            }
        };
        Self::connect(store, hub, host, started)
    }

    fn connect(store: Arc<LinkStore>, hub: Hub, host: &PeerHost, started: Instant) -> Option<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(MAIL_WORKERS)
            .thread_name(MAIL_THREAD)
            .enable_all()
            .build()
            .map_err(LinkError::from)
            .and_then(|runtime| Ok((runtime, random_id()?)));
        let (runtime, instance) = match runtime {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%hub, %error, "messaging could not start its link");
                return None;
            }
        };
        let policy = mail_policy(&store);
        match store.limits() {
            Ok(limits) => {
                let limits = NodeLimits::new(
                    limits,
                    store.managers(),
                    MAIL_DEFAULTS,
                    policy.clone(),
                    store.pins_path(),
                );
                runtime.spawn(limits.follow(CancellationToken::new()));
            }
            Err(error) => {
                tracing::warn!(%hub, %error, "messaging could not follow the link limits");
                return None;
            }
        }
        let (tried, first_try) = flume::bounded(1);
        runtime.spawn(keep_mail(
            store,
            hub.clone(),
            host.clone(),
            instance,
            tried,
            policy.subscribe(),
        ));
        let linked = first_try.recv_timeout(FIRST_TRY_WAIT).unwrap_or(false);
        tracing::info!(
            %hub,
            linked,
            waited_ms = started.elapsed().as_millis() as u64,
            "messaging links to its hub"
        );
        Some(Self {
            runtime: Some(runtime),
            policy,
        })
    }

    /// Closes the link and keeps it closed while `enabled` is false, as
    /// `/link off` does in a TUI whose mail goes over this link, and links
    /// again once it is true.
    pub fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        self.policy.set_enabled(enabled)
    }
}

impl Drop for MailLink {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// The policy of the limits in force for a process that serves no hub, the
/// closed one while they do not read.
fn mail_policy(store: &LinkStore) -> LiveNodePolicy {
    LiveNodePolicy::new(store.node_policy(&MAIL_DEFAULTS).unwrap_or_else(|error| {
        tracing::warn!(%error, "the link limits did not read, so messaging waits until they do");
        closed_policy()
    }))
}

/// This machine's link key and the hub that holds its mail, as `link`
/// chooses it: `None` while no hub holds it. The server of this machine
/// holds it only while it runs, or while no paired hub could.
fn held_by(
    state_dir: &StateDir,
    link: &LinkConfig,
) -> Result<Option<(Arc<LinkStore>, Hub)>, MailHubError> {
    let store = LinkStore::open(state_dir.persistent_path()).map_err(NodeError::from)?;
    let hubs = chosen(&store, &link.hubs, link.auto_local, state_dir)?;
    let local_runs = link.auto_local && matches!(local_hub(state_dir), Ok(Some(_)));
    let hub = mail_hub(&hubs, link.mail_hub.as_deref(), local_runs)
        .map_err(MailHubError::Unchosen)?
        .cloned();
    Ok(hub.map(|hub| (Arc::new(store), hub)))
}

/// Keeps `host`'s mail on a link to `hub` as process `instance` until the
/// runtime stops or the hub's pin goes, dialing again with backoff whenever
/// a try fails or the link ends, and only while `policy` serves mail. Tells
/// `tried` whether the first try attached the host.
async fn keep_mail(
    store: Arc<LinkStore>,
    hub: Hub,
    host: PeerHost,
    instance: Locator,
    tried: flume::Sender<bool>,
    mut policy: watch::Receiver<Arc<PolicySnapshot>>,
) {
    let mut backoff = Backoff::default();
    let mut epoch = 0;
    loop {
        if !serves_mail(&mut policy) {
            let _ = tried.try_send(false);
            until_mail(&mut policy, true).await;
            continue;
        }
        match dial(&store, &hub).await {
            Ok(Tried::Linked(linked)) => {
                epoch += 1;
                let options = mail_only_options(&store, instance.clone(), epoch);
                if carry_mail(linked.session, options, &host, &tried, &mut policy).await {
                    backoff = Backoff::default();
                }
            }
            Ok(Tried::Ended(end)) => {
                tracing::warn!(%hub, ?end, "messaging lost its hub");
                return;
            }
            Ok(Tried::Unreachable(error)) => {
                tracing::debug!(%hub, %error, "messaging could not reach its hub");
            }
            Err(error) => {
                tracing::warn!(%hub, %error, "messaging could not read this machine's link key");
                return;
            }
        }
        let _ = tried.try_send(false);
        time::sleep(backoff.next_wait()).await;
    }
}

/// Carries `host`'s mail over a link `session` opened, under `options`,
/// until it ends or `policy` leaves out mail. Tells `tried`, and answers,
/// whether the hub welcomed the mail channel.
async fn carry_mail(
    session: Session,
    options: LinkOptions,
    host: &PeerHost,
    tried: &flume::Sender<bool>,
    policy: &mut watch::Receiver<Arc<PolicySnapshot>>,
) -> bool {
    let controller = options.hello.instance.to_string();
    let (link, driver) = match Link::start(session, options) {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!(%error, "a mail link did not start");
            return false;
        }
    };
    let driven = tokio::spawn(driver);
    let carrying = attach_mail(&link, host, controller, None)
        .await
        .inspect_err(|error| tracing::warn!(%error, "messaging did not attach to its hub"))
        .ok();
    let attached = carrying.is_some();
    let _ = tried.try_send(attached);
    if let Some(carrying) = carrying {
        let mut control = link.control();
        tokio::select! {
            () = carrying => {}
            () = async { while control.recv().await.is_ok() {} } => {}
            () = until_mail(policy, false) => {
                tracing::info!("the link limits leave out mail, so messaging closed its link");
            }
        }
    }
    link.close(CloseCode::Normal);
    let _ = driven.await;
    attached
}

/// Whether `policy` is on and serves mail.
fn serves_mail(policy: &mut watch::Receiver<Arc<PolicySnapshot>>) -> bool {
    let snapshot = policy.borrow_and_update();
    snapshot.enabled && snapshot.policy.services.contains(&LinkService::Mail)
}

/// Returns once `policy` serves mail as `served` says.
async fn until_mail(policy: &mut watch::Receiver<Arc<PolicySnapshot>>, served: bool) {
    while serves_mail(policy) != served {
        if policy.changed().await.is_err() {
            future::pending::<()>().await;
        }
    }
}

/// Says a client's hello on `channel`, sends `command` once welcomed, and
/// answers the hub's answer to it.
async fn ask(channel: &mut Channel, command: MailCommand) -> Result<CommandAnswer, MailError> {
    let hello =
        MailFrame::client_hello().map_err(|reason| MailError::Io(io::Error::other(reason)))?;
    write_frame(channel, &hello).await?;
    let Some(MailFrame::Welcome { .. }) = read_frame(channel).await? else {
        return Err(MailError::Protocol(NO_WELCOME));
    };
    write_frame(
        channel,
        &MailFrame::Command {
            id: COMMAND_ID,
            command: Box::new(command),
        },
    )
    .await?;
    loop {
        match read_frame(channel).await? {
            Some(MailFrame::Answer { id, answer }) if id == COMMAND_ID => return Ok(*answer),
            Some(_) => {}
            None => return Err(MailError::Protocol(HUB_LOST)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process;

    use caudra_agent::peers::NO_HUB;
    use caudra_agent::peers::mail::{CommandAnswer, LogChannel, MailActor, MailCommand};
    use caudra_config::LinkConfig;
    use caudra_link::{HubPin, HubTrust, NodeIdentity, TrustState};
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SpaceId};
    use caudra_storage::spaces::GENERAL;
    use http::StatusCode;
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(unix)]
    use super::held_by;
    use super::{HUB_BEFORE_SPACES, MailHubError, local_command, mail_command};
    use crate::ServeError;
    #[cfg(unix)]
    use crate::link::dial::Hub;
    use crate::link::mail::{MAIL_HUB_AMBIGUOUS, MAIL_HUB_UNKNOWN};
    use crate::test_server::private_dir;

    const FIRST_HUB: &str = "first";
    const SECOND_HUB: &str = "second";
    const UNKNOWN_HUB: &str = "unknown";
    const HUB_URL: &str = "ws://127.0.0.1:9/link";
    #[cfg(unix)]
    const LOCAL_HUB: &str = "the server of this machine";
    #[cfg(unix)]
    const NODE_NEVER_HOLDS_MAIL: &str = "the node of this state held the mail";

    fn pin(label: &str) -> HubPin {
        let identity = NodeIdentity::generate().unwrap();
        HubPin {
            id: identity.public().node_id().to_string(),
            identity: identity.public().clone(),
            label: label.to_owned(),
            url: HUB_URL.to_owned(),
            url_kind: Default::default(),
            addresses: Vec::new(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Default::default(),
        }
    }

    fn paired(labels: &[&str]) -> TempDir {
        let temp = private_dir();
        let trust = HubTrust::open(temp.path()).unwrap();
        for label in labels {
            trust.save(&pin(label)).unwrap();
        }
        temp
    }

    #[cfg(unix)]
    fn named(hub: Hub) -> String {
        match hub {
            Hub::Paired { label, .. } => label,
            Hub::Local(_) => LOCAL_HUB.to_owned(),
            Hub::Node(_) => unreachable!("{NODE_NEVER_HOLDS_MAIL}"),
        }
    }

    #[cfg(unix)]
    #[test_case(&[], false, None, Ok(None); "nothing_paired")]
    #[test_case(&[], true, None, Ok(Some(LOCAL_HUB)); "the_local_server")]
    #[test_case(&[FIRST_HUB], true, None, Ok(Some(FIRST_HUB)); "a_paired_hub_before_a_local_server_that_does_not_run")]
    #[test_case(&[FIRST_HUB, SECOND_HUB], true, None, Err(MAIL_HUB_AMBIGUOUS); "several_paired_hubs_and_a_local_server_that_does_not_run")]
    #[test_case(&[FIRST_HUB], false, None, Ok(Some(FIRST_HUB)); "the_only_paired_hub")]
    #[test_case(&[FIRST_HUB, SECOND_HUB], true, Some(SECOND_HUB), Ok(Some(SECOND_HUB)); "the_named_hub")]
    #[test_case(&[FIRST_HUB, SECOND_HUB], false, None, Err(MAIL_HUB_AMBIGUOUS); "several_paired_hubs")]
    #[test_case(&[FIRST_HUB], false, Some(UNKNOWN_HUB), Err(MAIL_HUB_UNKNOWN); "an_unknown_name")]
    fn mail_is_held_by_the_hub_messaging_chooses(
        labels: &[&str],
        auto_local: bool,
        mail_hub: Option<&str>,
        expected: Result<Option<&str>, &str>,
    ) {
        let temp = paired(labels);
        let link = LinkConfig {
            auto_local,
            mail_hub: mail_hub.map(str::to_owned),
            ..LinkConfig::default()
        };

        let held = held_by(&StateDir::from_path(temp.path().to_owned()), &link);

        assert_eq!(
            held.map(|held| held.map(|(_, hub)| named(hub)))
                .map_err(|error| error.to_string()),
            expected
                .map(|hub| hub.map(str::to_owned))
                .map_err(str::to_owned)
        );
    }

    fn session_in(space: SpaceId) -> MailActor {
        MailActor::Session {
            session: SessionId::generate(),
            space,
        }
    }

    /// What the server of a build before spaces answers.
    fn answered_before_spaces(command: &MailCommand) -> Result<CommandAnswer, ServeError> {
        match command {
            MailCommand::As { .. } => Err(ServeError::Refused {
                pid: process::id(),
                status: StatusCode::UNPROCESSABLE_ENTITY,
                said: String::new(),
            }),
            _ => Ok(CommandAnswer::Deleted),
        }
    }

    #[test_case(MailActor::Owner, None; "the_owner")]
    #[test_case(session_in(GENERAL), None; "a_session_in_general")]
    #[test_case(session_in(SpaceId::generate()), Some(HUB_BEFORE_SPACES); "a_session_of_another_space")]
    fn a_server_before_spaces_serves_only_what_is_in_general(
        actor: MailActor,
        refused: Option<&str>,
    ) {
        let command = MailCommand::As {
            actor,
            request: Box::new(MailCommand::Status),
        };

        let answer = local_command(command, answered_before_spaces);

        assert_eq!(
            answer.map_err(|error| error.to_string()),
            refused.map_or(Ok(CommandAnswer::Deleted), |why| Err(why.to_owned()))
        );
    }

    #[test_case(&[], None, NO_HUB; "no_hub")]
    #[test_case(&[FIRST_HUB, SECOND_HUB], None, MAIL_HUB_AMBIGUOUS; "several_hubs")]
    #[test_case(&[FIRST_HUB], Some(UNKNOWN_HUB), MAIL_HUB_UNKNOWN; "an_unknown_name")]
    fn a_command_without_one_hub_to_hold_the_mail_is_refused(
        hubs: &[&str],
        named: Option<&str>,
        expected: &str,
    ) {
        let temp = paired(hubs);
        let link = LinkConfig {
            mail_hub: named.map(str::to_owned),
            ..LinkConfig::default()
        };
        let command = MailCommand::Log {
            channel: LogChannel::All,
            limit: 1,
        };

        let refused = mail_command(&StateDir::from_path(temp.path().to_owned()), &link, command);

        assert!(
            matches!(
                &refused,
                Err(MailHubError::NoHub | MailHubError::Unchosen(_))
            ),
            "{refused:?}"
        );
        assert_eq!(refused.unwrap_err().to_string(), expected);
    }
}
