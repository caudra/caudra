use std::env;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use async_io::Async;
use caudra_computer::microsandbox::node::{MANAGED_NODE, NODE_PORT, NodeBootstrap, NodeTransport};
use caudra_link::control::ProcessKind;
use caudra_link::transport::records;
use caudra_link::{ComputerHub, ComputerInvitation, LinkError, NodeIdentity, Result, Session};
use caudra_storage::private_file::PrivateFile;
use futures_lite::io::{AsyncRead, AsyncWrite};
use rustix::process::{getegid, geteuid};
use socket2::{Domain, SockAddr, Socket, Type};
use tokio::io::join;
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use tokio_util::compat::{
    FuturesAsyncReadCompatExt, FuturesAsyncWriteCompatExt, TokioAsyncReadCompatExt,
};

use super::sessions::turn::guest::{BuildTools, GuestTools};
use super::sessions::{ASK_SOCKET, MANAGED_STATE};
use super::{build, drive, now_ms, options};

const MAX_BOOTSTRAP: usize = 1024;
const GUEST_ACCOUNT: u32 = 1000;
const HOST_CID: u32 = 2;
const CONNECT: Duration = Duration::from_secs(10);
const PRIVATE_STATE: &str = "/var/lib/caudra-node/user";

pub fn managed_computer_node(build: BuildTools) -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()? != "node" || args.next()? != MANAGED_NODE {
        return None;
    }
    let Some(value) = args
        .next()
        .filter(|arg| arg.len() <= MAX_BOOTSTRAP && args.next().is_none())
    else {
        return Some(ExitCode::FAILURE);
    };
    Some(match run(value.as_encoded_bytes(), build) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    })
}

fn private_state() -> Result<PathBuf> {
    let home = env::current_dir()?;
    if geteuid().as_raw() != GUEST_ACCOUNT
        || getegid().as_raw() != GUEST_ACCOUNT
        || ![Path::new("/home/ubuntu"), Path::new("/home/kali")].contains(&home.as_path())
        || env::var_os("HOME").as_deref() != Some(home.as_os_str())
    {
        return Err(LinkError::Authentication);
    }
    let state = home.join(MANAGED_STATE);
    let bound = fs::symlink_metadata(&state)?;
    let source = fs::symlink_metadata(PRIVATE_STATE)?;
    if !bound.is_dir()
        || bound.uid() != GUEST_ACCOUNT
        || bound.gid() != GUEST_ACCOUNT
        || bound.mode() & 0o777 != 0o700
        || bound.dev() == fs::metadata(home)?.dev()
        || (bound.dev(), bound.ino()) != (source.dev(), source.ino())
    {
        return Err(LinkError::Authentication);
    }
    Ok(state)
}

fn run(value: &[u8], tools: BuildTools) -> Result<()> {
    let tools = GuestTools::new(tools);
    let NodeBootstrap {
        binding,
        transport,
        pair,
    } = serde_json::from_slice(value).map_err(|_| LinkError::Authentication)?;
    let version = build()?;
    let root = private_state()?;
    let _lease = PrivateFile::new(root.join("node"), 0)?.try_lease(true)?;
    let state = root.join(format!("enrollment-{}", binding.revision));
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let invitation = if pair {
        let proof = ComputerInvitation::read_from(&mut input)?;
        if proof.hub_id() != binding.hub {
            return Err(LinkError::Authentication);
        }
        Some(proof)
    } else {
        if NodeIdentity::existing(&state)?.is_none() {
            return Err(LinkError::Authentication);
        }
        None
    };
    let identity = NodeIdentity::load_or_create(&state)?;
    let pins = ComputerHub::open(&state, binding.hub)?;
    let ended = Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let io = match transport {
                NodeTransport::Pipe => stream(
                    input,
                    File::from(io::stdout().as_fd().try_clone_to_owned()?),
                )?,
                NodeTransport::Vsock => {
                    let socket = Socket::new(Domain::VSOCK, Type::STREAM, None)?;
                    socket.connect_timeout(&SockAddr::vsock(HOST_CID, NODE_PORT), CONNECT)?;
                    let fd = File::from(OwnedFd::from(socket));
                    stream(fd.try_clone()?, fd)?
                }
            };
            let frames = records(io);
            let session = match invitation {
                Some(proof) => {
                    Session::pair_computer(frames, &identity, &proof, &pins, now_ms()).await?
                }
                None => {
                    Session::reconnect(frames, &identity, &pins, &binding.hub.to_string(), now_ms())
                        .await?
                }
            };
            let options = options(&session, &binding, ProcessKind::Headless, version)?;
            let home = root
                .parent()
                .ok_or(LinkError::Authentication)?
                .to_path_buf();
            let asks = listen(&root.join(ASK_SOCKET))?;
            drive(session, options, |link| {
                let storage = state.join("sessions");
                super::sessions::serve(link, home, storage, Arc::clone(&tools), asks)
            })
            .await
        });
    tools.shutdown();
    ended
}

/// Listens at `path`, which only the holder of the node's lease may replace.
fn listen(path: &Path) -> io::Result<UnixListener> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => UnixListener::bind(path),
    }
}

fn stream(input: File, output: File) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    Ok(join(
        Async::new(input)?.compat(),
        Async::new(output)?.compat_write(),
    )
    .compat())
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::{Write, pipe};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use caudra_link::{ComputerInvitation, NodeIdentity, PIPE_CAPACITY};
    use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
    use test_case::test_case;

    use super::stream;

    #[test_case(true; "independent_stdin_stdout")]
    #[test_case(false; "duplex_socket")]
    #[tokio::test]
    async fn private_stream_preserves_frames_after_the_invitation(pipes: bool) {
        let ((mut input, output), (reverse, mut writer)) = if pipes {
            let (a, b) = pipe().unwrap();
            let (c, d) = pipe().unwrap();
            (
                (File::from(OwnedFd::from(a)), File::from(OwnedFd::from(d))),
                (File::from(OwnedFd::from(c)), File::from(OwnedFd::from(b))),
            )
        } else {
            let (a, b) = UnixStream::pair().unwrap();
            let a = File::from(OwnedFd::from(a));
            let b = File::from(OwnedFd::from(b));
            ((a.try_clone().unwrap(), a), (b.try_clone().unwrap(), b))
        };
        let invitation =
            ComputerInvitation::generate(NodeIdentity::generate().unwrap().public().fingerprint())
                .unwrap();
        let prefix = b"first record";
        writer.write_all(invitation.encode().as_slice()).unwrap();
        writer.write_all(prefix).unwrap();
        assert_eq!(
            ComputerInvitation::read_from(&mut input).unwrap().hub_id(),
            invitation.hub_id()
        );
        let mut guest = stream(input, output).unwrap();
        let mut host = stream(reverse, writer).unwrap();
        let mut first = [0; b"first record".len()];
        guest.read_exact(&mut first).await.unwrap();
        assert_eq!(&first, prefix);
        let payload = vec![0x4a; PIPE_CAPACITY * 2];
        let mut response = vec![0; payload.len()];
        let (sent, received) =
            tokio::join!(guest.write_all(&payload), host.read_exact(&mut response));
        sent.unwrap();
        received.unwrap();
        assert_eq!(response, payload);
    }
}
