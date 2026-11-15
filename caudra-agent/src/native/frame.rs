//! The native wire's version, how a channel carries each frame, and the rules a reader decodes
//! a frame by.

use std::io::{self, ErrorKind};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smol::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use strum::VariantNames;
use thiserror::Error;

use super::event::{WireEnvelope, WireEvent};
use crate::session::SequencedEnvelope;

/// The one version both ends of a native channel must speak. Once a release ships the native
/// channel, any change to a wire type raises it.
pub const NATIVE_PROTOCOL_VERSION: u32 = 1;
/// The largest frame either end of a native channel takes.
pub const NATIVE_CHANNEL_FRAME_BYTES: usize = 32 * 1024 * 1024;

const EVENT_TAG: &str = "type";
const FRAME_TOO_LARGE: &str = "a native channel frame is over its size limit";

#[derive(Debug, Error)]
pub enum NativeError {
    #[error("native protocol {theirs:?} is not this build's {NATIVE_PROTOCOL_VERSION}")]
    VersionMismatch { theirs: Option<u32> },
    #[error("unknown mandatory native event `{variant}`")]
    UnknownMandatory { variant: String },
    #[error("native frame does not decode: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("the host no longer holds native value {id}")]
    Released { id: u64 },
    #[error("native value {id} reached the front end unread")]
    Unread { id: u64 },
    #[error("the host rewrote the transcript it named under epoch {epoch}")]
    Rewritten { epoch: u64 },
}

/// Refuses every peer version but this build's own.
pub fn check_version(theirs: Option<u32>) -> Result<(), NativeError> {
    match theirs {
        Some(NATIVE_PROTOCOL_VERSION) => Ok(()),
        _ => Err(NativeError::VersionMismatch { theirs }),
    }
}

/// Writes `frame` as its JSON's length, four bytes big-endian, then its JSON.
pub async fn write_frame(
    output: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> io::Result<()> {
    let json = serde_json::to_vec(frame)?;
    let length = u32::try_from(json.len())
        .ok()
        .filter(|_| json.len() <= NATIVE_CHANNEL_FRAME_BYTES)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, FRAME_TOO_LARGE))?;
    output.write_all(&length.to_be_bytes()).await?;
    output.write_all(&json).await?;
    output.flush().await
}

/// Reads one frame [`write_frame`] wrote: `None` once the channel ended between frames, and
/// an error for a frame over the limit or one that is not a `T`, as an unknown variant is.
pub async fn read_frame<T: DeserializeOwned>(
    input: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<T>> {
    let mut length = [0; size_of::<u32>()];
    match input.read_exact(&mut length).await {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    let length = usize::try_from(u32::from_be_bytes(length))
        .ok()
        .filter(|length| *length <= NATIVE_CHANNEL_FRAME_BYTES)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, FRAME_TOO_LARGE))?;
    let mut json = vec![0; length];
    input.read_exact(&mut json).await?;
    Ok(Some(serde_json::from_slice(&json)?))
}

/// One event on the wire at its place in the session's stream: the `sequence` the session
/// published it at and the history `epoch` it belongs to. It is marked with whether a reader
/// that does not know it may skip it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireFrame {
    pub sequence: u64,
    pub epoch: u64,
    pub optional: bool,
    pub envelope: WireEnvelope,
}

impl From<&SequencedEnvelope> for WireFrame {
    fn from(event: &SequencedEnvelope) -> Self {
        let envelope = WireEnvelope::from(event.envelope.as_ref());
        Self {
            sequence: event.sequence,
            epoch: event.epoch,
            optional: envelope.event.is_optional(),
            envelope,
        }
    }
}

/// A frame as its reader took it: its place in the stream, which a skipped event keeps too, so
/// the reader still sees no gap, and its event unless the reader skipped it.
#[derive(Debug)]
pub struct DecodedFrame {
    pub sequence: u64,
    pub epoch: u64,
    pub envelope: Option<WireEnvelope>,
}

#[derive(Deserialize)]
struct RawFrame {
    sequence: u64,
    epoch: u64,
    optional: bool,
    envelope: Value,
}

/// Reads frames, skipping and counting optional events this build does not
/// know, and refusing mandatory ones.
#[derive(Debug, Default)]
pub struct NativeDecoder {
    skipped: u64,
}

impl NativeDecoder {
    pub fn decode(&mut self, bytes: &[u8]) -> Result<DecodedFrame, NativeError> {
        self.decode_value(serde_json::from_slice(bytes)?)
    }

