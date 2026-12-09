//! The graph engine as the `caudra` binary runs it: one persistent child per open graph, ended at
//! a request's deadline, reloaded when its file changes, and evicted to make room for another.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(target_os = "linux")]
use caudra_agent::code::graph::engine::LIMITS;
use caudra_agent::code::graph::engine::memory_for;
use caudra_agent::code::graph::protocol::{Answer, Find, Probe, Read, Window};
#[cfg(target_os = "linux")]
use caudra_agent::code::graph::protocol::{Patch, PatchOp, Stats};
use caudra_agent::code::graph::{BUDGET, Graph, GraphError, Graphs, Options, Stop};
#[cfg(target_os = "linux")]
use caudra_agent::engine::MEBIBYTE;
use caudra_agent::engine::session::Launch;
use serde_json::Map;
#[cfg(target_os = "linux")]
use serde_json::json;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const REQUESTS: usize = 100;
const OBJECTS: usize = 1000;
/// Each read's deadline: Grafeo stops a query half a second sooner.
const REQUEST: Duration = Duration::from_secs(2);
/// A deadline a stalled request reaches in a moment.
const SHORT: Duration = Duration::from_millis(300);
const SHORT_SECONDS: u64 = 1;
/// A cartesian product over every object, which never ends within any deadline.
const RUNAWAY: &str = "MATCH (a:Object), (b:Object), (c:Object), (d:Object) RETURN count(*)";
const FIRST_FILE: &str = "first.cgraph";
const SECOND_FILE: &str = "second.cgraph";
/// A real research graph whose schema and sources the measured graphs grow from.
#[cfg(target_os = "linux")]
const SEED: &str = include_str!("../caudra-graph/tests/fixtures/research-eu-ai-act.cgraph");
#[cfg(target_os = "linux")]
const MEASURED_MEGABYTES: [usize; 4] = [1, 5, 10, 20];
#[cfg(target_os = "linux")]
const MEGABYTE: usize = 1_000_000;
#[cfg(target_os = "linux")]
const MEASURED_FILE: &str = "measured.cgraph";
/// How many generated provisions are part of each one, which keeps `part_of` shallow.
#[cfg(target_os = "linux")]
const FANOUT: usize = 8;
#[cfg(target_os = "linux")]
const ROOT: &str = "o_cpt_I";
#[cfg(target_os = "linux")]
const LABEL: &str = "label";
#[cfg(target_os = "linux")]
const PATCHED_LABEL: &str = "CHAPTER I General provisions";
#[cfg(target_os = "linux")]
const WRITER: &str = "import:measure";
#[cfg(target_os = "linux")]
const RECORDED_AT: &str = "2026-12-02T10:24:34.476227Z";
#[cfg(target_os = "linux")]
const PEAK_RESIDENT: &str = "VmHWM:";
#[cfg(target_os = "linux")]
const DATA: &str = "VmData:";
#[cfg(target_os = "linux")]
const PEAK_VIRTUAL: &str = "VmPeak:";
#[cfg(target_os = "linux")]
const VIRTUAL: &str = "VmSize:";

/// A graph of `objects` objects, each linked to the next, its first line naming it `name`.
fn graph_text(name: &str, objects: usize) -> String {
    let mut text = format!("{{\"cgraph\":0,\"id\":\"{name}\"}}\n");
    for index in 0..objects {
        text.push_str(&format!(
            "{{\"kind\":\"object\",\"id\":\"o_{index:04}\",\"label\":\"Object {index}\"}}\n"
        ));
    }
    for index in 1..objects {
        text.push_str(&format!(
            "{{\"kind\":\"link\",\"id\":\"l_{index:04}\",\"from\":\"o_{:04}\",\"to\":\"o_{index:04}\",\"type\":\"lt:local/next\"}}\n",
            index - 1
        ));
    }
    text
}

fn written(directory: &TempDir, name: &str, text: &str) -> PathBuf {
    let path = directory.path().join(name);
    fs::write(&path, text).unwrap();
    path
}

fn registry(budget: u64) -> Arc<Graphs> {
    Graphs::new(Options {
        launch: Launch::Binary(PathBuf::from(BINARY)),
        budget,
        request: REQUEST,
        ..Options::default()
    })
}

fn never() -> Stop {
    Arc::new(|| false)
}

fn open(graphs: &Arc<Graphs>, path: &Path) -> Graph {
    smol::block_on(graphs.open(path)).unwrap()
}

fn read(graph: &Graph, read: Read) -> Result<Answer, GraphError> {
    smol::block_on(graph.read(read, never()))
}

fn probe(graph: &Graph, probe: Probe, time: Duration) -> Result<Answer, GraphError> {
    smol::block_on(graph.probe(probe, time))
}

