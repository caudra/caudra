//! `propose`: new records for review (`adr/graph-documents.md` §8). A proposal is checked before
//! anything is written: the objects it names exist, link types are declared and their endpoints
//! fit the domain and range, every claim cites a source with a quote that the source's text holds
//! when the text is given, and valid times parse and run forward. Objects, links and claims are
//! written as `proposed`, each with a `review` record that queues it. A record the file already
//! holds with the same content adds nothing, so proposing it again queues nothing twice.

use std::collections::{BTreeMap, HashMap, HashSet};

use caudra_graph::{Document, Fields, Instant, Kind, Record, Value};

use super::engine::{
    FROM, LABEL, PREDICATE, SOURCE, SUBJECT, TO, TYPE, TYPES, resolve, subtypes, within_count,
};
use super::patch::{
    BATCH, RECORDED_AT, RECORDED_BY, field_value, generated, new_batch, record, stamp,
};
use super::protocol::{MAX_LIMIT, Proposal, ProposalKind, Propose};
use super::{GraphError, sha256};
use crate::media_diff::capped;

pub(super) const STATUS: &str = "status";
pub(super) const TARGET: &str = "target";
pub(super) const REASON: &str = "reason";
pub(super) const PROPOSED: &str = "proposed";
const RECORDS: &str = "records";
const TEXTS: &str = "texts";
const OBJECT: &str = "object";
const VALUE: &str = "value";
const EVIDENCE: &str = "evidence";
const SELECTOR: &str = "selector";
const EXACT: &str = "exact";
const PREFIX: &str = "prefix";
const SUFFIX: &str = "suffix";
const CONTENT_SHA256: &str = "content_sha256";
const MERGED_INTO: &str = "merged_into";
const VALID_FROM: &str = "valid_from";
const VALID_TO: &str = "valid_to";
/// The fields the host sets on what a proposal writes.
const HOST_FIELDS: [&str; 4] = [STATUS, RECORDED_AT, RECORDED_BY, BATCH];
const PROPOSED_BY: &str = "proposed by";

/// What a proposal wrote, and what the file already held.
#[derive(Default)]
pub(super) struct Added {
    pub(super) written: Vec<String>,
    pub(super) queued: Vec<String>,
    pub(super) unchanged: Vec<String>,
}

