//! Uploads from the browser: a file's bytes streamed straight to disk, and the
//! check that tells the browser which of its paths an upload would replace.

use std::io::{self, ErrorKind, Read};
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use caudra_files::fs::confined::{self, MAX_UPLOAD_BYTES, Target};
use futures_util::StreamExt;
use http::header::CONTENT_LENGTH;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::{Access, ApiError, run};
use crate::node::NodeState;

const CHUNKS_IN_FLIGHT: usize = 8;
pub(super) const MAX_CHECK_PATHS: usize = 10_000;
pub(super) const TOO_MANY_PATHS: &str = "Check at most 10,000 paths at once";

#[derive(Deserialize)]
pub(super) struct UploadQuery {
    path: String,
    #[serde(default)]
    replace: bool,
}

#[derive(Serialize)]
pub(super) struct UploadReply {
    bytes: u64,
}

#[derive(Deserialize)]
pub(super) struct CheckRequest {
    paths: Vec<String>,
}

#[derive(Default, Serialize)]
pub(super) struct CheckReply {
    existing: Vec<String>,
    blocked: Vec<Blocked>,
}

#[derive(Serialize)]
struct Blocked {
    path: String,
    reason: String,
}

pub(super) async fn upload(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<UploadReply>), ApiError> {
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    if declared.is_some_and(|bytes| bytes > MAX_UPLOAD_BYTES) {
        return Err(confined::Error::UploadTooLarge.into());
    }
    let (sender, receiver) = mpsc::channel(CHUNKS_IN_FLIGHT);
    let received = Received {
        chunks: receiver,
        current: Bytes::new(),
        ended: false,
    };
    let written = run(state, id, Access::Write, move |root, _| {
        Ok(root.upload(&query.path, received, query.replace)?)
    });
    tokio::pin!(written);
    let bytes = tokio::select! {
        written = &mut written => written,
        () = forward(body, sender) => written.await,
    }?;
    Ok((StatusCode::CREATED, Json(UploadReply { bytes })))
}

pub(super) async fn check(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CheckRequest>,
) -> Result<Json<CheckReply>, ApiError> {
    if request.paths.len() > MAX_CHECK_PATHS {
        return Err(ApiError::bad(TOO_MANY_PATHS));
    }
    run(state, id, Access::Read, move |root, _| {
        let mut reply = CheckReply::default();
        for path in request.paths {
            match root.upload_target(&path) {
                Target::Free => (),
                Target::Exists => reply.existing.push(path),
                Target::Blocked(reason) => reply.blocked.push(Blocked { path, reason }),
            }
        }
        Ok(Json(reply))
    })
    .await
}

/// Hands `body` to the blocking writer chunk by chunk, then an empty chunk
/// once it ended whole. Stops once the writer is gone.
async fn forward(body: Body, sender: mpsc::Sender<io::Result<Bytes>>) {
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) if chunk.is_empty() => continue,
            Ok(chunk) => Ok(chunk),
            Err(error) => Err(io::Error::other(error)),
        };
        let failed = chunk.is_err();
        if sender.send(chunk).await.is_err() || failed {
            return;
        }
    }
    sender.send(Ok(Bytes::new())).await.ok();
}

/// The request body as a blocking reader. It ends only after the empty chunk
/// that [`forward`] sends once the body ended whole, so a request dropped
/// midway fails rather than leaving a cut file.
struct Received {
    chunks: mpsc::Receiver<io::Result<Bytes>>,
    current: Bytes,
    ended: bool,
}

impl Read for Received {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            if self.ended {
                return Ok(0);
            }
            match self.chunks.blocking_recv() {
                Some(Ok(chunk)) if chunk.is_empty() => self.ended = true,
                Some(Ok(chunk)) => self.current = chunk,
                Some(Err(error)) => return Err(error),
                None => return Err(ErrorKind::UnexpectedEof.into()),
            }
        }
        let count = buffer.len().min(self.current.len());
        buffer[..count].copy_from_slice(&self.current.split_to(count));
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read};

    use axum::body::{Body, Bytes};
    use futures_util::stream;
    use tokio::sync::mpsc;

    use super::{CHUNKS_IN_FLIGHT, Received, forward};

    const HALVES: [&[u8]; 2] = [b"whole ", b"body"];
    const WHOLE: &str = "whole body";
    const CUT: &str = "the browser went away";

    fn received(chunks: mpsc::Receiver<std::io::Result<Bytes>>) -> Received {
        Received {
            chunks,
            current: Bytes::new(),
            ended: false,
        }
    }

    /// What the blocking reader reads of `body` once [`forward`] sent it all.
    fn read(body: Body) -> std::io::Result<String> {
        let (sender, receiver) = mpsc::channel(CHUNKS_IN_FLIGHT);
        futures_lite::future::block_on(forward(body, sender));
        let mut text = String::new();
        received(receiver).read_to_string(&mut text)?;
        Ok(text)
    }

    #[test]
    fn a_whole_body_reads_to_its_end() {
        let chunks = HALVES.map(|half| Ok::<_, std::io::Error>(Bytes::from_static(half)));
        assert_eq!(
            read(Body::from_stream(stream::iter(chunks))).unwrap(),
            WHOLE
        );
    }

    #[test]
    fn a_body_that_failed_midway_fails_the_read() {
        let chunks = [
            Ok(Bytes::from_static(HALVES[0])),
            Err(std::io::Error::other(CUT)),
        ];
        let error = read(Body::from_stream(stream::iter(chunks))).unwrap_err();
        assert!(error.to_string().contains(CUT), "{error}");
    }

    #[test]
    fn a_request_dropped_before_its_end_fails_the_read() {
        let (sender, receiver) = mpsc::channel(CHUNKS_IN_FLIGHT);
        sender.try_send(Ok(Bytes::from_static(HALVES[0]))).unwrap();
        drop(sender);
        let error = received(receiver).read_to_end(&mut Vec::new()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    }
}
