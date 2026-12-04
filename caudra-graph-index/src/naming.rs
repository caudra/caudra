//! How objects and links look in the index.
//!
//! An object is a node labelled [`OBJECT_LABEL`] and by every type it has, its ancestors included.
//! A link is an edge typed by its link type. Both carry their id and every field, with each entry
//! of `props` flattened to a property of its own. GQL reads bare names best, so a type, link type
//! or prop is named by the last segment of its id (`t:research/Person` is `Person`) when that is a
//! plain identifier no other id of its family shares and no field or reserved label already
//! takes. Otherwise it keeps its full id, which a query quotes in backticks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use caudra_graph::{Document, Kind, Record, Value};
use grafeo::Value as Cell;
use grafeo::store::PropertyKey;

pub const OBJECT_LABEL: &str = "Object";
pub(crate) const ID_PROPERTY: &str = "id";
const PROPS: &str = "props";
const TYPES: &str = "types";
const TYPE: &str = "type";
const EXTENDS: &str = "extends";
const FROM: &str = "from";
const TO: &str = "to";
const LABEL: &str = "label";
const ALIASES: &str = "aliases";
const IDENTIFIERS: &str = "identifiers";
const LINK_ENDPOINT_FIELDS: [&str; 3] = [FROM, TO, TYPE];

pub(crate) type Properties = HashMap<PropertyKey, Cell>;

/// The names a document's schema takes in the index. Two documents with equal namings project
/// every unchanged record the same way.
#[derive(Debug, PartialEq)]
pub(crate) struct Naming {
    types: HashMap<String, String>,
    labels: HashMap<String, Vec<String>>,
    link_types: HashMap<String, String>,
    props: HashMap<String, String>,
}

impl Naming {
    pub(crate) fn new(document: &Document) -> Self {
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut types = BTreeSet::new();
        for record in document.records_of(&Kind::Type) {
            types.insert(record.id());
            parents.insert(record.id(), record.strings(EXTENDS).collect());
        }
        let mut link_types: BTreeSet<&str> = document
            .records_of(&Kind::LinkType)
            .iter()
            .map(Record::id)
            .collect();
        let mut props: BTreeSet<&str> = document
            .records_of(&Kind::Prop)
            .iter()
            .map(Record::id)
            .collect();
        let mut fields = HashSet::from([ID_PROPERTY]);
        for record in projected(document) {
            fields.extend(record.fields().keys().map(String::as_str));
            if let Some(Value::Object(entries)) = record.field(PROPS) {
                props.extend(entries.keys().map(String::as_str));
            }
            match record.kind() {
                Kind::Object => types.extend(record.strings(TYPES)),
                _ => link_types.extend(record.str_field(TYPE)),
            }
        }
        for parent in parents.values().flatten() {
            types.insert(parent);
        }
        let type_names = assign(&types, &HashSet::from([OBJECT_LABEL]));
        let labels = types
            .iter()
            .map(|id| {
                let closure = ancestors(id, &parents);
                let names = closure.iter().map(|ancestor| type_names[*ancestor].clone());
                (
                    (*id).to_owned(),
                    names.collect::<BTreeSet<_>>().into_iter().collect(),
                )
            })
            .collect();
        Self {
            types: type_names,
            labels,
            link_types: assign(&link_types, &HashSet::new()),
            props: assign(&props, &fields),
        }
    }

