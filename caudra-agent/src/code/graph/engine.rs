//! The graph engine: `caudra __graph-engine`, one persistent child per open graph. It loads the
//! file once, builds the Grafeo index with BM25 over it, and answers reads until the registry
//! retires it. It never writes: the registry writes the file, then hands the engine the bytes it
//! wrote ([`Request::ApplyPatch`]).
//!
//! Every read applies its [`View`] before it counts or pages anything, so a historical view
//! never counts, or pages past, what it cannot show. Every answer fits [`ANSWER_BYTES`]: a page
//! that would not is cut short and marked truncated before the answer leaves the engine.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, Write};
use std::process::ExitCode;
#[cfg(debug_assertions)]
use std::thread;
use std::time::Duration;

use caudra_graph::{
    Asserted, ClaimState, Diff, Document, Fact as TimelineFact, Fields, Instant, Kind, Record,
    Status, Timeline, Value, View as Moment,
};
use caudra_graph_index::{
    Change, Direction as IndexDirection, Filter, GrafeoIndex, GraphIndex, IndexError,
    Neighbors as IndexNeighbors, Paths as IndexPaths, QUERY_BYTE_CAP, QUERY_ROW_CAP, QUERY_TIMEOUT,
    Query, Step as IndexStep, Way as IndexWay,
};
use serde::Serialize;
use serde_json::{Map, Value as Json};

#[cfg(debug_assertions)]
use super::protocol::Probe;
use super::protocol::{
    Answer, Backed, ClaimItem, Claims, Direction, Evidence, Fact, Find, Found, Hop, Identity,
    MAX_LIMIT, Neighbors, Page, Paths, QueryResult, Read, Request, Schema, SchemaEntry, Stats,
    Step, View, Way, Window,
};
use super::{
    GraphError, attachment, browse, parse, queue, record_json, resolution, sha256, value_json,
    value_of,
};
use crate::engine::frame::{self, Layout, MAGIC_START};
use crate::engine::session::{self, Answered, SessionEngine};
use crate::engine::{EngineError, Limits, MEBIBYTE, Slots, Spec};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__graph-engine";
/// What any request may take: a patch's deadline, the longest. A query gets
/// [`QUERY_TIMEOUT`] of it.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(10),
    memory: 1024 * MEBIBYTE,
};
/// The memory an engine gets before its graph: the process, mimalloc's arenas, and Grafeo's two
/// databases. A line fitted to the peaks measured on Linux puts an empty graph's data segment near
/// 105 MiB, and this is about 1.8 times that (`adr/graph-documents.md` §10).
pub const MEMORY_FLOOR: u64 = 192 * MEBIBYTE;
/// The memory an engine gets per byte of its file. On Linux a patch, which holds the old and the
/// next document at once, took the data segment to about 22 bytes per byte of the file, and this
/// is about 1.5 times that (`adr/graph-documents.md` §10).
pub const MEMORY_PER_BYTE: u64 = 32;
/// The most bytes an answer's head takes, as the index caps a query's rows.
pub const ANSWER_BYTES: usize = QUERY_BYTE_CAP;
/// What a page's items leave of [`ANSWER_BYTES`] for the rest of the answer.
const ENVELOPE_BYTES: usize = 8 * 1024;
const PAGE_BYTES: usize = ANSWER_BYTES - ENVELOPE_BYTES;
/// The page of a read that names what it reads: every item, as far as a page holds them.
pub(super) const WHOLE: Window = Window {
    limit: MAX_LIMIT,
    offset: 0,
};
/// The engines this process runs at once: as many graphs as stay open.
pub const MAX_ENGINES: usize = 8;
const STACK_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: [u8; 4] = [MAGIC_START, b'G', b'R', b'F'];
const MAX_HEAD_BYTES: usize = 1024 * 1024;
/// The file a load or a patch carries.
const MAX_PARTS: u8 = 1;
/// How much sooner than a request's deadline Grafeo stops a query itself, so the engine answers
/// with the timeout before the process that asked kills it.
const QUERY_GRACE: Duration = Duration::from_millis(500);
#[cfg(debug_assertions)]
const UNBOUNDED: Duration = Duration::from_secs(24 * 60 * 60);
const ENGINE_NAME: &str = "the graph engine";
const JOB_THREAD: &str = "graph-engine";
const PANICKED: &str = "the graph engine failed on this graph";
const NO_FILE: &str = "the graph engine was given no file";
const NO_EMBEDDINGS: &str = "this build of the graph engine loads no embeddings";
const UNREADABLE_ROWS: &str = "the graph engine could not read its own query rows";
const VALID_AT: &str = "valid_at";
const KNOWN_AT: &str = "known_at";
pub(super) const IDS: &str = "ids";
const ANSWER: &str = "the answer";
const ITEM: &str = "one item of the answer";
pub(super) const CLAIMS: &str = "claims";
const EXTENDS: &str = "extends";
pub(super) const LABEL: &str = "label";
const MERGED_INTO: &str = "merged_into";
pub(super) const PREDICATE: &str = "predicate";
pub(super) const PROPS: &str = "props";
pub(super) const SOURCE: &str = "source";
pub(super) const SUBJECT: &str = "subject";
const SUPERSEDES: &str = "supersedes";
const CONTRADICTS: &str = "contradicts";
const TARGETS: &str = "targets";
pub(super) const TYPE: &str = "type";
pub(super) const TYPES: &str = "types";
pub(super) const FROM: &str = "from";
pub(super) const TO: &str = "to";

