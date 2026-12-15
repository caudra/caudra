use std::sync::Arc;
use std::time::{Duration, Instant};

use wasmtime::{Memory, ResourceLimiter, Store, Trap, TypedFunc, UpdateDeadline};

use crate::delivery::{Deliveries, Delivery, Divergence};
use crate::digest::sha256_hex;
use crate::engine::Runtime;
use crate::fingerprint::Fingerprint;
use crate::host::{HostConfig, HostState, Stop, StopHandle, SyncHost};
use crate::syntax::{SourceKind, SyntaxError};
use crate::{CallId, Error, Limits, Progress, RunOptions, State, Termination, Unhandled};

const STATUS_OK: i32 = 0;
const STATUS_PENDING: i32 = 0;
const STATUS_FULFILLED: i32 = 1;
const STATUS_REJECTED: i32 = 2;
const STATUS_TERMINATED: i32 = 3;
const SETTLE_REJECTED: u32 = 0;
const SETTLE_FULFILLED: u32 = 1;
const WASM_PAGE_BYTES: usize = 64 << 10;
const MICROS_PER_MILLI: u64 = 1_000;
const EPOCH_TICKS: u64 = 1;
const MEMORY_EXPORT: &str = "memory";
const PREPARE_SEED: u64 = 0;
const PREPARE_CLOCK_MICROS: u64 = 0;
const PREPARE_HOST_CALLS: u32 = 0;
const COMPILE_POLLS: u64 = 0;
const FRAME_PREFIX: &str = "at ";
/// The name the guest gives the script it runs, as it appears in a stack frame.
const SCRIPT_FRAME: &str = "(source:";
/// What follows a function's name in a stack frame.
const CALLEE_END: &str = " (";
/// Lines the guest wraps above the script it runs.
const WRAPPER_LINES: u32 = 1;

struct Exports {
    alloc: TypedFunc<u32, u32>,
    free: TypedFunc<(u32, u32), ()>,
    init: TypedFunc<(u32, u32, u32), i32>,
    run: TypedFunc<(u32, u32), i32>,
    settle: TypedFunc<(u32, u32, u32, u32), i32>,
    compile: TypedFunc<(u32, u32, u32), i32>,
    drain: TypedFunc<(), i32>,
    state: TypedFunc<(), i32>,
    output_ptr: TypedFunc<(), u32>,
    output_len: TypedFunc<(), u32>,
    pending_calls: TypedFunc<(), u32>,
    unhandled: TypedFunc<(), i32>,
}

struct Guest {
    store: Store<HostState>,
    memory: Memory,
    exports: Exports,
    remaining: Duration,
    ended: bool,
}

