use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_io::Timer;
use async_trait::async_trait;
use futures_lite::future;
use thiserror::Error;

use crate::question_set::{bounded_json, request_hash};
use crate::wire::{DecisionRequest, DecisionResponse, MAX_RESPONSE_BYTES, Usage};

pub const MAX_CACHE_ENTRIES: usize = 256;
pub const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// What one reply from the endpoint was billed for, read before the answers
/// are checked, so a reply that is refused, invalid or late still counts.
#[derive(Clone, Debug, PartialEq)]
pub struct Billed {
    pub model: String,
    pub usage: Usage,
    pub latency: ReplyLatency,
}

/// How long the attempt that drew a reply took, from just before it was
/// sent: a retry's backoff never counts.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplyLatency {
    /// Until the response head arrived.
    pub head: Duration,
    /// Until the whole body was read.
    pub done: Duration,
    /// Requests to the same client in flight when this one was sent,
    /// counting itself.
    pub in_flight: u32,
}

/// Where an engine reports each billed reply as it arrives.
pub trait Meter: Send + Sync {
    fn billed(&self, billed: Billed);
}

/// A meter for callers that book nothing.
pub struct Unmetered;

impl Meter for Unmetered {
    fn billed(&self, _: Billed) {}
}

/// `answer` is when the caller stops waiting. A request already sent may read
/// its reply until `linger`, so its usage can still be metered, but no new
/// attempt starts after `answer`, nor once the caller abandons the call.
#[derive(Clone, Debug)]
pub struct Deadlines {
    pub answer: Instant,
    pub linger: Instant,
    abandoned: Arc<AtomicBool>,
}

impl Deadlines {
    pub fn new(answer: Instant, linger: Instant) -> Self {
        Self {
            answer,
            linger,
            abandoned: Arc::default(),
        }
    }

    pub fn at(deadline: Instant) -> Self {
        Self::new(deadline, deadline)
    }

