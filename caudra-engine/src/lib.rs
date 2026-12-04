//! Engines: libraries that read untrusted content, each run in a short-lived child process of
//! this binary under a time limit and a memory cap. A job that computes without end, allocates
//! past its cap, or recurses past its stack ends that process, and the process that asked refuses
//! the job with the limit it passed. What the library prints stays in the child's output, which
//! never reaches this process's own.
//!
//! An engine is an [`EngineProcess`]: its [`Spec`], and the [`EngineProcess::answer`] that
//! turns a job and its parts into an answer and its parts, in any process. [`frame`] carries
//! both across, and [`process`] runs the child. An engine that keeps what it loaded across
//! requests is a [`session::SessionEngine`], whose child [`session::Session`] runs.

pub mod frame;
pub mod process;
pub mod session;
#[cfg(debug_assertions)]
pub mod testing;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::frame::Layout;
pub use self::process::{Slot, Slots, run_if_asked};

pub const MEBIBYTE: u64 = 1024 * 1024;

/// Whether this process runs every engine's jobs itself: by default in this crate's own tests.
static IN_PROCESS: AtomicBool = AtomicBool::new(cfg!(test));

/// Has this process run every engine's jobs itself from now on, for the tests of a crate that has
/// no `caudra` binary to start an engine from. Debug builds only.
#[cfg(debug_assertions)]
pub fn run_in_process() {
    IN_PROCESS.store(true, Ordering::Relaxed);
}

/// Whether this process runs every engine's jobs itself, as only a test that said so does.
pub fn in_process() -> bool {
    cfg!(debug_assertions) && IN_PROCESS.load(Ordering::Relaxed)
}

/// The time and memory a job may take. Each system holds the engine to the memory cap its own
/// way: Linux limits its data segment, macOS has mimalloc reserve the cap when the engine starts
/// and take no more, and Windows limits the memory its job commits. Past the cap an allocation
/// fails, and the engine aborts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Limits {
    pub time: Duration,
    /// Bytes of memory the engine's process may commit, its stack included.
    pub memory: u64,
}

/// What sets one engine apart from another.
pub struct Spec {
    /// The hidden subcommand that runs the engine.
    pub command: &'static str,
    /// The engine as a debug log names it.
    pub name: &'static str,
    /// The name of the thread a job runs on.
    pub thread: &'static str,
    /// The limits every job of this binary's own engines runs within, and that no test's go past.
    pub limits: Limits,
    /// The stack a job runs on. It counts toward the memory cap.
    pub stack_bytes: usize,
    /// The variables of this process's environment the engine keeps; it starts with no other.
    pub environment: &'static [&'static str],
    /// The engines this process runs at once and the places they wait for.
    pub slots: &'static Slots,
    /// What a request and an answer look like as they cross.
    pub frame: Layout,
    /// Why a job failed when the engine panicked on it.
    pub panicked: &'static str,
}

/// An engine: what it is, and what it does with a job.
pub trait EngineProcess: 'static {
    type Job: Serialize + DeserializeOwned + Send + 'static;
    type Answer: Serialize + DeserializeOwned + Send + 'static;
    /// Why a job was refused, as it crosses from the engine's process to the one that asked.
    type Error: Serialize + DeserializeOwned + From<EngineError> + Send + 'static;

    const SPEC: Spec;

    /// The most `job` may take, within [`Spec::limits`]: those limits, unless the engine tells
    /// its jobs apart.
    fn limits(_job: &Self::Job) -> Limits {
        Self::SPEC.limits
    }

    /// Runs `job` on `parts`, which it owns: what the engine's process does with a request.
    fn answer(job: Self::Job, parts: Vec<Vec<u8>>) -> Response<Self>;
}

/// An answer and the parts it gives, or why the job was refused.
pub type Response<E> =
    Result<(<E as EngineProcess>::Answer, Vec<Vec<u8>>), <E as EngineProcess>::Error>;

/// Why an engine gave no answer, which each engine names in its own error.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EngineError {
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge {
        what: &'static str,
        size: u64,
        limit: u64,
    },
    #[error("the job took longer than the {0}-second limit")]
    TimeLimit(u64),
    #[error("the job needed more memory than its {0} MiB limit")]
    MemoryLimit(u64),
    #[error("the job ran out of stack")]
    StackOverflow,
    #[error("the engine stopped without an answer: {0}")]
    Failed(String),
    #[error("every engine stayed busy")]
    Busy,
    #[error("the job was cancelled")]
    Cancelled,
    #[error("the Caudra binary on disk is missing or a different version from the one running")]
    Restart,
}
