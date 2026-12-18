//! Bounded process-output ingestion and tail capture.
//!
//! Readers incrementally decode UTF-8 so code points split across OS reads are not corrupted, then
//! coalesce tiny reads to avoid flooding progress delivery. Resource limits use raw source bytes;
//! decoded replacement characters must not let malformed output evade the combined byte budget.

use crate::types::{OutputEvent, ShellStream};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::mpsc,
};
use workcell_output_filter::{RowRenderer, decode_utf8_prefix};

/// The newest rendered bytes kept of each stream.
pub const STREAM_CAPTURE_BYTES: usize = 1_048_576;
pub(crate) const FALLBACK_PREVIEW_BYTES: usize = 24 * 1024;
const CHUNK_BYTES: usize = 16 * 1024;
const CHUNK_IDLE_FLUSH: std::time::Duration = std::time::Duration::from_millis(10);
/// The raw bytes a command may write across both streams before it is killed.
pub const OUTPUT_LIMIT_BYTES: u64 = 100 * 1024 * 1024;
#[cfg(not(test))]
pub(crate) const COMBINED_OUTPUT_BYTES: u64 = OUTPUT_LIMIT_BYTES;
// Keep lifecycle coverage fast while exercising the same production limit path.
#[cfg(test)]
pub(crate) const COMBINED_OUTPUT_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const OUTPUT_CHANNEL_CAPACITY: usize = 32;

/// A stream's retained window once rendered, for a host that renders where the
/// command runs and finishes the capture elsewhere.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedStream {
    /// The window, decoded lossily where it cut a character.
    pub text: String,
    pub truncated: bool,
    pub redraws: u64,
}

/// Decodes one pipe's bytes as the shell tool does, holding back a character a
/// read cut in two.
#[derive(Default)]
pub struct StreamDecoder {
    pending: Vec<u8>,
}

impl StreamDecoder {
    pub fn push(&mut self, bytes: &[u8], text: &mut String) {
        self.pending.extend_from_slice(bytes);
        let consumed = decode_utf8_prefix(&self.pending, text);
        self.pending.drain(..consumed);
    }

    /// Decodes what a stream that ended held back, lossily.
    pub fn finish(&mut self, text: &mut String) {
        if !self.pending.is_empty() {
            text.push_str(&String::from_utf8_lossy(&std::mem::take(&mut self.pending)));
        }
    }
}

/// The retained window of one stream, rendered as a terminal would show it.
///
/// Rendering happens on the way in rather than on the way out. A bar that
/// redraws for the length of a build writes hundreds of kilobytes into a ring
/// that only holds one megabyte, so a reader that rendered afterwards would find
/// the frames intact and the output printed before them evicted. Rendering first
/// costs the ring the width of one row instead.
///
/// Exact byte counts are still reported, from `raw_bytes`, and progress
/// notifications are published before this point, so a host that wants every
/// frame still receives every frame.
#[derive(Default)]
pub(crate) struct Tail {
    bytes: VecDeque<u8>,
    renderer: RowRenderer,
    pub(crate) truncated: bool,
    /// Redraws a window rendered elsewhere absorbed.
    rendered_redraws: u64,
}

impl From<RenderedStream> for Tail {
    fn from(rendered: RenderedStream) -> Self {
        Self {
            bytes: rendered.text.into_bytes().into(),
            renderer: RowRenderer::default(),
            truncated: rendered.truncated,
            rendered_redraws: rendered.redraws,
        }
    }
}

impl Tail {
    /// The window after [`Tail::finish`].
    pub(crate) fn rendered(&self) -> RenderedStream {
        RenderedStream {
            text: self.text(),
            truncated: self.truncated,
            redraws: self.redraws(),
        }
    }

    pub(crate) fn push(&mut self, text: &str) {
        let mut rendered = String::new();
        self.renderer.push(text, &mut rendered);
        self.append(rendered.as_bytes());
    }

    /// Flushes the row still being rendered.
    ///
    /// A command that ends without a trailing newline always has one, and so
    /// does one whose bar was still redrawing when it exited.
    pub(crate) fn finish(&mut self) {
        let mut rendered = String::new();
        self.renderer.finish(&mut rendered);
        self.append(rendered.as_bytes());
    }

    /// Redraw frames absorbed by rendering, for disclosure to the caller.
    pub(crate) const fn redraws(&self) -> u64 {
        self.renderer
            .redraws()
            .saturating_add(self.rendered_redraws)
    }

