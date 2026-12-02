//! `pdf`: PDF files a `code` snippet reads, renders, takes images from and compares through the
//! `pdf` module, each job in the PDF engine's child process.
//!
//! Every call asks as a file read of each PDF it reads, which must be a file in the project, and
//! reads the file it asked about without following a link. `render` shows pages to the model as
//! images after the call's result, and needs a model that takes images. `images` writes a page's
//! embedded images below the folder `out` names, which must be in the project too. It names the
//! files once the engine found the images, asks to write each, and never replaces a file. Answers
//! that list pages carry at most [`MAX_ANSWER_BYTES`] of them, and say where they stop.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use caudra_files::fs::confined;
use caudra_pdf::{
    DiffOptions, ImageFormat, MAX_INPUT_BYTES, MAX_PAGES, PageImage, PdfError, RenderOptions,
    RenderPages, TextOptions,
};
use caudra_storage::media::{MediaStore, StoredMedia};
use caudra_storage::paths::incremental_canonicalize;
use caudra_workspace::RecordScope;
use futures_lite::future;
use serde::Serialize;
use serde_json::{Value, json};
use smol::Timer;
use workcell_mcp_web::MAX_EXTRACTED_TEXT_BYTES;

use super::typst::{
    MAX_PREVIEW_PAGES, UNWRITABLE_NAME, UntilStopped, WhenUnsettled, ask, canonical,
    confined_relative, field, filesystem_intent, invalid, keep, listed_pages, partly_written,
};
use crate::code::pdf::engine::{Engine, PdfEngineError, Place};
use crate::code::pdf::output::{IMAGE_NOUN, share};
use crate::code::pdf::{PdfAction, PdfOutput};
use crate::code::typst::output::{PAGE_NOUN, counted};
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind};
use crate::tools::image_bytes::prepare_bytes;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::{
    DescriptionContext, LockKey, PathGuards, ToolAudience, ToolContext, relative_path, resolve_path,
};
use crate::types::ToolOutput;

pub const NAME: &str = "pdf";
pub const DESCRIPTION: &str = "Reads, renders, takes images from and compares PDF files for the `pdf` module of the `code` tool.";
pub const UNAVAILABLE: &str = "pdf is unavailable: it works on this machine's files, and this session's tools run on another host, or the profile or `disabled_tools` turns off the `files` tool group";
const ACTION_FIELD: &str = "action";
const PATH_FIELD: &str = "path";
const A_FIELD: &str = "a";
const B_FIELD: &str = "b";
const PAGES_FIELD: &str = "pages";
const A_PAGES_FIELD: &str = "a_pages";
const B_PAGES_FIELD: &str = "b_pages";
const POSITIONS_FIELD: &str = "positions";
const BLOCKS_FIELD: &str = "blocks";
const PPI_FIELD: &str = "ppi";
const PAGE_FIELD: &str = "page";
const OUT_FIELD: &str = "out";
const SHOWN_FIELD: &str = "shown";
const CUT_FIELD: &str = "cut";
const FILE_FIELD: &str = "file";
const PAGES_SEPARATOR: char = ',';
const RANGE_SEPARATOR: char = '-';
const PNG_EXTENSION: &str = "png";
const JPEG_EXTENSION: &str = "jpg";
/// The resolution a render draws at when the call names none, as `typst.preview` does.
const DEFAULT_PPI: f32 = 96.0;
/// The most pages one render shows the model, as `typst.preview` does.
pub const MAX_SHOWN_PAGES: usize = MAX_PREVIEW_PAGES;
/// The most bytes of JSON pages a `text` or `info` answer carries: the cap web fetch and the
/// browser put on a PDF's text.
pub const MAX_ANSWER_BYTES: usize = MAX_EXTRACTED_TEXT_BYTES;
const MEBIBYTE: usize = 1024 * 1024;
/// How long `images` waits for other calls to finish with the files it writes, which no call
/// knew before the engine found the images.
const OUTPUT_LOCK_WAIT: Duration = Duration::from_secs(30);
const NO_STATE: &str = "the state directory is unavailable, so pdf cannot keep its images";
const NO_VISION: &str = "pdf.render shows pages as images, and this session's model does not take images. Use pdf.text to read the pages";
const OUTSIDE_PROJECT: &str =
    "is outside the project, and pdf reads and writes only files in the project";
const NOT_A_FILE: &str = "is not a file";
const UNREADABLE: &str = "cannot be read";
const BAD_PAGES: &str =
    "must be page numbers from 1: a number, a list such as [1, 3], or ranges such as \"1-3,5\"";
const PAGE_REQUIRED: &str = "page is required: the page whose images to write, from 1";
const OUT_REQUIRED: &str = "out is required: the folder to write the images in";
const OUT_IS_FILE: &str = "out names a file, not a folder";
const EXISTS: &str =
    "already exists, and pdf.images never replaces a file. Name another folder in out";
const NO_IMAGES: &str = "places no images. Nothing was written.";
const WRITE_REFUSED: &str = "writing the images was refused";
const OUTPUT_BUSY: &str = "other calls kept using the images' files. Nothing was written.";
const OUTPUT_MOVED: &str = "the out folder leads elsewhere than when it was approved";
const WRITE_FAILED: &str = "writing an image failed";
const STORE_FAILED: &str = "keeping a page image in the media store failed";
const NO_ANSWER: &str = "the PDF engine's answer could not be read";
const CANCELLED: &str = "the call was cancelled";
const ASK_FOR_LESS: &str = ". Ask for fewer pages, or a lower resolution";

pub struct PdfTool;

impl Tool for PdfTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        let actions: Vec<&str> = PdfAction::ALL.iter().map(|action| action.name()).collect();
        let pages = json!({"type": ["array", "string", "integer"], "items": {"type": "integer"}});
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": actions},
            PATH_FIELD: {"type": "string", "description": "The PDF; for diff, use a and b"},
            A_FIELD: {"type": "string", "description": "For diff: the first PDF"},
            B_FIELD: {"type": "string", "description": "For diff: the second PDF"},
            PAGES_FIELD: pages,
            A_PAGES_FIELD: pages,
            B_PAGES_FIELD: pages,
            POSITIONS_FIELD: {"type": "boolean", "description": "For text: positioned runs"},
            BLOCKS_FIELD: {"type": "boolean", "description": "For text: lines grouped into blocks"},
            PPI_FIELD: {"type": "number", "description": "For render: pixels per inch"},
            PAGE_FIELD: {"type": "integer", "description": "For images: the page"},
            OUT_FIELD: {"type": "string", "description": "For images: the folder to write in"},
        }, "required": [ACTION_FIELD], "additionalProperties": false})
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }

    fn tool_kind(&self) -> Option<&str> {
        Some("write")
    }

    fn has_read_only_calls(&self) -> bool {
        true
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        PdfCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.workspace_session.is_none()
}

