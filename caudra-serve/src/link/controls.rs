use std::collections::HashMap;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_agent::native::WireDirectory;
use caudra_link::{AddressKind, Channel, CloseCode, HubAddress, Link, LinkError};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use url::{Host, Url};

use super::channels::open_native;
use super::dial::{Dialer, Hub, HubEnd};
use super::directory::{merge, read_directory};
use super::headless::{NodeError, chosen, hub_lines, pair_pin};
use super::policy::PolicySnapshot;
use super::quic::LinkTransport;
use super::registry::node_id;

#[cfg(unix)]
const LOCAL_ID: &str = "local";
#[cfg(unix)]
const LOCAL_LABEL: &str = "local server";
/// The suffix of the names mDNS answers on the local network.
const MDNS_SUFFIX: &str = ".local";
const LOCALHOST: &str = "localhost";

pub(super) type DialTasks = Vec<(Hub, JoinHandle<Result<HubEnd, LinkError>>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPhase {
    Connecting,
    Connected,
    Disabled,
    Revoked,
    Removed,
    Failed(String),
}

/// The network a link to a hub crosses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPath {
    /// The socket of the server of this machine.
    Local,
    /// A direct address on a private network, such as a home LAN.
    Lan,
    /// Any other direct address.
    Direct,
    Tailscale,
    /// The hub's `caudra connect` address, through the relay.
    Relay,
}

impl LinkPath {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "This machine",
            Self::Lan => "LAN",
            Self::Direct => "Direct",
            Self::Tailscale => "Tailscale",
            Self::Relay => "Relay",
        }
    }

    /// The network a link dialed at `address` crosses.
    pub(super) fn of(address: &HubAddress) -> Self {
        match address.kind {
            AddressKind::Connect => Self::Relay,
            AddressKind::Tailnet => Self::Tailscale,
            AddressKind::Direct if Url::parse(&address.url).is_ok_and(|url| on_lan(&url)) => {
                Self::Lan
            }
            AddressKind::Direct => Self::Direct,
        }
    }
}

/// Whether `url`'s host is on this machine or a private network: a private,
/// link-local or loopback address, or an mDNS name.
fn on_lan(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => private_v4(ip),
        Some(Host::Ipv6(ip)) => ip
            .to_ipv4_mapped()
            .map_or_else(|| private_v6(ip), private_v4),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == LOCALHOST || name.ends_with(MDNS_SUFFIX)
        }
        None => false,
    }
}

fn private_v4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

