//! A V8 heap snapshot, as `HeapProfiler.takeHeapSnapshot` writes it and Chrome's DevTools opens
//! it, read as it streams from its file: what the heap holds by constructor and which DOM nodes
//! no document holds any more, and for a snapshot small enough to hold whole, what each
//! constructor retains and what retains it. What the page's strings say never leaves it: only
//! class and edge names do, cut before an element's attributes or a description of other nodes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::codrive::clip;

const MIB: u64 = 1024 * 1024;
/// The largest snapshot a summary or a diff reads.
pub(crate) const MAX_READ_BYTES: u64 = 1024 * MIB;
/// The largest snapshot whose graph is held whole, for retained sizes and retainer paths.
pub(crate) const MAX_GRAPH_BYTES: u64 = 200 * MIB;
const TOP: usize = 15;
const DEFAULT_PATHS: usize = 5;
const MAX_PATHS: usize = 20;
/// The most retainers a path names, nearest the node first.
const MAX_PATH_STEPS: usize = 12;
const MAX_NAME_CHARS: usize = 80;
/// What a name is cut to as it is read, before it is cleaned.
const MAX_READ_NAME_CHARS: usize = 256;
const NONE: u32 = u32::MAX;
const ROOT: usize = 0;
const DETACHED: u64 = 2;
const SNAPSHOT: &str = "snapshot";
const NODES: &str = "nodes";
const EDGES: &str = "edges";
const STRINGS: &str = "strings";
const TYPE: &str = "type";
const NAME: &str = "name";
const ID: &str = "id";
const SELF_SIZE: &str = "self_size";
const EDGE_COUNT: &str = "edge_count";
const DETACHEDNESS: &str = "detachedness";
const NAME_OR_INDEX: &str = "name_or_index";
const TO_NODE: &str = "to_node";
const HIDDEN: &str = "hidden";
const OBJECT: &str = "object";
const NATIVE: &str = "native";
const SYNTHETIC: &str = "synthetic";
const CODE: &str = "code";
const CLOSURE: &str = "closure";
const ELEMENT: &str = "element";
const WEAK: &str = "weak";
const SYSTEM_CLASS: &str = "(system)";
const CODE_CLASS: &str = "(compiled code)";
const CLOSURE_CLASS: &str = "(closure)";
const SYSTEM_PREFIX: &str = "system / ";
const SEPARATOR: &str = " / ";
const DESCRIPTION: &str = " (";
const STEP: &str = " → ";
const ELIDED: &str = "…";
const INDEXED_EDGE: &str = "[]";
const PROPERTY: &str = "property";
const SYMBOL_PREFIX: &str = "<symbol ";
const SYMBOL: &str = "<symbol>";
/// The longest property name a retainer path shows; a longer one reads as data the page keyed
/// its objects by.
const MAX_KEY_CHARS: usize = 40;
const NO_META: &str = "its nodes come before its meta";
const NO_NODES: &str = "its edges or strings come before its nodes";
const CUT_SHORT: &str = "a record is cut short";
const EDGES_MISMATCH: &str = "its nodes and edges disagree on how many edges there are";
pub(crate) const RETAINED_OMITTED: &str =
    "retained sizes are left out of snapshots over 200 MiB; Chrome's DevTools computes them";
const NOT_HELD: &str = "inspect reads heap snapshots of at most 200 MiB";
pub const NO_HEAP_QUERY: &str =
    "inspect of a heap snapshot needs `constructor`, `detached: true` or both";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum SnapshotError {
    #[error(
        "the heap snapshot is {} MiB, more than the {} MiB this reads; Chrome's DevTools opens it",
        .bytes / MIB,
        .limit / MIB
    )]
    TooLarge { bytes: u64, limit: u64 },
    #[error("the heap snapshot is not one Chromium writes: {0}")]
    Unreadable(String),
    #[error("{0}")]
    Query(&'static str),
}

/// What `inspect` asks of a heap snapshot: the paths from the GC roots to the nodes of
/// constructor `constructor`, the detached DOM nodes when `detached`, or both, at most `limit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct HeapQuery {
    pub constructor: Option<String>,
    pub detached: Option<bool>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
struct Header {
    meta: Meta,
}

#[derive(Deserialize)]
struct Meta {
    node_fields: Vec<String>,
    node_types: Vec<Value>,
    edge_fields: Vec<String>,
    edge_types: Vec<Value>,
}

/// Where each field of a node and an edge is, and what their types are called.
struct Layout {
    node_fields: usize,
    node_type: usize,
    node_name: usize,
    node_id: usize,
    self_size: usize,
    edge_count: usize,
    detachedness: Option<usize>,
    node_types: Vec<String>,
    /// By node type, whether a node's name tells it apart, as an object's constructor does.
    named: Vec<bool>,
    native: Option<u8>,
    edge_fields: usize,
    edge_type: usize,
    edge_name: usize,
    to_node: usize,
    /// By edge type, whether its `name_or_index` is an index rather than a name.
    indexed: Vec<bool>,
    /// By edge type, whether its name is a property's, which the page's data can choose.
    keyed: Vec<bool>,
    weak: Vec<bool>,
}

impl Layout {
    fn of(meta: Meta) -> Result<Self, String> {
        let field = |fields: &[String], name: &str| {
            fields
                .iter()
                .position(|field| field == name)
                .ok_or_else(|| format!("it has no {name} field"))
        };
        let types = |types: &[Value]| -> Vec<String> {
            types
                .first()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|kind| kind.as_str().unwrap_or_default().to_owned())
                .collect()
        };
        let (node_types, edge_types) = (types(&meta.node_types), types(&meta.edge_types));
        Ok(Self {
            node_fields: meta.node_fields.len(),
            node_type: field(&meta.node_fields, TYPE)?,
            node_name: field(&meta.node_fields, NAME)?,
            node_id: field(&meta.node_fields, ID)?,
            self_size: field(&meta.node_fields, SELF_SIZE)?,
            edge_count: field(&meta.node_fields, EDGE_COUNT)?,
            detachedness: field(&meta.node_fields, DETACHEDNESS).ok(),
            named: node_types
                .iter()
                .map(|kind| [OBJECT, NATIVE, SYNTHETIC].contains(&kind.as_str()))
                .collect(),
            native: node_types
                .iter()
                .position(|kind| kind == NATIVE)
                .and_then(|at| u8::try_from(at).ok()),
            node_types,
            edge_fields: meta.edge_fields.len(),
            edge_type: field(&meta.edge_fields, TYPE)?,
            edge_name: field(&meta.edge_fields, NAME_OR_INDEX)?,
            to_node: field(&meta.edge_fields, TO_NODE)?,
            indexed: edge_types
                .iter()
                .map(|kind| [ELEMENT, HIDDEN].contains(&kind.as_str()))
                .collect(),
            keyed: edge_types.iter().map(|kind| kind == PROPERTY).collect(),
            weak: edge_types.iter().map(|kind| kind == WEAK).collect(),
        })
    }

    /// What tells node type `kind` named `name` apart: its name, when the type has names that
    /// do.
    fn key(&self, kind: u8, name: u32) -> Key {
        match self.named[usize::from(kind)] {
            true => (kind, name),
            false => (kind, NONE),
        }
    }
}

