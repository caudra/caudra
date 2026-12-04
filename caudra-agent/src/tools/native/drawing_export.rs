//! `drawing.render` and `drawing.export`: a drawing's slides drawn by the web UI's print page in a
//! throwaway tab of the project's browser in `caudra serve`. `render` saves PNGs in the scratch
//! directory for `view_image`. `export` writes a PDF, or PNGs, into the project: it asks to read
//! the drawing and to write the file `to` names before it runs, and to write each PNG a folder
//! receives once the export named them, and checks each path again as it writes it.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::slice::from_ref;
use std::sync::{LazyLock, OnceLock};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::AgentRequest;
use caudra_browser::deck_export::{ExportFormat, ExportOptions, Exported, ExportedPage, Notes};
use caudra_browser::render::Theme;
use caudra_storage::atomic_write_permissions;
use caudra_workspace::RecordScope;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::drawing::{self, field, locate, required, tool_error};
use super::typst::{self, WhenUnsettled, canonical, filesystem_intent, partly_written};
use crate::code::drawing::{DrawingAction, Scene, read_drawing};
use crate::code::editors;
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind, hex_encode};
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
/// The bytes of the path digest in a render's name.
const PATH_DIGEST_BYTES: usize = 4;
const PDF_EXTENSION: &str = "pdf";
const PNG_EXTENSION: &str = "png";
/// What `format` takes, which also names each format's file extension.
pub(super) const FORMATS: [&str; 2] = [PDF_EXTENSION, PNG_EXTENSION];
pub(super) static TOO_MANY_RENDERED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "render draws at most {MAX_RENDERED} slides a call; name the ones to draw with `slides`"
    )
});
pub(super) const PDF_GOES_TO_PDF: &str = "a PDF export needs `to` to name a `.pdf` file";
pub(super) const FORMAT_DISAGREES: &str =
    "`format` names one format and the extension of `to` another";
pub(super) const UNKNOWN_DESTINATION: &str = "`to` names neither a `.pdf` nor a `.png` file; end a folder for PNGs with `/`, or give `format`";
pub(super) const ONE_PNG: &str = "`to` names one `.png` file, and the export holds more than one page; name a folder for the pages instead";
pub(super) const TO_IS_THE_DRAWING: &str = "`to` names the drawing itself";
const NO_LOCAL_SCRATCH: &str = "drawing.render saves to this machine's scratch directory, and this session's tools run on another machine";
const NO_EXPORT: &str = "the browser answered without the export";
const NOT_TEXT: &str = "the drawing is not UTF-8 text";
const WRITE_REFUSED: &str = "writing the export was refused";
const RENDER_FAILED: &str = "saving a slide's PNG failed";
const NO_SLIDES: &str = "has no slides to export";
const RENDERS_NOT_A_FOLDER: &str = "it is a link or a file rather than a folder";
const CANCELLED: &str = "the export was cancelled";

/// Where an export goes: the one file `to` names, or a folder that takes a PNG per page, named as
/// [`ExportedPage::png_name`] names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Destination {
    File(PathBuf),
    Folder(PathBuf),
}

