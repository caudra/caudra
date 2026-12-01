use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use wasmtime::{Caller, Engine, Linker, ResourceLimiter, StoreLimits, StoreLimitsBuilder};

use crate::splitmix::SplitMix;
use crate::{CallId, HostCall, Termination};

const IMPORT_MODULE: &str = "caudra";
const CLOCK_MODULE: &str = "env";
const CLOCK_IMPORT: &str = "__rquickjs_host_now_us";
const MEMORY_EXPORT: &str = "memory";
const HOST_STOP: i64 = -1;
const POLL_CONTINUE: i32 = 0;
const POLL_STOP: i32 = 1;
const HOST_PANIC: &str = "a host import panicked";
const MISSING_MEMORY: &str = "the guest exports no linear memory";
const OUT_OF_BOUNDS: &str = "the guest passed a buffer outside its memory";
const NOT_UTF8: &str = "the guest passed text that is not UTF-8";
/// The share of the memory cap the host may hold as names and arguments of unsettled host calls.
pub(crate) const UNSETTLED_SHARE: usize = 4;
/// Why a run ended that called the host while the runtime read out its unhandled rejections,
/// after the script settled.
pub const CALL_AFTER_SETTLING: &str = "the script called the host after it settled";

/// Answers the guest's synchronous host calls (`__sync` in the prelude) while the guest waits.
pub trait SyncHost: Send {
    /// Returns the reply text for the prelude, or a [`Stop`] that ends the run uncatchably.
    fn call(&mut self, name: &str, args: &str) -> Result<String, Stop>;
}

impl<F: FnMut(&str, &str) -> Result<String, Stop> + Send> SyncHost for F {
    fn call(&mut self, name: &str, args: &str) -> Result<String, Stop> {
        self(name, args)
    }
}

/// A host-requested end of the run, such as `skip()` or `done()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub reason: String,
}

/// Ends a run from another thread. The run stops at its next interrupt poll or epoch tick.
#[derive(Debug, Clone, Default)]
pub struct StopHandle(Arc<AtomicBool>);

impl StopHandle {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub(crate) struct HostState {
    limits: StoreLimits,
    sync: Box<dyn SyncHost>,
    pub(crate) stop: StopHandle,
    pub(crate) clock_micros: u64,
    rng: SplitMix,
    pub(crate) polls: u64,
    poll_budget: u64,
    host_call_cap: u32,
    pub(crate) next_call: u32,
    pub(crate) issued: Vec<HostCall>,
    /// Unsettled call ids with the bytes of their name and arguments.
    outstanding: BTreeMap<u32, usize>,
    unsettled_bytes: usize,
    unsettled_budget: usize,
    reply: Vec<u8>,
    pub(crate) deadline: Instant,
    pub(crate) termination: Option<Termination>,
    pub(crate) panicked: bool,
    /// Set once the script settled with no call outstanding: a host call ends the run then.
    pub(crate) settled: bool,
}

pub(crate) struct HostConfig {
    pub(crate) memory_bytes: usize,
    pub(crate) poll_budget: u64,
    pub(crate) host_call_cap: u32,
    pub(crate) seed: u64,
    pub(crate) clock_micros: u64,
}

impl HostState {
    pub(crate) fn new(config: HostConfig, sync: Box<dyn SyncHost>) -> Self {
        Self {
            limits: StoreLimitsBuilder::new()
                .memory_size(config.memory_bytes)
                .trap_on_grow_failure(true)
                .build(),
            sync,
            stop: StopHandle::default(),
            clock_micros: config.clock_micros,
            rng: SplitMix::new(config.seed),
            polls: 0,
            poll_budget: config.poll_budget,
            host_call_cap: config.host_call_cap,
            next_call: 0,
            issued: Vec::new(),
            outstanding: BTreeMap::new(),
            unsettled_bytes: 0,
            unsettled_budget: config.memory_bytes / UNSETTLED_SHARE,
            reply: Vec::new(),
            deadline: Instant::now(),
            termination: None,
            panicked: false,
            settled: false,
        }
    }

    pub(crate) fn allow_polls(&mut self, polls: u64) {
        self.poll_budget = self.polls.saturating_add(polls);
    }

    pub(crate) fn end(&mut self, termination: Termination) {
        self.termination.get_or_insert(termination);
    }

    fn poll(&mut self) -> i32 {
        self.polls += 1;
        if self.stop.requested() {
            self.end(Termination::Cancelled);
        } else if self.polls > self.poll_budget {
            self.end(Termination::PollBudget);
        }
        if self.termination.is_some() {
            POLL_STOP
        } else {
            POLL_CONTINUE
        }
    }

    /// Whether the host may copy `bytes` more of guest text on top of the unsettled calls it
    /// holds. A refusal ends the run as [`Termination::MemoryCap`] before anything is copied.
    fn admit(&mut self, bytes: usize) -> bool {
        let fits = self
            .unsettled_bytes
            .checked_add(bytes)
            .is_some_and(|held| held <= self.unsettled_budget);
        if !fits {
            self.end(Termination::MemoryCap);
        }
        fits
    }

    /// Whether the guest may call the host now: never once the script settled, which ends the
    /// run, nor once the run is ending.
    fn callable(&mut self) -> bool {
        if self.settled {
            self.end(Termination::Host(CALL_AFTER_SETTLING.to_owned()));
        }
        self.termination.is_none()
    }

