//! `typst`: Typst documents a `code` snippet compiles, checks and previews through the `typst`
//! module, each compilation in the Typst engine's child process.
//!
//! `check` and `preview` ask as a file read of the main file would, and `compile` as a file write
//! of its output. Other files a document reads ask as file reads only when the rules do not allow
//! them already, and before anything they hold reaches the model or a file. A package missing from
//! the cache asks to download it from Typst Universe, then the document compiles again. A
//! compilation with errors writes nothing. Written files and preview pages go into the media
//! store, and preview pages reach the model as images after the call's result.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use caudra_config::ToolKey;
use caudra_files::fs::read::save;
use caudra_storage::media::{MediaStore, StoredMedia};
use caudra_storage::paths::incremental_canonicalize;
use caudra_typst::packages::{UNIVERSE_NAMESPACE, archive_url};
use caudra_typst::{
    Compiled, Diagnostic, Format, OutputOptions, PackageId, PageRange, PdfStandard, Severity,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::code::editors;
use crate::code::typst::engine::{self, TypstError};
use crate::code::typst::output::{ERROR_NOUN, WARNING_NOUN, counted};
use crate::code::typst::{TypstAction, TypstOutput};
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, PermissionRisk, filesystem_permission_resource,
};
use crate::tools::image_bytes::prepare_bytes;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation, TrustedToolSource,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path};
use crate::types::ToolOutput;

pub const NAME: &str = "typst";
pub const DESCRIPTION: &str =
    "Compiles, checks and previews Typst documents for the `typst` module of the `code` tool.";
pub const UNAVAILABLE: &str = "typst is unavailable: it works on this machine's files, and this session's tools run on another host, or the profile or `disabled_tools` turns off the `files` tool group";
const ACTION_FIELD: &str = "action";
const PATH_FIELD: &str = "path";
const OUT_FIELD: &str = "out";
const FORMAT_FIELD: &str = "format";
const PAGES_FIELD: &str = "pages";
const PPI_FIELD: &str = "ppi";
const INPUTS_FIELD: &str = "inputs";
const STANDARD_FIELD: &str = "standard";
const SHOWN_FIELD: &str = "shown";
const ERRORS_FIELD: &str = "errors";
const WARNINGS_FIELD: &str = "warnings";
/// What `{p}` in an output path stands for: the page number.
const PAGE_PLACEHOLDER: &str = "{p}";
/// What `{0p}` in an output path stands for: the page number, padded with zeros to the width of
/// the document's page count.
const PADDED_PAGE_PLACEHOLDER: &str = "{0p}";
const STANDARD_PREFIX: &str = "pdf/";
const STANDARD_SEPARATOR: char = ',';
const PAGES_SEPARATOR: char = ',';
const RANGE_SEPARATOR: char = '-';
const PDF_EXTENSION: &str = "pdf";
const PNG_EXTENSION: &str = "png";
const SVG_EXTENSION: &str = "svg";
/// The resolution a preview renders at when the call names none: an A4 or Letter page fits
/// within the longest edge a model takes without scaling.
const DEFAULT_PREVIEW_PPI: f32 = 96.0;
/// The most pages one preview shows the model.
pub const MAX_PREVIEW_PAGES: usize = 8;
/// The rounds of downloads one call makes, each for the packages the packages before it import.
const MAX_PACKAGE_ROUNDS: usize = 8;
/// The diagnostics a call's text lists before it counts the rest.
const MAX_LISTED_DIAGNOSTICS: usize = 10;
/// The written files a call's text names before it counts the rest.
const MAX_NAMED_FILES: usize = 3;
const NO_STATE: &str = "the state directory is unavailable, so typst cannot keep its output";
const NO_VISION: &str = "typst.preview shows pages as images, and this session's model does not take images. Use typst.check for errors, or typst.compile with format \"png\" to write the pages";
const SOURCE_AS_OUTPUT: &str = "out names the main file itself, which the output would replace";
const NEEDS_PAGE_PLACEHOLDER: &str = "pages, so out needs {p} where the page number goes, such as \"pages/{p}.png\". Nothing was written";
const NOTHING_WRITTEN: &str = "Nothing was written.";
const WRITE_FAILED: &str = "writing the output failed";
const STORE_FAILED: &str = "keeping a version in the media store failed";
const NO_REQUEST: &str = "the Typst request could not be prepared";
const DOWNLOAD_REFUSED: &str = "downloading Typst packages was refused";
const READ_REFUSED: &str = "reading the files the document uses was refused";

pub struct TypstTool;

