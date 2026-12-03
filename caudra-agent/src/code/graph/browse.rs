//! The reads a graph view in the web makes (`adr/graph-documents.md` §9): an outline with counts,
//! faceted pages of rows, search, focus groups, routes, batches, and the diff of two revisions.
//! Each applies its view before it counts or pages anything, as every engine read does, so a
//! historical view never shows, counts or pages past a record received after it.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use caudra_graph::{
    ClaimState, Diff, Endpoint, FieldChange, Instant, Kind, Op as ChangeOp, Record, RecordChange,
    Status, Timeline, Value, Version as RecordVersion, View as Moment,
};
use caudra_graph_index::{
    Filter, GraphIndex, Hop as IndexHop, Neighbors as IndexNeighbors, Paths as IndexPaths,
    Way as IndexWay,
};

use super::engine::{
    CLAIMS, IDS, LABEL, Loaded, PREDICATE, PROPS, SOURCE, SUBJECT, TYPE, TYPES, WHOLE,
    entry_source, fact, index_direction, index_error, link_visible, moment, object_visible, page,
    reach, resolve, resolve_all, resolved, status_name, step, subtypes, within_count,
};
use super::protocol::{
    Answer, Batch, Changes, Degree, Facet, Facets, FieldDiff, FieldOp, Focus, Group, Hit, Length,
    MAX_FACETS, MAX_GROUP_CAP, MAX_ROOTS, Matched, Member, Named, Node, Op, Outline, OutlineEntry,
    OutlineProp, Paths, RecordDiff, Route, Routes, Row, RowKind, Rows, Search, Sort, Version, View,
    Way, Window,
};
use super::{GraphError, parse, record_json, sha256, value_json};
use crate::media_diff::capped;

const ALIASES: &str = "aliases";
const IDENTIFIERS: &str = "identifiers";
const EXTENDS: &str = "extends";
const INVERSE_LABEL: &str = "inverse_label";
const DATATYPE: &str = "datatype";
const BATCH: &str = "batch";
const RECORDED_AT: &str = "recorded_at";
const RECORDED_BY: &str = "recorded_by";
const VALID_FROM: &str = "valid_from";
const VALID_TO: &str = "valid_to";
const FROM: &str = "from";
const TO: &str = "to";
const STATUS_FIELD: &str = "statuses";
/// The status facet of a record that has none.
pub const UNSET_STATUS: &str = "unset";
/// The facts a row shows of each predicate: the value its latest active claim asserts.
const ROW_FACT_VALUES: usize = 1;

/// A record's valid time, `[from, to)`, either bound open.
type Interval = (Option<Instant>, Option<Instant>);

pub(super) fn outline(state: &Loaded, view: &View) -> Result<Answer, GraphError> {
    let view = moment(view)?;
    let document = &state.document;
    let timeline = Timeline::new(document);
    let mut types: HashMap<&str, usize> = HashMap::new();
    let mut props: HashMap<&str, usize> = HashMap::new();
    let mut objects = 0;
    for object in document.records_of(&Kind::Object) {
        if object_visible(&timeline, object, &view) {
            objects += 1;
            for id in object.strings(TYPES) {
                *types.entry(id).or_default() += 1;
            }
            count_props(&mut props, object);
        }
    }
    let mut link_types: HashMap<&str, usize> = HashMap::new();
    let mut links = 0;
    for link in document.records_of(&Kind::Link) {
        if link_visible(&timeline, link.id(), &view) {
            links += 1;
            if let Some(id) = link.str_field(TYPE) {
                *link_types.entry(id).or_default() += 1;
            }
            count_props(&mut props, link);
        }
    }
    for claim in document.records_of(&Kind::Claim) {
        if matches!(timeline.claim_state(claim.id(), &view), ClaimState::Active)
            && let Some(id) = claim.str_field(PREDICATE)
        {
            *props.entry(id).or_default() += 1;
        }
    }
    let schema = |kind: Kind, counts: &HashMap<_, usize>| {
        let declared: BTreeMap<&str, &Record> = document
            .records_of(&kind)
            .iter()
            .filter(|record| timeline.is_known(record.id(), &view))
            .map(|record| (record.id(), record))
            .collect();
        let ids: BTreeSet<&str> = declared.keys().chain(counts.keys()).copied().collect();
        ids.into_iter()
            .map(|id| {
                let record = declared.get(id).copied();
                (id, record, counts.get(id).copied().unwrap_or_default())
            })
            .collect::<Vec<_>>()
    };
    let entries = |kind: Kind, counts: &HashMap<_, usize>| {
        schema(kind, counts)
            .into_iter()
            .map(|(id, record, count)| {
                let field = |name| record.and_then(|record| record.str_field(name));
                OutlineEntry {
                    id: id.to_owned(),
                    label: field(LABEL).map(capped),
                    declared: record.is_some(),
                    count,
                    extends: record
                        .map(|record| record.strings(EXTENDS).map(str::to_owned).collect())
                        .unwrap_or_default(),
                    inverse_label: field(INVERSE_LABEL).map(capped),
                }
            })
            .collect()
    };
    let props = schema(Kind::Prop, &props)
        .into_iter()
        .map(|(id, record, count)| {
            let field = |name| record.and_then(|record| record.str_field(name));
            OutlineProp {
                id: id.to_owned(),
                label: field(LABEL).map(capped),
                datatype: field(DATATYPE).map(str::to_owned),
                declared: record.is_some(),
                count,
            }
        })
        .collect();
    Ok(Answer::Outline(Outline {
        objects,
        links,
        types: entries(Kind::Type, &types),
        link_types: entries(Kind::LinkType, &link_types),
        props,
    }))
}

