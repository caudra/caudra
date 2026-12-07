//! A tool call's view of its app's state: an overlay of the call's own writes over the committed
//! state, read lazily. Nothing reaches the committed state during the call; at its end the
//! overlay becomes one [`StateWrite`] per key, which storage applies with the run's ledger row.
//!
//! Writes are checked optimistically by default. A key the call read before writing it commits
//! only if it still has the revision the call saw (or is still absent); a key written without
//! being read commits whatever it holds. An explicit `expect` replaces that default.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex, PoisonError};

use caudra_storage::apps::{Expect, StateEntry, StateWrite};
use caudra_storage::id::AppId;
use caudra_storage::sessions::SessionDatabase;
use serde::Deserialize;
use serde_json::Value;

pub const MAX_KEY_BYTES: usize = 512;
pub const DEFAULT_LIST_LIMIT: usize = 100;
pub const MAX_LIST_LIMIT: usize = 1000;
const EXPECT_ANY: &str = "any";
const EXPECT_ABSENT: &str = "absent";

pub const INVALID_KEY: &str = "a state key must be a non-empty string of at most 512 bytes";
pub const INVALID_EXPECT: &str =
    "expect must be \"any\", \"absent\" or a revision number from ctx.state.entry or list";
pub const INVALID_LIMIT: &str = "limit must be an integer from 1 to 1000";
pub const WRITTEN_THIS_CALL: &str = "was written earlier in this call, so it has no revision yet";
pub const STATE_TOO_LARGE: &str = "the call wrote more state than the app may keep";

/// The state as committed before the call, which the overlay reads through.
pub(crate) trait Committed: Send {
    fn get(&mut self, key: &str) -> Result<Option<StateEntry>, String>;

    /// Up to `limit` entries under `prefix` in key order, after `after` when given.
    fn list(
        &mut self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, StateEntry)>, String>;
}

/// An installed app's state in `caudra.db`. The lock is held only for each read.
pub(crate) struct Stored {
    pub(crate) database: Arc<Mutex<SessionDatabase>>,
    pub(crate) app: AppId,
}

/// State held in memory, for tests and drafts that are not installed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Memory {
    entries: BTreeMap<String, StateEntry>,
    clock: u64,
}

#[derive(Debug)]
pub(crate) enum StateError {
    /// An argument the tool may catch as `invalid_argument`.
    Invalid(String),
    /// An explicit expectation that does not hold, which the tool may catch as `conflict`.
    Conflict(String),
    /// More written than the app may keep, which ends the call.
    TooLarge,
    /// Reading the committed state failed, which ends the call.
    Storage(String),
}

/// What the call sees at a key.
enum View {
    Written(Option<Value>),
    Committed(Option<(u64, Value)>),
}

#[derive(Clone, Default)]
struct Slot {
    /// The committed entry the call first saw: `Some(None)` when absent.
    observed: Option<Option<(u64, Value)>>,
    /// The call's write: `Some(None)` deletes.
    written: Option<Option<Value>>,
    written_bytes: usize,
    expect: Option<Expect>,
}

/// One entry as the tool reads it. Entries the call wrote have no revision.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) revision: Option<u64>,
}

/// One operation of `ctx.state.batch`.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Op {
    Put {
        key: String,
        value: Value,
        #[serde(default)]
        expect: Value,
    },
    Delete {
        key: String,
        #[serde(default)]
        expect: Value,
    },
}

pub(crate) struct Overlay {
    committed: Box<dyn Committed>,
    slots: BTreeMap<String, Slot>,
    written_bytes: usize,
    limit_bytes: usize,
}

impl Committed for Stored {
    fn get(&mut self, key: &str) -> Result<Option<StateEntry>, String> {
        self.database
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .app_state_get(self.app, key)
            .map_err(|error| error.to_string())
    }

    fn list(
        &mut self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, StateEntry)>, String> {
        self.database
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .app_state_list(self.app, prefix, after, limit)
            .map_err(|error| error.to_string())
    }
}

impl Memory {
    pub(crate) fn new(entries: impl IntoIterator<Item = (String, Value)>) -> Self {
        let mut memory = Self::default();
        for (key, value) in entries {
            memory.set(key, Some(value.to_string()));
        }
        memory
    }

    /// Applies `writes` as storage would, every expectation already met.
    pub(crate) fn apply(&mut self, writes: Vec<StateWrite>) {
        for write in writes {
            self.set(write.key, write.value);
        }
    }

