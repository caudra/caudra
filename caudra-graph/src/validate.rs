//! The open-world validator (SPEC-v1 decision 4, the catalogue in the S4 MODEL.md).
//!
//! Unknown kinds, types, link types and props warn, so an agent can record a relation before
//! the schema catches up. Broken ids, dangling instance references, wrong shapes, bad values,
//! cycles where a relation must be acyclic and bad receipts are errors. The schema is the
//! document's own, completed by its pinned presets.

mod code;
mod cycle;
mod schema;

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::document::Document;
use crate::field;
use crate::presets::{self, Pin, Preset};
use crate::record::{Kind, Record};
use crate::temporal::{ClaimState, Instant, Status, Timeline, View, interval, stamp};
use crate::value::{Datatype, Fields, Tag, Value};
pub use code::{Code, Diagnostic, Severity};
use cycle::{Edge, cycles};
use schema::Schema;

const LINK_TYPE_PREFIX: &str = "lt:";
const ID_PUNCTUATION: &[u8] = b"_.+-";
const URL_SCHEMES: [&str; 2] = ["https://", "http://"];
const USER_WRITER: &str = "user";
const WRITER_KINDS: [&str; 3] = ["session", "agent", "import"];
const CONFIDENCE_LEVELS: [&str; 3] = ["unverified", "plausible", "supported"];
const CONFIDENCE_BASES: [&str; 6] = [
    "user",
    "source",
    "inferred",
    "tool",
    "consensus",
    "reviewed",
];
pub(crate) const STAMP_FIELDS: [&str; 3] = [field::BATCH, field::RECORDED_AT, field::RECORDED_BY];
const TIME_FIELDS: [&str; 5] = [
    field::VALID_FROM,
    field::VALID_TO,
    field::PUBLISHED_AT,
    field::RETRIEVED_AT,
    field::OBSERVED_AT,
];
const SELECTOR_TEXTS: [&str; 3] = [field::PREFIX, field::SUFFIX, field::ANCHOR];

/// The datatypes a `prop` may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PropType {
    String,
    Text,
    Number,
    Integer,
    Boolean,
    Url,
    Json,
    Literal(Datatype),
}

impl PropType {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "string" => Self::String,
            "text" => Self::Text,
            "number" => Self::Number,
            "integer" => Self::Integer,
            "boolean" => Self::Boolean,
            "url" => Self::Url,
            "json" => Self::Json,
            "date" => Self::Literal(Datatype::Date),
            "datetime" => Self::Literal(Datatype::DateTime),
            "decimal" => Self::Literal(Datatype::Decimal),
            "duration" => Self::Literal(Datatype::Duration),
            _ => return None,
        })
    }

    fn accepts(self, value: &Value) -> bool {
        match (self, value) {
            (Self::Json, _)
            | (Self::String | Self::Text, Value::String(_))
            | (Self::Number, Value::Int(_) | Value::Float(_))
            | (Self::Integer, Value::Int(_))
            | (Self::Boolean, Value::Bool(_)) => true,
            (Self::Url, Value::String(url)) => is_url(url),
            (Self::Text, Value::Literal(literal)) => matches!(literal.tag(), Tag::Language(_)),
            (Self::Literal(datatype), Value::Literal(literal)) => {
                *literal.tag() == Tag::Type(datatype)
            }
            _ => false,
        }
    }
}

/// Checks a document against its schema and pinned presets. `now` is the time the current
/// object `props` are compared with property claims at.
pub fn validate(document: &Document, now: Instant) -> Vec<Diagnostic> {
    let pins = presets::pins(document.manifest());
    let pinned: Vec<&Document> = pins
        .iter()
        .flatten()
        .filter_map(|pin| pin.preset.map(Preset::document))
        .collect();
    let mut check = Check {
        document,
        timeline: Timeline::new(document),
        schema: Schema::new(document, &pinned),
        namespaces: None,
        diagnostics: Vec::new(),
    };
    let blocking = check.manifest(pins);
    for record in document.records() {
        check.record(record);
    }
    check.receipts();
    check.prop_claims(now);
    check.cycles();
    let mut diagnostics = check.diagnostics;
    for diagnostic in &mut diagnostics {
        diagnostic.blocking =
            diagnostic.severity == Severity::Error || blocking.contains(&diagnostic.code);
    }
    diagnostics.sort_by(|left, right| left.record.cmp(&right.record));
    diagnostics
}

