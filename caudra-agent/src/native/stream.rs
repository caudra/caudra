//! A session's events as a remote front end receives them: the encoder the event hub writes each
//! one with for a link, and the mirror that keeps a front end's copy of the session current.
//!
//! An event goes out as a [`WireFrame`] and a boundary as a [`WireBoundaryFrame`] carrying the
//! whole snapshot. No frame is larger than [`NATIVE_FRAME_BYTES`]: a large tool output or
//! subagent transcript goes out as a reference the front end reads in chunks, and any other
//! frame still over the cap goes out as a [`WireFrameRef`] to the whole frame. Only a link that
//! falls behind its budget is cut to a resync, after which the front end installs a fresh
//! snapshot and hears no event from before it again.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::buffer::BufferTap;
use super::event::{WireEnvelope, WireEvent};
use super::frame::{DecodedFrame, NativeDecoder, NativeError, WireFrame};
use super::host::WireHostSections;
use super::payload::{WireLarge, WireValueChunk, WireValueRef};
use super::report::WireTabSections;
use super::snapshot::{WireBoundaryFrame, WireSnapshot};
use crate::session::{EventEncoder, SequencedEnvelope, SessionEvent, SessionSnapshot};

/// The most bytes one frame of the native wire takes (S12).
pub const NATIVE_FRAME_BYTES: usize = 16 * 1024;
/// The most bytes of referenced values a link's encoder holds before it releases the oldest.
const HELD_VALUE_BYTES: usize = 32 * 1024 * 1024;
/// What a reply frame takes around the text of the chunk it carries.
const CHUNK_HEADROOM_BYTES: usize = 1024;
/// The most bytes a chunk's text takes once escaped into its frame.
const VALUE_CHUNK_BYTES: usize = NATIVE_FRAME_BYTES - CHUNK_HEADROOM_BYTES;

const BOUNDARY_KEY: &str = "snapshot";
pub(super) const FRAME_REF_KEY: &str = "frame";

/// What a boundary frame reads beside the session's snapshot: the host's sections and the
/// attachment's tab sections. It runs under the session's publication lock, so it must never
/// publish to the session or wait on what does.
pub trait BoundarySections: Send + Sync {
    fn host(&self) -> WireHostSections;
    fn tab(&self) -> WireTabSections;
}

/// The values a link was sent references to, oldest first, until newer ones take them past
/// [`HELD_VALUE_BYTES`]. The newest stays whatever its size.
#[derive(Default)]
struct HeldValues {
    next_id: u64,
    bytes: usize,
    values: VecDeque<(u64, String)>,
}

impl HeldValues {
    /// Holds `large`'s JSON and leaves a reference to it in its place.
    fn hold<T: Serialize>(&mut self, large: &mut WireLarge<T>) -> serde_json::Result<()> {
        let WireLarge::Inline(value) = large else {
            return Ok(());
        };
        *large = WireLarge::Reference(self.hold_json(serde_json::to_string(value)?));
        Ok(())
    }

    fn hold_json(&mut self, json: String) -> WireValueRef {
        let reference = WireValueRef {
            id: self.next_id,
            length: json.len(),
        };
        self.next_id += 1;
        self.bytes += json.len();
        self.values.push_back((reference.id, json));
        while self.bytes > HELD_VALUE_BYTES
            && self.values.len() > 1
            && let Some((_, released)) = self.values.pop_front()
        {
            self.bytes -= released.len();
        }
        reference
    }

    fn read(&self, reference: &WireValueRef, start: usize) -> Option<WireValueChunk> {
        let index = self
            .values
            .binary_search_by_key(&reference.id, |(id, _)| *id)
            .ok()?;
        let rest = self.values[index].1.get(start..)?;
        Some(WireValueChunk {
            start,
            text: rest[..chunk_len(rest)].to_owned(),
        })
    }
}