    pub(crate) fn value(&self, key: &str) -> Option<Value> {
        self.entries
            .get(key)
            .and_then(|entry| serde_json::from_str(&entry.value).ok())
    }

    fn set(&mut self, key: String, value: Option<String>) {
        self.clock += 1;
        match value {
            Some(value) => {
                self.entries.insert(
                    key,
                    StateEntry {
                        value,
                        revision: self.clock,
                    },
                );
            }
            None => {
                self.entries.remove(&key);
            }
        }
    }
}

impl Committed for Memory {
    fn get(&mut self, key: &str) -> Result<Option<StateEntry>, String> {
        Ok(self.entries.get(key).cloned())
    }

    fn list(
        &mut self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, StateEntry)>, String> {
        let lower = match after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        Ok(self
            .entries
            .range::<str, _>((lower, Bound::Unbounded))
            .take_while(|(key, _)| key.starts_with(prefix))
            .take(limit)
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect())
    }
}

impl Overlay {
    pub(crate) fn new(committed: Box<dyn Committed>, limit_bytes: usize) -> Self {
        Self {
            committed,
            slots: BTreeMap::new(),
            written_bytes: 0,
            limit_bytes,
        }
    }

    /// The value at `key` and its committed revision, which is `None` for a value this call
    /// wrote.
    pub(crate) fn get(&mut self, key: &str) -> Result<Option<(Value, Option<u64>)>, StateError> {
        check_key(key)?;
        Ok(match self.view(key)? {
            View::Written(value) => value.map(|value| (value, None)),
            View::Committed(entry) => entry.map(|(revision, value)| (value, Some(revision))),
        })
    }

    pub(crate) fn put(
        &mut self,
        key: &str,
        value: Value,
        expect: &Value,
    ) -> Result<(), StateError> {
        check_key(key)?;
        let expect = parse_expect(expect)?;
        self.write(key, Some(value), expect)
    }

    pub(crate) fn delete(&mut self, key: &str, expect: &Value) -> Result<(), StateError> {
        check_key(key)?;
        let expect = parse_expect(expect)?;
        self.write(key, None, expect)
    }

    /// Applies the operations in order, each checked against the writes before it, and keeps
    /// them only if every one holds: a batch applies whole or not at all.
    pub(crate) fn batch(&mut self, ops: Vec<Op>) -> Result<(), StateError> {
        let before = (self.slots.clone(), self.written_bytes);
        let applied = ops.into_iter().try_for_each(|op| {
            let (key, value, expect) = match op {
                Op::Put { key, value, expect } => (key, Some(value), expect),
                Op::Delete { key, expect } => (key, None, expect),
            };
            check_key(&key)?;
            let expect = parse_expect(&expect)?;
            self.write(&key, value, expect)
        });
        if applied.is_err() {
            (self.slots, self.written_bytes) = before;
        }
        applied
    }

