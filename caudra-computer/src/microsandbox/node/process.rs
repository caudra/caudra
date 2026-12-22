use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use caudra_link::control::ComputerBinding;
use caudra_link::{ComputerInvitation, PIPE_CAPACITY};
#[cfg(debug_assertions)]
use caudra_link::{LinkError, NodeIdentity};
#[cfg(debug_assertions)]
use caudra_storage::id::ComputerId;
use microsandbox::{ExecEvent, ExecHandle};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf, copy_bidirectional, duplex};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::install::check_launch;
use super::{BuildPin, LinkLock, NodeListener, NodeTransport, pipe};
use crate::backend::BackendError;
use crate::microsandbox::MicrosandboxBackend;

pub const MANAGED_NODE: &str = "--managed-computer";
const CONNECT: Duration = Duration::from_secs(15);
const CLEANUP: Duration = Duration::from_secs(5);
const FAILED: &str = "Could not start Caudra on the computer's private link.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeBootstrap {
    pub binding: ComputerBinding,
    pub transport: NodeTransport,
    pub pair: bool,
}

pub struct NodeLaunch {
    pub(crate) binding: ComputerBinding,
    pub(crate) pin: BuildPin,
    pub(crate) user: String,
    pub(crate) private_home: bool,
    pub(crate) invitation: Option<ComputerInvitation>,
}

#[cfg(debug_assertions)]
impl NodeLaunch {
    pub fn probe(
        computer: ComputerId,
        pin: BuildPin,
        user: &str,
        private_home: bool,
    ) -> Result<Self, LinkError> {
        let invitation =
            ComputerInvitation::generate(NodeIdentity::generate()?.public().fingerprint())?;
        let hub = invitation.hub_id();
        Ok(Self {
            binding: ComputerBinding {
                hub,
                host: hub,
                computer,
                revision: 1,
                boot: 0,
                expires_at: None,
            },
            pin,
            user: user.into(),
            private_home,
            invitation: Some(invitation),
        })
    }
}

pub struct NodeProcess {
    stream: DuplexStream,
    _stop: oneshot::Sender<()>,
}

impl AsyncRead for NodeProcess {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for NodeProcess {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl MicrosandboxBackend {
    pub(crate) async fn launch_node(
        &self,
        name: &str,
        launch: NodeLaunch,
    ) -> Result<NodeProcess, BackendError> {
        let NodeLaunch {
            binding,
            pin,
            user,
            private_home,
            invitation,
        } = launch;
        let failed = || BackendError::Runtime(FAILED.into());
        if invitation
            .as_ref()
            .is_some_and(|proof| proof.hub_id() != binding.hub)
        {
            return Err(failed());
        }
        let (devices, home, transport, archive) = self
            .node_inputs(name, binding.computer, private_home, pin)
            .await?;
        let (listener, lock) = match transport {
            NodeTransport::Vsock => (Some(devices.listen().map_err(|_| failed())?), None),
            NodeTransport::Pipe => (
                None,
                Some(LinkLock::acquire(&devices.route.host_socket).map_err(|_| failed())?),
            ),
        };
        let vm = devices
            .running(&self.sandboxes, name, home.as_deref(), &transport)
            .await?;
        check_launch(&vm, &user, &archive).await?;
        let home = format!("/home/{user}");
        let state = format!("{home}/.caudra-managed");
        let bootstrap = serde_json::to_string(&NodeBootstrap {
            binding,
            transport,
            pair: invitation.is_some(),
        })
        .map_err(|_| failed())?;
        let (stream, peer) = duplex(PIPE_CAPACITY);
        let (stop, cancelled) = oneshot::channel();
        let (started, ready) = oneshot::channel();
        tokio::spawn(async move {
            let _lock = lock;
            let command = vm.exec_stream_with("/usr/bin/env", |opts| {
                opts.user(&user).cwd(&home).tty(false).stdin_pipe().args([
                    "-i",
                    &format!("HOME={home}"),
                    &format!("USER={user}"),
                    "PATH=/usr/bin:/bin",
                    &format!("XDG_STATE_HOME={state}/state"),
                    &format!("XDG_DATA_HOME={state}/data"),
                    &format!("XDG_CONFIG_HOME={state}/config"),
                    &format!("XDG_CACHE_HOME={state}/cache"),
                    &archive.pin.executable(),
                    "node",
                    MANAGED_NODE,
                    &bootstrap,
                ])
            });
            let Ok(Ok(mut handle)) = timeout(CONNECT, command).await else {
                return;
            };
            let _ = started.send(());
            tokio::select! {
                biased;
                _ = cancelled => (),
                _ = async {
                    match &listener {
                        Some(listener) => vsock(&mut handle, peer, invitation, listener).await,
                        None => pipe::forward(&mut handle, peer, invitation).await,
                    }
                } => (),
            }
            let _ = timeout(CLEANUP, async {
                let _ = handle.kill().await;
                let _ = handle.wait().await;
            })
            .await;
        });
        ready.await.map_err(|_| failed())?;
        Ok(NodeProcess {
            stream,
            _stop: stop,
        })
    }
}

async fn vsock(
    handle: &mut ExecHandle,
    mut peer: DuplexStream,
    invitation: Option<ComputerInvitation>,
    listener: &NodeListener,
) -> io::Result<()> {
    let sink = handle.take_stdin().ok_or(ErrorKind::InvalidInput)?;
    let relay = async {
        let mut guest = timeout(CONNECT, async {
            if let Some(proof) = invitation {
                sink.write(proof.encode().as_slice())
                    .await
                    .map_err(|_| ErrorKind::BrokenPipe)?;
            }
            sink.close().await.map_err(|_| ErrorKind::BrokenPipe)?;
            listener.accept().await
        })
        .await??;
        copy_bidirectional(&mut guest, &mut peer).await.map(drop)
    };
    tokio::select! {
        result = relay => result,
        () = async { while let Some(ExecEvent::Started { .. }) = handle.recv().await {} } => Err(ErrorKind::BrokenPipe.into()),
    }
}
