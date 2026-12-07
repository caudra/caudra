//! Answers kept per connection and request, so a page that refreshes often
//! costs the service nothing while they are fresh, and a conditional request
//! once they are stale. Bounded by total bytes, least recently used first out.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lru::LruCache;

use crate::transport::{Request, Response};

const ETAG: &str = "etag";
pub const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// An answer larger than this is never kept, so one cannot evict the rest.
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const KEY_SEPARATOR: u8 = b'\n';

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    connection: String,
    request: Vec<u8>,
}

impl CacheKey {
    pub fn new(connection: &str, request: &Request) -> Self {
        let mut key = Vec::new();
        for part in [
            request.method.as_str().as_bytes(),
            request.url.as_str().as_bytes(),
            request.accept.as_bytes(),
            request.body.as_deref().unwrap_or_default(),
        ] {
            key.extend_from_slice(part);
            key.push(KEY_SEPARATOR);
        }
        for (name, value) in &request.extra {
            key.extend_from_slice(name.as_bytes());
            key.push(KEY_SEPARATOR);
            key.extend_from_slice(value.as_bytes());
            key.push(KEY_SEPARATOR);
        }
        Self {
            connection: connection.to_owned(),
            request: key,
        }
    }

    fn bytes(&self) -> usize {
        self.connection.len() + self.request.len()
    }
}

struct Entry {
    response: Response,
    etag: Option<String>,
    stored: Instant,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.response.body.len()
            + self
                .response
                .headers
                .iter()
                .map(|(name, value)| name.len() + value.len())
                .sum::<usize>()
    }
}

pub struct Kept {
    pub response: Response,
    pub etag: Option<String>,
    /// Young enough to answer without asking the service.
    pub fresh: bool,
}

struct Entries {
    lru: LruCache<CacheKey, Entry>,
    bytes: usize,
}

pub struct Cache {
    max_bytes: usize,
    entries: Mutex<Entries>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new(MAX_CACHE_BYTES)
    }
}

impl Cache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            entries: Mutex::new(Entries {
                lru: LruCache::unbounded(),
                bytes: 0,
            }),
        }
    }

    /// What was kept for `key`, fresh while younger than `fresh_for`.
    pub fn get(&self, key: &CacheKey, fresh_for: Duration) -> Option<Kept> {
        let mut entries = self.entries();
        let entry = entries.lru.get(key)?;
        Some(Kept {
            response: entry.response.clone(),
            etag: entry.etag.clone(),
            fresh: entry.stored.elapsed() < fresh_for,
        })
    }

    pub fn put(&self, key: CacheKey, response: &Response) {
        let entry = Entry {
            response: response.clone(),
            etag: response.header(ETAG).map(str::to_owned),
            stored: Instant::now(),
        };
        let bytes = key.bytes() + entry.bytes();
        let mut entries = self.entries();
        if let Some(previous) = entries.lru.pop(&key) {
            entries.bytes -= key.bytes() + previous.bytes();
        }
        if bytes > MAX_ENTRY_BYTES.min(self.max_bytes) {
            return;
        }
        while entries.bytes + bytes > self.max_bytes {
            let Some((evicted_key, evicted)) = entries.lru.pop_lru() else {
                break;
            };
            entries.bytes -= evicted_key.bytes() + evicted.bytes();
        }
        entries.bytes += bytes;
        entries.lru.put(key, entry);
    }

    /// The service confirmed the kept answer still holds.
    pub fn refresh(&self, key: &CacheKey) {
        if let Some(entry) = self.entries().lru.get_mut(key) {
            entry.stored = Instant::now();
        }
    }

    pub fn forget(&self, connection: &str) {
        let mut entries = self.entries();
        let gone: Vec<CacheKey> = entries
            .lru
            .iter()
            .filter(|(key, _)| key.connection == connection)
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            if let Some(entry) = entries.lru.pop(&key) {
                entries.bytes -= key.bytes() + entry.bytes();
            }
        }
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use url::Url;

    use super::*;

    const CONNECTION: &str = "one";
    const OTHER_CONNECTION: &str = "two";
    const ACCEPT: &str = "application/json";
    const FIRST: &str = "https://api.example.com/first";
    const SECOND: &str = "https://api.example.com/second";
    const BODY_BYTES: usize = 64;
    const ROOM_FOR_ONE: usize = 160;

    fn key(connection: &str, url: &str) -> CacheKey {
        CacheKey::new(connection, &Request::get(Url::parse(url).unwrap(), ACCEPT))
    }

    fn response() -> Response {
        Response::ok(Vec::new(), vec![0; BODY_BYTES])
    }

    #[test]
    fn the_least_recently_used_answer_leaves_first_when_full() {
        let cache = Cache::new(ROOM_FOR_ONE);
        cache.put(key(CONNECTION, FIRST), &response());

        cache.put(key(CONNECTION, SECOND), &response());

        assert!(cache.get(&key(CONNECTION, FIRST), Duration::MAX).is_none());
        assert!(cache.get(&key(CONNECTION, SECOND), Duration::MAX).is_some());
    }

    #[test]
    fn forgetting_a_connection_keeps_the_others() {
        let cache = Cache::default();
        cache.put(key(CONNECTION, FIRST), &response());
        cache.put(key(OTHER_CONNECTION, FIRST), &response());

        cache.forget(CONNECTION);

        assert!(cache.get(&key(CONNECTION, FIRST), Duration::MAX).is_none());
        assert!(
            cache
                .get(&key(OTHER_CONNECTION, FIRST), Duration::MAX)
                .is_some()
        );
    }

    #[test_case(Duration::ZERO, false; "stale_at_once")]
    #[test_case(Duration::MAX, true; "fresh_for_ever")]
    fn the_reader_decides_how_long_an_answer_stays_fresh(fresh_for: Duration, fresh: bool) {
        let cache = Cache::default();
        cache.put(key(CONNECTION, FIRST), &response());

        assert_eq!(
            cache.get(&key(CONNECTION, FIRST), fresh_for).unwrap().fresh,
            fresh
        );
    }
}
