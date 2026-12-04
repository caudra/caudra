use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use event_listener::Event;
use serde_json::{Map, Value as Json, json};
use tempfile::TempDir;
use test_case::test_case;

use super::engine::{ANSWER_BYTES, GraphEngine, LIMITS, Loaded, memory_for};
use super::protocol::{
    Answer, Evidence, Find, Identity, Neighbors, Page, Patch, PatchOp, Read, Request, View, Window,
};
use super::*;
use crate::engine::frame;
use crate::engine::session::{Launch, SessionEngine};

pub(super) const EARLY: &str = "2025-03-01";
pub(super) const PERSON: &str = "t:local/Person";
const AMBIGUOUS: &str = "Person";
pub(super) const ADA: &str = "o_ada";
pub(super) const ACME: &str = "o_acme";
pub(super) const ADA_AT_ACME: &str = "l_ada_acme";
pub(super) const EARLY_CLAIM: &str = "c_early";
pub(super) const LATE_CLAIM: &str = "c_late";
pub(super) const LATE_NOTE: &str = "n_late";
const WRITER: &str = "user";
const GRAPH_FILE: &str = "people.cgraph";
const OTHER_FILE: &str = "other.cgraph";
const PADDING_BYTES: usize = 4 * 1024;
const PADDED_OBJECTS: usize = 150;
const TICK: Duration = Duration::from_secs(1);
/// How long a test waits for the reaper to act on a clock it moved.
const REAPER_WAIT: Duration = Duration::from_secs(30);
/// People, two `Person` types, and what was known about Ada before and after June 2025.
pub(super) const GRAPH: &str = r#"{"cgraph":0,"id":"people"}
{"kind":"type","id":"t:local/Person","label":"Person","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"type","id":"t:other/Person","label":"Person","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"type","id":"t:local/Company","label":"Company","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"link_type","id":"lt:local/works_at","label":"works at","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"prop","id":"p:local/role","datatype":"string","label":"role","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"source","id":"s_web","title":"Early page","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"source","id":"s_late","title":"Late page","recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_acme","label":"Acme","types":["t:local/Company"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_ada","label":"Ada","types":["t:local/Person"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_bob","label":"Bob","types":["t:local/Person"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_cy","label":"Cy","types":["t:local/Person"],"recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
{"kind":"link","id":"l_ada_acme","from":"o_ada","to":"o_acme","type":"lt:local/works_at","evidence":[{"source":"s_web","selector":{"exact":"Ada works at Acme"}},{"source":"s_late","selector":{"exact":"Ada leads at Acme"}}],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"link","id":"l_bob_acme","from":"o_bob","to":"o_acme","type":"lt:local/works_at","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"link","id":"l_cy_acme","from":"o_cy","to":"o_acme","type":"lt:local/works_at","recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
{"kind":"claim","id":"c_early","subject":"o_ada","predicate":"p:local/role","value":"engineer","source":"s_web","selector":{"exact":"Ada is an engineer"},"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"claim","id":"c_late","subject":"o_ada","predicate":"p:local/role","value":"lead","source":"s_late","selector":{"exact":"Ada leads"},"supersedes":["c_early"],"recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
{"kind":"note","id":"n_late","author":"user","body":"Ada was promoted.","targets":["o_ada"],"recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
"#;

const PROMOTION_CLAIM: &str = "c_chief";
/// A claim that supersedes Ada's latest role.
const PROMOTION: &str = r#"{"kind":"claim","id":"c_chief","subject":"o_ada","predicate":"p:local/role","value":"chief","source":"s_late","selector":{"exact":"Ada runs Acme"},"supersedes":["c_late"],"recorded_at":"2025-09-01T00:00:00Z","recorded_by":"user"}"#;

pub(super) fn identity(bytes: &[u8]) -> Identity {
    Identity {
        sha256: sha256(bytes),
        stamp: frame::stamp().to_owned(),
        embedding: None,
    }
}

pub(super) fn load(text: &str) -> Loaded {
    let bytes = text.as_bytes().to_vec();
    GraphEngine::load(identity(&bytes), vec![bytes]).unwrap()
}

pub(super) fn ask(state: &mut Loaded, read: Read) -> Result<Answer, GraphError> {
    GraphEngine::handle(state, Request::Read(read), Vec::new(), LIMITS.time)
        .map(|(answer, _)| answer)
}

pub(super) fn early() -> View {
    View {
        known_at: Some(EARLY.to_owned()),
        ..View::default()
    }
}

fn find_people(view: View, window: Window) -> Read {
    Read::Find(Find {
        type_name: Some(PERSON.to_owned()),
        view,
        window,
        ..Find::default()
    })
}

fn ids(page: &Page<protocol::Found>) -> Vec<&str> {
    page.items
        .iter()
        .filter_map(|found| found.record["id"].as_str())
        .collect()
}

fn records(answer: Answer) -> Page<protocol::Found> {
    match answer {
        Answer::Records { page, .. } => page,
        other => panic!("not records: {other:?}"),
    }
}

fn never() -> Stop {
    Arc::new(|| false)
}

#[test_case(View::default(), Window { limit: 1, offset: 0 }, 3, &["o_ada"], true ; "everything_first_page")]
#[test_case(early(), Window { limit: 1, offset: 0 }, 2, &["o_ada"], true ; "early_first_page")]
#[test_case(early(), Window { limit: 1, offset: 1 }, 2, &["o_bob"], false ; "early_last_page")]
fn a_find_counts_and_pages_what_its_view_shows(
    view: View,
    window: Window,
    total: usize,
    shown: &[&str],
    truncated: bool,
) {
    let mut state = load(GRAPH);
    let page = records(ask(&mut state, find_people(view, window)).unwrap());
    assert_eq!(
        (page.total, ids(&page), page.truncated),
        (total, shown.to_vec(), truncated)
    );
}

#[test_case(View::default(), 3 ; "everything")]
#[test_case(early(), 2 ; "early")]
fn neighbors_count_only_links_their_view_shows(view: View, total: usize) {
    let mut state = load(GRAPH);
    let read = Read::Neighbors(Neighbors {
        ids: vec![ACME.to_owned()],
        via: Vec::new(),
        direction: protocol::Direction::Both,
        depth: 1,
        view,
        window: Window::default(),
    });
    match ask(&mut state, read).unwrap() {
        Answer::Hops(page) => assert_eq!((page.total, page.items.len()), (total, total)),
        other => panic!("not hops: {other:?}"),
    }
}

/// What backs Ada and her link, as `(kind, record)` pairs: quotes by their source.
fn backing(view: View, id: &str) -> Vec<(&'static str, String)> {
    let mut state = load(GRAPH);
    let read = Read::Evidence {
        ids: vec![id.to_owned()],
        predicate: None,
        include_retired: false,
        view,
        window: Window::default(),
    };
    let Answer::Evidence(page) = ask(&mut state, read).unwrap() else {
        panic!("not evidence");
    };
    page.items
        .into_iter()
        .map(|evidence| match evidence {
            Evidence::Link { source, .. } => ("quote", source["id"].to_string()),
            Evidence::Claim { claim, .. } => ("claim", claim["id"].to_string()),
            Evidence::Note { note, .. } => ("note", note["id"].to_string()),
        })
        .collect()
}

#[test_case(View::default(), ADA, &[("claim", LATE_CLAIM), ("note", LATE_NOTE)] ; "object_now")]
#[test_case(early(), ADA, &[("claim", EARLY_CLAIM)] ; "object_early")]
#[test_case(View::default(), ADA_AT_ACME, &[("quote", "s_web"), ("quote", "s_late")] ; "link_now")]
#[test_case(early(), ADA_AT_ACME, &[("quote", "s_web")] ; "link_early")]
fn evidence_recorded_after_known_at_stays_hidden(
    view: View,
    id: &str,
    expected: &[(&'static str, &str)],
) {
    let expected: Vec<(&str, String)> = expected
        .iter()
        .map(|(kind, id)| (*kind, Json::from(*id).to_string()))
        .collect();
    assert_eq!(backing(view, id), expected);
}

/// The claims behind each of Ada's facts, as `state` answers them.
fn ada_backing(state: &mut Loaded) -> Vec<Vec<String>> {
    let read = Read::Facts {
        id: ADA.to_owned(),
        view: View::default(),
    };
    let Answer::Facts(page) = ask(state, read).unwrap() else {
        panic!("not facts");
    };
    page.items
        .into_iter()
        .flat_map(|fact| fact.values)
        .map(|backed| backed.claims)
        .collect()
}

#[test]
fn a_patch_moves_the_engines_timeline_to_the_patched_document() {
    let mut state = load(GRAPH);
    assert_eq!(ada_backing(&mut state), [[LATE_CLAIM]]);
    let patched = format!("{GRAPH}{PROMOTION}\n").into_bytes();
    let request = Request::ApplyPatch {
        base: sha256(GRAPH.as_bytes()),
        next: sha256(&patched),
    };
    GraphEngine::handle(&mut state, request, vec![patched], LIMITS.time).unwrap();
    assert_eq!(ada_backing(&mut state), [[PROMOTION_CLAIM]]);
}

#[test]
fn an_ambiguous_type_label_is_refused_with_its_candidates() {
    let mut state = load(GRAPH);
    let read = Read::Find(Find {
        type_name: Some(AMBIGUOUS.to_owned()),
        ..Find::default()
    });
    assert_eq!(
        ask(&mut state, read),
        Err(GraphError::Ambiguous {
            what: "type".to_owned(),
            name: AMBIGUOUS.to_owned(),
            candidates: vec![PERSON.to_owned(), "t:other/Person".to_owned()],
        })
    );
}

#[test_case("INSERT (:Object {id: 'o_new'})" ; "insert")]
#[test_case("MATCH (n:Object) SET n.label = 'x'" ; "set")]
#[test_case("MATCH (n:Object) DETACH DELETE n" ; "delete")]
fn a_gql_write_is_refused(gql: &str) {
    let mut state = load(GRAPH);
    let read = Read::Query {
        gql: gql.to_owned(),
        params: Map::new(),
    };
    assert_eq!(ask(&mut state, read), Err(GraphError::ReadOnly));
}

#[test]
fn a_page_past_the_answer_cap_is_cut_short() {
    let padding = "x".repeat(PADDING_BYTES);
    let objects: String = (0..PADDED_OBJECTS)
        .map(|index| {
            format!(r#"{{"kind":"object","id":"o_{index:03}","label":"{padding}"}}"#) + "\n"
        })
        .collect();
    let mut state = load(&format!("{{\"cgraph\":0}}\n{objects}"));
    let read = Read::Find(Find {
        window: Window {
            limit: PADDED_OBJECTS,
            offset: 0,
        },
        ..Find::default()
    });
    let answer = ask(&mut state, read).unwrap();
    assert!(serde_json::to_vec(&answer).unwrap().len() <= ANSWER_BYTES);
    let page = records(answer);
    assert!(page.items.len() < PADDED_OBJECTS, "{}", page.items.len());
    assert_eq!((page.total, page.truncated), (PADDED_OBJECTS, true));
}

#[test]
fn memory_grows_with_the_file_up_to_the_engines_cap() {
    assert!(memory_for(0) < memory_for(1_000_000));
    assert_eq!(
        memory_for(caudra_graph::SIZE_CAP_BYTES as u64 * 10),
        LIMITS.memory
    );
}

/// A clock that moves only when a test moves it.
struct FakeClock {
    now: Mutex<Instant>,
    moved: Event,
}

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(Instant::now()),
            moved: Event::new(),
        })
    }

    fn advance(&self, by: Duration) {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) += by;
        self.moved.notify(usize::MAX);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sleep_until(&self, deadline: Instant) -> Sleep<'_> {
        Box::pin(async move {
            loop {
                let moved = self.moved.listen();
                if self.now() >= deadline {
                    return;
                }
                moved.await;
            }
        })
    }
}

fn registry(budget: u64, clock: Arc<FakeClock>) -> Arc<Graphs> {
    Graphs::new(Options {
        launch: Launch::InProcess,
        budget,
        clock,
        ..Options::default()
    })
}

fn graph_file(directory: &TempDir, name: &str, text: &str) -> PathBuf {
    let path = directory.path().join(name);
    fs::write(&path, text).unwrap();
    path
}

fn stats(graph: &Graph) -> Result<protocol::Stats, GraphError> {
    match smol::block_on(graph.read(Read::Stats, never()))? {
        Answer::Stats(stats) => Ok(stats),
        other => panic!("not stats: {other:?}"),
    }
}

fn upsert(id: &str, fields: Json) -> PatchOp {
    let Json::Object(fields) = fields else {
        panic!("fields must be an object");
    };
    PatchOp::Upsert {
        kind: None,
        id: Some(id.to_owned()),
        fields,
    }
}

fn patch(graph: &Graph, base: &str, ops: Vec<PatchOp>) -> Result<protocol::Patched, GraphError> {
    let patch = Patch {
        base: base.to_owned(),
        ops,
        writer: WRITER.to_owned(),
    };
    smol::block_on(graph.patch(patch, never()))
}

/// What a fixed set of reads answers, for comparing two engines.
fn survey(graph: &Graph) -> Vec<Answer> {
    let reads = [
        Read::Stats,
        find_people(View::default(), Window::default()),
        Read::Neighbors(Neighbors {
            ids: vec![ACME.to_owned()],
            via: vec!["works at".to_owned()],
            direction: protocol::Direction::In,
            depth: 1,
            view: View::default(),
            window: Window::default(),
        }),
        Read::Find(Find {
            text: Some("Dan".to_owned()),
            ..Find::default()
        }),
    ];
    reads
        .into_iter()
        .map(|read| smol::block_on(graph.read(read, never())).unwrap())
        .collect()
}

#[test]
fn a_patched_engine_answers_as_one_loaded_from_the_written_file() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let clock = FakeClock::new();
    let graphs = registry(BUDGET, clock.clone());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let base = stats(&graph).unwrap().sha256;
    let patched = patch(
        &graph,
        &base,
        vec![
            upsert("o_dan", json!({"label": "Dan", "types": [PERSON]})),
            upsert(
                "l_dan_acme",
                json!({"from": "o_dan", "to": ACME, "type": "lt:local/works_at"}),
            ),
            upsert(ADA, json!({"label": "Ada Lovelace"})),
        ],
    )
    .unwrap();
    assert_eq!(patched.written, ["o_dan", "l_dan_acme", ADA]);
    assert_eq!(patched.sha256, sha256(&fs::read(&path).unwrap()));
    assert!(graphs.is_loaded(&path));
    let fresh = registry(BUDGET, clock);
    let reloaded = smol::block_on(fresh.open(&path)).unwrap();
    assert_eq!(survey(&graph), survey(&reloaded));
    assert_eq!(stats(&graph).unwrap().sha256, patched.sha256);
}

#[test]
fn a_patch_from_an_old_base_is_refused_with_the_current_one() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let base = graph.sha256().to_owned();
    let first = patch(
        &graph,
        &base,
        vec![upsert("o_dan", json!({"label": "Dan"}))],
    )
    .unwrap();
    assert_eq!(
        patch(
            &graph,
            &base,
            vec![upsert("o_eve", json!({"label": "Eve"}))]
        ),
        Err(GraphError::StaleBase {
            base,
            current: first.sha256,
        })
    );
}

fn propose(graph: &Graph, base: &str) -> Result<protocol::Proposed, GraphError> {
    let Json::Object(fields) = json!({"label": "Dan", "types": [PERSON]}) else {
        unreachable!("an object literal");
    };
    let propose = protocol::Propose {
        base: base.to_owned(),
        records: vec![protocol::Proposal {
            kind: protocol::ProposalKind::Object,
            id: None,
            fields,
        }],
        texts: Default::default(),
        reason: None,
        writer: WRITER.to_owned(),
    };
    smol::block_on(graph.propose(propose, never()))
}

#[test]
fn a_proposal_is_written_from_its_base_and_queued_once() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let base = graph.sha256().to_owned();

    let first = propose(&graph, &base).unwrap();
    let again = propose(&graph, &first.sha256).unwrap();

    assert_eq!((first.written.len(), first.queued.len()), (1, 1));
    assert_eq!(first.sha256, sha256(&fs::read(&path).unwrap()));
    assert_eq!(
        (again.sha256.as_str(), again.unchanged.as_slice()),
        (first.sha256.as_str(), first.written.as_slice())
    );
    assert!(matches!(
        propose(&graph, &base),
        Err(GraphError::StaleBase { .. })
    ));
    let proposed = View {
        include_proposed: true,
        ..View::default()
    };
    let shown = |view: View| {
        records(smol::block_on(graph.read(find_people(view, Window::default()), never())).unwrap())
            .total
    };
    assert_eq!(shown(proposed), shown(View::default()) + 1);
}

/// Two registries, as two processes, patch the file from one base at once: both check and
/// validate before either writes, and only one write lands.
#[test]
fn of_two_concurrent_patches_from_one_base_one_is_refused_as_stale() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let base = sha256(GRAPH.as_bytes());
    let checked = Arc::new(Barrier::new(2));
    let patched: Vec<_> = ["o_dan", "o_eve"]
        .map(|id| {
            let (path, base, checked) = (path.clone(), base.clone(), Arc::clone(&checked));
            thread::spawn(move || {
                let graphs = registry(BUDGET, FakeClock::new());
                let graph = smol::block_on(graphs.open(&path)).unwrap();
                let waited = AtomicBool::new(false);
                let stop: Stop = Arc::new(move || {
                    if !waited.swap(true, Ordering::SeqCst) {
                        checked.wait();
                    }
                    false
                });
                let patch = Patch {
                    base,
                    ops: vec![upsert(id, json!({"label": id}))],
                    writer: WRITER.to_owned(),
                };
                smol::block_on(graph.patch(patch, stop))
            })
        })
        .into_iter()
        .map(|patching| patching.join().unwrap())
        .collect();
    let written = sha256(&fs::read(&path).unwrap());
    let (landed, refused): (Vec<_>, Vec<_>) = patched.into_iter().partition(Result::is_ok);
    assert_eq!(landed.len(), 1, "{refused:?}");
    assert_eq!(landed[0].as_ref().unwrap().sha256, written);
    assert_eq!(
        refused[0],
        Err(GraphError::StaleBase {
            base,
            current: written,
        })
    );
}

