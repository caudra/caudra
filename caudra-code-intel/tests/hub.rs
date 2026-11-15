use std::{
    fs,
    future::Future,
    path::Path,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use caudra_code_intel::{
    CodeIntelHub, Event, Freshness, IndexState, RootHandle, Scope, Sequenced, Status,
};
use flume::Receiver;
use tempfile::TempDir;
use test_case::test_case;
use workcell_code_intel::{
    OverlayOwner, Position, PositionEncoding, Query, QueryContext, Request, Response, Symbol,
};

const WAIT: Duration = Duration::from_secs(60);
const ROOTS: usize = 4;
const MAX_FILES: usize = 100;
const CAPACITY: usize = 1024;
/// Long enough that no disk snapshot is rebuilt unasked while a test runs.
const NEVER: Duration = Duration::from_secs(3600);
const LIB: &str = "src/lib.rs";
const CLEAN: &str = "pub fn alpha() {}\n";
const BROKEN: &str = "fn main() {\n    let x = 1\n}\n";
const MISSING_SEMICOLON: &str = "missing `;`";
const OWNER_A: &str = "a";
const OWNER_B: &str = "b";
const UTIL: &str = "pub fn helper() {}\n";
const DRAFT_CALLS: &str = "fn drafted() {}\nfn caller() {\n    drafted(); helper();\n}\n";
const CALL_LINE: u32 = 2;
const DRAFTED_CALL: u32 = 5;
const HELPER_CALL: u32 = 17;

type Boxed = Pin<Box<dyn Future<Output = ()>>>;

fn deadline() -> Instant {
    Instant::now() + WAIT
}

fn owner(name: &str) -> OverlayOwner {
    OverlayOwner(name.to_owned())
}

fn project(files: &[(&str, &str)]) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in files {
        write(root.path(), path, text);
    }
    root
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn hub() -> CodeIntelHub {
    CodeIntelHub::new(ROOTS).with_debounce(NEVER)
}

fn next_until(events: &Receiver<Sequenced>, wanted: impl Fn(&Event) -> bool) -> Event {
    loop {
        let sequenced = events
            .recv_deadline(deadline())
            .expect("the awaited event never came");
        if wanted(&sequenced.event) {
            return sequenced.event;
        }
    }
}

fn status_until(events: &Receiver<Sequenced>, wanted: impl Fn(&Status) -> bool) -> Status {
    match next_until(
        events,
        |event| matches!(event, Event::Status(status) if wanted(status)),
    ) {
        Event::Status(status) => status,
        _ => unreachable!(),
    }
}

fn ready(root: &RootHandle) -> Status {
    let events = root.subscribe(None, PositionEncoding::Utf8, CAPACITY);
    status_until(&events, |status| status.state == IndexState::Ready)
}

fn diagnostics_of(event: &Event, scope: &Scope, path: &str) -> Option<Vec<String>> {
    match event {
        Event::Diagnostics(scoped) if scoped.scope == *scope && scoped.report.path == path => Some(
            scoped
                .report
                .items
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect(),
        ),
        _ => None,
    }
}

async fn messages(root: &RootHandle, path: &str, owner: Option<&OverlayOwner>) -> Vec<String> {
    root.diagnostics(path, owner, PositionEncoding::Utf8, deadline())
        .await
        .unwrap()
        .unwrap()
        .items
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

fn symbols(query: &str) -> Request {
    Request {
        context: QueryContext::default(),
        query: Query::WorkspaceSymbols {
            query: query.to_owned(),
            limit: 10,
        },
    }
}

fn names(response: &Response) -> Vec<String> {
    match response {
        Response::WorkspaceSymbols(found) => found
            .iter()
            .map(|symbol: &Symbol| symbol.name.clone())
            .collect(),
        other => panic!("not workspace symbols: {other:?}"),
    }
}

#[test]
fn the_crawl_indexes_sources_and_reports_their_diagnostics() {
    let dir = project(&[(LIB, CLEAN), ("src/main.rs", BROKEN), ("LICENSE", "MIT\n")]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let status = ready(&root);
    assert_eq!(status.coverage.indexed, 2);
    assert!(status.complete);

    let state =
        smol::block_on(root.diagnostics_state(None, PositionEncoding::Utf8, deadline())).unwrap();
    let reported: Vec<(&str, Vec<&str>)> = state
        .reports
        .iter()
        .map(|scoped| {
            let messages = scoped.report.items.iter().map(|item| item.message.as_str());
            (scoped.report.path.as_str(), messages.collect())
        })
        .collect();
    assert_eq!(reported, [("src/main.rs", vec![MISSING_SEMICOLON])]);
}

#[test]
fn refresh_applies_a_write_at_once() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    ready(&root);
    smol::block_on(async {
        assert!(messages(&root, LIB, None).await.is_empty());
        write(dir.path(), LIB, BROKEN);
        root.refresh([dir.path().join(LIB)], deadline())
            .await
            .unwrap();
        assert_eq!(messages(&root, LIB, None).await, [MISSING_SEMICOLON]);
    });
}

#[test]
fn a_change_on_disk_reaches_the_index_without_a_refresh() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let events = root.subscribe(None, PositionEncoding::Utf8, CAPACITY);
    status_until(&events, |status| {
        status.state == IndexState::Ready && status.watching
    });

    write(dir.path(), "src/new.rs", BROKEN);
    let reported = next_until(&events, |event| {
        diagnostics_of(event, &Scope::Disk, "src/new.rs").is_some()
    });
    assert_eq!(
        diagnostics_of(&reported, &Scope::Disk, "src/new.rs").unwrap(),
        [MISSING_SEMICOLON]
    );

    fs::remove_file(dir.path().join("src/new.rs")).unwrap();
    next_until(&events, |event| {
        *event
            == Event::Cleared {
                scope: Scope::Disk,
                path: "src/new.rs".to_owned(),
            }
    });
}

#[test]
fn an_overlay_is_seen_only_by_its_owner() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    ready(&root);
    let (author, reader) = (owner(OWNER_A), owner(OWNER_B));
    let authors_events = root.subscribe(Some(author.clone()), PositionEncoding::Utf8, CAPACITY);
    let readers_events = root.subscribe(Some(reader.clone()), PositionEncoding::Utf8, CAPACITY);
    let overlay = Scope::Overlay(author.clone());

    smol::block_on(async {
        let ack = root
            .open(&author, LIB, BROKEN.to_owned(), 1, deadline())
            .await
            .unwrap();
        assert_eq!(ack.revision, 1);
        assert_eq!(
            messages(&root, LIB, Some(&author)).await,
            [MISSING_SEMICOLON]
        );
        assert!(messages(&root, LIB, Some(&reader)).await.is_empty());
        assert!(messages(&root, LIB, None).await.is_empty());

        write(dir.path(), "src/fence.rs", BROKEN);
        root.refresh(["src/fence.rs"], deadline()).await.unwrap();
        assert!(root.close(&author, LIB, deadline()).await.unwrap());
    });

    let first = next_until(&authors_events, |event| {
        matches!(event, Event::Diagnostics(_))
    });
    assert_eq!(
        diagnostics_of(&first, &overlay, LIB).unwrap(),
        [MISSING_SEMICOLON]
    );
    next_until(&authors_events, |event| {
        *event
            == Event::Cleared {
                scope: overlay.clone(),
                path: LIB.to_owned(),
            }
    });
    let heard = next_until(&readers_events, |event| {
        matches!(event, Event::Diagnostics(_))
    });
    assert!(diagnostics_of(&heard, &Scope::Disk, "src/fence.rs").is_some());
}

