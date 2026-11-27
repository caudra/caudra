use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::abi::Grammar;
use crate::error::TrapKind;

/// Sources the memo remembers before it forgets the oldest.
pub(crate) const TRAP_MEMO_ENTRIES: usize = 1024;

type Key = (Grammar, u64);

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
    kinds: HashMap<Key, TrapKind>,
    order: VecDeque<Key>,
}

impl TrapMemo {
    pub(crate) fn recall(&self, grammar: Grammar, source: &[u8]) -> Option<TrapKind> {
        if !self.occupied.load(Ordering::Acquire) {
            return None;
        }
        let key = key(grammar, source);
        self.lock().kinds.get(&key).copied()
    }

    pub(crate) fn remember(&self, grammar: Grammar, source: &[u8], kind: TrapKind) {
        let key = key(grammar, source);
        let mut entries = self.lock();
        if entries.kinds.insert(key, kind).is_none() {
            entries.order.push_back(key);
        }
        while entries.order.len() > TRAP_MEMO_ENTRIES {
            if let Some(oldest) = entries.order.pop_front() {
                entries.kinds.remove(&oldest);
            }
        }
        self.occupied.store(true, Ordering::Release);
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn key(grammar: Grammar, source: &[u8]) -> Key {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    (grammar, hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::{TRAP_MEMO_ENTRIES, TrapMemo};
    use crate::abi::Grammar;
    use crate::error::TrapKind;

    #[test]
    fn the_memo_forgets_the_oldest_source_past_its_bound() {
        let memo = TrapMemo::default();
        let sources: Vec<Vec<u8>> = (0..=TRAP_MEMO_ENTRIES)
            .map(|index| index.to_le_bytes().to_vec())
            .collect();
        for source in &sources {
            memo.remember(Grammar::Json, source, TrapKind::Unreachable);
        }
        assert_eq!(memo.recall(Grammar::Json, &sources[0]), None);
        assert_eq!(
            memo.recall(Grammar::Json, &sources[TRAP_MEMO_ENTRIES]),
            Some(TrapKind::Unreachable)
        );
        assert_eq!(
            memo.recall(Grammar::Yaml, &sources[TRAP_MEMO_ENTRIES]),
            None
        );
    }
}
