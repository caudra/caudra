use std::{
    future::{Future, poll_fn},
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use futures::{
    FutureExt, Sink, StreamExt,
    future::BoxFuture,
    io::{AsyncRead, AsyncWrite},
    stream::FuturesUnordered,
};
use tokio::{
    io::split,
    sync::{
        mpsc::{self, error::TrySendError},
        oneshot,
    },
    task::JoinHandle,
    time::{
        Instant, Interval, MissedTickBehavior, Sleep, interval_at, sleep, sleep_until, timeout_at,
    },
};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tracing::debug;
use yamux::{Config, Connection, ConnectionError, DEFAULT_CREDIT, Mode, Stream};

use crate::{
    ConnectError, Result,
    control::BoxedWebSocket,
    datagram::{Inbound, Outbound, run_stream},
    stream::{Opened, TunnelStream, read_header},
    wire::{
        HANDSHAKE_DEADLINE, KEEPALIVE_INTERVAL, MAX_MESSAGE, MAX_STREAMS, SILENCE_TIMEOUT,
        read_preamble, write_preamble,
    },
};

/// yamux tears the whole connection down when a peer exceeds its stream limit, so the device
/// accepts twice the [`MAX_STREAMS`] the relay may open, as headroom for streams still closing.
pub(crate) const DEVICE_STREAM_CEILING: usize = 2 * MAX_STREAMS;
/// yamux gives every stream a receive window of at least [`DEFAULT_CREDIT`] (256 KiB) and
/// requires the connection's window to cover that for each stream it allows. The relay
/// buffers what a device sends for slow clients, so its tunnels allow 64 streams, 16 MiB per
/// tunnel at most, and open at most [`MAX_RELAY_STREAMS`] of them.
pub(crate) const RELAY_STREAM_CEILING: usize = 2 * MAX_RELAY_STREAMS;
/// Streams the relay opens at once on one tunnel, half its yamux ceiling, so streams still
/// closing never push yamux over it.
pub const MAX_RELAY_STREAMS: usize = 32;

pub(crate) type StreamRequest = oneshot::Sender<Result<Stream>>;
type FrameStream = BoxFuture<'static, Result<()>>;

pub(crate) struct Driver(JoinHandle<Result<()>>);

impl Driver {
    pub(crate) fn spawn(future: impl Future<Output = Result<()>> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }

    pub(crate) async fn finish(mut self) -> Result<()> {
        (&mut self.0).await.unwrap_or(Err(ConnectError::Closed))
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Device side: accepts the streams the relay opens and hands each over once its
/// [`StreamOpen`] header has arrived, and opens the datagram frame stream, whose end ends the
/// tunnel.
pub(crate) fn accept_streams(
    socket: BoxedWebSocket,
    opened: mpsc::Sender<Opened>,
    inbound: Inbound,
    outbound: Outbound,
) -> Driver {
    let mut connection = Connection::new(
        WebSocketIo::new(socket),
        config(DEVICE_STREAM_CEILING),
        Mode::Server,
    );
    Driver::spawn(async move {
        let mut opening = FuturesUnordered::new();
        let mut datagrams = Some((inbound, outbound));
        let mut frames: Option<FrameStream> = None;
        poll_fn(|cx| {
            if datagrams.is_some() {
                match connection.poll_new_outbound(cx) {
                    Poll::Ready(Ok(stream)) => {
                        if let Some((inbound, outbound)) = datagrams.take() {
                            frames = Some(frame_stream(stream, inbound, outbound, None));
                        }
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error.into())),
                    Poll::Pending => {}
                }
            }
            if let Some(Poll::Ready(ended)) = frames.as_mut().map(|frames| frames.poll_unpin(cx)) {
                return Poll::Ready(ended);
            }
            loop {
                match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(stream))) => {
                        opening.push(read_header(TunnelStream::yamux(stream.compat())));
                    }
                    Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error.into())),
                    Poll::Ready(None) => return Poll::Ready(Ok(())),
                    Poll::Pending => break,
                }
            }
            while let Poll::Ready(Some(result)) = opening.poll_next_unpin(cx) {
                let stream = match result {
                    Ok(stream) => stream,
                    Err(error) => {
                        debug!(%error, "dropped a tunnel stream without a valid header");
                        continue;
                    }
                };
                match opened.try_send(stream) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        debug!("dropped a tunnel stream the device is too busy to accept");
                    }
                    Err(TrySendError::Closed(_)) => return Poll::Ready(Ok(())),
                }
            }
            Poll::Pending
        })
        .await
    })
}