/// The bytes of `text`'s first chunk: as many characters as take at most [`VALUE_CHUNK_BYTES`]
/// once escaped into a frame.
fn chunk_len(text: &str) -> usize {
    let mut escaped = 0;
    text.char_indices()
        .take_while(|(_, character)| {
            escaped += escaped_bytes(*character);
            escaped <= VALUE_CHUNK_BYTES
        })
        .last()
        .map_or(0, |(offset, character)| offset + character.len_utf8())
}

/// `text` in chunks that each fit a frame once escaped into it, as a held value's chunks do.
pub fn frame_chunks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    iter::from_fn(move || {
        let (chunk, after) = rest.split_at(chunk_len(rest));
        rest = after;
        (!chunk.is_empty()).then_some(chunk)
    })
}

/// The bytes `character` takes inside a JSON string.
fn escaped_bytes(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        control if control < ' ' => 6,
        other => other.len_utf8(),
    }
}

/// A frame over [`NATIVE_FRAME_BYTES`] even with its large values held, sent in its place: a
/// reference to the whole frame's JSON, which the front end reads before it applies the frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFrameRef {
    pub frame: WireValueRef,
}

/// Writes each event a link subscribes to as the native frame a front end reads, and holds the
/// values and frames it sent references to for the front end to read.
pub struct NativeEncoder {
    sections: Arc<dyn BoundarySections>,
    held: Mutex<HeldValues>,
    buffers: Option<BufferTap>,
}

impl NativeEncoder {
    pub fn new(sections: Arc<dyn BoundarySections>) -> Self {
        Self {
            sections,
            held: Mutex::default(),
            buffers: None,
        }
    }

    /// This encoder, telling `buffers` of each live buffer it sends and each call that settles.
    pub fn following(self, buffers: BufferTap) -> Self {
        Self {
            buffers: Some(buffers),
            ..self
        }
    }

    /// A chunk of a value or frame this link was sent a reference to, from byte `start` of its
    /// JSON: empty past its end, and `None` once newer values released it or when no character
    /// starts at `start`.
    pub fn read(&self, reference: &WireValueRef, start: usize) -> Option<WireValueChunk> {
        self.held().read(reference, start)
    }

    fn held(&self) -> MutexGuard<'_, HeldValues> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The frame `event` goes out as, its large value held for the link when inline it would
    /// take the frame over the cap.
    fn event_frame(&self, event: &SequencedEnvelope) -> serde_json::Result<Vec<u8>> {
        let mut frame = WireFrame::from(event);
        if let Some(buffers) = &self.buffers {
            buffers.tell(event, &frame);
        }
        let inline = serde_json::to_vec(&frame)?;
        if inline.len() <= NATIVE_FRAME_BYTES {
            return Ok(inline);
        }
        let mut held = self.held();
        match &mut frame.envelope.event {
            WireEvent::ToolDone(done) => match &mut done.model_output {
                Some(output) => held.hold(output)?,
                None => return Ok(inline),
            },
            WireEvent::ToolOutput { content, .. } => held.hold(content)?,
            WireEvent::SubagentHistory { messages, .. } => held.hold(messages)?,
            _ => return Ok(inline),
        }
        serde_json::to_vec(&frame)
    }

    fn boundary_frame(&self, snapshot: &SessionSnapshot) -> serde_json::Result<Vec<u8>> {
        let frame = WireBoundaryFrame {
            snapshot: WireSnapshot::new(snapshot, self.sections.host(), self.sections.tab()),
        };
        if let Some(buffers) = &self.buffers {
            buffers.tell_snapshot(snapshot, &frame.snapshot.session);
        }
        serde_json::to_vec(&frame)
    }

    /// The frame a link installs `snapshot` from as it subscribes or resubscribes: a boundary
    /// frame, sent as a [`WireFrameRef`] when it is over the cap.
    pub fn snapshot_frame(&self, snapshot: &SessionSnapshot) -> io::Result<Vec<u8>> {
        self.fit(self.boundary_frame(snapshot).map_err(io::Error::other)?)
    }

    /// Holds `json` for the link to read, under the reference it answers.
    pub fn hold(&self, json: String) -> WireValueRef {
        self.held().hold_json(json)
    }

