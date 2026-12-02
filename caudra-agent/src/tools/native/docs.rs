//! `docs`: Word, PowerPoint and Excel files a `code` snippet reads, inspects and converts through
//! the `docs` module, each document read in the Office engine's child process.
//!
//! Every call asks as a file read of the document, which must be a file in the project, and reads
//! it without following a link. `convert` writes one new file in the project, asking as a file
//! write of it does, and never replaces a file. Its PDF is the document's Markdown typeset in the
//! Typst engine's process.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use caudra_files::fs::confined;
use caudra_office::{Format, MAX_INPUT_BYTES, OfficeError, Output};
use caudra_typst::OutputOptions;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::pdf::{MAX_ANSWER_BYTES, create_folder};
use super::typst::{
    UNWRITABLE_NAME, UntilStopped, canonical, confined_relative, field, filesystem_intent, invalid,
};
use crate::code::office::engine::{Engine, OfficeEngineError, Place};
use crate::code::office::{DocsAction, DocsFormat, DocsOutput, DocsTarget};
use crate::code::typst::engine as typst_engine;
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path};
use crate::types::ToolOutput;

pub const NAME: &str = "docs";
pub const DESCRIPTION: &str = "Reads, inspects and converts Word, PowerPoint and Excel files for the `docs` module of the `code` tool.";
pub const UNAVAILABLE: &str = "docs is unavailable: it works on this machine's files, and this session's tools run on another host, or the profile or `disabled_tools` turns off the `files` tool group";
const ACTION_FIELD: &str = "action";
const PATH_FIELD: &str = "path";
const FORMAT_FIELD: &str = "format";
const TO_FIELD: &str = "to";
const OUT_FIELD: &str = "out";
const TEXT_FIELD: &str = "text";
const CUT_FIELD: &str = "cut";
const PAGES_FIELD: &str = "pages";
/// The file the Typst engine compiles a conversion to PDF from, in a folder of its own.
const TYPST_MAIN: &str = "main.typ";
const MEBIBYTE: usize = 1024 * 1024;
const READ_FORMATS: [DocsTarget; 2] = [DocsTarget::Markdown, DocsTarget::Text];
const CONVERT_TARGETS: [DocsTarget; 2] = [DocsTarget::Markdown, DocsTarget::Pdf];
const OUTSIDE_PROJECT: &str =
    "is outside the project, and docs reads and writes only files in the project";
const NOT_A_FILE: &str = "is not a file";
const UNREADABLE: &str = "cannot be read";
const BAD_FORMAT: &str = "format must be \"markdown\" or \"text\"";
const BAD_TO: &str = "to is required: \"markdown\" or \"pdf\"";
const EXISTS: &str =
    "already exists, and docs.convert never replaces a file. Name another file in out";
const OUT_IS_DOCUMENT: &str = "out names the document itself";
const WRITE_FAILED: &str = "writing the converted file failed";
const FOLDER_MOVED: &str = "its folder leads elsewhere than when the call was approved";
const NO_PDF: &str = "typesetting the document as a PDF failed";
const NO_TEMPORARY: &str = "a temporary folder for typesetting the PDF could not be made";

pub struct DocsTool;

impl Tool for DocsTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        let actions: Vec<&str> = DocsAction::ALL.iter().map(|action| action.name()).collect();
        let formats: Vec<&str> = READ_FORMATS.iter().map(|format| format.name()).collect();
        let targets: Vec<&str> = CONVERT_TARGETS.iter().map(|target| target.name()).collect();
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": actions},
            PATH_FIELD: {"type": "string", "description": "The .docx, .doc, .pptx, .ppt, .xlsx or .xls file"},
            FORMAT_FIELD: {"type": "string", "enum": formats, "description": "For read"},
            TO_FIELD: {"type": "string", "enum": targets, "description": "For convert"},
            OUT_FIELD: {"type": "string", "description": "For convert: the file to write"},
        }, "required": [ACTION_FIELD, PATH_FIELD], "additionalProperties": false})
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
        DocsCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.workspace_session.is_none()
}

struct DocsCall {
    action: DocsAction,
    raw: String,
    /// What `read` gives, or `convert` writes.
    target: DocsTarget,
    out: Option<String>,
    files: OnceLock<Files>,
}