    fn append(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // Retain the newest bytes because command failures and summaries conventionally appear last.
        if bytes.len() >= STREAM_CAPTURE_BYTES {
            self.bytes = bytes[bytes.len() - STREAM_CAPTURE_BYTES..]
                .iter()
                .copied()
                .collect();
            self.truncated = true;
            return;
        }
        while self.bytes.len() + bytes.len() > STREAM_CAPTURE_BYTES {
            self.bytes.pop_front();
            self.truncated = true;
        }
        self.bytes.extend(bytes);
    }
    /// The complete retained tail.
    ///
    /// Result rendering filters this rather than the model-facing preview, so a
    /// transformation sees the whole retained window and the preview budget is
    /// then spent on what survived.
    pub(crate) fn text(&self) -> String {
        self.preview(usize::MAX).0
    }

    pub(crate) fn preview(&self, limit: usize) -> (String, bool) {
        let all = self.bytes.iter().copied().collect::<Vec<_>>();
        let truncated = all.len() > limit;
        let slice = if truncated {
            &all[all.len() - limit..]
        } else {
            &all
        };
        // A byte-boundary cut may split a code point; lossy conversion keeps the preview valid UTF-8.
        (String::from_utf8_lossy(slice).into_owned(), truncated)
    }
}

pub(crate) async fn read_stream(
    mut reader: impl AsyncRead + Unpin,
    stream: ShellStream,
    sender: mpsc::Sender<OutputEvent>,
) {
    let mut buffer = [0_u8; CHUNK_BYTES];
    let mut decoder = StreamDecoder::default();
    let mut pending_text = String::new();
    let mut pending_raw_bytes = 0;
    loop {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        let count = if pending_text.is_empty() {
            read.await
        } else {
            tokio::select! {
                result = &mut read => result,
                // Flush interactive output promptly without emitting one progress event per tiny read.
                () = tokio::time::sleep(CHUNK_IDLE_FLUSH) => {
                    if !emit_remainder(
                        &mut pending_text,
                        &mut pending_raw_bytes,
                        stream,
                        &sender,
                    ).await {
                        return;
                    }
                    continue;
                }
            }
        };
        let Ok(count) = count else { break };
        if count == 0 {
            break;
        }
        pending_raw_bytes += count;
        decoder.push(&buffer[..count], &mut pending_text);
        if !emit_full_chunks(&mut pending_text, &mut pending_raw_bytes, stream, &sender).await {
            return;
        }
    }
    decoder.finish(&mut pending_text);
    let _ = emit_remainder(&mut pending_text, &mut pending_raw_bytes, stream, &sender).await;
}

async fn emit_full_chunks(
    text: &mut String,
    raw_bytes: &mut usize,
    stream: ShellStream,
    sender: &mpsc::Sender<OutputEvent>,
) -> bool {
    while text.len() >= CHUNK_BYTES {
        // String lengths are bytes, so retreat to a character boundary before splitting.
        let mut end = CHUNK_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let remainder = text.split_off(end);
        let chunk = std::mem::replace(text, remainder);
        if sender
            .send(OutputEvent {
                stream,
                text: chunk,
                // Raw bytes are charged once, even when decoding changed their rendered length.
                raw_bytes: std::mem::take(raw_bytes),
            })
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

async fn emit_remainder(
    text: &mut String,
    raw_bytes: &mut usize,
    stream: ShellStream,
    sender: &mpsc::Sender<OutputEvent>,
) -> bool {
    if text.is_empty() {
        return true;
    }
    sender
        .send(OutputEvent {
            stream,
            text: std::mem::take(text),
            raw_bytes: std::mem::take(raw_bytes),
        })
        .await
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::{AsyncRead, ReadBuf};

    struct TinyReads {
        bytes: Vec<u8>,
        offset: usize,
    }

    impl AsyncRead for TinyReads {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if let Some(byte) = self.bytes.get(self.offset).copied() {
                buffer.put_slice(&[byte]);
                self.offset += 1;
            }
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn tiny_reads_coalesce_into_bounded_exact_events() {
        let expected = "aé🙂".repeat(10_000);
        let raw = expected.as_bytes().to_vec();
        let raw_len = raw.len();
        let (sender, mut receiver) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let reader = tokio::spawn(read_stream(
            TinyReads {
                bytes: raw,
                offset: 0,
            },
            ShellStream::Stdout,
            sender,
        ));

        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            events.push(event);
        }
        reader.await.unwrap();

        assert!(events.len() <= raw_len.div_ceil(CHUNK_BYTES));
        assert!(events.iter().all(|event| event.text.len() <= CHUNK_BYTES));
        assert_eq!(
            events.iter().map(|event| event.raw_bytes).sum::<usize>(),
            raw_len
        );
        assert_eq!(
            events
                .into_iter()
                .map(|event| event.text)
                .collect::<String>(),
            expected
        );
    }
}