fn pid(graph: &Graph) -> u32 {
    match probe(graph, Probe::Pid, REQUEST) {
        Ok(Answer::Pid(pid)) => pid,
        answered => panic!("no process ID: {answered:?}"),
    }
}

fn sha256(graph: &Graph) -> String {
    match read(graph, Read::Stats) {
        Ok(Answer::Stats(stats)) => stats.sha256,
        answered => panic!("no stats: {answered:?}"),
    }
}

#[test]
fn many_reads_share_one_loaded_engine() {
    let directory = TempDir::new().unwrap();
    let path = written(&directory, FIRST_FILE, &graph_text(FIRST_FILE, OBJECTS));
    let graphs = registry(BUDGET);
    let graph = open(&graphs, &path);
    let first = pid(&graph);
    for offset in 0..REQUESTS {
        let find = Read::Find(Find {
            window: Window { limit: 1, offset },
            ..Find::default()
        });
        match read(&graph, find) {
            Ok(Answer::Records { page, .. }) => {
                assert_eq!((page.total, page.items.len()), (OBJECTS, 1));
            }
            answered => panic!("no records: {answered:?}"),
        }
    }
    assert_eq!(pid(&graph), first);
}

#[test]
fn a_runaway_query_is_stopped_by_grafeo_and_the_engine_stays() {
    let directory = TempDir::new().unwrap();
    let path = written(&directory, FIRST_FILE, &graph_text(FIRST_FILE, OBJECTS));
    let graphs = registry(BUDGET);
    let graph = open(&graphs, &path);
    let first = pid(&graph);
    let query = Read::Query {
        gql: RUNAWAY.to_owned(),
        params: Map::new(),
    };
    assert!(
        matches!(read(&graph, query), Err(GraphError::QueryTimeout(_))),
        "the query was not stopped by its own timeout"
    );
    assert_eq!(pid(&graph), first);
}

#[test]
fn a_query_past_its_deadline_ends_the_engine_and_the_next_read_loads_afresh() {
    let directory = TempDir::new().unwrap();
    let path = written(&directory, FIRST_FILE, &graph_text(FIRST_FILE, OBJECTS));
    let graphs = registry(BUDGET);
    let graph = open(&graphs, &path);
    let first = pid(&graph);
    assert_eq!(
        probe(&graph, Probe::Unbounded(RUNAWAY.to_owned()), SHORT),
        Err(GraphError::TimeLimit(SHORT_SECONDS))
    );
    assert!(!graphs.is_loaded(&path));
    assert_ne!(pid(&graph), first);
    assert_eq!(sha256(&graph), graph.sha256());
}

#[test]
fn a_file_changed_on_disk_loads_in_a_new_engine() {
    let directory = TempDir::new().unwrap();
    let path = written(&directory, FIRST_FILE, &graph_text(FIRST_FILE, OBJECTS));
    let graphs = registry(BUDGET);
    let graph = open(&graphs, &path);
    let first = pid(&graph);
    let changed = graph_text(SECOND_FILE, OBJECTS);
    fs::write(&path, &changed).unwrap();
    let reopened = open(&graphs, &path);
    assert_eq!(read(&graph, Read::Stats), Err(GraphError::Changed));
    assert_ne!(pid(&reopened), first);
    assert_eq!(sha256(&reopened), reopened.sha256());
    assert_ne!(reopened.sha256(), graph.sha256());
}

#[test]
fn a_small_budget_evicts_the_least_recently_used_engine() {
    let directory = TempDir::new().unwrap();
    let text = graph_text(FIRST_FILE, OBJECTS);
    let first_path = written(&directory, FIRST_FILE, &text);
    let second_path = written(&directory, SECOND_FILE, &text);
    let graphs = registry(memory_for(text.len() as u64));
    let first = open(&graphs, &first_path);
    let second = open(&graphs, &second_path);
    let first_pid = pid(&first);
    let second_pid = pid(&second);
    assert!(!graphs.is_loaded(&first_path));
    assert!(graphs.is_loaded(&second_path));
    assert_ne!(pid(&first), first_pid);
    assert!(!graphs.is_loaded(&second_path));
    assert_ne!(pid(&second), second_pid);
}

