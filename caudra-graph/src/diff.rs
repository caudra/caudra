//! Semantic diff: records matched by id, compared field by field, labelled from each side.
//!
//! Ids are identity: a record with a new id is an addition, never a rename. Every label and
//! endpoint comes from the revision it describes, so a retargeted link shows its old endpoints
//! as the old file named them and its new ones as the new file does.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

use crate::document::{Document, MANIFEST_SET_FIELDS};
use crate::field;
use crate::json;
use crate::record::{Kind, REFERENCE_FIELDS, Record};
use crate::value::{Fields, Value};

const MANIFEST: &str = "manifest";
const KIND: &str = "kind";
const ABSENT: &str = "(absent)";
const ADDED: char = '+';
const REMOVED: char = '-';
const CHANGED: char = '~';

type Index<'a> = HashMap<&'a str, &'a Record>;

/// Which document of the pair a label or endpoint comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revision {
    Old,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Added,
    Removed,
    Changed,
}

/// A change at a path of keys: the top-level field, then keys of nested objects. `None` is an
/// absent field, which differs from `Some(Value::Null)`.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldChange<'a> {
    Value {
        path: Vec<&'a str>,
        old: Option<&'a Value>,
        new: Option<&'a Value>,
    },
    SetAdded {
        path: Vec<&'a str>,
        member: &'a Value,
    },
    SetRemoved {
        path: Vec<&'a str>,
        member: &'a Value,
    },
}

impl<'a> FieldChange<'a> {
    pub fn path(&self) -> &[&'a str] {
        match self {
            Self::Value { path, .. }
            | Self::SetAdded { path, .. }
            | Self::SetRemoved { path, .. } => path,
        }
    }
}

/// A link endpoint (or its type) as one revision names it. `label` is `None` when that revision
/// has no record with the id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint<'a> {
    pub id: &'a str,
    pub label: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints<'a> {
    pub link_type: Option<Endpoint<'a>>,
    pub from: Option<Endpoint<'a>>,
    pub to: Option<Endpoint<'a>>,
}

/// A record as one revision holds it, with that revision's label and, for a link, endpoints.
#[derive(Clone, Debug, PartialEq)]
pub struct Version<'a> {
    pub record: &'a Record,
    pub label: String,
    pub endpoints: Option<Endpoints<'a>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordChange<'a> {
    pub id: &'a str,
    /// The kind in the new revision, or in the old one for a removal.
    pub kind: &'a Kind,
    pub old: Option<Version<'a>>,
    pub new: Option<Version<'a>>,
    /// Empty for additions and removals. A changed kind shows as `old` and `new` kinds.
    pub fields: Vec<FieldChange<'a>>,
    /// For a schema record, how many records name it: in the new revision, or in the old one
    /// when it was removed.
    pub affects: Option<usize>,
}

impl RecordChange<'_> {
    pub fn op(&self) -> Op {
        match (&self.old, &self.new) {
            (None, _) => Op::Added,
            (_, None) => Op::Removed,
            _ => Op::Changed,
        }
    }
}

/// The changes from one document to another: manifest fields first, then records in file order
/// (by kind, then id).
#[derive(Clone, Debug)]
pub struct Diff<'a> {
    old: Index<'a>,
    new: Index<'a>,
    manifest: Vec<FieldChange<'a>>,
    records: Vec<RecordChange<'a>>,
}

