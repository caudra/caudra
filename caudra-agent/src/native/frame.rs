//! The native wire's version and the rules a reader decodes a frame by.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum::VariantNames;
use thiserror::Error;

use super::event::{WireEnvelope, WireEvent};

/// The one version both ends of a native channel must speak. A change to any
/// wire type raises it.
pub const NATIVE_PROTOCOL_VERSION: u32 = 1;

const EVENT_TAG: &str = "type";

#[derive(Debug, Error)]
pub enum NativeError {
    #[error("native protocol {theirs:?} is not this build's {NATIVE_PROTOCOL_VERSION}")]
    VersionMismatch { theirs: Option<u32> },
    #[error("unknown mandatory native event `{variant}`")]
    UnknownMandatory { variant: String },
    #[error("native frame does not decode: {0}")]
    Malformed(#[from] serde_json::Error),
}

/// Refuses every peer version but this build's own.
pub fn check_version(theirs: Option<u32>) -> Result<(), NativeError> {
    match theirs {
        Some(NATIVE_PROTOCOL_VERSION) => Ok(()),
        _ => Err(NativeError::VersionMismatch { theirs }),
    }
}

/// One event on the wire, marked with whether a reader that does not know it
/// may skip it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireFrame {
    pub optional: bool,
    pub envelope: WireEnvelope,
}

impl From<WireEnvelope> for WireFrame {
    fn from(envelope: WireEnvelope) -> Self {
        Self {
            optional: envelope.event.is_optional(),
            envelope,
        }
    }
}

#[derive(Deserialize)]
struct RawFrame {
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
    pub fn decode(&mut self, bytes: &[u8]) -> Result<Option<WireEnvelope>, NativeError> {
        let RawFrame { optional, envelope } = serde_json::from_slice(bytes)?;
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
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(envelope)?))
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
    use crate::native::event::tests::{envelope, wire_json};
    use crate::types::AgentEvent;

    const LATER_EVENT: &str = "from_a_later_release";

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
                .is_none()
        );
        assert!(
            decoder
                .decode(&frame(true, LATER_EVENT))
                .expect("skips")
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
            .decode(&frame(optional, "queue_drained"))
            .expect("decodes");
        assert!(matches!(
            decoded.map(|envelope| envelope.event),
            Some(WireEvent::QueueDrained)
        ));
        assert_eq!(decoder.skipped(), 0);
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