    /// Reserves an id and `bytes` of the unsettled budget for a call, or ends the run.
    fn reserve_call(&mut self, bytes: usize) -> Option<u32> {
        if !self.callable() {
            return None;
        }
        if self.next_call >= self.host_call_cap {
            self.end(Termination::HostCallCap);
            return None;
        }
        if !self.admit(bytes) {
            return None;
        }
        let id = self.next_call;
        self.next_call += 1;
        self.outstanding.insert(id, bytes);
        self.unsettled_bytes += bytes;
        Some(id)
    }

    /// Marks call `id` settled and releases its share of the budget. False if it was not
    /// outstanding.
    pub(crate) fn settle(&mut self, id: u32) -> bool {
        let Some(bytes) = self.outstanding.remove(&id) else {
            return false;
        };
        self.unsettled_bytes -= bytes;
        true
    }

    pub(crate) fn is_outstanding(&self, id: u32) -> bool {
        self.outstanding.contains_key(&id)
    }

    fn sync(&mut self, name: &str, args: &str) -> i64 {
        match self.sync.call(name, args) {
            Ok(reply) => {
                self.reply = reply.into_bytes();
                self.reply.len() as i64
            }
            Err(stop) => {
                self.end(Termination::Host(stop.reason));
                HOST_STOP
            }
        }
    }
}

impl ResourceLimiter for HostState {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let grown = self.limits.memory_growing(current, desired, maximum);
        if grown.is_err() {
            self.end(Termination::MemoryCap);
        }
        grown
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.limits.table_growing(current, desired, maximum)
    }
}

fn guarded<T>(
    caller: &mut Caller<'_, HostState>,
    body: impl FnOnce(&mut Caller<'_, HostState>) -> wasmtime::Result<T>,
) -> wasmtime::Result<T> {
    match catch_unwind(AssertUnwindSafe(|| body(caller))) {
        Ok(result) => result,
        Err(_) => {
            caller.data_mut().panicked = true;
            Err(wasmtime::Error::msg(HOST_PANIC))
        }
    }
}

fn memory(caller: &mut Caller<'_, HostState>) -> wasmtime::Result<wasmtime::Memory> {
    caller
        .get_export(MEMORY_EXPORT)
        .and_then(wasmtime::Extern::into_memory)
        .ok_or_else(|| wasmtime::Error::msg(MISSING_MEMORY))
}

fn text_bytes(name_len: i32, args_len: i32) -> usize {
    (name_len as u32 as usize).saturating_add(args_len as u32 as usize)
}

fn read_text(caller: &mut Caller<'_, HostState>, ptr: i32, len: i32) -> wasmtime::Result<String> {
    let memory = memory(caller)?;
    let start = ptr as u32 as usize;
    let bytes = memory
        .data(&caller)
        .get(start..start.saturating_add(len as u32 as usize))
        .ok_or_else(|| wasmtime::Error::msg(OUT_OF_BOUNDS))?;
    String::from_utf8(bytes.to_vec()).map_err(|_| wasmtime::Error::msg(NOT_UTF8))
}

fn write_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, bytes: &[u8]) -> wasmtime::Result<()> {
    let memory = memory(caller)?;
    memory
        .write(caller, ptr as u32 as usize, bytes)
        .map_err(|_| wasmtime::Error::msg(OUT_OF_BOUNDS))
}

pub(crate) fn linker(engine: &Engine) -> wasmtime::Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);
    linker.func_wrap(
        CLOCK_MODULE,
        CLOCK_IMPORT,
        |mut caller: Caller<'_, HostState>| -> wasmtime::Result<f64> {
            guarded(&mut caller, |caller| Ok(caller.data().clock_micros as f64))
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "host_call",
        |mut caller: Caller<'_, HostState>, name: i32, name_len: i32, args: i32, args_len: i32| {
            guarded(&mut caller, |caller| {
                let bytes = text_bytes(name_len, args_len);
                let Some(id) = caller.data_mut().reserve_call(bytes) else {
                    return Ok(HOST_STOP);
                };
                let name = read_text(caller, name, name_len)?;
                let args = read_text(caller, args, args_len)?;
                caller.data_mut().issued.push(HostCall {
                    id: CallId(id),
                    name,
                    args,
                });
                Ok(i64::from(id))
            })
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "host_sync",
        |mut caller: Caller<'_, HostState>, name: i32, name_len: i32, args: i32, args_len: i32| {
            guarded(&mut caller, |caller| {
                let state = caller.data_mut();
                if !state.callable() || !state.admit(text_bytes(name_len, args_len)) {
                    return Ok(HOST_STOP);
                }
                let name = read_text(caller, name, name_len)?;
                let args = read_text(caller, args, args_len)?;
                Ok(caller.data_mut().sync(&name, &args))
            })
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "host_take",
        |mut caller: Caller<'_, HostState>, destination: i32| {
            guarded(&mut caller, |caller| {
                let reply = std::mem::take(&mut caller.data_mut().reply);
                write_bytes(caller, destination, &reply)
            })
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "random_fill",
        |mut caller: Caller<'_, HostState>, destination: i32, len: i32| {
            guarded(&mut caller, |caller| {
                let bytes = caller.data_mut().rng.fill(len as u32 as usize);
                write_bytes(caller, destination, &bytes)
            })
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "interrupt",
        |mut caller: Caller<'_, HostState>| {
            guarded(&mut caller, |caller| Ok(caller.data_mut().poll()))
        },
    )?;
    Ok(linker)
}
