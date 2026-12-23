//! `samples-v1.json` records what a hub, a machine that forwards to its computers and Caudra in a
//! computer send each other. Once a release ships a protocol version, a changed message raises
//! [`COMPUTER_PROTOCOL_VERSION`] and is recorded in the next version's file.

use std::collections::{BTreeMap, BTreeSet};

use caudra_link::COMPUTER_PROTOCOL_VERSION;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const RECORDED: &str = include_str!("samples-v1.json");
const PROTOCOL: &str = "protocol";
const CHANGED: &str = "a message of computers changed: raise COMPUTER_PROTOCOL_VERSION and record it, or update its samples while no release has shipped this version";
const PROBE: &str = "__probe__";
const UNKNOWN_FIELD: &str = "unknown field `__probe__`";
const UNKNOWN_VARIANT: &str = "unknown variant `__probe__`";

/// Fails unless every sample of `name` reads as a `T` and writes back the same, and together they
/// hold every field and every variant that `T` reads.
pub(super) fn assert_recorded<T: Serialize + DeserializeOwned>(name: &str) {
    let recorded: Value = serde_json::from_str(RECORDED).unwrap();
    assert_eq!(recorded[PROTOCOL], COMPUTER_PROTOCOL_VERSION, "{CHANGED}");
    let samples = recorded[name]
        .as_array()
        .unwrap_or_else(|| panic!("{name} has no samples"));
    let mut variants = BTreeMap::new();
    for sample in samples {
        let read: T = serde_json::from_str(&sample.to_string())
            .unwrap_or_else(|error| panic!("{CHANGED}: {name} reads {sample}: {error}"));
        assert_eq!(
            &serde_json::to_value(read).unwrap(),
            sample,
            "{CHANGED}: {name}"
        );
        probe::<T>(name, sample, "", &mut variants);
    }
    for (known, seen) in variants {
        assert_eq!(seen, known, "{CHANGED}: {name}'s variants");
    }
}

/// Puts an unknown name at each place under `pointer`, and compares the names the refusal lists
/// with the recorded ones.
fn probe<T: DeserializeOwned>(
    name: &str,
    sample: &Value,
    pointer: &str,
    variants: &mut BTreeMap<BTreeSet<String>, BTreeSet<String>>,
) {
    let refusal = |value: Value, unknown: &str| {
        let mut changed = sample.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        let refusal = serde_json::from_str::<T>(&changed.to_string())
            .err()?
            .to_string();
        let known = refusal.strip_prefix(unknown)?;
        Some(
            known
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect::<BTreeSet<_>>(),
        )
    };
    match sample.pointer(pointer).unwrap() {
        Value::Object(fields) => {
            let names: BTreeSet<_> = fields.keys().cloned().collect();
            let mut extended = fields.clone();
            extended.insert(PROBE.into(), Value::Null);
            if let Some(known) = refusal(Value::Object(extended), UNKNOWN_FIELD) {
                let missing: Vec<_> = known.difference(&names).collect();
                assert!(
                    missing.is_empty(),
                    "{CHANGED}: {name} lacks {missing:?} at {pointer}"
                );
            }
            if let [(variant, content)] = Vec::from_iter(fields).as_slice() {
                let renamed = Value::from_iter([(PROBE, (*content).clone())]);
                if let Some(known) = refusal(renamed, UNKNOWN_VARIANT) {
                    variants
                        .entry(known)
                        .or_default()
                        .insert((*variant).clone());
                }
            }
            for field in fields.keys() {
                probe::<T>(name, sample, &format!("{pointer}/{field}"), variants);
            }
        }
        Value::Array(items) => {
            for index in 0..items.len() {
                probe::<T>(name, sample, &format!("{pointer}/{index}"), variants);
            }
        }
        Value::String(text) => {
            if let Some(known) = refusal(PROBE.into(), UNKNOWN_VARIANT) {
                variants.entry(known).or_default().insert(text.clone());
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => (),
    }
}
