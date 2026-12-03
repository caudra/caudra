//! The review queue (`adr/graph-documents.md` §8): the objects, links and claims whose latest
//! status is `proposed`, oldest receipt first, each with what a reviewer reads to decide on it
//! and the judgement a decision model left in one of its reviews.

use std::collections::{HashMap, HashSet};

use caudra_graph::{Kind, Record, Status, Timeline, Value, View as Moment};

use super::browse::{ALIASES, node};
use super::engine::{
    FROM, LABEL, Loaded, PREDICATE, SOURCE, SUBJECT, TO, TYPE, entry_source, object_visible, page,
    within_count,
};
use super::patch::{RECORDED_AT, RECORDED_BY};
use super::proposal::{REASON, TARGET};
use super::protocol::{
    Answer, Entry, Judgement, MAX_LIMIT, Named, Node, Pending, Queue, QueueCounts, Reviewable,
    Suggestion,
};
use super::resolution::normalized;
use super::{GraphError, record_json, value_json};
use crate::media_diff::capped;

/// The field of a review that keeps a decision model's judgement of its target.
pub(super) const SUGGESTION: &str = "suggestion";
/// The most namesakes an entry lists.
pub const MAX_NAMESAKES: usize = 5;
const TARGETS: &str = "targets";
const OBJECT: &str = "object";
const EVIDENCE: &str = "evidence";
const SELECTOR: &str = "selector";
const EXACT: &str = "exact";
const QUOTE: &str = "quote";
const REVIEWABLE: [Kind; 3] = [Kind::Object, Kind::Link, Kind::Claim];

pub(super) fn queue(state: &Loaded, request: &Queue) -> Result<Answer, GraphError> {
    within_count(TARGETS, request.targets.len(), MAX_LIMIT)?;
    let reader = Reader::new(&state.document);
    let pending = reader.pending();
    let mut counts = QueueCounts::default();
    for record in &pending {
        match reviewable(record.kind()) {
            Some(Reviewable::Object) => counts.objects += 1,
            Some(Reviewable::Link) => counts.links += 1,
            Some(Reviewable::Claim) => counts.claims += 1,
            None => {}
        }
    }
    let targets: HashSet<&str> = request.targets.iter().map(String::as_str).collect();
    let wanted: Vec<&Record> = pending
        .into_iter()
        .filter(|record| {
            request.kinds.is_empty()
                || reviewable(record.kind()).is_some_and(|kind| request.kinds.contains(&kind))
        })
        .filter(|record| targets.is_empty() || targets.contains(record.id()))
        .collect();
    let items = wanted
        .iter()
        .skip(request.window.offset)
        .map(|record| reader.entry(record));
    Ok(Answer::Queue(Pending {
        page: page(wanted.len(), &request.window, items)?,
        counts,
    }))
}

pub(super) fn reviewable(kind: &Kind) -> Option<Reviewable> {
    match kind {
        Kind::Object => Some(Reviewable::Object),
        Kind::Link => Some(Reviewable::Link),
        Kind::Claim => Some(Reviewable::Claim),
        _ => None,
    }
}

/// The judgement `review` keeps, if it keeps one.
pub(super) fn judgement(review: &Record) -> Option<Judgement> {
    serde_json::from_value(value_json(review.field(SUGGESTION)?)).ok()
}

/// What the queue reads from one document: its reviews by target, and the objects outside the
/// queue by their normalised label and aliases.
struct Reader<'a> {
    timeline: Timeline<'a>,
    latest: Moment,
    reviews: HashMap<&'a str, Vec<&'a Record>>,
    keyed: HashMap<String, Vec<&'a str>>,
}

impl<'a> Reader<'a> {
    fn new(document: &'a caudra_graph::Document) -> Self {
        let timeline = Timeline::new(document);
        let latest = Moment::default();
        let mut reviews: HashMap<&str, Vec<&Record>> = HashMap::new();
        for review in document.records_of(&Kind::Review) {
            if let Some(target) = review.str_field(TARGET) {
                reviews.entry(target).or_default().push(review);
            }
        }
        for targeting in reviews.values_mut() {
            targeting.sort_by_key(|review| timeline.order(review));
        }
        let mut keyed: HashMap<String, Vec<&str>> = HashMap::new();
        for object in document.records_of(&Kind::Object) {
            if !object_visible(&timeline, object, &latest) {
                continue;
            }
            let keys: HashSet<String> = object
                .str_field(LABEL)
                .into_iter()
                .chain(object.strings(ALIASES))
                .map(normalized)
                .filter(|key| !key.is_empty())
                .collect();
            for key in keys {
                keyed.entry(key).or_default().push(object.id());
            }
        }
        Self {
            timeline,
            latest,
            reviews,
            keyed,
        }
    }

