//! Live tool buffers on the wire.
//!
//! A [`SharedBuf`] lives on the host. An event that carries one projects it
//! as it stands, under the buffer's id, and a [`BufferFeed`] then turns each
//! later change into a [`WireBufferUpdate`]. A host wakes its feed with
//! [`SharedBuf::observe`], beside every other watcher of the buffer. A front
//! end asks for an action by the buffer's id and the action's name, and the
//! host runs it.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::frame::NativeError;
use super::payload::WireSnapshotLine;
use super::project::Project;
use super::unproject::FromWire;
use crate::types::{BufferState, SharedBuf};

/// The action a buffer with a click handler offers.
pub const BUFFER_CLICK_ACTION: &str = "click";

/// A live tool buffer as it stands at `revision`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBuffer {
    pub buffer_id: u64,
    pub revision: u64,
    pub lines: Vec<WireSnapshotLine>,
    pub actions: Vec<String>,
}

impl Project for SharedBuf {
    type Wire = WireBuffer;

    fn project(&self) -> WireBuffer {
        let BufferState {
            lines, revision, ..
        } = self.state();
        WireBuffer {
            buffer_id: self.id(),
            revision,
            lines: lines.project(),
            actions: self
                .click()
                .map(|_| BUFFER_CLICK_ACTION.to_owned())
                .into_iter()
                .collect(),
        }
    }
}

/// The click handler of a buffer a front end copied from a host that offers
/// [`BUFFER_CLICK_ACTION`]: the host runs the click, addressed by the buffer's id.
pub struct RemoteClick;

impl FromWire for SharedBuf {
    fn from_wire(wire: WireBuffer) -> Result<Self, NativeError> {
        let WireBuffer {
            buffer_id,
            revision,
            lines,
            actions,
        } = wire;
        let buffer = Self::restored(
            buffer_id,
            BufferState {
                lines: Arc::new(FromWire::from_wire(lines)?),
                revision,
                replacements: 0,
            },
        );
        if actions.iter().any(|action| action == BUFFER_CLICK_ACTION) {
            buffer.set_click(Arc::new(RemoteClick));
        }
        Ok(buffer)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireBufferChange {
    Append { lines: Vec<WireSnapshotLine> },
    Replace { lines: Vec<WireSnapshotLine> },
}

/// What changed in a live buffer up to `revision`, since the update or
/// projection before it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBufferUpdate {
    pub buffer_id: u64,
    pub revision: u64,
    pub change: WireBufferChange,
}

/// Follows one buffer from what a front end was last sent.
pub struct BufferFeed {
    buffer: Arc<SharedBuf>,
    revision: u64,
    sent: usize,
    /// `None` when the buffer had already moved past the projection the feed
    /// resumed from, so the next update replaces the lines.
    replacements: Option<u64>,
}

impl BufferFeed {
    pub fn resume(buffer: Arc<SharedBuf>, from: &WireBuffer) -> Self {
        let state = buffer.state();
        Self {
            replacements: (state.revision == from.revision).then_some(state.replacements),
            buffer,
            revision: from.revision,
            sent: from.lines.len(),
        }
    }