impl Tool for TypstTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        let actions: Vec<&str> = TypstAction::ALL
            .iter()
            .map(|action| action.name())
            .collect();
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": actions},
            PATH_FIELD: {"type": "string", "description": "The main .typ file"},
            OUT_FIELD: {"type": "string", "description": "For compile: where to write, with {p} for the page number of PNG and SVG pages"},
            FORMAT_FIELD: {"type": "string", "enum": [PDF_EXTENSION, PNG_EXTENSION, SVG_EXTENSION], "description": "For compile"},
            PAGES_FIELD: {"type": ["string", "integer"], "description": "For compile and preview: pages such as 1-3,5"},
            PPI_FIELD: {"type": "number", "description": "For compile and preview: PNG pixels per inch"},
            INPUTS_FIELD: {"type": "object", "additionalProperties": {"type": "string"}, "description": "What sys.inputs holds"},
            STANDARD_FIELD: {"type": "string", "description": "For compile: PDF standards such as pdf/a-2b"},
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
        TypstCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.workspace_session.is_none()
}

/// What the call asks of the compilation besides the main file.
#[derive(Debug, Default, PartialEq)]
struct Options {
    out: Option<String>,
    format: Format,
    pages: Option<Vec<PageRange>>,
    ppi: Option<f32>,
    inputs: BTreeMap<String, String>,
    standards: Vec<PdfStandard>,
}

struct TypstCall {
    action: TypstAction,
    raw_path: String,
    options: Options,
    input: Value,
    target: OnceLock<Target>,
}

/// The files a call works on, settled once: the main file, the root the document reads below,
/// and for a compilation the output path, which may hold a page placeholder.
#[derive(Clone, Debug)]
struct Target {
    source: PathBuf,
    root: PathBuf,
    main: String,
    out: Option<PathBuf>,
}

fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::custom(message.into())
}

fn field<T: DeserializeOwned>(input: &Value, name: &str) -> Result<Option<T>, ParseError> {
    match input.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => T::deserialize(value)
            .map(Some)
            .map_err(|error| invalid(format!("{name}: {error}"))),
    }
}

impl TypstCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(TypstAction::parse)
            .ok_or_else(|| invalid("action must name a typst call"))?;
        let raw_path = field(input, PATH_FIELD)?.ok_or_else(|| invalid("path is required"))?;
        let inputs = field(input, INPUTS_FIELD)?.unwrap_or_default();
        let options = match action {
            TypstAction::Check => Options {
                inputs,
                ..Options::default()
            },
            TypstAction::Preview => Options {
                format: Format::Png,
                pages: Some(match input.get(PAGES_FIELD) {
                    None | Some(Value::Null) => vec![first_pages(MAX_PREVIEW_PAGES)],
                    Some(pages) => page_ranges(pages)?,
                }),
                ppi: Some(field(input, PPI_FIELD)?.unwrap_or(DEFAULT_PREVIEW_PPI)),
                inputs,
                ..Options::default()
            },
            TypstAction::Compile => Options {
                out: field(input, OUT_FIELD)?,
                format: field(input, FORMAT_FIELD)?.unwrap_or_default(),
                pages: input
                    .get(PAGES_FIELD)
                    .filter(|pages| !pages.is_null())
                    .map(page_ranges)
                    .transpose()?,
                ppi: field(input, PPI_FIELD)?,
                inputs,
                standards: field::<String>(input, STANDARD_FIELD)?
                    .map(|standards| pdf_standards(&standards))
                    .transpose()?
                    .unwrap_or_default(),
            },
        };
        Ok(Self {
            action,
            raw_path,
            options,
            input: input.clone(),
            target: OnceLock::new(),
        })
    }

    /// The call's files, settled off the executor the first time they are asked for.
    async fn target(&self, ctx: &ToolContext) -> Result<&Target, ToolError> {
        if let Some(target) = self.target.get() {
            return Ok(target);
        }
        let (raw, out, format, cwd) = (
            self.raw_path.clone(),
            self.options.out.clone(),
            self.options.format,
            ctx.permissions.project_cwd(),
        );
        let writes = self.action.writes();
        let target =
            smol::unblock(move || locate(&raw, out.as_deref(), format, writes, &cwd)).await?;
        Ok(self.target.get_or_init(|| target))
    }

    /// The paths the call writes, or with `writes` unset, the file it only reads, once settled.
    /// An output path that holds a page placeholder names no file yet, so it is left out.
    fn targets(&self, writes: bool) -> Vec<PathBuf> {
        let Some(target) = self.target.get() else {
            return Vec::new();
        };
        match (writes, self.action.writes()) {
            (true, true) => target
                .out
                .iter()
                .filter(|out| !has_placeholder(out))
                .cloned()
                .collect(),
            (false, _) => vec![target.source.clone()],
            (true, false) => Vec::new(),
        }
    }
}

/// Pages 1 to `count`.
fn first_pages(count: usize) -> PageRange {
    PageRange {
        first: NonZeroUsize::new(1),
        last: NonZeroUsize::new(count),
    }
}

/// Page ranges written as `"1-3,5,8-"`, or one page number.
fn page_ranges(pages: &Value) -> Result<Vec<PageRange>, ParseError> {
    let text = match pages {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => {
            return Err(invalid(
                "pages must be ranges such as \"1-3,5\" or a page number",
            ));
        }
    };
    text.split(PAGES_SEPARATOR).map(page_range).collect()
}