struct Check<'a> {
    document: &'a Document,
    timeline: Timeline<'a>,
    schema: Schema<'a>,
    namespaces: Option<&'a Fields>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Check<'a> {
    fn push(&mut self, code: Code, record: Option<&str>, name: &str, message: String) {
        self.diagnostics.push(Diagnostic {
            code,
            severity: code.severity(),
            blocking: false,
            record: record.map(str::to_owned),
            field: name.to_owned(),
            message,
        });
    }

    fn report(&mut self, code: Code, record: &Record, name: &str, message: String) {
        self.push(code, Some(record.id()), name, message);
    }

    /// Checks the manifest and pins, and returns the warning codes promoted to blocking.
    fn manifest(&mut self, pins: Result<Vec<Pin<'a>>, presets::MalformedPins>) -> BTreeSet<Code> {
        let manifest = self.document.manifest();
        if manifest.id().is_none() {
            self.push(
                Code::Shape,
                None,
                field::ID,
                "the manifest needs a string id".into(),
            );
        }
        match manifest.field(field::NAMESPACES) {
            None => {}
            Some(Value::Object(namespaces)) if namespaces.values().all(is_string) => {
                self.namespaces = Some(namespaces);
            }
            Some(_) => self.push(
                Code::Shape,
                None,
                field::NAMESPACES,
                "namespaces map names to base IRI strings".into(),
            ),
        }
        let mut blocking = BTreeSet::new();
        match pins {
            Err(malformed) => self.push(Code::Shape, None, field::PRESETS, malformed.to_string()),
            Ok(pins) => {
                let mut seen = HashSet::new();
                for pin in pins {
                    if !seen.insert(pin.id) {
                        self.push(
                            Code::Pin,
                            None,
                            field::PRESETS,
                            format!("preset {} is pinned more than once", pin.id),
                        );
                    }
                    match pin.preset {
                        Some(preset) => self.preset(preset, &mut blocking),
                        None => self.push(
                            Code::UnavailablePreset,
                            None,
                            field::PRESETS,
                            format!(
                                "preset {}@{} is not in this build; the file's own schema stands in",
                                pin.id, pin.version
                            ),
                        ),
                    }
                }
            }
        }
        match manifest.field(field::BLOCKING) {
            None => {}
            Some(Value::Array(items)) => {
                for item in items {
                    match item.as_str().and_then(Code::from_name) {
                        Some(code) if code.severity() == Severity::Warning => {
                            blocking.insert(code);
                        }
                        _ => self.push(
                            Code::Policy,
                            None,
                            field::BLOCKING,
                            format!("{} is not a warning code", item.to_json()),
                        ),
                    }
                }
            }
            Some(_) => self.push(
                Code::Shape,
                None,
                field::BLOCKING,
                "blocking lists warning codes".into(),
            ),
        }
        blocking
    }

    /// A pinned preset's namespaces, its promoted warnings, and its records as materialised here.
    fn preset(&mut self, preset: &'static Preset, blocking: &mut BTreeSet<Code>) {
        let schema = preset.document();
        let owned: Vec<(&String, &Value)> = match schema.manifest().field(field::NAMESPACES) {
            Some(Value::Object(namespaces)) => namespaces.iter().collect(),
            _ => Vec::new(),
        };
        for (name, base) in &owned {
            if self.namespaces.and_then(|namespaces| namespaces.get(*name)) != Some(*base) {
                self.push(
                    Code::Namespace,
                    None,
                    field::NAMESPACES,
                    format!(
                        "namespace {name} must map to {} as preset {} declares",
                        base.to_json(),
                        preset.id()
                    ),
                );
            }
        }
        if let Some(Value::Array(codes)) = schema.manifest().field(field::BLOCKING) {
            blocking.extend(
                codes
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(Code::from_name),
            );
        }
        let mut declared = HashSet::new();
        for record in schema.records() {
            declared.insert(record.id());
            match self.timeline.record(record.id()) {
                None => self.report(
                    Code::PresetRecordMissing,
                    record,
                    field::ID,
                    format!("preset {} declares it but the file lacks it", preset.id()),
                ),
                Some(own) if !same_declaration(own, record) => self.report(
                    Code::PresetRecordChanged,
                    record,
                    field::ID,
                    format!(
                        "differs from preset {}@{}; put changes in a local namespace",
                        preset.id(),
                        preset.version()
                    ),
                ),
                Some(_) => {}
            }
        }
        for record in self.document.records() {
            let in_owned = namespace(record.id())
                .is_some_and(|ns| owned.iter().any(|(name, _)| name.as_str() == ns));
            if in_owned && !declared.contains(record.id()) {
                self.report(
                    Code::Namespace,
                    record,
                    field::ID,
                    format!(
                        "preset {} owns this namespace; put extensions in a local one",
                        preset.id()
                    ),
                );
            }
        }
    }

    fn record(&mut self, record: &'a Record) {
        match record.kind() {
            Kind::Unknown(name) => {
                self.report(
                    Code::UnknownKind,
                    record,
                    field::ID,
                    format!("this build does not know kind {name}"),
                );
                return;
            }
            Kind::Conflict => {
                self.report(
                    Code::UnresolvedConflict,
                    record,
                    field::ID,
                    "unresolved merge conflict".into(),
                );
                return;
            }
            _ => {}
        }
        self.identity(record);
        self.stamps(record);
        self.shape(record);
        match record.kind() {
            Kind::Type => {
                self.schema_refs(record, field::EXTENDS, &Kind::Type);
                self.schema_refs(record, field::PROPS, &Kind::Prop);
            }
            Kind::LinkType => {
                self.schema_refs(record, field::FROM, &Kind::Type);
                self.schema_refs(record, field::TO, &Kind::Type);
                self.schema_refs(record, field::PROPS, &Kind::Prop);
            }
            Kind::Prop => {
                if let Some(datatype) = record.str_field(field::DATATYPE)
                    && PropType::from_name(datatype).is_none()
                {
                    self.report(
                        Code::Datatype,
                        record,
                        field::DATATYPE,
                        format!("unknown datatype {datatype}"),
                    );
                }
            }
            Kind::Source => {
                if record.str_field(field::URL).is_some_and(|url| !is_url(url)) {
                    self.report(
                        Code::Datatype,
                        record,
                        field::URL,
                        "a source url is an http(s) URL".into(),
                    );
                }
            }
            Kind::Object => self.object(record),
            Kind::Link => self.link(record),
            Kind::Claim => self.claim(record),
            Kind::Review => self.review(record),
            Kind::Note => {
                for target in record.strings(field::TARGETS) {
                    self.any_ref(record, field::TARGETS, target);
                }
            }
            Kind::Conflict | Kind::Unknown(_) => {}
        }
    }

    fn identity(&mut self, record: &Record) {
        let Some((prefix, schema)) = id_prefix(record.kind()) else {
            return;
        };
        let rest = record.id().strip_prefix(prefix);
        let valid = if schema {
            rest.and_then(|rest| rest.split_once('/'))
                .is_some_and(|(ns, name)| is_token(ns) && is_token(name))
        } else {
            rest.is_some_and(is_token)
        };
        if !valid {
            let form = if schema {
                "<namespace>/<name>"
            } else {
                "<token>"
            };
            self.report(
                Code::InvalidId,
                record,
                field::ID,
                format!("a {} id is {prefix}{form}", record.kind().name()),
            );
            return;
        }
        if let Some(ns) = namespace(record.id())
            && !self
                .namespaces
                .is_some_and(|namespaces| namespaces.contains_key(ns))
        {
            self.report(
                Code::Namespace,
                record,
                field::ID,
                format!("namespace {ns} is not declared in the manifest"),
            );
        }
    }

    fn stamps(&mut self, record: &Record) {
        if record.field(field::RECORDED_SEQ).is_some() {
            self.report(
                Code::Receipt,
                record,
                field::RECORDED_SEQ,
                "receipts are ordered by (recorded_at, id); recorded_seq is not part of the format"
                    .into(),
            );
        }
        let mut missing = Vec::new();
        match record.field(field::RECORDED_AT) {
            None => missing.push(field::RECORDED_AT),
            Some(value) if value.as_str().and_then(Instant::parse_datetime).is_none() => {
                self.report(
                    Code::Receipt,
                    record,
                    field::RECORDED_AT,
                    "recorded_at is an RFC 3339 datetime with an offset".into(),
                );
            }
            Some(_) => {}
        }
        match record.field(field::RECORDED_BY) {
            None => missing.push(field::RECORDED_BY),
            Some(value) if !value.as_str().is_some_and(is_writer) => self.report(
                Code::Receipt,
                record,
                field::RECORDED_BY,
                "recorded_by is user, session:<id>, agent:<name> or import:<tool>".into(),
            ),
            Some(_) => {}
        }
        if let Some(first) = missing.first() {
            self.report(
                Code::Unstamped,
                record,
                first,
                format!("missing {}", missing.join(" and ")),
            );
        }
        if record
            .field(field::BATCH)
            .is_some_and(|batch| batch.as_str().is_none_or(|batch| batch.trim().is_empty()))
        {
            self.report(
                Code::Batch,
                record,
                field::BATCH,
                "batch is a non-empty string".into(),
            );
        }
    }

    fn shape(&mut self, record: &Record) {
        let kind = record.kind();
        if *kind != Kind::Claim {
            for name in [field::SUPERSEDES, field::CONTRADICTS] {
                if record.field(name).is_some() {
                    self.report(
                        Code::Shape,
                        record,
                        name,
                        "only claims supersede or contradict".into(),
                    );
                }
            }
        }
        if !matches!(kind, Kind::Claim | Kind::Link) {
            for name in [field::VALID_FROM, field::VALID_TO] {
                if record.field(name).is_some() {
                    self.report(
                        Code::Shape,
                        record,
                        name,
                        "valid time belongs to claims and links".into(),
                    );
                }
            }
        }
        let (required, lists) = shape_of(kind);
        for &name in required {
            if record
                .str_field(name)
                .is_none_or(|text| text.trim().is_empty())
            {
                self.report(
                    Code::Shape,
                    record,
                    name,
                    format!("a {} needs a non-empty {name} string", kind.name()),
                );
            }
        }
        for &name in lists {
            let is_list =
                |value: &Value| matches!(value, Value::Array(items) if items.iter().all(is_string));
            if record.field(name).is_some_and(|value| !is_list(value)) {
                self.report(
                    Code::Shape,
                    record,
                    name,
                    format!("{name} is an array of strings"),
                );
            }
        }
        if *kind == Kind::Note && record.strings(field::TARGETS).next().is_none() {
            self.report(
                Code::Shape,
                record,
                field::TARGETS,
                "a note targets at least one record".into(),
            );
        }
        for name in [field::MANY, field::ACYCLIC] {
            if record
                .field(name)
                .is_some_and(|value| !matches!(value, Value::Bool(_)))
            {
                self.report(Code::Shape, record, name, format!("{name} is a boolean"));
            }
        }
        if let Some(status) = record.field(field::STATUS)
            && status.as_str().and_then(Status::from_name).is_none()
        {
            self.report(
                Code::Status,
                record,
                field::STATUS,
                format!(
                    "{} is not proposed, accepted, disputed, superseded or rejected",
                    status.to_json()
                ),
            );
        }
        for name in TIME_FIELDS {
            if record
                .field(name)
                .is_some_and(|value| Instant::from_value(value).is_none())
            {
                self.report(
                    Code::Time,
                    record,
                    name,
                    format!("{name} is a date or an RFC 3339 datetime with an offset"),
                );
            }
        }
        if let (Some(from), Some(to)) = interval(record)
            && from >= to
        {
            self.report(
                Code::Time,
                record,
                field::VALID_TO,
                "valid_to must come after valid_from: the interval is half-open".into(),
            );
        }
    }

    fn object(&mut self, object: &'a Record) {
        for other in object.strings(field::SAME_AS) {
            self.instance_ref(object, field::SAME_AS, other, &Kind::Object);
        }
        match object.field(field::MERGED_INTO) {
            None => {}
            Some(Value::String(target)) => {
                self.instance_ref(object, field::MERGED_INTO, target, &Kind::Object);
            }
            Some(_) => self.report(
                Code::Shape,
                object,
                field::MERGED_INTO,
                "merged_into is one object id".into(),
            ),
        }
        self.schema_refs(object, field::TYPES, &Kind::Type);
        let allowed = self.schema.allowed_props(object.strings(field::TYPES));
        self.props(object, &allowed);
    }

    fn link(&mut self, link: &'a Record) {
        let link_type = link.str_field(field::TYPE);
        if let Some(link_type) = link_type {
            self.relation(
                link,
                (field::TYPE, link_type),
                (field::FROM, link.str_field(field::FROM)),
                (field::TO, link.str_field(field::TO)),
            );
        }
        let allowed = link_type
            .and_then(|id| self.schema.get(id))
            .map(|declared| declared.strings(field::PROPS).collect())
            .unwrap_or_default();
        self.props(link, &allowed);
        for id in link.strings(field::CLAIMS) {
            let Some(claim) = self.instance_ref(link, field::CLAIMS, id, &Kind::Claim) else {
                continue;
            };
            let same = |claim_field, link_field| {
                resolved(&self.timeline, claim.str_field(claim_field))
                    == resolved(&self.timeline, link.str_field(link_field))
            };
            let asserts = same(field::SUBJECT, field::FROM)
                && claim.str_field(field::PREDICATE) == link_type
                && same(field::OBJECT, field::TO);
            if !asserts {
                self.report(
                    Code::Support,
                    link,
                    field::CLAIMS,
                    format!("{id} does not assert this link's from, type and to"),
                );
            }
        }
        let entries = self.evidence(link);
        let latest = View::default();
        let mut claims = link.strings(field::CLAIMS).peekable();
        if claims.peek().is_none() {
            if entries == 0 && self.timeline.status(link.id(), &latest) == Some(Status::Accepted) {
                self.report(
                    Code::Evidence,
                    link,
                    field::EVIDENCE,
                    "an accepted link needs a supporting claim or inline evidence".into(),
                );
            }
            return;
        }
        if link.field(field::VALID_FROM).is_none() && link.field(field::VALID_TO).is_none() {
            return;
        }
        let mut spans: Vec<(Instant, Instant)> = claims
            .filter(|id| self.timeline.claim_state(id, &latest) == ClaimState::Active)
            .filter_map(|id| self.timeline.record(id))
            .map(span)
            .collect();
        spans.sort_unstable();
        if derived_span(&spans) != Some(span(link)) {
            self.report(
                Code::LinkValidity,
                link,
                field::VALID_FROM,
                "valid_from and valid_to differ from the validity its active claims give it".into(),
            );
        }
    }

    /// Checks a link's inline evidence and returns how many entries it has.
    fn evidence(&mut self, link: &'a Record) -> usize {
        let entries = match link.field(field::EVIDENCE) {
            None => return 0,
            Some(Value::Array(entries)) => entries,
            Some(_) => {
                self.report(
                    Code::Shape,
                    link,
                    field::EVIDENCE,
                    "evidence is an ordered array of {source, selector, note?}".into(),
                );
                return 0;
            }
        };
        for entry in entries {
            let Value::Object(entry) = entry else {
                self.report(
                    Code::Shape,
                    link,
                    field::EVIDENCE,
                    "an evidence entry is an object".into(),
                );
                continue;
            };
            match entry.get(field::SOURCE).and_then(Value::as_str) {
                Some(source) => {
                    self.instance_ref(link, field::EVIDENCE, source, &Kind::Source);
                }
                None => self.report(
                    Code::Shape,
                    link,
                    field::EVIDENCE,
                    "an evidence entry names its source".into(),
                ),
            }
            self.selector(link, field::EVIDENCE, entry.get(field::SELECTOR));
            if entry.get(field::NOTE).is_some_and(|note| !is_string(note)) {
                self.report(
                    Code::Shape,
                    link,
                    field::EVIDENCE,
                    "an evidence note is text".into(),
                );
            }
        }
        entries.len()
    }

    fn claim(&mut self, claim: &'a Record) {
        let object = claim.str_field(field::OBJECT);
        let value = claim.field(field::VALUE);
        if claim.field(field::OBJECT).is_some() == value.is_some() {
            self.report(
                Code::Shape,
                claim,
                field::VALUE,
                "a claim asserts exactly one of object and value".into(),
            );
        }
        let subject = claim.str_field(field::SUBJECT);
        if let Some(predicate) = claim.str_field(field::PREDICATE) {
            if predicate.starts_with(LINK_TYPE_PREFIX) {
                self.relation(
                    claim,
                    (field::PREDICATE, predicate),
                    (field::SUBJECT, subject),
                    (field::OBJECT, object),
                );
            } else {
                if let Some(subject) = subject {
                    self.instance_ref(claim, field::SUBJECT, subject, &Kind::Object);
                }
                self.schema_ref(claim, field::PREDICATE, predicate, &Kind::Prop);
                let prop = self
                    .schema
                    .get(predicate)
                    .filter(|prop| *prop.kind() == Kind::Prop);
                if let (Some(prop), Some(value)) = (prop, value) {
                    self.typed(claim, field::VALUE, prop, value);
                }
            }
        }
        match claim.field(field::SOURCE) {
            None => self.report(
                Code::Unsourced,
                claim,
                field::SOURCE,
                "a claim names the source it comes from".into(),
            ),
            Some(Value::String(source)) => {
                self.instance_ref(claim, field::SOURCE, source, &Kind::Source);
            }
            Some(_) => self.report(
                Code::Shape,
                claim,
                field::SOURCE,
                "source is one source id".into(),
            ),
        }
        if let Some(selector) = claim.field(field::SELECTOR) {
            self.selector(claim, field::SELECTOR, Some(selector));
        }
        for legacy in [field::SPAN, field::QUOTE] {
            if claim.field(legacy).is_some() {
                self.report(
                    Code::Selector,
                    claim,
                    legacy,
                    format!("use selector (exact, prefix, suffix, anchor) instead of {legacy}"),
                );
            }
        }
        self.confidence(claim);
        let subject = resolved(&self.timeline, subject);
        for name in [field::SUPERSEDES, field::CONTRADICTS] {
            for other in claim.strings(name) {
                if other == claim.id() {
                    self.report(
                        Code::Lineage,
                        claim,
                        name,
                        "a claim cannot name itself".into(),
                    );
                    continue;
                }
                let Some(other_claim) = self.instance_ref(claim, name, other, &Kind::Claim) else {
                    continue;
                };
                if resolved(&self.timeline, other_claim.str_field(field::SUBJECT)) != subject {
                    self.report(
                        Code::Lineage,
                        claim,
                        name,
                        format!("{other} is about another subject"),
                    );
                }
            }
        }
    }

    fn confidence(&mut self, claim: &Record) {
        let Some(confidence) = claim.field(field::CONFIDENCE) else {
            return;
        };
        let one_of = |fields: &Fields, name, allowed: &[&str]| {
            fields
                .get(name)
                .is_none_or(|value| value.as_str().is_some_and(|text| allowed.contains(&text)))
        };
        let valid = match confidence {
            Value::Object(fields) => {
                one_of(fields, field::LEVEL, &CONFIDENCE_LEVELS)
                    && one_of(fields, field::BASIS, &CONFIDENCE_BASES)
                    && fields.get(field::ASSESSOR).is_none_or(|assessor| {
                        assessor
                            .as_str()
                            .is_some_and(|text| !text.trim().is_empty())
                    })
            }
            _ => false,
        };
        if !valid {
            self.report(
                Code::Confidence,
                claim,
                field::CONFIDENCE,
                format!(
                    "confidence has an optional level ({}), basis ({}) and assessor",
                    CONFIDENCE_LEVELS.join(", "),
                    CONFIDENCE_BASES.join(", ")
                ),
            );
        }
    }

    fn review(&mut self, review: &Record) {
        let Some(target) = review.str_field(field::TARGET) else {
            return;
        };
        match self.timeline.record(target) {
            Some(reviewed) if *reviewed.kind() == Kind::Review => self.report(
                Code::WrongKind,
                review,
                field::TARGET,
                format!("{target} is a review; reviews target other records"),
            ),
            _ => {
                self.any_ref(review, field::TARGET, target);
            }
        }
    }

    fn selector(&mut self, record: &Record, name: &str, selector: Option<&Value>) {
        let valid = match selector {
            Some(Value::Object(selector)) => {
                let exact = selector.get(field::EXACT).and_then(Value::as_str);
                exact.is_some_and(|exact| !exact.trim().is_empty())
                    && SELECTOR_TEXTS
                        .iter()
                        .all(|text| selector.get(*text).is_none_or(is_string))
            }
            _ => false,
        };
        if !valid {
            self.report(
                Code::Selector,
                record,
                name,
                "a selector has a non-empty exact quote and optional prefix, suffix and anchor strings"
                    .into(),
            );
        }
    }

    /// A relation's link type and endpoints: from a link, or from a claim about a link type.
    fn relation(
        &mut self,
        record: &'a Record,
        (type_field, link_type): (&str, &str),
        from: (&str, Option<&'a str>),
        to: (&str, Option<&'a str>),
    ) {
        self.schema_ref(record, type_field, link_type, &Kind::LinkType);
        let declared = self
            .schema
            .get(link_type)
            .filter(|declared| *declared.kind() == Kind::LinkType);
        for (side, (name, endpoint)) in [(field::FROM, from), (field::TO, to)] {
            let Some(endpoint) = endpoint else {
                continue;
            };
            if self
                .instance_ref(record, name, endpoint, &Kind::Object)
                .is_none()
            {
                continue;
            }
            let Some(declared) = declared else {
                continue;
            };
            let allowed: Vec<&str> = declared.strings(side).collect();
            let object = self
                .timeline
                .resolve(endpoint)
                .and_then(|id| self.timeline.record(id));
            let Some(object) = object else {
                continue;
            };
            if !allowed.is_empty()
                && !object
                    .strings(field::TYPES)
                    .any(|id| self.schema.is_a(id, &allowed))
            {
                self.report(
                    Code::EndpointType,
                    record,
                    name,
                    format!("{endpoint} has no type that {link_type} allows as {side}"),
                );
            }
        }
    }

    fn props(&mut self, record: &Record, allowed: &HashSet<&str>) {
        let Some(props) = record.field(field::PROPS) else {
            return;
        };
        let Value::Object(props) = props else {
            self.report(
                Code::Shape,
                record,
                field::PROPS,
                "props map prop ids to values".into(),
            );
            return;
        };
        for (id, value) in props {
            self.schema_ref(record, field::PROPS, id, &Kind::Prop);
            let Some(prop) = self
                .schema
                .get(id)
                .filter(|prop| *prop.kind() == Kind::Prop)
            else {
                continue;
            };
            if !allowed.contains(id.as_str()) {
                self.report(
                    Code::UndeclaredProperty,
                    record,
                    field::PROPS,
                    format!("{id} is not declared by any of its types"),
                );
            }
            let many = prop.field(field::MANY) == Some(&Value::Bool(true));
            let json = prop
                .str_field(field::DATATYPE)
                .and_then(PropType::from_name)
                == Some(PropType::Json);
            match (many, value) {
                (true, Value::Array(items)) => {
                    for item in items {
                        self.typed(record, field::PROPS, prop, item);
                    }
                }
                (true, _) => self.report(
                    Code::Cardinality,
                    record,
                    field::PROPS,
                    format!("{id} is many-valued and takes an array"),
                ),
                (false, Value::Array(_)) if !json => self.report(
                    Code::Cardinality,
                    record,
                    field::PROPS,
                    format!("{id} is single-valued and takes no array"),
                ),
                (false, value) => self.typed(record, field::PROPS, prop, value),
            }
        }
    }

    fn typed(&mut self, record: &Record, name: &str, prop: &Record, value: &Value) {
        let Some(datatype) = prop.str_field(field::DATATYPE) else {
            return;
        };
        if PropType::from_name(datatype).is_some_and(|expected| !expected.accepts(value)) {
            self.report(
                Code::Datatype,
                record,
                name,
                format!("{} takes a {datatype}, not {}", prop.id(), value.to_json()),
            );
        }
    }

    /// Every id in a schema-reference field.
    fn schema_refs(&mut self, record: &Record, name: &str, expected: &Kind) {
        for id in record.strings(name) {
            self.schema_ref(record, name, id, expected);
        }
    }

    /// A type, link type or prop: absent only warns, another kind is an error.
    fn schema_ref(&mut self, record: &Record, name: &str, id: &str, expected: &Kind) {
        let found = self.schema.get(id).or_else(|| self.timeline.record(id));
        match found {
            None => {
                let code = match expected {
                    Kind::Type => Code::UnknownType,
                    Kind::LinkType => Code::UnknownLinkType,
                    _ => Code::UnknownProp,
                };
                self.report(code, record, name, format!("{id} is not declared"));
            }
            Some(target) if target.kind() != expected => {
                self.wrong_kind(record, name, target, expected);
            }
            Some(_) => {}
        }
    }

    /// An object, source, claim or other instance: absent is an error.
    fn instance_ref(
        &mut self,
        record: &Record,
        name: &str,
        id: &str,
        expected: &Kind,
    ) -> Option<&'a Record> {
        let target = self.any_ref(record, name, id)?;
        if target.kind() != expected {
            self.wrong_kind(record, name, target, expected);
            return None;
        }
        Some(target)
    }

    /// Any record: it must exist, and a claim, note or review must not be named before it was
    /// received.
    fn any_ref(&mut self, record: &Record, name: &str, id: &str) -> Option<&'a Record> {
        let Some(target) = self.timeline.record(id) else {
            self.report(
                Code::DanglingReference,
                record,
                name,
                format!("{id} is not in the graph"),
            );
            return None;
        };
        let append_only = matches!(target.kind(), Kind::Claim | Kind::Note | Kind::Review);
        let later = match (
            self.timeline.receipt(id),
            self.timeline.receipt(record.id()),
        ) {
            (Some(target), Some(own)) => target > own,
            _ => false,
        };
        if append_only && later {
            self.report(
                Code::FutureReference,
                record,
                name,
                format!("{id} was recorded after this record"),
            );
        }
        Some(target)
    }

    fn wrong_kind(&mut self, record: &Record, name: &str, target: &Record, expected: &Kind) {
        self.report(
            Code::WrongKind,
            record,
            name,
            format!(
                "{} is a {}, not a {}",
                target.id(),
                target.kind().name(),
                expected.name()
            ),
        );
    }

    /// Batches share one writer and instant, and a writer never reuses an instant outside one.
    fn receipts(&mut self) {
        let mut batches: HashMap<&str, (Option<&str>, Option<Instant>, &str)> = HashMap::new();
        let mut instants: HashMap<(&str, Instant), (Option<&str>, &str)> = HashMap::new();
        for record in self.document.records() {
            let writer = record.str_field(field::RECORDED_BY);
            let at = stamp(record);
            let batch = record.str_field(field::BATCH);
            if let Some(batch) = batch {
                match batches.entry(batch) {
                    Entry::Vacant(entry) => {
                        entry.insert((writer, at, record.id()));
                    }
                    Entry::Occupied(entry) if entry.get().0 != writer || entry.get().1 != at => {
                        let first = entry.get().2;
                        self.report(
                            Code::Batch,
                            record,
                            field::BATCH,
                            format!("batch {batch} has another writer or instant than {first}"),
                        );
                    }
                    Entry::Occupied(_) => {}
                }
            }
            let (Some(writer), Some(at)) = (writer, at) else {
                continue;
            };
            match instants.entry((writer, at)) {
                Entry::Vacant(entry) => {
                    entry.insert((batch, record.id()));
                }
                Entry::Occupied(entry) if batch.is_none() || entry.get().0 != batch => {
                    let other = entry.get().1;
                    self.report(
                        Code::ReceiptReused,
                        record,
                        field::RECORDED_AT,
                        format!("{writer} recorded {other} at the same instant outside one batch"),
                    );
                }
                Entry::Occupied(_) => {}
            }
        }
    }

    /// Object `props` hold the current value: an active claim now that disagrees warns.
    fn prop_claims(&mut self, now: Instant) {
        let view = View {
            valid_at: Some(now),
            known_at: Some(now),
            include_proposed: false,
        };
        for claim in self.document.records_of(&Kind::Claim) {
            let (Some(predicate), Some(value)) =
                (claim.str_field(field::PREDICATE), claim.field(field::VALUE))
            else {
                continue;
            };
            if self.timeline.claim_state(claim.id(), &view) != ClaimState::Active {
                continue;
            }
            let object = claim
                .str_field(field::SUBJECT)
                .and_then(|subject| self.timeline.resolve(subject))
                .and_then(|id| self.timeline.record(id));
            let current = object
                .and_then(|object| object.field(field::PROPS))
                .and_then(|props| match props {
                    Value::Object(props) => props.get(predicate),
                    _ => None,
                });
            let (Some(object), Some(current)) = (object, current) else {
                continue;
            };
            let many = self
                .schema
                .get(predicate)
                .is_some_and(|prop| prop.field(field::MANY) == Some(&Value::Bool(true)));
            let agrees = match (many, current) {
                (true, Value::Array(items)) => items.contains(value),
                _ => current == value,
            };
            if !agrees {
                self.report(
                    Code::PropClaim,
                    claim,
                    field::VALUE,
                    format!(
                        "{}'s current {predicate} differs from this claim",
                        object.id()
                    ),
                );
            }
        }
    }

    fn cycles(&mut self) {
        let mut relations: Vec<(&'a str, &str, Vec<Edge<'a>>)> = Vec::new();
        let extends = self
            .schema
            .of_kind(&Kind::Type)
            .into_iter()
            .flat_map(|declared| {
                declared.strings(field::EXTENDS).map(move |parent| Edge {
                    from: declared.id(),
                    to: parent,
                    record: declared.id(),
                })
            })
            .collect();
        relations.push((field::EXTENDS, field::EXTENDS, extends));
        let along = |kind: &Kind, name: &'static str| -> Vec<Edge<'a>> {
            self.document
                .records_of(kind)
                .iter()
                .flat_map(|record| {
                    let targets = record.strings(name).chain(record.str_field(name));
                    targets.map(move |to| Edge {
                        from: record.id(),
                        to,
                        record: record.id(),
                    })
                })
                .collect()
        };
        relations.push((
            field::MERGED_INTO,
            field::MERGED_INTO,
            along(&Kind::Object, field::MERGED_INTO),
        ));
        relations.push((
            field::SUPERSEDES,
            field::SUPERSEDES,
            along(&Kind::Claim, field::SUPERSEDES),
        ));
        let mut links: HashMap<&str, Vec<Edge<'a>>> = HashMap::new();
        let latest = View::default();
        for link in self.document.records_of(&Kind::Link) {
            let retired = matches!(
                self.timeline.status(link.id(), &latest),
                Some(Status::Rejected | Status::Superseded)
            );
            if let (Some(link_type), Some(from), Some(to), false) = (
                link.str_field(field::TYPE),
                link.str_field(field::FROM),
                link.str_field(field::TO),
                retired,
            ) {
                links.entry(link_type).or_default().push(Edge {
                    from,
                    to,
                    record: link.id(),
                });
            }
        }
        for link_type in self.schema.of_kind(&Kind::LinkType) {
            if link_type.field(field::ACYCLIC) == Some(&Value::Bool(true))
                && let Some(edges) = links.remove(link_type.id())
            {
                relations.push((link_type.id(), field::TO, edges));
            }
        }
        for (relation, name, edges) in relations {
            for cycle in cycles(&edges) {
                let message = format!("{relation} cycle through {}", cycle.join(" → "));
                self.push(Code::Cycle, Some(cycle[0]), name, message);
            }
        }
    }
}