static SLOTS: Slots = Slots::new(MAX_ENGINES);

/// The graph engine as [`crate::engine::session`] runs it.
pub struct GraphEngine;

/// What an engine loaded: the document, its index, and what it is.
pub struct Loaded {
    pub(super) identity: Identity,
    pub(super) document: Document,
    pub(super) index: GrafeoIndex,
}

impl SessionEngine for GraphEngine {
    type Load = Identity;
    type Request = Request;
    type Answer = Answer;
    type Error = GraphError;
    type State = Loaded;

    const SPEC: Spec = Spec {
        command: ENGINE_COMMAND,
        name: ENGINE_NAME,
        thread: JOB_THREAD,
        limits: LIMITS,
        stack_bytes: STACK_BYTES,
        environment: &[],
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: caudra_graph::SIZE_CAP_BYTES + MAX_HEAD_BYTES,
            max_parts: MAX_PARTS,
        },
        panicked: PANICKED,
    };

    fn load(identity: Identity, parts: Vec<Vec<u8>>) -> Result<Loaded, GraphError> {
        let bytes = only_part(parts)?;
        if identity.stamp != frame::stamp() {
            return Err(GraphError::Restart);
        }
        if identity.embedding.is_some() {
            return Err(GraphError::EngineFailed(NO_EMBEDDINGS.to_owned()));
        }
        if sha256(&bytes) != identity.sha256 {
            return Err(GraphError::Changed);
        }
        let document = parse(&bytes)?;
        drop(bytes);
        let index = GrafeoIndex::build(&document).map_err(index_error)?;
        Ok(Loaded {
            identity,
            document,
            index,
        })
    }

    fn handle(
        state: &mut Loaded,
        request: Request,
        parts: Vec<Vec<u8>>,
        time: Duration,
    ) -> Answered<Self> {
        let answer = match request {
            Request::Read(read) => answer(state, read, query_time(time))?,
            Request::ApplyPatch { base, next } => apply_patch(state, &base, next, parts)?,
            Request::Diff { old, window } => browse::diff(state, &old, only_part(parts)?, &window)?,
            #[cfg(debug_assertions)]
            Request::Probe(probe) => match probe {
                Probe::Pid => Answer::Pid(std::process::id()),
                Probe::Stall => loop {
                    thread::park();
                },
                Probe::Unbounded(gql) => query(state, &gql, &Map::new(), UNBOUNDED)?,
            },
        };
        let size = json_len(&answer);
        if size > ANSWER_BYTES {
            return Err(too_large(ANSWER, size, ANSWER_BYTES));
        }
        Ok((answer, Vec::new()))
    }
}

impl From<EngineError> for GraphError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TooLarge { what, size, limit } => Self::TooLarge {
                what: what.to_owned(),
                size,
                limit,
            },
            EngineError::TimeLimit(seconds) => Self::TimeLimit(seconds),
            EngineError::MemoryLimit(mebibytes) => Self::MemoryLimit(mebibytes),
            EngineError::StackOverflow => Self::StackOverflow,
            EngineError::Failed(why) => Self::EngineFailed(why),
            EngineError::Busy => Self::Busy,
            EngineError::Cancelled => Self::Cancelled,
            EngineError::Restart => Self::Restart,
        }
    }
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    session::run_if_asked::<GraphEngine>()
}

/// The memory cap of an engine for a file of `bytes` bytes.
pub fn memory_for(bytes: u64) -> u64 {
    MEMORY_FLOOR
        .saturating_add(bytes.saturating_mul(MEMORY_PER_BYTE))
        .min(LIMITS.memory)
}

/// How long Grafeo may run a query within a request's `time`.
fn query_time(time: Duration) -> Duration {
    time.saturating_sub(QUERY_GRACE).min(QUERY_TIMEOUT)
}