    /// Every record waiting for review, oldest receipt first.
    fn pending(&self) -> Vec<&'a Record> {
        let document = self.timeline.document();
        let mut pending: Vec<&Record> = REVIEWABLE
            .iter()
            .flat_map(|kind| document.records_of(kind))
            .filter(|record| {
                self.timeline.status(record.id(), &self.latest) == Some(Status::Proposed)
            })
            .collect();
        pending.sort_by_key(|record| self.timeline.order(record));
        pending
    }

    fn entry(&self, record: &Record) -> Entry {
        let id = record.id();
        let reviews = self.reviews.get(id).map(Vec::as_slice).unwrap_or_default();
        let kind = reviewable(record.kind()).unwrap_or(Reviewable::Object);
        let ends = |fields: &[&str]| -> Vec<Node> {
            fields
                .iter()
                .filter_map(|field| record.str_field(field))
                .map(|end| node(&self.timeline, end, &self.latest))
                .collect()
        };
        let (predicate, ends, source, quote) = match kind {
            Reviewable::Object => (None, Vec::new(), None, None),
            Reviewable::Link => {
                let first = match record.field(EVIDENCE) {
                    Some(Value::Array(entries)) => entries.first(),
                    _ => None,
                };
                let quote = first.and_then(|entry| match entry {
                    Value::Object(entry) => exact(entry.get(SELECTOR)),
                    _ => None,
                });
                (
                    record.str_field(TYPE),
                    ends(&[FROM, TO]),
                    first.and_then(entry_source),
                    quote,
                )
            }
            Reviewable::Claim => (
                record.str_field(PREDICATE),
                ends(&[SUBJECT, OBJECT]),
                record.str_field(SOURCE),
                exact(record.field(SELECTOR)).or_else(|| record.str_field(QUOTE)),
            ),
        };
        let suggestion = reviews.iter().rev().find_map(|review| {
            judgement(review).map(|judgement| Suggestion {
                review: review.id().to_owned(),
                judgement,
            })
        });
        Entry {
            target: id.to_owned(),
            kind,
            record: record_json(record),
            predicate: predicate.map(|id| self.named(id)),
            ends,
            source: source
                .and_then(|id| self.timeline.record(id))
                .map(record_json),
            quote: quote.map(capped),
            proposed_at: record.str_field(RECORDED_AT).map(str::to_owned),
            proposed_by: record.str_field(RECORDED_BY).map(str::to_owned),
            reason: reviews
                .iter()
                .rev()
                .find(|review| review.field(SUGGESTION).is_none())
                .and_then(|review| review.str_field(REASON))
                .map(capped),
            namesakes: match kind {
                Reviewable::Object => self.namesakes(record),
                _ => Vec::new(),
            },
            suggestion,
            reviews: reviews
                .iter()
                .map(|review| review.id().to_owned())
                .collect(),
        }
    }

    fn named(&self, id: &str) -> Named {
        Named {
            id: id.to_owned(),
            label: self
                .timeline
                .record(id)
                .and_then(|record| record.str_field(LABEL))
                .map(capped),
        }
    }

    /// The objects outside the queue whose label or an alias equals the label of `object`,
    /// normalised.
    fn namesakes(&self, object: &Record) -> Vec<Node> {
        let key = object.str_field(LABEL).map(normalized).unwrap_or_default();
        self.keyed
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|id| **id != object.id())
            .take(MAX_NAMESAKES)
            .map(|id| node(&self.timeline, id, &self.latest))
            .collect()
    }
}