fn page_range(text: &str) -> Result<PageRange, ParseError> {
    let page = |text: &str| -> Result<Option<NonZeroUsize>, ParseError> {
        match text.trim() {
            "" => Ok(None),
            page => page.parse().map(Some).map_err(|_| {
                invalid(format!(
                    "pages: {page:?} is not a page number, which starts at 1"
                ))
            }),
        }
    };
    match text.split_once(RANGE_SEPARATOR) {
        Some((first, last)) => Ok(PageRange {
            first: page(first)?,
            last: page(last)?,
        }),
        None => {
            let page = page(text)?.ok_or_else(|| invalid("pages: a range is empty"))?;
            Ok(PageRange {
                first: Some(page),
                last: Some(page),
            })
        }
    }
}

/// PDF standards written as `"pdf/a-2b,ua-1"`.
fn pdf_standards(text: &str) -> Result<Vec<PdfStandard>, ParseError> {
    text.split(STANDARD_SEPARATOR)
        .map(|standard| {
            let lowered = standard.trim().to_lowercase();
            let name = lowered.strip_prefix(STANDARD_PREFIX).unwrap_or(&lowered);
            PdfStandard::deserialize(Value::from(name)).map_err(|_| {
                invalid(format!(
                    "standard: {standard:?} is not a PDF standard Typst knows, such as \"pdf/a-2b\" or \"pdf/ua-1\""
                ))
            })
        })
        .collect()
}

fn has_placeholder(path: &Path) -> bool {
    let path = path.to_string_lossy();
    path.contains(PAGE_PLACEHOLDER) || path.contains(PADDED_PAGE_PLACEHOLDER)
}

fn extension(format: Format) -> &'static str {
    match format {
        Format::Pdf => PDF_EXTENSION,
        Format::Png => PNG_EXTENSION,
        Format::Svg => SVG_EXTENSION,
    }
}

fn canonical(named: &str) -> Result<PathBuf, ToolError> {
    incremental_canonicalize(Path::new(named)).ok_or_else(|| {
        ToolError::new(
            ToolFailure::InvalidInput,
            format!("{named} cannot be resolved"),
        )
    })
}

/// The files a call naming `raw` from `cwd` works on, every link and `..` resolved. The root is
/// the project directory when it holds the main file, and else the main file's folder.
fn locate(
    raw: &str,
    out: Option<&str>,
    format: Format,
    writes: bool,
    cwd: &Path,
) -> Result<Target, ToolError> {
    let resolve = |raw: &str| {
        resolve_path(raw, cwd)
            .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))
            .and_then(|named| canonical(&named))
    };
    let source = resolve(raw)?;
    if !source.is_file() {
        return Err(ToolError::new(
            ToolFailure::NotFound,
            format!("{} is not a file", source.display()),
        ));
    }
    let root = match source.starts_with(cwd) {
        true => cwd.to_path_buf(),
        false => source.parent().unwrap_or(cwd).to_path_buf(),
    };
    let main = source
        .strip_prefix(&root)
        .unwrap_or(&source)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    let out = match (writes, out) {
        (false, _) => None,
        (true, Some(out)) => Some(resolve(out)?),
        (true, None) => Some(default_out(&source, format)),
    };
    if out.as_ref() == Some(&source) {
        return Err(ToolError::new(ToolFailure::InvalidInput, SOURCE_AS_OUTPUT));
    }
    Ok(Target {
        source,
        root,
        main,
        out,
    })
}

/// `<name>.pdf` beside the main file, or `<name>-{p}.png` and `.svg`.
fn default_out(source: &Path, format: Format) -> PathBuf {
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match format {
        Format::Pdf => format!("{stem}.{PDF_EXTENSION}"),
        format => format!("{stem}-{PAGE_PLACEHOLDER}.{}", extension(format)),
    };
    source.with_file_name(name)
}

/// The file each of `pages` goes to, written from `template` for a document of `page_count`
/// pages: the template itself for a PDF or a single page without a placeholder.
fn output_paths(
    template: &Path,
    format: Format,
    pages: &[usize],
    page_count: usize,
) -> Result<Vec<PathBuf>, ToolError> {
    if format == Format::Pdf {
        return Ok(vec![template.to_path_buf()]);
    }
    if !has_placeholder(template) {
        return match pages.len() {
            0 | 1 => Ok(pages.iter().map(|_| template.to_path_buf()).collect()),
            written => Err(ToolError::new(
                ToolFailure::InvalidInput,
                format!("the output has {written} {NEEDS_PAGE_PLACEHOLDER}"),
            )),
        };
    }
    let template = template.to_string_lossy();
    let width = page_count.to_string().len();
    Ok(pages
        .iter()
        .map(|page| {
            PathBuf::from(
                template
                    .replace(PADDED_PAGE_PLACEHOLDER, &format!("{page:0width$}"))
                    .replace(PAGE_PLACEHOLDER, &page.to_string()),
            )
        })
        .collect())
}