    /// Up to `limit` entries under `prefix`, in key order after `after`, with the call's own
    /// writes in place.
    pub(crate) fn list(
        &mut self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Entry>, StateError> {
        if !(1..=MAX_LIST_LIMIT).contains(&limit) {
            return Err(StateError::Invalid(INVALID_LIMIT.to_owned()));
        }
        let in_range = |key: &str| key.starts_with(prefix) && after.is_none_or(|after| key > after);
        let deleted = self
            .slots
            .iter()
            .filter(|(key, slot)| in_range(key) && matches!(slot.written, Some(None)))
            .count();
        let committed = self
            .committed
            .list(prefix, after, limit + deleted)
            .map_err(StateError::Storage)?;
        let mut merged: BTreeMap<String, Entry> = BTreeMap::new();
        for (key, entry) in committed {
            let slot = self.slots.entry(key.clone()).or_default();
            if slot.observed.is_none() {
                slot.observed = Some(Some((entry.revision, parse_value(&entry.value)?)));
            }
            if slot.written.is_none()
                && let Some(Some((revision, value))) = &slot.observed
            {
                merged.insert(
                    key.clone(),
                    Entry {
                        key,
                        value: value.clone(),
                        revision: Some(*revision),
                    },
                );
            }
        }
        for (key, slot) in &self.slots {
            if in_range(key)
                && let Some(Some(value)) = &slot.written
            {
                merged.insert(
                    key.clone(),
                    Entry {
                        key: key.clone(),
                        value: value.clone(),
                        revision: None,
                    },
                );
            }
        }
        Ok(merged.into_values().take(limit).collect())
    }

    /// The writes to commit, one per key, each with the expectation it was first written under.
    pub(crate) fn writes(&self) -> Vec<StateWrite> {
        self.slots
            .iter()
            .filter_map(|(key, slot)| {
                let written = slot.written.as_ref()?;
                Some(StateWrite {
                    key: key.clone(),
                    value: written.as_ref().map(Value::to_string),
                    expect: slot.expect.unwrap_or(Expect::Any),
                })
            })
            .collect()
    }

    fn write(
        &mut self,
        key: &str,
        value: Option<Value>,
        explicit: Option<Expect>,
    ) -> Result<(), StateError> {
        if let Some(expect) = explicit {
            self.check_expect(key, expect)?;
        }
        let bytes = value.as_ref().map_or(0, |value| value.to_string().len());
        let slot = self.slots.entry(key.to_owned()).or_default();
        let written_bytes = self.written_bytes - slot.written_bytes + bytes;
        if written_bytes > self.limit_bytes {
            return Err(StateError::TooLarge);
        }
        if slot.expect.is_none() {
            slot.expect = Some(explicit.unwrap_or(match &slot.observed {
                Some(Some((revision, _))) => Expect::Revision(*revision),
                Some(None) => Expect::Absent,
                None => Expect::Any,
            }));
        }
        slot.written = Some(value);
        slot.written_bytes = bytes;
        self.written_bytes = written_bytes;
        Ok(())
    }

    fn check_expect(&mut self, key: &str, expect: Expect) -> Result<(), StateError> {
        let found = match (self.view(key)?, expect) {
            (_, Expect::Any) | (View::Written(None), Expect::Absent) => return Ok(()),
            (View::Written(_), Expect::Absent) => {
                return Err(StateError::Conflict(format!(
                    "state key {key:?} expected absent but this call wrote it"
                )));
            }
            (View::Written(_), Expect::Revision(_)) => {
                return Err(StateError::Conflict(format!(
                    "state key {key:?} {WRITTEN_THIS_CALL}"
                )));
            }
            (View::Committed(entry), _) => {
                entry.map_or(Expect::Absent, |(found, _)| Expect::Revision(found))
            }
        };
        if found == expect {
            return Ok(());
        }
        Err(StateError::Conflict(format!(
            "state key {key:?} expected {expect} but found {found}"
        )))
    }

    fn view(&mut self, key: &str) -> Result<View, StateError> {
        let slot = self.slots.entry(key.to_owned()).or_default();
        if let Some(written) = &slot.written {
            return Ok(View::Written(written.clone()));
        }
        if slot.observed.is_none() {
            let entry = self.committed.get(key).map_err(StateError::Storage)?;
            slot.observed = Some(
                entry
                    .map(|entry| Ok((entry.revision, parse_value(&entry.value)?)))
                    .transpose()?,
            );
        }
        Ok(View::Committed(slot.observed.clone().flatten()))
    }
}

fn check_key(key: &str) -> Result<(), StateError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(StateError::Invalid(INVALID_KEY.to_owned()));
    }
    Ok(())
}

fn parse_value(text: &str) -> Result<Value, StateError> {
    serde_json::from_str(text).map_err(|error| StateError::Storage(error.to_string()))
}