/// What the call asks of the engine besides the PDFs.
#[derive(Debug, Default, PartialEq)]
struct Options {
    /// The pages to read, or of a diff's first PDF.
    pages: Option<Vec<usize>>,
    /// The pages of a diff's second PDF.
    other_pages: Option<Vec<usize>>,
    positions: bool,
    blocks: bool,
    ppi: f32,
    page: usize,
    out: Option<String>,
}

struct PdfCall {
    action: PdfAction,
    /// The PDFs as the call named them: one, or a diff's two.
    raw: Vec<String>,
    options: Options,
    input: Value,
    files: OnceLock<Files>,
}

/// The files a call works on, settled once, every link and `..` resolved: the PDFs, and the
/// folder `images` writes in.
#[derive(Clone, Debug)]
struct Files {
    pdfs: Vec<PathBuf>,
    folder: Option<PathBuf>,
}

fn required(input: &Value, name: &str) -> Result<String, ParseError> {
    field(input, name)?.ok_or_else(|| invalid(format!("{name} is required")))
}

/// The pages `name` holds: a page number, a list of them, or ranges written as `"1-3,5"`.
fn page_list(input: &Value, name: &str) -> Result<Option<Vec<usize>>, ParseError> {
    let refused = || invalid(format!("{name} {BAD_PAGES}"));
    let pages: Vec<usize> = match input.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(number)) => vec![page_number(number.as_u64()).ok_or_else(refused)?],
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| page_number(item.as_u64()))
            .collect::<Option<_>>()
            .ok_or_else(refused)?,
        Some(Value::String(text)) => page_ranges(text).ok_or_else(refused)?,
        Some(_) => return Err(refused()),
    };
    match pages.len() > MAX_PAGES {
        true => Err(invalid(format!("{name} names more than {MAX_PAGES} pages"))),
        false => Ok(Some(pages)),
    }
}

fn page_number(number: Option<u64>) -> Option<usize> {
    number.and_then(|number| usize::try_from(number).ok())
}

/// The pages `"1-3,5"` names, in order, or none when a range is malformed, starts at 0, runs
/// backwards, or the ranges name more than [`MAX_PAGES`] pages.
fn page_ranges(text: &str) -> Option<Vec<usize>> {
    let mut pages = Vec::new();
    for range in text.split(PAGES_SEPARATOR) {
        let (first, last) = range.split_once(RANGE_SEPARATOR).unwrap_or((range, range));
        let (first, last): (usize, usize) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
        if first == 0 || first > last || last - first >= MAX_PAGES - pages.len() {
            return None;
        }
        pages.extend(first..=last);
    }
    Some(pages)
}

impl PdfCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(PdfAction::parse)
            .ok_or_else(|| invalid("action must name a pdf call"))?;
        let raw = match action {
            PdfAction::Diff => vec![required(input, A_FIELD)?, required(input, B_FIELD)?],
            _ => vec![required(input, PATH_FIELD)?],
        };
        let pages = page_list(input, PAGES_FIELD)?;
        let options = match action {
            PdfAction::Info => Options::default(),
            PdfAction::Text => Options {
                pages,
                positions: field(input, POSITIONS_FIELD)?.unwrap_or_default(),
                blocks: field(input, BLOCKS_FIELD)?.unwrap_or_default(),
                ..Options::default()
            },
            PdfAction::Render => Options {
                pages,
                ppi: field(input, PPI_FIELD)?.unwrap_or(DEFAULT_PPI),
                ..Options::default()
            },
            PdfAction::Images => Options {
                page: field(input, PAGE_FIELD)?.ok_or_else(|| invalid(PAGE_REQUIRED))?,
                out: Some(field(input, OUT_FIELD)?.ok_or_else(|| invalid(OUT_REQUIRED))?),
                ..Options::default()
            },
            PdfAction::Diff => Options {
                other_pages: page_list(input, B_PAGES_FIELD)?.or_else(|| pages.clone()),
                pages: page_list(input, A_PAGES_FIELD)?.or(pages),
                ..Options::default()
            },
        };
        Ok(Self {
            action,
            raw,
            options,
            input: input.clone(),
            files: OnceLock::new(),
        })
    }

    /// The call's files, settled off the executor the first time they are asked for.
    async fn files(&self, ctx: &ToolContext) -> Result<&Files, ToolError> {
        if let Some(files) = self.files.get() {
            return Ok(files);
        }
        let (raw, out, cwd) = (
            self.raw.clone(),
            self.options.out.clone(),
            ctx.permissions.project_cwd(),
        );
        let files = smol::unblock(move || locate(&raw, out.as_deref(), &cwd)).await?;
        Ok(self.files.get_or_init(|| files))
    }
}

/// The files a call naming the PDFs `raw` and the folder `out` from the project at `cwd` works on,
/// refused when one leads out of the project or a PDF is not a file.
fn locate(raw: &[String], out: Option<&str>, cwd: &Path) -> Result<Files, ToolError> {
    let inside = |raw: &str| -> Result<PathBuf, ToolError> {
        let named = resolve_path(raw, cwd)
            .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
        let path = canonical(&named)?;
        match path.starts_with(cwd) {
            true => Ok(path),
            false => Err(ToolError::new(
                ToolFailure::InvalidInput,
                format!("{} {OUTSIDE_PROJECT}", path.display()),
            )),
        }
    };
    let pdfs = raw
        .iter()
        .map(|raw| {
            let path = inside(raw)?;
            match path.is_file() {
                true => Ok(path),
                false => Err(ToolError::new(
                    ToolFailure::NotFound,
                    format!("{} {NOT_A_FILE}", path.display()),
                )),
            }
        })
        .collect::<Result<_, _>>()?;
    let folder = out.map(inside).transpose()?;
    if folder.as_ref().is_some_and(|folder| folder.is_file()) {
        return Err(ToolError::new(ToolFailure::InvalidInput, OUT_IS_FILE));
    }
    if let Some(folder) = &folder
        && confined_relative(folder, cwd).is_none()
    {
        return Err(ToolError::new(
            ToolFailure::InvalidInput,
            format!("{} {UNWRITABLE_NAME}", folder.display()),
        ));
    }
    Ok(Files { pdfs, folder })
}