impl Guest {
    fn instantiate(
        runtime: &Runtime,
        state: HostState,
        wall_time: Duration,
    ) -> Result<Self, Error> {
        let mut store = Store::new(runtime.engine(), state);
        store.limiter(|state| state as &mut dyn ResourceLimiter);
        store.epoch_deadline_callback(|mut context| {
            let state = context.data_mut();
            if state.stop.requested() {
                state.end(Termination::Cancelled);
            } else if Instant::now() >= state.deadline {
                state.end(Termination::WallTime);
            }
            Ok(match state.termination {
                Some(_) => UpdateDeadline::Interrupt,
                None => UpdateDeadline::Continue(EPOCH_TICKS),
            })
        });
        // Without a copy-on-write memory image (macOS, Windows), instantiating runs guest code.
        let started = Instant::now();
        store.data_mut().deadline = started + wall_time;
        store.set_epoch_deadline(EPOCH_TICKS);
        let instance = runtime
            .pre()
            .instantiate(&mut store)
            .map_err(Error::Instantiate)?;
        let memory = instance
            .get_memory(&mut store, MEMORY_EXPORT)
            .ok_or_else(|| Error::InvalidGuest("the guest exports no memory".to_owned()))?;
        let mut func = |name: &str| {
            instance
                .get_export(&mut store, name)
                .and_then(wasmtime::Extern::into_func)
                .ok_or_else(|| Error::InvalidGuest(format!("the guest does not export {name}")))
        };
        let (alloc, free, init, run, settle) = (
            func("guest_alloc")?,
            func("guest_free")?,
            func("guest_init")?,
            func("guest_run")?,
            func("guest_settle")?,
        );
        let (compile, drain, state, output_ptr, output_len, pending_calls, unhandled) = (
            func("guest_compile")?,
            func("guest_drain")?,
            func("guest_state")?,
            func("guest_output_ptr")?,
            func("guest_output_len")?,
            func("guest_pending_calls")?,
            func("guest_unhandled")?,
        );
        let typed = |error: wasmtime::Error| Error::InvalidGuest(error.to_string());
        let exports = Exports {
            alloc: alloc.typed(&store).map_err(typed)?,
            free: free.typed(&store).map_err(typed)?,
            init: init.typed(&store).map_err(typed)?,
            run: run.typed(&store).map_err(typed)?,
            settle: settle.typed(&store).map_err(typed)?,
            compile: compile.typed(&store).map_err(typed)?,
            drain: drain.typed(&store).map_err(typed)?,
            state: state.typed(&store).map_err(typed)?,
            output_ptr: output_ptr.typed(&store).map_err(typed)?,
            output_len: output_len.typed(&store).map_err(typed)?,
            pending_calls: pending_calls.typed(&store).map_err(typed)?,
            unhandled: unhandled.typed(&store).map_err(typed)?,
        };
        Ok(Self {
            store,
            memory,
            exports,
            remaining: wall_time.saturating_sub(started.elapsed()),
            ended: false,
        })
    }

    /// Runs one guest entry against the remaining wall time. `None` means a limit trapped the guest;
    /// the termination is recorded in the host state and the instance is unusable.
    fn call<R>(
        &mut self,
        entry: impl FnOnce(&mut Store<HostState>, &Exports, Memory) -> wasmtime::Result<R>,
    ) -> Result<Option<R>, Error> {
        if self.remaining.is_zero() {
            self.ended = true;
            self.store.data_mut().end(Termination::WallTime);
            return Ok(None);
        }
        let started = Instant::now();
        self.store.data_mut().deadline = started + self.remaining;
        self.store.set_epoch_deadline(EPOCH_TICKS);
        let result = entry(&mut self.store, &self.exports, self.memory);
        self.remaining = self.remaining.saturating_sub(started.elapsed());
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                self.ended = true;
                let state = self.store.data_mut();
                if state.panicked {
                    return Err(Error::HostPanic);
                }
                if error.downcast_ref::<Trap>() == Some(&Trap::StackOverflow) {
                    state.end(Termination::StackOverflow);
                }
                match state.termination {
                    Some(_) => Ok(None),
                    None => Err(Error::Trap(error)),
                }
            }
        }
    }

    fn call_with_text(
        &mut self,
        text: &str,
        entry: impl FnOnce(&mut Store<HostState>, &Exports, u32, u32) -> wasmtime::Result<i32>,
    ) -> Result<Option<i32>, Error> {
        self.call(|store, exports, memory| {
            let len = u32::try_from(text.len())?;
            let ptr = exports.alloc.call(&mut *store, len)?;
            memory.write(&mut *store, ptr as usize, text.as_bytes())?;
            let status = entry(&mut *store, exports, ptr, len)?;
            exports.free.call(&mut *store, (ptr, len))?;
            Ok(status)
        })
    }

    fn output(&mut self) -> Result<String, Error> {
        let span = self.call(|store, exports, _| {
            Ok((
                exports.output_ptr.call(&mut *store, ())? as usize,
                exports.output_len.call(&mut *store, ())? as usize,
            ))
        })?;
        let (ptr, len) = span.ok_or(Error::Ended)?;
        let bytes = self
            .memory
            .data(&self.store)
            .get(ptr..ptr + len)
            .ok_or_else(|| Error::Guest("the guest output lies outside its memory".to_owned()))?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| Error::Guest("the guest output is not UTF-8".to_owned()))
    }

    fn restore(&mut self, snapshot: &[u8]) -> Result<(), Error> {
        let current = self.memory.data_size(&self.store);
        let pages = snapshot.len().saturating_sub(current) / WASM_PAGE_BYTES;
        self.memory
            .grow(&mut self.store, pages as u64)
            .map_err(Error::Instantiate)?;
        self.memory.data_mut(&mut self.store)[..snapshot.len()].copy_from_slice(snapshot);
        Ok(())
    }
}