/// The datagram frame stream of a WebSocket tunnel, which the device opens with the wire
/// version as its preamble: the device writes it (`preamble_deadline` is `None`), the relay
/// reads it by `preamble_deadline`.
fn frame_stream(
    stream: Stream,
    inbound: Inbound,
    outbound: Outbound,
    preamble_deadline: Option<Instant>,
) -> FrameStream {
    async move {
        let (mut reader, mut writer) = split(stream.compat());
        match preamble_deadline {
            None => write_preamble(&mut writer).await?,
            Some(deadline) => timeout_at(deadline, read_preamble(&mut reader))
                .await
                .map_err(|_| ConnectError::Timeout)??,
        }
        run_stream(reader, writer, inbound, outbound).await
    }
    .boxed()
}

/// Relay side: opens a stream for every request, runs the datagram frame stream the device
/// opens, whose end ends the tunnel, and drives the connection. The device must open that
/// stream and send its preamble within [`HANDSHAKE_DEADLINE`] of admission, or the tunnel
/// ends.
pub(crate) fn open_streams(
    socket: BoxedWebSocket,
    mut requests: mpsc::Receiver<StreamRequest>,
    inbound: Inbound,
    outbound: Outbound,
) -> Driver {
    let mut connection = Connection::new(
        WebSocketIo::new(socket),
        config(RELAY_STREAM_CEILING),
        Mode::Client,
    );
    let preamble_deadline = Instant::now() + HANDSHAKE_DEADLINE;
    Driver::spawn(async move {
        let mut pending: Option<StreamRequest> = None;
        let mut datagrams = Some((inbound, outbound));
        let mut frames: Option<FrameStream> = None;
        let mut unopened = Box::pin(sleep_until(preamble_deadline));
        poll_fn(|cx| {
            if datagrams.is_some() && unopened.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(ConnectError::Timeout));
            }
            if let Some(Poll::Ready(ended)) = frames.as_mut().map(|frames| frames.poll_unpin(cx)) {
                return Poll::Ready(ended);
            }
            loop {
                let request = match pending.take() {
                    Some(request) => request,
                    None => match requests.poll_recv(cx) {
                        Poll::Ready(Some(request)) => request,
                        Poll::Ready(None) => return Poll::Ready(Ok(())),
                        Poll::Pending => break,
                    },
                };
                match connection.poll_new_outbound(cx) {
                    Poll::Ready(Ok(stream)) => {
                        let _ = request.send(Ok(stream));
                    }
                    Poll::Ready(Err(ConnectionError::TooManyStreams)) => {
                        let _ = request.send(Err(ConnectError::Overloaded));
                    }
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error.into())),
                    Poll::Pending => {
                        pending = Some(request);
                        break;
                    }
                }
            }
            loop {
                match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(stream))) => match datagrams.take() {
                        Some((inbound, outbound)) => {
                            let mut started =
                                frame_stream(stream, inbound, outbound, Some(preamble_deadline));
                            if let Poll::Ready(ended) = started.poll_unpin(cx) {
                                return Poll::Ready(ended);
                            }
                            frames = Some(started);
                        }
                        None => debug!("dropped a stream the device opened"),
                    },
                    Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error.into())),
                    Poll::Ready(None) => return Poll::Ready(Ok(())),
                    Poll::Pending => break,
                }
            }
            Poll::Pending
        })
        .await
    })
}

/// A connection allowing `streams` streams of [`DEFAULT_CREDIT`] each and no window growth.
fn config(streams: usize) -> Config {
    let mut config = Config::default();
    config
        .set_max_num_streams(streams)
        .set_max_connection_receive_window(Some(streams * DEFAULT_CREDIT as usize));
    config
}

/// The tunnel's byte stream: WebSocket binary messages, a ping every [`KEEPALIVE_INTERVAL`],
/// and end of stream once the peer stays silent for [`SILENCE_TIMEOUT`].
struct WebSocketIo {
    socket: BoxedWebSocket,
    read: Bytes,
    keepalive: Interval,
    silence: Pin<Box<Sleep>>,
    ping_due: bool,
}