#[test_case(vec![upsert(EARLY_CLAIM, json!({"value": "boss"}))], GraphError::Immutable { id: EARLY_CLAIM.to_owned(), kind: "claim".to_owned() } ; "a_claim_is_never_edited")]
#[test_case(vec![PatchOp::Remove { id: LATE_NOTE.to_owned() }], GraphError::Immutable { id: LATE_NOTE.to_owned(), kind: "note".to_owned() } ; "a_note_is_never_removed")]
#[test_case(vec![PatchOp::Remove { id: "o_nobody".to_owned() }], GraphError::UnknownId("o_nobody".to_owned()) ; "an_unknown_record_is_not_removed")]
#[test_case(vec![upsert(ADA, json!({"kind": "link"}))], GraphError::BadRecord { id: ADA.to_owned(), reason: "field \"kind\" is reserved".to_owned() } ; "a_reserved_field_is_named")]
fn a_patch_that_breaks_a_rule_is_refused_and_writes_nothing(
    ops: Vec<PatchOp>,
    refused: GraphError,
) {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    assert_eq!(patch(&graph, graph.sha256(), ops), Err(refused));
    assert_eq!(fs::read_to_string(&path).unwrap(), GRAPH);
}

#[test]
fn a_patch_leaving_a_dangling_link_is_refused_as_invalid() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let ops = vec![PatchOp::Remove {
        id: ACME.to_owned(),
    }];
    assert!(matches!(
        patch(&graph, graph.sha256(), ops),
        Err(GraphError::Invalid(_))
    ));
}