/// Counts each prop `record` holds in `counts`.
fn count_props<'a>(counts: &mut HashMap<&'a str, usize>, record: &'a Record) {
    if let Some(Value::Object(held)) = record.field(PROPS) {
        for id in held.keys() {
            *counts.entry(id.as_str()).or_default() += 1;
        }
    }
}

/// One record a page of rows may hold, with the values each filter reads.
struct Candidate<'a> {
    record: &'a Record,
    types: Vec<&'a str>,
    status: &'static str,
    sources: BTreeSet<&'a str>,
    valid: bool,
}

pub(super) fn rows(state: &Loaded, request: &Rows) -> Result<Answer, GraphError> {
    let view = moment(&request.view)?;
    let range = (
        instant(VALID_FROM, request.valid_from.as_deref())?,
        instant(VALID_TO, request.valid_to.as_deref())?,
    );
    let document = &state.document;
    let timeline = Timeline::new(document);
    let types = wanted_types(state, request.kind, &request.types)?;
    let statuses = request
        .statuses
        .iter()
        .map(|name| status_filter(name))
        .collect::<Result<HashSet<&str>, GraphError>>()?;
    if let Some(source) = &request.source
        && timeline.record(source).is_none()
    {
        return Err(GraphError::UnknownId(source.clone()));
    }
    let held =
        |state: &ClaimState| matches!(state, ClaimState::Active | ClaimState::OutsideValidTime);
    let visible = timeline.visible(&view);
    let mut sources: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    let mut intervals: HashMap<&str, Vec<Interval>> = HashMap::new();
    for (claim, claim_state) in &visible.claims {
        let Some(subject) = claim.str_field(SUBJECT) else {
            continue;
        };
        let subject = resolved(&timeline, subject);
        sources
            .entry(subject)
            .or_default()
            .extend(known_source(&timeline, claim, &view));
        if held(claim_state) {
            intervals.entry(subject).or_default().push(interval(claim));
        }
    }
    let records = match request.kind {
        RowKind::Objects => document.records_of(&Kind::Object),
        RowKind::Links => document.records_of(&Kind::Link),
    };
    let candidates: Vec<Candidate> = records
        .iter()
        .filter(|record| match request.kind {
            RowKind::Objects => object_visible(&timeline, record, &view),
            RowKind::Links => link_visible(&timeline, record.id(), &view),
        })
        .map(|record| {
            let (types, backing, spans) = match request.kind {
                RowKind::Objects => (
                    record.strings(TYPES).collect(),
                    sources.get(record.id()).cloned().unwrap_or_default(),
                    intervals.get(record.id()).cloned().unwrap_or_default(),
                ),
                RowKind::Links => {
                    let claims: Vec<(&Record, ClaimState)> = record
                        .strings(CLAIMS)
                        .filter_map(|id| timeline.record(id))
                        .map(|claim| (claim, timeline.claim_state(claim.id(), &view)))
                        .filter(|(_, state)| *state != ClaimState::NotYetKnown)
                        .collect();
                    let quoted = timeline
                        .evidence(record.id(), &view)
                        .into_iter()
                        .filter_map(entry_source);
                    let cited = claims
                        .iter()
                        .filter_map(|(claim, _)| known_source(&timeline, claim, &view));
                    let spans = match claims.is_empty() {
                        true => vec![interval(record)],
                        false => claims
                            .iter()
                            .filter(|(_, state)| held(state))
                            .map(|(claim, _)| interval(claim))
                            .collect(),
                    };
                    (
                        record.str_field(TYPE).into_iter().collect(),
                        quoted.chain(cited).collect(),
                        spans,
                    )
                }
            };
            Candidate {
                record,
                types,
                status: timeline
                    .status(record.id(), &view)
                    .map_or(UNSET_STATUS, status_name),
                sources: backing,
                valid: spans.is_empty() || spans.iter().any(|span| meets(*span, range)),
            }
        })
        .collect();
    let by_type = |candidate: &Candidate| {
        types
            .as_ref()
            .is_none_or(|types| candidate.types.iter().any(|id| types.contains(*id)))
    };
    let by_status =
        |candidate: &Candidate| statuses.is_empty() || statuses.contains(candidate.status);
    let by_source = |candidate: &Candidate| {
        request
            .source
            .as_deref()
            .is_none_or(|source| candidate.sources.contains(source))
    };
    let facets = Facets {
        types: facet(
            candidates
                .iter()
                .filter(|candidate| candidate.valid && by_status(candidate) && by_source(candidate))
                .flat_map(|candidate| candidate.types.iter().copied()),
        ),
        statuses: facet(
            candidates
                .iter()
                .filter(|candidate| candidate.valid && by_type(candidate) && by_source(candidate))
                .map(|candidate| candidate.status),
        ),
        sources: facet(
            candidates
                .iter()
                .filter(|candidate| candidate.valid && by_type(candidate) && by_status(candidate))
                .flat_map(|candidate| candidate.sources.iter().copied()),
        ),
    };
    let degrees = match request.kind {
        RowKind::Objects => degrees(state, &timeline, &view),
        RowKind::Links => HashMap::new(),
    };
    let mut matched: Vec<&Candidate> = candidates
        .iter()
        .filter(|candidate| {
            candidate.valid && by_type(candidate) && by_status(candidate) && by_source(candidate)
        })
        .collect();
    let weight = |record: &Record| match request.kind {
        RowKind::Objects => degrees
            .get(record.id())
            .map_or(0, |degree| degree.out + degree.incoming),
        RowKind::Links => {
            record.strings(CLAIMS).count() + timeline.evidence(record.id(), &view).len()
        }
    };
    matched.sort_by(|left, right| {
        let (left, right) = (left.record, right.record);
        let ordering = match request.sort {
            Sort::Label => sort_label(left).cmp(&sort_label(right)),
            Sort::Id => Ordering::Equal,
            Sort::Type => first_type(left).cmp(&first_type(right)),
            Sort::Degree => weight(left).cmp(&weight(right)),
            Sort::Received => timeline
                .receipt(left.id())
                .cmp(&timeline.receipt(right.id())),
        }
        .then_with(|| left.id().cmp(right.id()));
        match request.descending {
            true => ordering.reverse(),
            false => ordering,
        }
    });
    let window = &request.window;
    let items = matched.iter().skip(window.offset).map(|candidate| {
        let record = candidate.record;
        Row {
            record: record_json(record),
            status: timeline
                .status(record.id(), &view)
                .map(|status| status_name(status).to_owned()),
            degree: degrees.get(record.id()).copied(),
            facts: match request.kind {
                RowKind::Objects => timeline
                    .facts(record.id(), &view)
                    .iter()
                    .map(|found| fact(found, ROW_FACT_VALUES))
                    .collect(),
                RowKind::Links => Vec::new(),
            },
            ends: match request.kind {
                RowKind::Objects => Vec::new(),
                RowKind::Links => [FROM, TO]
                    .into_iter()
                    .filter_map(|end| record.str_field(end))
                    .map(|id| node(&timeline, id, &view))
                    .collect(),
            },
        }
    });
    Ok(Answer::Rows {
        page: page(matched.len(), window, items)?,
        facets,
    })
}

