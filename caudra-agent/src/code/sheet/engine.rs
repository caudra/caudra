//! The sheet engine: every job that has IronCalc read a workbook's content runs in a short-lived
//! child process, `caudra __sheet-engine`, under a time limit and a memory cap. A
//! workbook that computes without end, or a formula IronCalc recurses on without bound, ends
//! that process, and the process that asked refuses the workbook with the limit it passed. What
//! IronCalc prints stays in the child's output, which never reaches this process's own.
//!
//! A [`Job`] and the workbooks it takes go in, and an answer and the workbook it gives come out:
//! [`answer`] computes one from the other in any process, and [`crate::engine`] carries both
//! across and runs the child. Only [`Book::create`], which reads nothing but sheet names, runs in
//! the process that asks.

mod call;
#[cfg(debug_assertions)]
pub mod testing;

#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use crate::engine::Limits;
#[cfg(debug_assertions)]
pub use crate::engine::run_in_process;
pub use call::{Act, CallJob, Called, Edited, MAX_NOTED_CELLS, OTHER_SIDE, Outcome, UNCOMPARED};

use super::book::{Book, CellNumber, within_engine_bytes};
use super::diff::diff;
use super::{MAX_ENGINE_BYTES, SheetError, archive, within_bound};
use crate::engine::frame::{Layout, MAGIC_START};
use crate::engine::{self, EngineError, EngineProcess, MEBIBYTE, Slots, Spec, process};
use crate::media_diff::sheet::{BookSheet, compare_books};
use crate::media_diff::{BookComparison, compacted};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__sheet-engine";
/// The limits every job runs within. The costliest call measured at the bounds, a merge into a
/// workbook of 200,000 cells, 140,000 of them formulas, took a release build 21 s and 220 MiB on
/// a busy machine. The largest workbooks measured at the bounds peaked under 500 MiB.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1024 * MEBIBYTE,
};
/// The engines this process runs at once; a job past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a job runs on. IronCalc recurses through a formula's tree, and the deepest trees
/// Excel's limits allow needed up to 16 MiB in debug and release builds, so a job gets four times
/// that. It counts toward the memory cap.
pub(super) const STACK_BYTES: usize = 64 * 1024 * 1024;
/// Starts every frame.
const MAGIC: [u8; 4] = [MAGIC_START, b'S', b'H', b'T'];
/// The largest JSON head a frame carries: an edit's cells, or a read's values.
const MAX_HEAD_BYTES: usize = 64 * 1024 * 1024;
/// The most workbooks one frame carries: a call's file and the version it started from.
const MAX_WORKBOOKS: u8 = 2;
const ENGINE_NAME: &str = "the spreadsheet engine";
const JOB_THREAD: &str = "sheet-engine";
const PANICKED: &str = "the spreadsheet engine failed on this workbook";
const MISMATCHED: &str = "the spreadsheet engine answered another job than the one asked";

static SLOTS: Slots = Slots::new(MAX_ENGINES);

/// The spreadsheet engine as [`crate::engine`] runs it.
struct Sheets;

impl EngineProcess for Sheets {
    type Job = Job;
    type Answer = Answer;
    type Error = SheetError;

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
            max_frame_bytes: MAX_ENGINE_BYTES as usize + MAX_HEAD_BYTES,
            max_parts: MAX_WORKBOOKS,
        },
        panicked: PANICKED,
    };

    fn answer(job: Job, workbooks: Vec<Vec<u8>>) -> engine::Response<Self> {
        let workbooks: Vec<&[u8]> = workbooks.iter().map(Vec::as_slice).collect();
        answer(job, &workbooks).map(|(answer, workbook)| (answer, workbook.into_iter().collect()))
    }
}

impl From<EngineError> for SheetError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TooLarge { what, size, limit } => Self::TooLarge {
                what: what.into(),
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

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Sheets>()
}

