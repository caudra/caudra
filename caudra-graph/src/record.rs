//! Records: their kinds, ids and fields, and the field normalisation every record goes through.

use std::cmp::Ordering;
use std::fmt::Write;

use crate::error::Reason;
use crate::json;
use crate::value::{Fields, Value, compare_set_items};

/// Every `conflict` id starts with it, and no other id may.
pub const CONFLICT_PREFIX: char = '!';
/// The source of an evidence entry, as [`Reference::field`] names it.
pub const EVIDENCE_SOURCE: &str = "evidence.source";
const KIND_FIELD: &str = "kind";
const ID_FIELD: &str = "id";
const PROPS_FIELD: &str = "props";
const EVIDENCE_FIELD: &str = "evidence";
const SOURCE_FIELD: &str = "source";
/// Top-level fields whose string, strings, or (for `props`) object keys name other records.
pub(crate) const REFERENCE_FIELDS: [&str; 17] = [
    "claims",
    "contradicts",
    "extends",
    "from",
    "merged_into",
    "object",
    "predicate",
    PROPS_FIELD,
    "same_as",
    SOURCE_FIELD,
    "subject",
    "supersedes",
    "target",
    "targets",
    "to",
    "type",
    "types",
];

/// The kind of a record. The declaration order is the file's record order, and unknown kinds
/// sort after the known ones by name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Conflict,
    Type,
    LinkType,
    Prop,
    Source,
    Object,
    Link,
    Claim,
    Review,
    Note,
    /// A kind this build does not know, kept as written. Never holds a known kind's name.
    Unknown(String),
}

impl Kind {
    /// The kind a name stands for, if the name matches `[a-z_][a-z0-9_]*`.
    pub fn from_name(name: &str) -> Result<Self, Reason> {
        Ok(match name {
            "conflict" => Self::Conflict,
            "type" => Self::Type,
            "link_type" => Self::LinkType,
            "prop" => Self::Prop,
            "source" => Self::Source,
            "object" => Self::Object,
            "link" => Self::Link,
            "claim" => Self::Claim,
            "review" => Self::Review,
            "note" => Self::Note,
            other if is_name(other) => Self::Unknown(other.to_owned()),
            other => return Err(Reason::InvalidKind(other.to_owned())),
        })
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Conflict => "conflict",
            Self::Type => "type",
            Self::LinkType => "link_type",
            Self::Prop => "prop",
            Self::Source => "source",
            Self::Object => "object",
            Self::Link => "link",
            Self::Claim => "claim",
            Self::Review => "review",
            Self::Note => "note",
            Self::Unknown(name) => name,
        }
    }

    /// Whether records of this kind declare schema: `type`, `link_type` and `prop`.
    pub fn is_schema(&self) -> bool {
        matches!(self, Self::Type | Self::LinkType | Self::Prop)
    }

    /// Whether `field` of a record of this kind is a set when its value is an array.
    pub fn is_set_field(&self, field: &str) -> bool {
        match field {
            "aliases" | "blocking" | "claims" | "contradicts" | "equivalent" | "extends"
            | "identifiers" | "same_as" | "supersedes" | "targets" | "types" => true,
            "from" | "to" => *self == Self::LinkType,
            PROPS_FIELD => matches!(self, Self::Type | Self::LinkType),
            _ => false,
        }
    }
}

/// An id a record names, and the field it names it in: a reference field, `props` for a prop
/// key, or [`EVIDENCE_SOURCE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference<'a> {
    pub field: &'a str,
    pub id: &'a str,
}

/// One record, its fields normalised: no top-level `null`, sets sorted and deduplicated, empty
/// sets absent, typed values validated.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    kind: Kind,
    id: String,
    fields: Fields,
}

impl Record {
    pub fn new(kind: Kind, id: impl Into<String>, mut fields: Fields) -> Result<Self, Reason> {
        let kind = match kind {
            Kind::Unknown(name) => Kind::from_name(&name)?,
            known => known,
        };
        let id = id.into();
        check_id(&kind, &id)?;
        for (name, value) in &mut fields {
            if name == KIND_FIELD || name == ID_FIELD {
                return Err(Reason::ReservedField(name.clone()));
            }
            if !is_name(name) {
                return Err(Reason::InvalidFieldName(name.clone()));
            }
            value.normalise()?;
        }
        normalise_top_level(&mut fields, |field| kind.is_set_field(field));
        Ok(Self { kind, id, fields })
    }

    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn fields(&self) -> &Fields {
        &self.fields
    }

