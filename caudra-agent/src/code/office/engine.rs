//! The Office engine: every job that has office_oxide read a Word, PowerPoint or Excel file runs
//! in a short-lived child process, `caudra __office-engine`, under a time limit and a memory cap,
//! so a file that makes the parser loop or allocate without bound ends that process rather than
//! this one.
//!
//! A job carries the document as its one part. A conversion's text comes back as a part too, so
//! it crosses as it is rather than escaped in the answer's JSON. A conversion to Typst turns the
//! Markdown into Typst here too, so a document whose Markdown takes that long or that deep ends
//! the engine's process.

#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use caudra_office::{Format, Info, MAX_INPUT_BYTES, OfficeError, Output};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::to_typst::markdown_to_typst;
use crate::engine::frame::{Layout, MAGIC_START};
use crate::engine::{
    self, EngineError, EngineProcess, Limits, MEBIBYTE, Slot, Slots, Spec, process,
};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__office-engine";
/// The limits every job runs within, the PDF engine's: office_oxide builds the whole document in
/// memory, several times the size of the parts it unpacks.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    memory: 2048 * MEBIBYTE,
};
/// The engines this process runs at once; a job past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a job runs on, as large as the one office_oxide parses on, since it turns a parsed
/// document into text on the stack it is called on. It counts toward the memory cap.
const STACK_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: [u8; 4] = [MAGIC_START, b'O', b'F', b'C'];
/// The largest JSON head a frame carries: a request's job, or an answer's document info.
const MAX_HEAD_BYTES: usize = 1024 * 1024;
/// The most parts a frame carries: a request's document, or an answer's text.
const MAX_PARTS: u8 = 1;
const ENGINE_NAME: &str = "the Office engine";
const JOB_THREAD: &str = "office-engine";
const PANICKED: &str = "the Office engine failed on this document";
const MISMATCHED: &str = "the Office engine answered another job than the one asked";

static SLOTS: Slots = Slots::new(MAX_ENGINES);

/// Why an Office job gave no answer. A caller adds what its user can do about a limit.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum OfficeEngineError {
    #[error(transparent)]
    Office(#[from] OfficeError),
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge { what: String, size: u64, limit: u64 },
    #[error("reading the document took longer than the {0}-second limit")]
    TimeLimit(u64),
    #[error(
        "reading the document needed more memory than the engine could get within its {0} MiB limit"
    )]
    MemoryLimit(u64),
    #[error("the document nests too deep for the Office engine, which ran out of stack")]
    StackOverflow,
    #[error("the Office engine stopped without an answer: {0}")]
    EngineFailed(String),
    #[error("the Office engine stayed busy with other documents. Try again shortly")]
    Busy,
    #[error("reading the document was cancelled")]
    Cancelled,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra to read Office documents"
    )]
    Restart,
}

impl From<EngineError> for OfficeEngineError {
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

/// What the engine does with the document a request carries.
#[derive(Debug, Serialize, Deserialize)]
enum Job {
    Info(Format),
    /// Gives the text as a part.
    Convert(Format, Output),
    /// Gives the Typst document as a part.
    Typst(Format),
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Info(Box<Info>),
    Converted,
}

/// The Office engine as [`crate::engine`] runs it.
struct Documents;

impl EngineProcess for Documents {
    type Job = Job;
    type Answer = Answer;
    type Error = OfficeEngineError;

    const SPEC: Spec = Spec {
        command: ENGINE_COMMAND,
        name: ENGINE_NAME,
        thread: JOB_THREAD,
        limits: LIMITS,
        stack_bytes: STACK_BYTES,
        environment: &[],
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: MAX_INPUT_BYTES as usize + MAX_HEAD_BYTES,
            max_parts: MAX_PARTS,
        },
        panicked: PANICKED,
    };

    fn answer(job: Job, documents: Vec<Vec<u8>>) -> engine::Response<Self> {
        answer(job, documents)
    }
}

/// Runs `job` on `documents`: what the engine's process does with a request.
fn answer(job: Job, documents: Vec<Vec<u8>>) -> engine::Response<Documents> {
    let Ok([document]) = <[Vec<u8>; 1]>::try_from(documents) else {
        return Err(mismatched());
    };
    match job {
        Job::Info(format) => Ok((
            Answer::Info(Box::new(caudra_office::info(document, format)?)),
            Vec::new(),
        )),
        Job::Convert(format, output) => {
            let text = caudra_office::convert(document, format, output)?;
            Ok((Answer::Converted, vec![text.into_bytes()]))
        }
        Job::Typst(format) => {
            let markdown = caudra_office::convert(document, format, Output::Markdown)?;
            Ok((
                Answer::Converted,
                vec![markdown_to_typst(&markdown).into_bytes()],
            ))
        }
    }
}

