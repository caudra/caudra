//! A session's events as a remote front end receives them: the encoder the event hub writes each
//! one with for a link, and the mirror that keeps a front end's copy of the session current.
//!
//! An event goes out as a [`WireFrame`] and a boundary as a [`WireBoundaryFrame`] carrying the
//! whole snapshot. A link that falls behind its budget is cut to a resync, after which the front
//! end installs a fresh snapshot and hears no event from before it again.

use std::io::{self, Write};
use std::sync::Arc;

use serde_json::Value;
use thiserror::Error;

use super::event::WireEnvelope;
use super::frame::{DecodedFrame, NativeDecoder, NativeError, WireFrame};
use super::host::WireHostSections;
use super::report::WireTabSections;
use super::snapshot::{WireBoundaryFrame, WireSnapshot};
use crate::session::{EventEncoder, SessionEvent};

/// The frame size the native wire aims for (S12). A frame is not held to it yet: an event that
/// carries a large value inline goes out whole until such values travel as references.
pub const NATIVE_FRAME_BYTES: usize = 16 * 1024;

const BOUNDARY_KEY: &str = "snapshot";

/// What a boundary frame reads beside the session's snapshot: the host's sections and the
/// attachment's tab sections. It runs under the session's publication lock, so it must never
/// publish to the session or wait on what does.
pub trait BoundarySections: Send + Sync {
    fn host(&self) -> WireHostSections;
    fn tab(&self) -> WireTabSections;
}

/// Writes each event a link subscribes to as the native frame a front end reads.
pub struct NativeEncoder {
    sections: Arc<dyn BoundarySections>,
}

impl NativeEncoder {
    pub fn new(sections: Arc<dyn BoundarySections>) -> Self {
        Self { sections }
    }
}

impl EventEncoder for NativeEncoder {
    fn encode(&self, event: &SessionEvent, output: &mut dyn Write) -> io::Result<()> {
        match event {
            SessionEvent::Envelope(event) => serde_json::to_writer(output, &WireFrame::from(event)),
            SessionEvent::Boundary(snapshot) => serde_json::to_writer(
                output,
                &WireBoundaryFrame {
                    snapshot: WireSnapshot::new(
                        snapshot,
                        self.sections.host(),
                        self.sections.tab(),
                    ),
                },
            ),
        }
        .map_err(io::Error::other)
    }
}

/// One frame of a session's native stream.
#[derive(Debug)]
pub enum StreamFrame {
    Event(Box<DecodedFrame>),
    Boundary(Box<WireBoundaryFrame>),
}

impl NativeDecoder {
    /// Reads a frame of a session's stream, an event or a boundary.
    pub fn decode_stream(&mut self, bytes: &[u8]) -> Result<StreamFrame, NativeError> {
        let frame: Value = serde_json::from_slice(bytes)?;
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

    /// Applies the frame after the last one applied.
    pub fn apply(&mut self, bytes: &[u8]) -> Result<Mirrored, MirrorError> {
        let frame = self.decoder.decode_stream(bytes)?;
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

    use serde_json::json;

    use super::*;
    use crate::native::event::tests::tool_done;
    use crate::native::project::Project;
    use crate::native::snapshot::tests::{host_sections, tab_sections};
    use crate::session::{
        NETWORK_BUDGET_BYTES, RemoteEvent, RemoteSubscription, SequencedEnvelope, SessionEvents,
        SessionSnapshot,
    };
    use crate::types::{AgentEvent, Envelope, ToolOutput};

    const RUN: u64 = 3;
    const BOUNDARY_RUN: u64 = 9;
    const REWRITE_GENERATION: u64 = 4;
    /// A tool output at the 99th percentile measured for S12.
    const LARGE_OUTPUT_BYTES: usize = 124 * 1024;
    const SAID: &str = "said";
    const NOTICE: &str = "missed while cut";
    const STALLED_EVENTS: usize = 4;
    const HEALTHY_CUT: &str = "a link that writes what it takes must hear every event";
    const NEVER_CUT: &str = "a link that holds its budget unwritten must be cut to a resync";
    const REINSTALL_DIVERGED: &str =
        "a front end that resynced must hold what one that never fell behind holds";
    const REPLAYED: &str = "a front end that resynced must hear nothing from before its snapshot";
    const LARGE_EVENT_CUT: &str =
        "an event over the frame target must reach a healthy link whole, with no resync";

    struct Sections;

    impl BoundarySections for Sections {
        fn host(&self) -> WireHostSections {
            host_sections()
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
                    if let Mirrored::Event(envelope) = mirror.apply(&frame.bytes).unwrap() {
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

    /// One event far over the frame target, such as a large tool output, reaches a healthy link
    /// whole.
    #[test]
    fn an_event_over_the_frame_target_reaches_a_healthy_link_whole() {
        let hub = hub();
        let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, encoder());
        let mut mirror = mirror(&remote);
        let output = "x".repeat(LARGE_OUTPUT_BYTES);
        let mut done = tool_done(ToolOutput::Batch {
            entries: Vec::new(),
            text: String::new(),
        });
        done.model_output = Some(output.clone());
        hub.publish(Envelope {
            event: AgentEvent::ToolDone(Box::new(done)),
            ..said(SAID)
        })
        .unwrap();

        let (shown, cut) = drain(&remote, &mut mirror);

        assert!(!cut, "{LARGE_EVENT_CUT}");
        assert_eq!(
            shown
                .first()
                .and_then(|shown| shown["event"]["body"]["model_output"].as_str()),
            Some(output.as_str()),
            "{LARGE_EVENT_CUT}"
        );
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

        let skipped = mirror.apply(&second.bytes);
        mirror.apply(&first.bytes).unwrap();
        let repeated = mirror.apply(&first.bytes);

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