/// The files a call works on, settled once, every link and `..` resolved: the document, and the
/// file `convert` writes.
#[derive(Clone, Debug)]
struct Files {
    document: PathBuf,
    out: Option<PathBuf>,
}

/// `name`'s value among `targets`, or `fallback` when the call leaves it out.
fn target(
    input: &Value,
    name: &str,
    targets: &[DocsTarget],
    fallback: Option<DocsTarget>,
    refused: &str,
) -> Result<DocsTarget, ParseError> {
    let named: Option<String> = field(input, name)?;
    named
        .map(|named| DocsTarget::parse(&named).filter(|target| targets.contains(target)))
        .unwrap_or(fallback)
        .ok_or_else(|| invalid(refused))
}

impl DocsCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(DocsAction::parse)
            .ok_or_else(|| invalid("action must name a docs call"))?;
        let raw = field(input, PATH_FIELD)?.ok_or_else(|| invalid("path is required"))?;
        let (target, out) = match action {
            DocsAction::Info => (DocsTarget::Markdown, None),
            DocsAction::Read => (
                target(
                    input,
                    FORMAT_FIELD,
                    &READ_FORMATS,
                    Some(DocsTarget::Markdown),
                    BAD_FORMAT,
                )?,
                None,
            ),
            DocsAction::Convert => (
                target(input, TO_FIELD, &CONVERT_TARGETS, None, BAD_TO)?,
                field(input, OUT_FIELD)?,
            ),
        };
        Ok(Self {
            action,
            raw,
            target,
            out,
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
            self.out.clone(),
            ctx.permissions.project_cwd(),
        );
        let target = self.action.writes().then_some(self.target);
        let files = smol::unblock(move || locate(&raw, target, out.as_deref(), &cwd)).await?;
        Ok(self.files.get_or_init(|| files))
    }
}

/// The files a call naming the document `raw` from the project at `cwd` works on, with the file
/// a conversion to `target` writes: `out`, or the document's name with the target's extension
/// beside it. Refused when one leads out of the project, the document is not a file, or the
/// file to write is there already.
fn locate(
    raw: &str,
    target: Option<DocsTarget>,
    out: Option<&str>,
    cwd: &Path,
) -> Result<Files, ToolError> {
    let inside = |named: &str| -> Result<PathBuf, ToolError> {
        let path = canonical(named)?;
        match path.starts_with(cwd) {
            true => Ok(path),
            false => Err(ToolError::new(
                ToolFailure::InvalidInput,
                format!("{} {OUTSIDE_PROJECT}", path.display()),
            )),
        }
    };
    let resolve = |raw: &str| {
        resolve_path(raw, cwd)
            .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))
            .and_then(|named| inside(&named))
    };
    let document = resolve(raw)?;
    if !document.is_file() {
        return Err(ToolError::new(
            ToolFailure::NotFound,
            format!("{} {NOT_A_FILE}", document.display()),
        ));
    }
    let Some(target) = target else {
        return Ok(Files {
            document,
            out: None,
        });
    };
    let out = match out {
        Some(out) => resolve(out)?,
        None => inside(
            &document
                .with_extension(target.extension())
                .to_string_lossy(),
        )?,
    };
    if out == document {
        return Err(invalid_input(OUT_IS_DOCUMENT.to_owned()));
    }
    if out.symlink_metadata().is_ok() {
        return Err(invalid_input(format!("{} {EXISTS}", out.display())));
    }
    if confined_relative(&out, cwd).is_none() {
        return Err(invalid_input(format!(
            "{} {UNWRITABLE_NAME}",
            out.display()
        )));
    }
    Ok(Files {
        document,
        out: Some(out),
    })
}

/// The bytes of the document at the canonical `path`, opened without following a link and read
/// no further than one byte past [`MAX_INPUT_BYTES`], with its format.
fn read_document(path: &Path) -> Result<(Vec<u8>, Format), ToolError> {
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
        return Err(engine_error(OfficeEngineError::Office(
            OfficeError::TooLarge {
                size,
                limit: MAX_INPUT_BYTES,
            },
        )));
    }
    let extension = path.extension().and_then(|extension| extension.to_str());
    let format = Format::detect(&bytes, extension)
        .map_err(|error| engine_error(OfficeEngineError::Office(error)))?;
    Ok((bytes, format))
}

