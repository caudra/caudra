//! Patches, applied in the process that writes the file: typed upserts and removals on a
//! document, stamped as `adr/graph-documents.md` §5 asks of every record the host writes, then checked by the
//! validator against what the file held before.

use std::collections::{BTreeMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_graph::{Diagnostic, Document, Fields, Instant, Kind, Record, Value, validate};
use serde_json::Value as Json;

use super::protocol::PatchOp;
use super::{GraphError, value_of};

pub(super) const RECORDED_AT: &str = "recorded_at";
pub(super) const RECORDED_BY: &str = "recorded_by";
pub(super) const BATCH: &str = "batch";
const BATCH_PREFIX: &str = "b";
/// Records the file keeps once written: their changes are `review` records.
const IMMUTABLE: [Kind; 3] = [Kind::Claim, Kind::Review, Kind::Note];
/// Crockford's base 32 in lowercase, which generated ids write a ULID in (`adr/graph-documents.md` §4).
const ULID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const ULID_CHARS: u32 = 26;
const ULID_TIME_BITS: u32 = 48;
const ULID_RANDOM_BITS: u32 = 80;
const ULID_CHAR_BITS: u32 = 5;
const ULID_DIGIT_MASK: u128 = (1 << ULID_CHAR_BITS) - 1;
/// The most diagnostics a refusal names.
const SHOWN_DIAGNOSTICS: usize = 10;

/// A document after a patch, and the records the patch wrote and removed, in op order.
pub(super) struct Applied {
    pub(super) document: Document,
    pub(super) written: Vec<String>,
    pub(super) removed: Vec<String>,
}

/// `ops` applied to `document`, every record written stamped `recorded_at` by `writer`, and
/// sharing one batch when the patch has more than one op. An upsert that changes nothing writes
/// nothing.
pub(super) fn apply(
    document: &Document,
    ops: &[PatchOp],
    writer: &str,
    recorded_at: &str,
) -> Result<Applied, GraphError> {
    let mut records: BTreeMap<String, Record> = document
        .records()
        .iter()
        .map(|record| (record.id().to_owned(), record.clone()))
        .collect();
    let batch = (ops.len() > 1).then(new_batch);
    let mut written = Vec::new();
    let mut removed = Vec::new();
    for op in ops {
        match op {
            PatchOp::Upsert { kind, id, fields } => {
                let existing = id.as_deref().and_then(|id| records.get(id));
                let kind = kind_for(kind.as_deref(), existing)?
                    .or_else(|| id.as_deref().and_then(kind_of_id))
                    .unwrap_or(Kind::Object);
                if let Some(existing) = existing.filter(|record| IMMUTABLE.contains(record.kind()))
                {
                    return Err(immutable(existing));
                }
                let id = match id {
                    Some(id) => id.clone(),
                    None => generated(&kind)?,
                };
                let mut next = existing
                    .map(|record| record.fields().clone())
                    .unwrap_or_default();
                for (name, value) in fields {
                    match value {
                        Json::Null => next.remove(name),
                        value => next.insert(name.clone(), field_value(&id, name, value)?),
                    };
                }
                let unchanged = existing.is_some_and(|existing| {
                    record(&kind, &id, next.clone()).is_ok_and(|candidate| candidate == *existing)
                });
                if unchanged {
                    continue;
                }
                stamp(&mut next, recorded_at, writer, batch.as_deref());
                records.insert(id.clone(), record(&kind, &id, next)?);
                written.push(id);
            }
            PatchOp::Remove { id } => {
                let record = records
                    .get(id)
                    .ok_or_else(|| GraphError::UnknownId(id.clone()))?;
                if IMMUTABLE.contains(record.kind()) {
                    return Err(immutable(record));
                }
                records.remove(id);
                removed.push(id.clone());
            }
        }
    }
    let document = Document::new(document.manifest().clone(), records.into_values().collect())
        .map_err(|duplicate| GraphError::BadRecord {
            id: duplicate.0.clone(),
            reason: duplicate.to_string(),
        })?;
    Ok(Applied {
        document,
        written,
        removed,
    })
}

/// The warnings `next` has that `base` had not, refused when any of the new ones blocks a write.
/// What the file already held never blocks a patch that leaves it as it was.
pub(super) fn check(
    base: &Document,
    next: &Document,
    now: Instant,
) -> Result<Vec<String>, GraphError> {
    let before: HashSet<String> = validate(base, now)
        .iter()
        .map(ToString::to_string)
        .collect();
    let (blocking, warnings): (Vec<Diagnostic>, Vec<Diagnostic>) = validate(next, now)
        .into_iter()
        .filter(|diagnostic| !before.contains(&diagnostic.to_string()))
        .partition(|diagnostic| diagnostic.blocking);
    if !blocking.is_empty() {
        return Err(GraphError::Invalid(
            blocking
                .iter()
                .take(SHOWN_DIAGNOSTICS)
                .map(ToString::to_string)
                .collect(),
        ));
    }
    Ok(warnings.iter().map(ToString::to_string).collect())
}

/// The kind an upsert asks for, checked against the record it changes, if any.
fn kind_for(asked: Option<&str>, existing: Option<&Record>) -> Result<Option<Kind>, GraphError> {
    let asked = asked
        .map(|name| match Kind::from_name(name) {
            Ok(Kind::Conflict | Kind::Unknown(_)) | Err(_) => {
                Err(GraphError::BadKind(name.to_owned()))
            }
            Ok(kind) => Ok(kind),
        })
        .transpose()?;
    match (asked, existing) {
        (Some(asked), Some(existing)) if asked != *existing.kind() => Err(GraphError::KindChange {
            id: existing.id().to_owned(),
            kind: existing.kind().name().to_owned(),
            asked: asked.name().to_owned(),
        }),
        (_, Some(existing)) => Ok(Some(existing.kind().clone())),
        (asked, None) => Ok(asked),
    }
}

/// The kind an id's prefix names, as generated ids and the presets write them.
fn kind_of_id(id: &str) -> Option<Kind> {
    let (prefix, _) = id.split_once(['_', ':'])?;
    Some(match prefix {
        "o" => Kind::Object,
        "l" => Kind::Link,
        "c" => Kind::Claim,
        "s" => Kind::Source,
        "n" => Kind::Note,
        "r" => Kind::Review,
        "t" => Kind::Type,
        "lt" => Kind::LinkType,
        "p" => Kind::Prop,
        _ => return None,
    })
}

/// A new id for a record of `kind`: its prefix and a ULID. Schema records name themselves.
pub(super) fn generated(kind: &Kind) -> Result<String, GraphError> {
    let prefix = match kind {
        Kind::Object => "o",
        Kind::Link => "l",
        Kind::Claim => "c",
        Kind::Source => "s",
        Kind::Note => "n",
        Kind::Review => "r",
        schema => {
            let example = match schema {
                Kind::Type => "t:local/Name",
                Kind::LinkType => "lt:local/name",
                _ => "p:local/name",
            };
            return Err(GraphError::NeedsId {
                kind: schema.name().to_owned(),
                example: example.to_owned(),
            });
        }
    };
    Ok(format!("{prefix}_{}", ulid()))
}

/// The id of a new batch: its prefix and a ULID.
pub(super) fn new_batch() -> String {
    format!("{BATCH_PREFIX}_{}", ulid())
}

/// A ULID: 48 bits of milliseconds since the epoch, then 80 random bits, in [`ULID_ALPHABET`].
pub(super) fn ulid() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis())
        & ((1 << ULID_TIME_BITS) - 1);
    let value = (millis << ULID_RANDOM_BITS) | (fastrand::u128(..) & ((1 << ULID_RANDOM_BITS) - 1));
    (0..ULID_CHARS)
        .rev()
        .map(|place| {
            let digit = (value >> (place * ULID_CHAR_BITS)) & ULID_DIGIT_MASK;
            char::from(ULID_ALPHABET[digit as usize])
        })
        .collect()
}