pub(super) fn search(state: &Loaded, request: &Search) -> Result<Answer, GraphError> {
    let view = moment(&request.view)?;
    let window = &request.window;
    let words: Vec<String> = request
        .text
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        return Ok(Answer::Hits(page(0, window, std::iter::empty())?));
    }
    let document = &state.document;
    let timeline = Timeline::new(document);
    let types = wanted_types(state, RowKind::Objects, &request.types)?;
    let everything = document.records_of(&Kind::Object).len().max(1);
    let hits: Vec<(&Record, f64)> = state
        .index
        .search(&request.text, everything)
        .map_err(index_error)?
        .items
        .into_iter()
        .filter_map(|hit| Some((timeline.record(&hit.id)?, hit.score)))
        .filter(|(object, _)| {
            object_visible(&timeline, object, &view)
                && types
                    .as_ref()
                    .is_none_or(|types| object.strings(TYPES).any(|id| types.contains(id)))
        })
        .collect();
    let items = hits.iter().skip(window.offset).map(|(object, score)| Hit {
        node: node(&timeline, object.id(), &view),
        score: *score,
        matched: matched(object, &words),
    });
    Ok(Answer::Hits(page(hits.len(), window, items)?))
}

pub(super) fn focus(state: &Loaded, request: &Focus) -> Result<Answer, GraphError> {
    within_count(IDS, request.roots.len(), MAX_ROOTS)?;
    let view = moment(&request.view)?;
    let document = &state.document;
    let via = resolve_all(document, &request.via)?;
    let timeline = Timeline::new(document);
    let active = |link: &str| link_visible(&timeline, link, &view);
    let filter = Filter {
        direction: index_direction(request.direction),
        via: &via,
        active: Some(&active),
    };
    let mut seen = HashSet::new();
    let roots: Vec<String> = request
        .roots
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .filter(|id| {
            timeline
                .record(id)
                .is_some_and(|record| object_visible(&timeline, record, &view))
        })
        .cloned()
        .collect();
    let cap = request.cap.min(MAX_GROUP_CAP);
    let around = |ids: &[String], depth: usize| {
        state
            .index
            .neighbors(&IndexNeighbors {
                ids,
                filter,
                depth,
                limit: usize::MAX,
            })
            .map(|hops| hops.items)
            .map_err(index_error)
    };
    let first = around(&roots, 1)?;
    let mut groups = grouped(&first, 1, cap, &timeline, &view);
    if request.hops > 1 {
        let crossed: HashSet<&str> = first.iter().map(|hop| hop.step.link.as_str()).collect();
        let mut expanded: BTreeSet<&str> = BTreeSet::new();
        for group in &groups {
            expanded.extend(group.links.iter().map(|member| member.node.id.as_str()));
        }
        let shown: Vec<String> = expanded
            .into_iter()
            .filter(|id| !seen.contains(id))
            .map(str::to_owned)
            .collect();
        let mut second = around(&shown, 1)?;
        second.retain(|hop| !crossed.contains(hop.step.link.as_str()));
        groups.extend(grouped(&second, 2, cap, &timeline, &view));
    }
    Ok(Answer::Focus {
        roots: roots.iter().map(|id| node(&timeline, id, &view)).collect(),
        groups: page(groups.len(), &WHOLE, groups.into_iter())?,
    })
}

pub(super) fn routes(state: &Loaded, request: &Paths) -> Result<Answer, GraphError> {
    let view = moment(&request.view)?;
    let via = resolve_all(&state.document, &request.via)?;
    let timeline = Timeline::new(&state.document);
    let active = |link: &str| link_visible(&timeline, link, &view);
    let window = &request.window;
    let found = state
        .index
        .routes(&IndexPaths {
            from: &request.from,
            to: &request.to,
            filter: Filter {
                direction: index_direction(request.direction),
                via: &via,
                active: Some(&active),
            },
            max_hops: request.max_hops,
            limit: reach(window),
        })
        .map_err(index_error)?;
    let items = found
        .page
        .items
        .into_iter()
        .skip(window.offset)
        .map(|path| {
            let steps: Vec<_> = path.into_iter().map(step).collect();
            let along = steps
                .first()
                .map(|first| first.start.as_str())
                .into_iter()
                .chain(steps.iter().map(|step| step.end.as_str()));
            Route {
                nodes: along.map(|id| node(&timeline, id, &view)).collect(),
                steps,
            }
        });
    Ok(Answer::Routes(Routes {
        page: page(found.page.total, window, items)?,
        lengths: found
            .lengths
            .into_iter()
            .map(|length| Length {
                hops: length.hops,
                total: length.total,
            })
            .collect(),
        exact: found.exact,
    }))
}

