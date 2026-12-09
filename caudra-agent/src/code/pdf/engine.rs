//! The PDF engine: every job that has hayro read a PDF runs in a short-lived child process,
//! `caudra __pdf-engine`, under a time limit and a memory cap, so a file that makes the parser
//! or the renderer loop or allocate without bound ends that process rather than this one. That
//! holds for the PDFs web fetch and the browser read too, through [`IsolatedPdfExtractor`].
//!
//! A job carries the PDF, or both PDFs of a diff, as parts. Rendered pages and embedded images
//! come back as parts beside the answer, which [`Place`] puts back in place.

#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use caudra_pdf::{
    Diff, DiffOptions, Info, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MAX_PAGE_IMAGES, PageImage,
    PdfError, RenderOptions, RenderedPage, TextOptions, TextPages,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use workcell_web::{NativePdfExtractor, PdfExtraction, PdfExtractionError, PdfExtractor};

use crate::engine::frame::{Layout, MAGIC_START};
use crate::engine::{
    self, EngineError, EngineProcess, Limits, MEBIBYTE, Slot, Slots, Spec, process,
};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__pdf-engine";
/// The limits every job runs within. Reading text peaked at 52 MiB on a 756-page file in the
/// trial; a page rendered at the pixel cap takes about 160 MiB for its pixels alone.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    memory: 2048 * MEBIBYTE,
};
/// The engines this process runs at once; a job past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a job runs on. hayro recurses through nested forms, patterns, and Type 3 glyphs.
/// It counts toward the memory cap.
const STACK_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: [u8; 4] = [MAGIC_START, b'P', b'D', b'F'];
/// The largest JSON head a frame carries: a request's options, or an answer's text and boxes,
/// which caudra-pdf bounds by an estimate of their size that JSON may exceed.
const MAX_HEAD_BYTES: usize = 2 * MAX_OUTPUT_BYTES as usize;
/// The most PDFs a request carries: the two sides of a diff.
const MAX_INPUTS: usize = 2;
const ENGINE_NAME: &str = "the PDF engine";
const JOB_THREAD: &str = "pdf-engine";
const PANICKED: &str = "the PDF engine failed on this file";
const MISMATCHED: &str = "the PDF engine answered another job than the one asked";

static SLOTS: Slots = Slots::new(MAX_ENGINES);

/// Why a PDF job gave no answer. A caller adds what its user can do about a limit.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum PdfEngineError {
    #[error(transparent)]
    Pdf(#[from] PdfError),
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    TooLarge { what: String, size: u64, limit: u64 },
    #[error("reading the PDF took longer than the {0}-second limit")]
    TimeLimit(u64),
    #[error(
        "reading the PDF needed more memory than the engine could get within its {0} MiB limit"
    )]
    MemoryLimit(u64),
    #[error("the PDF nests too deep for the PDF engine, which ran out of stack")]
    StackOverflow,
    #[error("the PDF engine stopped without an answer: {0}")]
    EngineFailed(String),
    #[error("the PDF engine stayed busy with other files. Try again shortly")]
    Busy,
    #[error("reading the PDF was cancelled")]
    Cancelled,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra to read PDFs"
    )]
    Restart,
}

impl PdfEngineError {
    /// Whether the job ran past the time limit or the memory cap, which asking for less may keep
    /// it within.
    pub fn over_a_limit(&self) -> bool {
        matches!(self, Self::TimeLimit(_) | Self::MemoryLimit(_))
    }
}

impl From<EngineError> for PdfEngineError {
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

/// What the engine does with the PDFs a request carries.
#[derive(Debug, Serialize, Deserialize)]
enum Job {
    /// Takes the PDF.
    Info,
    /// Takes the PDF.
    Text(TextOptions),
    /// Takes the PDF, and gives a PNG file for each page.
    Render(RenderOptions),
    /// Takes the PDF, and gives a file for each image.
    Images { page: usize },
    /// Takes both PDFs, the first one first.
    Diff(DiffOptions),
    /// Takes the PDF, and reads its text as web fetch does.
    WebText,
    /// Takes the PDF, and counts its pages as web fetch does.
    WebPageCount,
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Info(Box<Info>),
    Text(TextPages),
    Rendered(Vec<RenderedPage>),
    Images(Vec<PageImage>),
    Diff(Box<Diff>),
    WebText(Result<PdfExtraction, PdfExtractionError>),
    WebPageCount(Result<usize, PdfExtractionError>),
}

/// The PDF engine as [`crate::engine`] runs it.
struct Pdfs;

impl EngineProcess for Pdfs {
    type Job = Job;
    type Answer = Answer;
    type Error = PdfEngineError;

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
            max_frame_bytes: MAX_INPUTS * MAX_INPUT_BYTES as usize + MAX_HEAD_BYTES,
            max_parts: MAX_PAGE_IMAGES as u8,
        },
        panicked: PANICKED,
    };

    fn answer(job: Job, pdfs: Vec<Vec<u8>>) -> engine::Response<Self> {
        answer(job, pdfs)
    }
}

