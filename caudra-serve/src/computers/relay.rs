//! Hub-side transport. The caller resolves the two nodes with the computer service scope.

use std::mem;
#[cfg(test)]
use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, to_bytes};
use axum::response::Response;
use caudra_computer::registry::transfer::{ImportTicket, Part, sha256_hex};
use caudra_storage::id::ComputerId;
use futures_util::{StreamExt, TryStreamExt};
use http::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use http::{Request, StatusCode};
use sha2::{Digest, Sha256};
use thiserror::Error;
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::transfer::{EXPORTS, IMPORTS};
use crate::node::{Caller, Node};

const STATUS_LIMIT: usize = 4096;

pub(crate) struct Relay<'a> {
    pub source: &'a dyn Node,
    pub export: ComputerId,
    pub target: &'a dyn Node,
    pub import: ComputerId,
    pub caller: &'a Caller,
    #[cfg(test)]
    pub pause_send: Option<Arc<Notify>>,
}

#[derive(Debug, Error)]
pub(crate) enum RelayError {
    #[error("transfer cancelled")]
    Cancelled,
    #[error("the source could not send the requested range ({0})")]
    Source(StatusCode),
    #[error("the target could not resume the transfer ({0})")]
    Target(StatusCode),
    #[error("the transfer ended before the target confirmed the expected bytes")]
    Incomplete,
    #[error("the source file changed during the transfer")]
    Changed,
    #[error("invalid transfer request: {0}")]
    Request(#[from] http::Error),
}

impl Relay<'_> {
    async fn received(&self, reply: Response, part: &Part) -> Result<u64, RelayError> {
        if !reply.status().is_success() {
            return Err(RelayError::Target(reply.status()));
        }
        let bytes = to_bytes(reply.into_body(), STATUS_LIMIT)
            .await
            .map_err(|_| RelayError::Incomplete)?;
        let ticket: ImportTicket =
            serde_json::from_slice(&bytes).map_err(|_| RelayError::Incomplete)?;
        ticket
            .received
            .get(&part.name)
            .copied()
            .filter(|n| ticket.import == self.import && *n <= part.size)
            .ok_or(RelayError::Incomplete)
    }

    /// Progress is cumulative bytes in this part and bytes/sec on this attempt. Only the
    /// destination can verify a resumed part's entire digest, including its earlier prefix.
    pub(crate) async fn copy_part(
        &self,
        part: &Part,
        cancel: &CancellationToken,
        progress: impl FnMut(u64, u64) + Send + 'static,
    ) -> Result<(), RelayError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(RelayError::Cancelled),
            result = self.stream(part, cancel.clone(), progress) => result,
        }
    }

    async fn stream(
        &self,
        part: &Part,
        cancel: CancellationToken,
        mut progress: impl FnMut(u64, u64) + Send + 'static,
    ) -> Result<(), RelayError> {
        if !part.known_name() || part.size == 0 {
            return Err(RelayError::Incomplete);
        }
        let import = format!("{IMPORTS}/{}", self.import);
        let status = Request::get(&import)
            .extension(self.caller.clone())
            .body(Body::empty())?;
        let offset = self.received(self.target.http(status).await, part).await?;
        if offset == part.size {
            return Ok(());
        }
        let request = Request::get(format!("{EXPORTS}/{}/parts/{}", self.export, part.name))
            .extension(self.caller.clone())
            .header(RANGE, format!("bytes={offset}-"))
            .body(Body::empty())?;
        let reply = self.source.http(request).await;
        let size = part.size;
        let range = format!("bytes {offset}-{}/{size}", size - 1);
        if reply.status() != StatusCode::PARTIAL_CONTENT
            || !reply
                .headers()
                .get(CONTENT_RANGE)
                .is_some_and(|value| value == &range)
        {
            return Err(RelayError::Source(reply.status()));
        }
        let (send, digest) = oneshot::channel();
        let mut send = Some(send);
        let mut hash = Sha256::new();
        let mut sent = offset;
        let started = Instant::now();
        let stream = reply
            .into_body()
            .into_data_stream()
            .inspect_ok(move |chunk| {
                hash.update(chunk);
                sent += chunk.len() as u64;
                let rate = (sent - offset) as f64 / started.elapsed().as_secs_f64();
                progress(sent, rate as u64);
                if sent == size
                    && let Some(send) = send.take()
                {
                    let _ = send.send(sha256_hex(mem::take(&mut hash)));
                }
            });
        #[cfg(test)]
        let stream = {
            let pause = self.pause_send.clone();
            let cancelled = cancel.clone();
            stream.then(move |chunk| {
                let pause = pause.clone();
                let cancelled = cancelled.clone();
                async move {
                    if let Some(ready) = pause {
                        ready.notify_one();
                        cancelled.cancelled().await;
                    }
                    chunk
                }
            })
        };
        let request = Request::put(format!("{import}/parts/{}", part.name))
            .extension(self.caller.clone())
            .header(CONTENT_RANGE, range)
            .header(CONTENT_LENGTH, size - offset)
            .body(Body::from_stream(
                stream.take_until(cancel.cancelled_owned()),
            ))?;
        if self.received(self.target.http(request).await, part).await? != size {
            return Err(RelayError::Incomplete);
        }
        let actual = digest.await.map_err(|_| RelayError::Incomplete)?;
        if offset == 0 && actual != part.sha256 {
            return Err(RelayError::Changed);
        }
        Ok(())
    }
}