/// Where jobs run.
#[derive(Clone, Debug)]
pub enum Engine {
    /// A process of this binary's [`ENGINE_COMMAND`], held to [`LIMITS`], once a place among the
    /// engines this process runs at once is free. Engines for tests take no place.
    Own,
    /// This process, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    InProcess,
    /// A process of the [`ENGINE_COMMAND`] of the `caudra` binary at the path given, held to the
    /// limits given, for tests of the binary with its own allocator. Debug builds only.
    #[cfg(debug_assertions)]
    Binary(PathBuf, Limits),
    /// [`Self::Binary`] with its memory capped as on macOS, by the arena mimalloc reserves as
    /// the engine starts, in place of Linux's data limit. Debug builds on Linux only.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    Arena(PathBuf, Limits),
    /// A process of this test binary's entry test, held to the limits given. Debug builds only.
    #[cfg(all(test, debug_assertions))]
    Entry(Limits),
    /// None: every job is refused with the error given, as when no place for an engine frees up
    /// in time or no engine starts, for tests. Debug builds only.
    #[cfg(all(test, debug_assertions))]
    Refusing(fn() -> SheetError),
}

/// What the engine does with the workbooks a request carries.
#[derive(Debug, Serialize, Deserialize)]
enum Job {
    /// Converts an `.xlsx` workbook to the engine's encoding for a web viewer, with the exact
    /// number of every cell that holds one when `numbers` asks. Takes the workbook.
    Open { numbers: bool },
    /// Names the features of an `.xlsx` workbook a save would drop. Takes the workbook.
    Inspect,
    /// Names the features of an `.xlsx` workbook a save from the web viewer over it would drop,
    /// and refuses one the viewer was shown a read-only copy of. Takes the workbook.
    Replace,
    /// Saves a web viewer's workbook in the engine's encoding as `.xlsx`. Takes the encoding.
    Save,
    /// Runs an agent's `sheet` call. Takes the workbook, then the version the call started from
    /// when the file changed since.
    Call(CallJob),
    /// Tells what changed between two versions of a workbook, under `heading`, naming the
    /// workbook `path`. Takes the version seen, then the current one.
    Changed { heading: String, path: String },
    /// Compares two versions of a workbook as the web's visual diff compares them. Takes the old
    /// version, then the new one, each only when the file was there.
    Compare { old: bool, new: bool },
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    /// The features the encoding leaves out, why a save of the workbook would be refused, why
    /// the encoding is a read-only copy, and the numbers asked for. Gives the encoding.
    Opened {
        dropped: Vec<String>,
        save_refused: Option<SheetError>,
        read_only: Option<String>,
        numbers: Vec<CellNumber>,
    },
    /// The features a save would drop.
    Inspected(Vec<String>),
    /// Gives the `.xlsx` file.
    Saved,
    /// Gives the `.xlsx` file the call saved, when it saved one.
    Called(Box<Called>),
    /// What changed, or none when no cell did.
    Changed(Option<String>),
    Compared(BookComparison),
}

type Response = Result<(Answer, Option<Vec<u8>>), SheetError>;

/// A workbook converted for a web viewer.
pub struct Opened {
    /// The workbook in the engine's encoding.
    pub encoded: Vec<u8>,
    /// Its features the encoding leaves out.
    pub dropped: Vec<String>,
    /// Why a save of the workbook as it is would be refused: a formula a save would write past
    /// Excel's limits.
    pub save_refused: Option<SheetError>,
    /// What the encoding leaves out, as the viewer shows it, when it is a read-only copy with
    /// values in place of formulas past what the viewer's engine takes.
    pub read_only: Option<String>,
    /// Each cell that holds a number, with every bit of it, when asked for; else none.
    pub numbers: Vec<CellNumber>,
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

    /// `xlsx` in the engine's encoding, once it passed the bounds, with the exact number of each
    /// cell that holds one when `numbers` asks.
    pub fn open(&self, xlsx: &[u8], numbers: bool) -> Result<Opened, SheetError> {
        match self.run(Job::Open { numbers }, &[xlsx], &never)? {
            (
                Answer::Opened {
                    dropped,
                    save_refused,
                    read_only,
                    numbers,
                },
                Some(encoded),
            ) => Ok(Opened {
                encoded,
                dropped,
                save_refused,
                read_only,
                numbers,
            }),
            _ => Err(mismatched()),
        }
    }

