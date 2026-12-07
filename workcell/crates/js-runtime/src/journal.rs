//! The replay journal one durable run keeps: what it started from and every host call it made,
//! written ahead of dispatch and settled in delivery order.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::digest::{canonical_json, sha256_hex};
use crate::{CallId, RunOptions};

pub const MAX_JOURNAL_ENTRIES: usize = 16_384;
pub const MAX_JOURNAL_BYTES: usize = 64 * 1024 * 1024;
/// Bound on the handle a durable call's start returns.
pub const MAX_HANDLE_BYTES: usize = 4 * 1024;

const REQUEST_DIGEST_TAG: &str = "workcell-js-runtime/journal/v1\n";
const START_DIGEST_TAG: &str = "workcell-js-runtime/start/v1\n";
const NAME_SEPARATOR: &[u8] = b"\n";

/// Which surface a run belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    Code,
    /// Stored as `automation`, the name earlier releases journaled hook runs under.
    #[serde(rename = "automation")]
    Hook,
}

impl Surface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Hook => "automation",
        }
    }
}

/// What a run started from. A resume re-executes the script from the same record, and its
/// [`digest`](Self::digest) identifies the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRecord {
    pub surface: Surface,
    pub seed: u64,
    pub start_unix_ms: u64,
    /// After this the run ends instead of resuming or taking more settlements.
    pub deadline_unix_ms: Option<u64>,
    /// [`Fingerprint::digest`](crate::Fingerprint::digest) of the image the run started on.
    pub fingerprint: String,
    /// [`source_digest`] of the script.
    pub source: String,
    /// What the surface gives the run before it starts, such as code mode's stored values and
    /// namespaces. A resume gets it unchanged.
    pub inputs: Option<String>,
    /// Charged calls the run may make; one past it is refused without being dispatched.
    pub call_budget: Option<u32>,
}

impl StartRecord {
    pub fn digest(&self) -> String {
        let value = serde_json::to_value(self).expect("a start record is plain JSON data");
        sha256_hex(&[
            START_DIGEST_TAG.as_bytes(),
            canonical_json(&value).as_bytes(),
        ])
    }

    pub fn options(&self) -> RunOptions {
        RunOptions {
            seed: self.seed,
            start_unix_ms: self.start_unix_ms,
        }
    }
}

pub fn source_digest(source: &str) -> String {
    sha256_hex(&[source.as_bytes()])
}

/// Lowercase hex SHA-256 of a versioned call name and its canonicalised JSON arguments, so key
/// order never counts. Arguments that are not JSON are hashed as they are.
pub fn request_digest(name: &str, args: &str) -> String {
    let canonical = serde_json::from_str::<Value>(args).map(|value| canonical_json(&value));
    sha256_hex(&[
        REQUEST_DIGEST_TAG.as_bytes(),
        name.as_bytes(),
        NAME_SEPARATOR,
        canonical.as_deref().unwrap_or(args).as_bytes(),
    ])
}

/// One settlement as the run applied it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    /// Position in the run's delivery order, dense from 0.
    pub seq: u32,
    pub ok: bool,
    /// The JSON result when `ok`, otherwise the error message.
    pub result: String,
    /// What `Date` read once the settlement was applied.
    pub at_unix_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallState {
    /// Journaled before dispatch; no result has been recorded.
    Issued,
    /// A durable call whose work started and returned `handle`, the JSON a resume waits on
    /// instead of dispatching the call again.
    Started {
        handle: String,
    },
    Settled(Settlement),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// [`request_digest`] of the call.
    pub request: String,
    /// Declared by the caller: dispatching the call again after a crash is harmless.
    pub replay_safe: bool,
    /// Whether the call counts against [`StartRecord::call_budget`].
    pub charged: bool,
    pub state: CallState,
}

impl Entry {
    pub fn issued(name: String, request: String, replay_safe: bool, charged: bool) -> Self {
        Self {
            name,
            request,
            replay_safe,
            charged,
            state: CallState::Issued,
        }
    }

