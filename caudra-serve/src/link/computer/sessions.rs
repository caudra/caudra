#[cfg(caudra_computers)]
pub(super) mod archives;
#[cfg(caudra_computers)]
pub(super) mod ask;
pub(super) mod history;
#[cfg(caudra_computers)]
pub(super) mod live;
#[cfg(all(test, caudra_computers))]
mod tests;
pub(super) mod turn;

use std::sync::Arc;
use std::time::Duration;

use caudra_agent::computer::servers::MAX_SERVERS;
use caudra_config::is_valid_server_name;
use caudra_link::control::{ComputerBinding, read_json, write_json};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, NodeId, OpenHeader, Result};
use caudra_storage::id::ComputerId;
use futures_lite::io::AsyncWriteExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use self::history::Pick;
use self::turn::TurnStart;
use super::{ComputerPermit, LinkHub, now_ms};
use crate::computers::ComputerService;
use crate::link::registry::computers::WorkHost;

const MAX_FRAME: usize = 4096;
/// Room for a turn's limits, which every space above the computer's own may add to.
const MAX_REQUEST_FRAME: usize = 4 * 1024 * 1024;
const MAX_DIRECTORY: usize = 1024;
/// A workspace no computer has, which a guest that can hold a turn's limits says it has. A guest
/// from before turns had limits ends its link over a request it cannot read, but says no to this.
const HOLDS_LIMITS: &str = "/limits";
const EXCHANGE: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComputerTarget {
    pub host: NodeId,
    pub id: ComputerId,
    pub enrollment: u64,
    pub boot: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    PrepareWorkspace {
        directory: String,
    },
    /// The names of the MCP servers set up in the computer.
    Servers,
    History {
        pick: Pick,
    },
    Turn {
        start: TurnStart,
    },
}

fn denied() -> LinkError {
    LinkError::Closed(CloseCode::PolicyDenied)
}

fn valid(directory: &str) -> bool {
    directory == "."
        || (directory.len() <= MAX_DIRECTORY
            && !directory.chars().any(char::is_control)
            && !directory.contains('\\')
            && directory
                .split('/')
                .all(|segment| !matches!(segment, "" | "." | "..")))
}

fn valid_servers(names: &[String]) -> bool {
    names.len() <= MAX_SERVERS && names.iter().all(|name| is_valid_server_name(name))
}

impl LinkHub {
    fn computer_permit(&self, target: &ComputerTarget) -> Result<Arc<ComputerPermit>> {
        let permit = self
            .pairing
            .registry
            .connected_computer(
                self.own_id(),
                target.host,
                target.id,
                target.enrollment,
                now_ms(),
            )
            .ok_or_else(denied)?;
        if permit.check(now_ms())?.boot != target.boot {
            return Err(denied());
        }
        Ok(permit)
    }

    async fn computer_work<T>(
        &self,
        service: Option<&ComputerService>,
        permit: &ComputerPermit,
        task: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let binding = permit.check(now_ms())?;
        let connection = permit.connection()?;
        let work = async {
            match &connection.via {
                WorkHost::Local(node) if binding.host == self.own_id() => {
                    let computers = service
                        .ok_or_else(denied)?
                        .computers()
                        .await
                        .map_err(|_| denied())?;
                    computers
                        .run_node_work(node, binding.boot, task)
                        .await
                        .map_err(|_| denied())?
                }
                WorkHost::Linked { link, tunnel } if binding.host != self.own_id() => {
                    self.linked_work(binding, link, *tunnel, task).await
                }
                _ => Err(denied()),
            }
        };
        tokio::select! {
            biased;
            () = permit.ended() => Err(LinkError::Closed(CloseCode::Revoked)),
            result = work => {
                permit.check(now_ms())?;
                result
            }
        }
    }

    pub(crate) async fn prepare_computer_workspace(
        &self,
        service: Option<&ComputerService>,
        target: ComputerTarget,
        directory: String,
    ) -> Result<(NodeId, Locator, bool)> {
        let permit = self.computer_permit(&target)?;
        let binding = permit.check(now_ms())?;
        if !valid(&directory) {
            return Err(denied());
        }
        let connection = permit.connection()?;
        let operation = async {
            let instance = connection.link.ready().await?.peer.instance;
            let available = prepare(&connection.link, binding, directory).await?;
            Ok((connection.guest, instance, available))
        };
        timeout(EXCHANGE, self.computer_work(service, &permit, operation))
            .await
            .map_err(|_| LinkError::Timeout)?
    }

