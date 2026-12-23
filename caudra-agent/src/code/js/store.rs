//! What `store()` and `load()` reach, and where a durable run journals its calls.
//!
//! `load` reads what the run has stored so far, on top of the store it started from. Both depend
//! only on the run's own code, so they answer the same on every attempt and need no journal of
//! their own. Only a run that returns keeps what it stored; any other ending hands on the store it
//! started from.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::sessions::SessionError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_js_runtime::{CallId, Ending, Entry, JournalSink, Settlement};

use super::Status;
use super::capture::Capture;
use crate::script_journal::StoredJournal;

/// Keys one conversation's store may hold.
pub(super) const MAX_STORE_KEYS: usize = 256;
/// Bytes of keys and JSON values one conversation's store may hold.
pub(super) const MAX_STORE_BYTES: usize = 1024 * 1024;

/// A stored value's JSON text, kept as written, so nothing is lost or reordered between runs. One
/// stored before runs told the two apart reads as external.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredValue {
    /// Stored once text strangers wrote may have reached its run, so it may hold some.
    External(String),
    Local {
        local: String,
    },
}

impl StoredValue {
    fn json(&self) -> &str {
        match self {
            Self::External(json) | Self::Local { local: json } => json,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Store(BTreeMap<String, StoredValue>);

impl Store {
    pub(super) fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text).map(Self)
    }

    pub(super) fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_default()
    }

    fn bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(key, value)| key.len() + value.json().len())
            .sum()
    }
}

/// What a run starts from, kept in its start record so a resume starts from the same: the store,
/// the sorted namespaces the snippet could name, what those that could name something else later
/// were bound to, and the references the agent had read.
#[derive(Serialize, Deserialize)]
pub(super) struct Inputs {
    pub(super) store: Store,
    pub(super) namespaces: Vec<String>,
    pub(super) bindings: BTreeMap<String, Value>,
    pub(super) read: Vec<String>,
}

impl Inputs {
    pub(super) fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    pub(super) fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// The run's side of the guest's synchronous calls: its stores and what it printed.
pub(super) struct Shared {
    start: Store,
    pending: Store,
    pub(super) stdout: Capture,
    pub(super) stderr: Capture,
    /// Whether text strangers wrote may have reached the run. Never unset within a run.
    pub(super) external: bool,
}

pub(super) type SharedState = Arc<Mutex<Shared>>;

impl Shared {
    pub(super) fn new(start: Store, external: bool) -> SharedState {
        Arc::new(Mutex::new(Self {
            pending: start.clone(),
            start,
            stdout: Capture::default(),
            stderr: Capture::default(),
            external,
        }))
    }

    /// The JSON stored under `key`. An external one makes the run external.
    pub(super) fn load(&mut self, key: &str) -> Option<&str> {
        let value = self.pending.0.get(key)?;
        self.external |= matches!(value, StoredValue::External(_));
        Some(value.json())
    }

    /// Sets `key` to the JSON `value`, or removes it for `None`, within the store's bounds.
    pub(super) fn store(&mut self, key: &str, value: Option<String>) -> Result<(), String> {
        let Some(value) = value else {
            self.pending.0.remove(key);
            return Ok(());
        };
        let replaced = self.pending.0.get(key);
        if replaced.is_none() && self.pending.0.len() >= MAX_STORE_KEYS {
            return Err(format!(
                "store() holds at most {MAX_STORE_KEYS} keys; remove one first by storing undefined"
            ));
        }
        let bytes = self.pending.bytes() - replaced.map_or(0, |old| key.len() + old.json().len())
            + key.len()
            + value.len();
        if bytes > MAX_STORE_BYTES {
            return Err(format!(
                "store() holds at most {MAX_STORE_BYTES} bytes and \"{key}\" would make it {bytes}; store less"
            ));
        }
        let value = match self.external {
            true => StoredValue::External(value),
            false => StoredValue::Local { local: value },
        };
        self.pending.0.insert(key.to_owned(), value);
        Ok(())
    }

    /// The store a run hands on: what it stored when it returned, else what it started from.
    pub(super) fn end(&self, returned: bool) -> &Store {
        match returned {
            true => &self.pending,
            false => &self.start,
        }
    }
}

pub(super) fn lock(shared: &SharedState) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a run's journal is kept: caudra.db for a run with a record, memory in tests.
pub(super) trait RunJournal: JournalSink<Error = SessionError> + Send {
    /// How the run ended, with the store it ended on, which the next run starts from.
    fn end(&mut self, ending: &Ending, store: &str) -> Result<(), SessionError>;
    /// A settlement, with the references its call showed the agent.
    fn settled_reading(
        &mut self,
        call: CallId,
        settlement: &Settlement,
        read: Vec<String>,
    ) -> Result<(), SessionError>;
}

impl RunJournal for StoredJournal {
    fn end(&mut self, ending: &Ending, store: &str) -> Result<(), SessionError> {
        self.finish_with_store(ending, Some(store))
    }