    /// `frame`'s JSON when it fits in [`NATIVE_FRAME_BYTES`], else a [`WireFrameRef`] to it,
    /// held for the link to read.
    pub fn fit(&self, frame: Vec<u8>) -> io::Result<Vec<u8>> {
        if frame.len() <= NATIVE_FRAME_BYTES {
            return Ok(frame);
        }
        let json = String::from_utf8(frame).map_err(io::Error::other)?;
        let frame = self.held().hold_json(json);
        serde_json::to_vec(&WireFrameRef { frame }).map_err(io::Error::other)
    }
}

impl EventEncoder for NativeEncoder {
    fn encode(&self, event: &SessionEvent, output: &mut dyn Write) -> io::Result<()> {
        let frame = match event {
            SessionEvent::Envelope(event) => self.event_frame(event),
            SessionEvent::Boundary(snapshot) => self.boundary_frame(snapshot),
        }
        .map_err(io::Error::other)?;
        output.write_all(&self.fit(frame)?)
    }
}

/// `frame` as the host wrote it before [`NativeEncoder::fit`], read in chunks with `read` when
/// it came as a [`WireFrameRef`].
pub fn resolve_frame(
    frame: Value,
    read: impl FnMut(&WireValueRef, usize) -> Option<WireValueChunk>,
) -> Result<Value, NativeError> {
    if frame.get(FRAME_REF_KEY).is_none() {
        return Ok(frame);
    }
    let WireFrameRef { frame } = serde_json::from_value(frame)?;
    WireLarge::<Value>::Reference(frame).resolve(read)
}

/// One frame of a session's native stream.
#[derive(Debug)]
pub enum StreamFrame {
    Event(Box<DecodedFrame>),
    Boundary(Box<WireBoundaryFrame>),
}

impl NativeDecoder {
    /// Reads a frame of a session's stream, an event or a boundary, reading one sent as a
    /// [`WireFrameRef`] with `read` first.
    pub fn decode_stream(
        &mut self,
        bytes: &[u8],
        read: impl FnMut(&WireValueRef, usize) -> Option<WireValueChunk>,
    ) -> Result<StreamFrame, NativeError> {
        self.decode_held(resolve_frame(serde_json::from_slice(bytes)?, read)?)
    }

    pub(super) fn decode_held(&mut self, frame: Value) -> Result<StreamFrame, NativeError> {
        if frame.get(BOUNDARY_KEY).is_some() {
            return Ok(StreamFrame::Boundary(Box::new(serde_json::from_value(
                frame,
            )?)));
        }
        self.decode_value(frame)
            .map(|frame| StreamFrame::Event(Box::new(frame)))
    }
}

#[derive(Debug, Error)]
pub enum MirrorError {
    /// The stream skipped or repeated a frame: the front end resyncs, never guesses.
    #[error("native stream went from sequence {held} to {sequence}")]
    Gap { held: u64, sequence: u64 },
    #[error(transparent)]
    Native(#[from] NativeError),
}

/// What a frame did to a [`NativeMirror`].
#[derive(Debug)]
pub enum Mirrored {
    /// An event the front end shows, folded in.
    Event(Box<WireEnvelope>),
    /// An optional event this build does not know, counted past.
    Skipped,
    /// A boundary's snapshot, installed in place of the one held.
    Installed,
}

/// A front end's copy of a session over a native stream: the snapshot it installed, kept
/// current by every frame after it, in order.
pub struct NativeMirror {
    snapshot: WireSnapshot,
    decoder: NativeDecoder,
}

impl NativeMirror {
    pub fn new(snapshot: WireSnapshot) -> Self {
        Self {
            snapshot,
            decoder: NativeDecoder::default(),
        }
    }

    pub fn snapshot(&self) -> &WireSnapshot {
        &self.snapshot
    }