/// A node's type and, for a named type, its name.
type Key = (u8, u32);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Tally {
    count: u64,
    bytes: u64,
}

impl Tally {
    fn add(&mut self, other: &Self) {
        self.count += other.count;
        self.bytes += other.bytes;
    }
}

/// A DOM node no document holds.
struct Detached {
    key: Key,
    id: u64,
    node: usize,
}

/// The nodes and edges as arrays, each node's edges from `first_edge[node]`.
#[derive(Default)]
struct Graph {
    kinds: Vec<u8>,
    names: Vec<u32>,
    sizes: Vec<u64>,
    first_edge: Vec<u32>,
    edge_kinds: Vec<u8>,
    edge_names: Vec<u32>,
    edge_to: Vec<u32>,
}

impl Graph {
    fn len(&self) -> usize {
        self.kinds.len()
    }

    fn edges(&self, node: usize) -> std::ops::Range<usize> {
        self.first_edge[node] as usize..self.first_edge[node + 1] as usize
    }

    fn strong(&self, layout: &Layout, edge: usize) -> bool {
        !layout.weak[usize::from(self.edge_kinds[edge])]
    }

    /// Each node's immediate dominator over the strong edges from the root, by Lengauer and
    /// Tarjan, with the nodes the root reaches in depth-first order, the root first.
    fn dominators(&self, layout: &Layout) -> (Vec<usize>, Vec<u32>) {
        let mut number = vec![NONE; self.len()];
        let (mut order, mut parent) = (vec![ROOT], vec![NONE]);
        number[ROOT] = 0;
        let mut stack = vec![(ROOT, self.edges(ROOT))];
        while let Some((node, edges)) = stack.last_mut() {
            let node = *node;
            let Some(edge) = edges.next() else {
                stack.pop();
                continue;
            };
            let to = self.edge_to[edge] as usize;
            if !self.strong(layout, edge) || number[to] != NONE {
                continue;
            }
            number[to] = order.len() as u32;
            parent.push(number[node]);
            order.push(to);
            stack.push((to, self.edges(to)));
        }
        let count = order.len();
        let mut predecessor_start = vec![0u32; count + 1];
        let strong_edges = |node: usize| {
            self.edges(node)
                .filter(|edge| self.strong(layout, *edge))
                .map(|edge| number[self.edge_to[edge] as usize])
                .filter(|to| *to != NONE)
        };
        for &node in &order {
            for to in strong_edges(node) {
                predecessor_start[to as usize + 1] += 1;
            }
        }
        for at in 0..count {
            predecessor_start[at + 1] += predecessor_start[at];
        }
        let mut filled = predecessor_start.clone();
        let mut predecessors = vec![0u32; predecessor_start[count] as usize];
        for (from, &node) in order.iter().enumerate() {
            for to in strong_edges(node) {
                predecessors[filled[to as usize] as usize] = from as u32;
                filled[to as usize] += 1;
            }
        }
        let mut forest = Forest {
            semi: (0..count as u32).collect(),
            label: (0..count as u32).collect(),
            ancestor: vec![NONE; count],
        };
        let mut idom = vec![0u32; count];
        let (mut bucket, mut next_in_bucket) = (vec![NONE; count], vec![NONE; count]);
        for vertex in (1..count).rev() {
            let range = predecessor_start[vertex] as usize..predecessor_start[vertex + 1] as usize;
            for &from in &predecessors[range] {
                let evaluated = forest.eval(from as usize) as usize;
                if forest.semi[evaluated] < forest.semi[vertex] {
                    forest.semi[vertex] = forest.semi[evaluated];
                }
            }
            let semi = forest.semi[vertex] as usize;
            next_in_bucket[vertex] = bucket[semi];
            bucket[semi] = vertex as u32;
            let tree_parent = parent[vertex];
            forest.ancestor[vertex] = tree_parent;
            let mut waiting = std::mem::replace(&mut bucket[tree_parent as usize], NONE);
            while waiting != NONE {
                let at = waiting as usize;
                let evaluated = forest.eval(at);
                idom[at] = match forest.semi[evaluated as usize] < forest.semi[at] {
                    true => evaluated,
                    false => tree_parent,
                };
                waiting = next_in_bucket[at];
            }
        }
        for vertex in 1..count {
            if idom[vertex] != forest.semi[vertex] {
                idom[vertex] = idom[idom[vertex] as usize];
            }
        }
        let mut dominator = vec![NONE; self.len()];
        for (vertex, &node) in order.iter().enumerate() {
            dominator[node] = order[idom[vertex] as usize] as u32;
        }
        (order, dominator)
    }

    /// Each node the root reaches over strong edges, breadth first, with the edge it was first
    /// reached by: the last step of a shortest path to it.
    fn shortest_paths(&self, layout: &Layout) -> Vec<u32> {
        let mut reached_by = vec![NONE; self.len()];
        let mut queue = VecDeque::from([ROOT]);
        while let Some(node) = queue.pop_front() {
            for edge in self.edges(node) {
                let to = self.edge_to[edge] as usize;
                if to != ROOT && reached_by[to] == NONE && self.strong(layout, edge) {
                    reached_by[to] = edge as u32;
                    queue.push_back(to);
                }
            }
        }
        reached_by
    }

    /// The node edge `edge` leaves.
    fn source(&self, edge: u32) -> usize {
        self.first_edge.partition_point(|first| *first <= edge) - 1
    }
}