/// Runs `job` on `pdfs`: what the engine's process does with a request.
fn answer(job: Job, pdfs: Vec<Vec<u8>>) -> engine::Response<Pdfs> {
    let mut pdfs = pdfs.into_iter();
    let (Some(pdf), other, None) = (pdfs.next(), pdfs.next(), pdfs.next()) else {
        return Err(mismatched());
    };
    let answer = match (job, other) {
        (Job::Info, None) => Answer::Info(Box::new(caudra_pdf::info(pdf)?)),
        (Job::Text(options), None) => Answer::Text(caudra_pdf::text(pdf, &options)?),
        (Job::Render(options), None) => {
            let mut pages = caudra_pdf::render(pdf, &options)?;
            let files = pages
                .iter_mut()
                .map(|page| std::mem::take(&mut page.png))
                .collect();
            return Ok((Answer::Rendered(pages), files));
        }
        (Job::Images { page }, None) => {
            let mut images = caudra_pdf::images(pdf, page)?;
            let files = images
                .iter_mut()
                .map(|image| std::mem::take(&mut image.bytes))
                .collect();
            return Ok((Answer::Images(images), files));
        }
        (Job::Diff(options), Some(other)) => {
            Answer::Diff(Box::new(caudra_pdf::diff(pdf, other, &options)?))
        }
        (Job::WebText, None) => Answer::WebText(NativePdfExtractor.extract(&pdf)),
        (Job::WebPageCount, None) => Answer::WebPageCount(NativePdfExtractor.page_count(&pdf)),
        _ => return Err(mismatched()),
    };
    Ok((answer, Vec::new()))
}

fn mismatched() -> PdfEngineError {
    PdfEngineError::EngineFailed(MISMATCHED.to_owned())
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Pdfs>()
}

/// Where jobs run.
#[derive(Clone, Debug)]
pub enum Engine {
    /// A process of this binary's [`ENGINE_COMMAND`], held to [`LIMITS`], once a place among the
    /// engines this process runs at once is free.
    Own,
    /// This process, for tests, once a place among the engines it runs at once is free, as for
    /// its own. Debug builds only.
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
    /// [`PdfEngineError::Busy`] when none frees within the time limit, or as
    /// [`PdfEngineError::Cancelled`] once `stop` answers true. A caller takes it before it reads
    /// the PDFs, so that calls waiting for the engine hold none of their bytes.
    pub fn place(&self, stop: &dyn Fn() -> bool) -> Result<Place, PdfEngineError> {
        let slot = match self {
            Self::Own => Some(process::take_own::<Pdfs>(stop)?),
            #[cfg(debug_assertions)]
            Self::InProcess => Some(process::take_own::<Pdfs>(stop)?),
            #[cfg(debug_assertions)]
            _ => None,
        };
        Ok(Place {
            engine: self.clone(),
            _slot: slot,
        })
    }
}

/// A place to run jobs in, held until it is dropped.
pub struct Place {
    engine: Engine,
    _slot: Option<Slot<'static>>,
}

impl Place {
    /// What `pdf` holds.
    pub fn info(&self, pdf: &[u8], stop: &dyn Fn() -> bool) -> Result<Info, PdfEngineError> {
        match self.run(Job::Info, &[pdf], stop)? {
            (Answer::Info(info), _) => Ok(*info),
            _ => Err(mismatched()),
        }
    }

    /// The text of the pages `options` names.
    pub fn text(
        &self,
        pdf: &[u8],
        options: TextOptions,
        stop: &dyn Fn() -> bool,
    ) -> Result<TextPages, PdfEngineError> {
        match self.run(Job::Text(options), &[pdf], stop)? {
            (Answer::Text(pages), _) => Ok(pages),
            _ => Err(mismatched()),
        }
    }