impl WebSocketIo {
    fn new(socket: BoxedWebSocket) -> Self {
        let mut keepalive = interval_at(Instant::now() + KEEPALIVE_INTERVAL, KEEPALIVE_INTERVAL);
        keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            socket,
            read: Bytes::new(),
            keepalive,
            silence: Box::pin(sleep(SILENCE_TIMEOUT)),
            ping_due: false,
        }
    }

    fn poll_keepalive(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.silence.as_mut().poll(cx).is_ready() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "tunnel peer stayed silent",
            ));
        }
        while self.keepalive.poll_tick(cx).is_ready() {
            self.ping_due = true;
        }
        if self.ping_due
            && let Poll::Ready(ready) = Pin::new(&mut self.socket).poll_ready(cx)
        {
            ready.map_err(io::Error::other)?;
            Pin::new(&mut self.socket)
                .start_send(Message::Ping(Bytes::new()))
                .map_err(io::Error::other)?;
            self.ping_due = false;
            self.poll_flush_pending(cx)?;
        }
        Ok(())
    }

    fn poll_flush_pending(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        match Pin::new(&mut self.socket).poll_flush(cx) {
            Poll::Ready(Err(error)) => Err(io::Error::other(error)),
            Poll::Ready(Ok(())) | Poll::Pending => Ok(()),
        }
    }
}

impl AsyncRead for WebSocketIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        this.poll_keepalive(cx)?;
        if output.is_empty() {
            return Poll::Ready(Ok(0));
        }
        while this.read.is_empty() {
            let Some(message) = ready!(this.socket.poll_next_unpin(cx)) else {
                return Poll::Ready(Ok(0));
            };
            this.silence
                .as_mut()
                .reset(Instant::now() + SILENCE_TIMEOUT);
            match message.map_err(io::Error::other)? {
                Message::Binary(bytes) => this.read = bytes,
                Message::Ping(_) | Message::Pong(_) => this.poll_flush_pending(cx)?,
                Message::Close(_) => return Poll::Ready(Ok(0)),
                Message::Text(_) | Message::Frame(_) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "tunnel requires binary messages",
                    )));
                }
            }
        }
        let count = output.len().min(this.read.len());
        output[..count].copy_from_slice(&this.read.split_to(count));
        Poll::Ready(Ok(count))
    }
}