/// The forest the Lengauer-Tarjan algorithm links, by depth-first number.
struct Forest {
    semi: Vec<u32>,
    label: Vec<u32>,
    ancestor: Vec<u32>,
}

impl Forest {
    fn eval(&mut self, vertex: usize) -> u32 {
        if self.ancestor[vertex] == NONE {
            return vertex as u32;
        }
        let mut path = Vec::new();
        let mut at = vertex;
        while self.ancestor[self.ancestor[at] as usize] != NONE {
            path.push(at);
            at = self.ancestor[at] as usize;
        }
        for &step in path.iter().rev() {
            let ancestor = self.ancestor[step] as usize;
            if self.semi[self.label[ancestor] as usize] < self.semi[self.label[step] as usize] {
                self.label[step] = self.label[ancestor];
            }
            self.ancestor[step] = self.ancestor[ancestor];
        }
        self.label[vertex]
    }
}

/// What reading a snapshot gathered so far.
#[derive(Default)]
struct Gathered {
    census: HashMap<Key, Tally>,
    nodes: usize,
    self_bytes: u64,
    detached: Vec<Detached>,
    graph: Option<Graph>,
    edges: usize,
    /// By string index, whether a class or edge name needs the string.
    needed: Vec<bool>,
    strings: HashMap<u32, String>,
}

impl Gathered {
    fn need(&mut self, name: u32) {
        let at = name as usize;
        if self.needed.len() <= at {
            self.needed.resize(at + 1, false);
        }
        self.needed[at] = true;
    }

    fn node(&mut self, layout: &Layout, record: &[u64]) -> Result<(), String> {
        let kind = u8::try_from(record[layout.node_type])
            .ok()
            .filter(|kind| usize::from(*kind) < layout.node_types.len())
            .ok_or("a node has a type its meta does not name")?;
        let name = number(record[layout.node_name])?;
        let key = layout.key(kind, name);
        if key.1 != NONE {
            self.need(name);
        }
        let size = record[layout.self_size];
        let tally = self.census.entry(key).or_default();
        tally.count += 1;
        tally.bytes += size;
        self.self_bytes += size;
        if Some(kind) == layout.native
            && layout.detachedness.is_some_and(|at| record[at] == DETACHED)
        {
            self.detached.push(Detached {
                key,
                id: record[layout.node_id],
                node: self.nodes,
            });
        }
        self.nodes += 1;
        if let Some(graph) = &mut self.graph {
            let first = *graph.first_edge.last().unwrap_or(&0);
            let edges = number(record[layout.edge_count])?;
            graph.kinds.push(kind);
            graph.names.push(name);
            graph.sizes.push(size);
            graph
                .first_edge
                .push(first.checked_add(edges).ok_or(EDGES_MISMATCH)?);
        }
        Ok(())
    }

    fn edge(&mut self, layout: &Layout, record: &[u64]) -> Result<(), String> {
        let Some(graph) = &mut self.graph else {
            return Ok(());
        };
        let kind = u8::try_from(record[layout.edge_type])
            .ok()
            .filter(|kind| usize::from(*kind) < layout.indexed.len())
            .ok_or("an edge has a type its meta does not name")?;
        let name = number(record[layout.edge_name])?;
        let to = record[layout.to_node] / layout.node_fields as u64;
        if to >= graph.len() as u64 {
            return Err("an edge leads to no node".to_owned());
        }
        graph.edge_kinds.push(kind);
        graph.edge_names.push(name);
        graph.edge_to.push(to as u32);
        if !layout.indexed[usize::from(kind)] {
            self.need(name);
        }
        Ok(())
    }
}

fn number(value: u64) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("{value} is past what a snapshot counts"))
}

/// The snapshot file's top-level object as it streams.
struct Reading {
    layout: Option<Layout>,
    gathered: Gathered,
}

impl<'de> Visitor<'de> for &mut Reading {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a heap snapshot object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                SNAPSHOT => {
                    let header: Header = map.next_value()?;
                    self.layout = Some(Layout::of(header.meta).map_err(de::Error::custom)?);
                }
                NODES => map.next_value_seed(Records {
                    reading: &mut *self,
                    nodes: true,
                })?,
                EDGES if self.gathered.graph.is_some() => map.next_value_seed(Records {
                    reading: &mut *self,
                    nodes: false,
                })?,
                STRINGS => map.next_value_seed(Strings(&mut self.gathered))?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// The flat array of nodes, or of edges, each record handed over as it is read.
struct Records<'a> {
    reading: &'a mut Reading,
    nodes: bool,
}

impl<'de> DeserializeSeed<'de> for Records<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Records<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an array of numbers")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Reading { layout, gathered } = self.reading;
        let layout = layout.as_ref().ok_or_else(|| de::Error::custom(NO_META))?;
        if !self.nodes && gathered.nodes == 0 {
            return Err(de::Error::custom(NO_NODES));
        }
        let width = match self.nodes {
            true => layout.node_fields,
            false => layout.edge_fields,
        };
        let mut record = vec![0; width];
        let mut at = 0;
        while let Some(value) = seq.next_element::<u64>()? {
            record[at] = value;
            at += 1;
            if at < width {
                continue;
            }
            at = 0;
            match self.nodes {
                true => gathered.node(layout, &record),
                false => gathered.edge(layout, &record),
            }
            .map_err(de::Error::custom)?;
            gathered.edges += usize::from(!self.nodes);
        }
        match at {
            0 => Ok(()),
            _ => Err(de::Error::custom(CUT_SHORT)),
        }
    }
}

/// The strings, of which only those a class or edge name needs are kept.
struct Strings<'a>(&'a mut Gathered);

impl<'de> DeserializeSeed<'de> for Strings<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Strings<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an array of strings")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let gathered = self.0;
        if gathered.nodes == 0 {
            return Err(de::Error::custom(NO_NODES));
        }
        let mut index = 0u32;
        loop {
            let wanted = gathered
                .needed
                .get(index as usize)
                .copied()
                .unwrap_or(false);
            match seq.next_element_seed(Wanted(wanted))? {
                None => return Ok(()),
                Some(Some(name)) => {
                    gathered.strings.insert(index, name);
                }
                Some(None) => {}
            }
            index = index.saturating_add(1);
        }
    }
}

/// One string, kept only when wanted.
struct Wanted(bool);