    /// Applies the frame after the last one applied, reading one sent as a [`WireFrameRef`]
    /// with `read` first.
    pub fn apply(
        &mut self,
        bytes: &[u8],
        read: impl FnMut(&WireValueRef, usize) -> Option<WireValueChunk>,
    ) -> Result<Mirrored, MirrorError> {
        let frame = self.decoder.decode_stream(bytes, read)?;
        let held = self.snapshot.session.sequence;
        let sequence = match &frame {
            StreamFrame::Event(event) => event.sequence,
            StreamFrame::Boundary(boundary) => boundary.snapshot.session.sequence,
        };
        if sequence != held + 1 {
            return Err(MirrorError::Gap { held, sequence });
        }
        Ok(match frame {
            StreamFrame::Boundary(boundary) => {
                self.snapshot.install(*boundary);
                Mirrored::Installed
            }
            StreamFrame::Event(event) => match event.envelope {
                Some(envelope) => {
                    self.snapshot.session.observe(sequence, &envelope);
                    Mirrored::Event(Box::new(envelope))
                }
                None => {
                    self.snapshot.session.sequence = sequence;
                    Mirrored::Skipped
                }
            },
        })
    }

    /// Installs the snapshot a link resubscribed at once the hub cut it to a resync. Nothing
    /// the session published before it reaches the front end again.
    pub fn resync(&mut self, snapshot: WireSnapshot) {
        self.snapshot = snapshot;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_providers::Message;
    use serde::de::DeserializeOwned;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::native::event::tests::tool_done;
    use crate::native::project::Project;
    use crate::native::snapshot::tests::{host_sections, tab_sections};
    use crate::session::{NETWORK_BUDGET_BYTES, RemoteEvent, RemoteSubscription, SessionEvents};
    use crate::types::{AgentEvent, Envelope, ToolOutput};

    const RUN: u64 = 3;
    const BOUNDARY_RUN: u64 = 9;
    const REWRITE_GENERATION: u64 = 4;
    /// The largest tool output measured for S12, 1.43 MB, rounded up.
    const LARGE_OUTPUT_BYTES: usize = 1_500_000;
    /// A line that takes more bytes escaped than raw, with characters of every UTF-8 width.
    const OUTPUT_LINE: &str = "a \"quoted\" path\\to é ✓ 😀\t\u{1}\n";
    const SMALL_OUTPUT: &str = "ok";
    const TOOL_ID: &str = "tool-1";
    const SAID: &str = "said";
    const NOTICE: &str = "missed while cut";
    const STALLED_EVENTS: usize = 4;
    const HEALTHY_CUT: &str = "a link that writes what it takes must hear every event";
    const NEVER_CUT: &str = "a link that holds its budget unwritten must be cut to a resync";
    const REINSTALL_DIVERGED: &str =
        "a front end that resynced must hold what one that never fell behind holds";
    const REPLAYED: &str = "a front end that resynced must hear nothing from before its snapshot";
    const LARGE_EVENT_CUT: &str =
        "a value over the frame cap must reach a healthy link as a reference, with no resync";
    const NOT_A_REFERENCE: &str = "a value over the frame cap must reach a link as a reference";
    const INLINE_LOST: &str = "a value that fits in a frame must stay inline";
    const READ_DIVERGED: &str = "a referenced value must read back byte for byte";
    const OVER_THE_CAP: &str = "no frame a link takes may exceed the frame cap";
    const FRAME_CUT: &str =
        "a frame over the cap must reach a healthy link as a reference to it, with no resync";
    const RELEASED: &str = "a value released for newer ones must fail to resolve";

    struct Sections;

    impl BoundarySections for Sections {
        fn host(&self) -> WireHostSections {
            host_sections()
        }

        fn tab(&self) -> WireTabSections {
            tab_sections()
        }
    }

    /// Host sections that take a boundary frame over the cap.
    struct LargeSections;

    impl BoundarySections for LargeSections {
        fn host(&self) -> WireHostSections {
            let mut host = host_sections();
            host.effective_model.model = large_output();
            host
        }

        fn tab(&self) -> WireTabSections {
            tab_sections()
        }
    }

    fn encoder() -> Arc<NativeEncoder> {
        Arc::new(NativeEncoder::new(Arc::new(Sections)))
    }

    fn said(text: &str) -> Envelope {
        Envelope {
            event: AgentEvent::TextDelta { text: text.into() },
            subagent: None,
            run_id: RUN,
            workflow: None,
            task: None,
        }
    }

    fn hub() -> SessionEvents {
        SessionEvents::new(SessionSnapshot {
            first_run_id: RUN,
            run_id: RUN,
            ..SessionSnapshot::default()
        })
    }

    /// A front end's mirror of what `remote` subscribed at.
    fn mirror(remote: &RemoteSubscription) -> NativeMirror {
        NativeMirror::new(WireSnapshot::new(
            &remote.snapshot,
            host_sections(),
            tab_sections(),
        ))
    }

    /// Applies every frame `remote` holds, as a link that writes each before the next, with
    /// the events the front end shows.
    fn drain(remote: &RemoteSubscription, mirror: &mut NativeMirror) -> (Vec<Value>, bool) {
        let mut shown = Vec::new();
        while let Ok(event) = remote.try_recv() {
            match event {
                RemoteEvent::Envelope(frame) => {
                    if let Mirrored::Event(envelope) =
                        mirror.apply(&frame.bytes, |_, _| None).unwrap()
                    {
                        shown.push(serde_json::to_value(envelope).unwrap());
                    }
                }
                RemoteEvent::Resync { .. } => return (shown, true),
            }
        }
        (shown, false)
    }

    /// The bytes one frame of `envelope` takes, early in the stream.
    fn frame_bytes(envelope: &Envelope) -> usize {
        let mut bytes = Vec::new();
        encoder()
            .encode(
                &SessionEvent::Envelope(SequencedEnvelope {
                    sequence: 1,
                    epoch: 0,
                    envelope: Arc::new(envelope.clone()),
                }),
                &mut bytes,
            )
            .unwrap();
        bytes.len()
    }

    fn session_json(mirror: &NativeMirror) -> Value {
        serde_json::to_value(&mirror.snapshot().session).unwrap()
    }

    /// A link that stalls is cut to a resync while a healthy one hears everything. Once the
    /// stalled one resubscribed and reinstalled, it holds what the healthy one holds through the
    /// boundary and the events after it, and never hears what was published while it was cut.
    #[test]
    fn a_stalled_link_resyncs_and_reinstalls_what_a_healthy_one_holds() {
        let hub = hub();
        let healthy = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder());
        let mut healthy_mirror = mirror(&healthy);
        hub.publish(said(SAID)).unwrap();
        let (shown, cut) = drain(&healthy, &mut healthy_mirror);
        assert!(!cut && shown.len() == 1, "{HEALTHY_CUT}");
        let one_frame = frame_bytes(&said(NOTICE));
        let stalled = hub.subscribe_remote(one_frame, encoder());
        let mut stalled_mirror = mirror(&stalled);
        let mut unwritten = Vec::new();
        for _ in 0..STALLED_EVENTS {
            hub.publish(said(NOTICE)).unwrap();
            if let Ok(event) = stalled.try_recv() {
                unwritten.push(event);
            }
        }
        let cut = unwritten
            .iter()
            .any(|event| matches!(event, RemoteEvent::Resync { .. }));
        drop(unwritten);
        let resubscribed = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder());
        stalled_mirror.resync(mirror(&resubscribed).snapshot().clone());
        hub.reset_with(None, BOUNDARY_RUN, REWRITE_GENERATION, None, || {});
        hub.publish(said(SAID)).unwrap();
        let (healthy_shown, healthy_cut) = drain(&healthy, &mut healthy_mirror);
        let (resynced_shown, resynced_cut) = drain(&resubscribed, &mut stalled_mirror);