#[test]
fn every_overlay_revision_is_reported_with_the_revision_it_analysed() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    ready(&root);
    let author = owner(OWNER_A);
    let events = root.subscribe(Some(author.clone()), PositionEncoding::Utf8, CAPACITY);
    let still_broken = format!("{BROKEN}\n");

    smol::block_on(async {
        root.open(&author, LIB, BROKEN.to_owned(), 1, deadline())
            .await
            .unwrap();
        root.change(&author, LIB, still_broken, 2, deadline())
            .await
            .unwrap();
    });

    let overlay = Scope::Overlay(author);
    let reports: Vec<(Option<u64>, Vec<String>)> = (0..2)
        .map(|_| {
            let event = next_until(&events, |event| matches!(event, Event::Diagnostics(_)));
            let Event::Diagnostics(scoped) = &event else {
                unreachable!()
            };
            (
                scoped.revision,
                diagnostics_of(&event, &overlay, LIB).unwrap(),
            )
        })
        .collect();
    let missing = vec![MISSING_SEMICOLON.to_owned()];
    assert_eq!(reports, [(Some(1), missing.clone()), (Some(2), missing)]);
}

#[test]
fn a_query_waits_for_changes_unless_it_asks_for_the_latest() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    smol::block_on(async {
        let fresh = root
            .query(symbols("alpha"), Freshness::Wait, deadline())
            .await
            .unwrap();
        assert!(!fresh.stale);
        assert_eq!(names(&fresh.response.unwrap()), ["alpha"]);

        write(dir.path(), "src/beta.rs", "pub fn beta() {}\n");
        root.refresh(["src/beta.rs"], deadline()).await.unwrap();
        let latest = root
            .query(symbols("beta"), Freshness::Latest, deadline())
            .await
            .unwrap();
        assert!(latest.stale);
        assert!(names(&latest.response.unwrap()).is_empty());

        let waited = root
            .query(symbols("beta"), Freshness::Wait, deadline())
            .await
            .unwrap();
        assert!(!waited.stale);
        assert!(waited.generation > latest.generation);
        assert_eq!(names(&waited.response.unwrap()), ["beta"]);
    });
}