fn shape_of(kind: &Kind) -> (&'static [&'static str], &'static [&'static str]) {
    match kind {
        Kind::Type => (
            &[field::LABEL],
            &[field::PROPS, field::EXTENDS, field::EQUIVALENT],
        ),
        Kind::LinkType => (
            &[field::LABEL],
            &[field::FROM, field::TO, field::PROPS, field::EQUIVALENT],
        ),
        Kind::Prop => (&[field::LABEL, field::DATATYPE], &[field::EQUIVALENT]),
        Kind::Object => (
            &[field::LABEL],
            &[
                field::TYPES,
                field::ALIASES,
                field::SAME_AS,
                field::IDENTIFIERS,
            ],
        ),
        Kind::Link => (&[field::FROM, field::TO, field::TYPE], &[field::CLAIMS]),
        Kind::Claim => (
            &[field::SUBJECT, field::PREDICATE],
            &[field::SUPERSEDES, field::CONTRADICTS],
        ),
        Kind::Source => (&[field::URL, field::TITLE], &[]),
        Kind::Review => (&[field::TARGET, field::STATUS, field::REASON], &[]),
        Kind::Note => (&[field::AUTHOR, field::BODY], &[field::TARGETS]),
        Kind::Conflict | Kind::Unknown(_) => (&[], &[]),
    }
}