        assert!(cut, "{NEVER_CUT}");
        assert!(!healthy_cut && !resynced_cut, "{HEALTHY_CUT}");
        assert_eq!(
            session_json(&stalled_mirror),
            session_json(&healthy_mirror),
            "{REINSTALL_DIVERGED}"
        );
        assert_eq!(
            session_json(&stalled_mirror),
            serde_json::to_value(hub.snapshot().project()).unwrap(),
            "{REINSTALL_DIVERGED}"
        );
        assert!(
            healthy_shown.len() > resynced_shown.len(),
            "{REPLAYED}: {resynced_shown:?}"
        );
        assert!(
            !resynced_shown
                .iter()
                .any(|shown| shown["event"]["body"]["text"] == json!(NOTICE)),
            "{REPLAYED}: {resynced_shown:?}"
        );
    }

    fn large_output() -> String {
        OUTPUT_LINE.repeat(LARGE_OUTPUT_BYTES.div_ceil(OUTPUT_LINE.len()))
    }

    fn published(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            ..said(SAID)
        }
    }

    fn done_with(model_output: &str) -> AgentEvent {
        let mut done = tool_done(ToolOutput::Batch {
            entries: Vec::new(),
            text: String::new(),
        });
        done.model_output = Some(model_output.to_owned());
        AgentEvent::ToolDone(Box::new(done))
    }

    fn output_of(content: &str) -> AgentEvent {
        AgentEvent::ToolOutput {
            id: TOOL_ID.to_owned(),
            content: content.to_owned(),
        }
    }

    fn subagent_history_of(text: &str) -> AgentEvent {
        AgentEvent::SubagentHistory {
            task_id: TOOL_ID.to_owned(),
            parent_tool_use_id: TOOL_ID.to_owned(),
            root_tool_use_id: TOOL_ID.to_owned(),
            name: SAID.to_owned(),
            model: SAID.to_owned(),
            messages: vec![Message::user(text.to_owned())],
            spec: None,
        }
    }

    /// A chunk `encoder` reads, after checking it fits in a frame.
    fn chunk_in_a_frame(
        encoder: &NativeEncoder,
        reference: &WireValueRef,
        start: usize,
    ) -> Option<WireValueChunk> {
        let chunk = encoder.read(reference, start)?;
        assert!(
            serde_json::to_vec(&chunk).unwrap().len() <= NATIVE_FRAME_BYTES,
            "{OVER_THE_CAP}"
        );
        Some(chunk)
    }

    /// `large` read whole through `encoder`, and whether it came as a reference.
    fn resolved<T: DeserializeOwned + Serialize>(
        large: WireLarge<T>,
        encoder: &NativeEncoder,
    ) -> (Value, bool) {
        let referenced = matches!(large, WireLarge::Reference(_));
        let value = large
            .resolve(|reference, start| chunk_in_a_frame(encoder, reference, start))
            .expect(READ_DIVERGED);
        (serde_json::to_value(value).unwrap(), referenced)
    }

    /// The large value `event` carries, read whole through `encoder`, and whether it came as a
    /// reference.
    fn large_value(event: WireEvent, encoder: &NativeEncoder) -> (Value, bool) {
        match event {
            WireEvent::ToolDone(done) => resolved(done.model_output.unwrap(), encoder),
            WireEvent::ToolOutput { content, .. } => resolved(content, encoder),
            WireEvent::SubagentHistory { messages, .. } => resolved(messages, encoder),
            other => panic!("{other:?} carries no large value"),
        }
    }

    /// Publishes `event` to a link and returns what its front end was shown of it.
    fn shown_to_a_link(event: AgentEvent) -> (Arc<NativeEncoder>, Option<WireEnvelope>) {
        let hub = hub();
        let encoder = encoder();
        let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder.clone());
        let mut mirror = mirror(&remote);
        hub.publish(published(event)).unwrap();
        let mut shown = None;
        while let Ok(event) = remote.try_recv() {
            let RemoteEvent::Envelope(frame) = event else {
                panic!("{LARGE_EVENT_CUT}");
            };
            let applied = mirror
                .apply(&frame.bytes, |reference, start| {
                    encoder.read(reference, start)
                })
                .unwrap();
            if let Mirrored::Event(envelope) = applied {
                shown = Some(*envelope);
            }
        }
        (encoder, shown)
    }

    /// A tool output far over the frame cap reaches a healthy link as a reference, and the front
    /// end reads it back byte for byte, one chunk at a time.
    #[test]
    fn a_tool_output_over_the_frame_cap_reaches_a_link_as_a_reference_read_in_chunks() {
        let output = large_output();
        let (encoder, shown) = shown_to_a_link(done_with(&output));
        let WireEvent::ToolDone(done) = shown.expect(LARGE_EVENT_CUT).event else {
            panic!("{LARGE_EVENT_CUT}");
        };
        let Some(WireLarge::Reference(reference)) = done.model_output.clone() else {
            panic!("{NOT_A_REFERENCE}");
        };
        let mut chunks = 0;

        let read = done
            .model_output
            .unwrap()
            .resolve(|reference, start| {
                chunks += 1;
                chunk_in_a_frame(&encoder, reference, start)
            })
            .expect(READ_DIVERGED);

        assert!(read == output, "{READ_DIVERGED}");
        assert!(
            reference.length > NATIVE_FRAME_BYTES && chunks > 1,
            "{NOT_A_REFERENCE}"
        );
    }

    /// Each value that can travel as a reference does so once it would take its frame over the
    /// cap, reads back as sent, and stays inline while it fits.
    #[test_case(done_with, true => true ; "a_large_model_output")]
    #[test_case(done_with, false => false ; "a_small_model_output")]
    #[test_case(output_of, true => true ; "a_large_tool_output")]
    #[test_case(output_of, false => false ; "a_small_tool_output")]
    #[test_case(subagent_history_of, true => true ; "a_large_subagent_history")]
    #[test_case(subagent_history_of, false => false ; "a_small_subagent_history")]
    fn a_value_travels_as_a_reference_only_over_the_frame_cap(
        event: fn(&str) -> AgentEvent,
        large: bool,
    ) -> bool {
        let text = if large {
            large_output()
        } else {
            SMALL_OUTPUT.to_owned()
        };
        let sent = WireEnvelope::from(&published(event(&text))).event;
        let (encoder, shown) = shown_to_a_link(event(&text));

        let (read, referenced) = large_value(shown.expect(LARGE_EVENT_CUT).event, &encoder);

        assert_eq!(read, large_value(sent, &encoder).0, "{READ_DIVERGED}");
        assert!(
            referenced == large,
            "{}",
            if large { NOT_A_REFERENCE } else { INLINE_LOST }
        );
        referenced
    }

    /// Every frame a link takes fits the frame cap, and no frame's size cuts the link. An event
    /// still over the cap once its large value travels as a reference goes out as a reference
    /// to the whole frame, which the front end reads before it applies the frame.
    #[test]
    fn every_frame_a_link_takes_fits_the_frame_cap() {
        let hub = hub();
        let encoder = encoder();
        let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder.clone());
        let mut mirror = mirror(&remote);
        let output = large_output();
        for event in [
            done_with(&output),
            output_of(&output),
            subagent_history_of(&output),
            AgentEvent::TextDelta {
                text: SAID.to_owned(),
            },
            AgentEvent::TextDelta {
                text: output.clone(),
            },
        ] {
            hub.publish(published(event)).unwrap();
        }

        let mut frames = Vec::new();
        while let Ok(event) = remote.try_recv() {
            let RemoteEvent::Envelope(frame) = event else {
                panic!("{FRAME_CUT}");
            };
            frames.push(frame);
        }

        let sizes: Vec<usize> = frames.iter().map(|frame| frame.bytes.len()).collect();
        assert!(
            sizes.iter().all(|bytes| *bytes <= NATIVE_FRAME_BYTES),
            "{OVER_THE_CAP}: {sizes:?}"
        );
        let shown: Vec<Mirrored> = frames
            .iter()
            .map(|frame| {
                mirror
                    .apply(&frame.bytes, |reference, start| {
                        chunk_in_a_frame(&encoder, reference, start)
                    })
                    .unwrap()
            })
            .collect();
        let Some(Mirrored::Event(last)) = shown.last() else {
            panic!("{FRAME_CUT}");
        };
        let WireEvent::TextDelta { text } = &last.event else {
            panic!("{FRAME_CUT}");
        };
        assert_eq!(shown.len(), 5, "{FRAME_CUT}");
        assert!(*text == output, "{READ_DIVERGED}");
    }

    /// A boundary whose snapshot is over the frame cap reaches a healthy link as a reference to
    /// the frame, and the front end installs what it carried.
    #[test]
    fn a_boundary_over_the_frame_cap_reaches_a_link_as_a_frame_reference() {
        let hub = hub();
        let encoder = Arc::new(NativeEncoder::new(Arc::new(LargeSections)));
        let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder.clone());
        let mut mirror = mirror(&remote);
        hub.reset_with(None, BOUNDARY_RUN, REWRITE_GENERATION, None, || {});

        let Ok(RemoteEvent::Envelope(frame)) = remote.try_recv() else {
            panic!("{FRAME_CUT}");
        };
        let sent: Value = serde_json::from_slice(&frame.bytes).unwrap();
        let installed = mirror.apply(&frame.bytes, |reference, start| {
            chunk_in_a_frame(&encoder, reference, start)
        });

        assert!(
            frame.bytes.len() <= NATIVE_FRAME_BYTES && sent.get(FRAME_REF_KEY).is_some(),
            "{FRAME_CUT}"
        );
        assert!(matches!(installed, Ok(Mirrored::Installed)), "{FRAME_CUT}");
        assert!(
            serde_json::to_value(mirror.snapshot()).unwrap()
                == serde_json::to_value(WireSnapshot::new(
                    &hub.snapshot(),
                    LargeSections.host(),
                    tab_sections(),
                ))
                .unwrap(),
            "{READ_DIVERGED}"
        );
    }

    /// Once newer values take a link's held values past their budget, a reference to the oldest
    /// fails to resolve rather than read something else.
    #[test]
    fn a_value_released_for_newer_ones_fails_to_resolve() {
        let mut held = HeldValues::default();
        let mut values: Vec<WireLarge<String>> = (0..2)
            .map(|_| WireLarge::Inline("x".repeat(HELD_VALUE_BYTES / 2)))
            .collect();
        for value in &mut values {
            held.hold(value).unwrap();
        }
        let mut values = values.into_iter();
        let (oldest, newest) = (values.next().unwrap(), values.next().unwrap());

        let oldest = oldest.resolve(|reference, start| held.read(reference, start));
        let newest = newest.resolve(|reference, start| held.read(reference, start));

        assert!(
            matches!(oldest, Err(NativeError::Released { id: 0 })),
            "{RELEASED}: {:?}",
            oldest.map(|value| value.len())
        );
        assert!(newest.is_ok(), "{READ_DIVERGED}");
    }

    /// A frame that skips one or repeats one fails the mirror: it never guesses what it missed.
    #[test]
    fn a_mirror_refuses_a_frame_out_of_order() {
        let hub = hub();
        let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder());
        let mut mirror = mirror(&remote);
        hub.publish(said(SAID)).unwrap();
        hub.publish(said(SAID)).unwrap();
        let RemoteEvent::Envelope(first) = remote.try_recv().unwrap() else {
            panic!("{HEALTHY_CUT}");
        };
        let RemoteEvent::Envelope(second) = remote.try_recv().unwrap() else {
            panic!("{HEALTHY_CUT}");
        };

        let skipped = mirror.apply(&second.bytes, |_, _| None);
        mirror.apply(&first.bytes, |_, _| None).unwrap();
        let repeated = mirror.apply(&first.bytes, |_, _| None);

        assert!(matches!(
            skipped,
            Err(MirrorError::Gap {
                held: 0,
                sequence: 2
            })
        ));
        assert!(matches!(
            repeated,
            Err(MirrorError::Gap {
                held: 1,
                sequence: 1
            })
        ));
    }
}
