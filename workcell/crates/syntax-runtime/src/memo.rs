use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::abi::Grammar;
use crate::error::TrapKind;
use crate::instance::QueryKey;

/// Sources the memo remembers before it forgets the oldest.
pub(crate) const TRAP_MEMO_ENTRIES: usize = 1024;
/// Traps out of memory a source takes before the memo refuses it: an instance also runs out on
/// the documents' trees it keeps, so one may be another source's doing.
const OUT_OF_MEMORY_STRIKES: u8 = 2;

type Key = (Grammar, u64);

/// What a guarded call does with its source. The memo keys traps by it, so a source that traps
/// a query or a rendering is still parsed.
#[derive(Debug, Clone, Copy, Hash)]
pub(crate) enum Work<'a> {
    Parse,
    Query(&'a QueryKey),
    Sexp,
}

/// Grammar and source pairs that trapped the guest, so crawls and watchers do not trap it again
/// on every pass. A changed source hashes to another key.
#[derive(Default)]
pub(crate) struct TrapMemo {
    /// Skips hashing while nothing trapped, which is nearly always.
    occupied: AtomicBool,
    entries: Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    traps: HashMap<Key, Trap>,
    order: VecDeque<Key>,
}

#[derive(Debug, Clone, Copy)]
struct Trap {
    kind: TrapKind,
    strikes: u8,
}

impl Trap {
    fn refuses(self) -> bool {
        self.kind != TrapKind::OutOfMemory || self.strikes >= OUT_OF_MEMORY_STRIKES
    }
}

impl TrapMemo {
    pub(crate) fn recall(
        &self,
        grammar: Grammar,
        work: Work<'_>,
        source: &[u8],
    ) -> Option<TrapKind> {
        if !self.occupied.load(Ordering::Acquire) {
            return None;
        }
        let key = key(grammar, work, source);
        self.lock()
            .traps
            .get(&key)
            .filter(|trap| trap.refuses())
            .map(|trap| trap.kind)
    }

    pub(crate) fn remember(&self, grammar: Grammar, work: Work<'_>, source: &[u8], kind: TrapKind) {
        let key = key(grammar, work, source);
        let mut entries = self.lock();
        match entries.traps.get_mut(&key) {
            Some(trap) => {
                trap.strikes = if trap.kind == kind {
                    trap.strikes.saturating_add(1)
                } else {
                    1
                };
                trap.kind = kind;
            }
            None => {
                entries.traps.insert(key, Trap { kind, strikes: 1 });
                entries.order.push_back(key);
            }
        }
        while entries.order.len() > TRAP_MEMO_ENTRIES {
            if let Some(oldest) = entries.order.pop_front() {
                entries.traps.remove(&oldest);
            }
        }
        self.occupied.store(true, Ordering::Release);
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn key(grammar: Grammar, work: Work<'_>, source: &[u8]) -> Key {
    let mut hasher = DefaultHasher::new();
    work.hash(&mut hasher);
    source.hash(&mut hasher);
    (grammar, hasher.finish())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{TRAP_MEMO_ENTRIES, TrapMemo, Work};
    use crate::abi::Grammar;
    use crate::error::TrapKind;

    const SOURCE: &[u8] = b"source";

    #[test]
    fn the_memo_forgets_the_oldest_source_past_its_bound() {
        let memo = TrapMemo::default();
        let sources: Vec<Vec<u8>> = (0..=TRAP_MEMO_ENTRIES)
            .map(|index| index.to_le_bytes().to_vec())
            .collect();
        for source in &sources {
            memo.remember(Grammar::Json, Work::Parse, source, TrapKind::Unreachable);
        }
        assert_eq!(memo.recall(Grammar::Json, Work::Parse, &sources[0]), None);
        assert_eq!(
            memo.recall(Grammar::Json, Work::Parse, &sources[TRAP_MEMO_ENTRIES]),
            Some(TrapKind::Unreachable)
        );
        assert_eq!(
            memo.recall(Grammar::Yaml, Work::Parse, &sources[TRAP_MEMO_ENTRIES]),
            None
        );
    }

    #[test]
    fn a_trap_refuses_only_the_work_it_trapped() {
        let memo = TrapMemo::default();
        memo.remember(Grammar::Json, Work::Sexp, SOURCE, TrapKind::Unreachable);
        assert_eq!(memo.recall(Grammar::Json, Work::Parse, SOURCE), None);
        assert_eq!(
            memo.recall(Grammar::Json, Work::Sexp, SOURCE),
            Some(TrapKind::Unreachable)
        );
    }

    #[test_case(TrapKind::OutOfMemory, 1, None; "out_of_memory_once")]
    #[test_case(TrapKind::OutOfMemory, 2, Some(TrapKind::OutOfMemory); "out_of_memory_twice")]
    #[test_case(TrapKind::StackOverflow, 1, Some(TrapKind::StackOverflow); "another_trap_once")]
    fn out_of_memory_is_refused_on_the_second_strike(
        kind: TrapKind,
        strikes: usize,
        expected: Option<TrapKind>,
    ) {
        let memo = TrapMemo::default();
        for _ in 0..strikes {
            memo.remember(Grammar::Json, Work::Parse, SOURCE, kind);
        }
        assert_eq!(memo.recall(Grammar::Json, Work::Parse, SOURCE), expected);
    }
}