    /// The features of `xlsx` a save from the web viewer over it would drop, once its archive
    /// passed the bounds, refused while it holds formulas past what the viewer's engine takes.
    pub fn replace(&self, xlsx: &[u8]) -> Result<Vec<String>, SheetError> {
        match self.run(Job::Replace, &[xlsx], &never)? {
            (Answer::Inspected(dropped), None) => Ok(dropped),
            _ => Err(mismatched()),
        }
    }

    /// The features of `xlsx` a save would drop, once its archive passed the bounds. Refused as
    /// [`SheetError::Cancelled`] once `stop` answers true while the engine inspects it.
    pub fn inspect(&self, xlsx: &[u8], stop: &dyn Fn() -> bool) -> Result<Vec<String>, SheetError> {
        match self.run(Job::Inspect, &[xlsx], stop)? {
            (Answer::Inspected(dropped), None) => Ok(dropped),
            _ => Err(mismatched()),
        }
    }

    /// The `.xlsx` file a workbook in the engine's encoding saves to, once the workbook passed
    /// the bounds and the file is one they let open again.
    pub fn save(&self, encoded: &[u8]) -> Result<Vec<u8>, SheetError> {
        match self.run(Job::Save, &[encoded], &never)? {
            (Answer::Saved, Some(xlsx)) => Ok(xlsx),
            _ => Err(mismatched()),
        }
    }

    /// Runs an agent's call on `current`, merging with what changed since `base` when the file
    /// changed since the version the call started from, and refuses it as
    /// [`SheetError::Cancelled`] once `stop` answers true while the engine computes, which ends
    /// the engine. Gives the `.xlsx` file it saved, if any.
    pub fn call(
        &self,
        job: CallJob,
        current: &[u8],
        base: Option<&[u8]>,
        stop: &dyn Fn() -> bool,
    ) -> Result<(Called, Option<Vec<u8>>), SheetError> {
        let workbooks: Vec<&[u8]> = [Some(current), base].into_iter().flatten().collect();
        match self.run(Job::Call(job), &workbooks, stop)? {
            (Answer::Called(called), saved) => Ok((*called, saved)),
            _ => Err(mismatched()),
        }
    }

    /// What changed from `seen` to `current`, told under `heading` for the workbook `path`, or
    /// none when no cell changed.
    pub fn changed(
        &self,
        seen: &[u8],
        current: &[u8],
        heading: &str,
        path: &str,
    ) -> Result<Option<String>, SheetError> {
        let job = Job::Changed {
            heading: heading.to_owned(),
            path: path.to_owned(),
        };
        match self.run(job, &[seen, current], &never)? {
            (Answer::Changed(changes), None) => Ok(changes),
            _ => Err(mismatched()),
        }
    }

