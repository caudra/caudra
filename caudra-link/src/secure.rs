use bytes::Bytes;
use futures::{
    Sink, Stream,
    io::{AsyncRead, AsyncWrite},
};
use snow::TransportState;
use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};

use crate::{
    CloseCode, LinkError, MAX_PLAINTEXT, Result,
    clock::{Liveness, SystemClock},
    transport::Frames,
};

pub const REKEY_BYTES: u64 = 1024 * 1024 * 1024;
const TAG_BYTES: usize = 16;

pub(crate) struct SecureRecords {
    frames: Option<Frames>,
    noise: TransportState,
    sent: u64,
    received: u64,
    rekey_bytes: u64,
    pub(crate) liveness: Arc<Liveness>,
}

impl SecureRecords {
    pub(crate) fn new(frames: Frames, noise: TransportState) -> Self {
        Self {
            frames: Some(frames),
            noise,
            sent: 0,
            received: 0,
            rekey_bytes: REKEY_BYTES,
            liveness: Arc::new(Liveness::new(Box::new(SystemClock))),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_rekey_bytes(&mut self, bytes: u64) {
        self.rekey_bytes = bytes;
    }

    fn fail<T>(&mut self, error: LinkError) -> Result<T> {
        self.frames = None;
        Err(error)
    }
}

impl Stream for SecureRecords {
    type Item = Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(frames) = &mut self.frames else {
            return Poll::Ready(None);
        };
        let record = match ready!(Pin::new(frames).poll_next(cx)) {
            Some(Ok(record)) => record,
            Some(Err(error)) => return Poll::Ready(Some(self.fail(error))),
            None => return Poll::Ready(Some(self.fail(LinkError::Closed(CloseCode::LinkLost)))),
        };
        if record.len() <= TAG_BYTES || record.len() > MAX_PLAINTEXT + TAG_BYTES {
            return Poll::Ready(Some(self.fail(LinkError::Oversized)));
        }
        let mut plaintext = vec![0; record.len()];
        let length = match self.noise.read_message(&record, &mut plaintext) {
            Ok(length) => length,
            Err(error) => return Poll::Ready(Some(self.fail(error.into()))),
        };
        plaintext.truncate(length);
        if let Err(error) = self.liveness.progress() {
            return Poll::Ready(Some(self.fail(error)));
        }
        self.received += length as u64;
        if self.received >= self.rekey_bytes {
            self.noise.rekey_incoming();
            self.received = 0;
        }
        Poll::Ready(Some(Ok(plaintext.into())))
    }
}

impl Sink<Bytes> for SecureRecords {
    type Error = LinkError;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let Some(frames) = &mut self.frames else {
            return Poll::Ready(Err(LinkError::Closed(CloseCode::LinkLost)));
        };
        match ready!(Pin::new(frames).poll_ready(cx)) {
            Ok(()) => Poll::Ready(Ok(())),
            Err(error) => Poll::Ready(self.fail(error)),
        }
    }

    fn start_send(mut self: Pin<&mut Self>, plaintext: Bytes) -> Result<()> {
        if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT {
            return self.fail(LinkError::Oversized);
        }
        if self.frames.is_none() {
            return Err(LinkError::Closed(CloseCode::LinkLost));
        }
        let mut encrypted = vec![0; plaintext.len() + TAG_BYTES];
        let length = match self.noise.write_message(&plaintext, &mut encrypted) {
            Ok(length) => length,
            Err(error) => return self.fail(error.into()),
        };
        encrypted.truncate(length);
        self.sent += plaintext.len() as u64;
        if self.sent >= self.rekey_bytes {
            self.noise.rekey_outgoing();
            self.sent = 0;
        }
        let result = Pin::new(
            self.frames
                .as_mut()
                .ok_or(LinkError::Closed(CloseCode::LinkLost))?,
        )
        .start_send(encrypted.into());
        if let Err(error) = result {
            return self.fail(error);
        }
        Ok(())
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let Some(frames) = &mut self.frames else {
            return Poll::Ready(Err(LinkError::Closed(CloseCode::LinkLost)));
        };
        match ready!(Pin::new(frames).poll_flush(cx)) {
            Ok(()) => Poll::Ready(Ok(())),
            Err(error) => Poll::Ready(self.fail(error)),
        }
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let Some(frames) = &mut self.frames else {
            return Poll::Ready(Ok(()));
        };
        let result = ready!(Pin::new(frames).poll_close(cx));
        self.frames = None;
        Poll::Ready(result)
    }
}

pub(crate) struct SecureIo {
    records: SecureRecords,
    read: Bytes,
}

impl SecureIo {
    pub(crate) fn new(records: SecureRecords) -> Self {
        Self {
            records,
            read: Bytes::new(),
        }
    }
}

impl AsyncRead for SecureIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if output.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if self.read.is_empty() {
            let record = ready!(Pin::new(&mut self.records).poll_next(cx));
            self.read = record
                .ok_or_else(|| io::Error::other(LinkError::Closed(CloseCode::LinkLost)))?
                .map_err(io::Error::other)?;
        }
        let count = self.read.len().min(output.len());
        output[..count].copy_from_slice(&self.read.split_to(count));
        Poll::Ready(Ok(count))
    }
}

impl AsyncWrite for SecureIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[u8],
    ) -> Poll<io::Result<usize>> {
        if input.is_empty() {
            return Poll::Ready(Ok(0));
        }
        ready!(Pin::new(&mut self.records).poll_ready(cx)).map_err(io::Error::other)?;
        let count = input.len().min(MAX_PLAINTEXT);
        Pin::new(&mut self.records)
            .start_send(Bytes::copy_from_slice(&input[..count]))
            .map_err(io::Error::other)?;
        Poll::Ready(Ok(count))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.records)
            .poll_flush(cx)
            .map_err(io::Error::other)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.records)
            .poll_close(cx)
            .map_err(io::Error::other)
    }
}
