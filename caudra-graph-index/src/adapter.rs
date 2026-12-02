//! [`GraphIndex`] on Grafeo, in memory and never on disk.
//!
//! Two databases: `graph` holds the projection GQL reads, and `text` holds one document per object
//! for BM25, so search text never shows up as a property in a query. Both stay private, so
//! nothing but [`GraphIndex::apply`] writes them. Queries run in a fresh read-only session each,
//! with Grafeo's cooperative timeout and the statement memory cap.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use caudra_graph::{Document, Kind, Record};
use grafeo::auth::Role;
use grafeo::database::BatchEdge;
use grafeo::store::{Edge, PropertyKey};
use grafeo::{Config, EdgeId, GrafeoDB, NodeId, Value as Cell};

use crate::encode::Rows;
use crate::error::IndexError;
use crate::naming::{Naming, Properties, cell, search_text};
use crate::{
    Applied, Change, GraphIndex, Hit, Hop, Neighbors, Page, Paths, Query, QueryOutput, Routes, Step,
};

const GQL: &str = "gql";
const DOC_LABEL: &str = "Doc";
const TEXT_PROPERTY: &str = "text";
const FROM: &str = "from";
const TO: &str = "to";
const TYPE: &str = "type";
/// What one statement's sorts, joins and aggregates may hold at once.
const STATEMENT_MEMORY_BYTES: usize = 64 * 1024 * 1024;

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<GrafeoIndex>();
};

pub struct GrafeoIndex {
    pub(crate) graph: GrafeoDB,
    text: GrafeoDB,
    naming: Naming,
    objects: HashMap<String, ObjectNodes>,
    pub(crate) nodes: HashMap<NodeId, String>,
    documents: HashMap<NodeId, String>,
    links: HashMap<String, EdgeId>,
    pub(crate) edges: HashMap<EdgeId, LinkEdge>,
}

#[derive(Clone, Copy)]
struct ObjectNodes {
    node: NodeId,
    document: NodeId,
}

pub(crate) struct LinkEdge {
    pub(crate) id: String,
    pub(crate) link_type: String,
}

impl GrafeoIndex {
    pub(crate) fn node(&self, id: &str) -> Result<NodeId, IndexError> {
        self.objects
            .get(id)
            .map(|nodes| nodes.node)
            .ok_or_else(|| IndexError::UnknownObject(id.to_owned()))
    }

    pub(crate) fn link_type_name<'a>(&'a self, id: &'a str) -> &'a str {
        self.naming.link_type(id)
    }

    /// The name a GQL query reads the type, link type or prop `id` by, quoted in backticks
    /// when it is a full id.
    pub fn gql_name(&self, kind: &Kind, id: &str) -> Option<&str> {
        self.naming.name(kind, id)
    }

    fn empty(naming: Naming) -> Result<Self, IndexError> {
        Ok(Self {
            graph: database()?,
            text: database()?,
            naming,
            objects: HashMap::new(),
            nodes: HashMap::new(),
            documents: HashMap::new(),
            links: HashMap::new(),
            edges: HashMap::new(),
        })
    }

