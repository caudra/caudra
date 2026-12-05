//! Runs JavaScript on a QuickJS guest compiled to wasm, under wasmtime.
//!
//! Every run starts from a snapshot of an initialized guest, with a virtual clock, a seeded random
//! source and UTC. Host calls become promises that the caller settles by id in any order. Limits
//! (interrupt polls, guest wall time, linear memory, host calls) end a run uncatchably.

mod checker;
mod compilation;
mod delivery;
mod digest;
mod durable;
mod engine;
mod fingerprint;
mod header;
mod host;
mod journal;
mod run;
mod splitmix;
mod syntax;
#[cfg(test)]
mod tests;
mod typescript;
mod value;

use std::time::Duration;

use serde::Deserialize;

pub use checker::{
    Category, Checked, Checker, Diagnostic, Location, ModuleEmit, ModuleImport, SourceMap,
};
pub use delivery::{Delivery, Divergence};
pub use digest::{HEX_DIGEST_LEN, canonical_json, sha256_hex};
pub use durable::{
    CallClass, CallPolicy, DurableError, DurableRun, Ending, JournalSink, Refusal, Step,
};
pub use engine::{Runtime, warm};
pub use fingerprint::Fingerprint;
pub use header::{Header, HeaderError, ScalarKind, parse_header};
pub use host::{CALL_AFTER_SETTLING, Stop, StopHandle, SyncHost};
pub use journal::{
    CallState, Entry, Journal, JournalDivergence, JournalError, MAX_HANDLE_BYTES,
    MAX_JOURNAL_BYTES, MAX_JOURNAL_ENTRIES, Settlement, Signature, StartRecord, Surface,
    request_digest, source_digest,
};
pub use run::{Image, Run, script_position};
pub use syntax::{SourceKind, SyntaxError};
pub use value::{MAX_SAFE_INTEGER, safe_integers};

const DEFAULT_POLLS: u64 = 100_000;
const DEFAULT_WALL_TIME: Duration = Duration::from_secs(30);
const DEFAULT_MEMORY_BYTES: usize = 64 << 20;
const DEFAULT_HOST_CALLS: u32 = 1_000;
const DEFAULT_STACK_BYTES: usize = 256 << 10;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the JavaScript guest module is invalid: {0}")]
    InvalidGuest(String),
    #[error("could not compile the JavaScript guest: {0}")]
    Compile(wasmtime::Error),
    #[error("could not start the epoch ticker thread: {0}")]
    Ticker(std::io::Error),
    #[error("could not instantiate the JavaScript guest: {0}")]
    Instantiate(wasmtime::Error),
    #[error("the prelude failed to initialize: {0}")]
    Prelude(String),
    #[error("the snapshot needs {snapshot} bytes but the memory limit is {limit} bytes")]
    SnapshotTooLarge { snapshot: usize, limit: usize },
    #[error("the guest trapped: {0}")]
    Trap(wasmtime::Error),
    #[error("a host import panicked; the run was discarded")]
    HostPanic,
    #[error("the guest failed: {0}")]
    Guest(String),
    #[error("the guest reported a termination the host did not request")]
    UnexplainedTermination,
    #[error("no pending host call has id {0}")]
    UnknownCall(u32),
    #[error("the run already started a script")]
    AlreadyStarted,
    #[error("the run has not started or has already ended")]
    Ended,
    #[error("the TypeScript declarations do not compile:\n{}", checker::render(.0))]
    Declarations(Vec<Diagnostic>),
    #[error("the type checker was stopped: {0:?}")]
    CheckerStopped(Termination),
    #[error("the type checker failed: {0}")]
    Checker(String),
    #[error("could not start the type checker thread: {0}")]
    CheckerThread(std::io::Error),
    #[error("the script does not compile: {0}")]
    Syntax(SyntaxError),
    #[error("the syntax check was stopped: {0:?}")]
    SyntaxCheckStopped(Termination),
    #[error("the replay diverged from its recording: {0}")]
    Divergence(Divergence),
    #[error("recorded delivery {index} has seq {seq}; seqs must run densely from 0")]
    InvalidRecording { index: usize, seq: u32 },
}

/// What a check is doing, for a live status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the guest module to compile.
    InitializingRuntime,
    /// Loading TypeScript and the declarations into a checker snapshot; first use only.
    LoadingChecker,
    TypeChecking,
    StrippingTypes,
}

impl Phase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::InitializingRuntime => "initializing runtime",
            Self::LoadingChecker => "loading checker",
            Self::TypeChecking => "type-checking",
            Self::StrippingTypes => "stripping types",
        }
    }
}

/// Receives [`Phase`] changes. Publishing must not block: a missed phase only costs a frame of
/// the status line.
pub trait PhaseSink: Send + Sync {
    fn publish(&self, phase: Phase);
}

impl<F: Fn(Phase) + Send + Sync> PhaseSink for F {
    fn publish(&self, phase: Phase) {
        self(phase);
    }
}

/// Bounds for one run. All of them are part of the [`Fingerprint`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Limits {
    /// QuickJS interrupt polls (one per ~10,000 bytecode operations): the deterministic budget.
    pub polls: u64,
    /// Wall time spent inside the guest across the run, enforced by epoch interruption.
    pub wall_time: Duration,
    /// Linear memory cap. Growing past it traps and ends the run. A quarter of it bounds the
    /// host call names and arguments the host holds until their calls settle; a call past that
    /// also ends the run as [`Termination::MemoryCap`], before its text is copied.
    pub memory_bytes: usize,
    /// Host calls the run may start.
    pub host_calls: u32,
    /// QuickJS stack limit; deep recursion past it throws a catchable `RangeError`.
    pub stack_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            polls: DEFAULT_POLLS,
            wall_time: DEFAULT_WALL_TIME,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            host_calls: DEFAULT_HOST_CALLS,
            stack_bytes: DEFAULT_STACK_BYTES,
        }
    }
}

/// Inputs that make a run reproducible: replaying with the same options and settlements gives the
/// same host calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOptions {
    pub seed: u64,
    pub start_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallId(pub u32);

/// A host call the script started. Its promise stays pending until [`Run::settle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCall {
    pub id: CallId,
    pub name: String,
    pub args: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Termination {
    PollBudget,
    WallTime,
    MemoryCap,
    HostCallCap,
    /// Native recursion (getters, JSON nesting) outran the wasm stack before QuickJS's own stack
    /// check could throw a catchable `RangeError`.
    StackOverflow,
    Cancelled,
    /// The [`SyncHost`] returned a [`Stop`].
    Host(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Pending,
    /// The JSON of the returned value, or `None` for `undefined`.
    Fulfilled(Option<String>),
    Rejected(String),
    Terminated(Termination),
}

/// What one step of a run did: the host calls it started and where the script stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub calls: Vec<HostCall>,
    pub state: State,
    /// Set on the one step that ends the run: the script settled and no host call it made is
    /// outstanding. `None` on every other step, and when describing them ended the run, which
    /// `state` then says.
    pub unhandled: Option<Unhandled>,
}

impl Progress {
    /// This step and the `next` one taken as one.
    fn then(mut self, next: Self) -> Self {
        self.calls.extend(next.calls);
        Self {
            calls: self.calls,
            state: next.state,
            unhandled: self.unhandled.or(next.unhandled),
        }
    }
}

/// Promises that rejected while nothing handled them and never gained a handler, the script's own
/// promise excluded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Unhandled {
    /// The first rejections' reasons in rejection order, each described as a rejected script's
    /// would be and cut to 4 KiB.
    pub reasons: Vec<String>,
    /// How many rejected past those.
    pub more: usize,
}