    pub(super) fn decode_value(&mut self, frame: Value) -> Result<DecodedFrame, NativeError> {
        let RawFrame {
            sequence,
            epoch,
            optional,
            envelope,
        } = serde_json::from_value(frame)?;
        let variant = envelope
            .get("event")
            .and_then(|event| event.get(EVENT_TAG))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !WireEvent::VARIANTS.contains(&variant) {
            if !optional {
                return Err(NativeError::UnknownMandatory {
                    variant: variant.to_owned(),
                });
            }
            self.skipped += 1;
            return Ok(DecodedFrame {
                sequence,
                epoch,
                envelope: None,
            });
        }
        Ok(DecodedFrame {
            sequence,
            epoch,
            envelope: Some(serde_json::from_value(envelope)?),
        })
    }

    /// Optional events skipped because this build does not know them.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::native::event::tests::{FRAME_EPOCH, FRAME_SEQUENCE, envelope, wire_json};
    use crate::types::AgentEvent;

    const LATER_EVENT: &str = "from_a_later_release";
    const KNOWN_EVENT: &str = "queue_drained";
    const PLACE_LOST: &str = "a frame must keep the sequence and epoch it was published at";

    fn frame(optional: bool, variant: &str) -> Vec<u8> {
        let mut sent = wire_json(&envelope(AgentEvent::QueueDrained));
        sent["optional"] = json!(optional);
        sent["envelope"]["event"]["type"] = json!(variant);
        serde_json::to_vec(&sent).expect("a frame serializes")
    }

    #[test_case(Some(NATIVE_PROTOCOL_VERSION) => true ; "the_same_release")]
    #[test_case(Some(NATIVE_PROTOCOL_VERSION + 1) => false ; "a_newer_peer")]
    #[test_case(Some(NATIVE_PROTOCOL_VERSION - 1) => false ; "an_older_peer")]
    #[test_case(None => false ; "a_peer_without_native")]
    fn only_the_exact_version_is_accepted(theirs: Option<u32>) -> bool {
        check_version(theirs).is_ok()
    }

    #[test]
    fn an_unknown_optional_event_is_skipped_and_counted() {
        let mut decoder = NativeDecoder::default();
        assert!(
            decoder
                .decode(&frame(true, LATER_EVENT))
                .expect("skips")
                .envelope
                .is_none()
        );
        assert!(
            decoder
                .decode(&frame(true, LATER_EVENT))
                .expect("skips")
                .envelope
                .is_none()
        );
        assert_eq!(decoder.skipped(), 2);
    }

    #[test]
    fn an_unknown_mandatory_event_fails() {
        let mut decoder = NativeDecoder::default();
        let error = decoder.decode(&frame(false, LATER_EVENT)).unwrap_err();
        assert!(
            matches!(&error, NativeError::UnknownMandatory { variant } if variant == LATER_EVENT),
            "{error}"
        );
        assert_eq!(decoder.skipped(), 0);
    }

    #[test_case(true ; "marked_optional")]
    #[test_case(false ; "marked_mandatory")]
    fn a_known_event_decodes_whatever_its_mark(optional: bool) {
        let mut decoder = NativeDecoder::default();
        let decoded = decoder
            .decode(&frame(optional, KNOWN_EVENT))
            .expect("decodes");
        assert!(matches!(
            decoded.envelope.map(|envelope| envelope.event),
            Some(WireEvent::QueueDrained)
        ));
        assert_eq!(decoder.skipped(), 0);
    }

    #[test_case(KNOWN_EVENT ; "a_known_event")]
    #[test_case(LATER_EVENT ; "a_skipped_event")]
    fn a_frame_keeps_its_place_in_the_stream(variant: &str) {
        let decoded = NativeDecoder::default()
            .decode(&frame(true, variant))
            .expect("decodes");
        assert_eq!(
            (decoded.sequence, decoded.epoch),
            (FRAME_SEQUENCE, FRAME_EPOCH),
            "{PLACE_LOST}"
        );
    }

    #[test]
    fn a_known_event_that_does_not_decode_fails_even_when_optional() {
        let mut sent = wire_json(&envelope(AgentEvent::PromptProgress {
            processed: 1,
            total: 2,
            cache: 0,
        }));
        sent["envelope"]["event"]["body"] = json!({ "processed": "many" });
        let bytes = serde_json::to_vec(&sent).expect("a frame serializes");
        let error = NativeDecoder::default().decode(&bytes).unwrap_err();
        assert!(matches!(error, NativeError::Malformed(_)), "{error}");
    }
}