fn filesystem_intent(
    paths: &[PathBuf],
    access: PermissionResourceAccess,
    cwd: &Path,
) -> PermissionIntent {
    let resources = paths
        .iter()
        .map(|path| {
            filesystem_permission_resource(PermissionResourceKind::File, path, access.clone(), cwd)
        })
        .collect();
    PermissionIntent::new(
        PermissionScopes {
            scopes: paths
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            ..PermissionScopes::default()
        },
        resources,
        PermissionRisk::Low,
    )
    .with_authority(PermissionAuthorityProfile::Filesystem {
        input_pointers: Vec::new(),
    })
}

/// Asks to download `packages` from Typst Universe, as a web fetch of each archive asks.
fn download_intent(packages: &[PackageId]) -> PermissionIntent {
    let urls: Vec<String> = packages.iter().map(archive_url).collect();
    let resources = urls
        .iter()
        .map(|url| PermissionResource {
            kind: PermissionResourceKind::Url,
            value: url.clone(),
            access: Some(PermissionResourceAccess::Read),
            protected: false,
            requires_prompt: false,
            attributes: BTreeMap::new(),
        })
        .collect();
    PermissionIntent::new(
        PermissionScopes {
            scopes: urls,
            ..PermissionScopes::default()
        },
        resources,
        PermissionRisk::Medium,
    )
    .with_authority(PermissionAuthorityProfile::Url)
}

/// Asks for `intent` while the call runs, as dispatch asks before it runs, refusing the call when
/// the rules or the user do.
async fn ask(
    ctx: &ToolContext,
    intent: PermissionIntent,
    input: &Value,
    refused: &str,
) -> Result<(), ToolError> {
    let denied = |why: &str| ToolError::new(ToolFailure::Denied, format!("{refused}: {why}"));
    if let Some(refusal) = ctx.outside_read_roots(&intent) {
        return Err(denied(refusal));
    }
    let source = ctx
        .registry
        .get(NAME)
        .and_then(|entry| TrustedToolSource::from_registered(&entry, None));
    let identity = source
        .as_ref()
        .map(|source| (source.subject().clone(), source.executor().clone()));
    let builtin_allows = source
        .as_ref()
        .is_some_and(TrustedToolSource::builtin_allows);
    let intent = match &ctx.hosted {
        Some(hosted) => intent.with_action(hosted.called_as.clone()),
        None => intent,
    };
    ctx.permissions
        .enforce_with_intent(
            &ToolKey::native(NAME),
            &intent,
            input,
            &ctx.event_tx,
            ctx.answers.as_deref(),
            ctx.tool_use_id.as_deref().unwrap_or_default(),
            &ctx.cancel,
            ctx.mode.plan_path(),
            identity,
            builtin_allows,
        )
        .await
        .map_err(|error| denied(&error.to_string()))
}

fn engine_error(error: TypstError) -> ToolError {
    let failure = match error {
        TypstError::Compile(_) => ToolFailure::InvalidInput,
        TypstError::Cancelled => ToolFailure::Cancelled,
        _ => ToolFailure::Other,
    };
    ToolError::new(failure, error.to_string())
}