fn mismatched() -> OfficeEngineError {
    OfficeEngineError::EngineFailed(MISMATCHED.to_owned())
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Documents>()
}

/// Where jobs run.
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
    /// Where this process runs jobs: in the engine's process, or itself in a test that said so.
    pub fn current() -> Self {
        #[cfg(debug_assertions)]
        if engine::in_process() {
            return Self::InProcess;
        }
        Self::Own
    }

    /// A place to run jobs in, once one of the [`MAX_ENGINES`] places is free, refused as
    /// [`OfficeEngineError::Busy`] when none frees within the time limit, or as
    /// [`OfficeEngineError::Cancelled`] once `stop` answers true. A caller takes it before it
    /// reads the document, so that calls waiting for the engine hold none of its bytes.
    pub fn place(&self, stop: &dyn Fn() -> bool) -> Result<Place, OfficeEngineError> {
        let slot = match self {
            Self::Own => Some(process::take_own::<Documents>(stop)?),
            #[cfg(debug_assertions)]
            Self::InProcess => Some(process::take_own::<Documents>(stop)?),
            #[cfg(debug_assertions)]
            _ => None,
        };
        Ok(Place {
            engine: self.clone(),
            _slot: slot,
        })
    }

    /// What the document `bytes` in `format` holds, once a place is free. Refused as
    /// [`OfficeEngineError::Cancelled`] once `stop` answers true, which ends the engine.
    pub fn info(
        &self,
        bytes: &[u8],
        format: Format,
        stop: &dyn Fn() -> bool,
    ) -> Result<Info, OfficeEngineError> {
        self.place(stop)?.info(bytes, format, stop)
    }

    /// The content of the document `bytes` in `format` as `output`, refused as [`Self::info`] is.
    pub fn convert(
        &self,
        bytes: &[u8],
        format: Format,
        output: Output,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, OfficeEngineError> {
        self.place(stop)?.convert(bytes, format, output, stop)
    }
}

/// A place to run jobs in, held until it is dropped.
pub struct Place {
    engine: Engine,
    _slot: Option<Slot<'static>>,
}

impl Place {
    /// What the document `bytes` in `format` holds.
    pub fn info(
        &self,
        bytes: &[u8],
        format: Format,
        stop: &dyn Fn() -> bool,
    ) -> Result<Info, OfficeEngineError> {
        match self.run(Job::Info(format), bytes, stop)? {
            (Answer::Info(info), parts) if parts.is_empty() => Ok(*info),
            _ => Err(mismatched()),
        }
    }

    /// The content of the document `bytes` in `format` as `output`.
    pub fn convert(
        &self,
        bytes: &[u8],
        format: Format,
        output: Output,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, OfficeEngineError> {
        self.text(Job::Convert(format, output), bytes, stop)
    }

    /// The document `bytes` in `format` as a Typst document, made from its Markdown by
    /// [`markdown_to_typst`].
    pub fn typst(
        &self,
        bytes: &[u8],
        format: Format,
        stop: &dyn Fn() -> bool,
    ) -> Result<String, OfficeEngineError> {
        self.text(Job::Typst(format), bytes, stop)
    }

    /// The text `job` gives as its one part.
    fn text(
        &self,
        job: Job,
        bytes: &[u8],
        stop: &dyn Fn() -> bool,
    ) -> Result<String, OfficeEngineError> {
        let (Answer::Converted, parts) = self.run(job, bytes, stop)? else {
            return Err(mismatched());
        };
        let Ok([text]) = <[Vec<u8>; 1]>::try_from(parts) else {
            return Err(mismatched());
        };
        String::from_utf8(text).map_err(|_| mismatched())
    }

    /// Runs `job` on `document`, ending a child process that runs it once `stop` answers true.
    fn run(
        &self,
        job: Job,
        document: &[u8],
        stop: &dyn Fn() -> bool,
    ) -> engine::Response<Documents> {
        match &self.engine {
            Engine::Own => process::run_own_in::<Documents>(job, &[document], stop),
            #[cfg(debug_assertions)]
            Engine::InProcess => answer(job, vec![document.to_vec()]),
            #[cfg(debug_assertions)]
            Engine::Binary(binary, limits) => process::run::<Documents>(
                process::engine_command::<Documents>(binary),
                limits,
                job,
                &[document],
                stop,
            ),
            #[cfg(all(test, debug_assertions))]
            Engine::Entry(limits) => {
                process::run::<Documents>(tests::entry_command(), limits, job, &[document], stop)
            }
        }
    }
}

/// Takes every place the engines of this process run in, until the places are dropped.
#[cfg(test)]
pub(crate) fn take_every_place() -> Vec<Slot<'static>> {
    let never = || false;
    (0..MAX_ENGINES)
        .map(|_| process::take_own::<Documents>(&never).unwrap())
        .collect()
}

#[cfg(all(test, debug_assertions))]
mod tests;