impl<'a> Diff<'a> {
    pub fn new(old: &'a Document, new: &'a Document) -> Self {
        let (old_index, new_index) = (index(old), index(new));
        let is_manifest_set = |name: &str| MANIFEST_SET_FIELDS.contains(&name);
        let mut manifest = Vec::new();
        diff_fields(
            old.manifest().fields(),
            new.manifest().fields(),
            &is_manifest_set,
            &[],
            &mut manifest,
        );
        let mut records = Vec::new();
        for record in old.records() {
            match new_index.get(record.id()) {
                None => records.push(RecordChange {
                    id: record.id(),
                    kind: record.kind(),
                    old: Some(version(record, &old_index)),
                    new: None,
                    fields: Vec::new(),
                    affects: None,
                }),
                Some(&updated) if updated != record => {
                    let mut fields = Vec::new();
                    let is_set = |name: &str| updated.kind().is_set_field(name);
                    diff_fields(record.fields(), updated.fields(), &is_set, &[], &mut fields);
                    records.push(RecordChange {
                        id: record.id(),
                        kind: updated.kind(),
                        old: Some(version(record, &old_index)),
                        new: Some(version(updated, &new_index)),
                        fields,
                        affects: None,
                    });
                }
                Some(_) => {}
            }
        }
        let added = new
            .records()
            .iter()
            .filter(|record| !old_index.contains_key(record.id()));
        records.extend(added.map(|record| RecordChange {
            id: record.id(),
            kind: record.kind(),
            old: None,
            new: Some(version(record, &new_index)),
            fields: Vec::new(),
            affects: None,
        }));
        records.sort_by(|left, right| left.kind.cmp(right.kind).then(left.id.cmp(right.id)));
        count_referrers(&mut records, old, new);
        Self {
            old: old_index,
            new: new_index,
            manifest,
            records,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.manifest.is_empty() && self.records.is_empty()
    }

    pub fn manifest(&self) -> &[FieldChange<'a>] {
        &self.manifest
    }

    pub fn records(&self) -> &[RecordChange<'a>] {
        &self.records
    }

    /// The label `revision` gives the record `id`, when it has one.
    pub fn label(&self, revision: Revision, id: &str) -> Option<String> {
        let index = self.index(revision);
        index.get(id).map(|record| display(record, index))
    }

    /// The id `value` names when `path` is a reference field, with the label `revision` gives
    /// that record when it holds one.
    pub fn reference<'v>(
        &self,
        revision: Revision,
        path: &[&str],
        value: &'v Value,
    ) -> Option<(&'v str, Option<String>)> {
        let is_reference = matches!(path, [field] if REFERENCE_FIELDS.contains(field));
        match value {
            Value::String(id) if is_reference => Some((id, self.label(revision, id))),
            _ => None,
        }
    }

    /// One line per change, in the diff's order. Labels are JSON strings and values canonical
    /// JSON, so a document string can never break a line or pose as syntax:
    ///
    /// ```text
    /// ~ manifest: title "Demo" -> "Demo 2"
    /// - object o_1 "serde"
    /// ~ link l_1 "depends on: a -> b" -> "depends on: a -> c": to "o_2" ("b") -> "o_3" ("c")
    /// + link l_2 "depends on: c -> a"
    /// ```
    pub fn render(&self) -> String {
        let mut out = String::new();
        for change in &self.manifest {
            let _ = writeln!(out, "{CHANGED} {MANIFEST}: {}", self.field_line(change));
        }
        for change in &self.records {
            let (sign, labels) = match (&change.old, &change.new) {
                (None, Some(new)) => (ADDED, quoted(&new.label)),
                (Some(old), None) => (REMOVED, quoted(&old.label)),
                (Some(old), Some(new)) if old.label != new.label => (
                    CHANGED,
                    format!("{} -> {}", quoted(&old.label), quoted(&new.label)),
                ),
                (_, Some(new)) => (CHANGED, quoted(&new.label)),
                (None, None) => continue,
            };
            let mut subject = format!("{} {} {labels}", change.kind.name(), change.id);
            if let Some(count) = change.affects {
                let _ = write!(subject, " (used by {count})");
            }
            let (Some(old), Some(new)) = (&change.old, &change.new) else {
                let _ = writeln!(out, "{sign} {subject}");
                continue;
            };
            if old.record.kind() != new.record.kind() {
                let (old_kind, new_kind) = (
                    quoted(old.record.kind().name()),
                    quoted(new.record.kind().name()),
                );
                let _ = writeln!(out, "{CHANGED} {subject}: {KIND} {old_kind} -> {new_kind}");
            }
            for field in &change.fields {
                let _ = writeln!(out, "{CHANGED} {subject}: {}", self.field_line(field));
            }
        }
        out
    }

    fn index(&self, revision: Revision) -> &Index<'a> {
        match revision {
            Revision::Old => &self.old,
            Revision::New => &self.new,
        }
    }

    fn field_line(&self, change: &FieldChange<'_>) -> String {
        let path = render_path(change.path());
        match change {
            FieldChange::Value {
                path: keys,
                old,
                new,
            } => {
                let old = self.render_value(Revision::Old, keys, *old);
                let new = self.render_value(Revision::New, keys, *new);
                format!("{path} {old} -> {new}")
            }
            FieldChange::SetAdded { path: keys, member } => {
                format!(
                    "{path} {ADDED} {}",
                    self.render_value(Revision::New, keys, Some(member))
                )
            }
            FieldChange::SetRemoved { path: keys, member } => {
                let member = self.render_value(Revision::Old, keys, Some(member));
                format!("{path} {REMOVED} {member}")
            }
        }
    }

    /// Canonical JSON, followed by the label of the record a reference field names in that
    /// revision.
    fn render_value(&self, revision: Revision, path: &[&str], value: Option<&Value>) -> String {
        let Some(value) = value else {
            return ABSENT.to_owned();
        };
        let mut text = value.to_json();
        if let Some((id, Some(label))) = self.reference(revision, path, value)
            && label != id
        {
            let _ = write!(text, " ({})", quoted(&label));
        }
        text
    }
}