impl ToolInvocation for TypstCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.action.name(),
            relative_path(&self.raw_path, root)
        )))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(true)
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(false)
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

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(self.target.get().map(|target| {
            let path = match &target.out {
                Some(out) => out,
                None => &target.source,
            };
            PermissionScopes::single(path.display().to_string())
        })))
    }

    /// `check` and `preview` ask to read the main file. `compile` asks as a file write of its
    /// output does, through the scopes, so the rules that hold a file tool's writes hold it too.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, UNAVAILABLE));
            }
            if self.action == TypstAction::Preview && !ctx.model.supports_vision() {
                return Err(ToolError::new(ToolFailure::InvalidInput, NO_VISION));
            }
            let target = self.target(ctx).await?;
            if self.action.writes() {
                return Ok(None);
            }
            Ok(Some(filesystem_intent(
                std::slice::from_ref(&target.source),
                PermissionResourceAccess::Read,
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
                    ToolExecResult::from(Ok(ToolOutput::Typst(output))).with_written_paths(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl TypstCall {
    async fn run(&self, ctx: &ToolContext) -> Result<(TypstOutput, Value), ToolError> {
        let target = self.target(ctx).await?.clone();
        let store = crate::media::store_for(ctx.tool_output_store.as_deref())
            .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_STATE))?;
        editors::saved_before(ctx, &self.raw_path, target.source.clone(), None).await;
        let compiled = self.compile(ctx, &target).await?;
        let cwd = ctx.permissions.project_cwd();
        let used: Vec<PathBuf> = compiled
            .files
            .iter()
            .map(|file| target.root.join(file))
            .filter(|path| *path != target.source && path.is_file())
            .collect();
        if !used.is_empty() {
            let intent = filesystem_intent(&used, PermissionResourceAccess::Read, &cwd);
            ask(ctx, intent, &self.input, READ_REFUSED).await?;
        }
        let action = self.action;
        let options_format = self.options.format;
        smol::unblock(move || finish(action, options_format, &target, compiled, &store, &cwd)).await
    }

    /// Compiles the document, downloading the Universe packages it misses once the rules or the
    /// user allow it, then compiling again.
    async fn compile(&self, ctx: &ToolContext, target: &Target) -> Result<Compiled, ToolError> {
        let output = OutputOptions {
            format: self.options.format,
            pages: self.options.pages.clone(),
            ppi: self.options.ppi,
            pdf_standards: self.options.standards.clone(),
        };
        let mut request = engine::request(target.root.clone(), target.main.clone(), output)
            .map_err(|error| {
                ToolError::new(ToolFailure::Other, format!("{NO_REQUEST}: {error}"))
            })?;
        request.inputs = self.options.inputs.clone();
        let mut downloaded: Vec<PackageId> = Vec::new();
        let mut rounds = 0;
        loop {
            let cancel = ctx.cancel.clone();
            let job = request.clone();
            let compiled = smol::unblock(move || engine::compile(job, &|| cancel.is_cancelled()))
                .await
                .map_err(engine_error)?;
            let missing: Vec<PackageId> = compiled
                .missing_packages
                .iter()
                .filter(|package| {
                    package.0.namespace == UNIVERSE_NAMESPACE && !downloaded.contains(package)
                })
                .cloned()
                .collect();
            if missing.is_empty() || rounds == MAX_PACKAGE_ROUNDS {
                return Ok(compiled);
            }
            ask(
                ctx,
                download_intent(&missing),
                &self.input,
                DOWNLOAD_REFUSED,
            )
            .await?;
            let (fetch, dirs) = (missing.clone(), request.packages.clone());
            smol::unblock(move || engine::download(&fetch, &dirs))
                .await
                .map_err(|error| ToolError::new(ToolFailure::Other, error.to_string()))?;
            downloaded.extend(missing);
            rounds += 1;
        }
    }
}

/// Writes and keeps what `compiled` produced as `action` asks, and reports it.
fn finish(
    action: TypstAction,
    format: Format,
    target: &Target,
    mut compiled: Compiled,
    store: &MediaStore,
    cwd: &Path,
) -> Result<(TypstOutput, Value), ToolError> {
    let shown = |path: &Path| relative_path(&path.to_string_lossy(), cwd);
    let errors = of_severity(&compiled.diagnostics, Severity::Error);
    let warnings = of_severity(&compiled.diagnostics, Severity::Warning);
    let mut output = TypstOutput {
        action,
        path: target.source.display().to_string(),
        written: Vec::new(),
        media: Vec::new(),
        pages: compiled.page_count,
        shown: Vec::new(),
        previews: Vec::new(),
        errors: errors.len(),
        warnings: warnings.len(),
        text: String::new(),
    };
    let mut value = json!({
        "pages": compiled.page_count,
        ERRORS_FIELD: errors.iter().map(|diagnostic| diagnostic_value(diagnostic)).collect::<Vec<_>>(),
        WARNINGS_FIELD: warnings.iter().map(|diagnostic| diagnostic_value(diagnostic)).collect::<Vec<_>>(),
    });
    let succeeded = compiled.succeeded();
    match action {
        TypstAction::Compile => {
            let mut out = Value::Null;
            if succeeded && let Some(template) = &target.out {
                let paths = output_paths(template, format, &compiled.pages, compiled.page_count)?;
                for (path, bytes) in paths.iter().zip(&compiled.output) {
                    write(path, bytes)?;
                    output.media.push(keep(store, bytes)?);
                    output.written.push(path.display().to_string());
                }
                let named: Vec<String> = paths.iter().map(|path| shown(path)).collect();
                out = match format {
                    Format::Pdf => named.first().cloned().map_or(Value::Null, Value::from),
                    _ => Value::from(named),
                };
            }
            value[OUT_FIELD] = out;
        }
        TypstAction::Preview => {
            let pages = std::mem::take(&mut compiled.pages);
            for (page, png) in pages
                .into_iter()
                .zip(std::mem::take(&mut compiled.output))
                .take(MAX_PREVIEW_PAGES)
            {
                let mut image = prepare_bytes(&format!("page {page}"), &png)?.source;
                image.store_in(store).map_err(|error| {
                    ToolError::new(ToolFailure::Other, format!("{STORE_FAILED}: {error}"))
                })?;
                output.previews.push(image);
                output.shown.push(page);
            }
            value[SHOWN_FIELD] = json!(output.shown);
        }
        TypstAction::Check => {}
    }
    output.text = report(&output, &shown(&target.source), &errors, &warnings, cwd);
    Ok((output, value))
}

fn of_severity(diagnostics: &[Diagnostic], severity: Severity) -> Vec<&Diagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == severity)
        .collect()
}