impl<'de> DeserializeSeed<'de> for Wanted {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        match self.0 {
            true => Ok(Some(clip(
                &String::deserialize(deserializer)?,
                MAX_READ_NAME_CHARS,
            ))),
            false => IgnoredAny::deserialize(deserializer).map(|_| None),
        }
    }
}

/// A heap snapshot as far as it was read: its census by constructor and its detached DOM
/// nodes, and its graph when it was held whole.
pub(crate) struct Snapshot {
    layout: Layout,
    gathered: Gathered,
}

impl Snapshot {
    /// The snapshot at `path`, its graph held whole when `graph`.
    pub(crate) fn read(path: &Path, graph: bool) -> Result<Self, SnapshotError> {
        let limit = match graph {
            true => MAX_GRAPH_BYTES,
            false => MAX_READ_BYTES,
        };
        Self::read_within(path, graph, limit)
    }

    /// The snapshot at `path`, its graph held whole when it is at most [`MAX_GRAPH_BYTES`].
    pub(crate) fn read_for_summary(path: &Path) -> Result<Self, SnapshotError> {
        let bytes = file_size(path)?;
        Self::read(path, bytes <= MAX_GRAPH_BYTES)
    }

    fn read_within(path: &Path, graph: bool, limit: u64) -> Result<Self, SnapshotError> {
        let bytes = file_size(path)?;
        if bytes > limit {
            return Err(SnapshotError::TooLarge { bytes, limit });
        }
        let file = File::open(path).map_err(unreadable)?;
        let mut reading = Reading {
            layout: None,
            gathered: Gathered {
                graph: graph.then(|| Graph {
                    first_edge: vec![0],
                    ..Graph::default()
                }),
                ..Gathered::default()
            },
        };
        let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(file));
        deserializer
            .deserialize_map(&mut reading)
            .and_then(|()| deserializer.end())
            .map_err(unreadable)?;
        let Reading { layout, gathered } = reading;
        let layout = layout.ok_or_else(|| SnapshotError::Unreadable(NO_META.to_owned()))?;
        if let Some(graph) = &gathered.graph
            && (graph.len() == 0 || graph.first_edge[graph.len()] as usize != gathered.edges)
        {
            return Err(SnapshotError::Unreadable(EDGES_MISMATCH.to_owned()));
        }
        Ok(Self { layout, gathered })
    }

    /// What the heap holds: its nodes and their bytes, the constructors with the most nodes
    /// and the most bytes of their own, with what they retain when the graph was held whole,
    /// and the DOM nodes no document holds.
    pub(crate) fn summary(&self) -> Value {
        let classes = self.classes();
        let mut tallies = vec![Tally::default(); classes.names.len()];
        for (key, tally) in &self.gathered.census {
            tallies[classes.of[key]].add(tally);
        }
        let retained = self
            .gathered
            .graph
            .as_ref()
            .map(|graph| self.retained_by_class(graph, &classes));
        let entry = |class: usize| {
            let mut entry = Map::from_iter([
                ("constructor".to_owned(), json!(classes.names[class])),
                ("count".to_owned(), json!(tallies[class].count)),
                ("self_bytes".to_owned(), json!(tallies[class].bytes)),
            ]);
            if let Some(retained) = &retained {
                entry.insert("retained_bytes".to_owned(), json!(retained[class]));
            }
            Value::Object(entry)
        };
        let ranked = |measure: &dyn Fn(usize) -> u64| -> Vec<Value> {
            let mut ranked: Vec<usize> = (0..classes.names.len())
                .filter(|class| !classes.synthetic[*class])
                .collect();
            ranked.sort_by(|a, b| {
                measure(*b)
                    .cmp(&measure(*a))
                    .then_with(|| classes.names[*a].cmp(&classes.names[*b]))
            });
            ranked.into_iter().take(TOP).map(entry).collect()
        };
        let mut summary = json!({
            "nodes": self.gathered.nodes,
            "self_bytes": self.gathered.self_bytes,
            "by_count": ranked(&|class| tallies[class].count),
            "by_self_bytes": ranked(&|class| tallies[class].bytes),
            "detached": self.detached_summary(self.gathered.detached.iter()),
            "untrusted": true,
        });
        match &retained {
            Some(retained) => {
                summary["by_retained_bytes"] = json!(ranked(&|class| retained[class]))
            }
            None => summary["retained_note"] = json!(RETAINED_OMITTED),
        }
        summary
    }

    /// How many of `detached` there are, by constructor, or `null` when the snapshot does not
    /// say which nodes are detached.
    fn detached_summary<'a>(&self, detached: impl Iterator<Item = &'a Detached>) -> Value {
        if self.layout.detachedness.is_none() {
            return Value::Null;
        }
        let mut by_class: HashMap<String, u64> = HashMap::new();
        let mut nodes = 0;
        for node in detached {
            nodes += 1;
            *by_class.entry(self.class_name(node.key)).or_default() += 1;
        }
        let mut top: Vec<(String, u64)> = by_class.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(TOP);
        json!({
            "nodes": nodes,
            "top": top.into_iter().map(|(constructor, count)| json!({ "constructor": constructor, "count": count })).collect::<Vec<_>>(),
        })
    }

    /// The paths from the GC roots to the nodes `query` asks for, as class and edge names,
    /// those that share a path counted together, the most shared first.
    pub(crate) fn retainers(&self, query: &HeapQuery) -> Result<Value, SnapshotError> {
        let detached_only = query.detached.unwrap_or(false);
        if query.constructor.is_none() && !detached_only {
            return Err(SnapshotError::Query(NO_HEAP_QUERY));
        }
        let graph = self
            .gathered
            .graph
            .as_ref()
            .ok_or(SnapshotError::Query(NOT_HELD))?;
        let classes = self.classes();
        let node_class =
            |node: usize| classes.of[&self.layout.key(graph.kinds[node], graph.names[node])];
        let wanted_class = query
            .constructor
            .as_ref()
            .map(|wanted| classes.names.iter().position(|name| name == wanted));
        let detached: HashSet<usize> = self
            .gathered
            .detached
            .iter()
            .map(|node| node.node)
            .collect();
        let reached_by = graph.shortest_paths(&self.layout);
        let mut paths: HashMap<String, u64> = HashMap::new();
        let (mut matched, mut unreachable) = (0u64, 0u64);
        for node in 1..graph.len() {
            let class_matches = wanted_class.is_none_or(|class| class == Some(node_class(node)));
            if !class_matches || (detached_only && !detached.contains(&node)) {
                continue;
            }
            matched += 1;
            if reached_by[node] == NONE {
                unreachable += 1;
                continue;
            }
            let mut steps = vec![classes.names[node_class(node)].clone()];
            let mut at = node;
            loop {
                let edge = reached_by[at];
                let from = graph.source(edge);
                if from == ROOT {
                    break;
                }
                if steps.len() > MAX_PATH_STEPS {
                    steps.push(ELIDED.to_owned());
                    break;
                }
                steps.push(format!(
                    "{}{}",
                    classes.names[node_class(from)],
                    self.edge_name(graph, edge as usize)
                ));
                at = from;
            }
            steps.reverse();
            *paths.entry(steps.join(STEP)).or_default() += 1;
        }
        let limit = query.limit.unwrap_or(DEFAULT_PATHS).min(MAX_PATHS);
        let mut paths: Vec<(String, u64)> = paths.into_iter().collect();
        paths.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let more = paths.len().saturating_sub(limit);
        Ok(json!({
            "constructor": query.constructor,
            "detached": detached_only,
            "matched": matched,
            "unreachable": unreachable,
            "paths": paths.into_iter().take(limit).map(|(path, nodes)| json!({ "path": path, "nodes": nodes })).collect::<Vec<_>>(),
            "more": more,
            "untrusted": true,
        }))
    }

    /// What changed from snapshot `before` to this one: the constructors whose nodes grew or
    /// shrank in count or bytes, and the DOM nodes detached since.
    pub(crate) fn diff(&self, before: &Self) -> Value {
        let tallies = |snapshot: &Self| -> HashMap<String, Tally> {
            let mut tallies: HashMap<String, Tally> = HashMap::new();
            for (key, tally) in &snapshot.gathered.census {
                tallies
                    .entry(snapshot.class_name(*key))
                    .or_default()
                    .add(tally);
            }
            tallies
        };
        let (was, now) = (tallies(before), tallies(self));
        let empty = Tally::default();
        let mut changes: Vec<Change> = was
            .keys()
            .chain(now.keys())
            .collect::<HashSet<_>>()
            .into_iter()
            .map(|name| {
                let (was, now) = (
                    was.get(name).unwrap_or(&empty),
                    now.get(name).unwrap_or(&empty),
                );
                Change {
                    constructor: name.clone(),
                    count: now.count,
                    count_delta: delta(was.count, now.count),
                    self_bytes: now.bytes,
                    self_bytes_delta: delta(was.bytes, now.bytes),
                }
            })
            .collect();
        changes.sort_by(|a, b| a.constructor.cmp(&b.constructor));
        let top = |keep: &dyn Fn(&Change) -> bool, measure: &dyn Fn(&Change) -> i64| {
            let mut kept: Vec<&Change> = changes.iter().filter(|change| keep(change)).collect();
            kept.sort_by_key(|change| std::cmp::Reverse(measure(change).abs()));
            kept.into_iter()
                .take(TOP)
                .map(Change::json)
                .collect::<Vec<_>>()
        };
        let detached_before: HashSet<u64> = before
            .gathered
            .detached
            .iter()
            .map(|node| node.id)
            .collect();
        let new_detached = self
            .gathered
            .detached
            .iter()
            .filter(|node| !detached_before.contains(&node.id));
        json!({
            "nodes": { "count": self.gathered.nodes, "delta": delta(before.gathered.nodes as u64, self.gathered.nodes as u64) },
            "self_bytes": { "bytes": self.gathered.self_bytes, "delta": delta(before.gathered.self_bytes, self.gathered.self_bytes) },
            "grew": top(&|change| change.count_delta > 0, &|change| change.count_delta),
            "grew_bytes": top(&|change| change.self_bytes_delta > 0, &|change| change.self_bytes_delta),
            "shrank": top(&|change| change.count_delta < 0, &|change| change.count_delta),
            "new_detached": self.detached_summary(new_detached),
            "untrusted": true,
        })
    }

    /// Each class name, and the class of each key of the census.
    fn classes(&self) -> Classes {
        let mut classes = Classes::default();
        let mut known: HashMap<String, usize> = HashMap::new();
        for key in self.gathered.census.keys() {
            let name = self.class_name(*key);
            let class = *known.entry(name.clone()).or_insert_with(|| {
                classes.names.push(name);
                classes
                    .synthetic
                    .push(self.layout.node_types[usize::from(key.0)] == SYNTHETIC);
                classes.names.len() - 1
            });
            classes.of.insert(*key, class);
        }
        classes
    }

    /// What each class retains: the retained sizes of its nodes that no node of the same
    /// class dominates, so none counts twice.
    fn retained_by_class(&self, graph: &Graph, classes: &Classes) -> Vec<u64> {
        let (order, dominator) = graph.dominators(&self.layout);
        let mut retained = graph.sizes.clone();
        for &node in order.iter().skip(1).rev() {
            retained[dominator[node] as usize] += retained[node];
        }
        let mut child_start = vec![0usize; graph.len() + 1];
        for &node in order.iter().skip(1) {
            child_start[dominator[node] as usize + 1] += 1;
        }
        for at in 0..graph.len() {
            child_start[at + 1] += child_start[at];
        }
        let mut filled = child_start.clone();
        let mut children = vec![0usize; order.len().saturating_sub(1)];
        for &node in order.iter().skip(1) {
            let parent = dominator[node] as usize;
            children[filled[parent]] = node;
            filled[parent] += 1;
        }
        let class_of =
            |node: usize| classes.of[&self.layout.key(graph.kinds[node], graph.names[node])];
        let mut by_class = vec![0u64; classes.names.len()];
        let mut open = vec![0u32; classes.names.len()];
        let mut stack = vec![(ROOT, false)];
        while let Some((node, leaving)) = stack.pop() {
            let class = class_of(node);
            if leaving {
                open[class] -= 1;
                continue;
            }
            if open[class] == 0 {
                by_class[class] += retained[node];
            }
            open[class] += 1;
            stack.push((node, true));
            stack.extend(
                children[child_start[node]..child_start[node + 1]]
                    .iter()
                    .map(|child| (*child, false)),
            );
        }
        by_class
    }

    /// The class of nodes of `key`, as DevTools names it, its name cut before what the page
    /// wrote into it.
    fn class_name(&self, (kind, name): Key) -> String {
        match self.layout.node_types[usize::from(kind)].as_str() {
            HIDDEN => SYSTEM_CLASS.to_owned(),
            CODE => CODE_CLASS.to_owned(),
            CLOSURE => CLOSURE_CLASS.to_owned(),
            _ if name != NONE => class_name(self.string(name)),
            other => format!("({other})"),
        }
    }

    /// Edge `edge` as a path step names it: `.name`, or `[]` for an index.
    fn edge_name(&self, graph: &Graph, edge: usize) -> String {
        let kind = usize::from(graph.edge_kinds[edge]);
        if self.layout.indexed[kind] {
            return INDEXED_EDGE.to_owned();
        }
        let name = edge_name(self.string(graph.edge_names[edge]));
        match self.layout.keyed[kind] {
            true => format!(".{}", property_name(&name)),
            false => format!(".{name}"),
        }
    }

    fn string(&self, index: u32) -> &str {
        self.gathered.strings.get(&index).map_or("", String::as_str)
    }
}