/// The bytes of the PDF at the canonical `path`, opened without following a link, and read no
/// further than one byte past [`MAX_INPUT_BYTES`].
fn read_pdf(path: &Path) -> Result<Vec<u8>, ToolError> {
    let unreadable = |why: String| {
        ToolError::new(
            ToolFailure::Other,
            format!("{} {UNREADABLE}: {why}", path.display()),
        )
    };
    let file = confined::open_no_follow(path).map_err(|error| unreadable(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| unreadable(error.to_string()))?;
    let size = bytes.len() as u64;
    if size > MAX_INPUT_BYTES {
        return Err(engine_error(PdfEngineError::Pdf(PdfError::TooLarge {
            size,
            limit: MAX_INPUT_BYTES,
        })));
    }
    Ok(bytes)
}

fn engine_error(error: PdfEngineError) -> ToolError {
    let failure = match error {
        PdfEngineError::Pdf(_) | PdfEngineError::TooLarge { .. } => ToolFailure::InvalidInput,
        PdfEngineError::Cancelled => ToolFailure::Cancelled,
        _ => ToolFailure::Other,
    };
    let mut message = error.to_string();
    if error.over_a_limit() {
        message.push_str(ASK_FOR_LESS);
    }
    ToolError::new(failure, message)
}

/// Takes a place on the engine, then reads the PDFs at `paths` and runs `job` on them there, off
/// the executor, stopping once the call is cancelled. The place comes first, so a call waiting
/// for the engine holds none of its PDFs' bytes.
async fn on_engine<T: Send + 'static>(
    ctx: &ToolContext,
    paths: Vec<PathBuf>,
    job: impl FnOnce(&Place, Vec<Vec<u8>>, &dyn Fn() -> bool) -> Result<T, PdfEngineError>
    + Send
    + 'static,
) -> Result<T, ToolError> {
    let cancel = ctx.cancel.clone();
    smol::unblock(move || {
        let stop = || cancel.is_cancelled();
        let place = Engine::current().place(&stop).map_err(engine_error)?;
        let pdfs = paths
            .iter()
            .map(|path| read_pdf(path))
            .collect::<Result<_, _>>()?;
        job(&place, pdfs, &stop).map_err(engine_error)
    })
    .await
}

fn answer_value(answer: &impl Serialize) -> Result<Value, ToolError> {
    serde_json::to_value(answer)
        .map_err(|error| ToolError::new(ToolFailure::Other, format!("{NO_ANSWER}: {error}")))
}

/// Keeps the leading entries of `value`'s `pages` whose JSON fits in [`MAX_ANSWER_BYTES`], and
/// says in its `cut` where they stop, adding that pages can be asked for when `ask_again`.
/// Gives the entries kept, and the note when it cut.
fn fit_pages(value: &mut Value, ask_again: bool) -> (usize, Option<String>) {
    let Some(pages) = value.get_mut(PAGES_FIELD).and_then(Value::as_array_mut) else {
        return (0, None);
    };
    let mut total = 0;
    let kept = pages
        .iter()
        .take_while(|page| {
            total += page.to_string().len();
            total <= MAX_ANSWER_BYTES
        })
        .count();
    if kept == pages.len() {
        return (kept, None);
    }
    let mut note = format!(
        "The pages from page {} on are left out: one answer carries at most {} MiB of pages.",
        pages[kept][PAGE_FIELD],
        MAX_ANSWER_BYTES / MEBIBYTE
    );
    if ask_again {
        note.push_str(" Ask for them with pages.");
    }
    pages.truncate(kept);
    value[CUT_FIELD] = json!(note);
    (kept, Some(note))
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => PNG_EXTENSION,
        ImageFormat::Jpeg => JPEG_EXTENSION,
    }
}

/// Where each of `images` of page `page` of the PDF at `pdf` goes in `folder`:
/// `<stem>-p<page>-<n>.<png|jpg>`, numbered from 1.
fn image_paths(folder: &Path, pdf: &Path, page: usize, images: &[PageImage]) -> Vec<PathBuf> {
    let stem = pdf
        .file_stem()
        .map(|stem| stem.to_string_lossy().replace(['\\', ':'], "-"))
        .unwrap_or_default();
    images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            folder.join(format!(
                "{stem}-p{page}-{}.{}",
                index + 1,
                extension(image.format)
            ))
        })
        .collect()
}

/// Writes each file of `files` as a new file in `folder`, which must still lead where it did when
/// the files were approved, and keeps each in `store`. Each file is opened through the folders on
/// its way from `/`, none of them followed if it became a link, so a folder swapped for a link
/// after the check never takes a file. A write that fails names the files written before it, and
/// none is installed once `stop` answers true.
fn write_images(
    folder: &Path,
    files: &[(PathBuf, Vec<u8>)],
    store: &MediaStore,
    cwd: &Path,
    stop: &dyn Fn() -> bool,
) -> Result<(Vec<String>, Vec<StoredMedia>), ToolError> {
    let failed = |why: String| match stop() {
        true => engine_error(PdfEngineError::Cancelled),
        false => ToolError::new(ToolFailure::Other, format!("{WRITE_FAILED}: {why}")),
    };
    let why = |error: confined::Error, path: &Path| {
        let moved = incremental_canonicalize(folder).as_deref() != Some(folder);
        match moved {
            true => OUTPUT_MOVED.to_owned(),
            false => format!("{}: {error}", path.display()),
        }
    };
    let target = create_folder(folder, cwd)
        .and_then(|()| confined::Root::new(folder))
        .and_then(|target| match target.path() == folder {
            true => Ok(target),
            false => Err(confined::Error::Escape),
        })
        .map_err(|error| partly_written(failed(why(error, folder)), &[], cwd))?;
    let (mut written, mut media) = (Vec::new(), Vec::new());
    for (path, bytes) in files {
        let created = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or(confined::Error::Path)
            .and_then(|name| target.upload(name, UntilStopped { bytes, stop }, false));
        if let Err(error) = created {
            return Err(partly_written(failed(why(error, path)), &written, cwd));
        }
        written.push(path.display().to_string());
        media.push(keep(store, bytes).map_err(|error| partly_written(error, &written, cwd))?);
    }
    Ok((written, media))
}

