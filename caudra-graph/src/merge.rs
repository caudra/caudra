//! Three-way merge by record id, then field by field (`adr/graph-documents.md` §6).
//!
//! A conflict never drops data and never makes the file unreadable. The merged file keeps every
//! conflicted record in a usable form and gains one `conflict` record per conflicted id, holding
//! the base, ours and theirs versions whole. The usable form never favours a side: a clashing
//! field keeps its base value (absent when the record is new), a delete against an edit keeps the
//! edit, and a deleted record something still names comes back as base had it. So merging the
//! other way round gives the same bytes once `ours` and `theirs` swap in the conflict records.
//!
//! Conflict ids are `!` plus the record id, and `!` alone for the manifest. Such a file loads only
//! in [`Mode::Inspect`] until [`resolve`] has settled every conflict.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use thiserror::Error;

use crate::diff::members;
use crate::document::{Document, MANIFEST_SET_FIELDS, Manifest, Mode, check_limits};
use crate::error::{DuplicateId, LimitError, ParseError, Reason};
use crate::field;
use crate::record::{CONFLICT_PREFIX, Kind, Record};
use crate::temporal::Instant;
use crate::validate::{Diagnostic, STAMP_FIELDS, same_declaration, validate};
use crate::value::{Fields, Value, compare_set_items};

const KIND_FIELD: &str = "kind";
const RECORD_FIELD: &str = "record";
const REASONS_FIELD: &str = "reasons";
const FIELDS_FIELD: &str = "fields";
const REFERRERS_FIELD: &str = "referrers";
const MANIFEST_SUBJECT: &str = "manifest";

/// One input of a merge, and the name its version has in a conflict record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Base,
    Ours,
    Theirs,
}

impl Side {
    pub const ALL: [Self; 3] = [Self::Base, Self::Ours, Self::Theirs];

    pub fn name(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Ours => "ours",
            Self::Theirs => "theirs",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why a record conflicts. The names are stable: conflict records carry them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConflictReason {
    /// Both sides added the id with different content.
    AddAdd,
    /// One side deleted a record the merged file still names.
    Dangling,
    /// One side deleted a record the other changed.
    DeleteEdit,
    /// Both sides changed one field differently.
    EditEdit,
    /// The manifest `id` differs between the sides.
    ManifestId,
}

impl ConflictReason {
    pub const ALL: [Self; 5] = [
        Self::AddAdd,
        Self::Dangling,
        Self::DeleteEdit,
        Self::EditEdit,
        Self::ManifestId,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::AddAdd => "add/add",
            Self::Dangling => "dangling",
            Self::DeleteEdit => "delete/edit",
            Self::EditEdit => "edit/edit",
            Self::ManifestId => "manifest-id",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.name() == name)
    }
}

/// One conflicted record, or the manifest when `record` is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conflict {
    pub record: Option<String>,
    pub reasons: BTreeSet<ConflictReason>,
    /// The clashing field paths: a top-level field, then keys of nested objects. `["kind"]` when
    /// the kind clashed.
    pub fields: BTreeSet<Vec<String>>,
    /// Records that still name a deleted one.
    pub referrers: BTreeSet<String>,
}

impl Conflict {
    fn new(record: &str, reason: ConflictReason) -> Self {
        Self {
            record: Some(record.to_owned()),
            reasons: BTreeSet::from([reason]),
            ..Self::default()
        }
    }

    /// The id of its `conflict` record.
    pub fn id(&self) -> String {
        format!(
            "{CONFLICT_PREFIX}{}",
            self.record.as_deref().unwrap_or_default()
        )
    }

    fn to_record(&self, sides: [Option<Value>; 3]) -> Result<Record, Reason> {
        let strings = |items: &mut dyn Iterator<Item = &str>| {
            Value::Array(items.map(|item| Value::String(item.to_owned())).collect())
        };
        let mut fields = Fields::from([
            (
                REASONS_FIELD.to_owned(),
                strings(&mut self.reasons.iter().map(|reason| reason.name())),
            ),
            (
                FIELDS_FIELD.to_owned(),
                Value::Array(
                    self.fields
                        .iter()
                        .map(|path| strings(&mut path.iter().map(String::as_str)))
                        .collect(),
                ),
            ),
            (
                REFERRERS_FIELD.to_owned(),
                strings(&mut self.referrers.iter().map(String::as_str)),
            ),
        ]);
        fields.retain(|_, value| !matches!(value, Value::Array(items) if items.is_empty()));
        if let Some(record) = &self.record {
            fields.insert(RECORD_FIELD.to_owned(), Value::String(record.clone()));
        }
        for (side, version) in Side::ALL.into_iter().zip(sides) {
            if let Some(version) = version {
                fields.insert(side.name().to_owned(), version);
            }
        }
        Record::new(Kind::Conflict, self.id(), fields)
    }

    fn from_record(record: &Record) -> Result<Self, ResolveError> {
        let malformed = |problem| ResolveError::Malformed {
            id: record.id().to_owned(),
            problem,
        };
        let target = record.str_field(RECORD_FIELD);
        if record.id()[CONFLICT_PREFIX.len_utf8()..] != *target.unwrap_or_default() {
            return Err(malformed("its id is not '!' and its \"record\""));
        }
        let reasons = record
            .strings(REASONS_FIELD)
            .map(|name| ConflictReason::from_name(name).ok_or_else(|| malformed("unknown reason")))
            .collect::<Result<_, _>>()?;
        let paths = match record.field(FIELDS_FIELD) {
            None => &[][..],
            Some(Value::Array(paths)) => paths,
            Some(_) => return Err(malformed("\"fields\" is not an array of paths")),
        };
        let fields = paths
            .iter()
            .map(|path| match path {
                Value::Array(keys) if !keys.is_empty() => keys
                    .iter()
                    .map(|key| key.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>(),
                _ => None,
            })
            .collect::<Option<_>>()
            .ok_or_else(|| malformed("\"fields\" is not an array of paths"))?;
        Ok(Self {
            record: target.map(str::to_owned),
            reasons,
            fields,
            referrers: record.strings(REFERRERS_FIELD).map(str::to_owned).collect(),
        })
    }
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reasons: Vec<&str> = self.reasons.iter().map(|reason| reason.name()).collect();
        let subject = self.record.as_deref().unwrap_or(MANIFEST_SUBJECT);
        write!(f, "{} {subject}", reasons.join("+"))?;
        if !self.fields.is_empty() {
            let paths: Vec<String> = self.fields.iter().map(|path| path.join(".")).collect();
            write!(f, " fields [{}]", paths.join(", "))?;
        }
        if !self.referrers.is_empty() {
            let referrers: Vec<&str> = self.referrers.iter().map(String::as_str).collect();
            write!(f, " still named by [{}]", referrers.join(", "))?;
        }
        Ok(())
    }
}