pub(super) fn batches(state: &Loaded, window: &Window) -> Result<Answer, GraphError> {
    let mut spans: BTreeMap<&str, (Instant, Instant, usize, BTreeSet<&str>)> = BTreeMap::new();
    for record in state.document.records() {
        let (Some(batch), Some(at)) = (
            record.str_field(BATCH),
            record
                .str_field(RECORDED_AT)
                .and_then(Instant::parse_datetime),
        ) else {
            continue;
        };
        let span = spans
            .entry(batch)
            .or_insert_with(|| (at, at, 0, BTreeSet::new()));
        span.0 = span.0.min(at);
        span.1 = span.1.max(at);
        span.2 += 1;
        span.3.extend(record.str_field(RECORDED_BY));
    }
    let mut ordered: Vec<_> = spans.into_iter().collect();
    ordered.sort_by_key(|(id, span)| (span.1, *id));
    let items = ordered
        .iter()
        .skip(window.offset)
        .map(|(id, (first, last, records, writers))| Batch {
            id: (*id).to_owned(),
            first: first.to_string(),
            last: last.to_string(),
            records: *records,
            writers: writers.iter().map(|writer| (*writer).to_owned()).collect(),
        });
    Ok(Answer::Batches(page(ordered.len(), window, items)?))
}

/// What changed to the loaded document from `bytes`, an older revision of it that hashes to `old`.
pub(super) fn diff(
    state: &Loaded,
    old: &str,
    bytes: Vec<u8>,
    window: &Window,
) -> Result<Answer, GraphError> {
    if sha256(&bytes) != old {
        return Err(GraphError::Changed);
    }
    let document = parse(&bytes)?;
    drop(bytes);
    let diff = Diff::new(&document, &state.document);
    let count = |op: ChangeOp| {
        diff.records()
            .iter()
            .filter(|change| change.op() == op)
            .count()
    };
    let items = diff.records().iter().skip(window.offset).map(record_diff);
    Ok(Answer::Changes(Changes {
        old: old.to_owned(),
        new: state.identity.sha256.clone(),
        added: count(ChangeOp::Added),
        removed: count(ChangeOp::Removed),
        changed: count(ChangeOp::Changed),
        manifest: diff.manifest().iter().map(field_diff).collect(),
        records: page(diff.records().len(), window, items)?,
    }))
}

/// An object as a list shows it at `view`, its label capped.
pub(super) fn node(timeline: &Timeline<'_>, id: &str, view: &Moment) -> Node {
    let record = timeline.record(id);
    Node {
        id: id.to_owned(),
        label: record
            .and_then(|record| record.str_field(LABEL))
            .map(capped),
        types: record
            .map(|record| record.strings(TYPES).map(str::to_owned).collect())
            .unwrap_or_default(),
        status: timeline
            .status(id, view)
            .map(|status| status_name(status).to_owned()),
    }
}

/// The type or link type ids `names` resolve to, the subtypes of each type too; none when
/// `names` is empty.
fn wanted_types(
    state: &Loaded,
    kind: RowKind,
    names: &[String],
) -> Result<Option<HashSet<String>>, GraphError> {
    if names.is_empty() {
        return Ok(None);
    }
    let document = &state.document;
    let mut wanted = HashSet::new();
    for name in names {
        match kind {
            RowKind::Objects => {
                wanted.extend(subtypes(document, &resolve(document, &Kind::Type, name)?));
            }
            RowKind::Links => {
                wanted.insert(resolve(document, &Kind::LinkType, name)?);
            }
        }
    }
    Ok(Some(wanted))
}

fn status_filter(name: &str) -> Result<&str, GraphError> {
    match name == UNSET_STATUS || Status::from_name(name).is_some() {
        true => Ok(name),
        false => Err(GraphError::BadValue {
            name: STATUS_FIELD.to_owned(),
            reason: format!("\"{name}\", which is no status"),
        }),
    }
}

fn instant(field: &str, text: Option<&str>) -> Result<Option<Instant>, GraphError> {
    text.map(|text| {
        Instant::parse(text).ok_or_else(|| GraphError::BadTime {
            field: field.to_owned(),
            value: text.to_owned(),
        })
    })
    .transpose()
}

/// The source `claim` cites, when the view knows it.
fn known_source<'a>(timeline: &Timeline<'a>, claim: &'a Record, view: &Moment) -> Option<&'a str> {
    claim
        .str_field(SOURCE)
        .filter(|source| timeline.is_known(source, view))
}

fn interval(record: &Record) -> Interval {
    let bound = |name| record.field(name).and_then(Instant::from_value);
    (bound(VALID_FROM), bound(VALID_TO))
}

/// Whether two half-open intervals share an instant.
fn meets((from, to): Interval, (start, end): Interval) -> bool {
    let before = |left: Option<Instant>, right: Option<Instant>| match (left, right) {
        (Some(left), Some(right)) => left < right,
        _ => true,
    };
    before(from, end) && before(start, to)
}

/// The most frequent `values` first, ties by value, at most [`MAX_FACETS`].
fn facet<'a>(values: impl Iterator<Item = &'a str>) -> Vec<Facet> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    let mut counted: Vec<(&str, usize)> = counts.into_iter().collect();
    counted.sort_by_key(|(value, count)| (Reverse(*count), *value));
    counted
        .into_iter()
        .take(MAX_FACETS)
        .map(|(value, count)| Facet {
            value: value.to_owned(),
            count,
        })
        .collect()
}

