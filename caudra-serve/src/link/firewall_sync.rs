//! The hub firewall profiles a managed node holds, kept in step with the hub that manages it. A
//! node opens one `firewall` channel to that hub alone, while the hub offers the `firewall`
//! feature, and closes it once another hub manages it or none does. The hub sends the whole set
//! of profiles the node holds, again each time it changes; the node brings its copies to that
//! set, applying a changed one to the computers that follow it, and says how each went, which
//! the hub keeps as the holder's status. The hub's own machine takes its set in the hub's
//! process. A node whose sync failed for a cause that can pass applies the set again a while
//! later.
//!
//! Once its hub no longer manages it, as after a hand-over, a removal or a revocation, the node
//! detaches that hub's copies, which keep their rules. A link that only dropped changes
//! nothing.

use std::collections::HashSet;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_computer::registry::{HubProfile, MirrorOutcome, MirrorReport, UnreadHubProfile};
use caudra_link::control::{Control, FIREWALL_FEATURE};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, Management, OpenHeader, Responder,
};
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::time;

use super::dial::LinkStore;
use super::hub_firewall::{HolderReports, HubFirewallStore, MAX_PROFILES};
use super::hub_provider_accounts::managed_in;
use super::library_sync::{close_broken, enrolled};
use super::{LinkHub, NodeKind, blocking};
use crate::computers::ComputerService;
use crate::manage::Managers;
use crate::node::SELF_NODE;

/// What a `firewall` channel's frames speak, which the node's hello names. The hub closes a
/// channel whose hello names another.
pub(crate) const FIREWALL_SYNC_VERSION: u64 = 1;
/// The most bytes one frame carries, enough for [`MAX_PROFILES`] profiles of the most rules.
pub(super) const MAX_FIREWALL_FRAME: usize = 8 * 1024 * 1024;
/// How long a node whose copies failed waits before it applies the set again.
const RETRY_FAILED: Duration = Duration::from_secs(60);
/// How long a node waits before it opens a channel again after one ended or the hub refused
/// it, doubling up to [`REOPEN_MAX`].
const REOPEN_FIRST: Duration = Duration::from_secs(1);
const REOPEN_MAX: Duration = Duration::from_secs(60);
/// How many frames one side holds of the other before it reads on.
const FRAME_BACKLOG: usize = 4;
const LENGTH_BYTES: usize = 4;
/// The tenure the hub's own machine holds its profiles in.
const OWN_TENURE: &str = "";
const SHARES_STATE: &str =
    "a process sharing the hub's state holds the hub's own firewall profiles";
const NOT_MANAGED: &str = "the hub does not manage the node";
const OPEN_ALREADY: &str = "another process of the node syncs its firewall profiles";
const NO_HELLO: &str = "the firewall channel did not open with a hello";
const OTHER_VERSION: &str = "the node speaks another version of firewall sync";
const OUT_OF_TURN: &str = "a firewall frame came out of turn";
const OTHER_HUB: &str = "the profiles name another hub";
const TOO_MANY: &str = "the hub sent more firewall profiles than a node takes";
const NOT_SENT: &str = "the node reported a profile it was not sent";
const CLOSED_INSIDE: &str = "the firewall channel closed inside a frame";
const UNNAMED_PROFILE: &str = "the hub sent a firewall profile without an id and revision";
const UPDATE_TO_READ: &str = "Update Caudra on this machine to read it";
const ID_FIELD: &str = "id";
const REVISION_FIELD: &str = "revision";

/// One frame of a `firewall` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FirewallFrame {
    /// Node, first: the version of firewall sync it speaks.
    Hello { v: u64 },
    /// Hub: set `seq`, every profile the node holds now.
    Profiles {
        seq: u64,
        hub: String,
        profiles: Vec<Lenient<HubProfile>>,
    },
    /// Node: what it made of each profile of set `seq`.
    Report {
        seq: u64,
        reports: Vec<Lenient<MirrorReport>>,
    },
}

/// One item of a frame's list, read on its own, so an item that names a field this build does
/// not know spoils only itself, not the frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Lenient<T> {
    Read(T),
    Unread(Value),
}

