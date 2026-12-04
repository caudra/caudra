//! `drawing.render` and `drawing.export`: a drawing's slides drawn by the web UI's print page in a
//! throwaway tab of the project's browser in `caudra serve`. `render` saves PNGs in the scratch
//! directory for `view_image`. `export` writes a PDF, or PNGs, into the project: it asks to read
//! the drawing and to write the file `to` names before it runs, and to write each PNG a folder
//! receives once the export named them, and checks each path again as it writes it.

use std::fs;
use std::path::{Path, PathBuf};
use std::slice::from_ref;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::AgentRequest;
use caudra_browser::deck_export::{ExportFormat, ExportOptions, Exported, ExportedPage, Notes};
use caudra_browser::render::Theme;
use caudra_storage::atomic_write_permissions;
use caudra_workspace::RecordScope;
use serde::Serialize;
use serde_json::{Value, json};

use super::drawing::{self, field, locate, required, tool_error};
use super::typst::{self, WhenUnsettled, canonical, filesystem_intent, partly_written};
use crate::code::drawing::{DrawingAction, Scene, read_drawing};
use crate::code::editors;
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind};
use crate::scratch;
use crate::tools::native::browser;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PlanModeAccess, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::{LockKey, PathGuards, ToolContext, relative_path, resolve_path};
use crate::types::{TextOutput, ToolOutput};

pub(super) const RENDER_ACTION: &str = "render";
pub(super) const EXPORT_ACTION: &str = "export";
pub(super) const PATH_FIELD: &str = "path";
pub(super) const TO_FIELD: &str = "to";
pub(super) const FORMAT_FIELD: &str = "format";
pub(super) const SLIDES_FIELD: &str = "slides";
pub(super) const STEP_FIELD: &str = "step";
pub(super) const STEPS_FIELD: &str = "steps";
pub(super) const NOTES_FIELD: &str = "notes";
pub(super) const THEME_FIELD: &str = "theme";
/// The most slides one `render` draws, each a PNG the agent may look at.
pub const MAX_RENDERED: usize = 20;
const RENDERS_DIRECTORY: &str = "renders";
const RENDER_FILE_MODE: u32 = 0o600;
const PDF_EXTENSION: &str = "pdf";
const PNG_EXTENSION: &str = "png";
/// What `format` takes, which also names each format's file extension.
pub(super) const FORMATS: [&str; 2] = [PDF_EXTENSION, PNG_EXTENSION];
pub(super) const TOO_MANY_RENDERED: &str =
    "render draws at most 20 slides a call; name the ones to draw with `slides`";
pub(super) const PDF_GOES_TO_PDF: &str = "a PDF export needs `to` to name a `.pdf` file";
pub(super) const ONE_PNG: &str = "`to` names one `.png` file, and the export holds more than one page; name a folder for the pages instead";
pub(super) const TO_IS_THE_DRAWING: &str = "`to` names the drawing itself";
const NO_LOCAL_SCRATCH: &str = "drawing.render saves to this machine's scratch directory, and this session's tools run on another machine";
const NO_EXPORT: &str = "the browser answered without the export";
const NOT_TEXT: &str = "the drawing is not UTF-8 text";
const WRITE_REFUSED: &str = "writing the export was refused";
const RENDER_FAILED: &str = "saving a slide's PNG failed";

/// Where an export goes: the one file `to` names, or a folder that takes a PNG per page, named as
/// [`ExportedPage::png_name`] names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Destination {
    File(PathBuf),
    Folder(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Render,
    Export { raw_to: String },
}

pub(super) struct DeckCall {
    kind: Kind,
    raw_path: String,
    options: ExportOptions,
    input: Value,
    path: OnceLock<PathBuf>,
    to: OnceLock<Destination>,
}

/// One slide `render` drew, as a snippet receives it.
#[derive(Serialize)]
struct Rendered {
    number: u32,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<u32>,
    path: PathBuf,
    width: u32,
    height: u32,
}