    /// `Object` and the names of the object's types and their ancestors, in one order.
    pub(crate) fn labels(&self, object: &Record) -> Vec<String> {
        let names: BTreeSet<&str> = object
            .strings(TYPES)
            .flat_map(|id| self.labels.get(id).into_iter().flatten())
            .map(String::as_str)
            .collect();
        std::iter::once(OBJECT_LABEL)
            .chain(names)
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn link_type<'a>(&'a self, id: &'a str) -> &'a str {
        self.link_types.get(id).map_or(id, String::as_str)
    }

    /// The name GQL reads a type, link type or prop by, when the document has one of that id.
    pub(crate) fn name(&self, kind: &Kind, id: &str) -> Option<&str> {
        let names = match kind {
            Kind::Type => &self.types,
            Kind::LinkType => &self.link_types,
            Kind::Prop => &self.props,
            _ => return None,
        };
        names.get(id).map(String::as_str)
    }

    pub(crate) fn properties(&self, record: &Record) -> Properties {
        let skip: &[&str] = match record.kind() {
            Kind::Link => &LINK_ENDPOINT_FIELDS,
            _ => &[],
        };
        let mut properties = Properties::with_capacity(record.fields().len() + 1);
        properties.insert(ID_PROPERTY.into(), Cell::String(record.id().into()));
        for (name, value) in record.fields() {
            match (name.as_str(), value) {
                (name, _) if skip.contains(&name) => {}
                (PROPS, Value::Object(entries)) => {
                    properties.extend(entries.iter().map(|(prop, value)| {
                        let name = self.props.get(prop).map_or(prop.as_str(), String::as_str);
                        (name.into(), cell(value))
                    }));
                }
                (name, value) => {
                    properties.insert(name.into(), cell(value));
                }
            }
        }
        properties
    }
}

/// The objects and links of a document, the records the index holds.
pub(crate) fn projected(document: &Document) -> impl Iterator<Item = &Record> {
    let objects = document.records_of(&Kind::Object);
    objects.iter().chain(document.records_of(&Kind::Link))
}

/// What BM25 searches for an object: its label, aliases and identifiers, one per line.
pub(crate) fn search_text(object: &Record) -> String {
    let label = object.field(LABEL).and_then(text);
    let lists = [ALIASES, IDENTIFIERS]
        .into_iter()
        .flat_map(|field| match object.field(field) {
            Some(Value::Array(items)) => items.as_slice(),
            _ => &[],
        });
    let words: Vec<&str> = label.into_iter().chain(lists.filter_map(text)).collect();
    words.join("\n")
}

fn text(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(text),
        Value::Literal(literal) => Some(literal.value()),
        _ => None,
    }
}

/// A field value as a Grafeo value. A typed or language-tagged literal becomes its text, which
/// for dates and datetimes still orders as time does.
pub(crate) fn cell(value: &Value) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::Bool(flag) => Cell::Bool(*flag),
        Value::Int(number) => Cell::Int64(*number),
        Value::Float(number) => Cell::Float64(*number),
        Value::String(text) => Cell::String(text.as_str().into()),
        Value::Literal(literal) => Cell::String(literal.value().into()),
        Value::Array(items) => Cell::List(items.iter().map(cell).collect::<Vec<_>>().into()),
        Value::Object(fields) => Cell::Map(Arc::new(
            fields
                .iter()
                .map(|(key, value)| (PropertyKey::from(key.as_str()), cell(value)))
                .collect::<BTreeMap<_, _>>(),
        )),
    }
}

fn ancestors<'a>(id: &'a str, parents: &HashMap<&'a str, Vec<&'a str>>) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![id];
    while let Some(next) = stack.pop() {
        if seen.insert(next) {
            stack.extend(parents.get(next).into_iter().flatten());
        }
    }
    seen
}

fn assign(ids: &BTreeSet<&str>, reserved: &HashSet<&str>) -> HashMap<String, String> {
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for id in ids {
        *uses.entry(last_segment(id)).or_default() += 1;
    }
    ids.iter()
        .map(|id| {
            let short = last_segment(id);
            let name = if uses[short] == 1 && is_identifier(short) && !reserved.contains(short) {
                short
            } else {
                id
            };
            ((*id).to_owned(), name.to_owned())
        })
        .collect()
}

fn last_segment(id: &str) -> &str {
    id.rsplit(['/', ':']).next().unwrap_or(id)
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|rest| rest.is_ascii_alphanumeric() || rest == '_')
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const COLLIDING: &str = concat!(
        "{\"cgraph\":0}\n",
        "{\"kind\":\"type\",\"id\":\"t:a/Claim\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:b/Claim\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:b/Person\",\"extends\":[\"t:b/Agent\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_1\",\"label\":\"x\",\"props\":{\"p:a/label\":1,\"p:a/size\":2},\"types\":[\"t:a/Claim\",\"t:b/Person\"]}\n",
    );

    #[test_case("t:research/Person", "Person" ; "slash")]
    #[test_case("urn:x", "x" ; "colon")]
    #[test_case("plain", "plain" ; "no separator")]
    fn last_segment_cuts_after_the_last_separator(id: &str, expected: &str) {
        assert_eq!(last_segment(id), expected);
    }

    #[test]
    fn colliding_names_keep_their_ids() {
        let document = Document::parse(COLLIDING.as_bytes()).unwrap().document;
        let naming = Naming::new(&document);
        let object = &document.records_of(&Kind::Object)[0];
        assert_eq!(
            naming.labels(object),
            ["Object", "Agent", "Person", "t:a/Claim"]
        );
        let properties = naming.properties(object);
        assert_eq!(
            properties.get(&PropertyKey::from("p:a/label")),
            Some(&Cell::Int64(1))
        );
        assert_eq!(
            properties.get(&PropertyKey::from("size")),
            Some(&Cell::Int64(2))
        );
        assert_eq!(
            properties.get(&PropertyKey::from("label")),
            Some(&Cell::String("x".into()))
        );
    }
}
