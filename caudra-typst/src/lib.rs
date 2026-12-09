//! Typst document compilation, without any process handling: [`compile`] reads a project's
//! files only below its root, fonts from Typst's embedded set, the project's `fonts/` folder and
//! the system, and packages only from directories on disk. It never touches the network: a
//! package that is not on disk fails its import, and the result names it in
//! [`Compiled::missing_packages`], which [`packages::download`] can fetch before a recompile.

mod diagnostics;
mod fonts;
mod output;
pub mod packages;
pub mod templates;
mod world;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use typst::diag::Warned;
use typst_layout::PagedDocument;

pub use diagnostics::{Diagnostic, Hint, Location, Position, Severity, TraceEntry};
#[cfg(debug_assertions)]
pub use fonts::embedded_font_file;
pub use output::{
    DEFAULT_PPI, Format, MAX_IMAGE_PAGES, MAX_OUTPUT_BYTES, MAX_PIXELS_PER_PAGE, MAX_PPI, MIN_PPI,
    OutputOptions, PageRange, PdfStandard,
};
pub use packages::{PackageDirs, PackageId};
pub use world::MAX_INPUT_FILE_BYTES;

use self::world::ProjectWorld;

/// The Typst release this crate compiles with.
pub const TYPST_VERSION: &str = "0.15.1";

/// The `typst` skill, frontmatter included, that teaches writing documents for this release.
pub const SKILL: &str = include_str!("../skill/SKILL.md");

/// The skill's template pages, each by the name that follows `typst/` in its address.
pub const SKILL_PAGES: &[(&str, &str)] = &[
    ("report", include_str!("../skill/pages/report.md")),
    ("letter", include_str!("../skill/pages/letter.md")),
    ("invoice", include_str!("../skill/pages/invoice.md")),
    ("cv", include_str!("../skill/pages/cv.md")),
    ("slides", include_str!("../skill/pages/slides.md")),
    ("paper", include_str!("../skill/pages/paper.md")),
    ("math", include_str!("../skill/pages/math.md")),
];

/// The skill's pages that teach a task rather than a template, each by its address after `typst/`.
pub const SKILL_GUIDES: &[(&str, &str)] =
    &[("from-pdf", include_str!("../skill/pages/from-pdf.md"))];

/// One compilation: the project, its main file, and what to produce.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    /// The project root. No file outside it is read, links that lead out included.
    pub root: PathBuf,
    /// The main file, relative to [`Self::root`].
    pub main: String,
    /// What `sys.inputs` holds.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// The moment `datetime.today()` and a PDF's creation date tell.
    pub now: Now,
    pub output: OutputOptions,
    pub packages: PackageDirs,
    /// Whether the system's fonts are searched, beside the embedded ones and the project's.
    #[serde(default)]
    pub system_fonts: bool,
}

/// A fixed moment, with the local time zone's offset at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Now {
    pub unix_seconds: i64,
    pub local_offset_seconds: i32,
}