    /// The change since the last update, `None` when there is none.
    pub fn update(&mut self) -> Option<WireBufferUpdate> {
        let BufferState {
            lines,
            revision,
            replacements,
        } = self.buffer.state();
        if revision == self.revision {
            return None;
        }
        let appended = self.replacements == Some(replacements) && lines.len() >= self.sent;
        let change = if appended {
            WireBufferChange::Append {
                lines: lines[self.sent..].to_vec().project(),
            }
        } else {
            WireBufferChange::Replace {
                lines: lines.project(),
            }
        };
        self.revision = revision;
        self.sent = lines.len();
        self.replacements = Some(replacements);
        Some(WireBufferUpdate {
            buffer_id: self.buffer.id(),
            revision,
            change,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::types::{SnapshotLine, SnapshotSpan, SpanStyle};

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const REPLACED: &str = "replaced";

    fn line(text: &str) -> SnapshotLine {
        SnapshotLine {
            spans: vec![SnapshotSpan {
                text: text.to_owned(),
                style: SpanStyle::Default,
            }],
        }
    }

    fn texts(lines: &[WireSnapshotLine]) -> Vec<&str> {
        lines
            .iter()
            .map(|line| line.spans[0].text.as_str())
            .collect()
    }

    fn appended(update: Option<WireBufferUpdate>) -> Vec<String> {
        match update.expect("the buffer moved").change {
            WireBufferChange::Append { lines } => {
                texts(&lines).into_iter().map(str::to_owned).collect()
            }
            WireBufferChange::Replace { .. } => panic!("an append went out as a replace"),
        }
    }

    #[test]
    fn a_feed_sends_appends_then_a_replacement() {
        let buffer = Arc::new(SharedBuf::new());
        buffer.append(line(FIRST));
        let projected = buffer.project();
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &projected);
        assert!(feed.update().is_none());

        buffer.append(line(SECOND));
        assert_eq!(appended(feed.update()), [SECOND]);
        assert!(feed.update().is_none());

        buffer.set_lines(vec![line(REPLACED)]);
        let update = feed.update().expect("the buffer moved");
        assert_eq!(update.buffer_id, projected.buffer_id);
        assert_eq!(update.revision, buffer.state().revision);
        assert!(matches!(
            update.change,
            WireBufferChange::Replace { ref lines } if texts(lines) == [REPLACED]
        ));
    }

    #[test]
    fn a_feed_resumed_after_the_buffer_moved_replaces_the_lines() {
        let buffer = Arc::new(SharedBuf::new());
        let projected = buffer.project();
        buffer.append(line(FIRST));
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &projected);
        let update = feed.update().expect("the buffer moved");
        assert!(matches!(
            update.change,
            WireBufferChange::Replace { ref lines } if texts(lines) == [FIRST]
        ));
    }

    /// A host's feed watches the buffer beside the local front end's own
    /// watcher, and both see every append.
    #[test]
    fn a_feed_and_a_local_watcher_both_follow_the_buffer() {
        let buffer = Arc::new(SharedBuf::new());
        let local = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&local);
        buffer.observe(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let (woken, wakes) = flume::unbounded();
        buffer.observe(move || {
            let _ = woken.send(());
        });
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &buffer.project());

        buffer.append(line(FIRST));
        buffer.append(line(SECOND));
        assert_eq!(wakes.drain().count(), 2);
        assert_eq!(local.load(Ordering::SeqCst), 2);
        assert_eq!(appended(feed.update()), [FIRST, SECOND]);
    }

    #[test]
    fn a_clickable_buffer_offers_its_click() {
        let buffer = SharedBuf::new();
        assert!(buffer.project().actions.is_empty());
        buffer.set_click(Arc::new(()));
        assert_eq!(buffer.project().actions, [BUFFER_CLICK_ACTION]);
    }

    /// A front end's copy keeps the host's id, so a click it sends back names the host's
    /// buffer, and offers the host's click without running anything itself.
    #[test]
    fn a_reversed_buffer_is_the_hosts_by_id_and_click() {
        let buffer = SharedBuf::new();
        buffer.append(line(FIRST));
        let plain = SharedBuf::from_wire(buffer.project()).expect("a buffer reverses");
        assert!(plain.click().is_none());

        buffer.set_click(Arc::new(()));
        let sent = buffer.project();
        let copy = SharedBuf::from_wire(sent.clone()).expect("a buffer reverses");
        assert_eq!(copy.id(), buffer.id());
        assert!(copy.click().is_some_and(|click| click.is::<RemoteClick>()));
        assert_eq!(
            serde_json::to_value(copy.project()).expect("a buffer serializes"),
            serde_json::to_value(sent).expect("a buffer serializes"),
        );
    }
}