/// An initialized guest (prelude evaluated) captured as a memory snapshot. Every run restores it
/// into a fresh instance, so runs never share state.
#[derive(Clone)]
pub struct Image {
    runtime: Runtime,
    memory: Arc<[u8]>,
    fingerprint: Fingerprint,
}

impl Image {
    /// Evaluates `prelude` in a fresh guest and snapshots it. The prelude runs with `__call(name,
    /// argsJson)` and `__sync(name, argsJson)` on `globalThis`, which are removed afterwards, and
    /// must evaluate to a function that decodes a settled call's JSON into a value.
    pub fn prepare(runtime: &Runtime, prelude: &str, limits: Limits) -> Result<Self, Error> {
        let config = HostConfig {
            memory_bytes: limits.memory_bytes,
            poll_budget: limits.polls,
            host_call_cap: PREPARE_HOST_CALLS,
            seed: PREPARE_SEED,
            clock_micros: PREPARE_CLOCK_MICROS,
        };
        let mut guest = Guest::instantiate(
            runtime,
            HostState::new(config, Box::new(refuse_sync)),
            limits.wall_time,
        )?;
        let stack_bytes = u32::try_from(limits.stack_bytes)
            .map_err(|_| Error::Prelude("the stack limit does not fit the guest".to_owned()))?;
        let status = guest.call_with_text(prelude, |store, exports, ptr, len| {
            exports.init.call(store, (ptr, len, stack_bytes))
        })?;
        match status {
            Some(STATUS_OK) => {}
            Some(_) => return Err(Error::Prelude(guest.output()?)),
            None => {
                let termination = guest.store.data().termination.clone();
                return Err(Error::Prelude(format!(
                    "the prelude was stopped: {termination:?}"
                )));
            }
        }
        Ok(Self::from_snapshot(
            runtime,
            guest.memory.data(&guest.store).into(),
            sha256_hex(&[prelude.as_bytes()]),
            limits,
        ))
    }

    /// The image whose memory, after a prelude with SHA-256 `prelude_sha256` ran under `limits`,
    /// is `memory`.
    pub(crate) fn from_snapshot(
        runtime: &Runtime,
        memory: Arc<[u8]>,
        prelude_sha256: String,
        limits: Limits,
    ) -> Self {
        Self {
            fingerprint: Fingerprint {
                engine_sha256: runtime.engine_sha256().to_owned(),
                wasm_sha256: runtime.wasm_sha256().to_owned(),
                prelude_sha256,
                limits,
            },
            runtime: runtime.clone(),
            memory,
        }
    }

    pub fn fingerprint(&self) -> &Fingerprint {
        &self.fingerprint
    }

    #[cfg(test)]
    pub(crate) fn memory(&self) -> &[u8] {
        &self.memory
    }

    /// The memory of `run`, taken after its script settled, as an image with the same runtime and
    /// limits as this one.
    pub(crate) fn snapshot(&self, run: &Run) -> Self {
        Self {
            runtime: self.runtime.clone(),
            memory: run.guest.memory.data(&run.guest.store).into(),
            fingerprint: self.fingerprint.clone(),
        }
    }

    /// Restores the snapshot into a fresh instance. Call [`Run::start`] to run a script in it.
    pub fn instantiate(
        &self,
        options: RunOptions,
        sync: impl SyncHost + 'static,
    ) -> Result<Run, Error> {
        self.run(options, Box::new(sync), Deliveries::default())
    }