/// The exact quote of a selector.
fn exact(selector: Option<&Value>) -> Option<&str> {
    match selector {
        Some(Value::Object(selector)) => selector.get(EXACT).and_then(Value::as_str),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::code::graph::protocol::{Read, Verdict, Window};
    use crate::code::graph::tests::{ADA, GRAPH, ask, load};

    const NAMESAKE: &str = "o_ada_again";
    const LINK: &str = "l_bob_cy";
    const CLAIM: &str = "c_bob_chief";
    const READ_ON_THE_WEB: &str = "read on the web";
    const QUOTE: &str = "Bob works with Cy";
    const PROPOSED: &str = r#"{"kind":"object","id":"o_ada_again","label":"ADA","types":["t:local/Person"],"status":"proposed","recorded_at":"2026-01-01T00:00:00Z","recorded_by":"session:test"}
{"kind":"link","id":"l_bob_cy","from":"o_bob","to":"o_cy","type":"lt:local/works_at","status":"proposed","evidence":[{"source":"s_web","selector":{"exact":"Bob works with Cy"}}],"recorded_at":"2026-01-02T00:00:00Z","recorded_by":"session:test"}
{"kind":"claim","id":"c_bob_chief","subject":"o_bob","predicate":"p:local/role","value":"chief","source":"s_web","selector":{"exact":"Bob is chief"},"status":"proposed","recorded_at":"2026-01-03T00:00:00Z","recorded_by":"session:test"}
{"kind":"review","id":"r_read","target":"c_bob_chief","status":"proposed","reason":"read on the web","recorded_at":"2026-01-03T00:00:00Z","recorded_by":"session:test"}
{"kind":"review","id":"r_judged","target":"c_bob_chief","status":"proposed","reason":"judged","suggestion":{"answer":"supports","verdict":"accept","confidence":0.9},"recorded_at":"2026-01-04T00:00:00Z","recorded_by":"agent:decisions"}
{"kind":"review","id":"r_late","target":"c_late","status":"accepted","reason":"checked","recorded_at":"2026-01-04T00:00:00Z","recorded_by":"user"}
"#;

    fn pending(request: Queue) -> Pending {
        let mut state = load(&format!("{GRAPH}{PROPOSED}"));
        match ask(&mut state, Read::Queue(request)) {
            Ok(Answer::Queue(pending)) => pending,
            other => panic!("not a queue: {other:?}"),
        }
    }

    fn targets(pending: &Pending) -> Vec<&str> {
        pending
            .page
            .items
            .iter()
            .map(|entry| entry.target.as_str())
            .collect()
    }

    #[test]
    fn the_queue_lists_each_proposed_record_oldest_first_with_what_a_reviewer_reads() {
        let pending = pending(Queue::default());

        assert_eq!(targets(&pending), [NAMESAKE, LINK, CLAIM]);
        let [object, link, claim] = pending.page.items.as_slice() else {
            panic!("three entries");
        };
        assert_eq!(
            object
                .namesakes
                .iter()
                .map(|node| node.id.as_str())
                .collect::<Vec<_>>(),
            [ADA]
        );
        assert_eq!(
            link.predicate
                .as_ref()
                .and_then(|named| named.label.as_deref()),
            Some("works at")
        );
        assert_eq!(
            link.ends
                .iter()
                .map(|node| node.id.as_str())
                .collect::<Vec<_>>(),
            ["o_bob", "o_cy"]
        );
        assert_eq!(link.quote.as_deref(), Some(QUOTE));
        assert!(link.source.is_some());
        assert_eq!(claim.reason.as_deref(), Some(READ_ON_THE_WEB));
        assert_eq!(claim.reviews, ["r_read", "r_judged"]);
        let suggestion = claim.suggestion.as_ref().unwrap();
        assert_eq!(
            (suggestion.review.as_str(), suggestion.judgement.verdict),
            ("r_judged", Some(Verdict::Accept))
        );
    }

    #[test_case(vec![Reviewable::Link], Vec::new(), &[LINK] ; "by_kind")]
    #[test_case(Vec::new(), vec![CLAIM.to_owned()], &[CLAIM] ; "by_target")]
    fn a_filtered_queue_still_counts_every_kind(
        kinds: Vec<Reviewable>,
        wanted: Vec<String>,
        expected: &[&str],
    ) {
        let pending = pending(Queue {
            kinds,
            targets: wanted,
            window: Window::default(),
        });

        assert_eq!(targets(&pending), expected);
        assert_eq!(pending.page.total, 1);
        assert_eq!(
            pending.counts,
            QueueCounts {
                objects: 1,
                links: 1,
                claims: 1
            }
        );
    }
}