fn only_part(parts: Vec<Vec<u8>>) -> Result<Vec<u8>, GraphError> {
    let [bytes] = <[Vec<u8>; 1]>::try_from(parts)
        .map_err(|_| GraphError::EngineFailed(NO_FILE.to_owned()))?;
    Ok(bytes)
}

fn answer(state: &Loaded, read: Read, query_time: Duration) -> Result<Answer, GraphError> {
    match read {
        Read::Schema => Ok(Answer::Schema(schema(state))),
        Read::Get { ids, view } => get(state, &ids, &moment(&view)?),
        Read::Find(find) => self::find(state, &find),
        Read::Neighbors(request) => neighbors(state, &request),
        Read::Paths(request) => paths(state, &request),
        Read::Evidence {
            ids,
            predicate,
            include_retired,
            view,
            window,
        } => evidence(
            state,
            &ids,
            predicate.as_deref(),
            include_retired,
            &moment(&view)?,
            &window,
        ),
        Read::Claims(request) => claims(state, &request),
        Read::Facts { id, view } => facts(state, &id, &moment(&view)?),
        Read::Query { gql, params } => query(state, &gql, &params, query_time),
        Read::Stats => Ok(Answer::Stats(stats(state))),
        Read::Outline(view) => browse::outline(state, &view),
        Read::Rows(request) => browse::rows(state, &request),
        Read::Search(request) => browse::search(state, &request),
        Read::Focus(request) => browse::focus(state, &request),
        Read::Routes(request) => browse::routes(state, &request),
        Read::Batches(window) => browse::batches(state, &window),
        Read::Attachment(request) => attachment::attachment(state, &request),
        Read::Resolve(request) => resolution::resolve_label(state, &request),
        Read::Queue(request) => queue::queue(state, &request),
    }
}

/// Moves `state` from the file `base` to `next`, whose bytes are the one part. An engine already
/// at `next` (as one that loaded the file anew is) has nothing to do.
fn apply_patch(
    state: &mut Loaded,
    base: &str,
    next: String,
    parts: Vec<Vec<u8>>,
) -> Result<Answer, GraphError> {
    let Loaded {
        identity,
        document,
        index,
    } = state;
    if identity.sha256 != next {
        let bytes = only_part(parts)?;
        if identity.sha256 != base || sha256(&bytes) != next {
            return Err(GraphError::Changed);
        }
        let patched = parse(&bytes)?;
        let diff = Diff::new(document, &patched);
        index
            .apply(&patched, &Change::from_diff(&diff))
            .map_err(index_error)?;
        *document = patched;
        identity.sha256 = next;
    }
    Ok(Answer::Patched {
        sha256: identity.sha256.clone(),
    })
}

pub(super) fn moment(view: &View) -> Result<Moment, GraphError> {
    let instant = |field: &str, text: &Option<String>| {
        text.as_deref()
            .map(|text| {
                Instant::parse(text).ok_or_else(|| GraphError::BadTime {
                    field: field.to_owned(),
                    value: text.to_owned(),
                })
            })
            .transpose()
    };
    Ok(Moment {
        valid_at: instant(VALID_AT, &view.valid_at)?,
        known_at: instant(KNOWN_AT, &view.known_at)?,
        include_proposed: view.include_proposed,
    })
}

fn schema(state: &Loaded) -> Schema {
    let entries = |kind: Kind| {
        let declared: HashMap<&str, &Record> = state
            .document
            .records_of(&kind)
            .iter()
            .map(|record| (record.id(), record))
            .collect();
        named(&state.document, &kind)
            .into_iter()
            .map(|(id, used)| SchemaEntry {
                id: id.to_owned(),
                label: declared
                    .get(id)
                    .and_then(|record| record.str_field(LABEL))
                    .map(str::to_owned),
                gql: state.index.gql_name(&kind, id).map(str::to_owned),
                declared: declared.contains_key(id),
                used,
            })
            .collect()
    };
    Schema {
        types: entries(Kind::Type),
        link_types: entries(Kind::LinkType),
        props: entries(Kind::Prop),
    }
}

fn get(state: &Loaded, ids: &[String], view: &Moment) -> Result<Answer, GraphError> {
    within_count(IDS, ids.len(), MAX_LIMIT)?;
    let timeline = Timeline::new(&state.document);
    let mut seen = HashSet::new();
    let (known, missing): (Vec<&String>, Vec<&String>) = ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .partition(|id| timeline.is_known(id, view));
    let records = known.iter().filter_map(|id| timeline.record(id));
    Ok(Answer::Records {
        page: page(
            known.len(),
            &WHOLE,
            records.map(|record| found(&timeline, record, view)),
        )?,
        missing: missing.into_iter().cloned().collect(),
    })
}