    /// Like [`Image::instantiate`], but the run applies settlements in the order `recorded` gives
    /// (as [`Run::deliveries`] logged it), holding early ones until their turn. Once the recording
    /// is exhausted, held and later settlements apply in arrival order, as in a live run.
    pub fn replay(
        &self,
        options: RunOptions,
        sync: impl SyncHost + 'static,
        recorded: Vec<Delivery>,
    ) -> Result<Run, Error> {
        self.run(options, Box::new(sync), Deliveries::replay(recorded)?)
    }

    /// Compiles `source` in a fresh instance without running it, so no host import is called.
    /// An early error comes back as [`Error::Syntax`].
    pub fn check_syntax(&self, source: &str, kind: SourceKind) -> Result<(), Error> {
        let limits = &self.fingerprint.limits;
        let config = HostConfig {
            memory_bytes: limits.memory_bytes,
            poll_budget: COMPILE_POLLS,
            host_call_cap: PREPARE_HOST_CALLS,
            seed: PREPARE_SEED,
            clock_micros: PREPARE_CLOCK_MICROS,
        };
        let mut guest = self.restored(config, Box::new(refuse_sync))?;
        let status = guest.call_with_text(source, |store, exports, ptr, len| {
            exports.compile.call(store, (ptr, len, kind.guest_flag()))
        })?;
        match status {
            Some(STATUS_OK) => Ok(()),
            Some(STATUS_REJECTED) => Err(Error::Syntax(SyntaxError::from_guest(
                &guest.output()?,
                source,
            ))),
            Some(_) => Err(Error::Guest(guest.output()?)),
            None => Err(guest
                .store
                .data()
                .termination
                .clone()
                .map_or(Error::UnexplainedTermination, Error::SyntaxCheckStopped)),
        }
    }

    fn run(
        &self,
        options: RunOptions,
        sync: Box<dyn SyncHost>,
        deliveries: Deliveries,
    ) -> Result<Run, Error> {
        let limits = &self.fingerprint.limits;
        let config = HostConfig {
            memory_bytes: limits.memory_bytes,
            poll_budget: limits.polls,
            host_call_cap: limits.host_calls,
            seed: options.seed,
            clock_micros: options.start_unix_ms.saturating_mul(MICROS_PER_MILLI),
        };
        Ok(Run {
            guest: self.restored(config, sync)?,
            started: false,
            deliveries,
        })
    }

    fn restored(&self, config: HostConfig, sync: Box<dyn SyncHost>) -> Result<Guest, Error> {
        let limits = &self.fingerprint.limits;
        if self.memory.len() > limits.memory_bytes {
            return Err(Error::SnapshotTooLarge {
                snapshot: self.memory.len(),
                limit: limits.memory_bytes,
            });
        }
        let mut guest = Guest::instantiate(
            &self.runtime,
            HostState::new(config, sync),
            limits.wall_time,
        )?;
        guest.restore(&self.memory)?;
        Ok(guest)
    }
}

fn refuse_sync(name: &str, _: &str) -> Result<String, Stop> {
    Err(Stop {
        reason: format!("{name} was called outside a running script"),
    })
}

/// One script run. Drop it to abandon the run; a terminated run accepts no more settlements.
pub struct Run {
    guest: Guest,
    started: bool,
    deliveries: Deliveries,
}

impl Run {
    /// Runs `source` as the body of an async function, so it may `await` and `return`, until it
    /// waits on host calls or settles.
    pub fn start(&mut self, source: &str) -> Result<Progress, Error> {
        if self.started {
            return Err(Error::AlreadyStarted);
        }
        self.started = true;
        let status = self
            .guest
            .call_with_text(source, |store, exports, ptr, len| {
                exports.run.call(store, (ptr, len))
            })?;
        let progress = self.step(status)?;
        self.check_next_delivery()?;
        Ok(progress)
    }