fn private_v6(ip: Ipv6Addr) -> bool {
    ip.is_unique_local() || ip.is_unicast_link_local() || IpAddr::V6(ip).is_loopback()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedHubStatus {
    pub id: String,
    pub label: String,
    pub phase: LinkPhase,
    pub clients: usize,
    /// The network a connected link crosses.
    pub path: Option<LinkPath>,
    /// What carries a connected link over the network.
    pub transport: Option<LinkTransport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessLinkStatus {
    pub enabled: bool,
    pub paused: bool,
    pub hubs: Vec<LinkedHubStatus>,
}

/// How each hub's link stands, and the link open to each now.
#[derive(Clone)]
pub(super) struct LinkActivity {
    statuses: watch::Sender<Vec<LinkedHubStatus>>,
    links: Arc<Mutex<Vec<(String, Link)>>>,
}

impl Default for LinkActivity {
    fn default() -> Self {
        Self {
            statuses: watch::Sender::new(Vec::new()),
            links: Arc::default(),
        }
    }
}

/// The id [`LinkedHubStatus`] gives `hub`.
fn hub_id(hub: &Hub) -> String {
    match hub {
        Hub::Paired { id, .. } => id.clone(),
        #[cfg(unix)]
        Hub::Local(_) => LOCAL_ID.to_owned(),
    }
}

impl LinkActivity {
    pub(super) fn phase(&self, hub: &Hub, phase: LinkPhase) {
        self.note(hub, phase, None, None);
    }

    /// Notes `hub` as connected across `path`, over `transport` if to a
    /// connect address.
    pub(super) fn connected(&self, hub: &Hub, path: LinkPath, transport: Option<LinkTransport>) {
        self.note(hub, LinkPhase::Connected, Some(path), transport);
    }

    pub(super) fn hubs(&self) -> Vec<LinkedHubStatus> {
        self.statuses.borrow().clone()
    }

    fn note(
        &self,
        hub: &Hub,
        phase: LinkPhase,
        path: Option<LinkPath>,
        transport: Option<LinkTransport>,
    ) {
        let id = hub_id(hub);
        let label = match hub {
            Hub::Paired { label, .. } => label.clone(),
            #[cfg(unix)]
            Hub::Local(_) => LOCAL_LABEL.to_owned(),
        };
        self.statuses.send_if_modified(|hubs| {
            if let Some(status) = hubs.iter_mut().find(|hub| hub.id == id) {
                if status.phase == phase && status.path == path && status.transport == transport {
                    return false;
                }
                status.phase = phase;
                status.path = path;
                status.transport = transport;
            } else {
                hubs.push(LinkedHubStatus {
                    id,
                    label,
                    phase,
                    clients: 0,
                    path,
                    transport,
                });
            }
            true
        });
    }

    pub(super) fn client(&self, hub: &Hub) -> Client {
        let id = hub_id(hub);
        self.statuses.send_modify(|hubs| {
            if let Some(hub) = hubs.iter_mut().find(|hub| hub.id == id) {
                hub.clients += 1;
            }
        });
        Client {
            activity: self.clone(),
            id,
        }
    }

    /// Notes `link` as the one open to `hub` until the answer drops or
    /// another link to `hub` is noted.
    pub(super) fn linked(&self, hub: &Hub, link: Link) -> Opened {
        let id = hub_id(hub);
        let mut links = self.links();
        links.retain(|(open, _)| *open != id);
        links.push((id.clone(), link.clone()));
        Opened {
            activity: self.clone(),
            id,
            link,
        }
    }

    fn link(&self, id: &str) -> Option<Link> {
        self.links()
            .iter()
            .find(|(open, _)| open == id)
            .map(|(_, link)| link.clone())
    }

    fn links(&self) -> MutexGuard<'_, Vec<(String, Link)>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A link open to a hub, noted until it drops.
pub(super) struct Opened {
    activity: LinkActivity,
    id: String,
    link: Link,
}

impl Drop for Opened {
    fn drop(&mut self) {
        self.activity
            .links()
            .retain(|(open, link)| *open != self.id || !link.same_link(&self.link));
    }
}

pub(super) struct Client {
    activity: LinkActivity,
    id: String,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.activity.statuses.send_modify(|hubs| {
            if let Some(hub) = hubs.iter_mut().find(|hub| hub.id == self.id) {
                hub.clients = hub.clients.saturating_sub(1);
            }
        });
    }
}

#[derive(Clone)]
pub struct LinkedControl {
    pub(super) dialer: Arc<Dialer>,
    pub(super) runtime: Handle,
    pub(super) tasks: Arc<Mutex<DialTasks>>,
    pub(super) selected: Vec<String>,
    pub(super) auto_local: bool,
    pub(super) state_dir: StateDir,
}

impl LinkedControl {
    pub fn set_enabled(&self, enabled: bool) -> Result<(), NodeError> {
        self.dialer.policy.set_enabled(enabled)?;
        Ok(())
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), NodeError> {
        self.dialer.policy.set_paused(paused)?;
        Ok(())
    }

    pub fn status(&self) -> ProcessLinkStatus {
        let policy = self.dialer.policy.snapshot();
        let mut hubs = self.dialer.activity.hubs();
        if !policy.enabled {
            for hub in &mut hubs {
                hub.phase = LinkPhase::Disabled;
                hub.path = None;
                hub.transport = None;
            }
        }
        ProcessLinkStatus {
            enabled: policy.enabled,
            paused: policy.paused,
            hubs,
        }
    }

    pub fn policy(&self) -> Arc<PolicySnapshot> {
        self.dialer.policy.snapshot()
    }

    pub fn watch(&self) -> LinkWatch {
        LinkWatch {
            activity: self.dialer.activity.statuses.subscribe(),
            policy: self.dialer.policy.subscribe(),
        }
    }

    /// Opens a `native` channel to session `session` on the node whose key
    /// is `node_key`, over this process's link to the hub whose
    /// [`LinkedHubStatus::id`] is `hub`, as controller `controller`. A paired
    /// hub's key is its id, and the server of this machine shares this
    /// process's key. The hub serves a session it holds itself, and relays
    /// any other to the node that holds it, byte for byte. The channel
    /// carries native frames both ways and ends when either side drops.
    /// Fails with [`CloseCode::LinkLost`] while no link to `hub` is open,
    /// and with the code the hub or node refused it with: `PolicyDenied`
    /// for an address it does not show or a link without the `tui` grant,
    /// `VersionMismatch` for another native protocol version. A `read_only`
    /// channel only observes the session.
    pub async fn open_native(
        &self,
        hub: &str,
        node_key: &str,
        session: SessionId,
        controller: &str,
        read_only: bool,
    ) -> Result<Channel, LinkError> {
        let link = self
            .dialer
            .activity
            .link(hub)
            .ok_or(LinkError::Closed(CloseCode::LinkLost))?;
        open_native(&link, node_key, session, controller, read_only).await
    }

    /// [`Self::open_native`] through the first hub that opens it: the hub
    /// that is node `node_key`, then every other link open now, oldest
    /// first. Runs on the links' runtime, so any executor may await it.
    /// Fails with the last hub's refusal, or [`CloseCode::LinkLost`] while
    /// no link is open.
    pub fn open_native_through_any(
        &self,
        node_key: String,
        session: SessionId,
        controller: String,
        read_only: bool,
    ) -> impl Future<Output = Result<Channel, LinkError>> + Send + 'static {
        let links = nearest_first(self.dialer.activity.links().clone(), &node_key);
        let opening = self.runtime.spawn(async move {
            let mut refused = LinkError::Closed(CloseCode::LinkLost);
            for (_, link) in links {
                match open_native(&link, &node_key, session, &controller, read_only).await {
                    Ok(channel) => return Ok(channel),
                    Err(error) => refused = error,
                }
            }
            Err(refused)
        });
        async move {
            opening
                .await
                .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)))
        }
    }

    /// Every session this process may attach to through the hubs it has a link open to now,
    /// by node, each hub asked once as controller `controller`. A node more than one hub lists
    /// is listed once, as the first named it, and a hub that names no node itself is named as
    /// this process paired with it. Runs on the links' runtime, so any executor may await it.
    /// Fails with the last hub's refusal when none answered, or [`CloseCode::LinkLost`] while
    /// no link is open.
    pub fn attachable(
        &self,
        controller: String,
    ) -> impl Future<Output = Result<WireDirectory, LinkError>> + Send + 'static {
        let links = self.dialer.activity.links().clone();
        let labels: HashMap<String, String> = self
            .dialer
            .activity
            .statuses
            .borrow()
            .iter()
            .map(|hub| (hub.id.clone(), hub.label.clone()))
            .collect();
        let asking = self.runtime.spawn(async move {
            let (mut listed, mut refusal) = (None, LinkError::Closed(CloseCode::LinkLost));
            for (hub, link) in links {
                match read_directory(&link, &controller).await {
                    Ok(answer) => {
                        let label = labels.get(&hub).map(String::as_str);
                        merge(listed.get_or_insert_default(), answer, label);
                    }
                    Err(error) => {
                        tracing::debug!(%hub, %error, "a hub did not list its attachable sessions");
                        refusal = error;
                    }
                }
            }
            listed.ok_or(refusal)
        });
        async move {
            asking
                .await
                .unwrap_or(Err(LinkError::Closed(CloseCode::LinkLost)))
        }
    }

    /// The key this process's sessions are addressed under, which the server of this machine
    /// shares.
    pub fn node_key(&self) -> String {
        node_id(self.dialer.store.identity().public())
    }

    pub fn list(&self) -> Result<String, NodeError> {
        hub_lines(&self.dialer.store)
    }

    /// Pairs and starts any newly selected hub. Blocks; run off the UI executor.
    pub fn pair(&self, invitation: &str) -> Result<String, NodeError> {
        let pin = pair_pin(&self.dialer.store, invitation, None)?;
        let hubs = chosen(
            &self.dialer.store,
            &self.selected,
            self.auto_local,
            &self.state_dir,
        )?;
        self.start(hubs);
        Ok(pin.label)
    }

    pub(super) fn start(&self, hubs: Vec<Hub>) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        if self.dialer.stop.is_cancelled() {
            return;
        }
        if let Some(mail) = &self.dialer.mail {
            mail.choose(&hubs);
        }
        for hub in hubs {
            if tasks
                .iter()
                .any(|(active, task)| active == &hub && !task.is_finished())
            {
                continue;
            }
            tasks.retain(|(active, _)| active != &hub);
            self.dialer.activity.phase(&hub, LinkPhase::Connecting);
            let dialer = Arc::clone(&self.dialer);
            let dialing = hub.clone();
            let task = self.runtime.spawn(async move {
                let result = Arc::clone(&dialer).link(dialing.clone()).await;
                let phase = match &result {
                    Ok(HubEnd::Revoked) => LinkPhase::Revoked,
                    Ok(HubEnd::Removed) => LinkPhase::Removed,
                    Ok(HubEnd::Stopped) => LinkPhase::Disabled,
                    Err(error) => LinkPhase::Failed(error.to_string()),
                };
                dialer.activity.phase(&dialing, phase);
                result
            });
            tasks.push((hub, task));
        }
    }

    pub(super) fn take_tasks(&self) -> DialTasks {
        mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn hubs(&self) -> Vec<Hub> {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(hub, _)| hub.clone())
            .collect()
    }
}