#[derive(Default)]
struct Classes {
    names: Vec<String>,
    /// By class, whether it names the snapshot's own grouping nodes, such as `(GC roots)`.
    synthetic: Vec<bool>,
    of: HashMap<Key, usize>,
}

struct Change {
    constructor: String,
    count: u64,
    count_delta: i64,
    self_bytes: u64,
    self_bytes_delta: i64,
}

impl Change {
    fn json(&self) -> Value {
        json!({
            "constructor": self.constructor,
            "count": self.count,
            "count_delta": self.count_delta,
            "self_bytes": self.self_bytes,
            "self_bytes_delta": self.self_bytes_delta,
        })
    }
}

fn delta(was: u64, now: u64) -> i64 {
    i64::try_from(now).unwrap_or(i64::MAX) - i64::try_from(was).unwrap_or(i64::MAX)
}

/// A node's name as a class name: an element as its tag alone, such as `<div>`, without its
/// attributes, and a name past its first ` / `, which tells an origin or a scope, cut there.
fn class_name(name: &str) -> String {
    if let Some(at) = name.find('<') {
        let tag: String = name[at + 1..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':'))
            .collect();
        return clip(&format!("{}<{tag}>", &name[..at]), MAX_NAME_CHARS);
    }
    let end = match name.strip_prefix(SYSTEM_PREFIX) {
        Some(rest) => SYSTEM_PREFIX.len() + rest.find(SEPARATOR).unwrap_or(rest.len()),
        None => name.find(SEPARATOR).unwrap_or(name.len()),
    };
    clip(&name[..end], MAX_NAME_CHARS)
}