fn index(document: &Document) -> Index<'_> {
    document
        .records()
        .iter()
        .map(|record| (record.id(), record))
        .collect()
}

/// `is_set` says which top-level fields are sets; nested objects have none.
fn diff_fields<'a>(
    old: &'a Fields,
    new: &'a Fields,
    is_set: &dyn Fn(&str) -> bool,
    prefix: &[&'a str],
    out: &mut Vec<FieldChange<'a>>,
) {
    let keys: BTreeSet<&'a String> = old.keys().chain(new.keys()).collect();
    for key in keys {
        let (before, after) = (old.get(key), new.get(key));
        if before == after {
            continue;
        }
        let path: Vec<&'a str> = prefix.iter().copied().chain([key.as_str()]).collect();
        match (before, after) {
            (Some(Value::Object(left)), Some(Value::Object(right))) => {
                diff_fields(left, right, &|_| false, &path, out);
            }
            _ if is_set(key) => match (members(before), members(after)) {
                (Some(left), Some(right)) => {
                    let removed = left.iter().filter(|member| !right.contains(member));
                    out.extend(removed.map(|member| FieldChange::SetRemoved {
                        path: path.clone(),
                        member,
                    }));
                    let added = right.iter().filter(|member| !left.contains(member));
                    out.extend(added.map(|member| FieldChange::SetAdded {
                        path: path.clone(),
                        member,
                    }));
                }
                _ => out.push(FieldChange::Value {
                    path,
                    old: before,
                    new: after,
                }),
            },
            _ => out.push(FieldChange::Value {
                path,
                old: before,
                new: after,
            }),
        }
    }
}

/// The members of a set field: none when absent, `None` when it is not an array.
pub(crate) fn members(value: Option<&Value>) -> Option<&[Value]> {
    match value {
        None => Some(&[]),
        Some(Value::Array(items)) => Some(items),
        Some(_) => None,
    }
}

fn count_referrers(changes: &mut [RecordChange<'_>], old: &Document, new: &Document) {
    let schema: BTreeSet<&str> = changes
        .iter()
        .filter(|change| change.kind.is_schema())
        .map(|change| change.id)
        .collect();
    if schema.is_empty() {
        return;
    }
    let [old_counts, new_counts] = [old, new].map(|document| referrers(document, &schema));
    for change in changes.iter_mut().filter(|change| change.kind.is_schema()) {
        let counts = match change.op() {
            Op::Removed => &old_counts,
            Op::Added | Op::Changed => &new_counts,
        };
        change.affects = Some(counts.get(change.id).copied().unwrap_or(0));
    }
}

/// How many records name each of `ids`.
fn referrers<'a>(document: &'a Document, ids: &BTreeSet<&str>) -> HashMap<&'a str, usize> {
    let mut counts = HashMap::new();
    for record in document.records() {
        let named: BTreeSet<&str> = record
            .references()
            .into_iter()
            .map(|reference| reference.id)
            .filter(|id| ids.contains(id))
            .collect();
        for id in named {
            *counts.entry(id).or_default() += 1;
        }
    }
    counts
}

fn version<'a>(record: &'a Record, index: &Index<'a>) -> Version<'a> {
    let endpoint = |name| {
        record.str_field(name).map(|id| Endpoint {
            id,
            label: index.get(id).map(|&target| own_name(target)),
        })
    };
    let endpoints = (*record.kind() == Kind::Link).then(|| Endpoints {
        link_type: endpoint(field::TYPE),
        from: endpoint(field::FROM),
        to: endpoint(field::TO),
    });
    Version {
        record,
        label: display(record, index),
        endpoints,
    }
}