    pub fn into_fields(self) -> Fields {
        self.fields
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    pub fn str_field(&self, name: &str) -> Option<&str> {
        self.field(name).and_then(Value::as_str)
    }

    /// The strings of an array field, skipping members of any other shape.
    pub fn strings(&self, name: &str) -> impl Iterator<Item = &str> {
        let items = match self.field(name) {
            Some(Value::Array(items)) => items.as_slice(),
            _ => &[],
        };
        items.iter().filter_map(Value::as_str)
    }

    /// Every id this record may name, in field order then evidence order.
    pub fn references(&self) -> Vec<Reference<'_>> {
        let mut found = Vec::new();
        for field in REFERENCE_FIELDS {
            match self.fields.get(field) {
                Some(Value::String(id)) => found.push(Reference { field, id }),
                Some(Value::Array(items)) => found.extend(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|id| Reference { field, id }),
                ),
                Some(Value::Object(props)) if field == PROPS_FIELD => {
                    found.extend(props.keys().map(|id| Reference { field, id }));
                }
                _ => {}
            }
        }
        if let Some(Value::Array(entries)) = self.fields.get(EVIDENCE_FIELD) {
            let sources = entries.iter().filter_map(|entry| match entry {
                Value::Object(entry) => entry.get(SOURCE_FIELD).and_then(Value::as_str),
                _ => None,
            });
            found.extend(sources.map(|id| Reference {
                field: EVIDENCE_SOURCE,
                id,
            }));
        }
        found
    }

    /// The record as one canonical line, without the line feed.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    pub(crate) fn write(&self, out: &mut String) {
        let _ = write!(out, "{{\"{KIND_FIELD}\":");
        json::write_string(out, self.kind.name());
        let _ = write!(out, ",\"{ID_FIELD}\":");
        json::write_string(out, &self.id);
        json::write_fields(out, &self.fields, true);
        out.push('}');
    }

    /// Builds a record from a parsed line's object, returning the id for error context.
    pub(crate) fn from_line(mut fields: Fields) -> Result<Self, (Option<String>, Reason)> {
        let id = match fields.remove(ID_FIELD) {
            Some(Value::String(id)) => Some(id),
            _ => None,
        };
        let kind = match fields.remove(KIND_FIELD) {
            Some(Value::String(kind)) => Kind::from_name(&kind),
            _ => Err(Reason::MissingKind),
        };
        let fail = |reason| (id.clone(), reason);
        let kind = kind.map_err(fail)?;
        let Some(id) = id.clone() else {
            return Err(fail(Reason::MissingId));
        };
        Self::new(kind, id, fields).map_err(fail)
    }
}

/// File order: by kind, then by id in byte order.
pub(crate) fn record_order(left: &Record, right: &Record) -> Ordering {
    left.kind
        .cmp(&right.kind)
        .then_with(|| left.id.cmp(&right.id))
}

/// Drops `null` and empty sets, and sorts and deduplicates every set.
pub(crate) fn normalise_top_level(fields: &mut Fields, is_set: impl Fn(&str) -> bool) {
    fields.retain(|field, value| match value {
        Value::Null => false,
        Value::Array(items) if is_set(field) => {
            items.sort_by(compare_set_items);
            items.dedup();
            !items.is_empty()
        }
        _ => true,
    });
}

fn check_id(kind: &Kind, id: &str) -> Result<(), Reason> {
    if id.is_empty() || id.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(Reason::InvalidId(id.to_owned()));
    }
    match (*kind == Kind::Conflict, id.starts_with(CONFLICT_PREFIX)) {
        (true, false) => Err(Reason::ConflictIdPrefix),
        (false, true) => Err(Reason::ReservedIdPrefix),
        _ => Ok(()),
    }
}