fn invalid(message: &str) -> ParseError {
    ParseError::custom(message.to_owned())
}

impl DeckCall {
    /// `render` takes the slides, one step and the theme; `export` takes `to`, the format, every
    /// step, the notes and the theme too.
    pub(super) fn parse(input: &Value, action: &str) -> Result<Self, ParseError> {
        let raw_path = required(input, PATH_FIELD)?;
        let theme: Theme = field(input, THEME_FIELD)?.unwrap_or_default();
        let slides: Option<Vec<u32>> = field(input, SLIDES_FIELD)?;
        let (kind, options) = match action {
            RENDER_ACTION => {
                if slides
                    .as_ref()
                    .is_some_and(|slides| slides.len() > MAX_RENDERED)
                {
                    return Err(invalid(TOO_MANY_RENDERED));
                }
                let options = ExportOptions {
                    slides,
                    step: field(input, STEP_FIELD)?,
                    theme,
                    format: ExportFormat::Png,
                    ..ExportOptions::default()
                };
                (Kind::Render, options)
            }
            _ => {
                let handout = field::<bool>(input, NOTES_FIELD)?.unwrap_or_default();
                let options = ExportOptions {
                    slides,
                    steps: field(input, STEPS_FIELD)?.unwrap_or_default(),
                    step: None,
                    theme,
                    notes: match handout {
                        true => Notes::Handout,
                        false => Notes::None,
                    },
                    format: field(input, FORMAT_FIELD)?.unwrap_or_default(),
                };
                let raw_to = required(input, TO_FIELD)?;
                (Kind::Export { raw_to }, options)
            }
        };
        Ok(Self {
            kind,
            raw_path,
            options: options.checked().map_err(|refusal| invalid(&refusal))?,
            input: input.clone(),
            path: OnceLock::new(),
            to: OnceLock::new(),
        })
    }

    fn writes(&self) -> bool {
        matches!(self.kind, Kind::Export { .. })
    }

    /// The drawing's canonical path and the export's destination, settled off the executor the
    /// first time they are asked for.
    async fn settled(&self, ctx: &ToolContext) -> Result<(&Path, Option<&Destination>), ToolError> {
        let path = match self.path.get() {
            Some(path) => path,
            None => {
                let (raw, cwd) = (self.raw_path.clone(), ctx.permissions.project_cwd());
                let located = smol::unblock(move || locate(&raw, &cwd, DrawingAction::Read))
                    .await
                    .map_err(tool_error)?;
                self.path.get_or_init(|| located)
            }
        };
        let to = match (&self.kind, self.to.get()) {
            (Kind::Render, _) => None,
            (Kind::Export { .. }, Some(to)) => Some(to),
            (Kind::Export { raw_to }, None) => {
                let named = resolve_path(raw_to, &ctx.permissions.project_cwd())
                    .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
                let to = destination(canonical(&named)?, self.options.format, path)?;
                Some(self.to.get_or_init(|| to))
            }
        };
        Ok((path, to))
    }