#[test]
fn a_slow_subscriber_is_told_to_resync() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let author = owner(OWNER_A);
    let events = root.subscribe(Some(author.clone()), PositionEncoding::Utf8, 1);
    smol::block_on(async {
        root.open(&author, "a.rs", BROKEN.to_owned(), 1, deadline())
            .await
            .unwrap();
        assert!(matches!(
            events.recv_deadline(deadline()).unwrap().event,
            Event::Status(_)
        ));
        root.open(&author, "b.rs", BROKEN.to_owned(), 1, deadline())
            .await
            .unwrap();
        let resync = events.recv_deadline(deadline()).unwrap();
        assert_eq!(resync.event, Event::Resync);

        let state = root
            .diagnostics_state(Some(&author), PositionEncoding::Utf8, deadline())
            .await
            .unwrap();
        assert!(state.seq >= resync.seq);
        let overlaid: Vec<&str> = state
            .reports
            .iter()
            .filter(|scoped| scoped.scope == Scope::Overlay(author.clone()))
            .map(|scoped| scoped.report.path.as_str())
            .collect();
        assert_eq!(overlaid, ["a.rs", "b.rs"]);
    });
}

#[test]
fn max_files_bounds_the_index_and_says_so() {
    let dir = project(&[("a.rs", CLEAN), ("b.rs", CLEAN), ("c.rs", CLEAN)]);
    let root = hub().root(dir.path(), 2).unwrap();
    let status = ready(&root);
    assert_eq!(status.coverage.indexed, 2);
    assert!(!status.complete);
}

fn on_smol(work: Boxed) {
    smol::block_on(work);
}

fn on_tokio(work: Boxed) {
    tokio::runtime::Runtime::new().unwrap().block_on(work);
}

#[test_case(on_smol; "smol")]
#[test_case(on_tokio; "tokio")]
fn every_call_works_from_any_runtime(run: fn(Boxed)) {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let path = dir.path().to_path_buf();
    run(Box::pin(async move {
        let answer = root
            .query(symbols("alpha"), Freshness::Wait, deadline())
            .await
            .unwrap();
        assert_eq!(names(&answer.response.unwrap()), ["alpha"]);
        write(&path, LIB, BROKEN);
        root.refresh([path.join(LIB)], deadline()).await.unwrap();
        assert_eq!(messages(&root, LIB, None).await, [MISSING_SEMICOLON]);
    }));
}