/// What `to` names, as far as its spelling and the file system tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Pdf,
    Png,
    Folder,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Render,
    /// An export to `raw_to`, in `format` when the call named one.
    Export {
        raw_to: String,
        format: Option<ExportFormat>,
    },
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    left_out: Vec<String>,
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
                    return Err(invalid(&TOO_MANY_RENDERED));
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
                let raw_to: String = required(input, TO_FIELD)?;
                let format: Option<ExportFormat> = field(input, FORMAT_FIELD)?;
                let options = ExportOptions {
                    slides,
                    steps: field(input, STEPS_FIELD)?.unwrap_or_default(),
                    step: None,
                    theme,
                    notes: match handout {
                        true => Notes::Handout,
                        false => Notes::None,
                    },
                    format: format.unwrap_or_else(|| format_named(&raw_to)),
                };
                (Kind::Export { raw_to, format }, options)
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
            (Kind::Export { raw_to, format }, None) => {
                let named = resolve_path(raw_to, &ctx.permissions.project_cwd())
                    .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
                let named = canonical(&named)?;
                let kind = named_kind(raw_to, &named);
                let to = destination(named, kind, self.options.format, format.is_some(), path)?;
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
        let shown = relative_path(&path.to_string_lossy(), &cwd);
        if exported.pages.is_empty() {
            return Err(ToolError::new(
                ToolFailure::InvalidInput,
                format!("{shown} {NO_SLIDES}"),
            ));
        }
        match to {
            None => {
                let scratch = scratch::local_dir()
                    .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_LOCAL_SCRATCH))?;
                let theme = self.options.theme;
                let rendered =
                    smol::unblock(move || save_renders(&exported, &scratch, &path, theme)).await?;
                Ok((rendered_output(&rendered), json!(rendered), Vec::new()))
            }
            Some(to) => {
                let outputs = outputs(&to, &exported)?;
                let _guards = match to {
                    Destination::Folder(_) => Some(self.claim(ctx, &outputs).await?),
                    Destination::File(_) => None,
                };
                let (writing_from, cancel) = (cwd.clone(), ctx.cancel.clone());
                let (written, pages) = smol::unblock(move || {
                    write_export(&exported, &outputs, &writing_from, &|| {
                        cancel.is_cancelled()
                    })
                })
                .await?;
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
    /// and holds them from other calls while they are written. Dispatch asked for and holds the
    /// one file `to` names before the call runs.
    async fn claim(&self, ctx: &ToolContext, outputs: &[PathBuf]) -> Result<PathGuards, ToolError> {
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
        let keys: Vec<LockKey> = outputs.iter().cloned().map(LockKey::Local).collect();
        Ok(ctx.path_locks.acquire(&keys, &[]).await)
    }
}

/// The format an export to `raw_to` takes when the call names none: a PDF for a `.pdf` file, else
/// PNGs.
fn format_named(raw_to: &str) -> ExportFormat {
    match extension_of(Path::new(raw_to)) {
        Named::Pdf if !ends_in_separator(raw_to) => ExportFormat::Pdf,
        _ => ExportFormat::Png,
    }
}

/// What `raw_to`, resolved to `named`, names: a folder when it ends in a separator or is one, else
/// what its extension says.
fn named_kind(raw_to: &str, named: &Path) -> Named {
    match ends_in_separator(raw_to) || named.is_dir() {
        true => Named::Folder,
        false => extension_of(named),
    }
}

fn ends_in_separator(raw: &str) -> bool {
    raw.ends_with(['/', MAIN_SEPARATOR])
}

fn extension_of(path: &Path) -> Named {
    match path.extension() {
        None => Named::Folder,
        Some(extension) if extension.eq_ignore_ascii_case(PDF_EXTENSION) => Named::Pdf,
        Some(extension) if extension.eq_ignore_ascii_case(PNG_EXTENSION) => Named::Png,
        Some(_) => Named::Other,
    }
}

/// Where an export in `format` to `named`, which names a `kind`, goes: a PDF to the `.pdf` file,
/// one PNG to the `.png` file, else PNGs into the folder, which takes any name once `given`, the
/// call's own format, is PNG. Never the drawing at `drawing`.
fn destination(
    named: PathBuf,
    kind: Named,
    format: ExportFormat,
    given: bool,
    drawing: &Path,
) -> Result<Destination, ToolError> {
    let refused = |message: &str| Err(ToolError::new(ToolFailure::InvalidInput, message));
    if named == drawing {
        return refused(TO_IS_THE_DRAWING);
    }
    match (kind, format) {
        (Named::Pdf, ExportFormat::Pdf) | (Named::Png, ExportFormat::Png) => {
            Ok(Destination::File(named))
        }
        (Named::Pdf, ExportFormat::Png) | (Named::Png, ExportFormat::Pdf) => {
            refused(FORMAT_DISAGREES)
        }
        (Named::Folder | Named::Other, ExportFormat::Pdf) => refused(PDF_GOES_TO_PDF),
        (Named::Folder, ExportFormat::Png) => Ok(Destination::Folder(named)),
        (Named::Other, ExportFormat::Png) if given => Ok(Destination::Folder(named)),
        (Named::Other, ExportFormat::Png) => refused(UNKNOWN_DESTINATION),
    }
}