pub(super) fn stamp(fields: &mut Fields, recorded_at: &str, writer: &str, batch: Option<&str>) {
    fields.insert(
        RECORDED_AT.to_owned(),
        Value::String(recorded_at.to_owned()),
    );
    fields.insert(RECORDED_BY.to_owned(), Value::String(writer.to_owned()));
    match batch {
        Some(batch) => fields.insert(BATCH.to_owned(), Value::String(batch.to_owned())),
        None => fields.remove(BATCH),
    };
}

pub(super) fn record(kind: &Kind, id: &str, fields: Fields) -> Result<Record, GraphError> {
    Record::new(kind.clone(), id, fields).map_err(|reason| GraphError::BadRecord {
        id: id.to_owned(),
        reason: reason.to_string(),
    })
}

pub(super) fn field_value(id: &str, name: &str, value: &Json) -> Result<Value, GraphError> {
    value_of(value).map_err(|reason| GraphError::BadRecord {
        id: id.to_owned(),
        reason: format!("{name} is {reason}"),
    })
}

fn immutable(record: &Record) -> GraphError {
    GraphError::Immutable {
        id: record.id().to_owned(),
        kind: record.kind().name().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("o_x", Some(Kind::Object) ; "object")]
    #[test_case("lt:local/uses", Some(Kind::LinkType) ; "link_type")]
    #[test_case("t:research/Person", Some(Kind::Type) ; "type")]
    #[test_case("serde", None ; "no_prefix")]
    #[test_case("x_y", None ; "unknown_prefix")]
    fn an_id_prefix_names_its_kind(id: &str, kind: Option<Kind>) {
        assert_eq!(kind_of_id(id), kind);
    }

    #[test]
    fn a_generated_id_is_a_prefix_and_a_lowercase_ulid() {
        let id = generated(&Kind::Object).unwrap();
        let (prefix, ulid) = id.split_once('_').unwrap();
        assert_eq!(prefix, "o");
        assert_eq!(ulid.len(), ULID_CHARS as usize);
        assert!(ulid.bytes().all(|byte| ULID_ALPHABET.contains(&byte)));
    }
}
