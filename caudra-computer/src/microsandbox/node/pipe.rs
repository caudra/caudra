use std::io::{self, ErrorKind};
use std::time::Duration;

use caudra_link::ComputerInvitation;
use microsandbox::{ExecEvent, ExecHandle};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split};
use tokio::time::timeout;

const CHUNK: usize = 32 << 10;
const DRAIN: Duration = Duration::from_secs(5);
const BACKPRESSURE: Duration = Duration::from_secs(30);

pub async fn relay_pipe(
    mut handle: ExecHandle,
    peer: impl AsyncRead + AsyncWrite + Unpin,
) -> io::Result<()> {
    let control = handle.control();
    let result = forward(&mut handle, peer, None).await;
    if result.is_err() {
        let _ = timeout(DRAIN, control.kill()).await;
    }
    result
}

pub(super) async fn forward(
    handle: &mut ExecHandle,
    peer: impl AsyncRead + AsyncWrite + Unpin,
    invitation: Option<ComputerInvitation>,
) -> io::Result<()> {
    let sink = handle.take_stdin().ok_or(ErrorKind::InvalidInput)?;
    if let Some(proof) = invitation {
        timeout(DRAIN, sink.write(proof.encode().as_slice()))
            .await?
            .map_err(|_| ErrorKind::BrokenPipe)?;
    }
    let (mut from_peer, mut to_peer) = split(peer);
    let send = async {
        let mut bytes = vec![0; CHUNK];
        loop {
            let count = from_peer.read(&mut bytes).await?;
            if count == 0 {
                return timeout(DRAIN, sink.close())
                    .await?
                    .map_err(|_| io::Error::from(ErrorKind::BrokenPipe));
            }
            timeout(BACKPRESSURE, sink.write(&bytes[..count]))
                .await?
                .map_err(|_| ErrorKind::BrokenPipe)?;
        }
    };
    let receive = async {
        loop {
            match handle.recv().await {
                Some(ExecEvent::Started { .. }) => (),
                Some(ExecEvent::Stdout(data)) => {
                    timeout(BACKPRESSURE, to_peer.write_all(&data)).await??
                }
                Some(ExecEvent::Exited { code: 0 }) => return Ok(()),
                _ => return Err(ErrorKind::BrokenPipe.into()),
            }
        }
    };
    tokio::pin!(receive);
    tokio::select! {
        result = &mut receive => result,
        result = send => {
            result?;
            timeout(DRAIN, receive).await?
        }
    }
}