impl AsyncWrite for WebSocketIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        ready!(Pin::new(&mut self.socket).poll_ready(cx)).map_err(io::Error::other)?;
        let count = data.len().min(MAX_MESSAGE);
        Pin::new(&mut self.socket)
            .start_send(Message::Binary(Bytes::copy_from_slice(&data[..count])))
            .map_err(io::Error::other)?;
        Poll::Ready(Ok(count))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket)
            .poll_flush(cx)
            .map_err(io::Error::other)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket)
            .poll_close(cx)
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use std::{future::poll_fn, task::Poll};

    use test_case::test_case;
    use tokio::{io::AsyncWriteExt, sync::oneshot, task::JoinHandle, time::Instant};
    use tokio_util::compat::FuturesAsyncReadCompatExt;
    use yamux::{Connection, Mode, Stream};

    use super::{DEVICE_STREAM_CEILING, RELAY_STREAM_CEILING, WebSocketIo, config};
    use crate::{
        ConnectError,
        client::{Tunnel, authenticate},
        control::Control,
        key::DeviceKey,
        quic_tunnel::tests::{admit_anyone, ready},
        relay_side,
        testing::{TEST_RELAY_HOST, memory_sockets, within},
        wire::{HANDSHAKE_DEADLINE, read_preamble, write_preamble},
    };

    const CLEAN_END: &[u8] = &[];
    const CUT_RECORD: &[u8] = &[0];

    /// Drives a raw yamux connection until it ends, handing over its first stream: one it
    /// opens when `open`, else the first the peer opens.
    fn drive(
        mut connection: Connection<WebSocketIo>,
        open: bool,
    ) -> (JoinHandle<()>, oneshot::Receiver<Stream>) {
        let (sender, stream) = oneshot::channel();
        let mut sender = Some(sender);
        let driver = tokio::spawn(poll_fn(move |cx| {
            if open
                && sender.is_some()
                && let Poll::Ready(Ok(stream)) = connection.poll_new_outbound(cx)
                && let Some(sender) = sender.take()
            {
                let _ = sender.send(stream);
            }
            loop {
                match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(stream))) => {
                        if let Some(sender) = sender.take().filter(|_| !open) {
                            let _ = sender.send(stream);
                        }
                    }
                    Poll::Ready(Some(Err(_)) | None) => return Poll::Ready(()),
                    Poll::Pending => return Poll::Pending,
                }
            }
        }));
        (driver, stream)
    }

    #[test_case(CLEAN_END ; "clean")]
    #[test_case(CUT_RECORD ; "inside_a_record")]
    #[tokio::test]
    async fn the_relay_finishing_the_frame_stream_ends_the_device_tunnel(tail: &[u8]) {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let mut control = Control::WebSocket(Box::pin(relay));
        let (tunnel, ()) = within(async {
            tokio::join!(
                Tunnel::handshake(device, &key, TEST_RELAY_HOST),
                admit_anyone(&mut control)
            )
        })
        .await;
        let mut tunnel = tunnel.unwrap();
        let Control::WebSocket(socket) = control else {
            unreachable!("the raw relay runs on a WebSocket");
        };
        let connection = Connection::new(
            WebSocketIo::new(socket),
            config(RELAY_STREAM_CEILING),
            Mode::Client,
        );
        let (_driver, stream) = drive(connection, false);
        let mut frames = within(stream).await.unwrap().compat();
        within(read_preamble(&mut frames)).await.unwrap();
        frames.write_all(tail).await.unwrap();
        within(frames.shutdown()).await.unwrap();
        let ended = within(tunnel.accept()).await;
        if tail.is_empty() {
            assert!(matches!(ended, Err(ConnectError::Closed)));
        } else {
            assert!(matches!(ended, Err(ConnectError::Io(_))));
        }
    }

    #[test_case(CLEAN_END ; "clean")]
    #[test_case(CUT_RECORD ; "inside_a_record")]
    #[tokio::test]
    async fn the_device_finishing_the_frame_stream_ends_the_relay_tunnel(tail: &[u8]) {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let public_key = key.public_key();
        let mut control = Control::WebSocket(Box::pin(device));
        let admitting = async {
            relay_side::accept(relay, TEST_RELAY_HOST)
                .await?
                .admit(&public_key, ready())
                .await
        };
        let (authenticated, relay) = within(async {
            tokio::join!(authenticate(&mut control, &key, TEST_RELAY_HOST), admitting)
        })
        .await;
        authenticated.unwrap();
        let mut relay = relay.unwrap();
        let mut packets = relay.take_packets().unwrap();
        let Control::WebSocket(socket) = control else {
            unreachable!("the raw device runs on a WebSocket");
        };
        let connection = Connection::new(
            WebSocketIo::new(socket),
            config(DEVICE_STREAM_CEILING),
            Mode::Server,
        );
        let (_driver, stream) = drive(connection, true);
        let mut frames = within(stream).await.unwrap().compat();
        write_preamble(&mut frames).await.unwrap();
        frames.write_all(tail).await.unwrap();
        within(frames.shutdown()).await.unwrap();
        within(relay.closed()).await;
        assert_eq!(within(packets.recv()).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_that_never_opens_the_frame_stream_loses_its_tunnel() {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let public_key = key.public_key();
        let mut control = Control::WebSocket(Box::pin(device));
        let admitting = async {
            relay_side::accept(relay, TEST_RELAY_HOST)
                .await?
                .admit(&public_key, ready())
                .await
        };
        let (authenticated, relay) =
            tokio::join!(authenticate(&mut control, &key, TEST_RELAY_HOST), admitting);
        authenticated.unwrap();
        let relay = relay.unwrap();
        let admitted = Instant::now();
        let Control::WebSocket(socket) = control else {
            unreachable!("the raw device runs on a WebSocket");
        };
        let connection = Connection::new(
            WebSocketIo::new(socket),
            config(DEVICE_STREAM_CEILING),
            Mode::Server,
        );
        let (_driver, _stream) = drive(connection, false);
        relay.closed().await;
        assert!(admitted.elapsed() >= HANDSHAKE_DEADLINE);
    }
}
