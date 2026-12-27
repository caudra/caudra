//! Relaying a timed stream allocates nothing per delta. A counting global
//! allocator would count every test of the crate's unit binary, so this
//! property lives in a binary of its own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use caudra_config::spaces::SpaceContext;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::timing::timed_for_tests;
use caudra_providers::{
    AgentError, CacheKey, Message, Model, ModelInfo, ProviderEvent, RequestOptions, StreamResponse,
    install_timing_sink,
};
use flume::Sender;
use serde_json::Value;

const SLUG: &str = "anthropic";
const SPEC: &str = "anthropic/claude-sonnet-4-5";
const DELTAS: usize = 1024;
/// What a reply may allocate more than another, however many deltas it has.
/// Two queues may double once, and asking and charging the space may start a
/// thread or wait for one.
const PER_REPLY: usize = 32;

#[global_allocator]
static COUNTING: Counting = Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

fn count_allocation() {
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_allocation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_allocation();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Streams as many empty text deltas as it holds, then answers.
struct Deltas(Arc<AtomicUsize>);

impl Provider for Deltas {
    fn stream_message<'a>(
        &'a self,
        _model: &'a Model,
        _messages: &'a [Message],
        _system: &'a str,
        _tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        _opts: RequestOptions,
        _cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            for _ in 0..self.0.load(Ordering::Relaxed) {
                event_tx.send(ProviderEvent::TextDelta {
                    text: String::new(),
                })?;
            }
            Ok(StreamResponse::default())
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct Relay {
    provider: Box<dyn Provider>,
    deltas: Arc<AtomicUsize>,
    model: Model,
}

impl Relay {
    fn allocations(&self, deltas: usize) -> usize {
        self.deltas.store(deltas, Ordering::Relaxed);
        let (caller, _forwarded) = flume::unbounded();
        let before = allocations();
        smol::block_on(self.provider.stream_message(
            &self.model,
            &[],
            "",
            &Value::Null,
            &caller,
            RequestOptions {
                space: Some(SpaceContext::detached()),
                ..RequestOptions::default()
            },
            None,
        ))
        .unwrap();
        allocations() - before
    }
}

#[test]
fn relaying_deltas_allocates_nothing_per_delta() {
    let (sink, _timings) = flume::unbounded();
    install_timing_sink(sink);
    let deltas = Arc::new(AtomicUsize::new(0));
    let relay = Relay {
        provider: timed_for_tests(SLUG, Box::new(Deltas(Arc::clone(&deltas)))),
        deltas,
        model: Model::from_spec(SPEC).unwrap(),
    };
    relay.allocations(1);
    let fewer = relay.allocations(DELTAS);
    let more = relay.allocations(DELTAS * 2);

    assert!(
        more.saturating_sub(fewer) <= PER_REPLY,
        "{DELTAS} more deltas cost {} more allocations",
        more.saturating_sub(fewer)
    );
}