    fn settled_reading(
        &mut self,
        call: CallId,
        settlement: &Settlement,
        read: Vec<String>,
    ) -> Result<(), SessionError> {
        StoredJournal::settled_reading(self, call, settlement, read)
    }
}

/// The references each call showed the agent when the host answered it, until its settlement
/// journals them.
pub(super) type Shown = Arc<Mutex<HashMap<CallId, Vec<String>>>>;

pub(super) fn shown(shown: &Shown) -> MutexGuard<'_, HashMap<CallId, Vec<String>>> {
    shown.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Journals a run when it keeps a journal, keeping the store it ends on beside it, and with each
/// settlement the references that call showed the agent, so a crash never keeps a reference a
/// call whose settlement was lost had shown.
pub(super) struct CodeSink {
    pub(super) journal: Option<Box<dyn RunJournal>>,
    pub(super) shared: SharedState,
    pub(super) status: Arc<Status>,
    pub(super) shown: Shown,
}

impl JournalSink for CodeSink {
    type Error = SessionError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), SessionError> {
        self.journal
            .as_mut()
            .map_or(Ok(()), |journal| journal.issued(calls))
    }

    fn started(&mut self, call: CallId, handle: &str) -> Result<(), SessionError> {
        self.journal
            .as_mut()
            .map_or(Ok(()), |journal| journal.started(call, handle))
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), SessionError> {
        let read = shown(&self.shown).remove(&call).unwrap_or_default();
        self.journal.as_mut().map_or(Ok(()), |journal| {
            journal.settled_reading(call, settlement, read)
        })
    }

    fn finish(&mut self, ending: &Ending) -> Result<(), SessionError> {
        let Some(journal) = self.journal.as_mut() else {
            return Ok(());
        };
        let end = lock(&self.shared)
            .end(matches!(ending, Ending::Fulfilled(_)))
            .to_json();
        journal.end(ending, &end)
    }

    fn replaying(&mut self, delivered: usize, total: usize) {
        self.status
            .set(&format!("replaying {} of {total}", delivered + 1));
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const KEY: &str = "key";
    const VALUE: &str = "[1,2]";
    const OTHER_VALUE: &str = "\"other\"";

    fn started() -> Shared {
        let start = Store(BTreeMap::from([(
            KEY.to_owned(),
            StoredValue::Local {
                local: VALUE.to_owned(),
            },
        )]));
        Arc::into_inner(Shared::new(start, false))
            .unwrap()
            .into_inner()
            .unwrap()
    }

    #[test_case(true, OTHER_VALUE ; "a_returned_run_keeps_what_it_stored")]
    #[test_case(false, VALUE ; "any_other_run_hands_on_its_start")]
    fn a_run_reads_what_it_stored_and_hands_on_what_its_ending_keeps(
        returned: bool,
        expected: &str,
    ) {
        let mut shared = started();
        assert_eq!(shared.load(KEY), Some(VALUE));
        shared.store(KEY, Some(OTHER_VALUE.to_owned())).unwrap();
        assert_eq!(shared.load(KEY), Some(OTHER_VALUE));
        assert_eq!(shared.end(returned).0[KEY].json(), expected);
    }

    #[test]
    fn storing_nothing_removes_the_key() {
        let mut shared = started();
        shared.store(KEY, None).unwrap();
        assert_eq!(shared.end(true), &Store::default());
    }

    #[test]
    fn the_store_refuses_more_keys_than_it_holds() {
        let mut shared = started();
        let refused = (0..MAX_STORE_KEYS)
            .map(|index| shared.store(&index.to_string(), Some(VALUE.to_owned())))
            .find_map(Result::err);
        assert!(refused.is_some_and(|message| message.contains(&MAX_STORE_KEYS.to_string())));
    }

    #[test]
    fn the_store_refuses_more_bytes_than_it_holds() {
        let mut shared = started();
        let large = "x".repeat(MAX_STORE_BYTES);
        let refused = shared.store(KEY, Some(large)).unwrap_err();
        assert!(refused.contains(&MAX_STORE_BYTES.to_string()), "{refused}");
        assert_eq!(shared.end(true).0[KEY].json(), VALUE);
    }

    #[test_case(false ; "local")]
    #[test_case(true ; "external")]
    fn a_store_survives_its_json_text_with_what_may_hold_outside_text(external: bool) {
        let mut shared = started();
        shared.external = external;
        shared.store(KEY, Some(OTHER_VALUE.to_owned())).unwrap();
        let store = shared.end(true);
        let parsed = Store::parse(&store.to_json()).unwrap();
        assert_eq!(&parsed, store);
        let mut next = Arc::into_inner(Shared::new(parsed, false))
            .unwrap()
            .into_inner()
            .unwrap();
        assert_eq!(next.load(KEY), Some(OTHER_VALUE));
        assert_eq!(next.external, external);
    }

    #[test]
    fn a_value_an_older_build_stored_reads_as_external() {
        let older = serde_json::to_string(&BTreeMap::from([(KEY, VALUE)])).unwrap();
        let mut shared = Arc::into_inner(Shared::new(Store::parse(&older).unwrap(), false))
            .unwrap()
            .into_inner()
            .unwrap();
        assert_eq!(shared.load(KEY), Some(VALUE));
        assert!(shared.external);
    }
}