/// What a person calls a record: a link by its type and endpoints, a claim as a sentence, a
/// review by its verdict, anything else by its label or title.
fn display(record: &Record, index: &Index<'_>) -> String {
    let name = |field| record.str_field(field).map_or("", |id| name_of(id, index));
    match record.kind() {
        Kind::Link => format!(
            "{}: {} -> {}",
            name(field::TYPE),
            name(field::FROM),
            name(field::TO)
        ),
        Kind::Claim => {
            let object = match record.str_field(field::OBJECT) {
                Some(id) => name_of(id, index).to_owned(),
                None => record
                    .field(field::VALUE)
                    .map(Value::to_json)
                    .unwrap_or_default(),
            };
            format!(
                "{} {} {object}",
                name(field::SUBJECT),
                name(field::PREDICATE)
            )
        }
        Kind::Review => format!(
            "{} {}",
            record.str_field(field::STATUS).unwrap_or_default(),
            name(field::TARGET)
        ),
        _ => own_name(record).to_owned(),
    }
}

fn name_of<'a>(id: &'a str, index: &Index<'a>) -> &'a str {
    index.get(id).map_or(id, |&record| own_name(record))
}

fn own_name(record: &Record) -> &str {
    let text = |name| match record.field(name) {
        Some(Value::String(text)) => Some(text.as_str()),
        Some(Value::Literal(literal)) => Some(literal.value()),
        _ => None,
    };
    text(field::LABEL)
        .or_else(|| text(field::TITLE))
        .unwrap_or(record.id())
}

fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    json::write_string(&mut out, text);
    out
}

