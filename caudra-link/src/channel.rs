use futures::{
    future::{BoxFuture, select},
    io::{AsyncRead, AsyncWrite},
    task::AtomicWaker,
};
use std::{
    collections::HashMap,
    io,
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
};
use yamux::Stream;

use crate::{
    CloseCode, LinkError, Result,
    clock::Liveness,
    control::{Control, Message},
    handshake::Permit,
    link::Termination,
};

#[derive(Default)]
pub(crate) struct Closures(Mutex<HashMap<u32, Arc<CloseReceipt>>>);

impl Closures {
    pub(crate) fn track(self: &Arc<Self>, stream: Stream) -> Result<TrackedStream> {
        let receipt = Arc::new(CloseReceipt::default());
        self.0
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?
            .insert(stream.id().val(), receipt.clone());
        Ok(TrackedStream {
            stream,
            receipt,
            registry: self.clone(),
        })
    }

    pub(crate) fn receive(&self, id: u32, code: CloseCode) -> Result<()> {
        if let Some(receipt) = self
            .0
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?
            .get(&id)
        {
            receipt.receive(code)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct CloseReceipt {
    code: Mutex<Option<CloseCode>>,
    waker: AtomicWaker,
}

impl CloseReceipt {
    fn receive(&self, code: CloseCode) -> Result<()> {
        let mut state = self
            .code
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?;
        if state.is_none() || *state == Some(CloseCode::Normal) {
            *state = Some(code);
        }
        drop(state);
        self.waker.wake();
        Ok(())
    }

    fn poll(&self, cx: &mut Context<'_>) -> io::Result<Option<CloseCode>> {
        self.waker.register(cx.waker());
        self.code
            .lock()
            .map(|code| code.clone())
            .map_err(|_| io::Error::other("channel state lock failed"))
    }
}

pub(crate) struct TrackedStream {
    stream: Stream,
    receipt: Arc<CloseReceipt>,
    registry: Arc<Closures>,
}

impl TrackedStream {
    pub(crate) fn id(&self) -> u32 {
        self.stream.id().val()
    }
}

impl Drop for TrackedStream {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.registry.0.lock() {
            registry.remove(&self.id());
        }
    }
}

impl AsyncRead for TrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_read(cx, bytes)
    }
}

impl AsyncWrite for TrackedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_close(cx)
    }
}

pub struct Channel {
    stream: TrackedStream,
    _permit: Permit,
    control: Control,
    closed: Arc<Termination>,
    liveness: Arc<Liveness>,
    eof: EndOfStream,
    announced_close: bool,
}

enum EndOfStream {
    Reading,
    Waiting(BoxFuture<'static, ()>),
    Failed,
}

fn unspecified_reset() -> io::Error {
    io::Error::other(LinkError::Protocol(
        "channel ended without a close advisory",
    ))
}

impl Channel {
    pub(crate) fn new(
        stream: TrackedStream,
        permit: Permit,
        control: Control,
        closed: Arc<Termination>,
        liveness: Arc<Liveness>,
    ) -> Self {
        Self {
            stream,
            _permit: permit,
            control,
            closed,
            liveness,
            eof: EndOfStream::Reading,
            announced_close: false,
        }
    }

    pub fn id(&self) -> u32 {
        self.stream.id()
    }

    pub fn abort(self, code: CloseCode) -> Result<()> {
        self.control.send(Message::ChannelClosed {
            channel: self.id().to_string(),
            code,
        })
    }
}

impl AsyncRead for Channel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        self.closed.check_open()?;
        if bytes.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if matches!(self.eof, EndOfStream::Failed) {
            return Poll::Ready(Err(unspecified_reset()));
        }
        let close = self.stream.receipt.poll(cx)?;
        if let Some(code) = &close
            && *code != CloseCode::Normal
        {
            return Poll::Ready(Err(io::Error::other(LinkError::Closed(code.clone()))));
        }
        let count = ready!(Pin::new(&mut self.stream).poll_read(cx, bytes))?;
        if count != 0 || close == Some(CloseCode::Normal) {
            return Poll::Ready(Ok(count));
        }
        if matches!(self.eof, EndOfStream::Reading) {
            #[cfg(debug_assertions)]
            crate::testing::began_awaiting_close_advisory(self.id());
            let liveness = self.liveness.clone();
            let closed = self.closed.closed();
            self.eof = EndOfStream::Waiting(Box::pin(async move {
                select(pin!(liveness.close_deadline()), pin!(closed)).await;
            }));
        }
        if let EndOfStream::Waiting(deadline) = &mut self.eof {
            ready!(deadline.as_mut().poll(cx));
        }
        self.closed.check_open()?;
        self.eof = EndOfStream::Failed;
        Poll::Ready(Err(unspecified_reset()))
    }
}

impl AsyncWrite for Channel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.closed.check_open()?;
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.closed.check_open()?;
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.closed.check_open()?;
        if !self.announced_close {
            self.control
                .send(Message::ChannelClosed {
                    channel: self.id().to_string(),
                    code: CloseCode::Normal,
                })
                .map_err(io::Error::other)?;
            self.announced_close = true;
        }
        Pin::new(&mut self.stream).poll_close(cx)
    }
}
