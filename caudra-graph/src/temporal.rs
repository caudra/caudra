//! Bitemporal reading of a document (`adr/graph-documents.md` §5).
//!
//! Valid time is the half-open `[valid_from, valid_to)` of a claim or link; a date bound is the
//! first instant of that day in UTC. Known time is the receipt `recorded_at`: a [`View`] with a
//! `known_at` sees only records received no later, and a batch becomes known as a whole when its
//! last member does. A record's status is that of its latest known review by `(recorded_at, id)`,
//! else its own `status`. Records without a readable `recorded_at` are known from the start.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::OnceLock;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::document::Document;
use crate::field;
use crate::record::{Kind, Record};
use crate::value::{Datatype, Literal, Tag, Value, is_date};

/// A point on the UTC time line, read from a date or an RFC 3339 datetime with any offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(Timestamp);

impl Instant {
    pub const MIN: Self = Self(Timestamp::MIN);
    pub const MAX: Self = Self(Timestamp::MAX);

    pub fn now() -> Self {
        Self(Timestamp::now())
    }

    /// A date `YYYY-MM-DD`, read as the first instant of that day in UTC, or an RFC 3339
    /// datetime.
    pub fn parse(text: &str) -> Option<Self> {
        if is_date(text) {
            let date: Date = text.parse().ok()?;
            return date
                .to_zoned_datetime(TimeZone::UTC)
                .ok()
                .map(|zoned| Self(zoned.timestamp()));
        }
        Self::parse_datetime(text)
    }

    /// An RFC 3339 datetime with a mandatory offset.
    pub fn parse_datetime(text: &str) -> Option<Self> {
        let literal = Literal::typed(Datatype::DateTime, text).ok()?;
        literal.value().parse().ok().map(Self)
    }

    /// A date or datetime written as a string or as a `date`/`datetime` typed value.
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => Self::parse(text),
            Value::Literal(literal)
                if matches!(
                    literal.tag(),
                    Tag::Type(Datatype::Date | Datatype::DateTime)
                ) =>
            {
                Self::parse(literal.value())
            }
            _ => None,
        }
    }
}

impl fmt::Display for Instant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// A lifecycle label, from a record's `status` or a review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Proposed,
    Accepted,
    Disputed,
    Superseded,
    Rejected,
}

impl Status {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "proposed" => Self::Proposed,
            "accepted" => Self::Accepted,
            "disputed" => Self::Disputed,
            "superseded" => Self::Superseded,
            "rejected" => Self::Rejected,
            _ => return None,
        })
    }
}

/// Which valid time to answer for, as of which receipt, and whether proposals count.
/// `None` asks for every valid time, or for everything received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub valid_at: Option<Instant>,
    pub known_at: Option<Instant>,
    pub include_proposed: bool,
}

/// What a claim says at a view, first match wins in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimState {
    /// Received after `known_at`, or absent: the view must not show it.
    NotYetKnown,
    Rejected,
    /// By an explicit status, or by a known claim that supersedes it and is not rejected
    /// (nor proposed, unless the view includes proposals).
    Superseded,
    Proposed,
    OutsideValidTime,
    Active,
}

/// The claims, notes and sources a view may see. Claims carry their state, so retired ones
/// stay available for audit.
#[derive(Debug, Default)]
pub struct Visible<'a> {
    pub claims: Vec<(&'a Record, ClaimState)>,
    pub notes: Vec<&'a Record>,
    pub sources: Vec<&'a Record>,
}

/// What a claim or prop asserts: a value, or another object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asserted<'a> {
    Value(&'a Value),
    Object(&'a str),
}

/// One asserted value and the active claims behind it. A value from an object's `props` has no
/// claims.
#[derive(Clone, Debug, PartialEq)]
pub struct Backed<'a> {
    pub value: Asserted<'a>,
    pub claims: Vec<&'a str>,
}

/// What a view holds for one predicate of an object. `values[0]` is the value the most recently
/// received active claim asserts; more than one value for a single-valued predicate is a
/// disagreement for review.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact<'a> {
    pub predicate: &'a str,
    pub values: Vec<Backed<'a>>,
}