    /// Says the caller stopped waiting before `answer`, so a retry it would
    /// never read is not sent. Shared by every clone.
    pub fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    pub fn is_abandoned(&self) -> bool {
        self.abandoned.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum DecisionError {
    #[error("decision engine is unreachable")]
    Unreachable,
    #[error("decision engine deadline exceeded")]
    Timeout,
    /// `retry_after` is the wait the server asked for, when it named one,
    /// and `detail` its own message, bounded, with the key redacted.
    #[error("decision engine returned HTTP {status}{}", detail.as_ref().map(|detail| format!(": {detail}")).unwrap_or_default())]
    Http {
        status: u16,
        retry_after: Option<Duration>,
        detail: Option<String>,
    },
    #[error("decision engine refused the request")]
    Refused,
    #[error("invalid decision response: {0}")]
    Invalid(&'static str),
    #[error("decision request rejected: {0}")]
    Rejected(&'static str),
    /// The space the request was made in does not let it out, for this reason.
    #[error("{0}")]
    Blocked(String),
}

/// What an engine reads beside text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    /// Images after the state.
    pub images: bool,
}

#[async_trait]
pub trait DecisionEngine: Send + Sync {
    /// Text only unless the engine says otherwise.
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError>;

    /// `decide`, reporting every billed reply to `meter`. An engine that only
    /// implements `decide` meters the answers it returns, timed as one
    /// attempt from the call.
    async fn decide_metered(
        &self,
        request: &DecisionRequest,
        deadlines: Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        let started = Instant::now();
        let response = self.decide(request, deadlines.answer).await?;
        if !response.cache_hit {
            let elapsed = started.elapsed();
            meter.billed(Billed {
                model: response.model.clone(),
                usage: response.usage.clone(),
                latency: ReplyLatency {
                    head: elapsed,
                    done: elapsed,
                    in_flight: 1,
                },
            });
        }
        Ok(response)
    }
}

#[async_trait]
impl<E: DecisionEngine + ?Sized> DecisionEngine for Arc<E> {
    fn capabilities(&self) -> Capabilities {
        self.as_ref().capabilities()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        self.as_ref().decide(request, deadline).await
    }

    async fn decide_metered(
        &self,
        request: &DecisionRequest,
        deadlines: Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        self.as_ref()
            .decide_metered(request, deadlines, meter)
            .await
    }
}

pub struct CachedDecisionEngine<E> {
    inner: E,
    capacity: usize,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<String, Vec<u8>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl<E: DecisionEngine> CachedDecisionEngine<E> {
    pub fn new(inner: E, capacity: usize) -> Self {
        Self {
            inner,
            capacity: capacity.min(MAX_CACHE_ENTRIES),
            cache: Mutex::new(Cache::default()),
        }
    }

    pub fn clear(&self) {
        *self.cache.lock().unwrap_or_else(|error| error.into_inner()) = Cache::default();
    }
}

#[async_trait]
impl<E: DecisionEngine> DecisionEngine for CachedDecisionEngine<E> {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        self.decide_metered(request, Deadlines::at(deadline), &Unmetered)
            .await
    }

    /// A late reply that validates is still cached, so the next identical
    /// call gets what was already paid for.
    async fn decide_metered(
        &self,
        request: &DecisionRequest,
        deadlines: Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        let deadline = deadlines.answer;
        let linger = deadlines.linger;
        check_deadline(deadline)?;
        request.validate()?;
        let key = request_hash(request)?;
        check_deadline(deadline)?;
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .get(&key)
            .cloned();
        if let Some(bytes) = cached {
            let mut response: DecisionResponse = serde_json::from_slice(&bytes)
                .map_err(|_| DecisionError::Invalid("cached response cannot be decoded"))?;
            response.cache_hit = true;
            check_deadline(deadline)?;
            return Ok(response);
        }
        let response = future::race(
            self.inner.decide_metered(request, deadlines, meter),
            async {
                Timer::at(linger).await;
                Err(DecisionError::Timeout)
            },
        )
        .await?;
        response.validate_for(request)?;
        if self.capacity > 0 {
            let bytes = bounded_json(&response, MAX_RESPONSE_BYTES)
                .map_err(|_| DecisionError::Invalid("response exceeds the byte limit"))?;
            let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
            if !cache.entries.contains_key(&key) {
                while cache.entries.len() >= self.capacity
                    || cache.bytes + bytes.len() > MAX_CACHE_BYTES
                {
                    let Some(oldest) = cache.order.pop_front() else {
                        break;
                    };
                    if let Some(old) = cache.entries.remove(&oldest) {
                        cache.bytes -= old.len();
                    }
                }
                cache.bytes += bytes.len();
                cache.order.push_back(key.clone());
                cache.entries.insert(key, bytes);
            }
        }
        check_deadline(deadline)?;
        Ok(response)
    }
}

pub(crate) fn check_deadline(deadline: Instant) -> Result<(), DecisionError> {
    if Instant::now() >= deadline {
        Err(DecisionError::Timeout)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use futures_lite::future;
    use serde_json::json;
    use test_case::test_case;

    use super::{
        Billed, CachedDecisionEngine, Capabilities, Deadlines, DecisionEngine, DecisionError,
        MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, Meter,
    };
    use crate::wire::{
        DecisionImage, DecisionRequest, DecisionResponse, ImageDetail, ImageType,
        tests::{PAGE, image, request, response},
    };

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    #[derive(Default)]
    struct FakeEngine {
        calls: AtomicUsize,
        invalid: bool,
        fail: bool,
    }

    #[async_trait]
    impl DecisionEngine for FakeEngine {
        async fn decide(
            &self,
            _: &DecisionRequest,
            _: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                return Err(DecisionError::Unreachable);
            }
            let mut response = response();
            if self.invalid {
                response.answers.clear();
            }
            Ok(response)
        }
    }

    #[test]
    fn cache_keys_include_model_state_and_questions() {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(FakeEngine::default(), MAX_CACHE_ENTRIES);
            let mut request = request();
            let deadline = Instant::now() + TEST_TIMEOUT;
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
            assert!(cache.decide(&request, deadline).await.unwrap().cache_hit);
            request.model = "multilingual".into();
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
            request.state = json!({"command":"git diff"});
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
            request.questions.get_mut("writes").unwrap().instructions = json!("Does this write?");
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
            assert_eq!(cache.inner.calls.load(Ordering::Relaxed), 4);
            cache.clear();
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
        });
    }

    #[test_case(|image| image.bytes = b"other".as_slice().into(); "bytes")]
    #[test_case(|image| image.id = "other".into(); "id")]
    #[test_case(|image| image.detail = ImageDetail::High; "detail")]
    #[test_case(|image| image.media_type = ImageType::Jpeg; "media_type")]
    fn cache_keys_include_each_image(change: fn(&mut DecisionImage)) {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(FakeEngine::default(), MAX_CACHE_ENTRIES);
            let mut request = request();
            request.images = vec![image(PAGE)];
            let deadline = Instant::now() + TEST_TIMEOUT;
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
            assert!(cache.decide(&request, deadline).await.unwrap().cache_hit);
            change(&mut request.images[0]);
            assert!(!cache.decide(&request, deadline).await.unwrap().cache_hit);
        });
    }

    struct Seeing;

    #[async_trait]
    impl DecisionEngine for Seeing {
        fn capabilities(&self) -> Capabilities {
            Capabilities { images: true }
        }

        async fn decide(
            &self,
            _: &DecisionRequest,
            _: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            Err(DecisionError::Unreachable)
        }
    }

    #[test]
    fn wrappers_report_the_inner_capabilities() {
        let engine: Arc<dyn DecisionEngine> =
            Arc::new(CachedDecisionEngine::new(Seeing, MAX_CACHE_ENTRIES));
        assert_eq!(engine.capabilities(), Seeing.capabilities());
        assert_eq!(
            FakeEngine::default().capabilities(),
            Capabilities::default()
        );
    }

    #[test_case(0; "disabled")]
    #[test_case(1; "evicted")]
    fn cache_capacity_is_bounded(capacity: usize) {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(FakeEngine::default(), capacity);
            let first = request();
            let mut second = first.clone();
            second.state = json!("different");
            let deadline = Instant::now() + TEST_TIMEOUT;
            cache.decide(&first, deadline).await.unwrap();
            cache.decide(&second, deadline).await.unwrap();
            assert!(!cache.decide(&first, deadline).await.unwrap().cache_hit);
            let state = cache.cache.lock().unwrap();
            assert!(state.entries.len() <= capacity);
            assert!(state.bytes <= MAX_CACHE_BYTES);
        });
    }

    #[test_case(true, false; "invalid_response")]
    #[test_case(false, true; "transport_failure")]
    fn failures_are_not_cached(invalid: bool, fail: bool) {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(
                FakeEngine {
                    invalid,
                    fail,
                    ..FakeEngine::default()
                },
                1,
            );
            let deadline = Instant::now() + TEST_TIMEOUT;
            assert!(cache.decide(&request(), deadline).await.is_err());
            assert!(cache.decide(&request(), deadline).await.is_err());
            assert_eq!(cache.inner.calls.load(Ordering::Relaxed), 2);
            assert!(cache.cache.lock().unwrap().entries.is_empty());
        });
    }

    #[derive(Default)]
    struct Counted(AtomicUsize);

    impl Meter for Counted {
        fn billed(&self, _: Billed) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn only_a_cache_miss_is_metered() {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(FakeEngine::default(), 1);
            let meter = Counted::default();
            let deadlines = || Deadlines::at(Instant::now() + TEST_TIMEOUT);
            for _ in 0..2 {
                cache
                    .decide_metered(&request(), deadlines(), &meter)
                    .await
                    .unwrap();
            }
            assert_eq!(meter.0.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn expired_deadline_does_not_use_cached_result() {
        future::block_on(async {
            let cache = CachedDecisionEngine::new(FakeEngine::default(), 1);
            cache
                .decide(&request(), Instant::now() + TEST_TIMEOUT)
                .await
                .unwrap();
            assert_eq!(
                cache.decide(&request(), Instant::now()).await,
                Err(DecisionError::Timeout)
            );
            assert_eq!(cache.inner.calls.load(Ordering::Relaxed), 1);
        });
    }
}
