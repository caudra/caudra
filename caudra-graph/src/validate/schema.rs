//! The schema a document is checked against: its own types, link types and props, then those of
//! its pinned presets that it lacks.

use std::collections::{HashMap, HashSet};

use crate::document::Document;
use crate::field;
use crate::record::{Kind, Record};

const SCHEMA_KINDS: [Kind; 3] = [Kind::Type, Kind::LinkType, Kind::Prop];

pub(super) struct Schema<'a> {
    records: HashMap<&'a str, &'a Record>,
    /// Every type with itself and everything it extends, directly or not.
    ancestors: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Schema<'a> {
    pub(super) fn new(document: &'a Document, presets: &[&'a Document]) -> Self {
        let mut records = HashMap::new();
        for kind in &SCHEMA_KINDS {
            records.extend(
                document
                    .records_of(kind)
                    .iter()
                    .map(|record| (record.id(), record)),
            );
        }
        for preset in presets {
            for kind in &SCHEMA_KINDS {
                for record in preset.records_of(kind) {
                    records.entry(record.id()).or_insert(record);
                }
            }
        }
        let ancestors = records
            .values()
            .filter(|record| *record.kind() == Kind::Type)
            .map(|record| (record.id(), walk(&records, record.id())))
            .collect();
        Self { records, ancestors }
    }

    pub(super) fn get(&self, id: &str) -> Option<&'a Record> {
        self.records.get(id).copied()
    }

    /// Records of one schema kind, by id.
    pub(super) fn of_kind(&self, kind: &Kind) -> Vec<&'a Record> {
        let mut found: Vec<&'a Record> = self
            .records
            .values()
            .filter(|record| record.kind() == kind)
            .copied()
            .collect();
        found.sort_by_key(|record| record.id());
        found
    }

    /// Whether `type_id`, or a type it extends, is one of `expected`.
    pub(super) fn is_a(&self, type_id: &str, expected: &[&str]) -> bool {
        match self.ancestors.get(type_id) {
            Some(ancestors) => ancestors.iter().any(|id| expected.contains(id)),
            None => expected.contains(&type_id),
        }
    }

    /// The props that `types` or the types they extend declare.
    pub(super) fn allowed_props<'t>(
        &self,
        types: impl Iterator<Item = &'t str>,
    ) -> HashSet<&'a str> {
        types
            .filter_map(|id| self.ancestors.get(id))
            .flatten()
            .filter_map(|id| self.get(id))
            .flat_map(|record| record.strings(field::PROPS))
            .collect()
    }
}

fn walk<'a>(records: &HashMap<&'a str, &'a Record>, start: &'a str) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let mut stack = vec![start];
    let mut found = Vec::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        found.push(id);
        if let Some(record) = records.get(id) {
            stack.extend(record.strings(field::EXTENDS));
        }
    }
    found
}
