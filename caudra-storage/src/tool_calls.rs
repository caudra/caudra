//! How one tool call went, kept beside its stored output so a reload draws
//! its row the way the live session did.

use serde::{Deserialize, Serialize};

use crate::tool_ledger::ToolOutcome;

/// Where a call that ran before its response was whole ended up. A call with
/// none started once the response carrying it had arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// It started while its response was still being written.
    Early,
    /// The dispatch of the finished response took the run over.
    Adopted,
    /// No dispatch will ever claim the run.
    Abandoned,
}

/// Why no dispatch claimed a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbandonReason {
    /// The response that asked for it was thrown away before it was whole.
    StreamReset,
    /// The response arrived whole and nothing in it took the run.
    NotClaimed,
    /// The turn ended, stopped or failed, before the response that asked for
    /// it was whole.
    TurnEnded,
    /// A reason from a newer build. This build never gives it, and stores it
    /// back as `other`.
    #[serde(other)]
    Other,
}

/// How an abandoned run was left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Abandonment {
    pub reason: AbandonReason,
    /// Whether it ended without being cancelled. A run that errored, timed
    /// out or was denied counts, and may have left partial effects or none.
    /// A run still going, or one the turn's stop cut off, was cancelled.
    pub finished: bool,
}

/// What a call's row shows beyond its output. Every field is absent from a
/// session stored before the record existed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ToolOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    /// The provider changed the arguments after the run was admitted, and the
    /// result belongs to the arguments that ran.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revised: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned: Option<Abandonment>,
    /// The text the call was done with beside its card's header, when it
    /// wrote one rather than leaving the card to describe its output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<String>,
    /// The token estimate the card's annotation quotes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_tokens: Option<u32>,
}

impl ToolCallRecord {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn adopt(&mut self, revised: bool) {
        self.provenance = Some(Provenance::Adopted);
        self.revised = revised;
    }

    pub fn abandon(&mut self, abandonment: Abandonment) {
        self.provenance = Some(Provenance::Abandoned);
        self.abandoned = Some(abandonment);
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const NOTHING_RECORDED: &str = "{}";
    const ADOPTED: &str =
        r#"{"duration_ms":2,"outcome":"ok","provenance":"adopted","revised":true}"#;
    const ABANDONED: &str =
        r#"{"provenance":"abandoned","abandoned":{"reason":"stream_reset","finished":false}}"#;
    const ENDED_WITH_ITS_TURN: &str =
        r#"{"provenance":"abandoned","abandoned":{"reason":"turn_ended","finished":true}}"#;
    const ANNOTATED: &str = r#"{"duration_ms":2,"outcome":"ok","annotation":"3 files · ~12 tokens","result_tokens":12}"#;
    const ANNOTATION: &str = "3 files · ~12 tokens";
    const RESULT_TOKENS: u32 = 12;
    const FROM_A_NEWER_BUILD: &str =
        r#"{"provenance":"abandoned","abandoned":{"reason":"superseded","finished":true}}"#;
    const STORED_BACK_AS_OTHER: &str =
        r#"{"provenance":"abandoned","abandoned":{"reason":"other","finished":true}}"#;

    fn started() -> ToolCallRecord {
        ToolCallRecord {
            provenance: Some(Provenance::Early),
            ..ToolCallRecord::default()
        }
    }

    fn adopted() -> ToolCallRecord {
        let mut record = ToolCallRecord {
            duration_ms: Some(2),
            outcome: Some(ToolOutcome::Ok),
            ..started()
        };
        record.adopt(true);
        record
    }

    fn annotated() -> ToolCallRecord {
        ToolCallRecord {
            duration_ms: Some(2),
            outcome: Some(ToolOutcome::Ok),
            annotation: Some(ANNOTATION.to_owned()),
            result_tokens: Some(RESULT_TOKENS),
            ..ToolCallRecord::default()
        }
    }

    fn abandoned(reason: AbandonReason, finished: bool) -> ToolCallRecord {
        let mut record = started();
        record.abandon(Abandonment { reason, finished });
        record
    }

    #[test_case(ToolCallRecord::default(), NOTHING_RECORDED ; "nothing_recorded")]
    #[test_case(adopted(), ADOPTED ; "an_adopted_call_with_revised_arguments")]
    #[test_case(abandoned(AbandonReason::StreamReset, false), ABANDONED ; "a_call_abandoned_mid_flight")]
    #[test_case(abandoned(AbandonReason::TurnEnded, true), ENDED_WITH_ITS_TURN ; "a_finished_call_its_turn_ended_under")]
    #[test_case(annotated(), ANNOTATED ; "a_call_with_its_annotation_and_estimate")]
    fn a_record_is_stored_as_the_json_it_reads_back(record: ToolCallRecord, stored: &str) {
        assert_eq!(serde_json::to_string(&record).unwrap(), stored);
        assert_eq!(
            serde_json::from_str::<ToolCallRecord>(stored).unwrap(),
            record
        );
        assert_eq!(record.is_empty(), stored == NOTHING_RECORDED);
    }

    #[test]
    fn a_record_written_before_the_estimate_reads_without_it() {
        let read = serde_json::from_str::<ToolCallRecord>(ADOPTED).unwrap();

        assert_eq!((read.annotation, read.result_tokens), (None, None));
    }

    #[test]
    fn a_reason_from_a_newer_build_reads_and_stores_back_as_other() {
        let read = serde_json::from_str::<ToolCallRecord>(FROM_A_NEWER_BUILD).unwrap();

        assert_eq!(read, abandoned(AbandonReason::Other, true));
        assert_eq!(serde_json::to_string(&read).unwrap(), STORED_BACK_AS_OTHER);
    }
}
