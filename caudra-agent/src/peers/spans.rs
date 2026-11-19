//! The markers a session writes as it works on a commission: it claimed it,
//! ran another turn on it, let it go as it closed, lost it to the hub, or
//! settled it. Each is published to the session's events, so every event
//! between an opening marker and the one that ends it is that commission's,
//! and kept until a save of the session writes it to storage.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use caudra_storage::commission_spans::{
    CommissionSpan, MAX_COMMISSION_SPANS_PER_SESSION, SpanKind,
};
use caudra_storage::id::{CommissionId, ItemId, SessionId};

use super::{PeerSession, SessionInner, lock, wall_ms};

/// Publishes a marker to the events of the session it is of.
pub(crate) type SpanSink = Arc<dyn Fn(CommissionSpan) + Send + Sync>;

/// Markers no save wrote yet, by session. Kept apart from the registration,
/// which a closing session drops before its last save.
static UNSAVED: LazyLock<Mutex<HashMap<SessionId, Vec<CommissionSpan>>>> =
    LazyLock::new(Mutex::default);

/// The markers of `session` no save wrote yet, oldest first, which the
/// caller writes or hands back through [`keep_unsaved_spans`].
pub(crate) fn unsaved_spans(session: SessionId) -> Vec<CommissionSpan> {
    lock(&UNSAVED).remove(&session).unwrap_or_default()
}

/// Keeps `spans`, which a save failed to write, ahead of those marked since.
pub(crate) fn keep_unsaved_spans(session: SessionId, mut spans: Vec<CommissionSpan>) {
    if spans.is_empty() {
        return;
    }
    let mut unsaved = lock(&UNSAVED);
    let kept = unsaved.entry(session).or_default();
    spans.append(kept);
    *kept = spans;
    trim(kept);
}

fn trim(spans: &mut Vec<CommissionSpan>) {
    let excess = spans.len().saturating_sub(MAX_COMMISSION_SPANS_PER_SESSION);
    spans.drain(..excess);
}

impl SessionInner {
    /// Marks that the session `kind` commission `commission` in `attempt`.
    pub(super) fn mark_commission(&self, commission: CommissionId, attempt: u32, kind: SpanKind) {
        let span = CommissionSpan {
            anchor: ItemId::generate(),
            commission,
            attempt,
            kind,
            at_ms: wall_ms(),
        };
        {
            let mut unsaved = lock(&UNSAVED);
            let kept = unsaved.entry(self.route.session).or_default();
            kept.push(span);
            trim(kept);
        }
        let sink = lock(&self.state).span_sink.clone();
        if let Some(sink) = sink {
            sink(span);
        }
    }
}

impl PeerSession {
    /// Publishes the markers this registration writes through `sink`.
    pub(crate) fn set_span_sink(&self, sink: SpanSink) {
        lock(&self.0.state).span_sink = Some(sink);
    }

    /// Marks a run that starts on the commission this session holds, once a
    /// turn on it ended since its last marker.
    pub(crate) fn resume_commission(&self) {
        let resumed = {
            let mut state = lock(&self.0.state);
            state
                .work
                .commission
                .as_mut()
                .filter(|owned| owned.idle)
                .map(|owned| {
                    owned.idle = false;
                    (owned.id, owned.attempt)
                })
        };
        if let Some((id, attempt)) = resumed {
            self.0.mark_commission(id, attempt, SpanKind::Resume);
        }
    }
}
