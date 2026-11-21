//! A request stream over quinn's streams for a client that must know its
//! last bytes arrived before it closes the connection: finishing its send
//! half waits until the server acknowledged everything it carried, or
//! stopped it, which h3_quinn's streams cannot tell.

use std::error::Error as StdError;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures_util::future::BoxFuture;
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use hyper::body::{Buf, Bytes};
use quinn::{Chunk, ReadError, RecvStream, SendStream, StoppedError, VarInt};
use thiserror::Error;
use tokio_util::sync::ReusableBoxFuture;

/// What a write h3 hands on before the last one went out fails with, as
/// h3_quinn's streams fail it: h3 never does so, and closes the connection
/// if it ever did.
const NOT_READY: &str = "HTTP/3 sent on a QUIC stream before its last write went out";

type Acknowledged = BoxFuture<'static, Result<Option<VarInt>, StoppedError>>;
type Reading = ReusableBoxFuture<'static, (RecvStream, Result<Option<Chunk>, ReadError>)>;

#[derive(Debug, Error)]
#[error("QUIC stream {0} has an ID HTTP/3 cannot name")]
struct UnnamedStream(u64);

fn unknown(error: impl StdError + Send + Sync + 'static) -> StreamErrorIncoming {
    StreamErrorIncoming::Unknown(Box::new(error))
}

/// Both halves of a request stream.
pub(crate) struct AckedBidi<B: Buf> {
    send: AckedSend<B>,
    receive: ChunkedRecv,
}

impl<B: Buf> AckedBidi<B> {
    pub(crate) fn new(send: SendStream, receive: RecvStream) -> Result<Self, StreamErrorIncoming> {
        let quic_id = u64::from(send.id());
        let id = StreamId::try_from(quic_id).map_err(|_| unknown(UnnamedStream(quic_id)))?;
        Ok(Self {
            send: AckedSend {
                stream: send,
                id,
                writing: None,
                acknowledged: None,
            },
            receive: ChunkedRecv {
                stream: Some(receive),
                reading: None,
                id,
            },
        })
    }
}

/// A send half whose finish lasts until the peer acknowledged every byte.
pub(crate) struct AckedSend<B: Buf> {
    stream: SendStream,
    id: StreamId,
    writing: Option<WriteBuf<B>>,
    acknowledged: Option<Acknowledged>,
}

impl<B: Buf> quic::SendStream<B> for AckedSend<B> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        if let Some(writing) = &mut self.writing {
            while writing.has_remaining() {
                let written = ready!(Pin::new(&mut self.stream).poll_write(cx, writing.chunk()))
                    .map_err(unknown)?;
                writing.advance(written);
            }
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }

    fn send_data<T: Into<WriteBuf<B>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        if self.writing.is_some() {
            return Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::InternalError(NOT_READY.to_owned()),
            });
        }
        self.writing = Some(data.into());
        Ok(())
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        ready!(self.poll_ready(cx))?;
        let acknowledged = match &mut self.acknowledged {
            Some(acknowledged) => acknowledged,
            None => {
                self.stream.finish().map_err(unknown)?;
                self.acknowledged.insert(Box::pin(self.stream.stopped()))
            }
        };
        ready!(acknowledged.as_mut().poll(cx)).map_err(unknown)?;
        Poll::Ready(Ok(()))
    }

    fn reset(&mut self, reset_code: u64) {
        let _ = self
            .stream
            .reset(VarInt::from_u64(reset_code).unwrap_or(VarInt::MAX));
    }

    fn send_id(&self) -> StreamId {
        self.id
    }
}

/// A receive half that hands on the chunks quinn read.
pub(crate) struct ChunkedRecv {
    /// The stream, while no read holds it.
    stream: Option<RecvStream>,
    reading: Option<Reading>,
    id: StreamId,
}

impl quic::RecvStream for ChunkedRecv {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        if let Some(mut stream) = self.stream.take() {
            let read = async move {
                let chunk = stream.read_chunk(usize::MAX, true).await;
                (stream, chunk)
            };
            match &mut self.reading {
                Some(reading) => reading.set(read),
                None => self.reading = Some(ReusableBoxFuture::new(read)),
            }
        }
        let Some(reading) = &mut self.reading else {
            return Poll::Ready(Ok(None));
        };
        let (stream, chunk) = ready!(reading.poll(cx));
        self.stream = Some(stream);
        Poll::Ready(
            chunk
                .map(|chunk| chunk.map(|chunk| chunk.bytes))
                .map_err(unknown),
        )
    }

    fn stop_sending(&mut self, error_code: u64) {
        if let Some(stream) = &mut self.stream {
            let _ = stream.stop(VarInt::from_u64(error_code).unwrap_or(VarInt::MAX));
        }
    }

    fn recv_id(&self) -> StreamId {
        self.id
    }
}

impl<B: Buf> quic::SendStream<B> for AckedBidi<B> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_ready(cx)
    }

    fn send_data<T: Into<WriteBuf<B>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        self.send.send_data(data)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.send.reset(reset_code);
    }

    fn send_id(&self) -> StreamId {
        self.send.id
    }
}

impl<B: Buf> quic::RecvStream for AckedBidi<B> {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        self.receive.poll_data(cx)
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.receive.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.receive.id
    }
}

impl<B: Buf> quic::BidiStream<B> for AckedBidi<B> {
    type SendStream = AckedSend<B>;
    type RecvStream = ChunkedRecv;

    fn split(self) -> (Self::SendStream, Self::RecvStream) {
        (self.send, self.receive)
    }
}