/// A document's indexes for answering views, built on its first [`Timeline`] and kept with it.
/// Records are named by their position in the document.
pub(crate) struct TimelineIndex {
    positions: HashMap<Box<str>, usize>,
    /// When each record became known, by position.
    receipts: Vec<Option<Instant>>,
    reviews: Referrers,
    superseders: Referrers,
    contradictors: Referrers,
    claims_by_subject: Referrers,
    merged_from: Referrers,
}

/// The records that name an id, by that id.
type Referrers = HashMap<Box<str>, Vec<usize>>;

impl TimelineIndex {
    fn new(document: &Document) -> Self {
        let records = document.records();
        let mut batches: HashMap<&str, Instant> = HashMap::new();
        for record in records {
            if let (Some(batch), Some(at)) = (record.str_field(field::BATCH), stamp(record)) {
                batches
                    .entry(batch)
                    .and_modify(|last| *last = (*last).max(at))
                    .or_insert(at);
            }
        }
        let receipts: Vec<Option<Instant>> = records
            .iter()
            .map(|record| {
                let batch = record.str_field(field::BATCH);
                let at = batch.and_then(|batch| batches.get(batch).copied());
                at.or_else(|| stamp(record))
            })
            .collect();
        let mut index = Self {
            positions: records
                .iter()
                .enumerate()
                .map(|(at, record)| (record.id().into(), at))
                .collect(),
            receipts,
            reviews: HashMap::new(),
            superseders: HashMap::new(),
            contradictors: HashMap::new(),
            claims_by_subject: HashMap::new(),
            merged_from: HashMap::new(),
        };
        let refer = |referrers: &mut Referrers, id: &str, at: usize| match referrers.get_mut(id) {
            Some(named) => named.push(at),
            None => {
                referrers.insert(id.into(), vec![at]);
            }
        };
        for (at, record) in records.iter().enumerate() {
            match record.kind() {
                Kind::Review => {
                    if let Some(target) = record.str_field(field::TARGET) {
                        refer(&mut index.reviews, target, at);
                    }
                }
                Kind::Claim => {
                    for old in record.strings(field::SUPERSEDES) {
                        refer(&mut index.superseders, old, at);
                    }
                    for disputed in record.strings(field::CONTRADICTS) {
                        refer(&mut index.contradictors, disputed, at);
                    }
                    if let Some(subject) = record.str_field(field::SUBJECT) {
                        refer(&mut index.claims_by_subject, subject, at);
                    }
                }
                Kind::Object => {
                    if let Some(target) = record.str_field(field::MERGED_INTO) {
                        refer(&mut index.merged_from, target, at);
                    }
                }
                _ => {}
            }
        }
        let receipts = &index.receipts;
        for targeting in index.reviews.values_mut() {
            targeting.sort_by_key(|&at| (receipts[at], records[at].id()));
        }
        index
    }
}

/// Where a document keeps its [`TimelineIndex`]. A copy starts empty, and it never counts in
/// comparing documents.
#[derive(Default)]
pub(crate) struct TimelineCache(OnceLock<TimelineIndex>);

impl TimelineCache {
    pub(crate) fn get(&self, document: &Document) -> &TimelineIndex {
        self.0.get_or_init(|| TimelineIndex::new(document))
    }
}

impl Clone for TimelineCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for TimelineCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl fmt::Debug for TimelineCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TimelineCache")
    }
}

/// A view-answering reader over one document and the indexes it keeps.
pub struct Timeline<'a> {
    document: &'a Document,
    index: &'a TimelineIndex,
}

impl<'a> Timeline<'a> {
    pub fn new(document: &'a Document) -> Self {
        Self {
            document,
            index: document.timeline_index(),
        }
    }