#[test]
fn a_file_changed_on_disk_is_loaded_again_once_opened_again() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let before = stats(&graph).unwrap();
    let changed = GRAPH.replace("\"Bob\"", "\"Robert\"");
    fs::write(&path, &changed).unwrap();
    let reopened = smol::block_on(graphs.open(&path)).unwrap();
    assert_eq!(stats(&graph), Err(GraphError::Changed));
    let after = stats(&reopened).unwrap();
    assert_eq!(after.sha256, sha256(changed.as_bytes()));
    assert_ne!(after.sha256, before.sha256);
}

#[test]
fn an_engine_idle_past_the_idle_time_is_ended_without_a_call() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let clock = FakeClock::new();
    let graphs = registry(BUDGET, clock.clone());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    stats(&graph).unwrap();
    clock.advance(IDLE_TIME - TICK);
    assert!(!graphs.ended_within(&path, Duration::ZERO));
    clock.advance(TICK);
    assert!(graphs.ended_within(&path, REAPER_WAIT));
    stats(&graph).unwrap();
    assert!(graphs.is_loaded(&path));
}

#[test]
fn the_reaper_keeps_no_registry_alive() {
    let graphs = Arc::downgrade(&registry(BUDGET, FakeClock::new()));
    let deadline = Instant::now() + REAPER_WAIT;
    while graphs.strong_count() > 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(graphs.strong_count(), 0);
}