    /// The MCP servers a session in the computer can pick, as the guest reports them.
    pub(crate) async fn computer_servers(
        &self,
        service: Option<&ComputerService>,
        target: ComputerTarget,
    ) -> Result<Vec<String>> {
        let permit = self.computer_permit(&target)?;
        let binding = permit.check(now_ms())?;
        let link = &permit.connection()?.link;
        let asked = ask::<Vec<String>>(link, binding, &Request::Servers);
        let names = timeout(EXCHANGE, self.computer_work(service, &permit, asked))
            .await
            .map_err(|_| LinkError::Timeout)??;
        if !valid_servers(&names) {
            return Err(denied());
        }
        Ok(names)
    }
}

async fn connect(link: &Link, hub: NodeId) -> Result<Channel> {
    link.open(OpenHeader::new(
        ChannelKind::ComputerSession,
        random_id()?.to_string(),
        hub.to_string(),
    ))
    .await
}

async fn open(link: &Link, binding: &ComputerBinding, request: &Request) -> Result<Channel> {
    let mut channel = connect(link, binding.hub).await?;
    write_json(&mut channel, request, MAX_REQUEST_FRAME).await?;
    Ok(channel)
}

pub(super) async fn prepare(
    link: &Link,
    binding: &ComputerBinding,
    directory: String,
) -> Result<bool> {
    ask(link, binding, &Request::PrepareWorkspace { directory }).await
}

/// Sends a request the guest answers with one frame.
async fn ask<T: DeserializeOwned>(
    link: &Link,
    binding: &ComputerBinding,
    request: &Request,
) -> Result<T> {
    let mut channel = open(link, binding, request).await?;
    let answer = read_json(&mut channel, MAX_FRAME).await?;
    channel.close().await?;
    Ok(answer)
}

#[cfg(any(target_os = "linux", test))]
pub(super) use guest::{ASK_SOCKET, MANAGED_STATE, serve};

