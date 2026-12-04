//! Review writes (`adr/graph-documents.md` §8). A decision gives a queued record a status
//! through a new `review` record, which a later decision can reverse. A decision model's
//! judgement goes into a review that keeps the status `proposed`, so it informs the reviewer and
//! decides nothing.

use std::collections::HashSet;

use caudra_graph::{Document, Instant, Kind, Record, Status, Timeline, Value, View as Moment};
use serde_json::Value as Json;

use super::GraphError;
use super::engine::{status_name, within_count};
use super::patch::{field_value, new_batch, record};
use super::proposal::{TARGET, review};
use super::protocol::{Judgement, MAX_LIMIT, Review, Verdict};
use super::queue::{SUGGESTION, reviewable};

const DECISIONS: &str = "decisions";
const JUDGED: &str = "judgements";
const A_DECISION_MODEL: &str = "a decision model";

/// The reviews a write added, and the targets it left as they were.
#[derive(Default)]
pub(super) struct Reviews {
    pub(super) written: Vec<String>,
    pub(super) unchanged: Vec<String>,
}

/// `request` applied to `document`: one review per decision whose target does not have the
/// status already, stamped `now` in one batch.
pub(super) fn decide(
    document: &Document,
    request: &Review,
    now: Instant,
) -> Result<(Document, Reviews), GraphError> {
    within_count(DECISIONS, request.decisions.len(), MAX_LIMIT)?;
    let timeline = Timeline::new(document);
    let latest = Moment::default();
    let recorded_at = now.to_string();
    let batch = new_batch();
    let mut seen = HashSet::new();
    let mut added = Vec::new();
    let mut reviews = Reviews::default();
    for decision in &request.decisions {
        let target = decision.target.as_str();
        let refuse = |reason: &str| GraphError::Unreviewable {
            target: target.to_owned(),
            reason: reason.to_owned(),
        };
        if !seen.insert(target) {
            return Err(refuse("It has two decisions in this call. Keep one"));
        }
        let record = timeline
            .record(target)
            .ok_or_else(|| refuse("No record has this id. Read the queue for the ids waiting"))?;
        if reviewable(record.kind()).is_none() {
            return Err(refuse(
                "Only objects, links and claims take a status. Review one of those",
            ));
        }
        let status = status_of(decision.verdict);
        if timeline.status(target, &latest) == Some(status) {
            reviews.unchanged.push(target.to_owned());
            continue;
        }
        let name = status_name(status);
        let reason = decision
            .reason
            .clone()
            .unwrap_or_else(|| format!("{name} by {}", request.writer));
        let written = review(target, name, &reason, &request.writer, &recorded_at, &batch)?;
        reviews.written.push(written.id().to_owned());
        added.push(written);
    }
    Ok((with(document, added)?, reviews))
}

/// Each judgement kept in a review of its target that leaves it `proposed`, written by
/// `writer`. A target no longer proposed, or judged already, is left as it is.
pub(super) fn suggest(
    document: &Document,
    judged: &[(String, Judgement)],
    writer: &str,
    now: Instant,
) -> Result<(Document, Reviews), GraphError> {
    within_count(JUDGED, judged.len(), MAX_LIMIT)?;
    let timeline = Timeline::new(document);
    let latest = Moment::default();
    let already: HashSet<&str> = document
        .records_of(&Kind::Review)
        .iter()
        .filter(|review| review.field(SUGGESTION).is_some())
        .filter_map(|review| review.str_field(TARGET))
        .collect();
    let recorded_at = now.to_string();
    let batch = new_batch();
    let proposed = status_name(Status::Proposed);
    let mut added = Vec::new();
    let mut reviews = Reviews::default();
    for (target, judgement) in judged {
        if timeline.status(target, &latest) != Some(Status::Proposed)
            || already.contains(target.as_str())
        {
            reviews.unchanged.push(target.clone());
            continue;
        }
        let reason = format!(
            "{} answered {} with confidence {:.2}",
            judgement.model.as_deref().unwrap_or(A_DECISION_MODEL),
            judgement.answer,
            judgement.confidence
        );
        let plain = review(target, proposed, &reason, writer, &recorded_at, &batch)?;
        let id = plain.id().to_owned();
        let mut fields = plain.into_fields();
        fields.insert(SUGGESTION.to_owned(), kept(&id, judgement)?);
        let written = record(&Kind::Review, &id, fields)?;
        reviews.written.push(id);
        added.push(written);
    }
    Ok((with(document, added)?, reviews))
}

fn status_of(verdict: Verdict) -> Status {
    match verdict {
        Verdict::Accept => Status::Accepted,
        Verdict::Reject => Status::Rejected,
        Verdict::Dispute => Status::Disputed,
        Verdict::Reopen => Status::Proposed,
    }
}