/// `propose` checked against `document` and applied to it: every record it writes, and the
/// review records that queue them, stamped `now` in one batch.
pub(super) fn apply(
    document: &Document,
    propose: &Propose,
    now: Instant,
) -> Result<(Document, Added), GraphError> {
    within_count(RECORDS, propose.records.len(), MAX_LIMIT)?;
    let mut records: BTreeMap<String, Record> = document
        .records()
        .iter()
        .map(|record| (record.id().to_owned(), record.clone()))
        .collect();
    let proposed_sources: HashSet<&str> = propose
        .records
        .iter()
        .filter(|proposal| proposal.kind == ProposalKind::Source)
        .filter_map(|proposal| proposal.id.as_deref())
        .collect();
    if let Some(unknown) = propose.texts.keys().find(|id| {
        !proposed_sources.contains(id.as_str())
            && records
                .get(*id)
                .is_none_or(|record| *record.kind() != Kind::Source)
    }) {
        return Err(unproposable(
            TEXTS,
            format!("{unknown} is no source. Give texts only for sources"),
        ));
    }
    let recorded_at = now.to_string();
    let batch = new_batch();
    let reason = propose
        .reason
        .clone()
        .unwrap_or_else(|| format!("{PROPOSED_BY} {}", propose.writer));
    let mut contents: Option<HashMap<String, String>> = None;
    let mut added = Added::default();
    for (index, proposal) in propose.records.iter().enumerate() {
        let shown = proposal
            .id
            .clone()
            .unwrap_or_else(|| format!("{RECORDS}[{index}]"));
        let kind = kind_of(proposal.kind);
        let fields = checked(document, &records, &propose.texts, proposal, &shown)?;
        let key = content(&kind, &fields);
        let existing = match &proposal.id {
            Some(id) => match records.get(id) {
                Some(held) if content(held.kind(), held.fields()) == key => Some(id.clone()),
                Some(_) => {
                    return Err(unproposable(
                        &shown,
                        format!(
                            "{shown} already holds a different record. Propose it under a new id, or change it with graph.patch"
                        ),
                    ));
                }
                None => None,
            },
            None => contents
                .get_or_insert_with(|| {
                    records
                        .values()
                        .map(|held| (content(held.kind(), held.fields()), held.id().to_owned()))
                        .collect()
                })
                .get(&key)
                .cloned(),
        };
        if let Some(id) = existing {
            added.unchanged.push(id);
            continue;
        }
        let id = match &proposal.id {
            Some(id) => id.clone(),
            None => generated(&kind)?,
        };
        let mut fields = fields;
        let queued = proposal.kind != ProposalKind::Source;
        if queued {
            fields.insert(STATUS.to_owned(), Value::String(PROPOSED.to_owned()));
        }
        stamp(&mut fields, &recorded_at, &propose.writer, Some(&batch));
        records.insert(id.clone(), record(&kind, &id, fields)?);
        if let Some(contents) = &mut contents {
            contents.insert(key, id.clone());
        }
        if queued {
            let review = review(
                &id,
                PROPOSED,
                &reason,
                &propose.writer,
                &recorded_at,
                &batch,
            )?;
            added.queued.push(review.id().to_owned());
            records.insert(review.id().to_owned(), review);
        }
        added.written.push(id);
    }
    let document = Document::new(document.manifest().clone(), records.into_values().collect())
        .map_err(|duplicate| GraphError::BadRecord {
            id: duplicate.0.clone(),
            reason: duplicate.to_string(),
        })?;
    Ok((document, added))
}

/// A new `review` that gives `target` the status `status`, stamped as written in `batch`.
pub(super) fn review(
    target: &str,
    status: &str,
    reason: &str,
    writer: &str,
    recorded_at: &str,
    batch: &str,
) -> Result<Record, GraphError> {
    let kind = Kind::Review;
    let id = generated(&kind)?;
    let mut fields = Fields::from([
        (TARGET.to_owned(), Value::String(target.to_owned())),
        (STATUS.to_owned(), Value::String(status.to_owned())),
        (REASON.to_owned(), Value::String(reason.to_owned())),
    ]);
    stamp(&mut fields, recorded_at, writer, Some(batch));
    record(&kind, &id, fields)
}

fn kind_of(kind: ProposalKind) -> Kind {
    match kind {
        ProposalKind::Object => Kind::Object,
        ProposalKind::Link => Kind::Link,
        ProposalKind::Claim => Kind::Claim,
        ProposalKind::Source => Kind::Source,
    }
}

/// What makes two records the same proposal: their kind and every field but the status and
/// the receipt.
fn content(kind: &Kind, fields: &Fields) -> String {
    let kept: Fields = fields
        .iter()
        .filter(|(name, _)| !HOST_FIELDS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    format!("{}{}", kind.name(), Value::Object(kept).to_json())
}

fn unproposable(record: &str, reason: String) -> GraphError {
    GraphError::Unproposable {
        record: record.to_owned(),
        reason,
    }
}

/// The fields `proposal` writes, its type, link type and predicate names read as the ids they
/// name, once every check passes.
fn checked(
    document: &Document,
    records: &BTreeMap<String, Record>,
    texts: &BTreeMap<String, String>,
    proposal: &Proposal,
    shown: &str,
) -> Result<Fields, GraphError> {
    let refuse = |reason: String| unproposable(shown, reason);
    let mut fields = Fields::new();
    for (name, value) in &proposal.fields {
        if HOST_FIELDS.contains(&name.as_str()) {
            return Err(refuse(format!("Caudra sets {name} itself. Leave it out")));
        }
        if !value.is_null() {
            fields.insert(name.clone(), field_value(shown, name, value)?);
        }
    }
    let check = Check {
        document,
        records,
        texts,
        shown,
    };
    match proposal.kind {
        ProposalKind::Object => check.object(&mut fields)?,
        ProposalKind::Link => check.link(&mut fields)?,
        ProposalKind::Claim => check.claim(&mut fields)?,
        ProposalKind::Source => check.source(proposal.id.as_deref(), &fields)?,
    }
    Ok(fields)
}

/// What a proposal's checks read: the file before it, the records so far, and the texts given.
struct Check<'a> {
    document: &'a Document,
    records: &'a BTreeMap<String, Record>,
    texts: &'a BTreeMap<String, String>,
    shown: &'a str,
}