/// Creates `folder` and the folders above it that are missing, below the project at `cwd`.
pub(super) fn create_folder(folder: &Path, cwd: &Path) -> Result<(), confined::Error> {
    if folder.is_dir() {
        return Ok(());
    }
    let project = confined::Root::new(cwd)?;
    let relative = confined_relative(folder, project.path()).ok_or(confined::Error::Path)?;
    project.create_parents(&relative)?;
    match project.create(&relative, true) {
        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        created => created,
    }
}

impl ToolInvocation for PdfCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        let named: Vec<String> = self
            .raw
            .iter()
            .map(|raw| relative_path(raw, root))
            .collect();
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.action.name(),
            named.join(" and ")
        )))
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.files
            .get()
            .map(|files| files.pdfs.clone())
            .unwrap_or_default()
    }

    /// `images` is recorded as the folder it writes in, since its files are known only once the
    /// engine found the images.
    fn record_scope(&self, _ctx: &ToolContext, root: &Path) -> Option<RecordScope> {
        let folder = self.files.get()?.folder.clone()?;
        RecordScope::of_files(&[folder], root)
    }

    fn plan_mode_access(&self) -> PlanModeAccess {
        match self.action.writes() {
            true => PlanModeAccess::Refused,
            false => PlanModeAccess::ReadOnly,
        }
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match self.action.writes() {
            true => registered,
            false => ToolEffect::ReadOnly,
        }
    }

    /// Every call asks to read each PDF, as a file read of it would, so the rules that hold file
    /// reads hold it too. `images` asks to write its files once it knows them.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, UNAVAILABLE));
            }
            if self.action == PdfAction::Render && !ctx.model.supports_vision() {
                return Err(ToolError::new(ToolFailure::InvalidInput, NO_VISION));
            }
            let files = self.files(ctx).await?;
            let accesses: Vec<(&Path, PermissionResourceAccess)> = files
                .pdfs
                .iter()
                .map(|path| (path.as_path(), PermissionResourceAccess::Read))
                .collect();
            Ok(Some(filesystem_intent(
                PermissionResourceKind::File,
                &accesses,
                &ctx.permissions.project_cwd(),
            )))
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            match self.run(ctx).await {
                Ok((output, value)) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value);
                    }
                    let written = output.written.clone();
                    ToolExecResult::from(Ok(ToolOutput::Pdf(output))).with_written_paths(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl PdfCall {
    async fn run(&self, ctx: &ToolContext) -> Result<(PdfOutput, Value), ToolError> {
        let files = self.files(ctx).await?.clone();
        let cwd = ctx.permissions.project_cwd();
        let shown = |path: &Path| relative_path(&path.display().to_string(), &cwd);
        let mut output = PdfOutput {
            action: self.action,
            path: files.pdfs[0].display().to_string(),
            other: files.pdfs.get(1).map(|path| path.display().to_string()),
            pages: 0,
            changed_pages: None,
            written: Vec::new(),
            media: Vec::new(),
            shown: Vec::new(),
            previews: Vec::new(),
            changed_ratio: None,
            text: String::new(),
        };
        let named = shown(&files.pdfs[0]);
        let paths = files.pdfs.clone();
        let value = match self.action {
            PdfAction::Info => {
                let info = on_engine(ctx, paths, |place, mut pdfs, stop| {
                    place.info(&pdfs.swap_remove(0), stop)
                })
                .await?;
                let mut value = answer_value(&info)?;
                let (_, cut) = fit_pages(&mut value, false);
                let scanned = info.pages.iter().filter(|page| page.scanned).count();
                output.pages = info.page_count;
                output.text = format!(
                    "{named}: PDF {}, {}",
                    info.version,
                    counted(info.page_count, PAGE_NOUN)
                );
                if scanned > 0 {
                    output.text.push_str(&format!(", {scanned} scanned"));
                }
                output.text.push('.');
                if let Some(note) = cut {
                    output.text.push_str(&format!(" {note}"));
                }
                value
            }
            PdfAction::Text => self.text(ctx, paths, &named, &mut output).await?,
            PdfAction::Render => self.render(ctx, paths, &named, &mut output).await?,
            PdfAction::Images => self.images(ctx, &files, &named, &mut output, &cwd).await?,
            PdfAction::Diff => {
                let options = DiffOptions {
                    a_pages: self.options.pages.clone(),
                    b_pages: self.options.other_pages.clone(),
                };
                let diff = on_engine(ctx, paths, |place, pdfs, stop| {
                    place.diff(&pdfs[0], &pdfs[1], options, stop)
                })
                .await?;
                output.pages = diff.alignment.len();
                output.changed_pages = Some(diff.pages.len());
                output.changed_ratio = Some(diff.changed_ratio);
                output.text = format!(
                    "Compared {named} with {}: {} of {} changed, {} of their area.",
                    shown(&files.pdfs[1]),
                    diff.pages.len(),
                    counted(diff.alignment.len(), PAGE_NOUN),
                    share(diff.changed_ratio)
                );
                answer_value(&diff)?
            }
        };
        Ok((output, value))
    }

    /// Reads the text of the pages the call names, or of every page, until the next page would
    /// take the answer past [`MAX_ANSWER_BYTES`].
    async fn text(
        &self,
        ctx: &ToolContext,
        paths: Vec<PathBuf>,
        named: &str,
        output: &mut PdfOutput,
    ) -> Result<Value, ToolError> {
        let options = TextOptions {
            pages: self.options.pages.clone(),
            positions: self.options.positions,
            blocks: self.options.blocks,
            budget: Some(MAX_ANSWER_BYTES),
        };
        let read = on_engine(ctx, paths, |place, mut pdfs, stop| {
            place.text(&pdfs.swap_remove(0), options, stop)
        })
        .await?;
        let mut value = json!({PAGES_FIELD: answer_value(&read.pages)?});
        let (kept, cut) = fit_pages(&mut value, true);
        let cut = cut.or_else(|| {
            let page = read.stopped_before?;
            let note = match kept {
                0 if self.options.positions || self.options.blocks => format!(
                    "Page {page} alone is over {} MiB with its positions and blocks. Ask for it without positions or blocks.",
                    MAX_ANSWER_BYTES / MEBIBYTE
                ),
                _ => format!(
                    "The pages from page {page} on are left out: one answer carries at most {} MiB of pages. Ask for them with pages.",
                    MAX_ANSWER_BYTES / MEBIBYTE
                ),
            };
            value[CUT_FIELD] = json!(note);
            Some(note)
        });
        output.pages = kept;
        output.text = format!("Read the text of {} of {named}.", counted(kept, PAGE_NOUN));
        if let Some(note) = cut {
            output.text.push_str(&format!(" {note}"));
        }
        Ok(value)
    }

    /// Draws the pages the call names, or the first [`MAX_SHOWN_PAGES`], and keeps their images
    /// for the model.
    async fn render(
        &self,
        ctx: &ToolContext,
        paths: Vec<PathBuf>,
        named: &str,
        output: &mut PdfOutput,
    ) -> Result<Value, ToolError> {
        let pages = match self.options.pages.clone() {
            Some(pages) if pages.len() > MAX_SHOWN_PAGES => {
                return Err(ToolError::new(
                    ToolFailure::InvalidInput,
                    format!(
                        "pdf.render shows at most {MAX_SHOWN_PAGES} pages a call, and pages names {}. Ask for fewer pages",
                        pages.len()
                    ),
                ));
            }
            Some(pages) => RenderPages::Listed(pages),
            None => RenderPages::First(MAX_SHOWN_PAGES),
        };
        let store = crate::media::store_for(ctx.tool_output_store.as_deref())
            .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_STATE))?;
        let ppi = self.options.ppi;
        let rendered = on_engine(ctx, paths, move |place, mut pdfs, stop| {
            place.render(&pdfs.swap_remove(0), RenderOptions { pages, ppi }, stop)
        })
        .await?;
        let previews = smol::unblock(move || {
            rendered
                .into_iter()
                .map(|page| {
                    let mut image =
                        prepare_bytes(&format!("page {}", page.page), &page.png)?.source;
                    image.store_in(&store).map_err(|error| {
                        ToolError::new(ToolFailure::Other, format!("{STORE_FAILED}: {error}"))
                    })?;
                    Ok((page.page, image))
                })
                .collect::<Result<Vec<_>, ToolError>>()
        })
        .await?;
        (output.shown, output.previews) = previews.into_iter().unzip();
        output.pages = output.shown.len();
        output.text = format!(
            "Showing {} of {named} as images after this result.",
            listed_pages(&output.shown)
        );
        Ok(json!({SHOWN_FIELD: output.shown, PPI_FIELD: ppi}))
    }

    /// Writes the images page `page` places below the call's folder, as new files it asks to
    /// write, and answers where each went and the box it fills on the page.
    async fn images(
        &self,
        ctx: &ToolContext,
        files: &Files,
        named: &str,
        output: &mut PdfOutput,
        cwd: &Path,
    ) -> Result<Value, ToolError> {
        let page = self.options.page;
        let folder = files
            .folder
            .clone()
            .ok_or_else(|| invalid_input(OUT_REQUIRED))?;
        let images = on_engine(ctx, files.pdfs.clone(), move |place, mut pdfs, stop| {
            place.images(&pdfs.swap_remove(0), page, stop)
        })
        .await?;
        if images.is_empty() {
            output.text = format!("Page {page} of {named} {NO_IMAGES}");
            return Ok(json!([]));
        }
        let paths = image_paths(&folder, &files.pdfs[0], page, &images);
        if let Some(taken) = paths.iter().find(|path| path.symlink_metadata().is_ok()) {
            return Err(invalid_input(&format!("{} {EXISTS}", taken.display())));
        }
        let _guards = self.claim(ctx, &paths).await?;
        let entries: Vec<Value> = images
            .iter()
            .zip(&paths)
            .map(|(image, path)| {
                json!({
                    FILE_FIELD: relative_path(&path.display().to_string(), cwd),
                    "x": image.x, "y": image.y, "w": image.w, "h": image.h,
                    "width_px": image.width_px, "height_px": image.height_px,
                })
            })
            .collect();
        let store = crate::media::store_for(ctx.tool_output_store.as_deref())
            .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_STATE))?;
        let written: Vec<(PathBuf, Vec<u8>)> = paths
            .into_iter()
            .zip(images.into_iter().map(|image| image.bytes))
            .collect();
        let (root, cancel) = (cwd.to_path_buf(), ctx.cancel.clone());
        (output.written, output.media) = smol::unblock(move || {
            write_images(&folder, &written, &store, &root, &|| cancel.is_cancelled())
        })
        .await?;
        output.text = format!(
            "Wrote {} from page {page} of {named}.",
            counted(output.written.len(), IMAGE_NOUN)
        );
        Ok(Value::Array(entries))
    }

    /// Asks to write `paths` and holds them from other calls while they are written, since
    /// dispatch knew none of them before the call ran.
    async fn claim(&self, ctx: &ToolContext, paths: &[PathBuf]) -> Result<PathGuards, ToolError> {
        if let Some(reason) = paths
            .iter()
            .find_map(|path| ctx.permissions.boundary_block_reason(path))
        {
            return Err(ToolError::new(ToolFailure::Denied, reason));
        }
        let accesses: Vec<(&Path, PermissionResourceAccess)> = paths
            .iter()
            .map(|path| (path.as_path(), PermissionResourceAccess::Write))
            .collect();
        let intent = filesystem_intent(
            PermissionResourceKind::File,
            &accesses,
            &ctx.permissions.project_cwd(),
        );
        ask(
            ctx,
            NAME,
            intent,
            &self.input,
            WRITE_REFUSED,
            WhenUnsettled::Ask,
        )
        .await?;
        let keys: Vec<LockKey> = paths.iter().cloned().map(LockKey::Local).collect();
        ctx.cancel
            .race(future::or(
                async { Some(ctx.path_locks.acquire(&keys, &[]).await) },
                async {
                    Timer::after(OUTPUT_LOCK_WAIT).await;
                    None
                },
            ))
            .await
            .map_err(|_| ToolError::new(ToolFailure::Cancelled, CANCELLED))?
            .ok_or_else(|| ToolError::new(ToolFailure::Other, OUTPUT_BUSY))
    }
}