/// What a snippet receives of one diagnostic.
fn diagnostic_value(diagnostic: &Diagnostic) -> Value {
    let location = diagnostic.location.as_ref();
    let mut value = Map::new();
    value.insert("file".into(), json!(location.map(|at| &at.file)));
    value.insert("line".into(), json!(location.map(|at| at.start.line)));
    value.insert("column".into(), json!(location.map(|at| at.start.column)));
    value.insert("message".into(), json!(diagnostic.message));
    value.insert(
        "hints".into(),
        json!(
            diagnostic
                .hints
                .iter()
                .map(|hint| &hint.message)
                .collect::<Vec<_>>()
        ),
    );
    Value::Object(value)
}

/// One line of a call's text for `diagnostic`, such as `error: main.typ:3:5: unknown variable`.
fn diagnostic_line(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        Severity::Error => ERROR_NOUN.0,
        Severity::Warning => WARNING_NOUN.0,
    };
    let mut line = match &diagnostic.location {
        Some(at) => format!(
            "{severity}: {}:{}:{}: {}",
            at.file, at.start.line, at.start.column, diagnostic.message
        ),
        None => format!("{severity}: {}", diagnostic.message),
    };
    for hint in &diagnostic.hints {
        line.push_str(&format!("\n  hint: {}", hint.message));
    }
    line
}

/// What the call did, in words, with its diagnostics.
fn report(
    output: &TypstOutput,
    source: &str,
    errors: &[&Diagnostic],
    warnings: &[&Diagnostic],
    cwd: &Path,
) -> String {
    let pages = counted(output.pages, ("page", "pages"));
    let mut text = match (output.action, errors.len()) {
        (TypstAction::Compile, 0) if output.written.is_empty() => {
            format!("Compiled {source} ({pages}): the selection holds no page. {NOTHING_WRITTEN}")
        }
        (TypstAction::Compile, 0) => format!(
            "Compiled {source} to {} ({pages}).",
            named_files(&output.written, cwd)
        ),
        (TypstAction::Compile, count) => format!(
            "{source} did not compile: {}. {NOTHING_WRITTEN}",
            counted(count, ERROR_NOUN)
        ),
        (TypstAction::Check, 0) => format!("Checked {source}: {pages}, no errors."),
        (TypstAction::Preview, 0) => format!(
            "Showing {} of {source} ({pages}) as images after this result.",
            listed_pages(&output.shown)
        ),
        (_, count) => format!("{source} did not compile: {}.", counted(count, ERROR_NOUN)),
    };
    if !warnings.is_empty() {
        text.push_str(&format!(" {}.", counted(warnings.len(), WARNING_NOUN)));
    }
    let diagnostics: Vec<&&Diagnostic> = errors.iter().chain(warnings).collect();
    for diagnostic in diagnostics.iter().take(MAX_LISTED_DIAGNOSTICS) {
        text.push('\n');
        text.push_str(&diagnostic_line(diagnostic));
    }
    if diagnostics.len() > MAX_LISTED_DIAGNOSTICS {
        text.push_str(&format!(
            "\nand {} more",
            diagnostics.len() - MAX_LISTED_DIAGNOSTICS
        ));
    }
    text
}

fn named_files(paths: &[String], cwd: &Path) -> String {
    let mut named = paths
        .iter()
        .take(MAX_NAMED_FILES)
        .map(|path| relative_path(path, cwd))
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > MAX_NAMED_FILES {
        named.push_str(&format!(" and {} more", paths.len() - MAX_NAMED_FILES));
    }
    named
}