fn engine_error(error: OfficeEngineError) -> ToolError {
    let failure = match error {
        OfficeEngineError::Office(_) | OfficeEngineError::TooLarge { .. } => {
            ToolFailure::InvalidInput
        }
        OfficeEngineError::Cancelled => ToolFailure::Cancelled,
        _ => ToolFailure::Other,
    };
    ToolError::new(failure, error.to_string())
}

fn invalid_input(message: String) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message)
}

/// Takes a place on the engine, then reads the document at `path` and runs `job` on it there,
/// off the executor, stopping once the call is cancelled. The place comes first, so a call
/// waiting for the engine holds none of the document's bytes.
async fn on_engine<T: Send + 'static>(
    ctx: &ToolContext,
    path: PathBuf,
    job: impl FnOnce(&Place, &[u8], Format, &dyn Fn() -> bool) -> Result<T, OfficeEngineError>
    + Send
    + 'static,
) -> Result<(T, Format), ToolError> {
    let cancel = ctx.cancel.clone();
    smol::unblock(move || {
        let stop = || cancel.is_cancelled();
        let place = Engine::current().place(&stop).map_err(engine_error)?;
        let (bytes, format) = read_document(&path)?;
        let done = job(&place, &bytes, format, &stop).map_err(engine_error)?;
        Ok((done, format))
    })
    .await
}

/// `text` cut at the last line that ends within [`MAX_ANSWER_BYTES`], with the note that says
/// so, or whole.
fn fit(mut text: String) -> (String, Option<String>) {
    if text.len() <= MAX_ANSWER_BYTES {
        return (text, None);
    }
    let mut end = MAX_ANSWER_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').unwrap_or(end);
    text.truncate(end);
    let note = format!(
        "The text past {} MiB is left out: one answer carries at most {} MiB. Convert the document to Markdown and read that file in parts.",
        MAX_ANSWER_BYTES / MEBIBYTE,
        MAX_ANSWER_BYTES / MEBIBYTE
    );
    (text, Some(note))
}

/// Writes `bytes` as the new file `out`, the path that was approved, never replacing a file. The
/// folders it lacks are made below the project at `cwd`, and the file goes into its folder only
/// while that folder still is the approved one, opened through the folders on its way from `/`
/// without following a link. Nothing is installed once `stop` answers true.
fn write_new(
    out: &Path,
    bytes: &[u8],
    cwd: &Path,
    stop: &dyn Fn() -> bool,
) -> Result<(), ToolError> {
    let failed = |why: String| match stop() {
        true => engine_error(OfficeEngineError::Cancelled),
        false => ToolError::new(
            ToolFailure::Other,
            format!("{WRITE_FAILED}: {}: {why}", out.display()),
        ),
    };
    let (Some(folder), Some(name)) = (out.parent(), out.file_name().and_then(OsStr::to_str)) else {
        return Err(failed(UNWRITABLE_NAME.to_owned()));
    };
    let target = create_folder(folder, cwd)
        .and_then(|()| confined::Root::new(folder))
        .and_then(|target| match target.path() == folder {
            true => Ok(target),
            false => Err(confined::Error::Escape),
        })
        .map_err(|error| match error {
            confined::Error::Escape => failed(FOLDER_MOVED.to_owned()),
            error => failed(error.to_string()),
        })?;
    match target.upload(name, UntilStopped { bytes, stop }, false) {
        Ok(_) => Ok(()),
        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {
            Err(invalid_input(format!("{} {EXISTS}", out.display())))
        }
        Err(error) => Err(failed(error.to_string())),
    }
}