/// The first key bare, nested keys as quoted subscripts, so ids holding dots stay unambiguous.
fn render_path(path: &[&str]) -> String {
    let mut out = String::new();
    for (position, key) in path.iter().enumerate() {
        if position == 0 {
            out.push_str(key);
        } else {
            out.push('[');
            json::write_string(&mut out, key);
            out.push(']');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const BASE: &str = concat!(
        "{\"cgraph\":0,\"blocking\":[\"unsourced\"],\"title\":\"Deps\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:x/Org\",\"label\":\"Org\"}\n",
        "{\"kind\":\"link_type\",\"id\":\"lt:x/depends_on\",\"label\":\"depends on\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_1\",\"label\":\"serde\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_2\",\"label\":\"serde_json\",\"props\":{\"p:x/note\":null}}\n",
        "{\"kind\":\"object\",\"id\":\"o_3\",\"label\":\"Acme\",\"types\":[\"t:x/Org\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_4\",\"label\":\"Zed\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_0\",\"from\":\"o_1\",\"status\":\"proposed\",\"to\":\"o_3\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_9\",\"from\":\"o_2\",\"to\":\"o_3\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"note\",\"id\":\"n_1\",\"body\":\"x\"}\n",
    );
    const NEW: &str = concat!(
        "{\"cgraph\":0,\"blocking\":[\"evidence\"],\"title\":\"Deps 2\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:x/Org\",\"label\":\"Organisation\"}\n",
        "{\"kind\":\"link_type\",\"id\":\"lt:x/depends_on\",\"label\":\"depends on\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_2\",\"label\":\"serde_json\",\"props\":{\"p:x/note\":\"ok\"},\"types\":[\"t:x/Org\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_3\",\"label\":\"Acme Corp\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_4\",\"label\":\"Zed\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_0\",\"from\":\"o_2\",\"status\":\"accepted\",\"to\":\"o_4\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_1\",\"from\":\"o_4\",\"to\":\"o_3\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"widget\",\"id\":\"n_1\",\"body\":\"x\"}\n",
    );

    fn parse(text: &str) -> Document {
        Document::parse(text.as_bytes()).unwrap().document
    }

    #[test_case(Revision::Old, "from", "o_1", Some(("o_1", Some("serde"))) ; "an_endpoint_the_old_side_holds")]
    #[test_case(Revision::New, "from", "o_1", Some(("o_1", None)) ; "an_endpoint_the_new_side_removed")]
    #[test_case(Revision::New, "types", "t:x/Org", Some(("t:x/Org", Some("Organisation"))) ; "a_type_by_its_new_label")]
    #[test_case(Revision::New, "label", "o_1", None ; "a_field_that_names_no_record")]
    fn a_reference_is_labelled_by_its_side(
        revision: Revision,
        field: &str,
        id: &str,
        expected: Option<(&str, Option<&str>)>,
    ) {
        let (old, new) = (parse(BASE), parse(NEW));
        let value = Value::String(id.to_owned());
        let found = Diff::new(&old, &new).reference(revision, &[field], &value);
        assert_eq!(
            found.as_ref().map(|(id, label)| (*id, label.as_deref())),
            expected
        );
    }

    #[test]
    fn renders_one_labelled_line_per_change() {
        let (old, new) = (parse(BASE), parse(NEW));
        assert_eq!(
            Diff::new(&old, &new).render(),
            concat!(
                "~ manifest: blocking - \"unsourced\"\n",
                "~ manifest: blocking + \"evidence\"\n",
                "~ manifest: title \"Deps\" -> \"Deps 2\"\n",
                "~ type t:x/Org \"Org\" -> \"Organisation\" (used by 1): label \"Org\" -> \"Organisation\"\n",
                "- object o_1 \"serde\"\n",
                "~ object o_2 \"serde_json\": props[\"p:x/note\"] null -> \"ok\"\n",
                "~ object o_2 \"serde_json\": types + \"t:x/Org\" (\"Organisation\")\n",
                "~ object o_3 \"Acme\" -> \"Acme Corp\": label \"Acme\" -> \"Acme Corp\"\n",
                "~ object o_3 \"Acme\" -> \"Acme Corp\": types - \"t:x/Org\" (\"Org\")\n",
                "~ link l_0 \"depends on: serde -> Acme\" -> \"depends on: serde_json -> Zed\": from \"o_1\" (\"serde\") -> \"o_2\" (\"serde_json\")\n",
                "~ link l_0 \"depends on: serde -> Acme\" -> \"depends on: serde_json -> Zed\": status \"proposed\" -> \"accepted\"\n",
                "~ link l_0 \"depends on: serde -> Acme\" -> \"depends on: serde_json -> Zed\": to \"o_3\" (\"Acme\") -> \"o_4\" (\"Zed\")\n",
                "+ link l_1 \"depends on: Zed -> Acme Corp\"\n",
                "- link l_9 \"depends on: serde_json -> Acme\"\n",
                "~ widget n_1 \"n_1\": kind \"note\" -> \"widget\"\n",
            )
        );
    }

    #[test]
    fn a_retargeted_link_keeps_each_side_s_endpoints() {
        let (old, new) = (parse(BASE), parse(NEW));
        let diff = Diff::new(&old, &new);
        let link = diff
            .records()
            .iter()
            .find(|change| change.id == "l_0")
            .unwrap();
        let endpoint = |id, label| {
            Some(Endpoint {
                id,
                label: Some(label),
            })
        };
        let depends_on = endpoint("lt:x/depends_on", "depends on");
        assert_eq!(
            link.old.as_ref().unwrap().endpoints,
            Some(Endpoints {
                link_type: depends_on.clone(),
                from: endpoint("o_1", "serde"),
                to: endpoint("o_3", "Acme"),
            })
        );
        assert_eq!(
            link.new.as_ref().unwrap().endpoints,
            Some(Endpoints {
                link_type: depends_on,
                from: endpoint("o_2", "serde_json"),
                to: endpoint("o_4", "Zed"),
            })
        );
        assert_eq!(diff.label(Revision::Old, "o_3").as_deref(), Some("Acme"));
        assert_eq!(
            diff.label(Revision::New, "o_3").as_deref(),
            Some("Acme Corp")
        );
        assert_eq!(diff.label(Revision::New, "o_1"), None);
    }

    #[test]
    fn absent_and_null_are_distinct() {
        let old = parse("{\"cgraph\":0}\n{\"kind\":\"object\",\"id\":\"o_1\",\"props\":{}}\n");
        let new = parse(
            "{\"cgraph\":0}\n{\"kind\":\"object\",\"id\":\"o_1\",\"props\":{\"p:x/a\":null}}\n",
        );
        let diff = Diff::new(&old, &new);
        assert_eq!(
            diff.records()[0].fields,
            [FieldChange::Value {
                path: vec!["props", "p:x/a"],
                old: None,
                new: Some(&Value::Null),
            }]
        );
        assert_eq!(
            diff.render(),
            "~ object o_1 \"o_1\": props[\"p:x/a\"] (absent) -> null\n"
        );
    }

    #[test]
    fn labels_cannot_break_lines() {
        let old = parse("{\"cgraph\":0}\n");
        let new = parse(
            "{\"cgraph\":0}\n{\"kind\":\"object\",\"id\":\"o_1\",\"label\":\"a\\n+ object o_2\"}\n",
        );
        assert_eq!(
            Diff::new(&old, &new).render(),
            "+ object o_1 \"a\\n+ object o_2\"\n"
        );
    }

    #[test]
    fn identical_documents_have_no_changes() {
        let document = parse(BASE);
        let diff = Diff::new(&document, &document);
        assert!(diff.is_empty());
        assert_eq!(diff.render(), "");
    }
}