    fn bytes(&self) -> usize {
        let state = match &self.state {
            CallState::Issued => 0,
            CallState::Started { handle } => handle.len(),
            CallState::Settled(settlement) => settlement.result.len(),
        };
        self.name.len() + self.request.len() + state
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalError {
    #[error("the journal already holds call {}", .0.0)]
    Duplicate(CallId),
    #[error("the journal holds no call {}", .0.0)]
    Unknown(CallId),
    #[error("call {} is already settled", .0.0)]
    AlreadySettled(CallId),
    #[error("call {} has already started", .0.0)]
    AlreadyStarted(CallId),
    #[error("the handle of call {} is {bytes} bytes, past the {MAX_HANDLE_BYTES} a handle may hold", call.0)]
    HandleTooLarge { call: CallId, bytes: usize },
    #[error("call {} would settle as delivery {seq}, but delivery {expected} is next", call.0)]
    OutOfOrder {
        call: CallId,
        seq: u32,
        expected: u32,
    },
    #[error("the journal's deliveries skip or repeat seq {0}")]
    Gap(u32),
    #[error("the journal is full ({MAX_JOURNAL_ENTRIES} calls)")]
    Full,
    #[error("the journal would exceed {MAX_JOURNAL_BYTES} bytes")]
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    start: StartRecord,
    entries: BTreeMap<CallId, Entry>,
    settled: usize,
    bytes: usize,
}

impl Journal {
    pub fn new(start: StartRecord) -> Self {
        Self {
            start,
            entries: BTreeMap::new(),
            settled: 0,
            bytes: 0,
        }
    }

    /// Rebuilds a stored journal, checking its bounds and that its deliveries run densely from 0.
    pub fn restore(
        start: StartRecord,
        entries: impl IntoIterator<Item = (CallId, Entry)>,
    ) -> Result<Self, JournalError> {
        let mut journal = Self::new(start);
        for (call, entry) in entries {
            journal.insert(call, entry)?;
        }
        let mut seqs: Vec<u32> = journal
            .deliveries()
            .map(|(_, settlement)| settlement.seq)
            .collect();
        seqs.sort_unstable();
        if let Some((_, seq)) = seqs
            .iter()
            .enumerate()
            .find(|(index, seq)| **seq as usize != *index)
        {
            return Err(JournalError::Gap(*seq));
        }
        Ok(journal)
    }

    pub fn start(&self) -> &StartRecord {
        &self.start
    }

    pub fn get(&self, call: CallId) -> Option<&Entry> {
        self.entries.get(&call)
    }

    pub fn entries(&self) -> impl Iterator<Item = (CallId, &Entry)> {
        self.entries.iter().map(|(call, entry)| (*call, entry))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Settlements recorded so far, which is also the seq of the next one.
    pub fn settled(&self) -> usize {
        self.settled
    }

    /// Settled calls in call order; sort by [`Settlement::seq`] for delivery order.
    pub fn deliveries(&self) -> impl Iterator<Item = (CallId, &Settlement)> {
        self.entries
            .iter()
            .filter_map(|(call, entry)| match &entry.state {
                CallState::Settled(settlement) => Some((*call, settlement)),
                CallState::Issued | CallState::Started { .. } => None,
            })
    }

    /// Records a call the script made. `entry` must still be [`CallState::Issued`].
    pub fn issue(&mut self, call: CallId, entry: Entry) -> Result<(), JournalError> {
        only_issued(call, &entry.state)?;
        self.insert(call, entry)
    }

    /// Records the handle an issued durable call's start returned.
    pub fn start_call(&mut self, call: CallId, handle: String) -> Result<(), JournalError> {
        bounded_handle(call, &handle)?;
        let bytes = self.bytes.saturating_add(handle.len());
        let entry = self
            .entries
            .get_mut(&call)
            .ok_or(JournalError::Unknown(call))?;
        only_issued(call, &entry.state)?;
        if bytes > MAX_JOURNAL_BYTES {
            return Err(JournalError::TooLarge);
        }
        entry.state = CallState::Started { handle };
        self.bytes = bytes;
        Ok(())
    }

    /// Records `settlement` for an issued or started call; its seq must be [`Self::settled`].
    /// The settlement replaces a started call's handle, in the journal's bytes as in what a
    /// restore reads back.
    pub fn settle(&mut self, call: CallId, settlement: Settlement) -> Result<(), JournalError> {
        let expected = u32::try_from(self.settled).map_err(|_| JournalError::Full)?;
        let entry = self
            .entries
            .get_mut(&call)
            .ok_or(JournalError::Unknown(call))?;
        unsettled(call, &entry.state)?;
        let handle = match &entry.state {
            CallState::Started { handle } => handle.len(),
            CallState::Issued | CallState::Settled(_) => 0,
        };
        let bytes = self
            .bytes
            .saturating_sub(handle)
            .saturating_add(settlement.result.len());
        if settlement.seq != expected {
            return Err(JournalError::OutOfOrder {
                call,
                seq: settlement.seq,
                expected,
            });
        }
        if bytes > MAX_JOURNAL_BYTES {
            return Err(JournalError::TooLarge);
        }
        entry.state = CallState::Settled(settlement);
        self.bytes = bytes;
        self.settled += 1;
        Ok(())
    }

    fn insert(&mut self, call: CallId, entry: Entry) -> Result<(), JournalError> {
        if self.entries.contains_key(&call) {
            return Err(JournalError::Duplicate(call));
        }
        if self.entries.len() >= MAX_JOURNAL_ENTRIES {
            return Err(JournalError::Full);
        }
        if let CallState::Started { handle } = &entry.state {
            bounded_handle(call, handle)?;
        }
        let bytes = self.bytes.saturating_add(entry.bytes());
        if bytes > MAX_JOURNAL_BYTES {
            return Err(JournalError::TooLarge);
        }
        if matches!(entry.state, CallState::Settled(_)) {
            self.settled += 1;
        }
        self.bytes = bytes;
        self.entries.insert(call, entry);
        Ok(())
    }
}

fn only_issued(call: CallId, state: &CallState) -> Result<(), JournalError> {
    match state {
        CallState::Issued => Ok(()),
        CallState::Started { .. } => Err(JournalError::AlreadyStarted(call)),
        CallState::Settled(_) => Err(JournalError::AlreadySettled(call)),
    }
}

fn unsettled(call: CallId, state: &CallState) -> Result<(), JournalError> {
    match state {
        CallState::Settled(_) => Err(JournalError::AlreadySettled(call)),
        CallState::Issued | CallState::Started { .. } => Ok(()),
    }
}

fn bounded_handle(call: CallId, handle: &str) -> Result<(), JournalError> {
    match handle.len() {
        bytes if bytes > MAX_HANDLE_BYTES => Err(JournalError::HandleTooLarge { call, bytes }),
        _ => Ok(()),
    }
}

/// A call as the journal compares it: its name and request digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub request: String,
}

impl fmt::Display for Signature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (request {})", self.name, self.request)
    }
}