    fn endpoints(&self, link: &Record) -> Result<(NodeId, NodeId), IndexError> {
        let endpoint = |field: &'static str| {
            let target = link
                .str_field(field)
                .ok_or_else(|| IndexError::MissingField {
                    link: link.id().to_owned(),
                    field,
                })?;
            self.objects
                .get(target)
                .map(|nodes| nodes.node)
                .ok_or_else(|| IndexError::Dangling {
                    link: link.id().to_owned(),
                    field,
                    target: target.to_owned(),
                })
        };
        Ok((endpoint(FROM)?, endpoint(TO)?))
    }

    fn link_type(link: &Record) -> Result<&str, IndexError> {
        link.str_field(TYPE)
            .ok_or_else(|| IndexError::MissingField {
                link: link.id().to_owned(),
                field: TYPE,
            })
    }

    fn add_object(&mut self, object: &Record, node: NodeId, document: NodeId) {
        self.objects
            .insert(object.id().to_owned(), ObjectNodes { node, document });
        self.nodes.insert(node, object.id().to_owned());
        self.documents.insert(document, object.id().to_owned());
    }

    fn add_link(&mut self, link: &Record, link_type: &str, edge: EdgeId) {
        self.links.insert(link.id().to_owned(), edge);
        self.edges.insert(
            edge,
            LinkEdge {
                id: link.id().to_owned(),
                link_type: link_type.to_owned(),
            },
        );
    }

    fn load(&mut self, document: &Document) -> Result<(), IndexError> {
        let objects = document.records_of(&Kind::Object);
        let mut groups: BTreeMap<Vec<String>, Vec<&Record>> = BTreeMap::new();
        for object in objects {
            groups
                .entry(self.naming.labels(object))
                .or_default()
                .push(object);
        }
        let texts = objects.iter().map(text_properties).collect();
        let created = self
            .text
            .batch_create_nodes_with_props(DOC_LABEL, texts)
            .map_err(IndexError::engine)?;
        let documents: HashMap<&str, NodeId> =
            objects.iter().map(Record::id).zip(created).collect();
        for (labels, members) in groups {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let rows = members
                .iter()
                .map(|object| self.naming.properties(object))
                .collect();
            let created = self
                .graph
                .batch_create_nodes_with_labels(&labels, rows)
                .map_err(IndexError::engine)?;
            for (object, node) in members.into_iter().zip(created) {
                self.add_object(object, node, documents[object.id()]);
            }
        }
        self.text
            .create_text_index(DOC_LABEL, TEXT_PROPERTY)
            .map_err(IndexError::engine)?;
        let links = document.records_of(&Kind::Link);
        let mut batch = Vec::with_capacity(links.len());
        for link in links {
            let (from, to) = self.endpoints(link)?;
            let name = self.naming.link_type(Self::link_type(link)?);
            batch
                .push(BatchEdge::new(from, to, name).with_properties(self.naming.properties(link)));
        }
        let created = self
            .graph
            .batch_create_edges(batch)
            .map_err(IndexError::engine)?;
        for (link, edge) in links.iter().zip(created) {
            self.add_link(link, Self::link_type(link)?, edge);
        }
        Ok(())
    }

    fn remove_link(&mut self, id: &str) -> Result<(), IndexError> {
        if let Some(edge) = self.links.remove(id) {
            self.edges.remove(&edge);
            self.graph.delete_edge(edge).map_err(IndexError::engine)?;
        }
        Ok(())
    }

    fn remove_object(&mut self, id: &str) -> Result<(), IndexError> {
        let Some(nodes) = self.objects.get(id).copied() else {
            return Ok(());
        };
        let attached = self
            .graph
            .get_node_edges(nodes.node, grafeo::Direction::Both, &[])
            .map_err(IndexError::engine)?;
        if let Some((_, edge)) = attached.first() {
            return Err(IndexError::Attached {
                object: id.to_owned(),
                link: self
                    .edges
                    .get(edge)
                    .map(|link| link.id.clone())
                    .unwrap_or_default(),
            });
        }
        self.objects.remove(id);
        self.nodes.remove(&nodes.node);
        self.documents.remove(&nodes.document);
        self.graph
            .delete_node(nodes.node)
            .map_err(IndexError::engine)?;
        // Grafeo 0.6.3 keeps a deleted node's text in the BM25 statistics; emptying it first
        // takes the document out.
        self.text
            .set_node_property(nodes.document, TEXT_PROPERTY, Cell::String("".into()))
            .map_err(IndexError::engine)?;
        self.text
            .delete_node(nodes.document)
            .map_err(IndexError::engine)?;
        Ok(())
    }

    fn upsert_object(&mut self, object: &Record) -> Result<(), IndexError> {
        let labels = self.naming.labels(object);
        let properties = self.naming.properties(object);
        let text = Cell::String(search_text(object).into());
        let Some(nodes) = self.objects.get(object.id()).copied() else {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let node = self
                .graph
                .create_node_with_props(&labels, properties)
                .map_err(IndexError::engine)?;
            let document = self
                .text
                .create_node_with_props(&[DOC_LABEL], [(TEXT_PROPERTY, text)])
                .map_err(IndexError::engine)?;
            self.add_object(object, node, document);
            return Ok(());
        };
        let current = self
            .graph
            .get_node(nodes.node)
            .map_err(IndexError::engine)?
            .ok_or_else(|| IndexError::UnknownObject(object.id().to_owned()))?;
        let stale = current.labels.iter().map(|label| label.as_str());
        for label in stale.filter(|label| !labels.iter().any(|kept| kept == label)) {
            self.graph
                .remove_node_label(nodes.node, label)
                .map_err(IndexError::engine)?;
        }
        for label in labels.iter().filter(|label| !current.has_label(label)) {
            self.graph
                .add_node_label(nodes.node, label)
                .map_err(IndexError::engine)?;
        }
        let stale = current.properties.iter().map(|(key, _)| key);
        for key in stale.filter(|key| !properties.contains_key(*key)) {
            self.graph
                .remove_node_property(nodes.node, key.as_str())
                .map_err(IndexError::engine)?;
        }
        for (key, value) in properties {
            if current.properties.get(&key) != Some(&value) {
                self.graph
                    .set_node_property(nodes.node, key.as_str(), value)
                    .map_err(IndexError::engine)?;
            }
        }
        self.text
            .set_node_property(nodes.document, TEXT_PROPERTY, text)
            .map_err(IndexError::engine)
    }

    fn upsert_link(&mut self, link: &Record) -> Result<(), IndexError> {
        let (from, to) = self.endpoints(link)?;
        let link_type = Self::link_type(link)?;
        let name = self.naming.link_type(link_type).to_owned();
        let properties = self.naming.properties(link);
        if let Some(&edge) = self.links.get(link.id()) {
            let current = self
                .graph
                .get_edge(edge)
                .map_err(IndexError::engine)?
                .ok_or_else(|| IndexError::Engine(format!("link {} lost its edge", link.id())))?;
            if current.src == from && current.dst == to && current.edge_type.as_str() == name {
                return self.sync_edge(&current, properties);
            }
            self.remove_link(link.id())?;
        }
        let edge = self
            .graph
            .create_edge_with_props(from, to, &name, properties)
            .map_err(IndexError::engine)?;
        self.add_link(link, link_type, edge);
        Ok(())
    }

    fn sync_edge(&self, current: &Edge, properties: Properties) -> Result<(), IndexError> {
        let edge = current.id;
        let stale = current.properties.iter().map(|(key, _)| key);
        for key in stale.filter(|key| !properties.contains_key(*key)) {
            self.graph
                .remove_edge_property(edge, key.as_str())
                .map_err(IndexError::engine)?;
        }
        for (key, value) in properties {
            if current.properties.get(&key) != Some(&value) {
                self.graph
                    .set_edge_property(edge, key.as_str(), value)
                    .map_err(IndexError::engine)?;
            }
        }
        Ok(())
    }
}