#[test]
fn the_least_recently_used_engine_makes_room_for_another() {
    let directory = TempDir::new().unwrap();
    let first = graph_file(&directory, GRAPH_FILE, GRAPH);
    let second = graph_file(&directory, OTHER_FILE, GRAPH);
    let clock = FakeClock::new();
    let graphs = registry(memory_for(GRAPH.len() as u64), clock.clone());
    let one = smol::block_on(graphs.open(&first)).unwrap();
    let other = smol::block_on(graphs.open(&second)).unwrap();
    stats(&one).unwrap();
    clock.advance(TICK);
    stats(&other).unwrap();
    assert!(!graphs.is_loaded(&first));
    assert!(graphs.is_loaded(&second));
}

fn queued(graph: &Graph) -> protocol::Pending {
    match smol::block_on(graph.read(Read::Queue(protocol::Queue::default()), never())) {
        Ok(Answer::Queue(pending)) => pending,
        other => panic!("not a queue: {other:?}"),
    }
}

fn review(
    graph: &Graph,
    base: &str,
    target: &str,
    verdict: protocol::Verdict,
) -> Result<protocol::Reviewed, GraphError> {
    let review = protocol::Review {
        base: base.to_owned(),
        decisions: vec![protocol::Decision {
            target: target.to_owned(),
            verdict,
            reason: None,
        }],
        writer: WRITER.to_owned(),
    };
    smol::block_on(graph.review(review, never()))
}

