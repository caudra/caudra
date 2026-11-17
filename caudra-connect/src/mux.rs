use std::{
    future::{Future, poll_fn},
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::Bytes;
use futures::{
    Sink, StreamExt,
    io::{AsyncRead, AsyncWrite},
    stream::FuturesUnordered,
};
use tokio::{
    io::{AsyncRead as TokioRead, AsyncWrite as TokioWrite},
    sync::{
        mpsc::{self, error::TrySendError},
        oneshot,
    },
    task::JoinHandle,
    time::{Instant, Interval, MissedTickBehavior, Sleep, interval_at, sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt};
use tracing::debug;
use yamux::{Config, Connection, ConnectionError, DEFAULT_CREDIT, Mode, Stream};

use crate::{
    ConnectError, Result,
    wire::{
        HANDSHAKE_DEADLINE, KEEPALIVE_INTERVAL, MAX_MESSAGE, MAX_STREAMS, SILENCE_TIMEOUT,
        StreamOpen,
    },
};

/// yamux tears the whole connection down when a peer exceeds its stream limit, so the device
/// accepts twice the [`MAX_STREAMS`] the relay may open, as headroom for streams still closing.
const DEVICE_STREAM_CEILING: usize = 2 * MAX_STREAMS;
/// yamux gives every stream a receive window of at least [`DEFAULT_CREDIT`] (256 KiB) and
/// requires the connection's window to cover that for each stream it allows. The relay
/// buffers what a device sends for slow clients, so its tunnels allow 64 streams, 16 MiB per
/// tunnel at most, and open at most [`MAX_RELAY_STREAMS`] of them.
const RELAY_STREAM_CEILING: usize = 2 * MAX_RELAY_STREAMS;
/// Streams the relay opens at once on one tunnel, half its yamux ceiling, so streams still
/// closing never push yamux over it.
pub const MAX_RELAY_STREAMS: usize = 32;

pub type TunnelStream = Compat<Stream>;
pub(crate) type Opened = (StreamOpen, TunnelStream);
pub(crate) type StreamRequest = oneshot::Sender<Result<Stream>>;

pub(crate) struct Driver(JoinHandle<Result<()>>);

impl Driver {
    fn spawn(future: impl Future<Output = Result<()>> + Send + 'static) -> Self {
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
/// [`StreamOpen`] header has arrived.
pub(crate) fn accept_streams<S>(socket: WebSocketStream<S>, opened: mpsc::Sender<Opened>) -> Driver
where
    S: TokioRead + TokioWrite + Unpin + Send + 'static,
{
    let mut connection = Connection::new(
        WebSocketIo::new(socket),
        config(DEVICE_STREAM_CEILING),
        Mode::Server,
    );
    Driver::spawn(async move {
        let mut opening = FuturesUnordered::new();
        poll_fn(|cx| {
            loop {
                match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(stream))) => opening.push(read_header(stream)),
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

async fn read_header(stream: Stream) -> Result<Opened> {
    let mut stream = stream.compat();
    let open = timeout(HANDSHAKE_DEADLINE, StreamOpen::read_from(&mut stream))
        .await
        .map_err(|_| ConnectError::Timeout)??;
    Ok((open, stream))
}

/// Relay side: opens a stream for every request and drives the connection.
pub(crate) fn open_streams<S>(
    socket: WebSocketStream<S>,
    mut requests: mpsc::Receiver<StreamRequest>,
) -> Driver
where
    S: TokioRead + TokioWrite + Unpin + Send + 'static,
{
    let mut connection = Connection::new(
        WebSocketIo::new(socket),
        config(RELAY_STREAM_CEILING),
        Mode::Client,
    );
    Driver::spawn(async move {
        let mut pending: Option<StreamRequest> = None;
        poll_fn(|cx| {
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
                    Poll::Ready(Some(Ok(_))) => debug!("dropped a stream the device opened"),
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
struct WebSocketIo<S> {
    socket: WebSocketStream<S>,
    read: Bytes,
    keepalive: Interval,
    silence: Pin<Box<Sleep>>,
    ping_due: bool,
}

impl<S: TokioRead + TokioWrite + Unpin> WebSocketIo<S> {
    fn new(socket: WebSocketStream<S>) -> Self {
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

impl<S: TokioRead + TokioWrite + Unpin> AsyncRead for WebSocketIo<S> {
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

impl<S: TokioRead + TokioWrite + Unpin> AsyncWrite for WebSocketIo<S> {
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