fn find(state: &Loaded, find: &Find) -> Result<Answer, GraphError> {
    let document = &state.document;
    let view = moment(&find.view)?;
    let timeline = Timeline::new(document);
    let types = find
        .type_name
        .as_deref()
        .map(|name| resolve(document, &Kind::Type, name).map(|id| subtypes(document, &id)))
        .transpose()?;
    let conditions = find
        .conditions
        .iter()
        .map(|(name, wanted)| Ok((name.as_str(), json_value(name, wanted)?)))
        .collect::<Result<Vec<_>, GraphError>>()?;
    let objects = document.records_of(&Kind::Object);
    let mut matched: Vec<&Record> = match &find.text {
        Some(text) => state
            .index
            .search(text, objects.len().max(1))
            .map_err(index_error)?
            .items
            .iter()
            .filter_map(|hit| timeline.record(&hit.id))
            .collect(),
        None => objects.iter().collect(),
    };
    matched.retain(|object| {
        object_visible(&timeline, object, &view)
            && types
                .as_ref()
                .is_none_or(|types| object.strings(TYPES).any(|id| types.contains(id)))
            && conditions.iter().all(|(name, wanted)| {
                field_of(object, name).is_some_and(|stored| matches(stored, wanted))
            })
    });
    if let Some(order) = &find.order_by {
        matched.sort_by(|left, right| {
            let ordering = match (field_of(left, order), field_of(right, order)) {
                (Some(left), Some(right)) if find.descending => compare(right, left),
                (Some(left), Some(right)) => compare(left, right),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            ordering.then_with(|| left.id().cmp(right.id()))
        });
    }
    let items = matched
        .iter()
        .skip(find.window.offset)
        .map(|record| found(&timeline, record, &view));
    Ok(Answer::Records {
        page: page(matched.len(), &find.window, items)?,
        missing: Vec::new(),
    })
}

fn neighbors(state: &Loaded, request: &Neighbors) -> Result<Answer, GraphError> {
    within_count(IDS, request.ids.len(), MAX_LIMIT)?;
    let view = moment(&request.view)?;
    let via = resolve_all(&state.document, &request.via)?;
    let timeline = Timeline::new(&state.document);
    let active = |link: &str| link_visible(&timeline, link, &view);
    let window = &request.window;
    let hops = state
        .index
        .neighbors(&IndexNeighbors {
            ids: &request.ids,
            filter: Filter {
                direction: index_direction(request.direction),
                via: &via,
                active: Some(&active),
            },
            depth: request.depth,
            limit: reach(window),
        })
        .map_err(index_error)?;
    let items = hops.items.into_iter().skip(window.offset).map(|hop| Hop {
        origin: hop.origin,
        depth: hop.depth,
        step: step(hop.step),
    });
    Ok(Answer::Hops(page(hops.total, window, items)?))
}

fn paths(state: &Loaded, request: &Paths) -> Result<Answer, GraphError> {
    let view = moment(&request.view)?;
    let via = resolve_all(&state.document, &request.via)?;
    let timeline = Timeline::new(&state.document);
    let active = |link: &str| link_visible(&timeline, link, &view);
    let window = &request.window;
    let paths = state
        .index
        .paths(&IndexPaths {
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
    let items = paths
        .items
        .into_iter()
        .skip(window.offset)
        .map(|path| path.into_iter().map(step).collect());
    Ok(Answer::Paths(page(paths.total, window, items)?))
}

/// One piece of evidence, before it is written out.
enum Backing<'a> {
    Quote {
        link: &'a str,
        source: &'a Record,
        entry: &'a Value,
    },
    Claim {
        target: &'a str,
        claim: &'a Record,
        state: ClaimState,
    },
    Note {
        target: &'a str,
        note: &'a Record,
    },
}

fn evidence(
    state: &Loaded,
    ids: &[String],
    predicate: Option<&str>,
    include_retired: bool,
    view: &Moment,
    window: &Window,
) -> Result<Answer, GraphError> {
    within_count(IDS, ids.len(), MAX_LIMIT)?;
    let document = &state.document;
    let predicate = predicate
        .map(|name| resolve(document, &Kind::Prop, name))
        .transpose()?;
    let about = |claim: &Record| {
        predicate
            .as_deref()
            .is_none_or(|predicate| claim.str_field(PREDICATE) == Some(predicate))
    };
    let shown = |state: &ClaimState| match state {
        ClaimState::Active => true,
        ClaimState::NotYetKnown => false,
        _ => include_retired,
    };
    let timeline = Timeline::new(document);
    let visible = timeline.visible(view);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for id in ids.iter().filter(|id| seen.insert(id.as_str())) {
        let record = timeline
            .record(id)
            .ok_or_else(|| GraphError::UnknownId(id.clone()))?;
        if !timeline.is_known(id, view) {
            continue;
        }
        let target = record.id();
        match record.kind() {
            Kind::Link => {
                if predicate.is_none() {
                    found.extend(
                        timeline
                            .evidence(target, view)
                            .into_iter()
                            .filter_map(|entry| {
                                let source =
                                    entry_source(entry).and_then(|id| timeline.record(id))?;
                                Some(Backing::Quote {
                                    link: target,
                                    source,
                                    entry,
                                })
                            }),
                    );
                }
                let backing = record.strings(CLAIMS).filter_map(|id| timeline.record(id));
                found.extend(
                    backing
                        .filter(|claim| about(claim))
                        .map(|claim| (claim, timeline.claim_state(claim.id(), view)))
                        .filter(|(_, state)| shown(state))
                        .map(|(claim, state)| Backing::Claim {
                            target,
                            claim,
                            state,
                        }),
                );
            }
            Kind::Object => found.extend(
                visible
                    .claims
                    .iter()
                    .filter(|(claim, state)| {
                        shown(state)
                            && about(claim)
                            && claim
                                .str_field(SUBJECT)
                                .is_some_and(|subject| resolved(&timeline, subject) == target)
                    })
                    .map(|(claim, state)| Backing::Claim {
                        target,
                        claim,
                        state: *state,
                    }),
            ),
            Kind::Claim if about(record) => found.push(Backing::Claim {
                target,
                claim: record,
                state: timeline.claim_state(target, view),
            }),
            _ => {}
        }
        let notes = visible.notes.iter().copied();
        found.extend(
            notes
                .filter(|note| note.strings(TARGETS).any(|noted| noted == target))
                .map(|note| Backing::Note { target, note }),
        );
    }
    let items = found
        .iter()
        .skip(window.offset)
        .map(|backing| match backing {
            Backing::Quote {
                link,
                source,
                entry,
            } => Evidence::Link {
                link: (*link).to_owned(),
                source: record_json(source),
                entry: value_json(entry),
            },
            Backing::Claim {
                target,
                claim,
                state,
            } => Evidence::Claim {
                target: (*target).to_owned(),
                claim: known_lineage(&timeline, claim, view),
                state: state_name(*state).to_owned(),
                source: claim
                    .str_field(SOURCE)
                    .filter(|source| timeline.is_known(source, view))
                    .and_then(|source| timeline.record(source))
                    .map(record_json),
                received_at: timeline.receipt(claim.id()).map(|at| at.to_string()),
                superseded_by: owned(timeline.superseded_by(claim.id(), view)),
                contradicted_by: owned(timeline.contradicted_by(claim.id(), view)),
            },
            Backing::Note { target, note } => Evidence::Note {
                target: (*target).to_owned(),
                note: record_json(note),
            },
        });
    Ok(Answer::Evidence(page(found.len(), window, items)?))
}

fn claims(state: &Loaded, request: &Claims) -> Result<Answer, GraphError> {
    let document = &state.document;
    let view = moment(&request.view)?;
    let predicate = request
        .predicate
        .as_deref()
        .map(|name| resolve(document, &Kind::Prop, name))
        .transpose()?;
    let timeline = Timeline::new(document);
    let subjects = request
        .subjects
        .iter()
        .map(|id| match timeline.record(id) {
            Some(_) => Ok(resolved(&timeline, id)),
            None => Err(GraphError::UnknownId(id.clone())),
        })
        .collect::<Result<HashSet<&str>, GraphError>>()?;
    let mut claims: Vec<(&Record, ClaimState)> = timeline
        .visible(&view)
        .claims
        .into_iter()
        .filter(|(claim, state)| {
            (request.include_retired || *state == ClaimState::Active)
                && predicate
                    .as_deref()
                    .is_none_or(|predicate| claim.str_field(PREDICATE) == Some(predicate))
                && (subjects.is_empty()
                    || claim
                        .str_field(SUBJECT)
                        .is_some_and(|subject| subjects.contains(resolved(&timeline, subject))))
        })
        .collect();
    claims.sort_by_key(|(claim, _)| timeline.order(claim));
    let window = &request.window;
    let items = claims
        .iter()
        .skip(window.offset)
        .map(|(claim, state)| ClaimItem {
            claim: record_json(claim),
            state: state_name(*state).to_owned(),
        });
    Ok(Answer::Claims(page(claims.len(), window, items)?))
}

fn facts(state: &Loaded, id: &str, view: &Moment) -> Result<Answer, GraphError> {
    let timeline = Timeline::new(&state.document);
    if timeline.record(id).is_none() {
        return Err(GraphError::UnknownId(id.to_owned()));
    }
    let facts = timeline.facts(id, view);
    let items = facts.iter().map(|found| fact(found, usize::MAX));
    Ok(Answer::Facts(page(facts.len(), &WHOLE, items)?))
}

/// `found` as an answer carries it, with its first `values` values.
pub(super) fn fact(found: &TimelineFact<'_>, values: usize) -> Fact {
    Fact {
        predicate: found.predicate.to_owned(),
        values: found
            .values
            .iter()
            .take(values)
            .map(|backed| {
                let (value, object) = match backed.value {
                    Asserted::Value(value) => (Some(value_json(value)), None),
                    Asserted::Object(object) => (None, Some(object.to_owned())),
                };
                Backed {
                    value,
                    object,
                    claims: backed
                        .claims
                        .iter()
                        .map(|&claim| claim.to_owned())
                        .collect(),
                }
            })
            .collect(),
    }
}

fn query(
    state: &Loaded,
    gql: &str,
    params: &Map<String, Json>,
    timeout: Duration,
) -> Result<Answer, GraphError> {
    let params = params
        .iter()
        .map(|(name, value)| Ok((name.clone(), json_value(name, value)?)))
        .collect::<Result<Fields, GraphError>>()?;
    let output = state
        .index
        .query(&Query {
            gql,
            params,
            timeout,
            max_rows: QUERY_ROW_CAP,
            max_bytes: PAGE_BYTES,
        })
        .map_err(index_error)?;
    let rows = serde_json::from_str(&output.rows)
        .map_err(|_| GraphError::EngineFailed(UNREADABLE_ROWS.to_owned()))?;
    Ok(Answer::Query(QueryResult {
        columns: output.columns,
        rows,
        returned: output.returned,
        row_count: output.row_count,
        truncated: output.truncated,
        elapsed_ms: output.elapsed_ms,
    }))
}

fn stats(state: &Loaded) -> Stats {
    let document = &state.document;
    let count = |kind: Kind| document.records_of(&kind).len();
    Stats {
        sha256: state.identity.sha256.clone(),
        records: document.records().len(),
        objects: count(Kind::Object),
        links: count(Kind::Link),
        claims: count(Kind::Claim),
        sources: count(Kind::Source),
        notes: count(Kind::Note),
        reviews: count(Kind::Review),
    }
}

/// The items `items` gives, `window.offset` already skipped, as a page of `total`: no more than
/// the window's limit, and no more than fit [`PAGE_BYTES`]. Refused only when the first item
/// alone does not fit.
pub(super) fn page<T: Serialize>(
    total: usize,
    window: &Window,
    items: impl Iterator<Item = T>,
) -> Result<Page<T>, GraphError> {
    let mut kept = Vec::new();
    let mut used = 0;
    for item in items.take(window.limit.min(MAX_LIMIT)) {
        let size = json_len(&item) + 1;
        if used + size > PAGE_BYTES {
            if kept.is_empty() {
                return Err(too_large(ITEM, size, PAGE_BYTES));
            }
            break;
        }
        used += size;
        kept.push(item);
    }
    Ok(Page {
        truncated: window.offset.saturating_add(kept.len()) < total,
        items: kept,
        total,
        offset: window.offset,
    })
}

/// How many items a traversal must find for `window`.
pub(super) fn reach(window: &Window) -> usize {
    window.offset.saturating_add(window.limit.min(MAX_LIMIT))
}

/// Counts the bytes a value serialises to, without keeping them.
struct Counted(usize);

impl Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_len(value: &impl Serialize) -> usize {
    let mut counted = Counted(0);
    serde_json::to_writer(&mut counted, value).map_or(usize::MAX, |()| counted.0)
}

fn too_large(what: &str, size: usize, limit: usize) -> GraphError {
    GraphError::AnswerTooLarge {
        what: what.to_owned(),
        size: size as u64,
        limit: limit as u64,
    }
}

pub(super) fn within_count(what: &str, count: usize, limit: usize) -> Result<(), GraphError> {
    match count > limit {
        true => Err(GraphError::TooMany {
            what: what.to_owned(),
            count,
            limit,
        }),
        false => Ok(()),
    }
}

fn json_value(name: &str, json: &Json) -> Result<Value, GraphError> {
    value_of(json).map_err(|reason| GraphError::BadValue {
        name: name.to_owned(),
        reason,
    })
}

fn found(timeline: &Timeline<'_>, record: &Record, view: &Moment) -> Found {
    Found {
        record: record_json(record),
        status: timeline
            .status(record.id(), view)
            .map(|status| status_name(status).to_owned()),
    }
}

/// `claim` as its line writes it, but naming in `supersedes` and `contradicts` only the claims
/// the view knows.
fn known_lineage(timeline: &Timeline<'_>, claim: &Record, view: &Moment) -> Json {
    let mut json = record_json(claim);
    for field in [SUPERSEDES, CONTRADICTS] {
        if let Some(Json::Array(ids)) = json.get_mut(field) {
            ids.retain(|id| id.as_str().is_some_and(|id| timeline.is_known(id, view)));
        }
    }
    json
}

fn owned(ids: Vec<&str>) -> Vec<String> {
    ids.into_iter().map(str::to_owned).collect()
}

pub(super) fn step(step: IndexStep) -> Step {
    Step {
        start: step.start,
        link: step.link,
        link_type: step.link_type,
        way: match step.way {
            IndexWay::Out => Way::Out,
            IndexWay::In => Way::In,
        },
        end: step.end,
    }
}

pub(super) fn index_direction(direction: Direction) -> IndexDirection {
    match direction {
        Direction::Out => IndexDirection::Out,
        Direction::In => IndexDirection::In,
        Direction::Both => IndexDirection::Both,
    }
}

pub(super) fn index_error(error: IndexError) -> GraphError {
    match error {
        IndexError::Write => GraphError::ReadOnly,
        IndexError::Timeout(ms) => GraphError::QueryTimeout(u64::try_from(ms).unwrap_or(u64::MAX)),
        IndexError::UnknownObject(id) => GraphError::UnknownId(id),
        other => GraphError::Index(other.to_string()),
    }
}

pub(super) fn status_name(status: Status) -> &'static str {
    match status {
        Status::Proposed => "proposed",
        Status::Accepted => "accepted",
        Status::Disputed => "disputed",
        Status::Superseded => "superseded",
        Status::Rejected => "rejected",
    }
}

fn state_name(state: ClaimState) -> &'static str {
    match state {
        ClaimState::NotYetKnown => "not_yet_known",
        ClaimState::Rejected => "rejected",
        ClaimState::Superseded => "superseded",
        ClaimState::Proposed => "proposed",
        ClaimState::OutsideValidTime => "outside_valid_time",
        ClaimState::Active => "active",
    }
}