    async fn run(&self, ctx: &ToolContext) -> Result<(ToolOutput, Value, Vec<String>), ToolError> {
        let (path, to) = self.settled(ctx).await?;
        let (path, to) = (path.to_path_buf(), to.cloned());
        editors::saved_before(ctx, &self.raw_path, path.clone(), None).await;
        let rendering_all = self.kind == Kind::Render && self.options.slides.is_none();
        let read = path.clone();
        let drawing = smol::unblock(move || deck_text(&read, rendering_all)).await?;
        let request = AgentRequest::DrawingExport {
            drawing: STANDARD.encode(drawing),
            options: self.options.clone(),
        };
        let answer = browser::ask(ctx, request)
            .await
            .map_err(|error| ToolError::new(ToolFailure::Other, String::from(error)))?;
        let exported: Exported = serde_json::from_value(answer)
            .map_err(|error| ToolError::new(ToolFailure::Other, format!("{NO_EXPORT}: {error}")))?;
        let cwd = ctx.permissions.project_cwd();
        match to {
            None => {
                let scratch = scratch::local_dir()
                    .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_LOCAL_SCRATCH))?;
                let folder = scratch.join(RENDERS_DIRECTORY);
                let theme = self.options.theme;
                let rendered =
                    smol::unblock(move || save_renders(&exported, &folder, &path, theme)).await?;
                Ok((rendered_output(&rendered), json!(rendered), Vec::new()))
            }
            Some(to) => {
                let outputs = outputs(&to, &exported)?;
                let _guards = self.claim(ctx, &to, &outputs).await?;
                let shown = relative_path(&path.to_string_lossy(), &cwd);
                let writing_from = cwd.clone();
                let (written, pages) =
                    smol::unblock(move || write_export(&exported, &outputs, &writing_from)).await?;
                let named: Vec<String> = written
                    .iter()
                    .map(|file| relative_path(file, &cwd))
                    .collect();
                let text = format!(
                    "Exported {} of {shown} to {}.",
                    counted(pages.len()),
                    named.join(", ")
                );
                let value = json!({ "written": named, "pages": pages });
                Ok((ToolOutput::Plain(TextOutput::from(text)), value, written))
            }
        }
    }

    /// Asks to write the PNGs a folder receives, which no one knew before the export named them,
    /// and holds every file from other calls while they are written.
    async fn claim(
        &self,
        ctx: &ToolContext,
        to: &Destination,
        outputs: &[PathBuf],
    ) -> Result<PathGuards, ToolError> {
        if let Destination::Folder(_) = to {
            if let Some(reason) = outputs
                .iter()
                .find_map(|path| ctx.permissions.boundary_block_reason(path))
            {
                return Err(ToolError::new(ToolFailure::Denied, reason));
            }
            let accesses: Vec<(&Path, PermissionResourceAccess)> = outputs
                .iter()
                .map(|path| (path.as_path(), PermissionResourceAccess::Write))
                .collect();
            let intent = filesystem_intent(
                PermissionResourceKind::File,
                &accesses,
                &ctx.permissions.project_cwd(),
            );
            typst::ask(
                ctx,
                drawing::NAME,
                intent,
                &self.input,
                WRITE_REFUSED,
                WhenUnsettled::Ask,
            )
            .await?;
        }
        let keys: Vec<LockKey> = outputs.iter().cloned().map(LockKey::Local).collect();
        Ok(ctx.path_locks.acquire(&keys, &[]).await)
    }
}

/// Where an export to `named` in `format` goes: a PDF to the `.pdf` file it names, PNGs to the
/// `.png` file it names, else into it as a folder. Never the drawing at `drawing`.
fn destination(
    named: PathBuf,
    format: ExportFormat,
    drawing: &Path,
) -> Result<Destination, ToolError> {
    let refused = |message: &str| ToolError::new(ToolFailure::InvalidInput, message);
    if named == drawing {
        return Err(refused(TO_IS_THE_DRAWING));
    }
    let names = |extension: &str| {
        named
            .extension()
            .is_some_and(|named| named.eq_ignore_ascii_case(extension))
    };
    match format {
        ExportFormat::Pdf if names(PDF_EXTENSION) => Ok(Destination::File(named)),
        ExportFormat::Pdf => Err(refused(PDF_GOES_TO_PDF)),
        ExportFormat::Png if names(PNG_EXTENSION) => Ok(Destination::File(named)),
        ExportFormat::Png => Ok(Destination::Folder(named)),
    }
}