/// `judgement` as a review keeps it, without the fields it leaves empty.
fn kept(id: &str, judgement: &Judgement) -> Result<Value, GraphError> {
    let mut json = serde_json::to_value(judgement).unwrap_or_default();
    if let Json::Object(fields) = &mut json {
        fields.retain(|_, value| !value.is_null());
    }
    field_value(id, SUGGESTION, &json)
}

fn with(document: &Document, added: Vec<Record>) -> Result<Document, GraphError> {
    let mut records = document.records().to_vec();
    records.extend(added);
    Document::new(document.manifest().clone(), records).map_err(|duplicate| GraphError::BadRecord {
        id: duplicate.0.clone(),
        reason: duplicate.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::code::graph::parse;
    use crate::code::graph::protocol::Decision;
    use crate::code::graph::queue::judgement as kept_judgement;
    use crate::code::graph::tests::{ADA, GRAPH};

    const WRITER: &str = "session:test";
    const NOW: &str = "2026-01-01T00:00:00Z";
    const LATER: &str = "2026-01-02T00:00:00Z";
    const DAN: &str = "o_dan";
    const DAN_PROPOSED: &str = r#"{"kind":"object","id":"o_dan","label":"Dan","status":"proposed","recorded_at":"2025-12-01T00:00:00Z","recorded_by":"session:test"}"#;

    fn document() -> Document {
        parse(format!("{GRAPH}{DAN_PROPOSED}\n").as_bytes()).unwrap()
    }

    fn request(decisions: &[(&str, Verdict)]) -> Review {
        Review {
            base: String::new(),
            decisions: decisions
                .iter()
                .map(|(target, verdict)| Decision {
                    target: (*target).to_owned(),
                    verdict: *verdict,
                    reason: None,
                })
                .collect(),
            writer: WRITER.to_owned(),
        }
    }

    fn decided(
        document: &Document,
        decisions: &[(&str, Verdict)],
        at: &str,
    ) -> Result<(Document, Reviews), GraphError> {
        decide(document, &request(decisions), Instant::parse(at).unwrap())
    }

    fn status(document: &Document, id: &str) -> Option<Status> {
        Timeline::new(document).status(id, &Moment::default())
    }

    fn judgement() -> Judgement {
        Judgement {
            answer: "same".to_owned(),
            verdict: Some(Verdict::Reject),
            confidence: 0.9,
            model: None,
            about: Some(ADA.to_owned()),
        }
    }

    #[test_case(Verdict::Accept, Status::Accepted ; "accept")]
    #[test_case(Verdict::Reject, Status::Rejected ; "reject")]
    #[test_case(Verdict::Dispute, Status::Disputed ; "dispute")]
    fn a_decision_gives_its_target_a_status_that_a_reopen_reverses(
        verdict: Verdict,
        expected: Status,
    ) {
        let (reviewed, first) = decided(&document(), &[(DAN, verdict)], NOW).unwrap();
        let (reopened, second) = decided(&reviewed, &[(DAN, Verdict::Reopen)], LATER).unwrap();

        assert_eq!(status(&reviewed, DAN), Some(expected));
        assert_eq!(status(&reopened, DAN), Some(Status::Proposed));
        assert_eq!((first.written.len(), second.written.len()), (1, 1));
    }

    #[test]
    fn a_decision_for_the_status_a_target_has_writes_nothing() {
        let (reviewed, decided) = decided(&document(), &[(DAN, Verdict::Reopen)], NOW).unwrap();

        assert_eq!(decided.unchanged, [DAN]);
        assert_eq!(reviewed.records().len(), document().records().len());
    }

    #[test_case(&[("o_nobody", Verdict::Accept)] ; "an_unknown_id")]
    #[test_case(&[("s_web", Verdict::Accept)] ; "a_source")]
    #[test_case(&[(DAN, Verdict::Accept), (DAN, Verdict::Reject)] ; "two_decisions_for_one_target")]
    fn a_decision_that_cannot_apply_writes_nothing(decisions: &[(&str, Verdict)]) {
        assert!(matches!(
            decided(&document(), decisions, NOW),
            Err(GraphError::Unreviewable { .. })
        ));
    }

    #[test]
    fn a_judgement_is_kept_once_and_only_for_a_target_still_proposed() {
        let now = Instant::parse(NOW).unwrap();
        let judged = vec![(DAN.to_owned(), judgement()), (ADA.to_owned(), judgement())];

        let (once, first) = suggest(&document(), &judged, WRITER, now).unwrap();
        let (twice, second) = suggest(&once, &judged, WRITER, now).unwrap();

        assert_eq!(first.unchanged, [ADA]);
        assert_eq!(second.unchanged, [DAN, ADA]);
        assert_eq!(twice.records().len(), once.records().len());
        assert_eq!(status(&once, DAN), Some(Status::Proposed));
        let kept = Timeline::new(&once)
            .record(&first.written[0])
            .and_then(kept_judgement);
        assert_eq!(kept, Some(judgement()));
    }
}