/// The profiles a set holds that this build reads, and those it does not, by the id and
/// revision the hub gave each. A profile without them breaks the protocol, as the node cannot
/// tell which copy keeps its rules.
fn sorted(
    offered: Vec<Lenient<HubProfile>>,
) -> Result<(Vec<HubProfile>, Vec<UnreadHubProfile>), SyncError> {
    let mut profiles = Vec::new();
    let mut unread = Vec::new();
    for profile in offered {
        match profile {
            Lenient::Read(profile) => profiles.push(profile),
            Lenient::Unread(value) => {
                let id = value
                    .get(ID_FIELD)
                    .and_then(|id| serde_json::from_value(id.clone()).ok());
                let revision = value.get(REVISION_FIELD).and_then(Value::as_u64);
                let (Some(id), Some(revision)) = (id, revision) else {
                    return Err(SyncError::Protocol(UNNAMED_PROFILE));
                };
                let error = serde_json::from_value::<HubProfile>(value)
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_default();
                unread.push(UnreadHubProfile {
                    id,
                    revision,
                    reason: format!("{error}. {UPDATE_TO_READ}"),
                });
            }
        }
    }
    Ok((profiles, unread))
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SyncError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("firewall frame is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("firewall frame of {0} bytes is empty or too large")]
    Length(usize),
    #[error("{0}")]
    Protocol(&'static str),
    #[error("the hub's firewall profiles did not read: {0}")]
    Hub(String),
}

impl From<LinkError> for SyncError {
    fn from(error: LinkError) -> Self {
        Self::Io(io::Error::other(error))
    }
}

impl SyncError {
    fn broke_protocol(&self) -> bool {
        matches!(self, Self::Json(_) | Self::Length(_) | Self::Protocol(_))
    }
}

/// Reads the next frame, `None` once the channel ends.
pub(super) async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<FirewallFrame>, SyncError> {
    let mut length = [0; LENGTH_BYTES];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FIREWALL_FRAME {
        return Err(SyncError::Length(length));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.map_err(|error| {
        if error.kind() == ErrorKind::UnexpectedEof {
            SyncError::Protocol(CLOSED_INSIDE)
        } else {
            error.into()
        }
    })?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Writes `frame`, refused before anything is written when it is over [`MAX_FIREWALL_FRAME`].
pub(super) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &FirewallFrame,
) -> Result<(), SyncError> {
    let body = serde_json::to_vec(frame)?;
    let length = u32::try_from(body.len())
        .ok()
        .filter(|length| *length as usize <= MAX_FIREWALL_FRAME)
        .ok_or(SyncError::Length(body.len()))?;
    let mut framed = Vec::with_capacity(LENGTH_BYTES + body.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(&body);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// The frames `reader` reads, each as it arrives, ending after the first error, and what reads
/// them, which never resolves.
fn incoming<T>(
    mut reader: impl AsyncRead + Unpin,
) -> (
    mpsc::Receiver<Result<FirewallFrame, SyncError>>,
    impl Future<Output = T>,
) {
    let (sender, frames) = mpsc::channel(FRAME_BACKLOG);
    let reading = async move {
        while let Some(read) = read_frame(&mut reader).await.transpose() {
            let last = read.is_err();
            if sender.send(read).await.is_err() || last {
                break;
            }
        }
        drop(sender);
        future::pending().await
    };
    (frames, reading)
}

/// Whether a copy of the set failed for a cause that can pass, which applies it again a while
/// later.
fn retrying(reports: &[MirrorReport]) -> bool {
    reports
        .iter()
        .any(|report| matches!(report.outcome, MirrorOutcome::Failed { retrying: true, .. }))
}

fn failed(reports: &[MirrorReport]) -> bool {
    reports
        .iter()
        .any(|report| matches!(report.outcome, MirrorOutcome::Failed { .. }))
}

/// The hub's firewall profiles, the firewall channels open now, and what wakes each to send
/// its node the set it holds.
pub(crate) struct HubFirewall {
    pub store: HubFirewallStore,
    pub reports: HolderReports,
    syncing: Mutex<HashSet<String>>,
    changed: watch::Sender<u64>,
}

impl HubFirewall {
    pub(super) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        Ok(Self {
            store: HubFirewallStore::open(serve_directory)?,
            reports: HolderReports::default(),
            syncing: Mutex::default(),
            changed: watch::Sender::new(0),
        })
    }

    fn syncing(&self) -> MutexGuard<'_, HashSet<String>> {
        self.syncing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The nodes whose sync runs now, the hub's own machine among them while it takes its set.
    pub(super) fn syncing_now(&self) -> HashSet<String> {
        self.syncing().clone()
    }
}

/// Node `node`'s one firewall channel, which the hub refuses another while it is held.
struct Syncing {
    links: Arc<LinkHub>,
    node: String,
}

impl Drop for Syncing {
    fn drop(&mut self) {
        self.links.firewall().syncing().remove(&self.node);
    }
}

impl LinkHub {
    pub(crate) fn firewall(&self) -> &HubFirewall {
        &self.firewall
    }

    /// Wakes each firewall sync to send its holder the set it holds now.
    pub(crate) fn firewall_changed(&self) {
        self.firewall
            .changed
            .send_modify(|generation| *generation += 1);
    }

    /// Serves a `firewall` channel node `id` opened, unless the node is this machine, the hub
    /// does not manage it, or another of its processes syncs already.
    pub(super) async fn open_firewall(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        responder: Responder,
        control: Control,
    ) {
        let syncing = match self.admit_firewall(&id, kind) {
            Ok(syncing) => syncing,
            Err(reason) => {
                tracing::debug!(node = %id, %reason, "refused a firewall channel");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        match responder.accept().await {
            Ok(channel) => serve_firewall(&syncing, channel, control).await,
            Err(error) => tracing::debug!(node = %id, %error, "a firewall channel did not open"),
        }
    }

    fn admit_firewall(self: &Arc<Self>, id: &str, kind: NodeKind) -> Result<Syncing, &'static str> {
        if kind == NodeKind::Local {
            return Err(SHARES_STATE);
        }
        let managed = self
            .linked()
            .get(id)
            .is_some_and(|node| node.management == Management::Managing);
        if !managed {
            return Err(NOT_MANAGED);
        }
        if !self.firewall.syncing().insert(id.to_owned()) {
            return Err(OPEN_ALREADY);
        }
        Ok(Syncing {
            links: Arc::clone(self),
            node: id.to_owned(),
        })
    }

    /// Whether node `id` has its firewall channel open.
    #[cfg(test)]
    pub(crate) fn syncs_firewall(&self, id: &str) -> bool {
        self.firewall.syncing().contains(id)
    }
}

/// The tenure the hub manages `node` in, `""` for its own machine, and every profile the node
/// holds: those it was given in that tenure and those for all nodes. `None` once the hub does
/// not manage it.
pub(super) fn node_profiles(
    links: &LinkHub,
    node: &str,
) -> Result<Option<(String, Vec<HubProfile>)>, String> {
    let tenure = match node == SELF_NODE {
        true => None,
        false => match managed_in(links, node).map_err(|error| error.to_string())? {
            Some(tenure) => Some(tenure),
            None => return Ok(None),
        },
    };
    let held = links
        .hub_provider_accounts
        .firewall(node, tenure.as_ref())
        .map_err(|error| error.to_string())?;
    let stored = links
        .firewall
        .store
        .read()
        .map_err(|error| error.to_string())?;
    let profiles = stored
        .profiles
        .iter()
        .filter(|profile| profile.all_nodes || held.contains(&profile.id.to_string()))
        .map(|profile| profile.wire(node))
        .collect();
    let tenure = tenure.map_or_else(|| OWN_TENURE.to_owned(), |tenure| tenure.to_string());
    Ok(Some((tenure, profiles)))
}

async fn serve_firewall(syncing: &Syncing, channel: Channel, control: Control) {
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut hub = HubChannel {
        links: Arc::clone(&syncing.links),
        node: syncing.node.clone(),
        seq: 0,
        sent: None,
    };
    let served = future::or(reading, hub.serve(frames, &mut writer)).await;
    match served {
        Err(error) if error.broke_protocol() => {
            tracing::warn!(node = %syncing.node, %error, "closed a firewall channel that broke its protocol");
            close_broken(&control, id);
        }
        ended => {
            let _ = writer.close().await;
            if let Err(error) = ended {
                tracing::debug!(node = %syncing.node, %error, "a firewall channel ended");
            }
        }
    }
}

/// The set sent last, and the tenure it was sent in.
struct Sent {
    tenure: String,
    profiles: Vec<HubProfile>,
}

/// The hub's end of one node's firewall channel.
struct HubChannel {
    links: Arc<LinkHub>,
    node: String,
    seq: u64,
    sent: Option<Sent>,
}

impl HubChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<FirewallFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let mut changes = self.links.firewall.changed.subscribe();
        let Some(FirewallFrame::Hello { v }) = frames.recv().await.transpose()? else {
            return Err(SyncError::Protocol(NO_HELLO));
        };
        if v != FIREWALL_SYNC_VERSION {
            return Err(SyncError::Protocol(OTHER_VERSION));
        }
        changes.borrow_and_update();
        if !self.push(writer).await? {
            return Ok(());
        }
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?).await?,
                    None => return Ok(()),
                },
                changed = changes.changed() => {
                    if changed.is_err() || !self.push(writer).await? {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Sends the set the node holds now, unless it was sent last. False once the hub no longer
    /// manages the node, which ends the channel.
    async fn push(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<bool, SyncError> {
        let (links, node) = (Arc::clone(&self.links), self.node.clone());
        let Some((tenure, profiles)) = blocking(move || node_profiles(&links, &node))
            .await?
            .map_err(SyncError::Hub)?
        else {
            tracing::debug!(node = %self.node, "ended a firewall channel: the hub no longer manages the node");
            return Ok(false);
        };
        if self
            .sent
            .as_ref()
            .is_some_and(|sent| sent.tenure == tenure && sent.profiles == profiles)
        {
            return Ok(true);
        }
        self.seq += 1;
        let frame = FirewallFrame::Profiles {
            seq: self.seq,
            hub: self.links.own_id().to_string(),
            profiles: profiles.iter().cloned().map(Lenient::Read).collect(),
        };
        write_frame(writer, &frame).await?;
        tracing::debug!(node = %self.node, seq = self.seq, profiles = profiles.len(), "sent a node its firewall profiles");
        self.sent = Some(Sent { tenure, profiles });
        Ok(true)
    }

    /// Keeps what the node said of the set sent last, but what this build does not read. A
    /// report of an older set is stale, and one of a later set, or of a profile the set did not
    /// name, breaks the protocol.
    async fn receive(&mut self, frame: FirewallFrame) -> Result<(), SyncError> {
        let FirewallFrame::Report { seq, reports } = frame else {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        };
        let reports: Vec<MirrorReport> = reports
            .into_iter()
            .filter_map(|report| match report {
                Lenient::Read(report) => Some(report),
                Lenient::Unread(report) => {
                    tracing::debug!(node = %self.node, seq, %report, "dropped a firewall report this build does not read");
                    None
                }
            })
            .collect();
        let Some(sent) = self.sent.as_ref().filter(|_| seq <= self.seq) else {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        };
        if seq != self.seq {
            return Ok(());
        }
        let named = |report: &MirrorReport| {
            sent.profiles
                .iter()
                .any(|profile| profile.id == report.id && profile.revision == report.revision)
        };
        if !reports.iter().all(named) {
            return Err(SyncError::Protocol(NOT_SENT));
        }
        match failed(&reports) {
            true => {
                tracing::warn!(node = %self.node, seq, ?reports, "a node could not take every firewall profile it was given")
            }
            false => {
                tracing::info!(node = %self.node, seq, profiles = reports.len(), "a node holds the firewall profiles it was given")
            }
        }
        self.links
            .firewall
            .reports
            .note(&self.node, &sent.tenure, reports);
        Ok(())
    }
}

/// Brings this machine's copies of hub `hub`'s profiles, while it manages the machine in
/// `tenure`, to `profiles`, keeping those of the profiles `unread`, in a task of its own that a
/// closed channel does not cut short, and answers what it made of each: each failed for the
/// reason its computers could not be read.
async fn mirror(
    computers: &Arc<ComputerService>,
    hub: &str,
    tenure: &str,
    profiles: Vec<HubProfile>,
    unread: Vec<UnreadHubProfile>,
) -> Vec<MirrorReport> {
    let asked: Vec<_> = profiles
        .iter()
        .map(|profile| (profile.id, profile.revision))
        .chain(unread.iter().map(|profile| (profile.id, profile.revision)))
        .collect();
    let (computers, from, during) = (Arc::clone(computers), hub.to_owned(), tenure.to_owned());
    let synced = tokio::spawn(async move {
        computers
            .sync_hub_profiles(&from, &during, profiles, unread)
            .await
    })
    .await;
    let reason = match synced {
        Ok(Ok(reports)) => return reports,
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(%hub, %reason, "could not bring the hub's firewall profiles to this machine");
    asked
        .into_iter()
        .map(|(id, revision)| MirrorReport {
            id,
            revision,
            outcome: MirrorOutcome::Failed {
                reason: reason.clone(),
                retrying: true,
            },
        })
        .collect()
}

/// Brings the hub's own machine's copies to the profiles the hub holds itself, each time they
/// change, again a while after a sync failed, and keeps what it made of them as the hub's own
/// status. Never resolves.
pub(crate) async fn keep_own_firewalls(links: Arc<LinkHub>, computers: Arc<ComputerService>) {
    links.firewall.syncing().insert(SELF_NODE.to_owned());
    let mut changes = links.firewall.changed.subscribe();
    let own = links.own_id().to_string();
    let mut sent = None;
    let mut failing = false;
    loop {
        changes.borrow_and_update();
        let reading = Arc::clone(&links);
        match blocking(move || node_profiles(&reading, SELF_NODE)).await {
            Ok(Ok(Some((tenure, profiles)))) if failing || sent.as_ref() != Some(&profiles) => {
                let reports = mirror(&computers, &own, &tenure, profiles.clone(), Vec::new()).await;
                failing = retrying(&reports);
                sent = Some(profiles);
                links.firewall.reports.note(SELF_NODE, &tenure, reports);
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "could not read the firewall profiles the hub holds itself");
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the firewall profiles the hub holds itself");
            }
        }
        tokio::select! {
            changed = changes.changed() => if changed.is_err() { break },
            () = time::sleep(RETRY_FAILED), if failing => {}
        }
    }
    future::pending().await
}

/// Detaches every copy of a hub but those of the hub that manages this node, in the tenure it
/// does, and those of this machine's own hub, and answers that hub and tenure.
async fn settle_firewalls(
    store: &Arc<LinkStore>,
    computers: &Arc<ComputerService>,
) -> Option<(String, Locator)> {
    let (store, computers) = (Arc::clone(store), Arc::clone(computers));
    let settled = blocking(move || {
        let managing = store
            .managers()
            .managing()
            .map_err(|error| error.to_string())?
            .map(|(hub, enrollment)| (hub, enrollment.tenure().clone()));
        let own = store.identity().public().node_id().to_string();
        let managing_tenure = managing
            .as_ref()
            .map(|(hub, tenure)| (hub.clone(), tenure.to_string()));
        let mut kept = vec![(own.as_str(), OWN_TENURE)];
        kept.extend(
            managing_tenure
                .as_ref()
                .map(|(hub, tenure)| (hub.as_str(), tenure.as_str())),
        );
        computers
            .detach_hub_profiles(&kept)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(managing)
    })
    .await;
    match settled {
        Ok(Ok(managing)) => managing,
        Ok(Err(error)) => {
            tracing::debug!(%error, "could not settle which hub's firewall profiles this node keeps");
            None
        }
        Err(error) => {
            tracing::debug!(%error, "could not settle which hub's firewall profiles this node keeps");
            None
        }
    }
}

/// Detaches the copies of every hub that no longer manages this node, as the process starts and
/// each time which hub manages it may have changed, whether or not a link to any hub is up, so
/// a hub forgotten or left while unlinked leaves no copy it still manages. Never resolves.
pub(super) async fn settle_firewalls_always(
    store: Arc<LinkStore>,
    computers: Arc<ComputerService>,
) {
    let mut changes = store.management_changes();
    loop {
        changes.borrow_and_update();
        settle_firewalls(&store, &computers).await;
        if changes.changed().await.is_err() {
            break;
        }
    }
    future::pending().await
}

/// Keeps this node's copies of hub `hub`'s firewall profiles in step with it over `link` while
/// the hub offers the `firewall` feature and manages this node, detaches them once another hub
/// manages the node or none does, and opens the channel again a while after it ends or the hub
/// refuses it. Never resolves.
pub(super) async fn keep_firewalls(
    link: &Link,
    store: &Arc<LinkStore>,
    hub: &str,
    computers: &Arc<ComputerService>,
) -> LinkError {
    let offered = matches!(
        link.ready().await,
        Ok(negotiated) if negotiated.peer.features.contains(FIREWALL_FEATURE)
    );
    let mut changes = store.management_changes();
    let mut reopen = REOPEN_FIRST;
    loop {
        changes.borrow_and_update();
        let tenure = match settle_firewalls(store, computers).await {
            Some((managing, tenure)) if offered && managing == hub => tenure,
            _ => {
                if changes.changed().await.is_err() {
                    break;
                }
                continue;
            }
        };
        let mut node = NodeChannel {
            hub: hub.to_owned(),
            tenure,
            managers: store.managers(),
            computers: Arc::clone(computers),
            latest: None,
            failing: false,
        };
        match sync_over(link, store, &mut node, &mut reopen, &mut changes).await {
            Ok(Synced::Moved) => continue,
            Ok(Synced::Ended) => {}
            Err(error) => tracing::debug!(%hub, %error, "the firewall channel to the hub ended"),
        }
        tokio::select! {
            () = time::sleep(reopen) => {}
            changed = changes.changed() => if changed.is_err() { break },
        }
        reopen = (reopen * 2).min(REOPEN_MAX);
    }
    future::pending().await
}

/// How a firewall channel ended without breaking.
enum Synced {
    /// The hub closed it.
    Ended,
    /// Which hub manages the node may have changed, and the node closed it.
    Moved,
}

/// Opens a firewall channel over `link` and syncs `node` over it until it ends or `changes`
/// says which hub manages the node may have changed, setting `reopen` back to its first wait
/// once the hub sent a set over it, so a hub that accepts the channel and closes it at once is
/// asked again less and less often.
async fn sync_over(
    link: &Link,
    store: &LinkStore,
    node: &mut NodeChannel,
    reopen: &mut Duration,
    changes: &mut watch::Receiver<u64>,
) -> Result<Synced, SyncError> {
    let request = random_id().map_err(io::Error::other)?;
    let header = OpenHeader::new(
        ChannelKind::Firewall,
        request.to_string(),
        store.identity().public().node_id().to_string(),
    );
    let channel = link.open(header).await?;
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let served: Result<Synced, SyncError> = future::or(
        future::or(reading, async {
            node.serve(frames, &mut writer).await?;
            Ok(Synced::Ended)
        }),
        async {
            match changes.changed().await {
                Ok(()) => Ok(Synced::Moved),
                Err(_) => future::pending().await,
            }
        },
    )
    .await;
    if node.latest.is_some() {
        *reopen = REOPEN_FIRST;
    }
    match &served {
        Err(error) if error.broke_protocol() => {
            tracing::warn!(hub = %node.hub, %error, "closed the firewall channel to a hub that broke its protocol");
            close_broken(&link.control(), id);
        }
        _ => {
            let _ = writer.close().await;
        }
    }
    served
}

/// Set `seq` as the node read it.
#[derive(Clone)]
struct Received {
    seq: u64,
    profiles: Vec<HubProfile>,
    unread: Vec<UnreadHubProfile>,
}

/// A node's end of its firewall channel.
struct NodeChannel {
    hub: String,
    /// The tenure the hub managed the node in as the channel opened, which every apply needs
    /// to still hold.
    tenure: Locator,
    managers: Managers,
    computers: Arc<ComputerService>,
    /// The set received last.
    latest: Option<Received>,
    /// Whether a copy of the set failed for a cause that can pass, which applies it again a
    /// while later.
    failing: bool,
}

impl NodeChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<FirewallFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let hello = FirewallFrame::Hello {
            v: FIREWALL_SYNC_VERSION,
        };
        write_frame(writer, &hello).await?;
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                () = time::sleep(RETRY_FAILED), if self.failing => self.apply(writer).await?,
            }
        }
    }

    async fn receive(
        &mut self,
        frame: FirewallFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let FirewallFrame::Profiles { seq, hub, profiles } = frame else {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        };
        if hub != self.hub {
            return Err(SyncError::Protocol(OTHER_HUB));
        }
        if self.latest.as_ref().is_some_and(|latest| seq <= latest.seq) {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        }
        if profiles.len() > MAX_PROFILES {
            return Err(SyncError::Protocol(TOO_MANY));
        }
        let (profiles, unread) = sorted(profiles)?;
        self.latest = Some(Received {
            seq,
            profiles,
            unread,
        });
        self.apply(writer).await
    }

    /// Brings the copies to the set received last, while the hub still manages the node in
    /// the tenure the channel opened in, and says what it made of each.
    async fn apply(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        let Some(Received {
            seq,
            profiles,
            unread,
        }) = self.latest.clone()
        else {
            return Ok(());
        };
        let (managers, hub, tenure) = (
            Arc::clone(&self.managers),
            self.hub.clone(),
            self.tenure.clone(),
        );
        blocking(move || enrolled(&managers, &hub, &tenure))
            .await?
            .map_err(SyncError::Hub)?;
        let reports = mirror(
            &self.computers,
            &self.hub,
            &self.tenure.to_string(),
            profiles,
            unread,
        )
        .await;
        self.failing = retrying(&reports);
        let reports = reports.into_iter().map(Lenient::Read).collect();
        write_frame(writer, &FirewallFrame::Report { seq, reports }).await
    }
}

#[cfg(test)]
mod tests {
    use caudra_computer::firewall::Policy;
    use caudra_computer::registry::HubProfile;
    use caudra_storage::id::HubFirewallProfileId;
    use futures_lite::future;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        FirewallFrame, ID_FIELD, MAX_FIREWALL_FRAME, REVISION_FIELD, SyncError, UNNAMED_PROFILE,
        UPDATE_TO_READ, read_frame, sorted, write_frame,
    };

    const SEQ: u64 = 3;
    const HUB: &str = "node_hub";
    const NAME: &str = "Build";
    const NEW_FIELD: &str = "quota";

    fn profile() -> HubProfile {
        HubProfile {
            id: HubFirewallProfileId::generate(),
            name: NAME.to_owned(),
            revision: 2,
            digest: Policy::offline().digest().unwrap(),
            policy: Policy::offline(),
            presets: None,
            adopt: None,
            reviewed: Vec::new(),
        }
    }

    /// The set `profiles` names as a hub sends it, through a frame's bytes.
    fn sent(profiles: Vec<Value>) -> Result<FirewallFrame, SyncError> {
        let frame = json!({ "type": "profiles", "seq": SEQ, "hub": HUB, "profiles": profiles });
        let body = serde_json::to_vec(&frame).unwrap();
        let mut bytes = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend(body);
        future::block_on(read_frame(&mut bytes.as_slice())).map(Option::unwrap)
    }

    #[test]
    fn a_profile_this_build_does_not_read_spoils_only_itself() {
        let (read, unknown) = (profile(), profile());
        let mut unread = serde_json::to_value(&unknown).unwrap();
        unread[NEW_FIELD] = json!(1);

        let Ok(FirewallFrame::Profiles { profiles, .. }) =
            sent(vec![serde_json::to_value(&read).unwrap(), unread])
        else {
            panic!("the frame did not read");
        };
        let (profiles, unread) = sorted(profiles).unwrap();

        assert_eq!(profiles, [read]);
        assert_eq!(
            unread
                .iter()
                .map(|profile| (profile.id, profile.revision))
                .collect::<Vec<_>>(),
            [(unknown.id, unknown.revision)]
        );
        assert!(unread[0].reason.contains(NEW_FIELD), "{}", unread[0].reason);
        assert!(unread[0].reason.ends_with(UPDATE_TO_READ));
    }

    #[test_case(ID_FIELD ; "id")]
    #[test_case(REVISION_FIELD ; "revision")]
    fn a_profile_without_its_name_breaks_the_protocol(field: &str) {
        let mut nameless = serde_json::to_value(profile()).unwrap();
        nameless.as_object_mut().unwrap().remove(field);

        let Ok(FirewallFrame::Profiles { profiles, .. }) = sent(vec![nameless]) else {
            panic!("the frame did not read");
        };

        assert!(matches!(
            sorted(profiles),
            Err(SyncError::Protocol(UNNAMED_PROFILE))
        ));
    }

    #[test_case(FirewallFrame::Hello { v: 1 } ; "hello")]
    #[test_case(FirewallFrame::Report { seq: SEQ, reports: Vec::new() } ; "report")]
    fn a_frame_reads_back_as_written(frame: FirewallFrame) {
        let mut bytes = Vec::new();
        future::block_on(write_frame(&mut bytes, &frame)).unwrap();

        let read = future::block_on(read_frame(&mut bytes.as_slice())).unwrap();

        assert_eq!(read, Some(frame));
    }

    #[test]
    fn a_frame_over_the_limit_breaks_the_protocol() {
        let length = u32::try_from(MAX_FIREWALL_FRAME + 1).unwrap();
        let bytes = length.to_be_bytes();

        let read = future::block_on(read_frame(&mut bytes.as_slice()));

        assert!(matches!(read, Err(SyncError::Length(_))));
    }
}