/// A merged document, its conflicts in conflict-id order, and what [`validate`] says of it.
#[derive(Clone, Debug)]
pub struct Merged {
    pub document: Document,
    pub conflicts: Vec<Conflict>,
    pub diagnostics: Vec<Diagnostic>,
}

/// What a merge driver writes back, and why the path stays unmerged when `conflicts` is not
/// empty.
#[derive(Clone, Debug)]
pub struct MergeOutcome {
    pub bytes: Vec<u8>,
    pub conflicts: Vec<Conflict>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum MergeError {
    #[error("{side}: {error}")]
    Parse { side: Side, error: ParseError },
    #[error("{0} holds unresolved conflicts; resolve them before merging")]
    Unresolved(Side),
    #[error("the merged file is invalid: {0}")]
    Invalid(#[from] Reason),
    #[error(transparent)]
    Duplicate(#[from] DuplicateId),
    #[error(transparent)]
    Limit(#[from] LimitError),
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum ResolveError {
    #[error("no conflict \"{0}\"")]
    UnknownConflict(String),
    #[error("conflict \"{id}\" is malformed: {problem}")]
    Malformed { id: String, problem: &'static str },
    #[error("the resolved record is invalid: {0}")]
    Invalid(#[from] Reason),
    #[error(transparent)]
    Duplicate(#[from] DuplicateId),
}

/// Merges three files as a git merge driver gets them, writing the canonical result.
pub fn merge_bytes(base: &[u8], ours: &[u8], theirs: &[u8]) -> Result<MergeOutcome, MergeError> {
    let parse = |side, bytes| {
        Document::parse_with(bytes, Mode::Normal)
            .map(|parsed| parsed.document)
            .map_err(|error| MergeError::Parse { side, error })
    };
    let [base, ours, theirs] = [
        parse(Side::Base, base)?,
        parse(Side::Ours, ours)?,
        parse(Side::Theirs, theirs)?,
    ];
    let merged = merge(&base, &ours, &theirs, Instant::now())?;
    let bytes = merged.document.to_canonical();
    check_limits(bytes.len(), merged.document.records().len())?;
    Ok(MergeOutcome {
        bytes,
        conflicts: merged.conflicts,
        diagnostics: merged.diagnostics,
    })
}

/// Merges `ours` and `theirs` from their common `base`, then validates the result at `now`.
pub fn merge(
    base: &Document,
    ours: &Document,
    theirs: &Document,
    now: Instant,
) -> Result<Merged, MergeError> {
    let documents = [base, ours, theirs];
    for (side, document) in Side::ALL.into_iter().zip(documents) {
        if !document.records_of(&Kind::Conflict).is_empty() {
            return Err(MergeError::Unresolved(side));
        }
    }
    let indexes = documents.map(|document| {
        let records = document.records().iter();
        records
            .map(|record| (record.id(), record))
            .collect::<HashMap<_, _>>()
    });
    let versions = |id: &str| indexes.each_ref().map(|index| index.get(id).copied());
    let mut seen = HashSet::with_capacity(ours.records().len());
    let ids = documents
        .iter()
        .flat_map(|document| document.records().iter().map(Record::id));
    let ids: Vec<&str> = ids.filter(|id| seen.insert(*id)).collect();

    let mut records = Vec::with_capacity(ids.len());
    let mut conflicts: BTreeMap<String, Conflict> = BTreeMap::new();
    for id in ids {
        let [b, o, t] = versions(id);
        let (record, conflict) = merge_record(b, o, t)?;
        records.extend(record);
        if let Some(conflict) = conflict {
            conflicts.insert(id.to_owned(), conflict);
        }
    }

    loop {
        let present: HashSet<&str> = records.iter().map(Record::id).collect();
        let dangling: Vec<(String, String)> = records
            .iter()
            .flat_map(|record| {
                let references = record.references().into_iter();
                let missing = references.filter(|reference| {
                    seen.contains(reference.id) && !present.contains(reference.id)
                });
                missing.map(|reference| (record.id().to_owned(), reference.id.to_owned()))
            })
            .collect();
        if dangling.is_empty() {
            break;
        }
        let mut restored = HashSet::new();
        for (referrer, target) in dangling {
            if restored.insert(target.clone()) {
                let [base_version, ..] = versions(&target);
                records.extend(base_version.cloned());
            }
            conflicts
                .entry(target)
                .or_insert_with_key(|id| Conflict {
                    record: Some(id.clone()),
                    ..Conflict::default()
                })
                .referrers
                .insert(referrer);
        }
    }
    for conflict in conflicts
        .values_mut()
        .filter(|conflict| !conflict.referrers.is_empty())
    {
        conflict.reasons.insert(ConflictReason::Dangling);
    }

    let (manifest, manifest_conflict) = merge_manifest(documents.map(Document::manifest));
    let mut conflicts: Vec<Conflict> = conflicts.into_values().collect();
    for conflict in &conflicts {
        let id = conflict.record.as_deref().unwrap_or_default();
        let sides = versions(id).map(|version| version.map(side_value));
        records.push(conflict.to_record(sides)?);
    }
    if let Some(conflict) = manifest_conflict {
        let sides =
            documents.map(|document| Some(Value::Object(document.manifest().fields().clone())));
        records.push(conflict.to_record(sides)?);
        conflicts.insert(0, conflict);
    }
    let document = Document::new(Manifest::new(manifest)?, records)?;
    let diagnostics = validate(&document, now);
    Ok(Merged {
        document,
        conflicts,
        diagnostics,
    })
}

/// Lists the conflicts a document read in [`Mode::Inspect`] holds.
pub fn conflicts(document: &Document) -> Result<Vec<Conflict>, ResolveError> {
    document
        .records_of(&Kind::Conflict)
        .iter()
        .map(Conflict::from_record)
        .collect()
}

/// Settles conflicts by taking one side each, keyed by conflict id. A conflict with clashing
/// fields takes the side's value for those fields only, keeping what merged cleanly; any other
/// takes the side's whole record, or deletes it when that side has none. Conflicts left out stay.
pub fn resolve(document: &Document, choices: &[(&str, Side)]) -> Result<Document, ResolveError> {
    let mut manifest = document.manifest().fields().clone();
    let mut records: HashMap<String, Record> = document
        .records()
        .iter()
        .map(|record| (record.id().to_owned(), record.clone()))
        .collect();
    for &(id, side) in choices {
        let unknown = || ResolveError::UnknownConflict(id.to_owned());
        if !id.starts_with(CONFLICT_PREFIX) {
            return Err(unknown());
        }
        let record = records.remove(id).ok_or_else(unknown)?;
        let conflict = Conflict::from_record(&record)?;
        let malformed = |problem| ResolveError::Malformed {
            id: id.to_owned(),
            problem,
        };
        let chosen = match record.field(side.name()) {
            None => None,
            Some(Value::Object(fields)) => Some(fields),
            Some(_) => return Err(malformed("a side is not an object")),
        };
        let Some(target) = conflict.record else {
            let chosen = chosen.ok_or_else(|| malformed("a manifest side is missing"))?;
            if conflict.fields.is_empty() {
                manifest = chosen.clone();
            }
            for path in &conflict.fields {
                apply_path(&mut manifest, Some(chosen), path);
            }
            continue;
        };
        let version = chosen
            .map(|fields| {
                side_record(fields, &target).ok_or_else(|| malformed("a side is not its record"))
            })
            .transpose()?;
        let resolved = match (records.remove(&target), version) {
            (Some(live), Some(version)) if !conflict.fields.is_empty() => {
                Some(apply_fields(live, &version, &conflict.fields)?)
            }
            (_, version) => version,
        };
        if let Some(record) = resolved {
            records.insert(target, record);
        }
    }
    Ok(Document::new(
        Manifest::new(manifest)?,
        records.into_values().collect(),
    )?)
}

/// `None` when the sides clash: neither kept base and they differ. A `base` of `None` means
/// there is no common ancestor, so any difference clashes.
fn three_way<'a, T: PartialEq + ?Sized>(
    base: Option<Option<&'a T>>,
    ours: Option<&'a T>,
    theirs: Option<&'a T>,
) -> Option<Option<&'a T>> {
    match base {
        _ if ours == theirs => Some(ours),
        Some(base) if theirs == base => Some(ours),
        Some(base) if ours == base => Some(theirs),
        _ => None,
    }
}

fn merge_record(
    base: Option<&Record>,
    ours: Option<&Record>,
    theirs: Option<&Record>,
) -> Result<(Option<Record>, Option<Conflict>), Reason> {
    if let Some(record) = three_way(Some(base), ours, theirs) {
        return Ok((record.cloned(), None));
    }
    let (Some(o), Some(t)) = (ours, theirs) else {
        let edited = ours.or(theirs);
        let id = edited.or(base).map(Record::id).unwrap_or_default();
        return Ok((
            edited.cloned(),
            Some(Conflict::new(id, ConflictReason::DeleteEdit)),
        ));
    };
    if o.kind().is_schema() && same_declaration(o, t) {
        let chosen = if o.to_json() >= t.to_json() { o } else { t };
        return Ok((Some(chosen.clone()), None));
    }
    let mut clashes = BTreeSet::new();
    let kind = match three_way(base.map(|b| Some(b.kind())), Some(o.kind()), Some(t.kind())) {
        Some(Some(kind)) => kind,
        _ => {
            clashes.insert(vec![KIND_FIELD.to_owned()]);
            base.map_or_else(|| o.kind().min(t.kind()), Record::kind)
        }
    };
    let ancestor = base.map(Record::fields);
    let mut fields = merge_fields(
        ancestor,
        o.fields(),
        t.fields(),
        &|name| kind.is_set_field(name),
        &STAMP_FIELDS,
        &mut Vec::new(),
        &mut clashes,
    );
    merge_stamp(ancestor, o.fields(), t.fields(), &mut fields, &mut clashes);
    let record = Record::new(kind.clone(), o.id(), fields)?;
    let reason = match base {
        Some(_) => ConflictReason::EditEdit,
        None => ConflictReason::AddAdd,
    };
    let conflict = (!clashes.is_empty()).then(|| Conflict {
        fields: clashes,
        ..Conflict::new(o.id(), reason)
    });
    Ok((Some(record), conflict))
}

/// `is_set` says which top-level fields are sets, and `skip` which fields the caller merges
/// itself; nested objects have neither.
fn merge_fields(
    base: Option<&Fields>,
    ours: &Fields,
    theirs: &Fields,
    is_set: &dyn Fn(&str) -> bool,
    skip: &[&str],
    path: &mut Vec<String>,
    clashes: &mut BTreeSet<Vec<String>>,
) -> Fields {
    let keys: BTreeSet<&String> = base
        .into_iter()
        .flat_map(Fields::keys)
        .chain(ours.keys())
        .chain(theirs.keys())
        .filter(|key| !skip.contains(&key.as_str()))
        .collect();
    let mut merged = Fields::new();
    for key in keys {
        let b = base.map(|fields| fields.get(key));
        let (o, t) = (ours.get(key), theirs.get(key));
        path.push(key.clone());
        let value = match three_way(b, o, t) {
            Some(value) => value.cloned(),
            None => merge_clash(b, o, t, is_set(key), path, clashes),
        };
        path.pop();
        if let Some(value) = value {
            merged.insert(key.clone(), value);
        }
    }
    merged
}

/// Both sides changed one value: objects merge key by key, sets by member, and anything else
/// clashes and keeps its base value.
fn merge_clash(
    base: Option<Option<&Value>>,
    ours: Option<&Value>,
    theirs: Option<&Value>,
    is_set: bool,
    path: &mut Vec<String>,
    clashes: &mut BTreeSet<Vec<String>>,
) -> Option<Value> {
    let empty = Fields::new();
    let nested_base = match base {
        None => Some(None),
        Some(None) => Some(Some(&empty)),
        Some(Some(Value::Object(fields))) => Some(Some(fields)),
        Some(Some(_)) => None,
    };
    if let (Some(Value::Object(left)), Some(Value::Object(right)), Some(nested_base)) =
        (ours, theirs, nested_base)
    {
        let merged = merge_fields(nested_base, left, right, &|_| false, &[], path, clashes);
        return Some(Value::Object(merged));
    }
    if is_set
        && let Some(base) = base
        && let (Some(base), Some(left), Some(right)) =
            (members(base), members(ours), members(theirs))
    {
        let removed = |member: &Value| {
            base.contains(member) && !(left.contains(member) && right.contains(member))
        };
        let mut items: Vec<Value> = left
            .iter()
            .chain(right)
            .filter(|member| !removed(member))
            .cloned()
            .collect();
        items.sort_by(compare_set_items);
        items.dedup();
        if path.as_slice() != [field::PRESETS] || !pins_one_preset_twice(&items) {
            return Some(Value::Array(items));
        }
    }
    clashes.insert(path.clone());
    base.flatten().cloned()
}

/// Whether merged preset pins name one preset at two versions.
fn pins_one_preset_twice(pins: &[Value]) -> bool {
    let mut ids = HashSet::with_capacity(pins.len());
    pins.iter().any(|pin| match pin {
        Value::Object(pin) => !ids.insert(pin.get(field::ID).and_then(Value::as_str)),
        _ => false,
    })
}

/// The receipt merges as one value, so a merge never pairs one side's `recorded_at` with the
/// other's `recorded_by`. On a clash every receipt field any side holds is listed, so resolving
/// takes one side's receipt whole.
fn merge_stamp(
    base: Option<&Fields>,
    ours: &Fields,
    theirs: &Fields,
    merged: &mut Fields,
    clashes: &mut BTreeSet<Vec<String>>,
) {
    let stamp = |fields: &Fields| STAMP_FIELDS.map(|name| fields.get(name).cloned());
    let sides = [base.map(stamp), Some(stamp(ours)), Some(stamp(theirs))];
    let chosen = match three_way(
        Some(sides[0].as_ref()),
        sides[1].as_ref(),
        sides[2].as_ref(),
    ) {
        Some(chosen) => chosen,
        None => {
            for (index, name) in STAMP_FIELDS.iter().enumerate() {
                if sides.iter().flatten().any(|stamp| stamp[index].is_some()) {
                    clashes.insert(vec![(*name).to_owned()]);
                }
            }
            sides[0].as_ref()
        }
    };
    for (name, value) in STAMP_FIELDS.iter().zip(chosen.into_iter().flatten()) {
        if let Some(value) = value {
            merged.insert((*name).to_owned(), value.clone());
        }
    }
}

fn merge_manifest(manifests: [&Manifest; 3]) -> (Fields, Option<Conflict>) {
    let [base, ours, theirs] = manifests.map(Manifest::fields);
    let mut clashes = BTreeSet::new();
    let is_set = |name: &str| MANIFEST_SET_FIELDS.contains(&name) || name == field::PRESETS;
    let mut merged = merge_fields(
        Some(base),
        ours,
        theirs,
        &is_set,
        &[],
        &mut Vec::new(),
        &mut clashes,
    );
    let mut reasons = BTreeSet::new();
    let [base_id, ours_id, theirs_id] = manifests.map(|manifest| manifest.field(field::ID));
    if ours_id != theirs_id {
        reasons.insert(ConflictReason::ManifestId);
        clashes.insert(vec![field::ID.to_owned()]);
        match base_id {
            Some(id) => merged.insert(field::ID.to_owned(), id.clone()),
            None => merged.remove(field::ID),
        };
    }
    if clashes.iter().any(|path| path.as_slice() != [field::ID]) {
        reasons.insert(ConflictReason::EditEdit);
    }
    let conflict = (!reasons.is_empty()).then(|| Conflict {
        reasons,
        fields: clashes,
        ..Conflict::default()
    });
    (merged, conflict)
}

/// A record as a conflict record holds it: its fields with `kind` and `id`.
fn side_value(record: &Record) -> Value {
    let mut fields = record.fields().clone();
    fields.insert(
        KIND_FIELD.to_owned(),
        Value::String(record.kind().name().to_owned()),
    );
    fields.insert(field::ID.to_owned(), Value::String(record.id().to_owned()));
    Value::Object(fields)
}

fn side_record(fields: &Fields, id: &str) -> Option<Record> {
    let mut fields = fields.clone();
    let kind = match fields.remove(KIND_FIELD) {
        Some(Value::String(kind)) => Kind::from_name(&kind).ok()?,
        _ => return None,
    };
    match fields.remove(field::ID) {
        Some(Value::String(own)) if own == id && kind != Kind::Conflict => {
            Record::new(kind, own, fields).ok()
        }
        _ => None,
    }
}

fn apply_fields(
    live: Record,
    side: &Record,
    paths: &BTreeSet<Vec<String>>,
) -> Result<Record, Reason> {
    let is_kind = |path: &Vec<String>| path.as_slice() == [KIND_FIELD];
    let kind = if paths.iter().any(is_kind) {
        side.kind()
    } else {
        live.kind()
    }
    .clone();
    let id = live.id().to_owned();
    let mut fields = live.into_fields();
    for path in paths.iter().filter(|path| !is_kind(path)) {
        apply_path(&mut fields, Some(side.fields()), path);
    }
    Record::new(kind, id, fields)
}

/// Sets the value at `path` to the side's, removing it, and any object left empty that the side
/// lacks, when the side has none.
fn apply_path(target: &mut Fields, side: Option<&Fields>, path: &[String]) {
    let Some((key, rest)) = path.split_first() else {
        return;
    };
    let chosen = side.and_then(|fields| fields.get(key));
    if rest.is_empty() {
        match chosen {
            Some(value) => target.insert(key.clone(), value.clone()),
            None => target.remove(key),
        };
        return;
    }
    let nested_side = match chosen {
        Some(Value::Object(fields)) => Some(fields),
        _ => None,
    };
    let nested = target
        .entry(key.clone())
        .or_insert_with(|| Value::Object(Fields::new()));
    if !matches!(nested, Value::Object(_)) {
        *nested = Value::Object(Fields::new());
    }
    let Value::Object(nested) = nested else {
        return;
    };
    apply_path(nested, nested_side, rest);
    if nested.is_empty() && nested_side.is_none() {
        target.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::json;
    use crate::validate::Code;

    const BASE: &str = concat!(
        "{\"cgraph\":0,\"id\":\"g_1\",\"title\":\"Deps\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:x/Lib\",\"label\":\"Library\"}\n",
        "{\"kind\":\"link_type\",\"id\":\"lt:x/cites\",\"label\":\"cites\"}\n",
        "{\"kind\":\"link_type\",\"id\":\"lt:x/depends_on\",\"label\":\"depends on\"}\n",
        "{\"kind\":\"prop\",\"id\":\"p:x/stars\",\"datatype\":\"integer\",\"label\":\"stars\"}\n",
        "{\"kind\":\"source\",\"id\":\"s_1\",\"title\":\"Report\",\"url\":\"https://example.org/report\"}\n",
        "{\"kind\":\"source\",\"id\":\"s_spare\",\"title\":\"Uncited report\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_1\",\"label\":\"serde\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_2\",\"label\":\"serde_json\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_3\",\"label\":\"tokio\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_4\",\"label\":\"mio\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_5\",\"label\":\"smol\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_6\",\"label\":\"async-io\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_7\",\"label\":\"ratatui\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_8\",\"label\":\"crossterm\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_9\",\"label\":\"jiff\",\"types\":[\"t:x/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_s\",\"label\":\"Stamped\",\"recorded_at\":\"2026-01-01T00:00:00Z\",\"recorded_by\":\"user\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_1\",\"from\":\"o_2\",\"to\":\"o_1\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_2\",\"from\":\"o_3\",\"to\":\"o_4\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_3\",\"claims\":[\"c_1\"],\"from\":\"o_5\",\"to\":\"o_6\",\"type\":\"lt:x/cites\"}\n",
        "{\"kind\":\"link\",\"id\":\"l_4\",\"from\":\"o_7\",\"to\":\"o_8\",\"type\":\"lt:x/depends_on\"}\n",
        "{\"kind\":\"claim\",\"id\":\"c_1\",\"object\":\"o_6\",\"predicate\":\"lt:x/cites\",\"source\":\"s_1\",\"status\":\"accepted\",\"subject\":\"o_5\"}\n",
    );
    const NOW: &str = "2026-06-03T00:00:00Z";
    const LATER: &str = "2026-06-01T12:00:00Z";
    const LATEST: &str = "2026-06-02T08:30:00Z";
    const CASCADE_FIELDS: [&str; 7] = [
        "from",
        "to",
        "subject",
        "object",
        "source",
        "supersedes",
        "target",
    ];
    const SET_REFERENCE_FIELDS: [&str; 2] = ["claims", "targets"];

    /// A document being edited the way an editor would.
    #[derive(Clone)]
    struct Draft {
        manifest: Fields,
        records: BTreeMap<String, Record>,
    }

    impl Draft {
        fn base() -> Self {
            let document = Document::parse(BASE.as_bytes()).unwrap().document;
            Self {
                manifest: document.manifest().fields().clone(),
                records: document
                    .records()
                    .iter()
                    .map(|record| (record.id().to_owned(), record.clone()))
                    .collect(),
            }
        }

        fn document(&self) -> Document {
            let manifest = Manifest::new(self.manifest.clone()).unwrap();
            Document::new(manifest, self.records.values().cloned().collect()).unwrap()
        }

        fn edit(&mut self, id: &str, change: impl FnOnce(&mut Fields)) {
            let record = self.records.remove(id).unwrap();
            let kind = record.kind().clone();
            let mut fields = record.into_fields();
            change(&mut fields);
            self.records
                .insert(id.to_owned(), Record::new(kind, id, fields).unwrap());
        }

        fn set(&mut self, id: &str, field: &str, value: &str) {
            self.edit(id, |fields| {
                fields.insert(field.to_owned(), json(value));
            });
        }

        fn push(&mut self, id: &str, field: &str, member: &str) {
            self.edit(id, |fields| {
                let members = fields
                    .entry(field.to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(members) = members {
                    members.push(Value::String(member.to_owned()));
                }
            });
        }

        fn put(&mut self, line: &str) {
            let Value::Object(fields) = json(line) else {
                panic!("not a record: {line}");
            };
            let record = Record::from_line(fields).unwrap();
            self.records.insert(record.id().to_owned(), record);
        }

        fn stamp(&mut self, id: &str, at: &str, by: &str) {
            self.set(id, "recorded_at", &format!("\"{at}\""));
            self.set(id, "recorded_by", &format!("\"{by}\""));
        }

        fn pin(&mut self, preset: &str, version: &str) {
            let pin = json(&format!(r#"{{"id":"{preset}","version":"{version}"}}"#));
            let pins = self
                .manifest
                .entry(field::PRESETS.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(pins) = pins {
                pins.push(pin);
            }
        }

        /// Deletes a record and whatever points at it.
        fn delete(&mut self, id: &str) {
            let mut removed = HashSet::from([id.to_owned()]);
            loop {
                let before = removed.len();
                for record in self.records.values() {
                    let names = |field| {
                        record
                            .str_field(field)
                            .is_some_and(|target| removed.contains(target))
                    };
                    if CASCADE_FIELDS.into_iter().any(names) {
                        removed.insert(record.id().to_owned());
                    }
                }
                if removed.len() == before {
                    break;
                }
            }
            self.records.retain(|id, _| !removed.contains(id));
            let ids: Vec<String> = self.records.keys().cloned().collect();
            for id in ids {
                self.edit(&id, |fields| {
                    for field in SET_REFERENCE_FIELDS {
                        if let Some(Value::Array(members)) = fields.get_mut(field) {
                            members.retain(|member| {
                                member
                                    .as_str()
                                    .is_none_or(|target| !removed.contains(target))
                            });
                        }
                    }
                });
            }
        }
    }

    fn json(text: &str) -> Value {
        json::parse(text).unwrap()
    }

    fn now() -> Instant {
        Instant::parse(NOW).unwrap()
    }

    fn merged(ours: &Draft, theirs: &Draft) -> Merged {
        let base = Draft::base().document();
        merge(&base, &ours.document(), &theirs.document(), now()).unwrap()
    }

    fn edited(change: impl FnOnce(&mut Draft)) -> Draft {
        let mut draft = Draft::base();
        change(&mut draft);
        draft
    }

    fn descriptions(merged: &Merged) -> Vec<String> {
        merged.conflicts.iter().map(ToString::to_string).collect()
    }

    /// The document with `ours` and `theirs` swapped in every conflict record.
    fn swap_sides(document: &Document) -> Document {
        let records = document.records().iter().map(|record| {
            if *record.kind() != Kind::Conflict {
                return record.clone();
            }
            let mut fields = record.fields().clone();
            let ours = fields.remove(Side::Ours.name());
            let theirs = fields.remove(Side::Theirs.name());
            fields.extend(ours.map(|ours| (Side::Theirs.name().to_owned(), ours)));
            fields.extend(theirs.map(|theirs| (Side::Ours.name().to_owned(), theirs)));
            Record::new(Kind::Conflict, record.id(), fields).unwrap()
        });
        Document::new(document.manifest().clone(), records.collect()).unwrap()
    }

    /// Every record version a side changed or added survives, as the merged record or inside a
    /// conflict record.
    fn nothing_lost(merged: &Document, [base, ours, theirs]: [&Document; 3]) -> bool {
        let unchanged: HashSet<String> = base.records().iter().map(Record::to_json).collect();
        let kept: HashSet<String> = merged.records().iter().map(Record::to_json).collect();
        let held: Vec<&Value> = merged
            .records_of(&Kind::Conflict)
            .iter()
            .flat_map(|conflict| [Side::Ours, Side::Theirs].map(|side| conflict.field(side.name())))
            .flatten()
            .collect();
        [ours, theirs]
            .iter()
            .flat_map(|side| side.records())
            .filter(|record| !unchanged.contains(&record.to_json()))
            .all(|record| kept.contains(&record.to_json()) || held.contains(&&side_value(record)))
    }

    #[test_case(|d| d.set("o_1", "status", r#""disputed""#), |d| d.set("o_1", "aliases", r#"["Alias"]"#), &[] ; "fields_same_object")]
    #[test_case(|d| d.set("o_2", "label", r#""Renamed""#), |d| d.set("o_2", "props", r#"{"p:x/stars":4242}"#), &[] ; "label_vs_property")]
    #[test_case(|d| d.set("o_1", "label", r#""Far A""#), |d| d.set("o_9", "label", r#""Far B""#), &[] ; "different_objects")]
    #[test_case(|d| d.set("o_3", "label", r#""Near A""#), |d| d.set("o_4", "label", r#""Near B""#), &[] ; "adjacent_objects")]
    #[test_case(|d| d.set("o_8", "label", r#""Ours""#), |d| d.set("o_8", "label", r#""Theirs""#), &["edit/edit o_8 fields [label]"] ; "same_field_differently")]
    #[test_case(|d| d.delete("o_7"), |d| d.set("o_7", "label", r#""Edited""#), &["delete/edit o_7"] ; "delete_vs_edit")]
    #[test_case(|d| d.delete("o_9"), |d| d.put(r#"{"kind":"link","id":"l_9","from":"o_3","to":"o_9","type":"lt:x/depends_on"}"#), &["dangling o_9 still named by [l_9]"] ; "delete_vs_new_link")]
    #[test_case(|d| d.put(r#"{"kind":"object","id":"o_new","label":"Shared"}"#), |d| d.put(r#"{"kind":"object","id":"o_new","label":"Shared"}"#), &[] ; "both_add_identical")]
    #[test_case(|d| d.put(r#"{"kind":"object","id":"o_new","label":"Mine"}"#), |d| d.put(r#"{"kind":"object","id":"o_new","label":"Yours"}"#), &["add/add o_new fields [label]"] ; "both_add_same_id_differently")]
    #[test_case(|d| d.put(r#"{"kind":"object","id":"o_new","label":"Same"}"#), |d| d.put(r#"{"kind":"object","id":"o_new","aliases":["Other"],"label":"Same"}"#), &["add/add o_new fields [aliases]"] ; "both_add_same_id_with_disjoint_fields")]
    #[test_case(|d| d.put(r#"{"kind":"object","id":"o_a","label":"Appended A"}"#), |d| d.put(r#"{"kind":"object","id":"o_b","label":"Appended B"}"#), &[] ; "concurrent_appends")]
    #[test_case(|d| d.set("l_2", "to", r#""o_5""#), |d| d.set("l_2", "from", r#""o_6""#), &[] ; "link_endpoint_edits")]
    #[test_case(|d| { d.put(r#"{"kind":"claim","id":"c_2","object":"o_6","predicate":"lt:x/cites","source":"s_1","subject":"o_5"}"#); d.push("l_3", "claims", "c_2") }, |d| { d.put(r#"{"kind":"claim","id":"c_3","object":"o_6","predicate":"lt:x/cites","source":"s_1","subject":"o_5"}"#); d.push("l_3", "claims", "c_3") }, &[] ; "concurrent_claims")]
    #[test_case(|d| d.set("l_3", "claims", r#"["c_a"]"#), |d| d.push("l_3", "claims", "c_b"), &[] ; "set_member_removed_and_added")]
    #[test_case(|d| d.set("l_1", "to", r#""o_9""#), |d| d.delete("o_9"), &["dangling o_9 still named by [l_1]"] ; "retarget_vs_delete")]
    #[test_case(|d| { d.stamp("o_s", LATEST, "agent:scout"); d.set("o_s", "label", r#""Restamped""#) }, |d| { d.set("o_s", "status", r#""disputed""#); d.put(&format!(r#"{{"kind":"claim","id":"c_7","object":"o_2","predicate":"lt:x/cites","recorded_at":"{LATER}","recorded_by":"session:s_1","source":"s_1","subject":"o_1"}}"#)) }, &[] ; "stamps_preserved")]
    #[test_case(|d| d.stamp("o_s", LATEST, "user"), |d| d.stamp("o_s", LATER, "user"), &["edit/edit o_s fields [recorded_at, recorded_by]"] ; "receipts_clash_whole")]
    #[test_case(|d| d.put(&format!(r#"{{"kind":"review","id":"r_8","recorded_at":"{LATER}","recorded_by":"user","status":"accepted","target":"l_2"}}"#)), |d| d.put(&format!(r#"{{"kind":"review","id":"r_9","recorded_at":"{LATER}","recorded_by":"agent:scout","status":"disputed","target":"l_2"}}"#)), &[] ; "reviews_on_both_sides")]
    #[test_case(|d| d.delete("s_spare"), |d| d.set("l_4", "evidence", r#"[{"selector":{"exact":"as the report shows"},"source":"s_spare"}]"#), &["dangling s_spare still named by [l_4]"] ; "delete_evidence_source")]
    #[test_case(|d| d.manifest.insert("id".into(), json(r#""g_forked""#)).map_or((), drop), |d| d.set("o_5", "label", r#""Unrelated""#), &["manifest-id manifest fields [id]"] ; "manifest_id_mismatch")]
    #[test_case(|d| d.pin("blank", "0.1.0"), |d| d.pin("software", "0.1.0"), &[] ; "different_presets_pinned")]
    #[test_case(|d| d.pin("research", "0.1.0"), |d| d.pin("research", "0.2.0"), &["edit/edit manifest fields [presets]"] ; "one_preset_at_two_versions")]
    #[test_case(|d| d.put(&format!(r#"{{"kind":"type","id":"t:x/Org","label":"Org","recorded_at":"{LATER}","recorded_by":"user"}}"#)), |d| d.put(&format!(r#"{{"kind":"type","id":"t:x/Org","label":"Org","recorded_at":"{LATEST}","recorded_by":"agent:scout"}}"#)), &[] ; "schema_added_alike_on_both_sides")]
    #[test_case(|d| d.put(r#"{"kind":"type","id":"t:x/Org","label":"Org"}"#), |d| d.put(r#"{"kind":"type","id":"t:x/Org","label":"Company"}"#), &["add/add t:x/Org fields [label]"] ; "schema_collision")]
    fn races_merge_alike_in_both_directions(
        ours_edit: fn(&mut Draft),
        theirs_edit: fn(&mut Draft),
        expected: &[&str],
    ) {
        let (ours, theirs) = (edited(ours_edit), edited(theirs_edit));
        let forward = merged(&ours, &theirs);
        let backward = merged(&theirs, &ours);
        assert_eq!(descriptions(&forward), expected);
        assert_eq!(forward.conflicts, backward.conflicts);
        let bytes = forward.document.to_canonical();
        assert_eq!(
            String::from_utf8(swap_sides(&backward.document).to_canonical()).unwrap(),
            String::from_utf8(bytes.clone()).unwrap()
        );
        if expected.is_empty() {
            let mut sequential = ours.clone();
            theirs_edit(&mut sequential);
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                String::from_utf8(sequential.document().to_canonical()).unwrap()
            );
            return;
        }
        let inspected = Document::parse_with(&bytes, Mode::Inspect)
            .unwrap()
            .document;
        assert_eq!(inspected.to_canonical(), bytes);
        assert_eq!(conflicts(&inspected), Ok(forward.conflicts.clone()));
        assert!(Document::parse(&bytes).is_err());
        let sides = [
            &Draft::base().document(),
            &ours.document(),
            &theirs.document(),
        ];
        assert!(nothing_lost(&inspected, sides));
        let unresolved = forward
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == Code::UnresolvedConflict);
        assert_eq!(unresolved.count(), forward.conflicts.len());
    }

    #[test]
    fn conflict_records_carry_every_side() {
        let ours = edited(|d| d.set("o_8", "label", r#""Ours""#));
        let theirs = edited(|d| d.set("o_8", "label", r#""Theirs""#));
        let conflict = merged(&ours, &theirs).document.records()[0].to_json();
        assert_eq!(
            conflict,
            concat!(
                "{\"kind\":\"conflict\",\"id\":\"!o_8\",",
                "\"base\":{\"id\":\"o_8\",\"kind\":\"object\",\"label\":\"crossterm\",\"types\":[\"t:x/Lib\"]},",
                "\"fields\":[[\"label\"]],",
                "\"ours\":{\"id\":\"o_8\",\"kind\":\"object\",\"label\":\"Ours\",\"types\":[\"t:x/Lib\"]},",
                "\"reasons\":[\"edit/edit\"],\"record\":\"o_8\",",
                "\"theirs\":{\"id\":\"o_8\",\"kind\":\"object\",\"label\":\"Theirs\",\"types\":[\"t:x/Lib\"]}}"
            )
        );
    }

    #[test_case(Side::Ours, r#"{"kind":"object","id":"o_8","aliases":["Cross"],"label":"Ours","status":"disputed","types":["t:x/Lib"]}"# ; "ours")]
    #[test_case(Side::Theirs, r#"{"kind":"object","id":"o_8","aliases":["Cross"],"label":"Theirs","status":"disputed","types":["t:x/Lib"]}"# ; "theirs")]
    #[test_case(Side::Base, r#"{"kind":"object","id":"o_8","aliases":["Cross"],"label":"crossterm","status":"disputed","types":["t:x/Lib"]}"# ; "base")]
    fn resolving_a_field_clash_keeps_the_clean_edits(side: Side, expected: &str) {
        let ours = edited(|d| {
            d.set("o_8", "label", r#""Ours""#);
            d.set("o_8", "status", r#""disputed""#);
        });
        let theirs = edited(|d| {
            d.set("o_8", "label", r#""Theirs""#);
            d.set("o_8", "aliases", r#"["Cross"]"#);
        });
        let resolved = resolve(&merged(&ours, &theirs).document, &[("!o_8", side)]).unwrap();
        let bytes = resolved.to_canonical();
        let document = Document::parse(&bytes).unwrap().document;
        let record = document
            .records()
            .iter()
            .find(|record| record.id() == "o_8")
            .unwrap();
        assert_eq!(record.to_json(), expected);
    }

    #[test_case(Side::Ours, None ; "the deleting side")]
    #[test_case(Side::Theirs, Some("Edited") ; "the editing side")]
    fn resolving_delete_against_edit_takes_the_whole_side(side: Side, label: Option<&str>) {
        let ours = edited(|d| d.delete("o_7"));
        let theirs = edited(|d| d.set("o_7", "label", r#""Edited""#));
        let resolved = resolve(&merged(&ours, &theirs).document, &[("!o_7", side)]).unwrap();
        let record = resolved
            .records()
            .iter()
            .find(|record| record.id() == "o_7");
        assert_eq!(record.and_then(|record| record.str_field("label")), label);
        assert!(resolved.records_of(&Kind::Conflict).is_empty());
    }

    #[test]
    fn resolving_a_receipt_clash_takes_one_receipt_whole() {
        let ours = edited(|d| d.stamp("o_s", LATEST, "agent:scout"));
        let theirs = edited(|d| d.stamp("o_s", LATER, "user"));
        let resolved =
            resolve(&merged(&ours, &theirs).document, &[("!o_s", Side::Theirs)]).unwrap();
        let record = resolved
            .records()
            .iter()
            .find(|record| record.id() == "o_s")
            .unwrap();
        assert_eq!(
            (
                record.str_field("recorded_at"),
                record.str_field("recorded_by")
            ),
            (Some(LATER), Some("user"))
        );
    }

    #[test]
    fn resolving_the_manifest_and_leaving_other_conflicts() {
        let ours = edited(|d| {
            d.manifest.insert("id".into(), json(r#""g_ours""#));
            d.set("o_8", "label", r#""Ours""#);
        });
        let theirs = edited(|d| d.set("o_8", "label", r#""Theirs""#));
        let resolved = resolve(&merged(&ours, &theirs).document, &[("!", Side::Ours)]).unwrap();
        assert_eq!(resolved.manifest().id(), Some("g_ours"));
        let left: Vec<String> = conflicts(&resolved)
            .unwrap()
            .iter()
            .map(Conflict::id)
            .collect();
        assert_eq!(left, ["!o_8"]);
    }

    #[test_case("o_8" ; "a record id")]
    #[test_case("!o_1" ; "an id with no conflict")]
    fn resolving_needs_a_conflict_id(id: &str) {
        let ours = edited(|d| d.set("o_8", "label", r#""Ours""#));
        let theirs = edited(|d| d.set("o_8", "label", r#""Theirs""#));
        assert_eq!(
            resolve(&merged(&ours, &theirs).document, &[(id, Side::Ours)]),
            Err(ResolveError::UnknownConflict(id.to_owned()))
        );
    }

    #[test]
    fn the_merged_document_is_validated_against_the_merged_schema() {
        let ours = edited(|d| {
            d.records.remove("lt:x/depends_on");
            d.put(r#"{"kind":"prop","id":"lt:x/depends_on","datatype":"string"}"#);
        });
        let theirs = edited(|d| d.set("o_2", "label", r#""json""#));
        let merged = merged(&ours, &theirs);
        assert_eq!(merged.conflicts, []);
        let wrong: Vec<&str> = merged
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == Code::WrongKind)
            .filter_map(|diagnostic| diagnostic.record.as_deref())
            .collect();
        assert_eq!(wrong, ["l_1", "l_2", "l_4"]);
    }

    #[test]
    fn merge_bytes_writes_canonical_conflicts() {
        let [base, ours, theirs] = [
            Draft::base(),
            edited(|d| d.set("o_8", "label", r#""Ours""#)),
            edited(|d| d.set("o_8", "label", r#""Theirs""#)),
        ]
        .map(|draft| draft.document().to_canonical());
        let outcome = merge_bytes(&base, &ours, &theirs).unwrap();
        let inspected = Document::parse_with(&outcome.bytes, Mode::Inspect)
            .unwrap()
            .document;
        assert_eq!(inspected.to_canonical(), outcome.bytes);
        assert_eq!(conflicts(&inspected), Ok(outcome.conflicts));
        assert_eq!(
            merge_bytes(&base, &outcome.bytes, &theirs).map(|outcome| outcome.bytes),
            Err(MergeError::Parse {
                side: Side::Ours,
                error: ParseError::Lines(vec![crate::error::LineError {
                    line: 2,
                    column: 1,
                    id: Some("!o_8".into()),
                    reason: Reason::UnresolvedConflict,
                }]),
            })
        );
    }

    #[test]
    fn documents_holding_conflicts_are_refused() {
        let ours = edited(|d| d.set("o_8", "label", r#""Ours""#));
        let theirs = edited(|d| d.set("o_8", "label", r#""Theirs""#));
        let conflicted = merged(&ours, &theirs).document;
        let base = Draft::base().document();
        assert_eq!(
            merge(&base, &base, &conflicted, now()).map(|merged| merged.conflicts),
            Err(MergeError::Unresolved(Side::Theirs))
        );
    }
}