/// An edge's name cut before any description of the nodes it joins, which names them with
/// their attributes; a symbol's name stays whole.
fn edge_name(name: &str) -> String {
    let name = name.find(DESCRIPTION).map_or(name, |at| &name[..at]);
    let name = match name.find('<') {
        Some(at) if at > 0 => &name[..at],
        _ => name,
    };
    clip(name, MAX_NAME_CHARS)
}

/// Property `name` as a retainer path shows it: a name code would write, such as `items` or
/// `Symbol.iterator`, or else only its length, as a page that keys objects by an address or a
/// token chose it.
fn property_name(name: &str) -> String {
    let (symbol, key) = match name
        .strip_prefix(SYMBOL_PREFIX)
        .and_then(|rest| rest.strip_suffix('>'))
    {
        Some(description) => (true, description),
        None => (false, name),
    };
    let written =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '-') || (symbol && c == '.');
    match (
        key.chars().count() <= MAX_KEY_CHARS && key.chars().all(written),
        symbol,
    ) {
        (true, _) => name.to_owned(),
        (false, true) => SYMBOL.to_owned(),
        (false, false) => format!("<key, {} chars>", key.chars().count()),
    }
}

fn file_size(path: &Path) -> Result<u64, SnapshotError> {
    Ok(fs::metadata(path).map_err(unreadable)?.len())
}