fn is_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'_'))
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn fields(text: &str) -> Fields {
        match json::parse(text).unwrap() {
            Value::Object(fields) => fields,
            other => panic!("not an object: {other:?}"),
        }
    }

    fn record(kind: Kind, text: &str) -> Result<String, Reason> {
        Record::new(kind, "x_1", fields(text)).map(|record| record.to_json())
    }

    #[test]
    fn kinds_sort_in_file_order_then_unknown_by_name() {
        let mut kinds: Vec<Kind> = [
            "widget",
            "note",
            "review",
            "claim",
            "link",
            "object",
            "source",
            "prop",
            "link_type",
            "type",
            "conflict",
            "gadget",
        ]
        .into_iter()
        .map(|name| Kind::from_name(name).unwrap())
        .collect();
        kinds.sort();
        let names: Vec<&str> = kinds.iter().map(Kind::name).collect();
        assert_eq!(
            names,
            [
                "conflict",
                "type",
                "link_type",
                "prop",
                "source",
                "object",
                "link",
                "claim",
                "review",
                "note",
                "gadget",
                "widget"
            ]
        );
    }

    #[test]
    fn unknown_with_a_known_name_becomes_that_kind() {
        let record = Record::new(Kind::Unknown("object".into()), "o_1", Fields::new()).unwrap();
        assert_eq!(*record.kind(), Kind::Object);
    }

    #[test_case(Kind::Object, r#"{"types":["b","a","b"],"aliases":["z","y"]}"#, r#"{"kind":"object","id":"x_1","aliases":["y","z"],"types":["a","b"]}"# ; "general sets sorted and deduplicated")]
    #[test_case(Kind::Claim, r#"{"supersedes":["c_2","c_1"],"contradicts":["c_4","c_3"]}"#, r#"{"kind":"claim","id":"x_1","contradicts":["c_3","c_4"],"supersedes":["c_1","c_2"]}"# ; "lineage sets")]
    #[test_case(Kind::LinkType, r#"{"from":["t_b","t_a"],"to":["t_d","t_c"],"props":["p_b","p_a"]}"#, r#"{"kind":"link_type","id":"x_1","from":["t_a","t_b"],"props":["p_a","p_b"],"to":["t_c","t_d"]}"# ; "link type endpoints and props are sets")]
    #[test_case(Kind::Type, r#"{"extends":["b","a"],"equivalent":["y","x"],"props":["b","a"]}"#, r#"{"kind":"type","id":"x_1","equivalent":["x","y"],"extends":["a","b"],"props":["a","b"]}"# ; "schema sets")]
    #[test_case(Kind::Note, r#"{"targets":["b",1,"a",{"k":1},true,"a"]}"#, r#"{"kind":"note","id":"x_1","targets":["a","b",1,true,{"k":1}]}"# ; "strings sort before other values")]
    #[test_case(Kind::Object, r#"{"props":{"p:x/many":["b","a"]},"evidence":[{"source":"s_2"},{"source":"s_1"}],"tags":["b","a"]}"#, r#"{"kind":"object","id":"x_1","evidence":[{"source":"s_2"},{"source":"s_1"}],"props":{"p:x/many":["b","a"]},"tags":["b","a"]}"# ; "ordered arrays keep their order")]
    #[test_case(Kind::Link, r#"{"from":["b","a"],"to":["d","c"]}"#, r#"{"kind":"link","id":"x_1","from":["b","a"],"to":["d","c"]}"# ; "from and to are sets only on link types")]
    #[test_case(Kind::Object, r#"{"label":null,"types":[],"tags":[],"meta":{},"nested":{"a":null}}"#, r#"{"kind":"object","id":"x_1","meta":{},"nested":{"a":null},"tags":[]}"# ; "null and empty sets absent while empty lists objects and nested nulls stay")]
    fn fields_are_normalised(kind: Kind, input: &str, expected: &str) {
        assert_eq!(record(kind, input).as_deref(), Ok(expected));
    }

    #[test_case(Kind::Object, "o_1", r#"{"Label":"x"}"#, Reason::InvalidFieldName("Label".into()) ; "upper case field")]
    #[test_case(Kind::Object, "o_1", r#"{"p:x/y":1}"#, Reason::InvalidFieldName("p:x/y".into()) ; "prop id as field")]
    #[test_case(Kind::Object, "o_1", r#"{"kind":"object"}"#, Reason::ReservedField("kind".into()) ; "kind as field")]
    #[test_case(Kind::Object, "o_1", r#"{"id":"o_2"}"#, Reason::ReservedField("id".into()) ; "id as field")]
    #[test_case(Kind::Object, "", "{}", Reason::InvalidId(String::new()) ; "empty id")]
    #[test_case(Kind::Object, "o 1", "{}", Reason::InvalidId("o 1".into()) ; "id with space")]
    #[test_case(Kind::Object, "o\u{1}", "{}", Reason::InvalidId("o\u{1}".into()) ; "id with control")]
    #[test_case(Kind::Object, "!o_1", "{}", Reason::ReservedIdPrefix ; "conflict prefix on an object")]
    #[test_case(Kind::Conflict, "o_1", "{}", Reason::ConflictIdPrefix ; "conflict without prefix")]
    #[test_case(Kind::Unknown("Widget".into()), "w_1", "{}", Reason::InvalidKind("Widget".into()) ; "upper case kind")]
    #[test_case(Kind::Unknown("1x".into()), "w_1", "{}", Reason::InvalidKind("1x".into()) ; "kind starting with a digit")]
    fn invalid_records_are_refused(kind: Kind, id: &str, input: &str, reason: Reason) {
        assert_eq!(Record::new(kind, id, fields(input)), Err(reason));
    }

    #[test]
    fn references_cover_predicates_prop_keys_and_evidence() {
        let link = Record::new(
            Kind::Link,
            "l_1",
            fields(r#"{"evidence":[{"selector":{"exact":"x"},"source":"s_1"},"junk"],"from":"o_1","props":{"p:x/since":1},"to":"o_2","type":"lt:x/uses"}"#),
        )
        .unwrap();
        let claim = Record::new(
            Kind::Claim,
            "c_1",
            fields(r#"{"predicate":"p:x/since","source":"s_2","subject":"o_1","supersedes":["c_0"],"value":1}"#),
        )
        .unwrap();
        let expected = |pairs: &[(&'static str, &'static str)]| -> Vec<Reference<'static>> {
            pairs
                .iter()
                .map(|&(field, id)| Reference { field, id })
                .collect()
        };
        assert_eq!(
            link.references(),
            expected(&[
                ("from", "o_1"),
                ("props", "p:x/since"),
                ("to", "o_2"),
                ("type", "lt:x/uses"),
                (EVIDENCE_SOURCE, "s_1"),
            ])
        );
        assert_eq!(
            claim.references(),
            expected(&[
                ("predicate", "p:x/since"),
                ("source", "s_2"),
                ("subject", "o_1"),
                ("supersedes", "c_0"),
            ])
        );
    }
}
