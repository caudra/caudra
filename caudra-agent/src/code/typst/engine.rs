//! The Typst engine: every compilation runs in a short-lived child process, `caudra
//! __typst-engine`, under a time limit and a memory cap, so a document that loops without end or
//! allocates without bound ends that process rather than this one. The process dies with each
//! compilation, and Typst's caches with it.
//!
//! A compilation that misses packages names them in [`Compiled::missing_packages`]. The caller
//! asks whether to download them, fetches each with [`caudra_typst::packages::download`], and
//! compiles again.

use std::collections::BTreeMap;
use std::io;
use std::mem;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Once;
use std::time::Duration;

use caudra_typst::{
    CompileError, Compiled, MAX_IMAGE_PAGES, MAX_OUTPUT_BYTES, Now, OutputOptions, PackageDirs,
    Request,
};
use rayon::ThreadPoolBuilder;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::engine::frame::{Layout, MAGIC_START};
use crate::engine::{self, EngineError, EngineProcess, Limits, MEBIBYTE, Slots, Spec, process};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__typst-engine";
/// The limits every compilation runs within.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    memory: 2048 * MEBIBYTE,
};
/// The engines this process runs at once; a compilation past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a compilation runs on: 16 times what documents at Typst's own call, layout, show
/// rule and parsing depth limits needed in a debug build, which overflowed at half of that. It
/// counts toward the memory cap.
const STACK_BYTES: usize = 16 * 1024 * 1024;
/// The threads Typst lays pages out on, each with a stack of [`STACK_BYTES`], since layout
/// recurses as deep there as on the job's own thread.
const LAYOUT_THREADS: usize = 2;
const LAYOUT_THREAD: &str = "typst-layout";
/// What the system's font search reads to find fonts the user installed: their home folder and
/// the folders below it that fontconfig and the platform keep fonts in.
const FONT_ENVIRONMENT: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "FONTCONFIG_FILE",
];
const MAGIC: [u8; 4] = [MAGIC_START, b'T', b'Y', b'P'];
/// The largest JSON head a frame carries: a request with its inputs, or a result with its
/// diagnostics.
const MAX_HEAD_BYTES: usize = 16 * 1024 * 1024;
const ENGINE_NAME: &str = "the Typst engine";
const JOB_THREAD: &str = "typst-engine";
const PANICKED: &str = "the Typst engine failed on this document";
const UNEXPECTED_PARTS: &str = "the Typst engine takes no parts with a request";

static SLOTS: Slots = Slots::new(MAX_ENGINES);
static LAYOUT_POOL: Once = Once::new();

/// Why a compilation gave no result.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum TypstError {
    #[error(transparent)]
    Compile(#[from] CompileError),
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge { what: String, size: u64, limit: u64 },
    #[error(
        "compiling the document took longer than the {0}-second limit. Look for a loop that never ends or a document that grows without bound"
    )]
    TimeLimit(u64),
    #[error(
        "compiling the document needed more memory than the engine could get within its {0} MiB limit. Look for content that grows without bound, or very large images"
    )]
    MemoryLimit(u64),
    #[error(
        "the document nests too deep for the Typst engine, which ran out of stack. Look for recursion without an end"
    )]
    StackOverflow,
    #[error("the Typst engine stopped without an answer: {0}")]
    EngineFailed(String),
    #[error("the Typst engine stayed busy with other documents. Try again shortly")]
    Busy,
    #[error("the compilation was cancelled")]
    Cancelled,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra to compile documents"
    )]
    Restart,
}

/// The Typst engine as [`crate::engine`] runs it.
struct Typst;

impl EngineProcess for Typst {
    type Job = Request;
    type Answer = Compiled;
    type Error = TypstError;