    /// What changed from `old` to `new`, either absent where the file is, each sheet's changed
    /// cells listed no further than a summary lists them.
    pub fn compare(
        &self,
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<BookComparison, SheetError> {
        let job = Job::Compare {
            old: old.is_some(),
            new: new.is_some(),
        };
        let workbooks: Vec<&[u8]> = [old, new].into_iter().flatten().collect();
        match self.run(job, &workbooks, &never)? {
            (Answer::Compared(comparison), None) => Ok(comparison),
            _ => Err(mismatched()),
        }
    }

    /// Runs `job` on `workbooks`, ending a child process that runs it once `stop` answers true.
    fn run(&self, job: Job, workbooks: &[&[u8]], stop: &dyn Fn() -> bool) -> Response {
        let ran = match self {
            Self::Own => process::run_own::<Sheets>(job, workbooks, stop),
            #[cfg(debug_assertions)]
            Self::InProcess => return answer(job, workbooks),
            #[cfg(debug_assertions)]
            Self::Binary(binary, limits) => process::run::<Sheets>(
                process::engine_command::<Sheets>(binary),
                limits,
                job,
                workbooks,
                stop,
            ),
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Arena(binary, limits) => process::run::<Sheets>(
                process::arena_command::<Sheets>(binary, limits),
                limits,
                job,
                workbooks,
                stop,
            ),
            #[cfg(all(test, debug_assertions))]
            Self::Entry(limits) => {
                process::run::<Sheets>(tests::entry_command(), limits, job, workbooks, stop)
            }
            #[cfg(all(test, debug_assertions))]
            Self::Refusing(refusal) => Err(refusal()),
        };
        ran.map(|(answer, workbooks)| (answer, workbooks.into_iter().next()))
    }
}

fn never() -> bool {
    false
}

fn mismatched() -> SheetError {
    SheetError::EngineFailed(MISMATCHED.to_owned())
}

/// Runs `job` on `workbooks`: what the engine's process does with a request.
fn answer(job: Job, workbooks: &[&[u8]]) -> Response {
    match (job, workbooks) {
        (Job::Open { numbers }, [xlsx]) => {
            let book = Book::load(xlsx)?;
            let (encoded, read_only) = match book.browser_copy()? {
                Some(copy) => (copy.encoded, Some(copy.notice)),
                None => (book.to_bytes(), None),
            };
            within_engine_bytes(encoded.len())?;
            let dropped = book.dropped().iter().map(ToString::to_string).collect();
            let save_refused = book.savable().and_then(|()| book.savable_by_viewer()).err();
            let numbers = match numbers {
                true => book.numbers(),
                false => Vec::new(),
            };
            Ok((
                Answer::Opened {
                    dropped,
                    save_refused,
                    read_only,
                    numbers,
                },
                Some(encoded),
            ))
        }
        (Job::Inspect, [xlsx]) => Ok((Answer::Inspected(inspected(xlsx)?), None)),
        (Job::Replace, [xlsx]) => {
            let dropped = inspected(xlsx)?;
            Book::check_replaceable_by_viewer(xlsx)?;
            Ok((Answer::Inspected(dropped), None))
        }
        (Job::Save, [encoded]) => {
            let xlsx = reopenable(&Book::from_bytes(encoded)?)?;
            Ok((Answer::Saved, Some(xlsx)))
        }
        (Job::Call(job), [current, base @ ..]) if base.len() <= 1 => {
            let (called, saved) = call::run(job, current, base.first().copied())?;
            Ok((Answer::Called(Box::new(called)), saved))
        }
        (Job::Changed { heading, path }, [seen, current]) => {
            let changes = diff(
                &Book::load(seen)?.snapshot()?,
                &Book::load(current)?.snapshot()?,
            );
            let told = (!changes.is_empty()).then(|| changes.render(&heading, &path));
            Ok((Answer::Changed(told), None))
        }
        (Job::Compare { old, new }, workbooks)
            if workbooks.len() == usize::from(old) + usize::from(new) =>
        {
            let mut books = workbooks.iter();
            let mut side = |present: bool| match present {
                true => compared_sheets(books.next().copied().unwrap_or_default()),
                false => Ok(Vec::new()),
            };
            let (before, after) = (side(old)?, side(new)?);
            let comparison = compacted(compare_books(&before, &after));
            Ok((Answer::Compared(comparison), None))
        }
        _ => Err(mismatched()),
    }
}

/// The sheets of `xlsx` as the web viewer reads them to compare: the copy its engine opens when
/// the workbook holds formulas past what that engine takes, else the workbook itself.
fn compared_sheets(xlsx: &[u8]) -> Result<Vec<BookSheet>, SheetError> {
    let book = Book::load(xlsx)?;
    match book.browser_copy()? {
        Some(copy) => Book::from_bytes(&copy.encoded)?.book_sheets(),
        None => book.book_sheets(),
    }
}

/// The features of `xlsx` a save would drop, once its archive passed the bounds.
fn inspected(xlsx: &[u8]) -> Result<Vec<String>, SheetError> {
    Ok(archive::inspect(xlsx)?
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// `book` as an `.xlsx` file the bounds let open again, refused first, naming the formula, while a
/// save would write one past Excel's limits. The file is checked too, as the last guard.
fn reopenable(book: &Book) -> Result<Vec<u8>, SheetError> {
    book.savable()?;
    let xlsx = book.save()?;
    within_bound(xlsx.len() as u64)?;
    archive::inspect(&xlsx)?;
    Ok(xlsx)
}

#[cfg(all(test, debug_assertions))]
mod tests;