#[test]
fn a_reviewed_entry_leaves_the_queue_and_a_reopen_brings_it_back() {
    let directory = TempDir::new().unwrap();
    let path = graph_file(&directory, GRAPH_FILE, GRAPH);
    let graphs = registry(BUDGET, FakeClock::new());
    let graph = smol::block_on(graphs.open(&path)).unwrap();
    let proposed = propose(&graph, graph.sha256()).unwrap();
    let dan = proposed.written[0].as_str();

    let accepted = review(&graph, &proposed.sha256, dan, protocol::Verdict::Accept).unwrap();
    let emptied = queued(&graph).page.total;
    let reopened = review(&graph, &accepted.sha256, dan, protocol::Verdict::Reopen).unwrap();

    assert_eq!(queued(&graph).page.items[0].reviews.len(), 3);
    assert_eq!(emptied, 0);
    assert_eq!(reopened.sha256, sha256(&fs::read(&path).unwrap()));
    assert!(matches!(
        review(&graph, &proposed.sha256, dan, protocol::Verdict::Reject),
        Err(GraphError::StaleBase { .. })
    ));
}

mod screening {
    use async_trait::async_trait;
    use caudra_config::decisions::{
        DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig,
    };
    use caudra_decision::{
        Answer as DecisionAnswer, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest,
        DecisionResponse, Usage,
    };
    use caudra_storage::StateDir;