/// `hubs` with the hub whose id is `node_key` first, the rest in order.
fn nearest_first<T>(mut hubs: Vec<(String, T)>, node_key: &str) -> Vec<(String, T)> {
    hubs.sort_by_key(|(hub, _)| hub != node_key);
    hubs
}

pub struct LinkWatch {
    activity: watch::Receiver<Vec<LinkedHubStatus>>,
    policy: watch::Receiver<Arc<PolicySnapshot>>,
}

impl LinkWatch {
    pub async fn changed(&mut self) -> bool {
        tokio::select! {
            result = self.activity.changed() => result.is_ok(),
            result = self.policy.changed() => result.is_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LinkActivity, LinkPath, LinkPhase, nearest_first};
    use crate::link::dial::Hub;
    use caudra_link::{AddressKind, HubAddress};
    use test_case::test_case;

    const HUB: &str = "hub";
    const NODE: &str = "node";
    const OTHER: &str = "other";
    const LOCAL: &str = "local";

    #[test_case(&[OTHER, NODE, LOCAL], &[NODE, OTHER, LOCAL] ; "the_node_first")]
    #[test_case(&[OTHER, LOCAL], &[OTHER, LOCAL] ; "in_order_without_it")]
    fn a_channel_tries_the_hub_that_holds_the_session_first(open: &[&str], tried: &[&str]) {
        let hubs = open.iter().map(|hub| (hub.to_string(), ())).collect();

        let order: Vec<_> = nearest_first(hubs, NODE)
            .into_iter()
            .map(|(hub, ())| hub)
            .collect();

        assert_eq!(order, tried);
    }

    #[test_case("wss://quiet-otter.eu.d.caudra.net/api/link", AddressKind::Connect, LinkPath::Relay ; "connect")]
    #[test_case("ws://100.64.0.1:4096/api/link", AddressKind::Tailnet, LinkPath::Tailscale ; "tailnet")]
    #[test_case("ws://192.168.1.2:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "rfc1918")]
    #[test_case("ws://169.254.3.4:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "link_local")]
    #[test_case("ws://[fd12:3456::1]:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "unique_local")]
    #[test_case("ws://[fe80::1]:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "link_local_v6")]
    #[test_case("ws://[::ffff:10.0.0.2]:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "mapped_private")]
    #[test_case("ws://studio.local:4096/api/link", AddressKind::Direct, LinkPath::Lan ; "mdns")]
    #[test_case("ws://203.0.113.7:4096/api/link", AddressKind::Direct, LinkPath::Direct ; "public_v4")]
    #[test_case("ws://[2001:db8::7]:4096/api/link", AddressKind::Direct, LinkPath::Direct ; "public_v6")]
    #[test_case("wss://hub.example.com/api/link", AddressKind::Direct, LinkPath::Direct ; "public_name")]
    fn a_link_names_the_network_its_address_crosses(url: &str, kind: AddressKind, path: LinkPath) {
        let address = HubAddress {
            url: url.to_owned(),
            kind,
        };

        assert_eq!(LinkPath::of(&address), path);
    }

    #[test_case(LinkPhase::Connecting; "reconnecting")]
    #[test_case(LinkPhase::Revoked; "revoked")]
    fn clients_follow_channel_lifetimes_even_after_a_phase_change(phase: LinkPhase) {
        let activity = LinkActivity::default();
        let hub = Hub::Paired {
            id: HUB.into(),
            label: HUB.into(),
        };
        let mut changes = activity.statuses.subscribe();
        activity.phase(&hub, LinkPhase::Connected);
        changes.borrow_and_update();
        activity.phase(&hub, LinkPhase::Connected);
        assert!(!changes.has_changed().unwrap());
        let first = activity.client(&hub);
        let second = activity.client(&hub);
        assert_eq!(activity.statuses.borrow()[0].clients, 2);
        activity.phase(&hub, phase.clone());
        drop(first);
        assert_eq!(activity.statuses.borrow()[0].clients, 1);
        assert_eq!(activity.statuses.borrow()[0].phase, phase);
        drop(second);
        assert_eq!(activity.statuses.borrow()[0].clients, 0);
        assert!(changes.has_changed().unwrap());
    }
}