fn invalid_input(message: &str) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message.to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Cursor;
    use std::sync::Arc;

    use caudra_config::{Effect, PermissionRule};
    use caudra_providers::Model;
    use caudra_storage::StateDir;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use caudra_typst::{Format, Now, OutputOptions, PackageDirs, Request};
    use image::{ImageFormat as Encoding, Rgb, RgbImage};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::cancel::CancelToken;
    use crate::code::hosted::HostedCall;
    use crate::code::pdf::engine::take_every_place;
    use crate::tools::test_support::stub_ctx_in;
    use crate::types::ToolDoneEvent;

    const PDF: &str = "report.pdf";
    const REVISED: &str = "revised.pdf";
    const OUTSIDE: &str = "outside.pdf";
    const LINKED: &str = "linked.pdf";
    const MAIN: &str = "main.typ";
    const CHART: &str = "chart.png";
    const FIGURES: &str = "figures";
    const FIRST_IMAGE: &str = "figures/report-p1-1.png";
    const IMAGE_NAME: &str = "report-p1-1.png";
    const CHARTS: &str = "charts";
    const NESTED_FIGURES: &str = "charts/figures";
    const SOURCES: &str = "src";
    const ELSEWHERE: &str = "elsewhere";
    const STATE: &str = "state";
    const PROJECT: &str = "project";
    const CALL_ID: &str = "pdf-call";
    const MODEL: &str = "anthropic/claude-opus-4-8";
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const KEPT: &[u8] = b"kept";
    const LAYOUT: &str = "#set page(paper: \"a5\", margin: 2cm)\n";
    const FIRST: &str = "Apples grow on trees in the orchard behind the old farmhouse.";
    const SECOND: &str = "Bridges span the wide valley where the morning trains cross.";
    const INSERTED: &str = "Dolphins swim beside the boats that leave the harbour at dawn.";
    const HEADING: &str = "Findings";
    const WITH_IMAGE: &str =
        "#set page(paper: \"a5\", margin: 2cm)\n#image(\"chart.png\", width: 4cm)\n";
    const CHART_PIXELS: u32 = 40;
    const NINE_PAGES: &str = "1-9";
    const SMALL_SQUARE: &str =
        "#place(top + left, dx: 3cm, dy: 3cm, square(size: 6pt, fill: black))\n";
    const SMALL_CHANGE: &str = "under 0.1% changed";

    /// The PDF Typst compiles `source` to, with `files` beside it.
    fn typst(source: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join(MAIN), source).unwrap();
        for (name, bytes) in files {
            fs::write(directory.path().join(name), bytes).unwrap();
        }
        let request = Request {
            root: directory.path().to_owned(),
            main: MAIN.to_owned(),
            inputs: BTreeMap::new(),
            now: Now::current(),
            output: OutputOptions {
                format: Format::Pdf,
                ..OutputOptions::default()
            },
            packages: PackageDirs {
                cache: directory.path().join("cache"),
                data: None,
            },
            system_fonts: false,
        };
        let mut compiled = caudra_typst::compile(&request).unwrap();
        assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
        compiled.output.remove(0)
    }

    fn pages(texts: &[&str]) -> Vec<u8> {
        typst(&format!("{LAYOUT}{}", texts.join("\n#pagebreak()\n")), &[])
    }

    fn chart() -> Vec<u8> {
        let image = RgbImage::from_pixel(CHART_PIXELS, CHART_PIXELS, Rgb([200, 40, 40]));
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, Encoding::Png).unwrap();
        png.into_inner()
    }

    struct Project {
        _dir: TempDir,
        root: PathBuf,
        ctx: ToolContext,
    }

    impl Project {
        fn new(pdf: &[u8]) -> Self {
            Self::under(pdf, Vec::new())
        }

        /// A project at `<temp>/project` whose `report.pdf` holds `pdf`, its agent working under
        /// the configured `rules` with a model that takes images.
        fn under(pdf: &[u8], rules: Vec<PermissionRule>) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap().join(PROJECT);
            fs::create_dir(&root).unwrap();
            fs::write(root.join(PDF), pdf).unwrap();
            let mut ctx = stub_ctx_in(&root, rules);
            crate::tools::native::register(&ctx.registry, caudra_config::FeatureFlags::all())
                .unwrap();
            ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(StateDir::from_path(
                dir.path().join(STATE),
            ))));
            let mut project = Self {
                _dir: dir,
                root,
                ctx,
            };
            project.vision(true);
            project
        }

        fn vision(&mut self, vision: bool) {
            let mut model = Model::from_spec(MODEL).unwrap();
            model.supports_vision_override = Some(vision);
            self.ctx.model = Arc::new(model);
        }

        fn call(&self, input: Value) -> Result<(PdfOutput, Value), ToolError> {
            smol::block_on(PdfCall::parse(&input).unwrap().run(&self.ctx))
        }

        /// Runs `input` as dispatch runs a snippet's module call, permissions and all.
        fn dispatched(&self, input: Value) -> ToolDoneEvent {
            let mut ctx = self.ctx.clone();
            ctx.hosted = Some(HostedCall::new(NAME, input[ACTION_FIELD].to_string()));
            smol::block_on(tool_dispatch::run(
                &ctx.registry,
                None,
                CALL_ID.to_owned(),
                NAME,
                &input,
                &ctx,
                Emit::Silent,
            ))
        }
    }

    fn refused_as(error: ToolError, failure: ToolFailure, message: &str) {
        assert_eq!(error.failure, failure, "{}", error.message);
        assert!(error.message.contains(message), "{}", error.message);
    }

    #[test]
    fn info_counts_the_pages_and_their_sizes() {
        let project = Project::new(&pages(&[FIRST, SECOND]));
        let (output, value) = project
            .call(json!({"action": "info", "path": PDF}))
            .unwrap();
        assert_eq!(value["page_count"], 2);
        let page = &value[PAGES_FIELD][0];
        assert_eq!(
            (page[PAGE_FIELD].as_u64(), page["rotation"].as_u64()),
            (Some(1), Some(0))
        );
        assert!(page["width"].as_f64().unwrap() < page["height"].as_f64().unwrap());
        assert_eq!(page["scanned"], false);
        assert!(value.get(CUT_FIELD).is_none());
        assert_eq!(output.annotation(), "2 pages");
    }

    #[test_case(json!({}), false, false ; "text_alone")]
    #[test_case(json!({"positions": true}), true, false ; "with_positions")]
    #[test_case(json!({"blocks": true}), false, true ; "with_blocks")]
    #[test_case(json!({"positions": true, "blocks": true, "pages": "2"}), true, true ; "both_of_one_page")]
    fn text_reads_the_pages_asked_for(options: Value, runs: bool, blocks: bool) {
        let project = Project::new(&pages(&[&format!("= {HEADING}\n{FIRST}"), SECOND]));
        let mut input = json!({"action": "text", "path": PDF});
        input
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let (_, value) = project.call(input).unwrap();
        let read = value[PAGES_FIELD].as_array().unwrap();
        let last = read.last().unwrap();
        assert!(last["text"].as_str().unwrap().contains(SECOND), "{last}");
        assert_eq!(last.get("runs").is_some(), runs);
        assert_eq!(last.get("blocks").is_some(), blocks);
        if runs {
            let run = &last["runs"][0];
            assert!(run["x"].as_f64().unwrap() > 0.0 && run["font_size"].as_f64().unwrap() > 0.0);
        }
        if blocks && read.len() == 2 {
            let heading = &read[0]["blocks"][0];
            assert_eq!(
                (heading["text"].as_str(), heading["bold"].as_bool()),
                (Some(HEADING), Some(true))
            );
        }
    }

    #[test]
    fn pages_past_the_answer_limit_are_left_out_and_said() {
        let mut value = json!({PAGES_FIELD: [
            {PAGE_FIELD: 1, "text": "a"},
            {PAGE_FIELD: 2, "text": "b".repeat(MAX_ANSWER_BYTES)},
        ]});
        let (kept, note) = fit_pages(&mut value, true);
        assert_eq!(kept, 1);
        assert_eq!(value[PAGES_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(value[CUT_FIELD], json!(note.unwrap()));
        assert!(value[CUT_FIELD].as_str().unwrap().contains("page 2"));
    }

    #[test_case(json!({}), &[1, 2] ; "the_first_pages_when_none_are_named")]
    #[test_case(json!({"pages": [2]}), &[2] ; "the_pages_named")]
    fn render_shows_pages_as_images_and_writes_nothing(options: Value, shown: &[usize]) {
        let project = Project::new(&pages(&[FIRST, SECOND]));
        let mut input = json!({"action": "render", "path": PDF});
        input
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let (output, value) = project.call(input).unwrap();
        assert_eq!(value[SHOWN_FIELD], json!(shown));
        assert_eq!(ToolOutput::Pdf(output).images().len(), shown.len());
        assert_eq!(fs::read_dir(&project.root).unwrap().count(), 1);
    }

    #[test]
    fn render_refuses_more_pages_than_one_call_shows() {
        let project = Project::new(&pages(&[FIRST]));
        let error = project
            .call(json!({"action": "render", "path": PDF, "pages": NINE_PAGES}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, "at most 8 pages");
    }

    #[test]
    fn render_is_refused_when_the_model_takes_no_images() {
        let mut project = Project::new(&pages(&[FIRST]));
        project.vision(false);
        let done = project.dispatched(json!({"action": "render", "path": PDF}));
        assert!(done.is_error);
        assert!(
            done.output.as_text().contains(NO_VISION),
            "{}",
            done.output.as_text()
        );
    }

    #[test]
    fn images_writes_each_image_beside_its_box_and_never_replaces_a_file() {
        let project = Project::new(&typst(WITH_IMAGE, &[(CHART, &chart())]));
        let input = json!({"action": "images", "path": PDF, "page": 1, "out": FIGURES});
        let (output, value) = project.call(input.clone()).unwrap();
        let image = &value[0];
        assert_eq!(image[FILE_FIELD], FIRST_IMAGE);
        assert_eq!(image["width_px"], CHART_PIXELS);
        assert!(image["w"].as_f64().unwrap() > 0.0);
        let written = project.root.join(FIRST_IMAGE);
        assert!(fs::read(&written).unwrap().starts_with(PNG_MAGIC));
        assert_eq!(output.written, [written.display().to_string()]);
        assert_eq!(output.media.len(), 1);

        fs::write(&written, KEPT).unwrap();
        let error = project.call(input).unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, EXISTS);
        assert_eq!(fs::read(&written).unwrap(), KEPT);
    }

    #[test]
    fn images_ask_to_write_the_files_they_name() {
        let project = Project::under(
            &typst(WITH_IMAGE, &[(CHART, &chart())]),
            vec![PermissionRule {
                tool: caudra_config::ToolKey::native(NAME),
                scope: Some(FIRST_IMAGE.to_owned()),
                effect: Effect::Deny,
            }],
        );
        let error = project
            .call(json!({"action": "images", "path": PDF, "page": 1, "out": FIGURES}))
            .unwrap_err();
        refused_as(error, ToolFailure::Denied, WRITE_REFUSED);
        assert!(!project.root.join(FIRST_IMAGE).exists());
    }

    #[test]
    fn diff_aligns_an_inserted_page_and_measures_the_change() {
        let project = Project::new(&pages(&[FIRST, SECOND]));
        fs::write(
            project.root.join(REVISED),
            pages(&[FIRST, INSERTED, SECOND]),
        )
        .unwrap();
        let (output, value) = project
            .call(json!({"action": "diff", "a": PDF, "b": REVISED}))
            .unwrap();
        let pairs: Vec<Value> = value["alignment"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| json!([pair["a"], pair["b"]]))
            .collect();
        assert_eq!(pairs, [json!([1, 1]), json!([null, 2]), json!([2, 3])]);
        let inserted = &value["alignment"][1];
        assert_eq!(inserted["a_size"], Value::Null);
        assert!(
            inserted["b_size"]["width"].as_f64().unwrap()
                < inserted["b_size"]["height"].as_f64().unwrap()
        );
        let ratio = value["changed_ratio"].as_f64().unwrap();
        assert!(ratio > 0.0 && ratio < 1.0, "{ratio}");
        assert_eq!(value[PAGES_FIELD][0]["b"], 2);
        assert_eq!(output.changed_ratio, Some(ratio));
    }

    #[test]
    fn a_small_drawing_alone_shows_as_a_change_on_the_card() {
        let project = Project::new(&typst(LAYOUT, &[]));
        fs::write(
            project.root.join(REVISED),
            typst(&format!("{LAYOUT}{SMALL_SQUARE}"), &[]),
        )
        .unwrap();
        let (output, value) = project
            .call(json!({"action": "diff", "a": PDF, "b": REVISED}))
            .unwrap();
        assert_eq!(value[PAGES_FIELD].as_array().unwrap().len(), 1);
        assert_eq!(output.changed_pages, Some(1));
        assert_eq!(output.annotation(), SMALL_CHANGE);
    }

    /// A call takes its place on the engine before it reads its PDF: cancelled while every place
    /// is taken, it ends cancelled, never having read a PDF that became a link meanwhile.
    #[cfg(unix)]
    #[test]
    fn a_call_waits_for_the_engine_before_it_reads_the_pdf() {
        let mut project = Project::new(&pages(&[FIRST]));
        fs::write(project.root.join(REVISED), pages(&[SECOND])).unwrap();
        let call = PdfCall::parse(&json!({"action": "text", "path": PDF})).unwrap();
        smol::block_on(call.files(&project.ctx)).unwrap();
        fs::remove_file(project.root.join(PDF)).unwrap();
        std::os::unix::fs::symlink(REVISED, project.root.join(PDF)).unwrap();
        let (trigger, cancel) = CancelToken::new();
        drop(trigger);
        project.ctx.cancel = cancel;
        let _places = take_every_place();
        let error = smol::block_on(call.run(&project.ctx)).unwrap_err();
        refused_as(
            error,
            ToolFailure::Cancelled,
            &PdfEngineError::Cancelled.to_string(),
        );
    }

    #[test_case(json!({"action": "info", "path": PDF}) ; "info")]
    #[test_case(json!({"action": "diff", "a": REVISED, "b": PDF}) ; "either_side_of_a_diff")]
    fn every_call_asks_to_read_its_pdfs(input: Value) {
        let project = Project::under(
            &pages(&[FIRST]),
            vec![PermissionRule {
                tool: caudra_config::ToolKey::native(NAME),
                scope: Some(PDF.to_owned()),
                effect: Effect::Deny,
            }],
        );
        fs::write(project.root.join(REVISED), pages(&[SECOND])).unwrap();
        let done = project.dispatched(input);
        assert!(done.is_error, "{}", done.output.as_text());
    }

    #[test_case("file_read", PDF ; "a_file_read_deny_on_the_pdf")]
    #[test_case("file_write", FIRST_IMAGE ; "a_file_write_deny_on_an_image")]
    fn file_tool_denials_hold_pdf_too(tool: &str, scope: &str) {
        let project = Project::under(
            &typst(WITH_IMAGE, &[(CHART, &chart())]),
            vec![PermissionRule {
                tool: caudra_config::ToolKey::native(tool),
                scope: Some(scope.to_owned()),
                effect: Effect::Deny,
            }],
        );
        let done =
            project.dispatched(json!({"action": "images", "path": PDF, "page": 1, "out": FIGURES}));
        assert!(done.is_error, "{}", done.output.as_text());
        assert!(!project.root.join(FIRST_IMAGE).exists());
    }

    #[cfg_attr(unix, test_case(LINKED ; "through_a_link"))]
    #[test_case("../outside.pdf" ; "up_from_the_project")]
    fn a_pdf_outside_the_project_is_refused(named: &str) {
        let project = Project::new(&pages(&[FIRST]));
        let outside = project.root.with_file_name(OUTSIDE);
        fs::write(&outside, pages(&[SECOND])).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, project.root.join(LINKED)).unwrap();
        let error = project
            .call(json!({"action": "text", "path": named}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTSIDE_PROJECT);
    }

    #[test]
    fn images_write_only_inside_the_project() {
        let project = Project::new(&typst(WITH_IMAGE, &[(CHART, &chart())]));
        let error = project
            .call(json!({"action": "images", "path": PDF, "page": 1, "out": "../figures"}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTSIDE_PROJECT);
    }

    /// A folder on the way to `out` that became a link after the call was approved takes no file,
    /// whether the link leads out of the project or to another folder in it.
    #[cfg(unix)]
    #[test_case(FIGURES, FIGURES, false ; "the_folder_to_outside")]
    #[test_case(NESTED_FIGURES, CHARTS, false ; "a_folder_above_it_to_outside")]
    #[test_case(FIGURES, FIGURES, true ; "the_folder_to_another_in_the_project")]
    fn images_never_write_through_a_folder_that_became_a_link(
        out: &str,
        linked: &str,
        in_project: bool,
    ) {
        let project = Project::new(&[]);
        let target = match in_project {
            true => project.root.join(SOURCES),
            false => project.root.with_file_name(ELSEWHERE),
        };
        fs::create_dir_all(target.join(FIGURES)).unwrap();
        std::os::unix::fs::symlink(&target, project.root.join(linked)).unwrap();
        let folder = project.root.join(out);
        let store = crate::media::store_for(project.ctx.tool_output_store.as_deref()).unwrap();
        let files = [(folder.join(IMAGE_NAME), chart())];
        let error = write_images(&folder, &files, &store, &project.root, &|| false).unwrap_err();
        refused_as(error, ToolFailure::Other, OUTPUT_MOVED);
        assert!(!target.join(IMAGE_NAME).exists());
        assert!(!target.join(FIGURES).join(IMAGE_NAME).exists());
    }

    /// A call cancelled while an image is being written installs none of it, and no temporary
    /// file stays behind.
    #[test]
    fn a_cancelled_call_installs_no_image() {
        let project = Project::new(&[]);
        let folder = project.root.join(FIGURES);
        let store = crate::media::store_for(project.ctx.tool_output_store.as_deref()).unwrap();
        let files = [(folder.join(IMAGE_NAME), chart())];
        let checks = Cell::new(0);
        let stop = || {
            checks.set(checks.get() + 1);
            checks.get() > 1
        };
        let error = write_images(&folder, &files, &store, &project.root, &stop).unwrap_err();
        refused_as(
            error,
            ToolFailure::Cancelled,
            &PdfEngineError::Cancelled.to_string(),
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn images_refuse_a_folder_name_with_a_backslash() {
        let project = Project::new(&pages(&[FIRST]));
        let error = project
            .call(json!({"action": "images", "path": PDF, "page": 1, "out": "figures\\one"}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, UNWRITABLE_NAME);
    }

    #[test_case(json!(3), Some(vec![3]) ; "a_page_number")]
    #[test_case(json!([2, 4]), Some(vec![2, 4]) ; "a_list")]
    #[test_case(json!("1-3,5"), Some(vec![1, 2, 3, 5]) ; "ranges")]
    #[test_case(json!("3-1"), None ; "a_range_that_runs_backwards")]
    #[test_case(json!("0-2"), None ; "a_range_from_page_zero")]
    #[test_case(json!(format!("1-5,1-{}", usize::MAX)), None ; "a_range_to_the_largest_number_after_another")]
    #[test_case(json!(format!("1-{}", MAX_PAGES)), Some((1..=MAX_PAGES).collect()) ; "ranges_up_to_the_limit")]
    #[test_case(json!("1-"), None ; "an_open_range")]
    #[test_case(json!([1.5]), None ; "a_fraction")]
    fn pages_are_numbers_lists_or_ranges(pages: Value, expected: Option<Vec<usize>>) {
        let parsed = page_list(&json!({PAGES_FIELD: pages}), PAGES_FIELD);
        assert_eq!(parsed.ok().flatten(), expected);
    }
}