/// The id prefix of a kind, and whether ids of that kind are `<namespace>/<name>`.
fn id_prefix(kind: &Kind) -> Option<(&'static str, bool)> {
    Some(match kind {
        Kind::Type => ("t:", true),
        Kind::LinkType => (LINK_TYPE_PREFIX, true),
        Kind::Prop => ("p:", true),
        Kind::Source => ("s_", false),
        Kind::Object => ("o_", false),
        Kind::Link => ("l_", false),
        Kind::Claim => ("c_", false),
        Kind::Review => ("r_", false),
        Kind::Note => ("n_", false),
        Kind::Conflict | Kind::Unknown(_) => return None,
    })
}

fn namespace(id: &str) -> Option<&str> {
    let (_, rest) = id.split_once(':')?;
    rest.split_once('/').map(|(ns, _)| ns)
}

fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || ID_PUNCTUATION.contains(&byte))
}

fn is_string(value: &Value) -> bool {
    matches!(value, Value::String(_))
}

fn is_url(text: &str) -> bool {
    URL_SCHEMES.iter().any(|scheme| {
        text.strip_prefix(scheme).is_some_and(|rest| {
            !rest.split('/').next().unwrap_or_default().is_empty()
                && !rest.chars().any(char::is_whitespace)
        })
    })
}