    pub fn document(&self) -> &'a Document {
        self.document
    }

    pub fn record(&self, id: &str) -> Option<&'a Record> {
        let at = *self.index.positions.get(id)?;
        Some(&self.document.records()[at])
    }

    /// When a record became known: its batch's last `recorded_at`, else its own.
    pub fn receipt(&self, id: &str) -> Option<Instant> {
        let at = *self.index.positions.get(id)?;
        self.index.receipts[at]
    }

    /// Receipt order, `(recorded_at, id)`, with unstamped records first.
    pub fn order(&self, record: &'a Record) -> (Option<Instant>, &'a str) {
        (self.receipt(record.id()), record.id())
    }

    pub fn is_known(&self, id: &str, view: &View) -> bool {
        self.index.positions.contains_key(id) && self.known(id, view)
    }

    pub fn status(&self, id: &str, view: &View) -> Option<Status> {
        let record = self
            .record(id)
            .filter(|record| self.known(record.id(), view))?;
        let reviewed = self
            .referring(&self.index.reviews, id)
            .rev()
            .filter(|review| self.known(review.id(), view))
            .find_map(|review| review.str_field(field::STATUS).and_then(Status::from_name));
        reviewed.or_else(|| record.str_field(field::STATUS).and_then(Status::from_name))
    }

    pub fn claim_state(&self, id: &str, view: &View) -> ClaimState {
        let Some(claim) = self
            .record(id)
            .filter(|record| self.known(record.id(), view))
        else {
            return ClaimState::NotYetKnown;
        };
        let status = self.status(id, view);
        match status {
            Some(Status::Rejected) => ClaimState::Rejected,
            Some(Status::Superseded) => ClaimState::Superseded,
            _ if self.is_superseded(id, view) => ClaimState::Superseded,
            Some(Status::Proposed) if !view.include_proposed => ClaimState::Proposed,
            _ if !within(claim, view.valid_at) => ClaimState::OutsideValidTime,
            _ => ClaimState::Active,
        }
    }

    /// A link counts when it is known and not retired. With `claims`, its validity is theirs:
    /// at least one must be active. Without, its own valid time applies.
    pub fn is_link_active(&self, id: &str, view: &View) -> bool {
        let Some(link) = self
            .record(id)
            .filter(|record| self.known(record.id(), view))
        else {
            return false;
        };
        match self.status(id, view) {
            Some(Status::Rejected | Status::Superseded) => return false,
            Some(Status::Proposed) if !view.include_proposed => return false,
            _ => {}
        }
        let mut claims = link.strings(field::CLAIMS).peekable();
        if claims.peek().is_none() {
            return within(link, view.valid_at);
        }
        claims.any(|claim| self.claim_state(claim, view) == ClaimState::Active)
    }

    /// The claims the view knows that name `id` in their `supersedes`, in receipt order.
    pub fn superseded_by(&self, id: &str, view: &View) -> Vec<&'a str> {
        self.known_referrers(&self.index.superseders, id, view)
    }

    /// The claims the view knows that name `id` in their `contradicts`, in receipt order.
    pub fn contradicted_by(&self, id: &str, view: &View) -> Vec<&'a str> {
        self.known_referrers(&self.index.contradictors, id, view)
    }

    fn referring(
        &self,
        referrers: &'a Referrers,
        id: &str,
    ) -> impl DoubleEndedIterator<Item = &'a Record> + use<'a> {
        let records = self.document.records();
        let named = referrers.get(id).map_or(&[][..], Vec::as_slice);
        named.iter().map(move |&at| &records[at])
    }

    fn known_referrers(&self, referrers: &'a Referrers, id: &str, view: &View) -> Vec<&'a str> {
        let mut referrers: Vec<&'a Record> = self
            .referring(referrers, id)
            .filter(|referrer| self.known(referrer.id(), view))
            .collect();
        referrers.sort_by_key(|referrer| self.order(referrer));
        referrers.iter().map(|referrer| referrer.id()).collect()
    }

    /// The object at the end of a `merged_into` chain, or `None` when the chain breaks or loops.
    pub fn resolve(&self, id: &str) -> Option<&'a str> {
        let is_object = |record: &&Record| *record.kind() == Kind::Object;
        let mut record = self.record(id).filter(is_object)?;
        let mut seen = HashSet::new();
        while let Some(next) = record.str_field(field::MERGED_INTO) {
            if !seen.insert(record.id()) {
                return None;
            }
            record = self.record(next).filter(is_object)?;
        }
        Some(record.id())
    }

    /// The claims, notes and sources received by `known_at`. Anything later is left out, so a
    /// historical view cannot show a quote, a source or a note that did not exist yet.
    pub fn visible(&self, view: &View) -> Visible<'a> {
        let known = |kind: &Kind| {
            self.document
                .records_of(kind)
                .iter()
                .filter(|record| self.known(record.id(), view))
        };
        Visible {
            claims: known(&Kind::Claim)
                .map(|claim| (claim, self.claim_state(claim.id(), view)))
                .collect(),
            notes: known(&Kind::Note).collect(),
            sources: known(&Kind::Source).collect(),
        }
    }

    /// A known link's inline evidence entries whose source is known too.
    pub fn evidence(&self, id: &str, view: &View) -> Vec<&'a Value> {
        let link = self
            .record(id)
            .filter(|record| *record.kind() == Kind::Link && self.known(record.id(), view));
        let Some(Value::Array(entries)) = link.and_then(|link| link.field(field::EVIDENCE)) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter(|entry| {
                let source = match entry {
                    Value::Object(entry) => entry.get(field::SOURCE).and_then(Value::as_str),
                    _ => None,
                };
                source.is_some_and(|source| self.is_known(source, view))
            })
            .collect()
    }

    /// What the view holds about an object, followed through `merged_into`: the active claims
    /// about it and every object merged into it, by predicate. A prop of the object stands in
    /// for a predicate that no known claim speaks to.
    pub fn facts(&self, id: &str, view: &View) -> Vec<Fact<'a>> {
        let object = self
            .resolve(id)
            .and_then(|id| self.record(id))
            .filter(|object| self.known(object.id(), view));
        let Some(object) = object else {
            return Vec::new();
        };
        let mut subjects = vec![object.id()];
        let mut seen = HashSet::from([object.id()]);
        let mut next = 0;
        while let Some(&subject) = subjects.get(next) {
            next += 1;
            let merged = self.referring(&self.index.merged_from, subject);
            subjects.extend(merged.map(Record::id).filter(|merged| seen.insert(merged)));
        }
        let mut spoken = HashSet::new();
        let mut active = Vec::new();
        for subject in subjects {
            for claim in self.referring(&self.index.claims_by_subject, subject) {
                if !self.known(claim.id(), view) {
                    continue;
                }
                spoken.extend(claim.str_field(field::PREDICATE));
                if self.claim_state(claim.id(), view) == ClaimState::Active {
                    active.push(claim);
                }
            }
        }
        active.sort_by_key(|claim| Reverse(self.order(claim)));
        let mut facts: BTreeMap<&'a str, Vec<Backed<'a>>> = BTreeMap::new();
        for claim in active {
            let (Some(predicate), Some(value)) =
                (claim.str_field(field::PREDICATE), asserted(claim))
            else {
                continue;
            };
            let values = facts.entry(predicate).or_default();
            match values.iter_mut().find(|backed| backed.value == value) {
                Some(backed) => backed.claims.push(claim.id()),
                None => values.push(Backed {
                    value,
                    claims: vec![claim.id()],
                }),
            }
        }
        if let Some(Value::Object(props)) = object.field(field::PROPS) {
            for (predicate, value) in props {
                if !spoken.contains(predicate.as_str()) {
                    facts.entry(predicate).or_default().push(Backed {
                        value: Asserted::Value(value),
                        claims: Vec::new(),
                    });
                }
            }
        }
        facts
            .into_iter()
            .map(|(predicate, values)| Fact { predicate, values })
            .collect()
    }

    fn known(&self, id: &str, view: &View) -> bool {
        match (view.known_at, self.receipt(id)) {
            (Some(known_at), Some(receipt)) => receipt <= known_at,
            _ => true,
        }
    }

    fn is_superseded(&self, id: &str, view: &View) -> bool {
        self.referring(&self.index.superseders, id)
            .filter(|newer| self.known(newer.id(), view))
            .any(|newer| match self.status(newer.id(), view) {
                Some(Status::Rejected) => false,
                Some(Status::Proposed) => view.include_proposed,
                _ => true,
            })
    }
}