/// The PDF the Typst document `source` compiles to, with its page count, compiled in the Typst
/// engine from a temporary folder that holds only `source`.
fn typeset(source: &str, stop: &dyn Fn() -> bool) -> Result<(Vec<u8>, usize), ToolError> {
    let failed = |why: String| ToolError::new(ToolFailure::Other, format!("{NO_PDF}: {why}"));
    let folder = TempDir::new().map_err(|error| failed(format!("{NO_TEMPORARY}: {error}")))?;
    fs::write(folder.path().join(TYPST_MAIN), source)
        .map_err(|error| failed(format!("{NO_TEMPORARY}: {error}")))?;
    let request = typst_engine::request(
        folder.path().to_path_buf(),
        TYPST_MAIN.to_owned(),
        OutputOptions::default(),
    )
    .map_err(|error| failed(error.to_string()))?;
    let mut compiled = typst_engine::compile(request, stop).map_err(|error| {
        let failure = match error {
            typst_engine::TypstError::Cancelled => ToolFailure::Cancelled,
            _ => ToolFailure::Other,
        };
        ToolError::new(failure, format!("{NO_PDF}: {error}"))
    })?;
    if !compiled.succeeded() || compiled.output.is_empty() {
        let errors: Vec<String> = compiled
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.clone())
            .collect();
        return Err(failed(errors.join("; ")));
    }
    Ok((compiled.output.swap_remove(0), compiled.page_count))
}