/// The drawing at `path` as text, refused when `rendering_all` its slides would draw more than
/// [`MAX_RENDERED`].
fn deck_text(path: &Path, rendering_all: bool) -> Result<String, ToolError> {
    let bytes = read_drawing(path).map_err(tool_error)?;
    if rendering_all {
        let deck = Scene::load(&bytes)
            .and_then(|scene| scene.slides())
            .map_err(tool_error)?;
        if deck.slides.iter().filter(|slide| !slide.hidden).count() > MAX_RENDERED {
            return Err(ToolError::new(ToolFailure::InvalidInput, TOO_MANY_RENDERED));
        }
    }
    String::from_utf8(bytes).map_err(|_| ToolError::new(ToolFailure::InvalidInput, NOT_TEXT))
}

/// The files an export to `to` writes, one per page.
fn outputs(to: &Destination, exported: &Exported) -> Result<Vec<PathBuf>, ToolError> {
    match (to, exported.pdf.is_some(), exported.pages.as_slice()) {
        (Destination::File(file), true, _) | (Destination::File(file), false, [_]) => {
            Ok(vec![file.clone()])
        }
        (Destination::File(_), false, _) => Err(ToolError::new(ToolFailure::InvalidInput, ONE_PNG)),
        (Destination::Folder(folder), _, pages) => Ok(pages
            .iter()
            .map(|page| folder.join(page.png_name()))
            .collect()),
    }
}

/// Writes each of `exported`'s files to `outputs`, rechecking each path, and answers with the
/// files written and the pages without their images.
fn write_export(
    exported: &Exported,
    outputs: &[PathBuf],
    cwd: &Path,
) -> Result<(Vec<String>, Vec<ExportedPage>), ToolError> {
    let images: Vec<&Option<String>> = match &exported.pdf {
        Some(_) => vec![&exported.pdf],
        None => exported.pages.iter().map(|page| &page.png).collect(),
    };
    let mut written = Vec::new();
    for (path, encoded) in outputs.iter().zip(images) {
        let failed = |error: ToolError| partly_written(error, &written, cwd);
        let bytes = decoded(encoded.as_deref()).map_err(failed)?;
        typst::write(path, &bytes).map_err(failed)?;
        written.push(path.display().to_string());
    }
    let pages = exported
        .pages
        .iter()
        .map(|page| ExportedPage {
            png: None,
            ..page.clone()
        })
        .collect();
    Ok((written, pages))
}

/// Saves each page's PNG under `folder` as the drawing at `drawing` and `theme` name it, so
/// drawing the same slide again replaces its file.
fn save_renders(
    exported: &Exported,
    folder: &Path,
    drawing: &Path,
    theme: Theme,
) -> Result<Vec<Rendered>, ToolError> {
    let failed =
        |why: String| ToolError::new(ToolFailure::Other, format!("{RENDER_FAILED}: {why}"));
    fs::create_dir_all(folder).map_err(|error| failed(error.to_string()))?;
    let stem = drawing
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    exported
        .pages
        .iter()
        .map(|page| {
            let path = folder.join(format!("{stem}-{}-{}", theme.name(), page.png_name()));
            let png = decoded(page.png.as_deref())?;
            atomic_write_permissions(&path, &png, RENDER_FILE_MODE)
                .map_err(|error| failed(format!("{}: {error}", path.display())))?;
            Ok(Rendered {
                number: page.number,
                title: page.title.clone(),
                step: page.step,
                path,
                width: page.width,
                height: page.height,
            })
        })
        .collect()
}

fn decoded(encoded: Option<&str>) -> Result<Vec<u8>, ToolError> {
    let encoded = encoded.ok_or_else(|| ToolError::new(ToolFailure::Other, NO_EXPORT))?;
    STANDARD
        .decode(encoded)
        .map_err(|error| ToolError::new(ToolFailure::Other, format!("{NO_EXPORT}: {error}")))
}

/// The card of a `render`: the first slide's image, and every file in its text.
fn rendered_output(rendered: &[Rendered]) -> ToolOutput {
    let files: Vec<String> = rendered
        .iter()
        .map(|slide| slide.path.display().to_string())
        .collect();
    ToolOutput::SavedImage {
        path: files.first().cloned().unwrap_or_default(),
        text: format!(
            "Saved {} as PNG: {}",
            counted(rendered.len()),
            files.join(", ")
        ),
        media: None,
        generated: None,
    }
}