    use super::super::screening::{SAME, Screener};
    use super::*;
    use crate::CancelToken;
    use crate::decisions::{DecisionContext, Decisions};

    const MODEL: &str = "screening-model";
    const BASE_URL: &str = "http://127.0.0.1:1";
    const CONFIDENCE: f64 = 0.8;
    /// Ada's label written another way, so the proposal is new but has her as a namesake.
    const ADA_AGAIN: &str = "ADA";

    /// Answers every choice with `answer`, or gives no answer in time without one.
    struct Judge {
        answer: Option<&'static str>,
    }

    #[async_trait]
    impl DecisionEngine for Judge {
        async fn decide(
            &self,
            request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            let answer = self.answer.ok_or(DecisionError::Timeout)?;
            let answers = request
                .questions
                .iter()
                .map(|(id, question)| {
                    let criteria = question.criteria.clone().unwrap_or_default();
                    let options = criteria.as_object().unwrap().keys().cloned();
                    let choice = ChoiceAnswer {
                        choice: answer.to_owned(),
                        probabilities: options
                            .map(|option| {
                                let chosen = f64::from(u8::from(option == answer));
                                (option, chosen)
                            })
                            .collect(),
                        confidence: CONFIDENCE,
                    };
                    (id.clone(), DecisionAnswer::Choice(choice))
                })
                .collect();
            Ok(DecisionResponse {
                model: MODEL.to_owned(),
                answers,
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                cache_hit: false,
            })
        }
    }