fn is_writer(text: &str) -> bool {
    text == USER_WRITER
        || text.split_once(':').is_some_and(|(kind, name)| {
            WRITER_KINDS.contains(&kind)
                && !name.is_empty()
                && !name.chars().any(char::is_whitespace)
        })
}

/// Two declarations say the same thing when they differ at most in their receipts.
pub(crate) fn same_declaration(left: &Record, right: &Record) -> bool {
    fn declared(record: &Record) -> impl Iterator<Item = (&String, &Value)> {
        let fields = record.fields().iter();
        fields.filter(|(name, _)| !STAMP_FIELDS.contains(&name.as_str()))
    }
    left.kind() == right.kind() && declared(left).eq(declared(right))
}

/// An object id followed through `merged_into`, or as written when the chain breaks.
fn resolved<'a>(timeline: &Timeline<'a>, id: Option<&'a str>) -> Option<&'a str> {
    id.map(|id| timeline.resolve(id).unwrap_or(id))
}

fn span(record: &Record) -> (Instant, Instant) {
    let (from, to) = interval(record);
    (from.unwrap_or(Instant::MIN), to.unwrap_or(Instant::MAX))
}

/// The one interval sorted spans cover, or `None` when they leave a gap or there are none.
fn derived_span(spans: &[(Instant, Instant)]) -> Option<(Instant, Instant)> {
    let (&(start, mut end), rest) = spans.split_first()?;
    for &(from, to) in rest {
        if from > end {
            return None;
        }
        end = end.max(to);
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use test_case::test_case;

    use super::*;
    use crate::document::Manifest;
    use crate::json;

    const MUSEUM: &[u8] = include_bytes!("../tests/fixtures/museum.cgraph");
    const RESEARCH: &[u8] = include_bytes!("../tests/fixtures/research-eu-ai-act.cgraph");
    const RESEARCH_PRESET_0_1: &[u8] = include_bytes!("../tests/fixtures/research-0.1.0.cgraph");
    const MANIFEST: &str = "manifest";
    const LATER: &str = "2025-03-20";
    const RESEARCH_NOW: &str = "2026-12-02T12:00:00Z";

    fn museum() -> Document {
        Document::parse(MUSEUM).unwrap().document
    }

    fn at(text: &str) -> Instant {
        Instant::parse(text).unwrap()
    }

    fn value(text: &str) -> Value {
        json::parse(text).unwrap()
    }

    fn codes(document: &Document) -> BTreeSet<Code> {
        validate(document, at(LATER))
            .into_iter()
            .map(|diagnostic| diagnostic.code)
            .collect()
    }

    /// The museum with fields of records (or of the manifest) set, or removed for `None`.
    fn edited(changes: &[(&str, &str, Option<&str>)]) -> Document {
        let document = museum();
        let edit = |id: &str, fields: &mut Fields| {
            for &(target, name, change) in changes {
                if target != id {
                    continue;
                }
                match change {
                    Some(text) => fields.insert(name.to_owned(), value(text)),
                    None => fields.remove(name),
                };
            }
        };
        let mut fields = document.manifest().fields().clone();
        edit(MANIFEST, &mut fields);
        let records = document
            .records()
            .iter()
            .map(|record| {
                let mut fields = record.fields().clone();
                edit(record.id(), &mut fields);
                Record::new(record.kind().clone(), record.id(), fields).unwrap()
            })
            .collect();
        Document::new(Manifest::new(fields).unwrap(), records).unwrap()
    }

    fn with_records(document: &Document, lines: &[&str], removed: &[&str]) -> Document {
        let mut records: Vec<Record> = document
            .records()
            .iter()
            .filter(|record| !removed.contains(&record.id()))
            .cloned()
            .collect();
        for line in lines {
            let Value::Object(mut fields) = value(line) else {
                panic!("not an object: {line}");
            };
            let Some(Value::String(kind)) = fields.remove("kind") else {
                panic!("no kind: {line}");
            };
            let Some(Value::String(id)) = fields.remove("id") else {
                panic!("no id: {line}");
            };
            records.push(Record::new(Kind::Unknown(kind), id, fields).unwrap());
        }
        Document::new(document.manifest().clone(), records).unwrap()
    }

    #[test]
    fn the_museum_is_clean() {
        assert_eq!(validate(&museum(), at(LATER)), []);
    }

    #[test_case("o_ada", "types", Some(r#"["t:local/Unknown"]"#), &[Code::UnknownType, Code::EndpointType] ; "unknown type")]
    #[test_case("l_donor", "type", Some(r#""lt:local/unknown""#), &[Code::UnknownLinkType, Code::Support] ; "unknown link type")]
    #[test_case("o_ada", "props", Some(r#"{"p:local/unknown":"A"}"#), &[Code::UnknownProp] ; "unknown prop")]
    #[test_case("o_ada", "props", Some(r#"{"p:local/site":"A"}"#), &[Code::UndeclaredProperty] ; "undeclared property")]
    #[test_case("lt:local/donor", "from", Some(r#"["t:research/Document"]"#), &[Code::EndpointType] ; "domain violation")]
    #[test_case("l_donor", "claims", None, &[Code::Evidence] ; "accepted link without evidence")]
    #[test_case("c_other", "source", None, &[Code::Unsourced] ; "unsourced claim")]
    #[test_case("c_late", "recorded_by", None, &[Code::Unstamped] ; "unstamped claim")]
    #[test_case("c_other", "recorded_at", Some(r#""2025-03-01T13:00:00+01:00""#), &[Code::ReceiptReused] ; "writer reuses an instant")]
    #[test_case(MANIFEST, "presets", Some(r#"[{"id":"research","version":"2.7.1"}]"#), &[Code::UnavailablePreset] ; "unavailable pin")]
    #[test_case("l_donor", "valid_from", Some(r#""2025-01-11""#), &[Code::LinkValidity] ; "link validity differs from its claims")]
    #[test_case("o_transfer", "props", Some(r#"{"p:local/site":"Depot"}"#), &[Code::PropClaim] ; "current prop disagrees with a claim")]
    #[test_case("t:research/Person", "label", Some(r#""Changed""#), &[Code::PresetRecordChanged] ; "materialised preset record changed")]
    #[test_case("c_other", "batch", Some(r#""museum-inventory""#), &[Code::Batch] ; "batch spread across instants")]
    #[test_case("c_other", "selector", Some(r#"{"prefix":"Receipt"}"#), &[Code::Selector] ; "selector without exact")]
    #[test_case("c_other", "quote", Some(r#""Depot""#), &[Code::Selector] ; "legacy quote")]
    #[test_case("c_other", "source", Some(r#""s_""#), &[Code::DanglingReference] ; "dangling source")]
    #[test_case("o_ada", "same_as", Some(r#"["o_missing"]"#), &[Code::DanglingReference] ; "same as a missing object")]
    #[test_case("o_ada", "merged_into", Some(r#""o_missing""#), &[Code::DanglingReference] ; "merged into a missing object")]
    #[test_case("l_donor", "to", Some(r#""o_missing""#), &[Code::DanglingReference, Code::Support] ; "dangling endpoint")]
    #[test_case("o_ada", "same_as", Some(r#"["s_a"]"#), &[Code::WrongKind] ; "same as a source")]
    #[test_case(MANIFEST, "namespaces", Some(r#"{"research":"urn:cgraph:research:"}"#), &[Code::Namespace] ; "undeclared namespace")]
    #[test_case(MANIFEST, "id", None, &[Code::Shape] ; "manifest without id")]
    #[test_case("o_ada", "identifiers", Some("42"), &[Code::Shape] ; "set of the wrong shape")]
    #[test_case("o_ada", "label", None, &[Code::Shape] ; "missing label")]
    #[test_case("o_ada", "valid_from", Some(r#""2025-01-01""#), &[Code::Shape] ; "valid time on an object")]
    #[test_case(MANIFEST, "blocking", Some(r#"["nonexistent","shape"]"#), &[Code::Policy] ; "blocking names no warning")]
    #[test_case("c_retro", "recorded_seq", Some("5"), &[Code::Receipt] ; "obsolete sequence")]
    #[test_case("c_retro", "recorded_by", Some(r#""robot""#), &[Code::Receipt] ; "unknown writer")]
    #[test_case("t:local/Transfer", "extends", Some(r#"["t:local/Transfer","t:research/Event"]"#), &[Code::Cycle] ; "inheritance cycle")]
    #[test_case("c_late", "status", Some(r#""maybe""#), &[Code::Status] ; "unknown lifecycle label")]
    #[test_case("c_late", "valid_to", Some(r#""2025-01-10""#), &[Code::Time] ; "empty interval")]
    #[test_case("c_late", "valid_from", Some(r#""2025-01-10T00:00:00""#), &[Code::Time] ; "datetime without offset")]
    #[test_case("p:local/site", "datatype", Some(r#""ref""#), &[Code::Datatype] ; "obsolete ref datatype")]
    #[test_case("o_transfer", "props", Some(r#"{"p:local/site":5}"#), &[Code::Datatype, Code::PropClaim] ; "value of the wrong datatype")]
    #[test_case("s_a", "url", Some(r#""ftp://example.org/a""#), &[Code::Datatype] ; "source url not http")]
    #[test_case("l_witness", "claims", Some(r#"["c_donor"]"#), &[Code::Support] ; "claim asserting another triple")]
    #[test_case("c_late", "confidence", Some(r#"{"level":"disputed"}"#), &[Code::Confidence] ; "disputed is not a confidence level")]
    #[test_case("c_late", "supersedes", Some(r#"["c_late"]"#), &[Code::Lineage, Code::Cycle] ; "self supersession")]
    #[test_case("c_set", "contradicts", Some(r#"["c_donor"]"#), &[Code::FutureReference] ; "contradicting a later claim")]
    #[test_case("p:local/site", "many", Some("true"), &[Code::Cardinality] ; "many needs an array")]
    fn one_change_one_finding(id: &str, name: &str, change: Option<&str>, expected: &[Code]) {
        let expected: BTreeSet<Code> = expected.iter().copied().collect();
        assert_eq!(codes(&edited(&[(id, name, change)])), expected);
    }

    #[test]
    fn records_added_or_removed() {
        let museum = museum();
        let cases: [(&[&str], &[&str], Code); 5] = [
            (&[r#"{"kind":"widget","id":"w_1"}"#], &[], Code::UnknownKind),
            (&[], &["p:research/citation"], Code::PresetRecordMissing),
            (
                &[
                    r#"{"kind":"type","id":"t:research/Gadget","label":"Gadget","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user"}"#,
                ],
                &[],
                Code::Namespace,
            ),
            (
                &[
                    r#"{"kind":"note","id":"n_early","author":"Ada","body":"seen","recorded_at":"2025-03-01T00:00:00Z","recorded_by":"user","targets":["c_witness"]}"#,
                ],
                &[],
                Code::FutureReference,
            ),
            (
                &[
                    r#"{"kind":"review","id":"r_1","reason":"x","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","status":"accepted","target":"r_1"}"#,
                ],
                &[],
                Code::WrongKind,
            ),
        ];
        for (added, removed, expected) in cases {
            assert_eq!(
                codes(&with_records(&museum, added, removed)),
                BTreeSet::from([expected]),
                "{added:?} {removed:?}"
            );
        }
    }

    #[test]
    fn conflicts_are_errors() {
        let museum = museum();
        let mut records = museum.records().to_vec();
        records.push(Record::new(Kind::Conflict, "!o_ada", Fields::new()).unwrap());
        let document = Document::new(museum.manifest().clone(), records).unwrap();
        assert_eq!(codes(&document), BTreeSet::from([Code::UnresolvedConflict]));
    }

    #[test]
    fn duplicate_pins_are_errors() {
        let document = edited(&[(
            MANIFEST,
            "presets",
            Some(r#"[{"id":"research","version":"0.2.0"},{"id":"research","version":"0.2.0"}]"#),
        )]);
        assert_eq!(codes(&document), BTreeSet::from([Code::Pin]));
    }

    #[test]
    fn an_unavailable_pin_blocks_only_when_listed() {
        let pin = (
            MANIFEST,
            "presets",
            Some(r#"[{"id":"research","version":"unknown"}]"#),
        );
        let promote = (MANIFEST, "blocking", Some(r#"["unavailable-pin"]"#));
        for (changes, blocking) in [(vec![pin], false), (vec![pin, promote], true)] {
            let diagnostics = validate(&edited(&changes), at(LATER));
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].code, Code::UnavailablePreset);
            assert_eq!(diagnostics[0].severity, Severity::Warning);
            assert_eq!(diagnostics[0].blocking, blocking);
        }
    }

    #[test]
    fn a_pinned_preset_promotes_its_warnings() {
        let diagnostics = validate(&edited(&[("l_donor", "claims", None)]), at(LATER));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, Code::Evidence);
        assert!(diagnostics[0].blocking);
        assert_eq!(diagnostics[0].record.as_deref(), Some("l_donor"));
        assert_eq!(diagnostics[0].field, "evidence");
    }

    #[test]
    fn merge_chains_are_followed_and_loops_fail() {
        let chain = [
            ("o_ada", "merged_into", Some(r#""o_ben""#)),
            ("o_ben", "merged_into", Some(r#""o_cam""#)),
        ];
        assert_eq!(validate(&edited(&chain), at(LATER)), []);
        let looped = [
            chain[0],
            chain[1],
            ("o_cam", "merged_into", Some(r#""o_ada""#)),
        ];
        let diagnostics = validate(&edited(&looped), at(LATER));
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, Code::Cycle);
        assert_eq!(diagnostics[0].field, "merged_into");
    }

    #[test]
    fn acyclic_links_ignore_rejected_ones() {
        let link = |id: &str, from: &str, to: &str| {
            format!(
                r#"{{"kind":"link","id":"{id}","batch":"parts","from":"{from}","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","to":"{to}","type":"lt:research/part_of"}}"#
            )
        };
        let (forward, back) = (
            link("l_ab", "o_ada", "o_ben"),
            link("l_ba", "o_ben", "o_ada"),
        );
        let cyclic = with_records(&museum(), &[&forward, &back], &[]);
        let diagnostics = validate(&cyclic, at(LATER));
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].code, Code::Cycle);
        assert_eq!(diagnostics[0].record.as_deref(), Some("l_ab"));
        let review = r#"{"kind":"review","id":"r_error","reason":"direction reversed","recorded_at":"2025-03-13T00:00:00Z","recorded_by":"user","status":"rejected","target":"l_ab"}"#;
        let resolved = with_records(&cyclic, &[review], &[]);
        assert_eq!(validate(&resolved, at(LATER)), []);
    }

    #[test]
    fn typed_values_and_partial_confidence_pass() {
        let records = [
            r#"{"kind":"prop","id":"p:local/decimal","datatype":"decimal","label":"decimal","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","batch":"m"}"#,
            r#"{"kind":"prop","id":"p:local/duration","datatype":"duration","label":"duration","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","batch":"m"}"#,
            r#"{"kind":"claim","id":"c_decimal","confidence":{},"predicate":"p:local/decimal","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","batch":"m","source":"s_a","subject":"o_transfer","value":{"@type":"decimal","@value":"12.50"}}"#,
            r#"{"kind":"claim","id":"c_duration","confidence":{"basis":"tool"},"predicate":"p:local/duration","recorded_at":"2025-03-12T00:00:00Z","recorded_by":"user","batch":"m","source":"s_a","subject":"o_transfer","value":{"@type":"duration","@value":"PT1.25S"}}"#,
        ];
        assert_eq!(
            validate(&with_records(&museum(), &records, &[]), at(LATER)),
            []
        );
    }

    #[test_case(RESEARCH ; "eu ai act")]
    #[test_case(RESEARCH_PRESET_0_1 ; "research preset 0.1.0")]
    fn fixtures_validate_without_errors(bytes: &[u8]) {
        let document = Document::parse(bytes).unwrap().document;
        let blocking: Vec<Diagnostic> = validate(&document, at(RESEARCH_NOW))
            .into_iter()
            .filter(|diagnostic| diagnostic.blocking)
            .collect();
        assert_eq!(blocking, []);
    }

    #[test]
    fn presets_validate_clean() {
        for preset in presets::presets() {
            assert_eq!(
                validate(preset.document(), at(RESEARCH_NOW)),
                [],
                "{preset:?}"
            );
        }
    }
}