/// `null` for the default, `"any"`, `"absent"`, or a revision.
fn parse_expect(value: &Value) -> Result<Option<Expect>, StateError> {
    let invalid = || StateError::Invalid(INVALID_EXPECT.to_owned());
    match value {
        Value::Null => Ok(None),
        Value::String(text) if text == EXPECT_ANY => Ok(Some(Expect::Any)),
        Value::String(text) if text == EXPECT_ABSENT => Ok(Some(Expect::Absent)),
        Value::Number(number) => number
            .as_u64()
            .map(|revision| Some(Expect::Revision(revision)))
            .ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const LIMIT: usize = 1024;
    const KEY: &str = "notes/a";
    const OTHER_KEY: &str = "notes/b";
    const OUTSIDE_KEY: &str = "other";

    fn overlay(entries: &[(&str, Value)]) -> Overlay {
        let memory = Memory::new(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone())),
        );
        Overlay::new(Box::new(memory), LIMIT)
    }

    fn keys(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.key.as_str()).collect()
    }

    #[test]
    fn reads_see_the_calls_own_writes() {
        let mut state = overlay(&[(KEY, json!(1))]);
        state.put(KEY, json!(2), &Value::Null).unwrap();
        state.put(OTHER_KEY, json!(3), &Value::Null).unwrap();
        assert_eq!(state.get(KEY).unwrap(), Some((json!(2), None)));
        state.delete(KEY, &Value::Null).unwrap();
        assert_eq!(state.get(KEY).unwrap(), None);
        let listed = state.list("notes/", None, DEFAULT_LIST_LIMIT).unwrap();
        assert_eq!(keys(&listed), [OTHER_KEY]);
    }

    #[test_case(true, Expect::Revision(1) ; "a_read_key_expects_the_revision_it_saw")]
    #[test_case(false, Expect::Any ; "a_blind_write_expects_nothing")]
    fn writes_default_to_what_the_call_read(read_first: bool, expected: Expect) {
        let mut state = overlay(&[(KEY, json!(1))]);
        if read_first {
            state.get(KEY).unwrap();
        }
        state.put(KEY, json!(2), &Value::Null).unwrap();
        state.put(KEY, json!(3), &Value::Null).unwrap();
        assert_eq!(
            state.writes(),
            [StateWrite {
                key: KEY.to_owned(),
                value: Some("3".to_owned()),
                expect: expected,
            }]
        );
    }

    #[test]
    fn a_read_of_an_absent_key_expects_it_absent() {
        let mut state = overlay(&[]);
        assert_eq!(state.get(KEY).unwrap(), None);
        state.put(KEY, json!(1), &Value::Null).unwrap();
        assert_eq!(state.writes()[0].expect, Expect::Absent);
    }

    #[test_case(json!("absent") ; "absent_on_a_present_key")]
    #[test_case(json!(7) ; "a_stale_revision")]
    fn an_explicit_expectation_that_does_not_hold_conflicts(expect: Value) {
        let mut state = overlay(&[(KEY, json!(1))]);
        assert!(matches!(
            state.put(KEY, json!(2), &expect),
            Err(StateError::Conflict(_))
        ));
        assert!(state.writes().is_empty());
    }

    #[test]
    fn a_batch_with_one_failing_expectation_applies_nothing() {
        let mut state = overlay(&[(KEY, json!(1))]);
        let ops = vec![
            Op::Put {
                key: OTHER_KEY.to_owned(),
                value: json!(2),
                expect: Value::Null,
            },
            Op::Delete {
                key: KEY.to_owned(),
                expect: json!("absent"),
            },
        ];
        assert!(matches!(state.batch(ops), Err(StateError::Conflict(_))));
        assert!(state.writes().is_empty());
    }

    #[test_case(json!("absent") ; "a_key_written_twice_expecting_it_absent")]
    #[test_case(json!(1) ; "a_revision_after_the_batch_wrote_the_key")]
    fn a_batch_checks_each_operation_against_the_ones_before_it(expect: Value) {
        let mut state = overlay(&[(OTHER_KEY, json!(0))]);
        let ops = vec![
            Op::Put {
                key: OTHER_KEY.to_owned(),
                value: json!(2),
                expect: Value::Null,
            },
            Op::Put {
                key: KEY.to_owned(),
                value: json!(1),
                expect: json!("absent"),
            },
            Op::Put {
                key: KEY.to_owned(),
                value: json!(2),
                expect,
            },
        ];
        assert!(matches!(state.batch(ops), Err(StateError::Conflict(_))));
        assert!(state.writes().is_empty());
        assert_eq!(state.get(OTHER_KEY).unwrap(), Some((json!(0), Some(1))));
    }

    #[test]
    fn list_pages_past_deleted_keys_and_stays_within_its_prefix() {
        let mut state = overlay(&[
            (KEY, json!(1)),
            (OTHER_KEY, json!(2)),
            ("notes/c", json!(3)),
            (OUTSIDE_KEY, json!(4)),
        ]);
        state.delete(KEY, &Value::Null).unwrap();
        let page = state.list("notes/", None, 1).unwrap();
        assert_eq!(keys(&page), [OTHER_KEY]);
        let next = state.list("notes/", Some(OTHER_KEY), 5).unwrap();
        assert_eq!(keys(&next), ["notes/c"]);
    }

    #[test]
    fn writing_past_the_limit_is_refused() {
        let mut state = overlay(&[]);
        let large = Value::String("x".repeat(LIMIT));
        assert!(matches!(
            state.put(KEY, large, &Value::Null),
            Err(StateError::TooLarge)
        ));
    }

    #[test_case("" ; "empty")]
    #[test_case(&"k".repeat(MAX_KEY_BYTES + 1) ; "too_long")]
    fn an_invalid_key_is_refused(key: &str) {
        assert!(matches!(overlay(&[]).get(key), Err(StateError::Invalid(_))));
    }
}