impl Check<'_> {
    fn refuse(&self, reason: String) -> GraphError {
        unproposable(self.shown, reason)
    }

    fn object(&self, fields: &mut Fields) -> Result<(), GraphError> {
        if text(fields, LABEL).is_none() {
            return Err(self.refuse("An object needs a label. Give it one".to_owned()));
        }
        if let Some(types) = fields.get_mut(TYPES) {
            let Value::Array(types) = types else {
                return Err(self.refuse("types is a list of type ids. Write it as one".to_owned()));
            };
            for named in types {
                let name = named.as_str().ok_or_else(|| {
                    self.refuse("types is a list of type ids. Write it as one".to_owned())
                })?;
                *named = Value::String(self.declared(&Kind::Type, name)?.id().to_owned());
            }
        }
        Ok(())
    }

    fn link(&self, fields: &mut Fields) -> Result<(), GraphError> {
        let link_type = self.declared(&Kind::LinkType, self.required(fields, TYPE)?)?;
        let from = self.object_named(fields, FROM)?;
        let to = self.object_named(fields, TO)?;
        self.fits(link_type, FROM, from)?;
        self.fits(link_type, TO, to)?;
        let link_type = link_type.id().to_owned();
        fields.insert(TYPE.to_owned(), Value::String(link_type));
        match fields.get(EVIDENCE) {
            None => {}
            Some(Value::Array(entries)) => {
                for entry in entries {
                    let Value::Object(entry) = entry else {
                        return Err(self.refuse(
                            "Each evidence entry is { source, selector }. Write it as one"
                                .to_owned(),
                        ));
                    };
                    let source = self.source_named(entry)?;
                    self.quoted(EVIDENCE, source, entry.get(SELECTOR))?;
                }
            }
            Some(_) => {
                return Err(self.refuse(
                    "evidence is a list of { source, selector }. Write it as one".to_owned(),
                ));
            }
        }
        self.valid_time(fields)
    }

    fn claim(&self, fields: &mut Fields) -> Result<(), GraphError> {
        let subject = self.object_named(fields, SUBJECT)?;
        let named = self.required(fields, PREDICATE)?;
        let predicate = match self.declared(&Kind::Prop, named) {
            Ok(prop) => prop,
            Err(prop_error) => self
                .declared(&Kind::LinkType, named)
                .map_err(|_| prop_error)?,
        };
        if *predicate.kind() == Kind::LinkType {
            let object = self.object_named(fields, OBJECT)?;
            self.fits(predicate, FROM, subject)?;
            self.fits(predicate, TO, object)?;
        } else if !fields.contains_key(VALUE) {
            return Err(self.refuse("A claim about a prop needs a value. Add one".to_owned()));
        }
        let predicate = predicate.id().to_owned();
        fields.insert(PREDICATE.to_owned(), Value::String(predicate));
        let source = self.source_named(fields)?;
        self.quoted(SELECTOR, source, fields.get(SELECTOR))?;
        self.valid_time(fields)
    }

    fn source(&self, id: Option<&str>, fields: &Fields) -> Result<(), GraphError> {
        let given = id.and_then(|id| self.texts.get(id));
        match (given, text(fields, CONTENT_SHA256)) {
            (Some(given), Some(hash)) if sha256(given.as_bytes()) != hash => Err(self.refuse(
                "The text given for it does not hash to its content_sha256. Pass the text the source was read as".to_owned(),
            )),
            _ => Ok(()),
        }
    }

    fn required<'f>(&self, fields: &'f Fields, name: &str) -> Result<&'f str, GraphError> {
        text(fields, name)
            .ok_or_else(|| self.refuse(format!("{name} is missing. Name it with an id")))
    }

    /// The schema record of `kind` that `name` names, which the file must declare.
    fn declared(&self, kind: &Kind, name: &str) -> Result<&Record, GraphError> {
        let id = resolve(self.document, kind, name)?;
        self.records
            .get(&id)
            .filter(|record| record.kind() == kind)
            .ok_or_else(|| {
                self.refuse(format!(
                    "{id} is used but not declared, so its domain, range and datatype cannot be checked. Declare it with graph.patch first"
                ))
            })
    }

    /// The object the field `name` names, which must exist and not be merged into another.
    fn object_named(&self, fields: &Fields, name: &str) -> Result<&Record, GraphError> {
        let id = self.required(fields, name)?;
        let object = self
            .records
            .get(id)
            .filter(|record| *record.kind() == Kind::Object)
            .ok_or_else(|| {
                self.refuse(format!(
                    "{name} names {id}, which is no object. Resolve the label with graph.resolve, or propose the object earlier in the same call"
                ))
            })?;
        match object.str_field(MERGED_INTO) {
            Some(target) => Err(self.refuse(format!(
                "{name} names {id}, which was merged into {target}. Name {target} instead"
            ))),
            None => Ok(object),
        }
    }

    /// The source the field `source` of `fields` names, which must exist.
    fn source_named(&self, fields: &Fields) -> Result<&Record, GraphError> {
        let Some(id) = text(fields, SOURCE) else {
            return Err(self.refuse("A quote needs its source. Name a source id".to_owned()));
        };
        self.records
            .get(id)
            .filter(|record| *record.kind() == Kind::Source)
            .ok_or_else(|| {
                self.refuse(format!(
                    "{id} is no source. Propose the source first, in this call or an earlier one"
                ))
            })
    }

    /// Whether `object` fits the `side` of `link_type`: it has a type the link type allows there,
    /// or the link type allows any.
    fn fits(&self, link_type: &Record, side: &str, object: &Record) -> Result<(), GraphError> {
        let allowed: Vec<&str> = link_type.strings(side).collect();
        let fits = allowed.is_empty()
            || allowed.iter().any(|allowed| {
                let types = subtypes(self.document, allowed);
                object.strings(TYPES).any(|id| types.contains(id))
            });
        match fits {
            true => Ok(()),
            false => Err(self.refuse(format!(
                "{} has no type that {} allows as {side} ({}). Pick another link type or endpoint",
                object.id(),
                link_type.id(),
                allowed.join(", ")
            ))),
        }
    }

    /// Checks that `selector` holds an exact quote, and that the text given for `source`, if
    /// any, holds it with its prefix and suffix.
    fn quoted(
        &self,
        field: &str,
        source: &Record,
        selector: Option<&Value>,
    ) -> Result<(), GraphError> {
        let Some(Value::Object(selector)) = selector else {
            return Err(self.refuse(format!(
                "{field} needs a selector with the exact quote. Add selector: {{ exact }}"
            )));
        };
        let Some(exact) = text(selector, EXACT) else {
            return Err(self.refuse(format!(
                "{field} needs a selector with the exact quote. Add selector: {{ exact }}"
            )));
        };
        let Some(given) = self.texts.get(source.id()) else {
            return Ok(());
        };
        let around = |name| selector.get(name).and_then(Value::as_str).unwrap_or("");
        let quote = format!("{}{exact}{}", around(PREFIX), around(SUFFIX));
        match folded(given).contains(&folded(&quote)) {
            true => Ok(()),
            false => Err(self.refuse(format!(
                "The text given for {} does not hold the quote \"{}\". Quote the source word for word",
                source.id(),
                capped(exact)
            ))),
        }
    }

    fn valid_time(&self, fields: &Fields) -> Result<(), GraphError> {
        let bound = |name: &str| {
            fields
                .get(name)
                .map(|value| {
                    Instant::from_value(value).ok_or_else(|| {
                        self.refuse(format!(
                            "{name} is no date or RFC 3339 datetime with an offset. Write YYYY-MM-DD"
                        ))
                    })
                })
                .transpose()
        };
        match (bound(VALID_FROM)?, bound(VALID_TO)?) {
            (Some(from), Some(to)) if from >= to => Err(self.refuse(
                "valid_to must come after valid_from, as valid time includes its start and excludes its end. Fix the two".to_owned(),
            )),
            _ => Ok(()),
        }
    }
}