fn counted(pages: usize) -> String {
    match pages {
        1 => "1 page".to_owned(),
        pages => format!("{pages} pages"),
    }
}

impl ToolInvocation for DeckCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        let drawing = relative_path(&self.raw_path, root);
        HeaderFuture::Ready(HeaderResult::plain(match &self.kind {
            Kind::Render => format!("{RENDER_ACTION} {drawing}"),
            Kind::Export { raw_to } => {
                format!(
                    "{EXPORT_ACTION} {drawing} to {}",
                    relative_path(raw_to, root)
                )
            }
        }))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        match self.to.get() {
            Some(Destination::File(file)) => vec![file.clone()],
            _ => Vec::new(),
        }
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.path.get().cloned().into_iter().collect()
    }

    /// A folder is recorded whole, since the files it receives are known only once the export
    /// named them.
    fn record_scope(&self, ctx: &ToolContext, root: &Path) -> Option<RecordScope> {
        match self.to.get() {
            Some(Destination::Folder(folder)) => RecordScope::of_files(from_ref(folder), root),
            _ => RecordScope::of_files(&self.mutation_targets(ctx), root),
        }
    }

    fn plan_mode_access(&self) -> PlanModeAccess {
        match self.writes() {
            true => PlanModeAccess::Refused,
            false => PlanModeAccess::ReadOnly,
        }
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match self.writes() {
            true => registered,
            false => ToolEffect::ReadOnly,
        }
    }

    /// Asks to read the drawing, and for an export to one file to write it, as the file tools ask.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !drawing::available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, drawing::UNAVAILABLE));
            }
            if let Some(reason) = browser::unavailable(ctx) {
                return Err(ToolError::new(ToolFailure::Other, reason));
            }
            let (path, to) = self.settled(ctx).await?;
            let file = match to {
                Some(Destination::File(file)) => {
                    Some((file.as_path(), PermissionResourceAccess::Write))
                }
                _ => None,
            };
            let accesses: Vec<(&Path, PermissionResourceAccess)> =
                [(path, PermissionResourceAccess::Read)]
                    .into_iter()
                    .chain(file)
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
                Ok((output, value, written)) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value);
                    }
                    ToolExecResult::from(Ok(output)).with_written_paths(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const DRAWING: &str = "/project/deck.excalidraw";

    fn page(number: u32, png: Option<&str>) -> ExportedPage {
        ExportedPage {
            number,
            title: format!("Slide {number}"),
            step: None,
            width: 1920,
            height: 1080,
            png: png.map(str::to_owned),
        }
    }

    #[test_case(json!({"action": "render", "path": DRAWING, "slides": (1..=21).collect::<Vec<u32>>()}), RENDER_ACTION, TOO_MANY_RENDERED ; "too_many_renders")]
    #[test_case(json!({"action": "export", "path": DRAWING}), EXPORT_ACTION, "to is required" ; "export_without_to")]
    #[test_case(json!({"action": "export", "path": DRAWING, "to": "deck.png", "format": "png", "notes": true}), EXPORT_ACTION, caudra_browser::deck_export::HANDOUT_IS_PDF ; "png_handout")]
    #[test_case(json!({"action": "render", "path": DRAWING, "step": 100}), RENDER_ACTION, caudra_browser::deck_export::STEP_RANGE ; "step_past_the_last")]
    #[test_case(json!({"action": "export", "path": DRAWING, "to": "deck.pdf", "format": "svg"}), EXPORT_ACTION, "format" ; "unknown_format")]
    fn calls_are_checked(input: Value, action: &str, refusal: &str) {
        let Err(error) = DeckCall::parse(&input, action) else {
            panic!("{input} parsed");
        };
        assert!(error.to_string().contains(refusal), "{error}");
    }

    #[test]
    fn a_render_draws_pngs_of_whole_slides() {
        let call = DeckCall::parse(
            &json!({"path": DRAWING, "slides": [2], "step": 1, "theme": "dark"}),
            RENDER_ACTION,
        )
        .unwrap();
        assert_eq!(
            call.options,
            ExportOptions {
                slides: Some(vec![2]),
                step: Some(1),
                theme: Theme::Dark,
                format: ExportFormat::Png,
                ..ExportOptions::default()
            }
        );
        assert!(!call.writes());
    }

    #[test_case("/out/deck.pdf", ExportFormat::Pdf, Ok(Destination::File(PathBuf::from("/out/deck.pdf"))) ; "pdf_file")]
    #[test_case("/out/deck.PDF", ExportFormat::Pdf, Ok(Destination::File(PathBuf::from("/out/deck.PDF"))) ; "pdf_in_capitals")]
    #[test_case("/out/slides", ExportFormat::Pdf, Err(PDF_GOES_TO_PDF) ; "pdf_to_a_folder")]
    #[test_case("/out/cover.png", ExportFormat::Png, Ok(Destination::File(PathBuf::from("/out/cover.png"))) ; "one_png")]
    #[test_case("/out/slides", ExportFormat::Png, Ok(Destination::Folder(PathBuf::from("/out/slides"))) ; "png_folder")]
    #[test_case(DRAWING, ExportFormat::Png, Err(TO_IS_THE_DRAWING) ; "the_drawing_itself")]
    fn exports_go_where_to_names(
        to: &str,
        format: ExportFormat,
        expected: Result<Destination, &str>,
    ) {
        let destination = destination(PathBuf::from(to), format, Path::new(DRAWING));
        assert_eq!(
            destination.map_err(|error| error.message),
            expected.map_err(str::to_owned)
        );
    }

    #[test]
    fn one_png_file_takes_one_page_and_a_folder_takes_each() {
        let one = Exported {
            pages: vec![page(1, Some(""))],
            pdf: None,
        };
        let two = Exported {
            pages: vec![page(1, Some("")), page(2, Some(""))],
            pdf: None,
        };
        let file = Destination::File(PathBuf::from("/out/cover.png"));
        let folder = Destination::Folder(PathBuf::from("/out/slides"));
        assert_eq!(
            outputs(&file, &one).unwrap(),
            [PathBuf::from("/out/cover.png")]
        );
        assert_eq!(outputs(&file, &two).unwrap_err().message, ONE_PNG);
        assert_eq!(
            outputs(&folder, &two).unwrap(),
            [
                PathBuf::from("/out/slides/01-slide-1.png"),
                PathBuf::from("/out/slides/02-slide-2.png")
            ]
        );
    }

    #[test]
    fn an_export_writes_its_files_and_reports_pages_without_images() {
        let folder = tempfile::TempDir::new().unwrap();
        let pdf = folder.path().join("deck.pdf");
        let exported = Exported {
            pages: vec![page(1, None), page(2, None)],
            pdf: Some(STANDARD.encode(b"%PDF-1.7")),
        };
        let (written, pages) = write_export(&exported, from_ref(&pdf), folder.path()).unwrap();
        assert_eq!(written, [pdf.display().to_string()]);
        assert_eq!(fs::read(&pdf).unwrap(), b"%PDF-1.7");
        assert_eq!(pages, exported.pages);
    }

    #[test]
    fn renders_land_in_files_named_by_drawing_theme_and_slide() {
        let folder = tempfile::TempDir::new().unwrap();
        let exported = Exported {
            pages: vec![page(3, Some(&STANDARD.encode(b"png")))],
            pdf: None,
        };
        let rendered =
            save_renders(&exported, folder.path(), Path::new(DRAWING), Theme::Light).unwrap();
        let path = folder.path().join("deck-light-03-slide-3.png");
        assert_eq!(rendered[0].path, path);
        assert_eq!(fs::read(&path).unwrap(), b"png");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, RENDER_FILE_MODE);
        }
    }
}