/// One generated provision as an object, its `part_of` link with evidence, and a dated claim.
#[cfg(target_os = "linux")]
fn provision(index: usize) -> String {
    let id = format!("o_g{index}");
    let parent = match index {
        0 => ROOT.to_owned(),
        _ => format!("o_g{}", (index - 1) / FANOUT),
    };
    let exact =
        format!("Article {index} Obligations of providers and deployers of high-risk AI systems");
    [
        json!({"kind": "object", "id": id, "label": exact, "recorded_at": RECORDED_AT, "recorded_by": WRITER, "types": ["t:local/Provision"]}),
        json!({"kind": "link", "id": format!("l_g{index}"), "evidence": [{"selector": {"anchor": id, "exact": exact}, "source": "s_oj"}], "from": id, "recorded_at": RECORDED_AT, "recorded_by": WRITER, "status": "accepted", "to": parent, "type": "lt:research/part_of"}),
        json!({"kind": "claim", "id": format!("c_g{index}"), "confidence": {"assessor": WRITER, "basis": "source", "level": "supported"}, "predicate": "p:local/date", "recorded_at": RECORDED_AT, "recorded_by": WRITER, "selector": {"anchor": id, "exact": "It shall apply from 2 August 2026."}, "source": "s_oj", "subject": id, "valid_from": "2024-08-01", "value": {"@type": "date", "@value": "2026-08-02"}}),
    ]
    .iter()
    .map(|record| format!("{record}\n"))
    .collect()
}

/// The seed graph grown with generated provisions to at most `bytes` bytes.
#[cfg(target_os = "linux")]
fn graph_of_size(bytes: usize) -> String {
    let mut text = SEED.to_owned();
    for index in 0.. {
        let next = provision(index);
        if text.len() + next.len() > bytes {
            break;
        }
        text.push_str(&next);
    }
    text
}

/// A field of `/proc/<pid>/status`, in MiB.
#[cfg(target_os = "linux")]
fn status_mebibytes(status: &str, field: &str) -> u64 {
    let kibibytes = status
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .and_then(|value| {
            value
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok()
        })
        .unwrap();
    kibibytes * 1024 / MEBIBYTE
}

/// The engine's peak resident memory and peak data segment so far, in MiB. Linux keeps no peak of
/// the data segment, which `RLIMIT_DATA` caps, so it is the peak address space less what is not
/// data now.
#[cfg(target_os = "linux")]
fn peaks(pid: u32) -> (u64, u64) {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let field = |name| status_mebibytes(&status, name);
    (
        field(PEAK_RESIDENT),
        field(PEAK_VIRTUAL) - field(VIRTUAL) + field(DATA),
    )
}

#[cfg(target_os = "linux")]
fn stats(graph: &Graph) -> Stats {
    match read(graph, Read::Stats) {
        Ok(Answer::Stats(stats)) => stats,
        answered => panic!("no stats: {answered:?}"),
    }
}

/// Loads and patches graphs of each measured size in the real engine and prints its peak resident
/// memory, data segment and times, the numbers behind `MEMORY_FLOOR`, `MEMORY_PER_BYTE` and
/// `BUDGET` (`adr/graph-documents.md` §10). Run it with
/// `cargo nextest run -p caudra --test graph_engine --run-ignored only --no-capture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "a measurement, not a check"]
fn measure_the_engine_on_large_graphs() {
    println!(
        "| MB | objects | links | claims | cap MiB | load ms | peak RSS MiB | peak data MiB | patch ms | peak RSS with patch MiB | peak data with patch MiB |"
    );
    for megabytes in MEASURED_MEGABYTES {
        let directory = TempDir::new().unwrap();
        let text = graph_of_size(megabytes * MEGABYTE);
        let path = written(&directory, MEASURED_FILE, &text);
        let graphs = Graphs::new(Options {
            launch: Launch::Binary(PathBuf::from(BINARY)),
            request: LIMITS.time,
            ..Options::default()
        });
        let started = Instant::now();
        let graph = open(&graphs, &path);
        let engine = pid(&graph);
        let loaded = started.elapsed();
        let (loaded_resident, loaded_data) = peaks(engine);
        let counts = stats(&graph);
        let patch = Patch {
            base: graph.sha256().to_owned(),
            ops: vec![PatchOp::Upsert {
                kind: None,
                id: Some(ROOT.to_owned()),
                fields: Map::from_iter([(LABEL.to_owned(), json!(PATCHED_LABEL))]),
            }],
            writer: WRITER.to_owned(),
        };
        let started = Instant::now();
        smol::block_on(graph.patch(patch, never())).unwrap();
        let patched = started.elapsed();
        assert_eq!(pid(&graph), engine);
        let (patched_resident, patched_data) = peaks(engine);
        println!(
            "| {:.1} | {} | {} | {} | {} | {} | {loaded_resident} | {loaded_data} | {} | {patched_resident} | {patched_data} |",
            text.len() as f64 / MEGABYTE as f64,
            counts.objects,
            counts.links,
            counts.claims,
            memory_for(text.len() as u64) / MEBIBYTE,
            loaded.as_millis(),
            patched.as_millis(),
        );
    }
}