fn status_visible(status: Option<Status>, view: &Moment) -> bool {
    match status {
        Some(Status::Rejected | Status::Superseded) => false,
        Some(Status::Proposed) => view.include_proposed,
        _ => true,
    }
}

/// Whether a read at `view` shows `object`: known, not retired, and not merged into another.
pub(super) fn object_visible(timeline: &Timeline<'_>, object: &Record, view: &Moment) -> bool {
    timeline.is_known(object.id(), view)
        && status_visible(timeline.status(object.id(), view), view)
        && object.field(MERGED_INTO).is_none()
}

/// Whether a traversal at `view` crosses `link`: active, between objects the view knows and has
/// not retired.
pub(super) fn link_visible(timeline: &Timeline<'_>, link: &str, view: &Moment) -> bool {
    let endpoint_visible = |field: &str, record: &Record| {
        record.str_field(field).is_some_and(|object| {
            timeline.is_known(object, view) && status_visible(timeline.status(object, view), view)
        })
    };
    timeline.is_link_active(link, view)
        && timeline
            .record(link)
            .is_some_and(|record| endpoint_visible(FROM, record) && endpoint_visible(TO, record))
}

/// The object at the end of `id`'s `merged_into` chain, else `id`.
pub(super) fn resolved<'a>(timeline: &Timeline<'a>, id: &'a str) -> &'a str {
    timeline.resolve(id).unwrap_or(id)
}