    /// The pages `options` names as PNG files.
    pub fn render(
        &self,
        pdf: &[u8],
        options: RenderOptions,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<RenderedPage>, PdfEngineError> {
        match self.run(Job::Render(options), &[pdf], stop)? {
            (Answer::Rendered(mut pages), files) if files.len() == pages.len() => {
                for (page, png) in pages.iter_mut().zip(files) {
                    page.png = png;
                }
                Ok(pages)
            }
            _ => Err(mismatched()),
        }
    }

    /// The raster images page `page` places, with their files.
    pub fn images(
        &self,
        pdf: &[u8],
        page: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<PageImage>, PdfEngineError> {
        match self.run(Job::Images { page }, &[pdf], stop)? {
            (Answer::Images(mut images), files) if files.len() == images.len() => {
                for (image, bytes) in images.iter_mut().zip(files) {
                    image.bytes = bytes;
                }
                Ok(images)
            }
            _ => Err(mismatched()),
        }
    }

    /// What changed from `a` to `b`.
    pub fn diff(
        &self,
        a: &[u8],
        b: &[u8],
        options: DiffOptions,
        stop: &dyn Fn() -> bool,
    ) -> Result<Diff, PdfEngineError> {
        match self.run(Job::Diff(options), &[a, b], stop)? {
            (Answer::Diff(diff), _) => Ok(*diff),
            _ => Err(mismatched()),
        }
    }

    /// Runs `job` on `pdfs`, ending a child process that runs it once `stop` answers true.
    fn run(&self, job: Job, pdfs: &[&[u8]], stop: &dyn Fn() -> bool) -> engine::Response<Pdfs> {
        match &self.engine {
            Engine::Own => process::run_own_in::<Pdfs>(job, pdfs, stop),
            #[cfg(debug_assertions)]
            Engine::InProcess => answer(job, pdfs.iter().map(|pdf| pdf.to_vec()).collect()),
            #[cfg(debug_assertions)]
            Engine::Binary(binary, limits) => process::run::<Pdfs>(
                process::engine_command::<Pdfs>(binary),
                limits,
                job,
                pdfs,
                stop,
            ),
            #[cfg(all(test, debug_assertions))]
            Engine::Entry(limits) => {
                process::run::<Pdfs>(tests::entry_command(), limits, job, pdfs, stop)
            }
        }
    }
}

/// Web fetch's and the browser's PDF reader, which reads each PDF as [`NativePdfExtractor`] does,
/// with its limits and its errors, in the PDF engine's process. Past the engine's own limits it
/// fails with the limit it passed.
#[derive(Clone, Copy, Debug, Default)]
pub struct IsolatedPdfExtractor;

impl IsolatedPdfExtractor {
    fn run(&self, job: Job, pdf: &[u8]) -> Result<Answer, PdfExtractionError> {
        let never = || false;
        Engine::current()
            .place(&never)
            .and_then(|place| place.run(job, &[pdf], &never))
            .map(|(answer, _)| answer)
            .map_err(|error| PdfExtractionError::Reader(error.to_string()))
    }
}

impl PdfExtractor for IsolatedPdfExtractor {
    fn extract(&self, bytes: &[u8]) -> Result<PdfExtraction, PdfExtractionError> {
        match self.run(Job::WebText, bytes)? {
            Answer::WebText(extracted) => extracted,
            _ => Err(PdfExtractionError::Reader(MISMATCHED.to_owned())),
        }
    }

    fn page_count(&self, bytes: &[u8]) -> Result<usize, PdfExtractionError> {
        match self.run(Job::WebPageCount, bytes)? {
            Answer::WebPageCount(pages) => pages,
            _ => Err(PdfExtractionError::Reader(MISMATCHED.to_owned())),
        }
    }
}

/// Takes every place the engines of this process run in, until the places are dropped.
#[cfg(all(test, unix))]
pub(crate) fn take_every_place() -> Vec<Slot<'static>> {
    let never = || false;
    (0..MAX_ENGINES)
        .map(|_| process::take_own::<Pdfs>(&never).unwrap())
        .collect()
}

#[cfg(all(test, debug_assertions))]
mod tests;