/// The drawing at `path` as text, refused when `rendering_all` its slides would draw more than
/// [`MAX_RENDERED`].
fn deck_text(path: &Path, rendering_all: bool) -> Result<String, ToolError> {
    let bytes = read_drawing(path).map_err(tool_error)?;
    if rendering_all {
        let scene = Scene::load(&bytes).map_err(tool_error)?;
        if scene.shown_slides() > MAX_RENDERED {
            return Err(ToolError::new(
                ToolFailure::InvalidInput,
                TOO_MANY_RENDERED.as_str(),
            ));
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
/// files written and the pages without their images. Once `stop` answers true, the call was
/// cancelled and its path locks may be gone, so it writes no further file.
fn write_export(
    exported: &Exported,
    outputs: &[PathBuf],
    cwd: &Path,
    stop: &dyn Fn() -> bool,
) -> Result<(Vec<String>, Vec<ExportedPage>), ToolError> {
    let images: Vec<&Option<String>> = match &exported.pdf {
        Some(_) => vec![&exported.pdf],
        None => exported.pages.iter().map(|page| &page.png).collect(),
    };
    let mut written = Vec::new();
    for (path, encoded) in outputs.iter().zip(images) {
        let failed = |error: ToolError| partly_written(error, &written, cwd);
        if stop() {
            return Err(failed(ToolError::new(ToolFailure::Cancelled, CANCELLED)));
        }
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

/// Saves each page's PNG in the renders folder of `scratch` as the drawing at `drawing` and
/// `theme` name it, so drawing the same slide again replaces its file. A digest of the drawing's
/// path keeps two drawings of the same name in different folders apart.
fn save_renders(
    exported: &Exported,
    scratch: &Path,
    drawing: &Path,
    theme: Theme,
) -> Result<Vec<Rendered>, ToolError> {
    let failed =
        |why: String| ToolError::new(ToolFailure::Other, format!("{RENDER_FAILED}: {why}"));
    let folder = scratch.join(RENDERS_DIRECTORY);
    let stem = drawing
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let digest = Sha256::digest(drawing.as_os_str().as_encoded_bytes());
    let drawn_from = hex_encode(&digest[..PATH_DIGEST_BYTES]);
    exported
        .pages
        .iter()
        .map(|page| {
            let path = folder.join(format!(
                "{stem}-{drawn_from}-{}-{}",
                theme.name(),
                page.png_name()
            ));
            let png = decoded(page.png.as_deref())?;
            own_folder(&folder)
                .map_err(|error| failed(format!("{}: {error}", folder.display())))?;
            atomic_write_permissions(&path, &png, RENDER_FILE_MODE)
                .map_err(|error| failed(format!("{}: {error}", path.display())))?;
            Ok(Rendered {
                number: page.number,
                title: page.title.clone(),
                step: page.step,
                path,
                width: page.width,
                height: page.height,
                left_out: page.left_out.clone(),
            })
        })
        .collect()
}

/// Makes `folder` when it is missing, and refuses it when it is a link or no folder, so a render
/// never writes through a link out of the scratch directory.
fn own_folder(folder: &Path) -> io::Result<()> {
    match fs::create_dir(folder) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    match fs::symlink_metadata(folder)?.is_dir() {
        true => Ok(()),
        false => Err(io::Error::other(RENDERS_NOT_A_FOLDER)),
    }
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
    let left_out: String = rendered
        .iter()
        .filter(|slide| !slide.left_out.is_empty())
        .map(|slide| format!(" Slide {}: {}.", slide.number, slide.left_out.join("; ")))
        .collect();
    ToolOutput::SavedImage {
        path: files.first().cloned().unwrap_or_default(),
        text: format!(
            "Saved {} as PNG: {}.{left_out}",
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
            Kind::Export { raw_to, .. } => {
                format!(
                    "{EXPORT_ACTION} {drawing} to {}",
                    relative_path(raw_to, root)
                )
            }
        }))
    }

    /// The one file `to` names, which dispatch holds from other calls while this one runs.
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
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use caudra_browser::agent::AgentReply;
    use caudra_config::FeatureFlags;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::code::hosted::HostedCall;
    use crate::tools::native::browser::testing::installed;
    use crate::tools::test_support::stub_ctx_in;
    use crate::types::ToolDoneEvent;

    const DRAWING: &str = "/project/deck.excalidraw";
    const OTHER_DRAWING: &str = "/project/talks/deck.excalidraw";
    /// As many slides as `drawing.slides` lists.
    const LISTED_SLIDES: u32 = 100;
    const DECK: &str = "deck.excalidraw";
    const DECK_FILE: &str =
        r#"{"type": "excalidraw", "version": 2, "elements": [], "appState": {}, "files": {}}"#;
    const PDF_BYTES: &[u8] = b"%PDF-1.7 deck";
    const PNG_BYTES: &[u8] = b"\x89PNG slide";
    const CALL_ID: &str = "deck-call";
    const ACTION: &str = "action";

    fn page(number: u32, png: Option<&str>) -> ExportedPage {
        ExportedPage {
            number,
            title: format!("Slide {number}"),
            step: None,
            width: 1920,
            height: 1080,
            png: png.map(str::to_owned),
            left_out: Vec::new(),
        }
    }

    /// A project holding [`DECK`], whose sessions reach a browser in `caudra serve`.
    struct Project {
        _dir: TempDir,
        root: PathBuf,
        ctx: ToolContext,
    }

    impl Project {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap();
            fs::write(root.join(DECK), DECK_FILE).unwrap();
            let mut ctx = stub_ctx_in(&root, Vec::new());
            ctx.config.features = FeatureFlags::all();
            crate::tools::native::register(&ctx.registry, FeatureFlags::all()).unwrap();
            Self {
                _dir: dir,
                root,
                ctx,
            }
        }

        /// Runs `input` as dispatch runs a snippet's module call, path locks and all, with the
        /// browser answering `exported`.
        fn dispatched(&self, input: Value, exported: Exported) -> ToolDoneEvent {
            let (_fake, _turn) = installed(None, AgentReply::Ok(json!(exported)));
            let mut ctx = self.ctx.clone();
            ctx.hosted = Some(HostedCall::new(drawing::NAME, input[ACTION].to_string()));
            smol::block_on(tool_dispatch::run(
                &ctx.registry,
                None,
                CALL_ID.to_owned(),
                drawing::NAME,
                &input,
                &ctx,
                Emit::Silent,
            ))
        }
    }

    #[test]
    fn an_export_to_one_file_writes_it_through_dispatch() {
        let project = Project::new();
        let exported = Exported {
            pages: vec![page(1, None)],
            pdf: Some(STANDARD.encode(PDF_BYTES)),
        };

        let done = project.dispatched(
            json!({"action": EXPORT_ACTION, "path": DECK, "to": "deck.pdf"}),
            exported,
        );

        assert!(!done.is_error, "{:?}", done.output);
        assert_eq!(fs::read(project.root.join("deck.pdf")).unwrap(), PDF_BYTES);
    }

    #[test]
    fn an_export_to_a_folder_writes_a_png_per_page_through_dispatch() {
        let project = Project::new();
        let png = STANDARD.encode(PNG_BYTES);
        let exported = Exported {
            pages: vec![page(1, Some(&png)), page(2, Some(&png))],
            pdf: None,
        };

        let done = project.dispatched(
            json!({"action": EXPORT_ACTION, "path": DECK, "to": "slides/"}),
            exported,
        );

        assert!(!done.is_error, "{:?}", done.output);
        for name in ["01-slide-1.png", "02-slide-2.png"] {
            assert_eq!(
                fs::read(project.root.join("slides").join(name)).unwrap(),
                PNG_BYTES
            );
        }
    }

    #[test]
    fn an_export_of_a_deck_without_slides_says_so() {
        let project = Project::new();
        let exported = Exported {
            pages: Vec::new(),
            pdf: Some(STANDARD.encode(PDF_BYTES)),
        };

        let done = project.dispatched(
            json!({"action": EXPORT_ACTION, "path": DECK, "to": "deck.pdf"}),
            exported,
        );

        assert!(done.is_error);
        assert!(
            format!("{:?}", done.output).contains(&format!("{DECK} {NO_SLIDES}")),
            "{:?}",
            done.output
        );
        assert!(!project.root.join("deck.pdf").exists());
    }

    #[test_case(json!({"action": "render", "path": DRAWING, "slides": (1..=21).collect::<Vec<u32>>()}), RENDER_ACTION, TOO_MANY_RENDERED.as_str() ; "too_many_renders")]
    #[test_case(json!({"action": "export", "path": DRAWING}), EXPORT_ACTION, "to is required" ; "export_without_to")]
    #[test_case(json!({"action": "export", "path": DRAWING, "to": "deck.png", "format": "png", "notes": true}), EXPORT_ACTION, caudra_browser::deck_export::HANDOUT_IS_PDF ; "png_handout")]
    #[test_case(json!({"action": "export", "path": DRAWING, "to": "slides/", "notes": true}), EXPORT_ACTION, caudra_browser::deck_export::HANDOUT_IS_PDF ; "a_handout_into_a_folder")]
    #[test_case(json!({"action": "render", "path": DRAWING, "step": 100}), RENDER_ACTION, caudra_browser::deck_export::STEP_RANGE.as_str() ; "step_past_the_last")]
    #[test_case(json!({"action": "export", "path": DRAWING, "to": "deck.pdf", "format": "svg"}), EXPORT_ACTION, "format" ; "unknown_format")]
    fn calls_are_checked(input: Value, action: &str, refusal: &str) {
        let Err(error) = DeckCall::parse(&input, action) else {
            panic!("{input} parsed");
        };
        assert!(error.to_string().contains(refusal), "{error}");
    }

    #[test]
    fn rendering_every_slide_counts_shown_slides_past_the_listed_ones() {
        let hidden = LISTED_SLIDES;
        let frames: Vec<Value> = (1..=hidden + MAX_RENDERED as u32 + 1)
            .map(|number| {
                json!({
                    "id": format!("f{number}"), "type": "frame", "name": number.to_string(),
                    "x": number * 2000, "y": 0, "width": 1920, "height": 1080,
                    "customData": {"slide": {"hidden": number <= hidden}},
                })
            })
            .collect();
        let folder = TempDir::new().unwrap();
        let path = folder.path().join(DECK);
        let deck = json!({"type": "excalidraw", "version": 2, "elements": frames, "appState": {}, "files": {}});
        fs::write(&path, deck.to_string()).unwrap();

        let refused = deck_text(&path, true).unwrap_err();

        assert_eq!(refused.message, TOO_MANY_RENDERED.as_str());
        assert!(deck_text(&path, false).is_ok());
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

    #[test_case("/out/deck.pdf", None, Ok(Destination::File(PathBuf::from("/out/deck.pdf"))) ; "a_pdf_file_takes_a_pdf")]
    #[test_case("/out/deck.PDF", Some(ExportFormat::Pdf), Ok(Destination::File(PathBuf::from("/out/deck.PDF"))) ; "pdf_in_capitals")]
    #[test_case("/out/slides", Some(ExportFormat::Pdf), Err(PDF_GOES_TO_PDF) ; "pdf_to_a_folder")]
    #[test_case("/out/cover.png", None, Ok(Destination::File(PathBuf::from("/out/cover.png"))) ; "a_png_file_takes_one_png")]
    #[test_case("/out/slides", None, Ok(Destination::Folder(PathBuf::from("/out/slides"))) ; "a_name_without_an_extension_takes_pngs")]
    #[test_case("/out/deck.pdf/", None, Ok(Destination::Folder(PathBuf::from("/out/deck.pdf"))) ; "a_trailing_slash_names_a_folder")]
    #[test_case("/out/slides.v2", Some(ExportFormat::Png), Ok(Destination::Folder(PathBuf::from("/out/slides.v2"))) ; "pngs_into_a_folder_with_a_dot")]
    #[test_case("/out/deck.pdf", Some(ExportFormat::Png), Err(FORMAT_DISAGREES) ; "pngs_to_a_pdf_file")]
    #[test_case("/out/cover.png", Some(ExportFormat::Pdf), Err(FORMAT_DISAGREES) ; "a_pdf_to_a_png_file")]
    #[test_case("/out/deck.key", None, Err(UNKNOWN_DESTINATION) ; "an_extension_of_neither")]
    #[test_case(DRAWING, Some(ExportFormat::Png), Err(TO_IS_THE_DRAWING) ; "the_drawing_itself")]
    fn exports_go_where_to_names(
        to: &str,
        format: Option<ExportFormat>,
        expected: Result<Destination, &str>,
    ) {
        let mut input = json!({"path": DRAWING, "to": to});
        if let Some(format) = format {
            input[FORMAT_FIELD] = json!(format);
        }
        let call = DeckCall::parse(&input, EXPORT_ACTION).unwrap();
        let named = PathBuf::from(to);
        let kind = named_kind(to, &named);
        let destination = destination(
            named,
            kind,
            call.options.format,
            format.is_some(),
            Path::new(DRAWING),
        );
        assert_eq!(
            destination.map_err(|error| error.message),
            expected.map_err(str::to_owned)
        );
    }

    #[test]
    fn a_folder_that_exists_takes_pngs_whatever_its_name() {
        let folder = TempDir::new().unwrap();
        let named = folder.path().join("deck.pdf");
        fs::create_dir(&named).unwrap();
        assert_eq!(named_kind(&named.to_string_lossy(), &named), Named::Folder);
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
        let folder = TempDir::new().unwrap();
        let pdf = folder.path().join("deck.pdf");
        let exported = Exported {
            pages: vec![page(1, None), page(2, None)],
            pdf: Some(STANDARD.encode(b"%PDF-1.7")),
        };
        let (written, pages) =
            write_export(&exported, from_ref(&pdf), folder.path(), &|| false).unwrap();
        assert_eq!(written, [pdf.display().to_string()]);
        assert_eq!(fs::read(&pdf).unwrap(), b"%PDF-1.7");
        assert_eq!(pages, exported.pages);
    }

    #[test]
    fn a_cancelled_export_writes_no_further_png() {
        let folder = TempDir::new().unwrap();
        let png = STANDARD.encode(PNG_BYTES);
        let exported = Exported {
            pages: vec![page(1, Some(&png)), page(2, Some(&png))],
            pdf: None,
        };
        let outputs = [
            folder.path().join("first.png"),
            folder.path().join("second.png"),
        ];
        let first_written = || outputs[0].exists();

        let refused = write_export(&exported, &outputs, folder.path(), &first_written)
            .err()
            .unwrap();

        assert_eq!(refused.failure, ToolFailure::Cancelled);
        assert!(refused.message.contains(CANCELLED), "{}", refused.message);
        assert!(refused.message.contains("first.png"), "{}", refused.message);
        assert!(!outputs[1].exists());
    }

    #[test]
    fn renders_land_in_files_named_by_drawing_path_theme_and_slide() {
        let folder = TempDir::new().unwrap();
        let exported = Exported {
            pages: vec![page(3, Some(&STANDARD.encode(b"png")))],
            pdf: None,
        };
        let rendered =
            save_renders(&exported, folder.path(), Path::new(DRAWING), Theme::Light).unwrap();
        let elsewhere = save_renders(
            &exported,
            folder.path(),
            Path::new(OTHER_DRAWING),
            Theme::Light,
        )
        .unwrap();
        let path = &rendered[0].path;
        let name = path.file_name().unwrap().to_string_lossy();
        assert_eq!(
            path.parent(),
            Some(folder.path().join(RENDERS_DIRECTORY).as_path())
        );
        assert!(
            name.starts_with("deck-") && name.ends_with("-light-03-slide-3.png"),
            "{name}"
        );
        assert_ne!(elsewhere[0].path, *path);
        assert_eq!(fs::read(path).unwrap(), b"png");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, RENDER_FILE_MODE);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_render_refuses_a_renders_folder_that_links_elsewhere() {
        let scratch = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        symlink(elsewhere.path(), scratch.path().join(RENDERS_DIRECTORY)).unwrap();
        let exported = Exported {
            pages: vec![page(1, Some(&STANDARD.encode(PNG_BYTES)))],
            pdf: None,
        };

        let refused = save_renders(&exported, scratch.path(), Path::new(DRAWING), Theme::Light)
            .err()
            .unwrap();

        assert!(
            refused.message.contains(RENDERS_NOT_A_FOLDER),
            "{}",
            refused.message
        );
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }
}