/// Each object's links the view shows, out and in.
fn degrees<'a>(
    state: &'a Loaded,
    timeline: &Timeline<'a>,
    view: &Moment,
) -> HashMap<&'a str, Degree> {
    let mut degrees: HashMap<&str, Degree> = HashMap::new();
    let empty = Degree {
        out: 0,
        incoming: 0,
    };
    for link in state.document.records_of(&Kind::Link) {
        if !link_visible(timeline, link.id(), view) {
            continue;
        }
        if let Some(from) = link.str_field(FROM) {
            degrees.entry(from).or_insert(empty).out += 1;
        }
        if let Some(to) = link.str_field(TO) {
            degrees.entry(to).or_insert(empty).incoming += 1;
        }
    }
    degrees
}

fn sort_label(record: &Record) -> Option<String> {
    record.str_field(LABEL).map(str::to_lowercase)
}

fn first_type(record: &Record) -> Option<&str> {
    record
        .str_field(TYPE)
        .or_else(|| record.strings(TYPES).next())
}

/// Which text of `object` holds one of `words`: its label, an alias, or an identifier.
fn matched(object: &Record, words: &[String]) -> Option<Matched> {
    let holds = |text: &str| {
        let text = text.to_lowercase();
        words.iter().any(|word| text.contains(word.as_str()))
    };
    let any = |field| object.strings(field).any(holds);
    match () {
        () if object.str_field(LABEL).is_some_and(holds) => Some(Matched::Label),
        () if any(ALIASES) => Some(Matched::Alias),
        () if any(IDENTIFIERS) => Some(Matched::Identifier),
        () => None,
    }
}

/// Where a focus group's links start, their link type, and the way they are crossed.
type GroupKey<'a> = (&'a str, &'a str, IndexWay);

/// `hops` grouped by where they start, their link type and way, each group's links ordered by
/// the label of the object they reach and cut to `cap`.
fn grouped(
    hops: &[IndexHop],
    depth: usize,
    cap: usize,
    timeline: &Timeline<'_>,
    view: &Moment,
) -> Vec<Group> {
    let mut groups: BTreeMap<GroupKey<'_>, Vec<(&str, &str)>> = BTreeMap::new();
    for hop in hops {
        let step = &hop.step;
        groups
            .entry((step.start.as_str(), step.link_type.as_str(), step.way))
            .or_default()
            .push((step.link.as_str(), step.end.as_str()));
    }
    groups
        .into_iter()
        .map(|((anchor, link_type, way), mut links)| {
            let total = links.len();
            let label = |id: &str| timeline.record(id).and_then(sort_label);
            links.sort_by_cached_key(|(link, end)| (label(end), *link));
            Group {
                anchor: anchor.to_owned(),
                depth,
                link_type: link_type.to_owned(),
                way: step_way(way),
                total,
                links: links
                    .into_iter()
                    .take(cap)
                    .map(|(link, end)| Member {
                        link: link.to_owned(),
                        node: node(timeline, end, view),
                    })
                    .collect(),
            }
        })
        .collect()
}

fn step_way(way: IndexWay) -> Way {
    match way {
        IndexWay::Out => Way::Out,
        IndexWay::In => Way::In,
    }
}

fn record_diff(change: &RecordChange<'_>) -> RecordDiff {
    RecordDiff {
        id: change.id.to_owned(),
        kind: change.kind.name().to_owned(),
        op: match change.op() {
            ChangeOp::Added => Op::Added,
            ChangeOp::Removed => Op::Removed,
            ChangeOp::Changed => Op::Changed,
        },
        old: change.old.as_ref().map(version),
        new: change.new.as_ref().map(version),
        fields: change.fields.iter().map(field_diff).collect(),
        affects: change.affects,
    }
}

fn version(version: &RecordVersion<'_>) -> Version {
    let named = |endpoint: &Option<Endpoint<'_>>| {
        endpoint.as_ref().map(|endpoint| Named {
            id: endpoint.id.to_owned(),
            label: endpoint.label.map(capped),
        })
    };
    let endpoints = version.endpoints.as_ref();
    Version {
        label: capped(&version.label),
        kind: version.record.kind().name().to_owned(),
        link_type: endpoints.and_then(|ends| named(&ends.link_type)),
        from: endpoints.and_then(|ends| named(&ends.from)),
        to: endpoints.and_then(|ends| named(&ends.to)),
    }
}