impl ToolInvocation for DocsCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.action.name(),
            relative_path(&self.raw, root)
        )))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.files
            .get()
            .and_then(|files| files.out.clone())
            .into_iter()
            .collect()
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.files
            .get()
            .map(|files| vec![files.document.clone()])
            .unwrap_or_default()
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

    /// Every call asks to read the document, as a file read of it would, so the rules that hold
    /// file reads hold it too, and `convert` to write its file, as a file write would.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, UNAVAILABLE));
            }
            let files = self.files(ctx).await?;
            let accesses: Vec<(&Path, PermissionResourceAccess)> =
                [(files.document.as_path(), PermissionResourceAccess::Read)]
                    .into_iter()
                    .chain(
                        files
                            .out
                            .as_deref()
                            .map(|out| (out, PermissionResourceAccess::Write)),
                    )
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
                    let written = output.written.clone().into_iter().collect();
                    ToolExecResult::from(Ok(ToolOutput::Docs(output))).with_written_paths(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl DocsCall {
    async fn run(&self, ctx: &ToolContext) -> Result<(DocsOutput, Value), ToolError> {
        let files = self.files(ctx).await?.clone();
        let cwd = ctx.permissions.project_cwd();
        let shown = |path: &Path| relative_path(&path.display().to_string(), &cwd);
        let named = shown(&files.document);
        let document = files.document.clone();
        match self.action {
            DocsAction::Info => {
                let (info, format) = on_engine(ctx, document, |place, bytes, format, stop| {
                    place.info(bytes, format, stop)
                })
                .await?;
                let mut output = self.output(&files, format.into());
                output.pages = info.pages.map(|pages| pages as usize);
                output.slides = info.slides;
                output.sheets = info.sheets;
                output.comments = info.review.as_ref().map(|review| review.comments);
                output.changes = info
                    .review
                    .as_ref()
                    .map(|review| review.insertions + review.deletions);
                output.text = format!(
                    "{named}: {}, {}.",
                    output.format.name(),
                    output.annotation()
                );
                let value = json!({
                    FORMAT_FIELD: output.format,
                    PAGES_FIELD: info.pages,
                    "slides": info.slides,
                    "sheets": info.sheets,
                    "metadata": info.metadata,
                    "review": info.review,
                    "review_unreadable": info.review_unreadable,
                });
                Ok((output, value))
            }
            DocsAction::Read => {
                let converted = match self.target {
                    DocsTarget::Text => Output::Text,
                    _ => Output::Markdown,
                };
                let (text, format) = on_engine(ctx, document, move |place, bytes, format, stop| {
                    place.convert(bytes, format, converted, stop)
                })
                .await?;
                let (text, cut) = fit(text);
                let mut output = self.output(&files, format.into());
                output.to = Some(self.target);
                output.lines = Some(text.lines().count());
                output.cut = cut.is_some();
                output.text = format!(
                    "Read {named} as {}: {}.",
                    self.target.name(),
                    output.annotation()
                );
                if let Some(note) = &cut {
                    output.text.push_str(&format!(" {note}"));
                }
                let value = json!({
                    TEXT_FIELD: text,
                    FORMAT_FIELD: self.target,
                    CUT_FIELD: cut,
                });
                Ok((output, value))
            }
            DocsAction::Convert => self.convert(ctx, &files, &named, &cwd).await,
        }
    }

    /// What every call reports of the document at `files`, in `format`, before what it found.
    fn output(&self, files: &Files, format: DocsFormat) -> DocsOutput {
        DocsOutput {
            action: self.action,
            path: files.document.display().to_string(),
            format,
            to: None,
            written: None,
            pages: None,
            slides: None,
            sheets: None,
            lines: None,
            comments: None,
            changes: None,
            cut: false,
            text: String::new(),
        }
    }

    /// Writes the document as Markdown, or as the PDF its Markdown typesets to, as a new file.
    async fn convert(
        &self,
        ctx: &ToolContext,
        files: &Files,
        named: &str,
        cwd: &Path,
    ) -> Result<(DocsOutput, Value), ToolError> {
        let out = files
            .out
            .clone()
            .ok_or_else(|| invalid_input(OUT_IS_DOCUMENT.to_owned()))?;
        let target = self.target;
        let document = files.document.clone();
        let (converted, format) =
            on_engine(
                ctx,
                document,
                move |place, bytes, format, stop| match target {
                    DocsTarget::Pdf => place.typst(bytes, format, stop),
                    _ => place.convert(bytes, format, Output::Markdown, stop),
                },
            )
            .await?;
        let (bytes, pages) = match target {
            DocsTarget::Pdf => {
                let cancel = ctx.cancel.clone();
                let (pdf, pages) =
                    smol::unblock(move || typeset(&converted, &|| cancel.is_cancelled())).await?;
                (pdf, Some(pages))
            }
            _ => (converted.into_bytes(), None),
        };
        let (path, root, cancel) = (out.clone(), cwd.to_path_buf(), ctx.cancel.clone());
        smol::unblock(move || write_new(&path, &bytes, &root, &|| cancel.is_cancelled())).await?;
        let written = relative_path(&out.display().to_string(), cwd);
        let mut output = self.output(files, format.into());
        output.to = Some(target);
        output.written = Some(out.display().to_string());
        output.pages = pages;
        output.text = format!("Wrote {written} from {named}: {}.", output.annotation());
        Ok((
            output,
            json!({OUT_FIELD: written, TO_FIELD: target, PAGES_FIELD: pages}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use caudra_config::{Effect, PermissionRule, ToolKey};
    use caudra_pdf::TextOptions;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::cancel::CancelToken;
    use crate::code::hosted::HostedCall;
    use crate::code::office::engine::take_every_place;
    use crate::code::pdf::engine::Engine as PdfEngine;
    use crate::tools::PLAN_WRITE_RESTRICTED;
    use crate::tools::test_support::stub_ctx_in;
    use crate::types::ToolDoneEvent;

    /// Two comments, an insertion and a deletion.
    const REVIEW: &[u8] = include_bytes!("../../../../caudra-office/fixtures/review.docx");
    /// Four slides with notes, a table and a picture.
    const DECK: &[u8] = include_bytes!("../../../../caudra-office/fixtures/deck.pptx");
    /// Two sheets.
    const SHEET: &[u8] = include_bytes!("../../../../caudra-office/fixtures/sheet.xlsx");
    /// Headings, lists, a table, an image and a link.
    const RICH: &[u8] = include_bytes!("../../../../caudra-office/fixtures/rich.docx");
    const DOCUMENT: &str = "contract.docx";
    const MARKDOWN: &str = "contract.md";
    const PDF: &str = "contract.pdf";
    const ELSEWHERE: &str = "notes/contract.md";
    const NOTES: &str = "notes";
    const SOURCES: &str = "src";
    const BACKSLASHED: &str = "notes\\contract.md";
    const OUTSIDE: &str = "outside.docx";
    const LINKED: &str = "linked.docx";
    const PROJECT: &str = "project";
    const PLAN: &str = "plan.md";
    const CALL_ID: &str = "docs-call";
    const KEPT: &[u8] = b"kept";
    const PDF_MAGIC: &[u8] = b"%PDF";
    const INSERTION: &str = "{++ INSERTEDSENTENCE Payment is due within thirty days.++}";
    const COMMENT: &str = "{==EUR 4,000==}{>>Carol Counsel: COMMENTBODY";
    const TITLE: &str = "Contract Draft";
    /// The title, a list item and a table cell of `RICH`.
    const RICH_SHOWN: [&str; 3] = ["Quarterly Operations Report", "Northern region", "1,200"];

    struct Project {
        _dir: TempDir,
        root: PathBuf,
        ctx: ToolContext,
    }

    impl Project {
        fn new(document: &[u8]) -> Self {
            Self::under(document, Vec::new())
        }

        /// A project at `<temp>/project` whose `contract.docx` holds `document`, its agent
        /// working under the configured `rules`.
        fn under(document: &[u8], rules: Vec<PermissionRule>) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap().join(PROJECT);
            fs::create_dir(&root).unwrap();
            fs::write(root.join(DOCUMENT), document).unwrap();
            let ctx = stub_ctx_in(&root, rules);
            crate::tools::native::register(&ctx.registry, caudra_config::FeatureFlags::all())
                .unwrap();
            Self {
                _dir: dir,
                root,
                ctx,
            }
        }

        fn call(&self, input: Value) -> Result<(DocsOutput, Value), ToolError> {
            smol::block_on(DocsCall::parse(&input).unwrap().run(&self.ctx))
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

    fn deny(scope: &str) -> Vec<PermissionRule> {
        denied_to(NAME, scope)
    }

    fn denied_to(tool: &str, scope: &str) -> Vec<PermissionRule> {
        vec![PermissionRule {
            tool: ToolKey::native(tool),
            scope: Some(scope.to_owned()),
            effect: Effect::Deny,
        }]
    }

    #[test_case("file_read", DOCUMENT, json!({"action": "read", "path": DOCUMENT}) ; "a_file_read_deny_on_the_document")]
    #[test_case("file_write", MARKDOWN, json!({"action": "convert", "path": DOCUMENT, "to": "markdown"}) ; "a_file_write_deny_on_the_output")]
    fn file_tool_denials_hold_docs_too(tool: &str, scope: &str, input: Value) {
        let project = Project::under(REVIEW, denied_to(tool, scope));
        let done = project.dispatched(input);
        assert!(done.is_error, "{}", done.output.as_text());
        assert!(!project.root.join(MARKDOWN).exists());
    }

    #[test]
    fn info_counts_a_word_documents_comments_and_changes() {
        let project = Project::new(REVIEW);
        let (output, value) = project
            .call(json!({"action": "info", "path": DOCUMENT}))
            .unwrap();
        assert_eq!(value[FORMAT_FIELD], "docx");
        assert_eq!(value["metadata"]["title"], TITLE);
        assert_eq!(
            value["review"],
            json!({"comments": 2, "insertions": 1, "deletions": 1, "formatting_changes": 0})
        );
        assert_eq!((output.comments, output.changes), (Some(2), Some(2)));
    }

    #[test_case(DECK, "pptx", "slides", 4 ; "a_deck")]
    #[test_case(SHEET, "xlsx", "sheets", 2 ; "a_workbook")]
    fn info_counts_slides_and_sheets(document: &[u8], format: &str, field: &str, count: usize) {
        let project = Project::new(document);
        let (output, value) = project
            .call(json!({"action": "info", "path": DOCUMENT}))
            .unwrap();
        assert_eq!(value[FORMAT_FIELD], format);
        assert_eq!(value[field], count);
        assert_eq!(value["review"], Value::Null);
        assert_eq!(output.format.name(), format);
    }

    #[test_case(json!({}), INSERTION ; "markdown")]
    #[test_case(json!({"format": "text"}), COMMENT ; "text")]
    fn read_shows_tracked_changes_and_comments_in_critic_markup(options: Value, shown: &str) {
        let project = Project::new(REVIEW);
        let mut input = json!({"action": "read", "path": DOCUMENT});
        input
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let (output, value) = project.call(input).unwrap();
        let text = value[TEXT_FIELD].as_str().unwrap();
        assert!(text.contains(shown), "{text}");
        assert_eq!(value[CUT_FIELD], Value::Null);
        assert_eq!(output.lines, Some(text.lines().count()));
    }

    #[test]
    fn a_text_past_the_answer_limit_stops_at_a_line_and_says_so() {
        let line = "a".repeat(1000);
        let text = vec![line.as_str(); MAX_ANSWER_BYTES / 1000 + 10].join("\n");
        let (kept, note) = fit(text);
        assert!(kept.len() <= MAX_ANSWER_BYTES && kept.ends_with('a'));
        assert!(note.unwrap().contains("left out"));
    }

    #[test]
    fn convert_writes_markdown_beside_the_document_and_never_replaces_a_file() {
        let project = Project::new(REVIEW);
        let input = json!({"action": "convert", "path": DOCUMENT, "to": "markdown"});
        let (output, value) = project.call(input.clone()).unwrap();
        let written = project.root.join(MARKDOWN);
        assert_eq!(value[OUT_FIELD], MARKDOWN);
        assert_eq!(output.written, Some(written.display().to_string()));
        assert!(fs::read_to_string(&written).unwrap().contains(INSERTION));

        fs::write(&written, KEPT).unwrap();
        let error = project.call(input).unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, EXISTS);
        assert_eq!(fs::read(&written).unwrap(), KEPT);
    }

    #[test]
    fn convert_writes_where_out_says() {
        let project = Project::new(REVIEW);
        let (_, value) = project
            .call(
                json!({"action": "convert", "path": DOCUMENT, "to": "markdown", "out": ELSEWHERE}),
            )
            .unwrap();
        assert_eq!(value[OUT_FIELD], ELSEWHERE);
        assert!(project.root.join(ELSEWHERE).is_file());
    }

    /// A backslash is part of a name on Unix, so the file approved and the file written could
    /// differ if it were read as a separator: such a name is refused before anything is asked.
    #[cfg(unix)]
    #[test]
    fn convert_refuses_a_name_with_a_backslash() {
        let project = Project::new(REVIEW);
        let error = project
            .call(json!({"action": "convert", "path": DOCUMENT, "to": "markdown", "out": BACKSLASHED}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, UNWRITABLE_NAME);
        assert_eq!(fs::read_dir(&project.root).unwrap().count(), 1);
    }

    /// A folder on the way to `out` that became a link after the call was approved takes no file,
    /// even when the link leads to another folder in the project.
    #[cfg(unix)]
    #[test]
    fn convert_never_writes_through_a_folder_that_became_a_link() {
        let project = Project::new(REVIEW);
        let (notes, sources) = (project.root.join(NOTES), project.root.join(SOURCES));
        fs::create_dir(&notes).unwrap();
        fs::create_dir(&sources).unwrap();
        let call = DocsCall::parse(
            &json!({"action": "convert", "path": DOCUMENT, "to": "markdown", "out": ELSEWHERE}),
        )
        .unwrap();
        smol::block_on(call.files(&project.ctx)).unwrap();
        fs::remove_dir(&notes).unwrap();
        std::os::unix::fs::symlink(&sources, &notes).unwrap();
        let error = smol::block_on(call.run(&project.ctx)).unwrap_err();
        refused_as(error, ToolFailure::Other, FOLDER_MOVED);
        assert_eq!(fs::read_dir(&sources).unwrap().count(), 0);
    }

    /// A call cancelled while its file is being written installs nothing and leaves no
    /// temporary file behind.
    #[test]
    fn a_cancelled_conversion_installs_nothing() {
        let project = Project::new(REVIEW);
        let out = project.root.join(MARKDOWN);
        let checks = Cell::new(0);
        let stop = || {
            checks.set(checks.get() + 1);
            checks.get() > 1
        };
        let error = write_new(&out, KEPT, &project.root, &stop).unwrap_err();
        refused_as(
            error,
            ToolFailure::Cancelled,
            &OfficeEngineError::Cancelled.to_string(),
        );
        assert_eq!(fs::read_dir(&project.root).unwrap().count(), 1);
    }

    #[test]
    fn convert_typesets_a_pdf() {
        let project = Project::new(RICH);
        let (output, value) = project
            .call(json!({"action": "convert", "path": DOCUMENT, "to": "pdf"}))
            .unwrap();
        let pdf = fs::read(project.root.join(PDF)).unwrap();
        assert!(pdf.starts_with(PDF_MAGIC));
        assert_eq!(value[PAGES_FIELD], json!(output.pages.unwrap()));
        let never = || false;
        let read = PdfEngine::current()
            .place(&never)
            .and_then(|place| place.text(&pdf, TextOptions::default(), &never))
            .unwrap();
        let text: String = read.pages.iter().map(|page| page.text.as_str()).collect();
        for shown in RICH_SHOWN {
            assert!(text.contains(shown), "{shown}: {text}");
        }
    }

    #[test_case(json!({"action": "info", "path": DOCUMENT}) ; "info")]
    #[test_case(json!({"action": "read", "path": DOCUMENT}) ; "read")]
    fn every_call_asks_to_read_the_document(input: Value) {
        let project = Project::under(REVIEW, deny(DOCUMENT));
        let done = project.dispatched(input);
        assert!(done.is_error, "{}", done.output.as_text());
    }

    #[test]
    fn convert_asks_to_write_its_file() {
        let project = Project::under(REVIEW, deny(MARKDOWN));
        let done =
            project.dispatched(json!({"action": "convert", "path": DOCUMENT, "to": "markdown"}));
        assert!(done.is_error, "{}", done.output.as_text());
        assert!(!project.root.join(MARKDOWN).exists());
        let read = project.dispatched(json!({"action": "read", "path": DOCUMENT}));
        assert!(!read.is_error, "{}", read.output.as_text());
    }

    #[test]
    fn plan_mode_reads_but_refuses_convert() {
        let mut project = Project::new(REVIEW);
        project.ctx.mode = AgentMode::Plan(project.root.join(PLAN));
        let read = project.dispatched(json!({"action": "info", "path": DOCUMENT}));
        assert!(!read.is_error, "{}", read.output.as_text());
        let done =
            project.dispatched(json!({"action": "convert", "path": DOCUMENT, "to": "markdown"}));
        assert!(done.is_error);
        assert!(
            done.output.as_text().starts_with(PLAN_WRITE_RESTRICTED),
            "{}",
            done.output.as_text()
        );
        assert!(!project.root.join(MARKDOWN).exists());
    }

    #[cfg_attr(unix, test_case(LINKED ; "through_a_link"))]
    #[test_case("../outside.docx" ; "up_from_the_project")]
    fn a_document_outside_the_project_is_refused(named: &str) {
        let project = Project::new(REVIEW);
        let outside = project.root.with_file_name(OUTSIDE);
        fs::write(&outside, REVIEW).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, project.root.join(LINKED)).unwrap();
        let error = project
            .call(json!({"action": "read", "path": named}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTSIDE_PROJECT);
    }

    #[test]
    fn convert_writes_only_inside_the_project() {
        let project = Project::new(REVIEW);
        let error = project
            .call(json!({"action": "convert", "path": DOCUMENT, "to": "markdown", "out": "../contract.md"}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTSIDE_PROJECT);
        assert!(!project.root.with_file_name(MARKDOWN).exists());
    }

    #[test_case(json!({"action": "convert", "path": DOCUMENT}) ; "convert_without_to")]
    #[test_case(json!({"action": "convert", "path": DOCUMENT, "to": "text"}) ; "convert_to_text")]
    #[test_case(json!({"action": "read", "path": DOCUMENT, "format": "pdf"}) ; "read_as_pdf")]
    fn a_call_without_a_target_it_takes_is_refused(input: Value) {
        assert!(DocsCall::parse(&input).is_err());
    }

    /// A call takes its place on the engine before it reads the document: cancelled while every
    /// place is taken, it ends cancelled.
    #[test]
    fn a_call_waits_for_the_engine_before_it_reads_the_document() {
        let mut project = Project::new(REVIEW);
        let call = DocsCall::parse(&json!({"action": "read", "path": DOCUMENT})).unwrap();
        smol::block_on(call.files(&project.ctx)).unwrap();
        fs::write(project.root.join(DOCUMENT), b"not read").unwrap();
        let (trigger, cancel) = CancelToken::new();
        drop(trigger);
        project.ctx.cancel = cancel;
        let _places = take_every_place();
        let error = smol::block_on(call.run(&project.ctx)).unwrap_err();
        refused_as(
            error,
            ToolFailure::Cancelled,
            &OfficeEngineError::Cancelled.to_string(),
        );
    }

    #[test]
    fn a_file_that_is_no_office_document_is_refused() {
        let project = Project::new(b"plain words");
        let error = project
            .call(json!({"action": "info", "path": DOCUMENT}))
            .unwrap_err();
        refused_as(
            error,
            ToolFailure::InvalidInput,
            &OfficeError::NotOffice.to_string(),
        );
    }
}