pub(super) fn entry_source(entry: &Value) -> Option<&str> {
    match entry {
        Value::Object(entry) => entry.get(SOURCE).and_then(Value::as_str),
        _ => None,
    }
}

/// Every id of `kind` the document declares or uses, with how many records use it.
fn named<'a>(document: &'a Document, kind: &Kind) -> BTreeMap<&'a str, usize> {
    let mut named: BTreeMap<&str, usize> = document
        .records_of(kind)
        .iter()
        .map(|record| (record.id(), 0))
        .collect();
    let mut used = |id: &'a str| *named.entry(id).or_default() += 1;
    match kind {
        Kind::Type => document
            .records_of(&Kind::Object)
            .iter()
            .flat_map(|object| object.strings(TYPES))
            .for_each(&mut used),
        Kind::LinkType => document
            .records_of(&Kind::Link)
            .iter()
            .filter_map(|link| link.str_field(TYPE))
            .for_each(&mut used),
        Kind::Prop => {
            for kind in [Kind::Object, Kind::Link] {
                for record in document.records_of(&kind) {
                    if let Some(Value::Object(props)) = record.field(PROPS) {
                        props.keys().for_each(|prop| used(prop.as_str()));
                    }
                }
            }
            document
                .records_of(&Kind::Claim)
                .iter()
                .filter_map(|claim| claim.str_field(PREDICATE))
                .for_each(&mut used);
        }
        _ => {}
    }
    named
}