impl GraphIndex for GrafeoIndex {
    fn build(document: &Document) -> Result<Self, IndexError> {
        refuse_conflicts(document)?;
        let mut index = Self::empty(Naming::new(document))?;
        index.load(document)?;
        Ok(index)
    }

    fn apply(&mut self, next: &Document, changes: &[Change<'_>]) -> Result<Applied, IndexError> {
        refuse_conflicts(next)?;
        let naming = Naming::new(next);
        if naming != self.naming {
            *self = Self::build(next)?;
            return Ok(Applied::Rebuilt);
        }
        let mut gone_links = HashSet::new();
        let mut gone_objects = HashSet::new();
        for change in changes {
            let (id, kind) = match change {
                Change::Upsert(record) => (record.id(), Some(record.kind())),
                Change::Remove(id) => (*id, None),
            };
            if kind != Some(&Kind::Link) && self.links.contains_key(id) {
                gone_links.insert(id);
            }
            if kind != Some(&Kind::Object) && self.objects.contains_key(id) {
                gone_objects.insert(id);
            }
        }
        for id in gone_links {
            self.remove_link(id)?;
        }
        let upserts = changes.iter().filter_map(|change| match change {
            Change::Upsert(record) => Some(*record),
            Change::Remove(_) => None,
        });
        let (links, objects): (Vec<&Record>, Vec<&Record>) = upserts
            .filter(|record| matches!(record.kind(), Kind::Object | Kind::Link))
            .partition(|record| record.kind() == &Kind::Link);
        for object in objects {
            self.upsert_object(object)?;
        }
        for link in links {
            self.upsert_link(link)?;
        }
        for id in gone_objects {
            self.remove_object(id)?;
        }
        Ok(Applied::Incremental)
    }

    fn query(&self, query: &Query) -> Result<QueryOutput, IndexError> {
        let started = Instant::now();
        let timeout_ms = query.timeout.as_millis();
        let mut session = self.graph.session_with_role(Role::ReadOnly);
        session.refuse_transaction_statements();
        if session
            .statement_writes(query.gql, GQL)
            .map_err(|error| IndexError::query(error, timeout_ms))?
        {
            return Err(IndexError::Write);
        }
        session.set_query_timeout(Some(query.timeout));
        let params = query
            .params
            .iter()
            .map(|(name, value)| (name.clone(), cell(value)))
            .collect();
        let result = session
            .execute_with_params(query.gql, params)
            .map_err(|error| IndexError::query(error, timeout_ms))?;
        let mut rows = Rows::new(query.max_bytes);
        for row in result.rows().iter().take(query.max_rows) {
            if rows.push(row).is_err() {
                break;
            }
        }
        let returned = rows.count();
        let row_count = result.row_count();
        Ok(QueryOutput {
            columns: result.columns.clone(),
            rows: rows.finish(),
            returned,
            row_count,
            truncated: returned < row_count,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    fn neighbors(&self, request: &Neighbors<'_>) -> Result<Page<Hop>, IndexError> {
        self.traverse_neighbors(request)
    }

    fn paths(&self, request: &Paths<'_>) -> Result<Page<Vec<Step>>, IndexError> {
        self.shortest_paths(request)
    }

    fn routes(&self, request: &Paths<'_>) -> Result<Routes, IndexError> {
        self.simple_paths(request)
    }

    fn search(&self, text: &str, limit: usize) -> Result<Page<Hit>, IndexError> {
        let hits = self
            .text
            .text_search(
                DOC_LABEL,
                TEXT_PROPERTY,
                text,
                self.documents.len().max(1),
                None,
            )
            .map_err(IndexError::engine)?;
        let mut hits: Vec<Hit> = hits
            .into_iter()
            .filter_map(|(document, score)| {
                let id = self.documents.get(&document)?.clone();
                Some(Hit { id, score })
            })
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(Page::of(hits, limit))
    }
}

fn database() -> Result<GrafeoDB, IndexError> {
    GrafeoDB::with_config(Config::in_memory().with_query_memory_limit(STATEMENT_MEMORY_BYTES))
        .map_err(IndexError::engine)
}

fn refuse_conflicts(document: &Document) -> Result<(), IndexError> {
    match document.records_of(&Kind::Conflict).first() {
        Some(conflict) => Err(IndexError::Conflict(conflict.id().to_owned())),
        None => Ok(()),
    }
}

fn text_properties(object: &Record) -> Properties {
    Properties::from([(
        PropertyKey::from(TEXT_PROPERTY),
        Cell::String(search_text(object).into()),
    )])
}