/// How a resumed run departed from its journal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalDivergence {
    #[error(
        "call {} does not match the journal, which recorded {expected} where the script made \
         {actual}. The script is nondeterministic or its inputs changed",
        call.0
    )]
    Request {
        call: CallId,
        expected: Signature,
        actual: Signature,
    },
    #[error(
        "the script made call {} ({name}) before the journal's last delivery, which never recorded it",
        call.0
    )]
    Unjournaled { call: CallId, name: String },
    #[error("journal delivery {seq} settles call {}, which the script has not made", call.0)]
    NotStarted { seq: u32, call: CallId },
    #[error("the journal records call {} ({name}), which the script no longer makes", call.0)]
    Missing { call: CallId, name: String },
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::digest::HEX_DIGEST_LEN;

    const NAME: &str = "fetch";
    const FINGERPRINT: &str = "fingerprint";
    const SOURCE: &str = "return 1;";
    const HANDLE: &str = r#"{"commission":1}"#;

    fn start() -> StartRecord {
        StartRecord {
            surface: Surface::Code,
            seed: u64::MAX,
            start_unix_ms: 0,
            deadline_unix_ms: None,
            fingerprint: FINGERPRINT.to_owned(),
            source: source_digest(SOURCE),
            inputs: None,
            call_budget: None,
        }
    }

    fn issued() -> Entry {
        Entry::issued(NAME.to_owned(), request_digest(NAME, "[]"), false, true)
    }

    fn settlement(seq: u32, result: String) -> Settlement {
        Settlement {
            seq,
            ok: true,
            result,
            at_unix_micros: 0,
        }
    }

    #[test]
    fn request_digest_ignores_key_order_but_not_content_or_name() {
        let left = json!([{ "prompt": "p", "label": "l" }]).to_string();
        let right = json!([{ "label": "l", "prompt": "p" }]).to_string();
        let changed = json!([{ "label": "l", "prompt": "q" }]).to_string();
        assert_eq!(request_digest(NAME, &left), request_digest(NAME, &right));
        assert_ne!(request_digest(NAME, &left), request_digest(NAME, &changed));
        assert_ne!(request_digest(NAME, &left), request_digest("other", &left));
        assert_eq!(request_digest(NAME, &left).len(), HEX_DIGEST_LEN);
    }

    #[test]
    fn the_start_digest_changes_with_every_field() {
        let base = start();
        let mut inputs = base.clone();
        inputs.inputs = Some("{}".to_owned());
        let mut surface = base.clone();
        surface.surface = Surface::Hook;
        assert_ne!(base.digest(), inputs.digest());
        assert_ne!(base.digest(), surface.digest());
        assert_eq!(base.digest(), start().digest());
    }

    #[test]
    fn issue_refuses_duplicates_and_settled_entries() {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("first issue");
        assert_eq!(
            journal.issue(CallId(0), issued()),
            Err(JournalError::Duplicate(CallId(0)))
        );
        let mut settled = issued();
        settled.state = CallState::Settled(settlement(0, "null".to_owned()));
        assert_eq!(
            journal.issue(CallId(1), settled),
            Err(JournalError::AlreadySettled(CallId(1)))
        );
    }

    #[test_case(0, 0 => Ok(()); "next_seq")]
    #[test_case(0, 1 => Err(JournalError::OutOfOrder { call: CallId(0), seq: 1, expected: 0 }); "skipped_seq")]
    #[test_case(1, 0 => Err(JournalError::Unknown(CallId(1))); "unknown_call")]
    fn settle_takes_the_next_seq_for_an_issued_call(
        call: u32,
        seq: u32,
    ) -> Result<(), JournalError> {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued())?;
        journal.settle(CallId(call), settlement(seq, "null".to_owned()))
    }

    #[test]
    fn a_settled_call_cannot_settle_again() {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("issue");
        journal
            .settle(CallId(0), settlement(0, "null".to_owned()))
            .expect("settle");
        assert_eq!(
            journal.settle(CallId(0), settlement(1, "null".to_owned())),
            Err(JournalError::AlreadySettled(CallId(0)))
        );
        assert_eq!(journal.settled(), 1);
    }

    #[test]
    fn the_entry_bound_refuses_one_call_past_it() {
        let mut journal = Journal::new(start());
        for call in 0..MAX_JOURNAL_ENTRIES as u32 {
            journal.issue(CallId(call), issued()).expect("within bound");
        }
        assert_eq!(
            journal.issue(CallId(MAX_JOURNAL_ENTRIES as u32), issued()),
            Err(JournalError::Full)
        );
    }

    #[test]
    fn the_byte_bound_refuses_an_oversized_result() {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("issue");
        assert_eq!(
            journal.settle(CallId(0), settlement(0, "x".repeat(MAX_JOURNAL_BYTES))),
            Err(JournalError::TooLarge)
        );
        assert_eq!(journal.get(CallId(0)), Some(&issued()));
    }

    #[test_case(&[0, 1] => Ok(()); "dense")]
    #[test_case(&[0, 2] => Err(JournalError::Gap(2)); "gap")]
    #[test_case(&[1, 1] => Err(JournalError::Gap(1)); "repeated")]
    fn restore_needs_dense_delivery_seqs(seqs: &[u32]) -> Result<(), JournalError> {
        let entries = seqs.iter().enumerate().map(|(call, seq)| {
            let mut entry = issued();
            entry.state = CallState::Settled(settlement(*seq, "null".to_owned()));
            (CallId(call as u32), entry)
        });
        Journal::restore(start(), entries).map(drop)
    }

    fn started(handle: &str) -> Entry {
        Entry {
            state: CallState::Started {
                handle: handle.to_owned(),
            },
            ..issued()
        }
    }

    #[test]
    fn a_call_starts_only_while_issued_and_settles_after() {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("issue");
        journal.issue(CallId(1), issued()).expect("issue");
        journal
            .start_call(CallId(0), HANDLE.to_owned())
            .expect("start");
        assert_eq!(
            journal.start_call(CallId(0), HANDLE.to_owned()),
            Err(JournalError::AlreadyStarted(CallId(0)))
        );
        journal
            .settle(CallId(0), settlement(0, "null".to_owned()))
            .expect("a started call settles");
        journal
            .settle(CallId(1), settlement(1, "null".to_owned()))
            .expect("an issued call settles");
        assert_eq!(
            journal.start_call(CallId(1), HANDLE.to_owned()),
            Err(JournalError::AlreadySettled(CallId(1)))
        );
        assert_eq!(
            journal.start_call(CallId(2), HANDLE.to_owned()),
            Err(JournalError::Unknown(CallId(2)))
        );
        assert_eq!(
            journal.issue(CallId(2), started(HANDLE)),
            Err(JournalError::AlreadyStarted(CallId(2)))
        );
    }

    #[test]
    fn an_oversized_handle_is_refused_live_and_on_restore() {
        let oversized = "x".repeat(MAX_HANDLE_BYTES + 1);
        let refused = Err(JournalError::HandleTooLarge {
            call: CallId(0),
            bytes: oversized.len(),
        });
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("issue");
        assert_eq!(journal.start_call(CallId(0), oversized.clone()), refused);
        assert_eq!(journal.get(CallId(0)), Some(&issued()));
        assert_eq!(
            Journal::restore(start(), [(CallId(0), started(&oversized))]).map(drop),
            refused
        );
    }

    /// A restore reads back the journal as the run kept it, its byte count included, whether the
    /// durable call is still started or has settled.
    #[test_case(false ; "started")]
    #[test_case(true ; "settled")]
    fn a_durable_call_survives_a_restore(settled: bool) {
        let mut journal = Journal::new(start());
        journal.issue(CallId(0), issued()).expect("issue");
        journal
            .start_call(CallId(0), HANDLE.to_owned())
            .expect("start");
        if settled {
            journal
                .settle(CallId(0), settlement(0, "null".to_owned()))
                .expect("settle");
        }
        let entries = journal.entries().map(|(call, entry)| (call, entry.clone()));
        assert_eq!(Journal::restore(start(), entries), Ok(journal.clone()));
    }
}