/// The id of the `kind` that `name` names: its id, its label, or the last segment of its id,
/// either of the last two in any case. Refused with the candidates when it names more than one.
pub(super) fn resolve(document: &Document, kind: &Kind, name: &str) -> Result<String, GraphError> {
    let named = named(document, kind);
    if named.contains_key(name) {
        return Ok(name.to_owned());
    }
    let labels: HashMap<&str, &str> = document
        .records_of(kind)
        .iter()
        .filter_map(|record| Some((record.id(), record.str_field(LABEL)?)))
        .collect();
    let candidates: Vec<String> = named
        .into_keys()
        .filter(|id| {
            last_segment(id).eq_ignore_ascii_case(name)
                || labels
                    .get(id)
                    .is_some_and(|label| label.eq_ignore_ascii_case(name))
        })
        .map(str::to_owned)
        .collect();
    let what = kind.name().replace('_', " ");
    match <[String; 1]>::try_from(candidates) {
        Ok([id]) => Ok(id),
        Err(candidates) if candidates.is_empty() => Err(GraphError::UnknownName {
            what,
            name: name.to_owned(),
        }),
        Err(candidates) => Err(GraphError::Ambiguous {
            what,
            name: name.to_owned(),
            candidates,
        }),
    }
}

pub(super) fn resolve_all(
    document: &Document,
    link_types: &[String],
) -> Result<Vec<String>, GraphError> {
    link_types
        .iter()
        .map(|name| resolve(document, &Kind::LinkType, name))
        .collect()
}