    /// Settles host call `id` with its JSON result (`Ok`) or an error message (`Err`), then runs
    /// the script until it waits again. A replayed run holds a settlement until the recording
    /// reaches it, then applies every held settlement that has become due.
    pub fn settle(&mut self, id: CallId, outcome: Result<&str, &str>) -> Result<Progress, Error> {
        if self.guest.ended || !self.started {
            return Err(Error::Ended);
        }
        if !self.guest.store.data_mut().settle(id.0) {
            return Err(Error::UnknownCall(id.0));
        }
        let consistent = self.deliveries.check_outcome(id, outcome.is_ok());
        self.diverged(consistent)?;
        let mut progress = None;
        if self.deliveries.is_due(id) {
            progress = Some(self.deliver(id, outcome)?);
        } else {
            self.deliveries.hold(id, outcome);
        }
        while !self.guest.ended
            && let Some((call, outcome)) = self.deliveries.take_due()
        {
            let outcome = outcome.as_ref().map(String::as_str).map_err(String::as_str);
            let next = self.deliver(call, outcome)?;
            progress = Some(match progress {
                Some(earlier) => earlier.then(next),
                None => next,
            });
        }
        let progress = match progress {
            Some(progress) => progress,
            None => self.step(Some(STATUS_OK))?,
        };
        self.check_next_delivery()?;
        Ok(progress)
    }

    /// Settlements in the order the run applied them, with dense seqs from 0. Pass them to
    /// [`Image::replay`] to apply settlements in the same order again.
    pub fn deliveries(&self) -> &[Delivery] {
        self.deliveries.applied()
    }

    fn deliver(&mut self, id: CallId, outcome: Result<&str, &str>) -> Result<Progress, Error> {
        let (ok, payload) = match outcome {
            Ok(json) => (SETTLE_FULFILLED, json),
            Err(message) => (SETTLE_REJECTED, message),
        };
        let status = self
            .guest
            .call_with_text(payload, |store, exports, ptr, len| {
                exports.settle.call(store, (id.0, ok, ptr, len))
            })?;
        self.deliveries.record(id, outcome.is_ok());
        self.step(status)
    }

    fn check_next_delivery(&mut self) -> Result<(), Error> {
        if self.guest.ended {
            return Ok(());
        }
        let state = self.guest.store.data();
        let available = self
            .deliveries
            .check_next(|call| state.is_outstanding(call.0));
        self.diverged(available)
    }

    /// A diverged run is discarded: it accepts no more settlements.
    fn diverged(&mut self, check: Result<(), Divergence>) -> Result<(), Error> {
        check.map_err(|divergence| {
            self.guest.ended = true;
            Error::Divergence(divergence)
        })
    }

    /// Moves the virtual clock that `Date` reads forward.
    pub fn advance_clock(&mut self, by: Duration) {
        let micros = u64::try_from(by.as_micros()).unwrap_or(u64::MAX);
        let clock = &mut self.guest.store.data_mut().clock_micros;
        *clock = clock.saturating_add(micros);
    }

    /// What `Date` reads now, in microseconds since the Unix epoch.
    pub fn clock_unix_micros(&self) -> u64 {
        self.guest.store.data().clock_micros
    }

    pub fn stop_handle(&self) -> StopHandle {
        self.guest.store.data().stop.clone()
    }

    /// Lets the run spend `polls` more interrupt polls and `wall_time` more guest time from now
    /// on, in place of what its limits left. A run that serves one request per host call renews
    /// its budget per request, so a long session is bounded per request rather than in total.
    pub fn reset_budget(&mut self, polls: u64, wall_time: Duration) {
        self.guest.store.data_mut().allow_polls(polls);
        self.guest.remaining = wall_time;
    }

    /// QuickJS interrupt polls so far, the unit of [`Limits::polls`].
    pub fn polls(&self) -> u64 {
        self.guest.store.data().polls
    }

    /// Host calls the script has made so far, which is also the id of its next one.
    pub fn calls_made(&self) -> u32 {
        self.guest.store.data().next_call
    }

    /// Host calls the guest still holds promises for.
    pub fn pending_calls(&mut self) -> Result<usize, Error> {
        self.guest
            .call(|store, exports, _| exports.pending_calls.call(store, ()))?
            .map(|count| count as usize)
            .ok_or(Error::Ended)
    }

