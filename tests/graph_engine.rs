//! The graph engine as the `caudra` binary runs it: one persistent child per open graph, ended at
//! a request's deadline, reloaded when its file changes, and evicted to make room for another.
#![cfg(debug_assertions)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::code::graph::engine::memory_for;
use caudra_agent::code::graph::protocol::{Answer, Find, Probe, Read, Window};
use caudra_agent::code::graph::{BUDGET, Graph, GraphError, Graphs, Options, Stop};
use caudra_agent::engine::session::Launch;
use serde_json::Map;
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
    Arc::new(Graphs::new(Options {
        launch: Launch::Binary(PathBuf::from(BINARY)),
        budget,
        request: REQUEST,
        ..Options::default()
    }))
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