/// The non-blank text of the field `name`.
fn text<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

/// `text` with every run of whitespace read as one space.
fn folded(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use caudra_graph::{Timeline, View};
    use serde_json::{Value as Json, json};
    use test_case::test_case;

    use super::*;
    use crate::code::graph::parse;
    use crate::code::graph::tests::{ACME, ADA, GRAPH, PERSON};

    const WRITER: &str = "session:test";
    const NOW: &str = "2026-01-01T00:00:00Z";
    const WEB: &str = "s_web";
    const PAGE: &str = "Ada Lovelace works   at Acme\nas its first engineer.";
    const EMPLOYS: &str = r#"{"kind":"link_type","id":"lt:local/employs","label":"employs","from":["t:local/Company"],"to":["t:local/Person"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}"#;

    fn document() -> Document {
        parse(format!("{GRAPH}{EMPLOYS}\n").as_bytes()).unwrap()
    }

    fn proposal(kind: ProposalKind, id: Option<&str>, fields: Json) -> Proposal {
        let Json::Object(fields) = fields else {
            panic!("fields must be an object");
        };
        Proposal {
            kind,
            id: id.map(str::to_owned),
            fields,
        }
    }

    fn propose(records: Vec<Proposal>) -> Propose {
        Propose {
            base: String::new(),
            records,
            texts: BTreeMap::from([(WEB.to_owned(), PAGE.to_owned())]),
            reason: None,
            writer: WRITER.to_owned(),
        }
    }

    fn applied(
        document: &Document,
        records: Vec<Proposal>,
    ) -> Result<(Document, Added), GraphError> {
        apply(document, &propose(records), Instant::parse(NOW).unwrap())
    }

    /// A new person, a link from Acme to her by label, and a sourced claim that she works there.
    fn hire() -> Vec<Proposal> {
        vec![
            proposal(
                ProposalKind::Object,
                Some("o_lovelace"),
                json!({"label": "Ada Lovelace", "types": [PERSON]}),
            ),
            proposal(
                ProposalKind::Link,
                None,
                json!({"from": ACME, "to": "o_lovelace", "type": "employs"}),
            ),
            proposal(
                ProposalKind::Claim,
                None,
                json!({"subject": "o_lovelace", "predicate": "lt:local/works_at", "object": ACME, "source": WEB, "selector": {"exact": "Ada Lovelace works at Acme"}}),
            ),
        ]
    }

    #[test]
    fn each_proposed_record_is_written_proposed_with_one_entry_in_the_queue() {
        let (next, added) = applied(&document(), hire()).unwrap();

        assert_eq!(added.written.len(), 3);
        assert_eq!(added.queued.len(), 3);
        let timeline = Timeline::new(&next);
        let latest = View::default();
        for (id, review) in added.written.iter().zip(&added.queued) {
            assert_eq!(
                timeline.status(id, &latest),
                Some(caudra_graph::Status::Proposed)
            );
            let review = timeline.record(review).unwrap();
            assert_eq!(review.str_field(TARGET), Some(id.as_str()));
            assert_eq!(
                review.str_field(BATCH),
                timeline.record(id).unwrap().str_field(BATCH)
            );
        }
        let person = timeline.record("o_lovelace").unwrap();
        assert_eq!(person.strings(TYPES).collect::<Vec<_>>(), [PERSON]);
    }

    #[test]
    fn proposing_the_same_records_again_queues_nothing() {
        let (once, first) = applied(&document(), hire()).unwrap();

        let (twice, second) = applied(&once, hire()).unwrap();

        assert_eq!((second.written.len(), second.queued.len()), (0, 0));
        assert_eq!(second.unchanged, first.written);
        assert_eq!(twice.records().len(), once.records().len());
    }

    #[test]
    fn a_quote_matches_its_source_text_whatever_the_spacing() {
        let claim = proposal(
            ProposalKind::Claim,
            None,
            json!({"subject": ADA, "predicate": "role", "value": "engineer", "source": WEB, "selector": {"exact": "Acme as its", "prefix": "at "}}),
        );
        assert!(applied(&document(), vec![claim]).is_ok());
    }

    #[test_case(ProposalKind::Object, json!({"label": "Dan", "status": "accepted"}) ; "a_host_field")]
    #[test_case(ProposalKind::Object, json!({"types": ["Person"]}) ; "an_object_without_a_label")]
    #[test_case(ProposalKind::Link, json!({"from": ADA, "to": "o_nobody", "type": "works at"}) ; "a_missing_endpoint")]
    #[test_case(ProposalKind::Link, json!({"from": ADA, "to": ACME, "type": "employs"}) ; "an_endpoint_outside_the_domain")]
    #[test_case(ProposalKind::Link, json!({"from": ADA, "to": ACME, "type": "works at", "valid_from": "2025-02-01", "valid_to": "2025-01-01"}) ; "valid_time_that_runs_backwards")]
    #[test_case(ProposalKind::Link, json!({"from": ADA, "to": ACME, "type": "works at", "evidence": [{"source": WEB, "selector": {"exact": "Ada founded Acme"}}]}) ; "a_quote_the_source_text_lacks")]
    #[test_case(ProposalKind::Claim, json!({"subject": ADA, "predicate": "role", "value": "chief", "source": WEB}) ; "a_claim_without_a_quote")]
    #[test_case(ProposalKind::Claim, json!({"subject": ADA, "predicate": "role", "selector": {"exact": "Ada"}, "source": WEB}) ; "a_prop_claim_without_a_value")]
    #[test_case(ProposalKind::Claim, json!({"subject": ADA, "predicate": "role", "value": "chief", "source": "s_nowhere", "selector": {"exact": "Ada"}}) ; "a_missing_source")]
    fn a_proposal_that_fails_a_check_writes_nothing(kind: ProposalKind, fields: Json) {
        let refused = applied(&document(), vec![proposal(kind, None, fields)]);
        assert!(
            matches!(&refused, Err(GraphError::Unproposable { record, .. }) if record == "records[0]"),
            "{:?}",
            refused.map(|(_, added)| added.written)
        );
    }

    #[test]
    fn an_id_that_holds_another_record_is_refused() {
        let other = proposal(
            ProposalKind::Object,
            Some(ADA),
            json!({"label": "Ada Byron"}),
        );
        assert!(matches!(
            applied(&document(), vec![other]),
            Err(GraphError::Unproposable { record, .. }) if record == ADA
        ));
    }

    #[test]
    fn a_text_for_no_source_is_refused() {
        let mut propose = propose(Vec::new());
        propose.texts.insert(ADA.to_owned(), PAGE.to_owned());
        assert!(matches!(
            apply(&document(), &propose, Instant::parse(NOW).unwrap()),
            Err(GraphError::Unproposable { record, .. }) if record == TEXTS
        ));
    }
}