    fn step(&mut self, status: Option<i32>) -> Result<Progress, Error> {
        let mut status = status;
        if status == Some(STATUS_OK) {
            status = self
                .guest
                .call(|store, exports, _| exports.drain.call(store, ()))?;
        }
        if status == Some(STATUS_OK) {
            status = self
                .guest
                .call(|store, exports, _| exports.state.call(store, ()))?;
        }
        let state = match (self.guest.store.data().termination.clone(), status) {
            (Some(termination), _) => State::Terminated(termination),
            (None, None | Some(STATUS_TERMINATED)) => {
                self.guest.ended = true;
                return Err(Error::UnexplainedTermination);
            }
            (None, Some(STATUS_PENDING)) => State::Pending,
            (None, Some(STATUS_FULFILLED)) => {
                let output = self.guest.output()?;
                State::Fulfilled((!output.is_empty()).then_some(output))
            }
            (None, Some(STATUS_REJECTED)) => State::Rejected(self.guest.output()?),
            (None, Some(_)) => {
                let message = self.guest.output()?;
                self.guest.ended = true;
                return Err(Error::Guest(message));
            }
        };
        if matches!(state, State::Terminated(_)) {
            self.guest.ended = true;
        }
        let calls = std::mem::take(&mut self.guest.store.data_mut().issued);
        let (state, unhandled) = match state {
            State::Fulfilled(_) | State::Rejected(_) if self.pending_calls()? == 0 => {
                let unhandled = self.unhandled()?;
                match self.guest.store.data().termination.clone() {
                    Some(termination) => {
                        self.guest.ended = true;
                        (State::Terminated(termination), None)
                    }
                    None => (state, unhandled),
                }
            }
            state => (state, None),
        };
        Ok(Progress {
            calls,
            state,
            unhandled,
        })
    }

    /// What the guest's rejection tracker holds once the run ended. `None` when describing it
    /// stopped the guest. A host call while describing ends the run, since nothing journals it.
    fn unhandled(&mut self) -> Result<Option<Unhandled>, Error> {
        self.guest.store.data_mut().settled = true;
        let status = self
            .guest
            .call(|store, exports, _| exports.unhandled.call(store, ()))?;
        if status != Some(STATUS_OK) || self.guest.store.data().termination.is_some() {
            return Ok(None);
        }
        serde_json::from_str(&self.guest.output()?)
            .map(Some)
            .map_err(|error| Error::Guest(format!("unreadable unhandled rejections: {error}")))
    }
}

/// The innermost frame of a stack in the source [`Run::start`] ran.
pub(crate) struct ScriptFrame<'a> {
    pub line: u32,
    pub column: u32,
    /// The function the frame was calling, as the frame above it names it.
    pub callee: Option<&'a str>,
}

/// The innermost frame of `stack` in the source [`Run::start`] ran, as the guest formats a
/// frame: `at <function> (source:<line>:<column>)`.
pub(crate) fn script_frame(stack: &str) -> Option<ScriptFrame<'_>> {
    let mut callee = None;
    for line in stack.lines() {
        let Some(frame) = line.trim_start().strip_prefix(FRAME_PREFIX) else {
            callee = None;
            continue;
        };
        let Some((_, position)) = frame.split_once(SCRIPT_FRAME) else {
            callee = frame.split_once(CALLEE_END).map(|(name, _)| name);
            continue;
        };
        let parsed = position
            .strip_suffix(')')
            .and_then(|position| position.split_once(':'))
            .and_then(|(line, column)| {
                let line = line.parse::<u32>().ok()?.checked_sub(WRAPPER_LINES)?;
                Some((line, column.parse().ok()?))
            });
        if let Some((line, column)) = parsed {
            return Some(ScriptFrame {
                line,
                column,
                callee,
            });
        }
    }
    None
}

/// The line and column of the innermost frame of `stack` in the source [`Run::start`] ran.
pub fn script_position(stack: &str) -> Option<(u32, u32)> {
    script_frame(stack).map(|frame| (frame.line, frame.column))
}