fn listed_pages(pages: &[usize]) -> String {
    match pages {
        [] => "no page".to_owned(),
        [page] => format!("page {page}"),
        pages => format!(
            "pages {}",
            pages
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let failed = |why: String| {
        ToolError::new(
            ToolFailure::Other,
            format!("{WRITE_FAILED}: {}: {why}", path.display()),
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| failed(error.to_string()))?;
    }
    save(path, bytes, None)
        .map(|_| ())
        .map_err(|error| failed(error.to_string()))
}

fn keep(store: &MediaStore, bytes: &[u8]) -> Result<StoredMedia, ToolError> {
    store
        .put(bytes)
        .map_err(|error| ToolError::new(ToolFailure::Other, format!("{STORE_FAILED}: {error}")))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use caudra_config::{Effect, PermissionRule};
    use caudra_storage::StateDir;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::tools::test_support::stub_ctx_in;

    const MAIN: &str = "report.typ";
    const PDF: &str = "report.pdf";
    const CHAPTER: &str = "chapter.typ";
    const STATE: &str = "state";
    const PROJECT: &str = "project";
    const OUTSIDE: &str = "outside.typ";
    const TWO_PAGES: &str = "= Report\nFirst page.\n#pagebreak()\nSecond page.";
    const BROKEN: &str = "= Report\n#nonexistent(1)";
    const INCLUDES_CHAPTER: &str = "= Report\n#include \"chapter.typ\"";
    const INCLUDES_OUTSIDE: &str = "= Report\n#include \"../outside.typ\"";
    const CHAPTER_TEXT: &str = "A chapter.";
    const PDF_MAGIC: &[u8] = b"%PDF";
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const UNKNOWN_VARIABLE: &str = "unknown variable: nonexistent";

    struct Project {
        _dir: TempDir,
        root: PathBuf,
        ctx: ToolContext,
    }

    impl Project {
        fn new(main: &str) -> Self {
            Self::under(main, Vec::new())
        }

        /// A project at `<temp>/project` whose `report.typ` holds `main`, its agent working under
        /// the configured `rules`, with the registry and the state directory a session gives.
        fn under(main: &str, rules: Vec<PermissionRule>) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap().join(PROJECT);
            fs::create_dir(&root).unwrap();
            fs::write(root.join(MAIN), main).unwrap();
            let mut ctx = stub_ctx_in(&root, rules);
            crate::tools::native::register(&ctx.registry, caudra_config::FeatureFlags::all())
                .unwrap();
            let state = StateDir::from_path(dir.path().join(STATE));
            ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
            Self {
                _dir: dir,
                root,
                ctx,
            }
        }

        fn call(&self, input: Value) -> Result<(TypstOutput, Value), ToolError> {
            smol::block_on(TypstCall::parse(&input).unwrap().run(&self.ctx))
        }

        fn files(&self) -> Vec<String> {
            let mut files: Vec<String> = fs::read_dir(&self.root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            files.sort();
            files
        }
    }

    #[test]
    fn a_compilation_writes_the_pdf_beside_the_main_file() {
        let project = Project::new(TWO_PAGES);
        let (output, value) = project
            .call(json!({"action": "compile", "path": MAIN}))
            .unwrap();
        let pdf = fs::read(project.root.join(PDF)).unwrap();
        assert!(pdf.starts_with(PDF_MAGIC));
        assert_eq!(
            value,
            json!({"out": PDF, "pages": 2, "errors": [], "warnings": []})
        );
        assert_eq!(
            output.written,
            [project.root.join(PDF).display().to_string()]
        );
        assert_eq!(output.media.len(), 1);
        assert_eq!(output.annotation(), "2 pages");
    }

    #[test]
    fn a_compilation_with_errors_writes_nothing_and_places_them() {
        let project = Project::new(BROKEN);
        let (output, value) = project
            .call(json!({"action": "compile", "path": MAIN}))
            .unwrap();
        assert_eq!(project.files(), [MAIN]);
        assert_eq!(value[OUT_FIELD], Value::Null);
        let error = &value[ERRORS_FIELD][0];
        assert_eq!(error["file"], MAIN);
        assert_eq!(error["line"], 2);
        assert_eq!(error["message"], UNKNOWN_VARIABLE);
        assert!(output.written.is_empty());
        assert!(output.text.contains(NOTHING_WRITTEN), "{}", output.text);
        assert!(output.text.contains(UNKNOWN_VARIABLE), "{}", output.text);
    }

    #[test_case(TWO_PAGES, 2, 0 ; "a_document_that_compiles")]
    #[test_case(BROKEN, 0, 1 ; "a_document_with_an_error")]
    fn a_check_counts_pages_and_errors_and_writes_nothing(main: &str, pages: usize, errors: usize) {
        let project = Project::new(main);
        let (output, value) = project
            .call(json!({"action": "check", "path": MAIN}))
            .unwrap();
        assert_eq!((output.pages, output.errors), (pages, errors));
        assert_eq!(value[ERRORS_FIELD].as_array().unwrap().len(), errors);
        assert!(value.get(OUT_FIELD).is_none());
        assert_eq!(project.files(), [MAIN]);
    }

    #[test]
    fn a_preview_shows_the_pages_as_images_and_writes_nothing() {
        let project = Project::new(TWO_PAGES);
        let (output, value) = project
            .call(json!({"action": "preview", "path": MAIN}))
            .unwrap();
        assert_eq!(value[SHOWN_FIELD], json!([1, 2]));
        assert_eq!(output.previews.len(), 2);
        assert_eq!(ToolOutput::Typst(output).images().len(), 2);
        assert_eq!(project.files(), [MAIN]);
    }

    #[test_case(json!({"out": "pages/{p}.png"}), &["pages/1.png", "pages/2.png"] ; "a_page_placeholder")]
    #[test_case(json!({"out": "pages/{0p}.png", "pages": "2"}), &["pages/2.png"] ; "one_padded_page")]
    #[test_case(json!({"out": "cover.png", "pages": 1}), &["cover.png"] ; "one_page_without_a_placeholder")]
    #[test_case(json!({}), &["report-1.png", "report-2.png"] ; "the_default_beside_the_main_file")]
    fn png_pages_go_where_out_says(fields: Value, written: &[&str]) {
        let project = Project::new(TWO_PAGES);
        let mut input = json!({"action": "compile", "path": MAIN, "format": "png"});
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let (_, value) = project.call(input).unwrap();
        assert_eq!(value[OUT_FIELD], json!(written));
        for path in written {
            assert!(
                fs::read(project.root.join(path))
                    .unwrap()
                    .starts_with(PNG_MAGIC)
            );
        }
    }

    #[test]
    fn png_pages_without_a_placeholder_are_refused() {
        let project = Project::new(TWO_PAGES);
        let error = project
            .call(json!({"action": "compile", "path": MAIN, "format": "png", "out": "page.png"}))
            .unwrap_err();
        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert!(
            error.message.ends_with(NEEDS_PAGE_PLACEHOLDER),
            "{}",
            error.message
        );
        assert_eq!(project.files(), [MAIN]);
    }

    #[test]
    fn a_document_reads_no_file_outside_its_root() {
        let project = Project::new(INCLUDES_OUTSIDE);
        fs::write(project.root.with_file_name(OUTSIDE), CHAPTER_TEXT).unwrap();
        let (output, _) = project
            .call(json!({"action": "compile", "path": MAIN}))
            .unwrap();
        assert_eq!(output.errors, 1, "{}", output.text);
        assert_eq!(project.files(), [MAIN]);
    }

    #[test]
    fn a_main_file_outside_the_project_reads_below_its_own_folder() {
        let project = Project::new(TWO_PAGES);
        let outside = project.root.with_file_name(OUTSIDE);
        fs::write(&outside, TWO_PAGES).unwrap();
        let target = locate(
            &outside.display().to_string(),
            None,
            Format::Pdf,
            true,
            &project.root,
        )
        .unwrap();
        assert_eq!(target.root, project.root.parent().unwrap());
        assert_eq!(target.main, OUTSIDE);
    }

    #[test]
    fn the_main_file_cannot_be_its_own_output() {
        let project = Project::new(TWO_PAGES);
        let error = project
            .call(json!({"action": "compile", "path": MAIN, "out": MAIN}))
            .unwrap_err();
        assert_eq!(error.message, SOURCE_AS_OUTPUT);
    }

    #[test_case(None, true ; "unless_a_rule_says_otherwise")]
    #[test_case(Some(Effect::Deny), false ; "refused_when_a_rule_denies_it")]
    fn a_document_reads_the_files_it_includes(effect: Option<Effect>, allowed: bool) {
        let rules = effect
            .map(|effect| PermissionRule {
                tool: ToolKey::native(NAME),
                scope: Some(CHAPTER.to_owned()),
                effect,
            })
            .into_iter()
            .collect();
        let project = Project::under(INCLUDES_CHAPTER, rules);
        fs::write(project.root.join(CHAPTER), CHAPTER_TEXT).unwrap();
        let called = project.call(json!({"action": "check", "path": MAIN}));
        match allowed {
            true => assert_eq!(called.unwrap().0.errors, 0),
            false => {
                let error = called.unwrap_err();
                assert_eq!(error.failure, ToolFailure::Denied);
                assert!(error.message.starts_with(READ_REFUSED), "{}", error.message);
            }
        }
    }

    #[test_case(json!("1-3,5"), &[(Some(1), Some(3)), (Some(5), Some(5))] ; "ranges_and_a_page")]
    #[test_case(json!("4-"), &[(Some(4), None)] ; "an_open_range")]
    #[test_case(json!(2), &[(Some(2), Some(2))] ; "a_page_number")]
    fn pages_read_as_ranges(pages: Value, ranges: &[(Option<usize>, Option<usize>)]) {
        let expected: Vec<PageRange> = ranges
            .iter()
            .map(|&(first, last)| PageRange {
                first: first.and_then(NonZeroUsize::new),
                last: last.and_then(NonZeroUsize::new),
            })
            .collect();
        assert_eq!(page_ranges(&pages).unwrap(), expected);
    }

    #[test_case(json!("0") ; "page_zero")]
    #[test_case(json!("one") ; "a_word")]
    #[test_case(json!(true) ; "a_boolean")]
    fn pages_that_name_no_page_are_refused(pages: Value) {
        assert!(page_ranges(&pages).is_err());
    }

    #[test_case("pdf/a-2b" ; "with_the_prefix")]
    #[test_case("A-2b, ua-1" ; "a_list_in_any_case")]
    fn pdf_standards_read_as_typst_names_them(standards: &str) {
        assert!(pdf_standards(standards).is_ok());
    }

    #[test]
    fn an_unknown_pdf_standard_is_refused() {
        assert!(pdf_standards("pdf/z-9").is_err());
    }
}