/// A record's `[valid_from, valid_to)`, `None` where a bound is open or unreadable.
pub(crate) fn interval(record: &Record) -> (Option<Instant>, Option<Instant>) {
    let bound = |name| record.field(name).and_then(Instant::from_value);
    (bound(field::VALID_FROM), bound(field::VALID_TO))
}

pub(crate) fn stamp(record: &Record) -> Option<Instant> {
    record
        .str_field(field::RECORDED_AT)
        .and_then(Instant::parse_datetime)
}

fn within(record: &Record, at: Option<Instant>) -> bool {
    let Some(at) = at else {
        return true;
    };
    let (from, to) = interval(record);
    from.is_none_or(|from| from <= at) && to.is_none_or(|to| at < to)
}

fn asserted(claim: &Record) -> Option<Asserted<'_>> {
    match (claim.str_field(field::OBJECT), claim.field(field::VALUE)) {
        (Some(object), None) => Some(Asserted::Object(object)),
        (None, Some(value)) => Some(Asserted::Value(value)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use test_case::test_case;

    use super::*;

    const RESEARCH: &[u8] = include_bytes!("../tests/fixtures/research-eu-ai-act.cgraph");
    const BEFORE: &str = "2026-01-01T09:00:00Z";
    const FIRST: &str = "2026-01-01T10:00:00Z";
    const BETWEEN: &str = "2026-01-01T11:00:00Z";
    const SECOND: &str = "2026-01-01T12:00:00Z";

    fn document(records: &[&str]) -> Document {
        let text = format!("{{\"cgraph\":0,\"id\":\"g\"}}\n{}\n", records.join("\n"));
        Document::parse(text.as_bytes()).unwrap().document
    }

    fn at(text: &str) -> Instant {
        Instant::parse(text).unwrap()
    }

    fn view(valid_at: Option<&str>, known_at: Option<&str>, include_proposed: bool) -> View {
        View {
            valid_at: valid_at.map(at),
            known_at: known_at.map(at),
            include_proposed,
        }
    }

    fn known_at(text: &str) -> View {
        view(None, Some(text), false)
    }

    fn claim(id: &str, recorded_at: &str, extra: &str) -> String {
        format!(
            r#"{{"kind":"claim","id":"{id}","predicate":"p:x/size","recorded_at":"{recorded_at}","recorded_by":"user","subject":"o_1","value":1{extra}}}"#
        )
    }

    #[test]
    fn a_document_builds_its_timeline_once_and_a_copy_builds_its_own() {
        let document = document(&[&claim("c_1", FIRST, "")]);
        let built = Timeline::new(&document).index;
        assert!(ptr::eq(built, Timeline::new(&document).index));
        let copy = document.clone();
        assert!(!ptr::eq(built, Timeline::new(&copy).index));
    }

    fn review(id: &str, recorded_at: &str, target: &str, status: &str) -> String {
        format!(
            r#"{{"kind":"review","id":"{id}","reason":"checked","recorded_at":"{recorded_at}","recorded_by":"user","status":"{status}","target":"{target}"}}"#
        )
    }

    #[test_case("2026-07-27", "2026-07-27T00:00:00Z" ; "date is its first instant in utc")]
    #[test_case("2026-07-27T02:00:00+02:00", "2026-07-27T00:00:00Z" ; "positive offset")]
    #[test_case("2026-07-26T19:30:00-04:30", "2026-07-27T00:00:00Z" ; "negative offset across midnight")]
    #[test_case("2026-07-27t00:00:00.000z", "2026-07-27T00:00:00Z" ; "lower case separators and zero fraction")]
    fn instants_are_normalised_to_utc(input: &str, expected: &str) {
        assert_eq!(at(input), at(expected));
        assert_eq!(at(input).to_string(), expected);
    }

    #[test_case("2026-07-27T00:00:00" ; "datetime without offset")]
    #[test_case("2026-02-30" ; "impossible date")]
    #[test_case("yesterday" ; "free text")]
    fn unreadable_instants_are_refused(input: &str) {
        assert_eq!(Instant::parse(input), None);
    }

    #[test_case("2026-01-31T23:59:59Z", ClaimState::OutsideValidTime ; "before a date start")]
    #[test_case("2026-02-01", ClaimState::Active ; "at a date start")]
    #[test_case("2026-02-28T23:59:59.999Z", ClaimState::Active ; "just before a date end")]
    #[test_case("2026-03-01", ClaimState::OutsideValidTime ; "at a date end")]
    #[test_case("2026-03-01T01:00:00+01:00", ClaimState::OutsideValidTime ; "at a date end written with an offset")]
    fn date_bounds_are_half_open(valid_at: &str, expected: ClaimState) {
        let document = document(&[&claim(
            "c_1",
            FIRST,
            r#","valid_from":"2026-02-01","valid_to":"2026-03-01""#,
        )]);
        let timeline = Timeline::new(&document);
        assert_eq!(
            timeline.claim_state("c_1", &view(Some(valid_at), None, false)),
            expected
        );
    }

    #[test_case("2026-02-01T09:59:59Z", ClaimState::OutsideValidTime ; "before the start")]
    #[test_case("2026-02-01T12:00:00+02:00", ClaimState::Active ; "at the start written with an offset")]
    #[test_case("2026-02-01T10:59:59Z", ClaimState::Active ; "before the end")]
    #[test_case("2026-02-01T11:00:00Z", ClaimState::OutsideValidTime ; "at the end")]
    fn datetime_bounds_are_half_open(valid_at: &str, expected: ClaimState) {
        let document = document(&[&claim(
            "c_1",
            FIRST,
            r#","valid_from":"2026-02-01T10:00:00Z","valid_to":{"@type":"datetime","@value":"2026-02-01T12:00:00+01:00"}"#,
        )]);
        let timeline = Timeline::new(&document);
        assert_eq!(
            timeline.claim_state("c_1", &view(Some(valid_at), None, false)),
            expected
        );
    }

    #[test]
    fn receipts_are_compared_after_offset_normalisation() {
        let document = document(&[&claim("c_1", "2026-01-01T12:00:00+02:00", "")]);
        let timeline = Timeline::new(&document);
        assert!(!timeline.is_known("c_1", &known_at("2026-01-01T10:30:00+01:00")));
        assert!(timeline.is_known("c_1", &known_at("2026-01-01T11:00:00+01:00")));
    }

    #[test]
    fn a_batch_is_known_whole_and_ties_order_by_id() {
        let batch = r#","batch":"split""#;
        let document = document(&[
            &claim("c_a", FIRST, batch),
            &claim("c_b", SECOND, batch),
            &claim("c_c", FIRST, ""),
            &review("r_a", FIRST, "c_c", "rejected").replace('}', r#","batch":"reviews"}"#),
            &review("r_z", FIRST, "c_c", "proposed").replace('}', r#","batch":"reviews"}"#),
        ]);
        let timeline = Timeline::new(&document);
        let first = known_at(FIRST);
        assert!(!timeline.is_known("c_a", &first));
        assert!(!timeline.is_known("c_b", &first));
        assert!(timeline.is_known("c_c", &first));
        assert!(timeline.is_known("c_a", &known_at(SECOND)));
        assert_eq!(timeline.status("c_c", &first), Some(Status::Proposed));
        assert_eq!(timeline.claim_state("c_c", &first), ClaimState::Proposed);
        assert_eq!(
            timeline.claim_state("c_c", &view(None, Some(FIRST), true)),
            ClaimState::Active
        );
    }

    #[test]
    fn the_latest_review_wins_including_reversals() {
        let document = document(&[
            &claim("c_1", BEFORE, r#","status":"accepted""#),
            &review("r_1", FIRST, "c_1", "rejected"),
            &review("r_2", SECOND, "c_1", "accepted"),
        ]);
        let timeline = Timeline::new(&document);
        let state = |known: &str| timeline.claim_state("c_1", &known_at(known));
        assert_eq!(state(BEFORE), ClaimState::Active);
        assert_eq!(state(BETWEEN), ClaimState::Rejected);
        assert_eq!(state(SECOND), ClaimState::Active);
        assert_eq!(
            timeline.status("c_1", &known_at(BETWEEN)),
            Some(Status::Rejected)
        );
    }

    #[test]
    fn an_explicit_superseded_review_supersedes() {
        let document = document(&[
            &claim("c_1", FIRST, ""),
            &review("r_1", SECOND, "c_1", "superseded"),
        ]);
        let timeline = Timeline::new(&document);
        assert_eq!(
            timeline.claim_state("c_1", &View::default()),
            ClaimState::Superseded
        );
        assert_eq!(
            timeline.claim_state("c_1", &known_at(BETWEEN)),
            ClaimState::Active
        );
    }

    #[test_case("", false, ClaimState::Superseded ; "accepted superseder across predicates")]
    #[test_case(r#","status":"rejected""#, false, ClaimState::Active ; "rejected superseder")]
    #[test_case(r#","status":"proposed""#, false, ClaimState::Active ; "proposed superseder hidden")]
    #[test_case(r#","status":"proposed""#, true, ClaimState::Superseded ; "proposed superseder asked for")]
    fn supersession(newer_status: &str, include_proposed: bool, expected: ClaimState) {
        let newer = format!(
            r#"{{"kind":"claim","id":"c_2","predicate":"p:x/other","recorded_at":"{SECOND}","recorded_by":"user","subject":"o_1","supersedes":["c_1"],"value":2{newer_status}}}"#
        );
        let document = document(&[&claim("c_1", FIRST, ""), &newer]);
        let timeline = Timeline::new(&document);
        assert_eq!(
            timeline.claim_state("c_1", &view(None, None, include_proposed)),
            expected
        );
        assert_eq!(
            timeline.claim_state("c_1", &known_at(BETWEEN)),
            ClaimState::Active
        );
    }

    #[test]
    fn lineage_names_only_claims_known_at_the_view() {
        let lineage = |id: &str, field: &str| claim(id, SECOND, &format!(r#","{field}":["c_1"]"#));
        let document = document(&[
            &claim("c_1", FIRST, ""),
            &lineage("c_2", "supersedes"),
            &lineage("c_3", "contradicts"),
        ]);
        let timeline = Timeline::new(&document);
        let everything = View::default();
        assert_eq!(timeline.superseded_by("c_1", &everything), ["c_2"]);
        assert_eq!(timeline.contradicted_by("c_1", &everything), ["c_3"]);
        let before = known_at(BETWEEN);
        assert!(timeline.superseded_by("c_1", &before).is_empty());
        assert!(timeline.contradicted_by("c_1", &before).is_empty());
    }

    #[test]
    fn records_received_after_known_at_are_hidden() {
        let document = document(&[
            &format!(
                r#"{{"kind":"source","id":"s_old","recorded_at":"{FIRST}","title":"Old","url":"https://example.org/old"}}"#
            ),
            &format!(
                r#"{{"kind":"source","id":"s_new","recorded_at":"{SECOND}","title":"New","url":"https://example.org/new"}}"#
            ),
            &format!(
                r#"{{"kind":"link","id":"l_1","evidence":[{{"selector":{{"exact":"old"}},"source":"s_old"}},{{"selector":{{"exact":"new"}},"source":"s_new"}}],"from":"o_1","recorded_at":"{FIRST}","to":"o_2","type":"lt:x/rel"}}"#
            ),
            &claim(
                "c_old",
                FIRST,
                r#","selector":{"exact":"old"},"source":"s_old""#,
            ),
            &claim(
                "c_new",
                SECOND,
                r#","selector":{"exact":"new"},"source":"s_new""#,
            ),
            &format!(
                r#"{{"kind":"note","id":"n_new","author":"Ada","body":"later","recorded_at":"{SECOND}","targets":["c_old"]}}"#
            ),
        ]);
        let timeline = Timeline::new(&document);
        let view = known_at(BETWEEN);
        let visible = timeline.visible(&view);
        let ids = |records: Vec<&Record>| -> Vec<String> {
            records
                .iter()
                .map(|record| record.id().to_owned())
                .collect()
        };
        assert_eq!(
            visible
                .claims
                .iter()
                .map(|(claim, state)| (claim.id(), *state))
                .collect::<Vec<_>>(),
            [("c_old", ClaimState::Active)]
        );
        assert_eq!(ids(visible.notes), Vec::<String>::new());
        assert_eq!(ids(visible.sources), ["s_old"]);
        let evidence = timeline.evidence("l_1", &view);
        assert_eq!(evidence.len(), 1);
        assert!(evidence[0].to_json().contains("s_old"));
        assert_eq!(timeline.visible(&View::default()).notes.len(), 1);
    }

    #[test]
    fn facts_follow_merges_and_prefer_the_latest_claim() {
        let document = document(&[
            &format!(
                r#"{{"kind":"object","id":"o_1","label":"One","props":{{"p:x/colour":"red","p:x/size":9}},"recorded_at":"{BEFORE}"}}"#
            ),
            &format!(
                r#"{{"kind":"object","id":"o_old","label":"Old","merged_into":"o_1","recorded_at":"{BEFORE}"}}"#
            ),
            &claim("c_1", FIRST, ""),
            &claim("c_2", SECOND, "").replace(r#""value":1"#, r#""value":2"#),
            &claim("c_3", SECOND, "").replace(r#""subject":"o_1""#, r#""subject":"o_old""#),
        ]);
        let timeline = Timeline::new(&document);
        let facts = timeline.facts("o_old", &View::default());
        let (one, two) = (Value::Int(1), Value::Int(2));
        assert_eq!(
            facts,
            [
                Fact {
                    predicate: "p:x/colour",
                    values: vec![Backed {
                        value: Asserted::Value(&Value::String("red".into())),
                        claims: vec![],
                    }],
                },
                Fact {
                    predicate: "p:x/size",
                    values: vec![
                        Backed {
                            value: Asserted::Value(&one),
                            claims: vec!["c_3", "c_1"],
                        },
                        Backed {
                            value: Asserted::Value(&two),
                            claims: vec!["c_2"],
                        },
                    ],
                },
            ]
        );
        let earlier = timeline.facts("o_1", &known_at(BETWEEN));
        assert_eq!(earlier[1].values.len(), 1);
        assert_eq!(earlier[1].values[0].claims, ["c_1"]);
        assert_eq!(
            timeline.facts("o_1", &known_at(BEFORE))[1].values[0].claims,
            Vec::<&str>::new()
        );
    }

    #[test]
    fn merge_chains_resolve_and_loops_do_not() {
        let document = document(&[
            r#"{"kind":"object","id":"o_a","merged_into":"o_b"}"#,
            r#"{"kind":"object","id":"o_b","merged_into":"o_c"}"#,
            r#"{"kind":"object","id":"o_c"}"#,
            r#"{"kind":"object","id":"o_x","merged_into":"o_y"}"#,
            r#"{"kind":"object","id":"o_y","merged_into":"o_x"}"#,
        ]);
        let timeline = Timeline::new(&document);
        assert_eq!(timeline.resolve("o_a"), Some("o_c"));
        assert_eq!(timeline.resolve("o_x"), None);
        assert_eq!(timeline.resolve("o_missing"), None);
    }

    #[test]
    fn eu_proposal_is_a_forecast_until_the_atomic_split() {
        let document = Document::parse(RESEARCH).unwrap().document;
        let timeline = Timeline::new(&document);
        let proposal_known = timeline.receipt("c_0464").map(|at| at.to_string());
        let proposal_known = proposal_known.as_deref();
        let state = |id, valid_at, known_at, include_proposed| {
            timeline.claim_state(id, &view(Some(valid_at), known_at, include_proposed))
        };
        assert_eq!(
            state("c_0457", "2026-07-27", proposal_known, false),
            ClaimState::Proposed
        );
        assert_eq!(
            state("c_0457", "2026-07-27", proposal_known, true),
            ClaimState::Active
        );
        assert_eq!(
            state("c_0457", "2026-07-27", None, true),
            ClaimState::Superseded
        );
        assert_eq!(
            state("c_0478", "2026-07-27", None, false),
            ClaimState::Active
        );
        assert_eq!(
            state("c_0477", "2026-07-26", None, false),
            ClaimState::Active
        );
        assert_eq!(
            state("c_0477", "2026-07-27", None, false),
            ClaimState::OutsideValidTime
        );
        assert_eq!(timeline.receipt("c_0477"), timeline.receipt("c_0478"));
        for link in document.records_of(&Kind::Link) {
            assert!(!timeline.evidence(link.id(), &View::default()).is_empty());
        }
    }
}