#[cfg(any(target_os = "linux", test))]
mod guest {
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::pin::pin;
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_agent::computer::servers::offered;
    use caudra_link::control::{read_json, write_json};
    use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, NodeId, Result};
    use caudra_storage::StateDir;
    use caudra_storage::computer_history::Binding;
    use futures_lite::io::AsyncWriteExt;
    use rustix::process::geteuid;
    use tokio::io::copy_bidirectional;
    use tokio::net::{UnixListener, UnixStream};
    use tokio::task::JoinSet;
    use tokio::time::{sleep, timeout};
    use tokio_util::compat::FuturesAsyncReadCompatExt;

    use super::ask::MAX_ASKS;
    use super::turn::guest::{self as turns, GuestTools};
    use super::{
        EXCHANGE, HOLDS_LIMITS, MAX_FRAME, MAX_REQUEST_FRAME, Request, connect, denied, history,
        valid,
    };
    use crate::link::blocking;
    use crate::roots::Roots;

    pub(super) const WORKSPACE: &str = "workspace";
    pub(in crate::link::computer) const MANAGED_STATE: &str = ".caudra-managed";
    /// Where a person inside the computer asks for a turn, in the managed state directory.
    pub(in crate::link::computer) const ASK_SOCKET: &str = "ask.sock";
    const ACCEPT_AGAIN: Duration = Duration::from_secs(1);
    const MAX_OPEN: usize = 8;

    pub(super) fn workspace(home: &Path, directory: &str) -> Option<PathBuf> {
        if !valid(directory) {
            return None;
        }
        let root = home.join(WORKSPACE);
        if let Err(error) = fs::create_dir(&root)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return None;
        }
        let device = fs::metadata(home).ok()?.dev();
        let mut path = home.to_path_buf();
        for component in std::iter::once(WORKSPACE).chain(directory.split('/')) {
            path.push(component);
            let entry = fs::symlink_metadata(&path).ok()?;
            if !entry.is_dir() || entry.dev() != device {
                return None;
            }
        }
        Roots::resolved(vec![root]).resolve(&path)
    }

    async fn handle(
        channel: &mut Channel,
        home: PathBuf,
        state: StateDir,
        scope: Binding,
        tools: Arc<GuestTools>,
    ) -> Result<()> {
        let request = timeout(EXCHANGE, read_json(channel, MAX_REQUEST_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        if let Request::Turn { start } = request {
            return turns::serve(channel, home, state, scope, tools, start).await;
        }
        let limit = match request {
            Request::History { .. } => history::TRANSFER,
            _ => EXCHANGE,
        };
        let answer = async {
            match request {
                Request::PrepareWorkspace { directory } => {
                    let available = directory == HOLDS_LIMITS
                        || blocking(move || workspace(&home, &directory).is_some()).await?;
                    write_json(channel, &available, MAX_FRAME).await
                }
                Request::Servers => {
                    let names = blocking(move || offered(&home)).await?;
                    write_json(channel, &names, MAX_FRAME).await
                }
                Request::History { pick } => history::send(channel, state, scope, pick).await,
                Request::Turn { .. } => Err(denied()),
            }
        };
        timeout(limit, answer)
            .await
            .map_err(|_| LinkError::Timeout)?
    }

    async fn relay(link: Link, hub: NodeId, mut asker: UnixStream) -> Result<()> {
        let mut channel = connect(&link, hub).await?.compat();
        copy_bidirectional(&mut asker, &mut channel).await?;
        Ok(())
    }

    /// Hands each ask to the hub, which alone decides on it, and the hub's answer back.
    async fn relay_asks(link: Link, hub: NodeId, asks: UnixListener) {
        let mut relays = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                biased;
                _ = relays.join_next(), if !relays.is_empty() => continue,
                accepted = asks.accept(), if relays.len() < MAX_ASKS => accepted,
            };
            match accepted {
                Ok((asker, _)) => {
                    let peer = asker.peer_cred().ok();
                    if peer.is_some_and(|peer| peer.uid() == geteuid().as_raw()) {
                        relays.spawn(relay(link.clone(), hub, asker));
                    }
                }
                Err(_) => sleep(ACCEPT_AGAIN).await,
            }
        }
    }

    pub(in crate::link::computer) async fn serve(
        link: Link,
        home: PathBuf,
        storage: PathBuf,
        tools: Arc<GuestTools>,
        asks: UnixListener,
    ) -> Result<()> {
        let binding = link
            .ready()
            .await?
            .peer
            .computer
            .ok_or(LinkError::Authentication)?;
        let scope = history::scope(&binding);
        let state = StateDir::from_path(storage);
        let mut sessions = JoinSet::new();
        let mut asks = pin!(relay_asks(link.clone(), binding.hub, asks));
        loop {
            let (header, responder) = tokio::select! {
                biased;
                _ = sessions.join_next(), if !sessions.is_empty() => continue,
                () = &mut asks => return Err(denied()),
                opened = link.accept() => opened?,
            };
            if sessions.len() >= MAX_OPEN || header.kind != ChannelKind::ComputerSession.as_str() {
                let _ = responder.refuse(CloseCode::PolicyDenied);
                continue;
            }
            let home = home.clone();
            let scope = scope.clone();
            let state = state.clone();
            let tools = Arc::clone(&tools);
            sessions.spawn(async move {
                let Ok(mut channel) = responder.accept().await else {
                    return;
                };
                match handle(&mut channel, home, state, scope, tools).await {
                    Ok(()) => {
                        let _ = channel.close().await;
                    }
                    Err(error) => {
                        let _ = channel.abort(error.close_code());
                    }
                }
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use std::fs;
        use std::os::unix::fs::symlink;

        use test_case::test_case;

        use super::{WORKSPACE, workspace};
        use crate::test_server::private_dir;

        #[test_case("/etc")]
        #[test_case("../.caudra-managed")]
        #[test_case("repo/../repo")]
        #[test_case("repo//src")]
        #[test_case("repo\\src")]
        #[test_case("repo\0src")]
        #[test_case("")]
        fn malformed_paths_do_not_create_the_workspace(directory: &str) {
            let home = private_dir();
            assert!(workspace(home.path(), directory).is_none());
            assert!(!home.path().join(WORKSPACE).exists());
        }

        #[test]
        fn only_real_project_directories_inside_the_guest_workspace_are_eligible() {
            let home = private_dir();
            let home = home.path().canonicalize().unwrap();
            let root = home.join(WORKSPACE);
            let state = home.join(".caudra-managed");
            fs::create_dir(&state).unwrap();
            symlink(&state, &root).unwrap();
            assert!(workspace(&home, ".").is_none());
            fs::remove_file(&root).unwrap();
            assert_eq!(workspace(&home, ".").unwrap(), root);
            let src = root.join("repo/src");
            fs::create_dir_all(&src).unwrap();
            assert_eq!(workspace(&home, "repo/src").unwrap(), src);
            symlink(&state, root.join("repo/link")).unwrap();
            assert!(workspace(&home, "repo/link").is_none());
            fs::write(root.join("file"), []).unwrap();
            assert!(workspace(&home, "file").is_none());
        }
    }
}

#[cfg(test)]
mod recorded {
    use super::Request;
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn requests_stay_as_recorded() {
        assert_recorded::<Request>("sessions::Request");
    }
}