fn unreadable(error: impl fmt::Display) -> SnapshotError {
    SnapshotError::Unreadable(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::NamedTempFile;
    use test_case::test_case;

    use super::*;

    const SECRET: &str = "SECRET-in-the-page";
    const NODE_TYPES: [&str; 10] = [
        HIDDEN, "array", "string", OBJECT, CODE, CLOSURE, "regexp", "number", NATIVE, SYNTHETIC,
    ];
    const EDGE_TYPES: [&str; 7] = [
        "context", ELEMENT, "property", "internal", HIDDEN, "shortcut", WEAK,
    ];
    const NODE_FIELDS: usize = 6;
    const LEAKY: &str = "Leaky";
    const DIV: &str = "<div>";

    /// A snapshot built node by node, written as V8 writes one.
    #[derive(Default)]
    struct Fixture {
        nodes: Vec<[u64; NODE_FIELDS]>,
        edges: Vec<Vec<[u64; 3]>>,
        strings: Vec<String>,
    }

    impl Fixture {
        fn string(&mut self, text: &str) -> u64 {
            match self.strings.iter().position(|known| known == text) {
                Some(at) => at as u64,
                None => {
                    self.strings.push(text.to_owned());
                    self.strings.len() as u64 - 1
                }
            }
        }

        fn node(&mut self, kind: &str, name: &str, size: u64, detached: bool) -> usize {
            let kind = NODE_TYPES.iter().position(|known| *known == kind).unwrap() as u64;
            let name = self.string(name);
            let id = 2 * self.nodes.len() as u64 + 1;
            self.nodes
                .push([kind, name, id, size, 0, if detached { DETACHED } else { 1 }]);
            self.edges.push(Vec::new());
            self.nodes.len() - 1
        }

        fn edge(&mut self, from: usize, kind: &str, name: &str, to: usize) {
            let at = EDGE_TYPES.iter().position(|known| *known == kind).unwrap();
            let name = match [ELEMENT, HIDDEN].contains(&kind) {
                true => name.parse().unwrap(),
                false => self.string(name),
            };
            self.edges[from].push([at as u64, name, (to * NODE_FIELDS) as u64]);
            self.nodes[from][4] += 1;
        }

        /// The root, the GC roots under it, and the window under those.
        fn with_window() -> (Self, usize) {
            let mut fixture = Self::default();
            let root = fixture.node(SYNTHETIC, "", 0, false);
            let roots = fixture.node(SYNTHETIC, "(GC roots)", 0, false);
            let window = fixture.node(OBJECT, "Window / http://a.test", 10, false);
            fixture.edge(root, ELEMENT, "1", roots);
            fixture.edge(roots, ELEMENT, "0", window);
            (fixture, window)
        }

        fn file(&self) -> NamedTempFile {
            let nodes: Vec<u64> = self.nodes.iter().flatten().copied().collect();
            let edges: Vec<u64> = self.edges.iter().flatten().flatten().copied().collect();
            let snapshot = json!({
                "snapshot": {
                    "meta": {
                        "node_fields": [TYPE, NAME, ID, SELF_SIZE, EDGE_COUNT, DETACHEDNESS],
                        "node_types": [NODE_TYPES, "string", "number", "number", "number", "number"],
                        "edge_fields": [TYPE, NAME_OR_INDEX, TO_NODE],
                        "edge_types": [EDGE_TYPES, "string_or_number", "node"],
                    },
                    "node_count": self.nodes.len(),
                    "edge_count": edges.len() / 3,
                },
                "nodes": nodes,
                "edges": edges,
                "trace_function_infos": [],
                "locations": [],
                "strings": self.strings,
            });
            let mut file = NamedTempFile::new().unwrap();
            file.write_all(snapshot.to_string().as_bytes()).unwrap();
            file
        }
    }

    /// The window holds an array of a detached div and a string of the page's, and a leaky
    /// object that holds another; a third leaky object only a weak edge reaches.
    fn leaky() -> Fixture {
        let (mut fixture, window) = Fixture::with_window();
        let array = fixture.node(OBJECT, "Array", 20, false);
        let div = fixture.node(
            NATIVE,
            &format!("<div class=\"{SECRET}\" id=\"x\">"),
            30,
            true,
        );
        let leaky = fixture.node(OBJECT, LEAKY, 40, false);
        let text = fixture.node("string", SECRET, 50, false);
        let weakly_held = fixture.node(OBJECT, LEAKY, 60, false);
        let nested = fixture.node(OBJECT, LEAKY, 70, false);
        fixture.edge(window, "property", "leaked", array);
        fixture.edge(window, "property", "items", leaky);
        fixture.edge(window, WEAK, "cache", weakly_held);
        fixture.edge(array, ELEMENT, "0", div);
        fixture.edge(array, ELEMENT, "1", text);
        fixture.edge(
            array,
            "internal",
            &format!("2 / part of key (<div class=\"{SECRET}\"> @9) -> value pair"),
            text,
        );
        fixture.edge(leaky, "property", "next", nested);
        fixture
    }

    fn read(fixture: &Fixture, graph: bool) -> Snapshot {
        Snapshot::read(fixture.file().path(), graph).unwrap()
    }

    fn entry<'a>(list: &'a Value, constructor: &str) -> &'a Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["constructor"] == constructor)
            .unwrap_or_else(|| panic!("{constructor} in {list:#}"))
    }

    #[test]
    fn a_summary_counts_constructors_and_detached_nodes_and_what_each_retains() {
        let summary = read(&leaky(), true).summary();

        assert_eq!(summary["nodes"], json!(9));
        assert_eq!(summary["self_bytes"], json!(280));
        assert_eq!(
            entry(&summary["by_count"], LEAKY),
            &json!({ "constructor": LEAKY, "count": 3, "self_bytes": 170, "retained_bytes": 110 })
        );
        assert_eq!(summary["by_count"][0]["constructor"], json!(LEAKY));
        assert_eq!(
            summary["by_retained_bytes"][0]["constructor"],
            json!("Window")
        );
        assert_eq!(
            entry(&summary["by_self_bytes"], "Window")["retained_bytes"],
            json!(220)
        );
        assert_eq!(
            entry(&summary["by_self_bytes"], "Array")["retained_bytes"],
            json!(100)
        );
        assert_eq!(
            entry(&summary["by_self_bytes"], DIV)["retained_bytes"],
            json!(30)
        );
        assert_eq!(
            summary["detached"],
            json!({ "nodes": 1, "top": [{ "constructor": DIV, "count": 1 }] })
        );
        assert_eq!(summary["retained_note"], Value::Null);
    }

    #[test]
    fn a_summary_without_the_graph_leaves_retained_sizes_out_and_says_so() {
        let summary = read(&leaky(), false).summary();

        assert_eq!(summary["retained_note"], json!(RETAINED_OMITTED));
        assert_eq!(
            entry(&summary["by_count"], LEAKY).get("retained_bytes"),
            None
        );
        assert_eq!(summary["detached"]["nodes"], json!(1));
    }

    /// `a` and `b` both reach `c`, so only the root dominates it and neither retains it.
    #[test]
    fn a_node_two_retainers_share_is_retained_by_their_dominator() {
        let (mut fixture, window) = Fixture::with_window();
        let (a, b) = (
            fixture.node(OBJECT, "A", 1, false),
            fixture.node(OBJECT, "B", 2, false),
        );
        let shared = fixture.node(OBJECT, "C", 100, false);
        fixture.edge(window, "property", "a", a);
        fixture.edge(window, "property", "b", b);
        fixture.edge(a, "property", "c", shared);
        fixture.edge(b, "property", "c", shared);

        let summary = read(&fixture, true).summary();

        assert_eq!(entry(&summary["by_count"], "A")["retained_bytes"], json!(1));
        assert_eq!(entry(&summary["by_count"], "B")["retained_bytes"], json!(2));
        assert_eq!(
            entry(&summary["by_count"], "Window")["retained_bytes"],
            json!(113)
        );
    }

    #[test_case(HeapQuery { constructor: Some(LEAKY.to_owned()), ..HeapQuery::default() }, json!([
        { "path": "(GC roots)[] → Window.items → Leaky", "nodes": 1 },
        { "path": "(GC roots)[] → Window.items → Leaky.next → Leaky", "nodes": 1 },
    ]), 3, 1 ; "of_a_constructor")]
    #[test_case(HeapQuery { detached: Some(true), ..HeapQuery::default() }, json!([
        { "path": "(GC roots)[] → Window.leaked → Array[] → <div>", "nodes": 1 },
    ]), 1, 0 ; "of_the_detached_nodes")]
    fn retainer_paths_run_from_the_gc_roots_by_class_and_edge_names(
        query: HeapQuery,
        paths: Value,
        matched: u64,
        unreachable: u64,
    ) {
        let inspected = read(&leaky(), true).retainers(&query).unwrap();

        assert_eq!(inspected["paths"], paths);
        assert_eq!(
            (&inspected["matched"], &inspected["unreachable"]),
            (&json!(matched), &json!(unreachable))
        );
    }

    #[test]
    fn retainer_paths_need_a_constructor_or_the_detached_nodes() {
        let read = read(&leaky(), true).retainers(&HeapQuery::default());

        assert_eq!(read.err(), Some(SnapshotError::Query(NO_HEAP_QUERY)));
    }

    #[test]
    fn a_long_path_names_the_retainers_nearest_the_node() {
        let (mut fixture, mut holder) = Fixture::with_window();
        for _ in 0..MAX_PATH_STEPS * 2 {
            let next = fixture.node(OBJECT, "Link", 1, false);
            fixture.edge(holder, "property", "next", next);
            holder = next;
        }
        let query = HeapQuery {
            constructor: Some("Link".to_owned()),
            limit: Some(MAX_PATHS),
            ..HeapQuery::default()
        };

        let inspected = read(&fixture, true).retainers(&query).unwrap();

        let longest = inspected["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path["path"].as_str().unwrap())
            .max_by_key(|path| path.len())
            .unwrap();
        assert!(longest.starts_with(ELIDED), "{longest}");
        assert_eq!(longest.split(STEP).count(), MAX_PATH_STEPS + 2);
    }

    #[test]
    fn a_diff_counts_what_grew_and_the_dom_nodes_detached_since() {
        let before = read(&leaky(), false);
        let mut grown = leaky();
        let window = 2;
        let extra = grown.node(OBJECT, LEAKY, 40, false);
        let div = grown.node(NATIVE, "<div>", 30, true);
        grown.edge(window, "property", "more", extra);
        grown.edge(window, "property", "div", div);

        let diff = read(&grown, false).diff(&before);

        assert_eq!(
            entry(&diff["grew"], LEAKY),
            &json!({ "constructor": LEAKY, "count": 4, "count_delta": 1, "self_bytes": 210, "self_bytes_delta": 40 })
        );
        assert_eq!(
            diff["new_detached"],
            json!({ "nodes": 1, "top": [{ "constructor": DIV, "count": 1 }] })
        );
        assert_eq!(diff["nodes"]["delta"], json!(2));
        assert_eq!(diff["shrank"], json!([]));
    }

    #[test]
    fn nothing_a_heap_summary_diff_or_inspect_answers_quotes_the_pages_strings() {
        let snapshot = read(&leaky(), true);
        let queries = [
            HeapQuery {
                constructor: Some(LEAKY.to_owned()),
                ..HeapQuery::default()
            },
            HeapQuery {
                detached: Some(true),
                ..HeapQuery::default()
            },
            HeapQuery {
                constructor: Some("Array".to_owned()),
                ..HeapQuery::default()
            },
        ];

        let mut answers = vec![
            snapshot.summary(),
            snapshot.diff(&read(&Fixture::with_window().0, false)),
        ];
        answers.extend(
            queries
                .iter()
                .map(|query| snapshot.retainers(query).unwrap()),
        );

        for answer in answers {
            assert!(!answer.to_string().contains(SECRET), "{answer:#}");
        }
    }

    #[test_case("<div class=\"a\" id=\"b\">", "<div>" ; "an_element_without_its_attributes")]
    #[test_case("Detached <my-widget data-x=\"y\">", "Detached <my-widget>" ; "a_detached_custom_element")]
    #[test_case("Window [JSGlobalObject] / http://a.test", "Window [JSGlobalObject]" ; "an_object_without_its_origin")]
    #[test_case("system / Context / scope @457", "system / Context" ; "a_system_object")]
    #[test_case("HTMLDivElement", "HTMLDivElement" ; "a_constructor")]
    fn class_names_leave_out_what_the_page_wrote(name: &str, class: &str) {
        assert_eq!(class_name(name), class);
    }

    #[test_case("3 / part of key (<div class=\"a\"> @1) -> value (x @2) pair in WeakMap (table @3)", "3 / part of key" ; "a_weak_map_entry")]
    #[test_case("<symbol Symbol.iterator>", "<symbol Symbol.iterator>" ; "a_symbol")]
    #[test_case("leaked", "leaked" ; "a_property")]
    fn edge_names_leave_out_the_nodes_they_describe(name: &str, edge: &str) {
        assert_eq!(edge_name(name), edge);
    }

    #[test_case("items", "items" ; "an_identifier")]
    #[test_case("aria-label", "aria-label" ; "a_dashed_name")]
    #[test_case("<symbol Symbol.iterator>", "<symbol Symbol.iterator>" ; "a_well_known_symbol")]
    #[test_case("ada@example.com", "<key, 15 chars>" ; "an_address_as_a_key")]
    #[test_case("<symbol ada@example.com>", "<symbol>" ; "an_address_as_a_symbol")]
    #[test_case("a key with spaces", "<key, 17 chars>" ; "text_as_a_key")]
    fn property_names_hide_keys_the_page_chose(name: &str, shown: &str) {
        assert_eq!(property_name(name), shown);
    }

    #[test]
    fn a_snapshot_past_the_limit_is_refused_unread() {
        let file = leaky().file();
        let bytes = file.as_file().metadata().unwrap().len();

        let read = Snapshot::read_within(file.path(), true, bytes - 1);

        assert_eq!(
            read.err(),
            Some(SnapshotError::TooLarge {
                bytes,
                limit: bytes - 1
            })
        );
    }

    #[test]
    fn a_snapshot_cut_short_is_unreadable() {
        let file = leaky().file();
        let text = fs::read_to_string(file.path()).unwrap();
        fs::write(file.path(), &text[..text.len() / 2]).unwrap();

        let read = Snapshot::read(file.path(), true);

        let error = read.err();
        assert!(
            matches!(error, Some(SnapshotError::Unreadable(_))),
            "{error:?}"
        );
    }
}