    const SPEC: Spec = Spec {
        command: ENGINE_COMMAND,
        name: ENGINE_NAME,
        thread: JOB_THREAD,
        limits: LIMITS,
        stack_bytes: STACK_BYTES,
        environment: FONT_ENVIRONMENT,
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: MAX_OUTPUT_BYTES + MAX_HEAD_BYTES,
            max_parts: MAX_IMAGE_PAGES as u8,
        },
        panicked: PANICKED,
    };

    fn answer(request: Request, parts: Vec<Vec<u8>>) -> engine::Response<Self> {
        if !parts.is_empty() {
            return Err(TypstError::EngineFailed(UNEXPECTED_PARTS.to_owned()));
        }
        LAYOUT_POOL.call_once(|| {
            let built = ThreadPoolBuilder::new()
                .num_threads(LAYOUT_THREADS)
                .stack_size(STACK_BYTES)
                .thread_name(|index| format!("{LAYOUT_THREAD}-{index}"))
                .build_global();
            if let Err(error) = built {
                warn!(%error, "the Typst layout thread pool could not be built");
            }
        });
        let mut compiled = caudra_typst::compile(&request)?;
        let output = mem::take(&mut compiled.output);
        Ok((compiled, output))
    }
}

impl From<EngineError> for TypstError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TooLarge { what, size, limit } => Self::TooLarge {
                what: what.to_owned(),
                size,
                limit,
            },
            EngineError::TimeLimit(seconds) => Self::TimeLimit(seconds),
            EngineError::MemoryLimit(mebibytes) => Self::MemoryLimit(mebibytes),
            EngineError::StackOverflow => Self::StackOverflow,
            EngineError::Failed(why) => Self::EngineFailed(why),
            EngineError::Busy => Self::Busy,
            EngineError::Cancelled => Self::Cancelled,
            EngineError::Restart => Self::Restart,
        }
    }
}

/// Where compilations run.
#[derive(Clone, Debug)]
pub enum Engine {
    /// A process of this binary's [`ENGINE_COMMAND`], held to [`LIMITS`], once a place among the
    /// engines this process runs at once is free.
    Own,
    /// This process, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    InProcess,
    /// A process of the [`ENGINE_COMMAND`] of the `caudra` binary at the path given, held to the
    /// limits given, for tests of the binary with its own allocator. Debug builds only.
    #[cfg(debug_assertions)]
    Binary(PathBuf, Limits),
    /// A process of this test binary's entry test, held to the limits given. Debug builds only.
    #[cfg(all(test, debug_assertions))]
    Entry(Limits),
}

impl Engine {
    /// Where this process runs compilations: in the engine's process, or itself in a test that
    /// said so.
    pub fn current() -> Self {
        #[cfg(debug_assertions)]
        if engine::in_process() {
            return Self::InProcess;
        }
        Self::Own
    }

    /// Compiles `request`, and ends a child process that compiles it once `stop` answers true,
    /// refusing it as [`TypstError::Cancelled`].
    pub fn compile(
        &self,
        request: Request,
        stop: &dyn Fn() -> bool,
    ) -> Result<Compiled, TypstError> {
        let (mut compiled, output) = match self {
            Self::Own => process::run_own::<Typst>(request, &[], stop),
            #[cfg(debug_assertions)]
            Self::InProcess => Typst::answer(request, Vec::new()),
            #[cfg(debug_assertions)]
            Self::Binary(binary, limits) => process::run::<Typst>(
                process::engine_command::<Typst>(binary),
                limits,
                request,
                &[],
                stop,
            ),
            #[cfg(all(test, debug_assertions))]
            Self::Entry(limits) => {
                process::run::<Typst>(tests::entry_command(), limits, request, &[], stop)
            }
        }?;
        compiled.output = output;
        Ok(compiled)
    }
}

/// Compiles `request` where this process runs compilations.
pub fn compile(request: Request, stop: &dyn Fn() -> bool) -> Result<Compiled, TypstError> {
    Engine::current().compile(request, stop)
}

/// A request to compile `main`, relative to `root`, as `output` asks, today, reading packages
/// from Caudra's cache and Typst's data directory, and fonts from the system too.
pub fn request(root: PathBuf, main: String, output: OutputOptions) -> io::Result<Request> {
    Ok(Request {
        root,
        main,
        inputs: BTreeMap::new(),
        now: Now::current(),
        output,
        packages: package_dirs()?,
        system_fonts: true,
    })
}

/// The directories compilations read packages from: Caudra's cache, which
/// [`caudra_typst::packages::download`] fills, and Typst's data directory.
pub fn package_dirs() -> io::Result<PackageDirs> {
    Ok(PackageDirs::standard(
        &caudra_storage::paths::cache_dir_path()?,
    ))
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Typst>()
}

#[cfg(all(test, debug_assertions))]
mod tests;