/// `type_id` and every type that extends it, directly or not.
pub(super) fn subtypes(document: &Document, type_id: &str) -> HashSet<String> {
    let parents: HashMap<&str, Vec<&str>> = document
        .records_of(&Kind::Type)
        .iter()
        .map(|record| (record.id(), record.strings(EXTENDS).collect()))
        .collect();
    named(document, &Kind::Type)
        .into_keys()
        .filter(|id| {
            let mut seen = BTreeSet::new();
            let mut stack = vec![*id];
            while let Some(next) = stack.pop() {
                if next == type_id {
                    return true;
                }
                if seen.insert(next) {
                    stack.extend(parents.get(next).into_iter().flatten());
                }
            }
            false
        })
        .map(str::to_owned)
        .collect()
}

fn last_segment(id: &str) -> &str {
    id.rsplit(['/', ':']).next().unwrap_or(id)
}

/// The value of `record`'s field `name`, else of its prop whose id or last segment is `name`.
fn field_of<'a>(record: &'a Record, name: &str) -> Option<&'a Value> {
    record.field(name).or_else(|| match record.field(PROPS) {
        Some(Value::Object(props)) => props.get(name).or_else(|| {
            props
                .iter()
                .find(|(prop, _)| last_segment(prop) == name)
                .map(|(_, value)| value)
        }),
        _ => None,
    })
}

/// Whether `stored` is `wanted`: equal, an array holding it, a literal whose text it is, or the
/// same number.
fn matches(stored: &Value, wanted: &Value) -> bool {
    match (stored, wanted) {
        (Value::Array(items), wanted) if !matches!(wanted, Value::Array(_)) => {
            items.iter().any(|item| matches(item, wanted))
        }
        (Value::Literal(literal), Value::String(text)) => literal.value() == text,
        _ => match (number(stored), number(wanted)) {
            (Some(stored), Some(wanted)) => stored == wanted,
            _ => stored == wanted,
        },
    }
}

fn compare(left: &Value, right: &Value) -> Ordering {
    match (number(left), number(right)) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        _ => text(left).cmp(&text(right)),
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(number) => Some(*number as f64),
        Value::Float(number) => Some(*number),
        _ => None,
    }
}

fn text(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Literal(literal) => Cow::Borrowed(literal.value()),
        other => Cow::Owned(other.to_json()),
    }
}