#[test]
fn the_hub_refuses_a_root_past_its_limit_while_all_are_held() {
    let hub = CodeIntelHub::new(1).with_debounce(NEVER);
    let (first, second) = (project(&[]), project(&[]));
    let held = hub.root(first.path(), MAX_FILES).unwrap();
    assert!(hub.root(second.path(), MAX_FILES).is_err());
    drop(held);
    assert!(hub.root(second.path(), MAX_FILES).is_ok());
}

fn definitions(response: &Response) -> Vec<(String, String)> {
    match response {
        Response::Definition(found) => found
            .iter()
            .map(|symbol| (symbol.name.clone(), symbol.path.clone()))
            .collect(),
        other => panic!("not definitions: {other:?}"),
    }
}

#[test]
fn a_draft_is_answered_over_the_disk_snapshot_without_rebuilding_it() {
    let dir = project(&[(LIB, CLEAN), ("src/util.rs", UTIL)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let author = owner(OWNER_A);
    smol::block_on(async {
        root.query(symbols("alpha"), Freshness::Wait, deadline())
            .await
            .unwrap();
        let disk = root.snapshot_if_warm().unwrap();
        root.open(&author, LIB, DRAFT_CALLS.to_owned(), 1, deadline())
            .await
            .unwrap();
        let definition = |character| Request {
            context: QueryContext {
                owner: Some(author.clone()),
                encoding: PositionEncoding::Utf8,
            },
            query: Query::Definition {
                path: LIB.to_owned(),
                position: Position::new(CALL_LINE, character),
            },
        };

        let own = root
            .query(definition(DRAFTED_CALL), Freshness::Wait, deadline())
            .await
            .unwrap();
        assert!(!own.stale);
        assert_eq!(own.revision, Some(1));
        assert_eq!(
            definitions(&own.response.unwrap()),
            [("drafted".to_owned(), LIB.to_owned())]
        );
        let elsewhere = root
            .query(definition(HELPER_CALL), Freshness::Wait, deadline())
            .await
            .unwrap();
        assert_eq!(
            definitions(&elsewhere.response.unwrap()),
            [("helper".to_owned(), "src/util.rs".to_owned())]
        );
        assert!(Arc::ptr_eq(&disk, &root.snapshot_if_warm().unwrap()));
    });
}

#[test]
fn a_forgotten_root_that_is_gone_frees_its_place() {
    let hub = CodeIntelHub::new(1).with_debounce(NEVER);
    let (first, second) = (project(&[]), project(&[]));
    let gone = first.path().to_path_buf();
    drop(hub.root(&gone, MAX_FILES).unwrap());
    first.close().unwrap();
    assert!(hub.forget(&gone));
    assert!(!hub.forget(&gone));
    let held = hub.root(second.path(), MAX_FILES).unwrap();
    assert!(hub.root(&gone, MAX_FILES).is_err());
    drop(held);
}

#[test]
fn a_root_deleted_and_made_again_is_crawled_again() {
    let dir = project(&[(LIB, CLEAN)]);
    let root = hub().root(dir.path(), MAX_FILES).unwrap();
    let events = root.subscribe(None, PositionEncoding::Utf8, CAPACITY);
    status_until(&events, |status| status.state == IndexState::Ready);

    fs::remove_dir_all(dir.path()).unwrap();
    write(dir.path(), "src/new.rs", BROKEN);
    let reported = next_until(&events, |event| {
        diagnostics_of(event, &Scope::Disk, "src/new.rs").is_some()
    });
    assert_eq!(
        diagnostics_of(&reported, &Scope::Disk, "src/new.rs").unwrap(),
        [MISSING_SEMICOLON]
    );
}