    fn screener(directory: &TempDir, answer: Option<&'static str>) -> Screener {
        let config = DecisionsConfig {
            endpoint: Some(DecisionEndpoint::new(
                DecisionProtocol::TypeSafe.as_str(),
                DecisionProtocol::TypeSafe,
                BASE_URL.parse().unwrap(),
            )),
            features: DecisionFeatures::OFF,
            ..Default::default()
        };
        let state = StateDir::from_path(directory.path().join("state"));
        Screener {
            decisions: Decisions::with_engine(config, &state, Judge { answer }).unwrap(),
            context: DecisionContext {
                project: None,
                meta: Json::Null,
            },
            cancel: CancelToken::none(),
        }
    }

    /// A graph holding a proposed object with Ada as its namesake, and that object's id.
    fn proposed_namesake(directory: &TempDir) -> (Graph, String) {
        let path = graph_file(directory, GRAPH_FILE, GRAPH);
        let graphs = registry(BUDGET, FakeClock::new());
        let graph = smol::block_on(graphs.open(&path)).unwrap();
        let Json::Object(fields) = json!({"label": ADA_AGAIN, "types": [PERSON]}) else {
            unreachable!("an object literal");
        };
        let propose = protocol::Propose {
            base: graph.sha256().to_owned(),
            records: vec![protocol::Proposal {
                kind: protocol::ProposalKind::Object,
                id: None,
                fields,
            }],
            texts: Default::default(),
            reason: None,
            writer: WRITER.to_owned(),
        };
        let proposed = smol::block_on(graph.propose(propose, never())).unwrap();
        (graph, proposed.written[0].clone())
    }

    #[test]
    fn a_judgement_is_kept_as_a_suggestion_and_the_entry_stays_queued() {
        let directory = TempDir::new().unwrap();
        let (graph, target) = proposed_namesake(&directory);
        let screener = screener(&directory, Some(SAME));

        let screened =
            smol::block_on(screener.screen(&graph, vec![target.clone()], never())).unwrap();
        let again = smol::block_on(screener.screen(&graph, vec![target.clone()], never())).unwrap();

        let pending = queued(&graph);
        let entry = &pending.page.items[0];
        assert_eq!(entry.target, target);
        let suggestion = entry.suggestion.as_ref().unwrap();
        assert_eq!(screened.suggestions, [suggestion.review.as_str()]);
        assert_eq!(
            suggestion.judgement,
            protocol::Judgement {
                answer: SAME.to_owned(),
                verdict: Some(protocol::Verdict::Reject),
                confidence: CONFIDENCE,
                model: Some(MODEL.to_owned()),
                about: Some(ADA.to_owned()),
            }
        );
        assert_eq!(again, protocol::Screened::default());
    }

    #[test]
    fn an_entry_without_an_answer_in_time_stays_queued_without_a_judgement() {
        let directory = TempDir::new().unwrap();
        let (graph, target) = proposed_namesake(&directory);
        let before = fs::read(graph.path()).unwrap();

        let screened = smol::block_on(screener(&directory, None).screen(
            &graph,
            vec![target.clone()],
            never(),
        ))
        .unwrap();

        assert_eq!(screened.unanswered, [target]);
        assert_eq!(screened.sha256, None);
        assert_eq!(fs::read(graph.path()).unwrap(), before);
        assert_eq!(queued(&graph).page.items[0].suggestion, None);
    }
}