fn field_diff(change: &FieldChange<'_>) -> FieldDiff {
    let path = change.path().iter().map(|key| (*key).to_owned()).collect();
    let json = |value: Option<&Value>| value.map(value_json);
    match change {
        FieldChange::Value { old, new, .. } => FieldDiff {
            path,
            op: FieldOp::Value,
            old: json(*old),
            new: json(*new),
        },
        FieldChange::SetAdded { member, .. } => FieldDiff {
            path,
            op: FieldOp::SetAdded,
            old: None,
            new: json(Some(member)),
        },
        FieldChange::SetRemoved { member, .. } => FieldDiff {
            path,
            op: FieldOp::SetRemoved,
            old: json(Some(member)),
            new: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value as Json;
    use test_case::test_case;

    use crate::code::graph::engine::{GraphEngine, LIMITS};
    use crate::code::graph::protocol::{
        Answer, Evidence, Facets, Focus, Matched, OutlineEntry, Paths, Read, Request, Row, RowKind,
        Rows, Search, Sort, Version, View, Way, Window,
    };
    use crate::code::graph::tests::{
        ACME, ADA, ADA_AT_ACME, EARLY_CLAIM, GRAPH, LATE_CLAIM, LATE_NOTE, PERSON, ask, early, load,
    };
    use crate::code::graph::{GraphError, sha256};
    use crate::engine::session::SessionEngine;

    const BOB: &str = "o_bob";
    const CY: &str = "o_cy";
    const BOB_AT_ACME: &str = "l_bob_acme";
    const WEB: &str = "s_web";
    const LATE_SOURCE: &str = "s_late";
    const WORKS_AT: &str = "lt:local/works_at";
    const ROLE: &str = "p:local/role";
    const SITE: &str = "p:local/site";
    const ACTIVE: &str = "active";
    const SUPERSEDED: &str = "superseded";
    const REJECTED: &str = "rejected";
    const BEFORE_REVIEW: &str = "2025-02-01T00:59:59+01:00";
    const AT_REVIEW: &str = "2025-02-01T02:00:00+02:00";
    const AFTER_REVIEWS: &str = "2025-02-15";

    fn with(records: &[String]) -> String {
        format!("{GRAPH}{}\n", records.join("\n"))
    }

    fn review(id: &str, recorded_at: &str, status: &str, batch: Option<&str>) -> String {
        let batch = batch.map_or(String::new(), |batch| format!(r#","batch":"{batch}""#));
        format!(
            r#"{{"kind":"review","id":"{id}","target":"c_early","status":"{status}","reason":"checked","recorded_at":"{recorded_at}","recorded_by":"user"{batch}}}"#
        )
    }

    fn known(at: &str) -> View {
        View {
            known_at: Some(at.to_owned()),
            ..View::default()
        }
    }

    fn evidence(text: &str, id: &str, view: View) -> Vec<Evidence> {
        let read = Read::Evidence {
            ids: vec![id.to_owned()],
            predicate: None,
            include_retired: true,
            view,
            window: Window::default(),
        };
        match ask(&mut load(text), read).unwrap() {
            Answer::Evidence(page) => page.items,
            other => panic!("not evidence: {other:?}"),
        }
    }

    /// Each piece of evidence as its id, the claim's state and the claims that supersede it.
    fn summary(items: &[Evidence]) -> Vec<(String, Option<&str>, Vec<&str>)> {
        items
            .iter()
            .map(|item| match item {
                Evidence::Claim {
                    claim,
                    state,
                    superseded_by,
                    ..
                } => (
                    claim["id"].as_str().unwrap_or_default().to_owned(),
                    Some(state.as_str()),
                    superseded_by.iter().map(String::as_str).collect(),
                ),
                Evidence::Note { note, .. } => (
                    note["id"].as_str().unwrap_or_default().to_owned(),
                    None,
                    Vec::new(),
                ),
                Evidence::Link { source, .. } => (
                    source["id"].as_str().unwrap_or_default().to_owned(),
                    None,
                    Vec::new(),
                ),
            })
            .collect()
    }

    #[test]
    fn retired_evidence_at_a_known_time_holds_nothing_received_after_it() {
        assert_eq!(
            summary(&evidence(GRAPH, ADA, View::default())),
            [
                (EARLY_CLAIM.to_owned(), Some(SUPERSEDED), vec![LATE_CLAIM]),
                (LATE_CLAIM.to_owned(), Some(ACTIVE), vec![]),
                (LATE_NOTE.to_owned(), None, vec![]),
            ]
        );
        let early_items = evidence(GRAPH, ADA, early());
        assert_eq!(
            summary(&early_items),
            [(EARLY_CLAIM.to_owned(), Some(ACTIVE), vec![])]
        );
        let Evidence::Claim { source, .. } = &early_items[0] else {
            panic!("not a claim");
        };
        assert_eq!(
            source.as_ref().map(|source| &source["id"]),
            Some(&Json::from(WEB))
        );
        assert_eq!(
            summary(&evidence(GRAPH, ADA_AT_ACME, early())),
            [(WEB.to_owned(), None, vec![])]
        );
    }

    #[test]
    fn a_claims_lineage_names_only_claims_known_at_the_view() {
        let late = with(&[
            r#"{"kind":"claim","id":"c_newest","subject":"o_ada","predicate":"p:local/role","value":"chief","supersedes":["c_late"],"recorded_at":"2025-09-01T00:00:00Z","recorded_by":"user"}"#.to_owned(),
        ]);
        let items = evidence(&late, "c_newest", View::default());
        let Evidence::Claim { claim, .. } = &items[0] else {
            panic!("not a claim");
        };
        assert_eq!(claim["supersedes"], Json::from(vec![LATE_CLAIM]));
        assert!(evidence(&late, "c_newest", early()).is_empty());
        let before = evidence(&late, LATE_CLAIM, known("2025-07-01"));
        assert_eq!(summary(&before)[0].2, Vec::<&str>::new());
    }

    #[test_case(&[review("r_1", "2025-02-01T00:00:00Z", SUPERSEDED, None)], AFTER_REVIEWS, SUPERSEDED ; "explicit_superseded_review")]
    #[test_case(&[review("r_1", "2025-02-01T00:00:00Z", SUPERSEDED, None), review("r_2", "2025-02-10T00:00:00Z", "accepted", None)], AFTER_REVIEWS, ACTIVE ; "review_reversed")]
    #[test_case(&[review("r_a", "2025-02-01T00:00:00Z", REJECTED, Some("b_1")), review("r_b", "2025-02-01T00:00:00Z", "accepted", Some("b_1"))], AFTER_REVIEWS, ACTIVE ; "tied_batch_later_id_wins")]
    #[test_case(&[review("r_a", "2025-02-01T00:00:00Z", "accepted", Some("b_1")), review("r_b", "2025-02-01T00:00:00Z", REJECTED, Some("b_1"))], AFTER_REVIEWS, REJECTED ; "tied_batch_reversed")]
    #[test_case(&[review("r_1", "2025-02-01T00:00:00Z", SUPERSEDED, None)], BEFORE_REVIEW, ACTIVE ; "known_at_with_offset_before_review")]
    #[test_case(&[review("r_1", "2025-02-01T00:00:00Z", SUPERSEDED, None)], AT_REVIEW, SUPERSEDED ; "known_at_with_offset_at_review")]
    fn a_claims_state_follows_its_latest_known_review(
        reviews: &[String],
        known_at: &str,
        expected: &str,
    ) {
        let items = evidence(&with(reviews), EARLY_CLAIM, known(known_at));
        assert_eq!(summary(&items)[0].1, Some(expected));
    }

    fn rows(text: &str, request: Rows) -> (Vec<Row>, usize, Facets) {
        match ask(&mut load(text), Read::Rows(request)).unwrap() {
            Answer::Rows { page, facets } => (page.items, page.total, facets),
            other => panic!("not rows: {other:?}"),
        }
    }

    fn row_ids(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| row.record["id"].as_str())
            .collect()
    }

    #[test_case(View::default(), &[ADA, BOB, CY], "lead" ; "latest")]
    #[test_case(early(), &[ADA, BOB], "engineer" ; "early")]
    fn object_rows_show_facts_and_counts_at_the_view(view: View, ids: &[&str], role: &str) {
        let (items, total, facets) = rows(
            GRAPH,
            Rows {
                types: vec![PERSON.to_owned()],
                view,
                ..Rows::default()
            },
        );
        assert_eq!((row_ids(&items), total), (ids.to_vec(), ids.len()));
        let ada = &items[0];
        let fact = ada
            .facts
            .iter()
            .find(|fact| fact.predicate == ROLE)
            .unwrap();
        assert_eq!(fact.values[0].value, Some(Json::from(role)));
        assert_eq!(ada.degree.map(|degree| degree.out), Some(1));
        assert!(facets.types.iter().any(|facet| facet.value == PERSON));
    }

    #[test_case(View::default(), Some(LATE_SOURCE), &[ADA_AT_ACME], &[LATE_SOURCE, WEB] ; "latest_by_late_source")]
    #[test_case(early(), Some(LATE_SOURCE), &[], &[WEB] ; "early_late_source_unknown")]
    #[test_case(early(), None, &[ADA_AT_ACME, BOB_AT_ACME], &[WEB] ; "early_every_link")]
    fn link_rows_filter_by_source_known_at_the_view(
        view: View,
        source: Option<&str>,
        ids: &[&str],
        sources: &[&str],
    ) {
        let (items, total, facets) = rows(
            GRAPH,
            Rows {
                kind: RowKind::Links,
                source: source.map(str::to_owned),
                sort: Sort::Id,
                view,
                ..Rows::default()
            },
        );
        assert_eq!((row_ids(&items), total), (ids.to_vec(), ids.len()));
        let facet: Vec<&str> = facets
            .sources
            .iter()
            .map(|facet| facet.value.as_str())
            .collect();
        assert_eq!(facet, sources);
        if let Some(row) = items.first() {
            let ends: Vec<&str> = row.ends.iter().map(|end| end.id.as_str()).collect();
            assert_eq!(ends, [ADA, ACME]);
        }
    }

    #[test_case(View::default(), 3, 3 ; "latest")]
    #[test_case(early(), 2, 2 ; "early")]
    fn the_outline_counts_what_the_view_shows(view: View, people: usize, links: usize) {
        let Answer::Outline(outline) = ask(&mut load(GRAPH), Read::Outline(view)).unwrap() else {
            panic!("not an outline");
        };
        let count = |entries: &[OutlineEntry], id: &str| {
            entries
                .iter()
                .find(|entry| entry.id == id)
                .map(|entry| entry.count)
        };
        assert_eq!(count(&outline.types, PERSON), Some(people));
        assert_eq!(count(&outline.types, "t:other/Person"), Some(0));
        assert_eq!(count(&outline.link_types, WORKS_AT), Some(links));
        assert_eq!(outline.links, links);
    }

    #[test_case(View::default(), Some(1) ; "latest")]
    #[test_case(early(), None ; "early")]
    fn the_outline_names_each_prop_and_counts_its_uses_at_the_view(
        view: View,
        sites: Option<usize>,
    ) {
        let text = with(&[
            r#"{"kind":"object","id":"o_dee","label":"Dee","types":["t:local/Person"],"props":{"p:local/site":"Berlin"},"recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}"#.to_owned(),
        ]);
        let Answer::Outline(outline) = ask(&mut load(&text), Read::Outline(view)).unwrap() else {
            panic!("not an outline");
        };
        let prop = |id: &str| outline.props.iter().find(|prop| prop.id == id);
        let role = prop(ROLE).unwrap();
        assert_eq!(
            (
                role.label.as_deref(),
                role.datatype.as_deref(),
                role.declared,
                role.count
            ),
            (Some("role"), Some("string"), true, 1)
        );
        let site = prop(SITE);
        assert_eq!(site.map(|site| site.count), sites);
        assert!(site.is_none_or(|site| !site.declared && site.label.is_none()));
    }

    #[test_case(View::default(), 3 ; "latest")]
    #[test_case(early(), 2 ; "early")]
    fn focus_groups_count_every_link_and_show_the_cap(view: View, total: usize) {
        let read = Read::Focus(Focus {
            roots: vec![ACME.to_owned()],
            hops: 1,
            cap: 1,
            via: Vec::new(),
            direction: Default::default(),
            view,
        });
        let Answer::Focus { roots, groups } = ask(&mut load(GRAPH), read).unwrap() else {
            panic!("not a focus");
        };
        assert_eq!(roots[0].label.as_deref(), Some("Acme"));
        let group = &groups.items[0];
        assert_eq!(
            (
                group.link_type.as_str(),
                group.way,
                group.total,
                group.links.len()
            ),
            (WORKS_AT, Way::In, total, 1)
        );
        assert_eq!(group.links[0].node.id, ADA);
    }

    #[test]
    fn a_second_hop_expands_only_the_objects_shown() {
        let read = Read::Focus(Focus {
            roots: vec![ADA.to_owned()],
            hops: 2,
            cap: 12,
            via: Vec::new(),
            direction: Default::default(),
            view: View::default(),
        });
        let Answer::Focus { groups, .. } = ask(&mut load(GRAPH), read).unwrap() else {
            panic!("not a focus");
        };
        let shape: Vec<(&str, usize, Way, usize)> = groups
            .items
            .iter()
            .map(|group| (group.anchor.as_str(), group.depth, group.way, group.total))
            .collect();
        assert_eq!(shape, [(ADA, 1, Way::Out, 1), (ACME, 2, Way::In, 2)]);
    }

    #[test]
    fn routes_report_each_steps_link_and_direction() {
        let read = Read::Routes(Paths {
            from: ADA.to_owned(),
            to: BOB.to_owned(),
            via: Vec::new(),
            direction: Default::default(),
            max_hops: 3,
            view: View::default(),
            window: Window::default(),
        });
        let Answer::Routes(routes) = ask(&mut load(GRAPH), read).unwrap() else {
            panic!("not routes");
        };
        let route = &routes.page.items[0];
        let steps: Vec<(&str, Way)> = route
            .steps
            .iter()
            .map(|step| (step.link.as_str(), step.way))
            .collect();
        assert_eq!(steps, [(ADA_AT_ACME, Way::Out), (BOB_AT_ACME, Way::In)]);
        let nodes: Vec<&str> = route.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(nodes, [ADA, ACME, BOB]);
        assert_eq!((routes.page.total, routes.exact), (1, true));
    }

    #[test]
    fn batches_span_their_first_and_last_receipt() {
        let batched = |id: &str, at: &str| {
            format!(
                r#"{{"kind":"note","id":"{id}","targets":["o_ada"],"body":"x","recorded_at":"{at}","recorded_by":"user","batch":"b_1"}}"#
            )
        };
        let text = with(&[
            batched("n_1", "2025-07-01T00:00:00.000000001Z"),
            batched("n_2", "2025-07-01T00:00:00.000000003Z"),
        ]);
        let Answer::Batches(page) =
            ask(&mut load(&text), Read::Batches(Window::default())).unwrap()
        else {
            panic!("not batches");
        };
        let batch = &page.items[0];
        assert_eq!(
            (batch.first.as_str(), batch.last.as_str(), batch.records),
            (
                "2025-07-01T00:00:00.000000001Z",
                "2025-07-01T00:00:00.000000003Z",
                2
            )
        );
    }

    #[test]
    fn a_retargeted_link_shows_each_sides_own_endpoints() {
        let old = GRAPH
            .replace(
                r#""id":"l_bob_acme","from":"o_bob","to":"o_acme""#,
                r#""id":"l_bob_acme","from":"o_bob","to":"o_cy""#,
            )
            .replace(r#""label":"Cy""#, r#""label":"Cyrus""#);
        let mut state = load(GRAPH);
        let request = Request::Diff {
            old: sha256(old.as_bytes()),
            window: Window::default(),
        };
        let (answer, _) =
            GraphEngine::handle(&mut state, request, vec![old.into_bytes()], LIMITS.time).unwrap();
        let Answer::Changes(changes) = answer else {
            panic!("not changes");
        };
        let link = changes
            .records
            .items
            .iter()
            .find(|change| change.id == BOB_AT_ACME)
            .unwrap();
        let end = |version: &Option<Version>| {
            version
                .as_ref()
                .and_then(|version| version.to.clone())
                .map(|to| (to.id, to.label))
        };
        assert_eq!(
            end(&link.old),
            Some((CY.to_owned(), Some("Cyrus".to_owned())))
        );
        assert_eq!(
            end(&link.new),
            Some((ACME.to_owned(), Some("Acme".to_owned())))
        );
        assert_eq!(changes.changed, 2);
    }

    #[test]
    fn a_diff_refuses_bytes_that_are_not_the_revision_named() {
        let mut state = load(GRAPH);
        let request = Request::Diff {
            old: sha256(b"another"),
            window: Window::default(),
        };
        let refused = GraphEngine::handle(
            &mut state,
            request,
            vec![GRAPH.as_bytes().to_vec()],
            LIMITS.time,
        );
        assert_eq!(refused.err(), Some(GraphError::Changed));
    }

    #[test_case(View::default(), "cy", &[CY] ; "latest")]
    #[test_case(early(), "cy", &[] ; "early")]
    fn search_finds_only_what_the_view_shows(view: View, text: &str, ids: &[&str]) {
        let read = Read::Search(Search {
            text: text.to_owned(),
            view,
            ..Search::default()
        });
        let Answer::Hits(page) = ask(&mut load(GRAPH), read).unwrap() else {
            panic!("not hits");
        };
        let found: Vec<&str> = page.items.iter().map(|hit| hit.node.id.as_str()).collect();
        assert_eq!((found.as_slice(), page.total), (ids, ids.len()));
        if let Some(hit) = page.items.first() {
            assert_eq!(hit.matched, Some(Matched::Label));
        }
    }
}