/// What a compilation gave.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Compiled {
    /// The pages the document has, or 0 when it did not compile.
    pub page_count: usize,
    /// The 1-based numbers of the pages [`Self::output`] holds an image of, in order. Empty for a
    /// PDF.
    pub pages: Vec<usize>,
    /// One PDF, or one PNG or SVG per page in [`Self::pages`]; empty when the document did not
    /// compile, or the request asked for its layout only.
    #[serde(skip)]
    pub output: Vec<Vec<u8>>,
    /// The project files the compilation asked for, relative to the root, sorted; missing ones
    /// too, so a watcher sees them appear.
    pub files: Vec<String>,
    /// The project files the compilation opened, each by the path it was opened at once every
    /// link resolved, sorted. A file opened through a link is the file the link led to then.
    #[serde(default)]
    pub opened: Vec<PathBuf>,
    /// The packages the compilation imported that no package directory holds.
    pub missing_packages: Vec<PackageId>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Why a compilation produced nothing, apart from the errors its diagnostics tell.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum CompileError {
    #[error("the project root {0} is not a readable folder: {1}")]
    Root(PathBuf, String),
    #[error("the main file {0:?} is not a path inside the project: {1}")]
    Main(String, String),
    #[error("the page range {first}-{last} ends before it starts")]
    PageRange { first: usize, last: usize },
    #[error("the resolution {0} ppi is outside {MIN_PPI} to {MAX_PPI} ppi")]
    Ppi(f32),
    #[error("{0}")]
    PdfStandards(String),
    #[error(
        "the selection has {pages} pages, but at most {MAX_IMAGE_PAGES} are rendered as images at once. Select fewer pages"
    )]
    TooManyPages { pages: usize },
    #[error(
        "page {page} is {pixels} pixels at this resolution, over the {MAX_PIXELS_PER_PAGE}-pixel limit. Lower the ppi"
    )]
    PageTooLarge { page: usize, pixels: u64 },
    #[error("the output is over the {limit}-byte limit. Select fewer pages or lower the ppi")]
    OutputTooLarge { limit: usize },
    #[error("page {page} could not be encoded as PNG: {why}")]
    Png { page: usize, why: String },
}

impl Now {
    /// This moment, with the local offset the system's time zone has at it.
    pub fn current() -> Self {
        let now = ZonedDateTime::now();
        Self {
            unix_seconds: now.timestamp().as_second(),
            local_offset_seconds: now.offset().seconds(),
        }
    }

    /// This moment at `offset_seconds` from UTC.
    pub(crate) fn at_offset(&self, offset_seconds: i32) -> Option<ZonedDateTime> {
        let offset = Offset::from_seconds(offset_seconds).ok()?;
        Some(
            Timestamp::from_second(self.unix_seconds)
                .ok()?
                .to_zoned_datetime(TimeZone::fixed(offset)),
        )
    }
}

impl Compiled {
    /// Whether the compilation failed for packages it could not find, which a download of
    /// [`Self::missing_packages`] and a recompile can mend.
    pub fn needs_packages(&self) -> bool {
        !self.missing_packages.is_empty()
    }

    /// Whether the compilation produced its output: no error stopped it.
    pub fn succeeded(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
    }
}

/// Compiles `request`'s document. Errors in the document come back as diagnostics of a
/// [`Compiled`] without output, and only a request that cannot be compiled at all, or output past
/// the limits, is refused.
pub fn compile(request: &Request) -> Result<Compiled, CompileError> {
    let output = request.output.validated()?;
    let world = ProjectWorld::new(request)?;
    let Warned {
        output: document,
        warnings,
    } = typst::compile::<PagedDocument>(&world);
    let mut compiled = Compiled::default();
    let mut errors = Vec::new();
    match document {
        Ok(document) => {
            compiled.page_count = document.pages().len();
            if !output.layout_only {
                match output::export(&document, &output, &request.now) {
                    Ok(Ok((pages, bytes))) => {
                        compiled.pages = pages;
                        compiled.output = bytes;
                    }
                    Ok(Err(export_errors)) => errors.extend(export_errors),
                    Err(refused) => return Err(refused),
                }
            }
        }
        Err(compile_errors) => errors.extend(compile_errors),
    }
    compiled.diagnostics = errors
        .iter()
        .chain(&warnings)
        .map(|diagnostic| diagnostics::convert(&world, diagnostic))
        .collect();
    let read = world.read();
    compiled.files = read.files;
    compiled.opened = read.opened;
    compiled.missing_packages = read.missing;
    Ok(compiled)
}

/// The main file at `source` as a [`Request::main`] for a project at `root`: its path below
/// `root`, with `/` between its parts.
pub fn main_path(root: &Path, source: &Path) -> String {
    source
        .strip_prefix(root)
        .unwrap_or(source)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
