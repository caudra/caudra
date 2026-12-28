//! `typst`: Typst documents a `code` snippet compiles, checks and previews through the `typst`
//! module, each compilation in the Typst engine's child process.
//!
//! `compile`, `check` and `preview` ask as a file read of the main file would, and `compile` as a
//! file write of its output too. Other files a document reads ask as file reads, each by the path
//! the compilation opened it at, after each compilation and before anything they hold reaches the
//! model or a file, or a package download is asked. A package missing from the cache asks to
//! download it from Typst Universe, then the document compiles again. A package that a downloaded
//! package imports downloads without asking again, unless a rule asks about or denies it; any
//! other asks anew. A read-only session downloads none. An output path with a page placeholder
//! names its files once the document compiled, and asks to write those then. Every output is
//! written only at the path asked for. A compilation with errors writes nothing. Written files and
//! preview pages go into the media store, and preview pages reach the model as images after the
//! call's result.
//!
//! `templates` lists the builtin, user and project templates, asking as a listing of the
//! project's templates folder would, and leaves out a template whose `typst.toml` a rule denies
//! reading. `new` copies a template into the folder of the path it names and asks to read each
//! file of a user or project template and to write each file it creates, all known before it
//! runs. It never replaces a file and never writes outside the project.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use caudra_config::ToolKey;
use caudra_config::limits::LimitPart;
use caudra_files::fs::confined;
use caudra_files::fs::read::save;
use caudra_storage::media::{MediaStore, StoredMedia};
use caudra_storage::paths::incremental_canonicalize;
use caudra_typst::packages::{self, DownloadError, PackageDirs, UNIVERSE_NAMESPACE, archive_url};
use caudra_typst::templates::{Catalog, Plan, Source, TemplateError, project_dir};
use caudra_typst::{
    Compiled, Diagnostic, Format, Hint, OutputOptions, PackageId, PageRange, PdfStandard, Severity,
    main_path,
};
use caudra_workspace::RecordScope;
use futures_lite::future;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use smol::Timer;

use crate::code::editors;
use crate::code::typst::engine::{self, TypstError};
use crate::code::typst::output::{
    ERROR_NOUN, PAGE_NOUN, TEMPLATE_NOUN, WARNING_NOUN, counted, trace, traced_value,
};
use crate::code::typst::{TypstAction, TypstOutput};
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, PermissionRisk, UnaskedStanding, filesystem_permission_resource,
    physical_boundary_check,
};
use crate::scratch;
use crate::tools::image_bytes::prepare_bytes;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation, TrustedToolSource,
};
use crate::tools::{
    DescriptionContext, PathGuards, ToolAudience, ToolContext, relative_path, resolve_path,
};
use crate::types::ToolOutput;

pub const NAME: &str = "typst";
pub const DESCRIPTION: &str =
    "Compiles, checks and previews Typst documents for the `typst` module of the `code` tool.";
pub const UNAVAILABLE: &str =
    "typst is unavailable: the profile or `disabled_tools` turns off the `files` tool group";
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
const DOWNLOADED_FIELD: &str = "downloaded";
const TEMPLATE_FIELD: &str = "template";
const FILES_FIELD: &str = "files";
const MAIN_FIELD: &str = "main";
/// What `{p}` in an output path stands for: the page number.
const PAGE_PLACEHOLDER: &str = "{p}";
/// What `{0p}` in an output path stands for: the page number, padded with zeros to the width of
/// the document's page count.
const PADDED_PAGE_PLACEHOLDER: &str = "{0p}";
const STANDARD_PREFIX: &str = "pdf/";
const STANDARD_SEPARATOR: char = ',';
const PAGES_SEPARATOR: char = ',';
const RANGE_SEPARATOR: char = '-';
/// What separates a package from the path of its file in a diagnostic's file name.
const PACKAGE_PATH_SEPARATOR: char = '/';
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
/// The packages one call downloads, over all its rounds.
const MAX_PACKAGE_DOWNLOADS: usize = 16;
/// How long a compilation whose output names pages waits for other calls to finish with the files
/// it writes, which no call knew before it compiled.
const OUTPUT_LOCK_WAIT: Duration = Duration::from_secs(30);
/// The diagnostics a call's text lists before it counts the rest.
const MAX_LISTED_DIAGNOSTICS: usize = 10;
/// The written files a call's text names before it counts the rest.
const MAX_NAMED_FILES: usize = 3;
const NO_STATE: &str = "the state directory is unavailable, so typst cannot keep its output";
const NO_VISION: &str = "typst.preview shows pages as images, and this session's model does not take images. Use typst.check for errors, or typst.compile with format \"png\" to write the pages";
const SOURCE_AS_OUTPUT: &str = "out names the main file itself, which the output would replace";
const OUTPUT_IS_INPUT: &str = "the output would replace a file the document reads";
const OUTPUTS_COLLIDE: &str = "two pages would be written to the same file";
const OUTPUT_BUSY: &str = "other calls kept using the output's files";
const WRITTEN_BEFORE: &str = "Written before it failed:";
const NEEDS_PAGE_PLACEHOLDER: &str = "pages, so out needs {p} where the page number goes, such as \"pages/{p}.png\". Nothing was written";
const NOTHING_WRITTEN: &str = "Nothing was written.";
const WRITE_FAILED: &str = "writing the output failed";
const STORE_FAILED: &str = "keeping a version in the media store failed";
const NO_REQUEST: &str = "the Typst request could not be prepared";
const DOWNLOAD_REFUSED: &str = "downloading Typst packages was refused";
const READ_REFUSED: &str = "reading the files the document uses was refused";
const WRITE_REFUSED: &str = "writing the output was refused";
const NO_DOWNLOADS: &str = "is not in Caudra's package cache, and typst downloads no package in read-only or plan mode. A call outside those modes downloads it.";
const NOT_DOWNLOADED: &str = "was not downloaded";
const DOWNLOADED: &str = "Downloaded from Typst Universe:";
const PLAN_TAKEN: &str = "the template's files were already created by this call";
const TEMPLATE_REQUIRED: &str = "template is required: a name typst.templates() lists";
const OUTPUT_MOVED: &str = "the output's path leads elsewhere than when it was approved";
/// Why a file a stopped call was writing is left out.
const STOPPED: &str = "the call was cancelled";
/// Why a path [`confined_relative`] refuses is never written.
pub(super) const UNWRITABLE_NAME: &str =
    "cannot be written: a name on its way holds a backslash or a colon, or names a .git folder";
const OUTPUT_OUTSIDE_FOLDER: &str = "a page's file leads outside the folder out names";
const MANIFEST_WITHHELD: &str = "a rule denies reading its typst.toml";
const TEMPLATES_FIELD: &str = "templates";
const SKIPPED_FIELD: &str = "skipped";

/// Fetches a package into the cache of the directories given.
type Download = fn(&PackageId, &PackageDirs) -> Result<(), DownloadError>;

/// What a permission check does when no rule settles it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum WhenUnsettled {
    Ask,
    Allow,
}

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
            PATH_FIELD: {"type": "string", "description": "The main .typ file; for new, the file to create"},
            TEMPLATE_FIELD: {"type": "string", "description": "For new: the template's name, as templates lists it"},
            OUT_FIELD: {"type": "string", "description": "For compile: where to write, with {p} for the page number of PNG and SVG pages"},
            FORMAT_FIELD: {"type": "string", "enum": [PDF_EXTENSION, PNG_EXTENSION, SVG_EXTENSION], "description": "For compile"},
            PAGES_FIELD: {"type": ["string", "integer"], "description": "For compile and preview: pages such as 1-3,5"},
            PPI_FIELD: {"type": "number", "description": "For compile and preview: PNG pixels per inch"},
            INPUTS_FIELD: {"type": "object", "additionalProperties": {"type": "string"}, "description": "What sys.inputs holds"},
            STANDARD_FIELD: {"type": "string", "description": "For compile: PDF standards such as pdf/a-2b"},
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
        TypstCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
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
    template: Option<String>,
    options: Options,
    input: Value,
    target: OnceLock<Target>,
    /// For `new`: the files it creates and those it copies from, settled once.
    created: OnceLock<PlannedFiles>,
    /// For `new`: what it creates, taken when it runs.
    plan: Mutex<Option<Plan>>,
}

/// The files `new` writes, and the files of a user or project template it reads.
struct PlannedFiles {
    writes: Vec<PathBuf>,
    reads: Vec<PathBuf>,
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

pub(super) fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::custom(message.into())
}

pub(super) fn field<T: DeserializeOwned>(
    input: &Value,
    name: &str,
) -> Result<Option<T>, ParseError> {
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
        let raw_path = match action {
            TypstAction::Templates => String::new(),
            _ => field(input, PATH_FIELD)?.ok_or_else(|| invalid("path is required"))?,
        };
        let template = match action {
            TypstAction::New => {
                Some(field(input, TEMPLATE_FIELD)?.ok_or_else(|| invalid(TEMPLATE_REQUIRED))?)
            }
            _ => None,
        };
        let inputs = field(input, INPUTS_FIELD)?.unwrap_or_default();
        let options = match action {
            TypstAction::Templates | TypstAction::New => Options::default(),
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
            template,
            options,
            input: input.clone(),
            target: OnceLock::new(),
            created: OnceLock::new(),
            plan: Mutex::new(None),
        })
    }

    /// The call's files, settled off the executor the first time they are asked for.
    async fn target(&self, ctx: &ToolContext) -> Result<&Target, ToolError> {
        if let Some(target) = self.target.get() {
            return Ok(target);
        }
        ctx.check_open(&self.raw_path).await?;
        if let Some(out) = &self.options.out {
            ctx.check_open(out).await?;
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
        if self.action == TypstAction::New {
            return match writes {
                true => self
                    .created
                    .get()
                    .map(|planned| planned.writes.clone())
                    .unwrap_or_default(),
                false => Vec::new(),
            };
        }
        let Some(target) = self.target.get() else {
            return Vec::new();
        };
        match writes {
            true => target.known_out().cloned().into_iter().collect(),
            false => vec![target.source.clone()],
        }
    }

    /// The files `new` creates and reads, planned off the executor the first time they are asked
    /// for.
    async fn planned(&self, ctx: &ToolContext) -> Result<&PlannedFiles, ToolError> {
        if let Some(created) = self.created.get() {
            return Ok(created);
        }
        ctx.check_open(&self.raw_path).await?;
        let (raw, template, cwd) = (
            self.raw_path.clone(),
            self.template.clone().unwrap_or_default(),
            ctx.permissions.project_cwd(),
        );
        let catalog = self.catalog(ctx).await;
        let plan = smol::unblock(move || plan_new(&catalog, &raw, &template, &cwd)).await?;
        let planned = PlannedFiles {
            writes: plan.paths(),
            reads: plan.sources().to_vec(),
        };
        *self.plan.lock().unwrap_or_else(PoisonError::into_inner) = Some(plan);
        Ok(self.created.get_or_init(|| planned))
    }

    /// Whether this call may download packages: never in a read-only or planning session.
    fn installs_packages(ctx: &ToolContext) -> bool {
        !(ctx.policy().is_read_only()
            || ctx.tool_filter.admits_only_reads()
            || ctx.mode.is_planning())
    }
}

impl Target {
    /// The output path when it names one file before the document compiles.
    fn known_out(&self) -> Option<&PathBuf> {
        self.out.as_ref().filter(|out| !has_placeholder(out))
    }

    /// The deepest folder an output path with a page placeholder writes below.
    fn out_folder(&self) -> Option<&Path> {
        let template = self.out.as_deref().filter(|out| has_placeholder(out))?;
        template
            .ancestors()
            .skip(1)
            .find(|folder| !has_placeholder(folder))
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

pub(super) fn canonical(named: &str) -> Result<PathBuf, ToolError> {
    incremental_canonicalize(Path::new(named)).ok_or_else(|| {
        ToolError::new(
            ToolFailure::InvalidInput,
            format!("{named} cannot be resolved"),
        )
    })
}

/// `path` below `root` as the `/`-separated path a [`confined::Root`] at `root` takes, or `None`
/// when a name on the way is one it never writes, such as a name that holds a backslash.
pub(super) fn confined_relative(path: &Path, root: &Path) -> Option<String> {
    let names = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    let relative = names.join("/");
    confined::validate(&relative).ok().map(|()| relative)
}

/// The bytes of a file being written, read until `stop` answers true. The read that finds their
/// end comes right before the file is installed, so a call stopped by then installs nothing.
pub(super) struct UntilStopped<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) stop: &'a dyn Fn() -> bool,
}

impl Read for UntilStopped<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other(STOPPED));
        }
        self.bytes.read(buffer)
    }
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
    let main = main_path(&root, &source);
    let out = match (writes, out) {
        (false, _) => None,
        (true, Some(out)) => Some(resolve(out)?),
        (true, None) => Some(canonical(&default_out(&source, format).to_string_lossy())?),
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

/// Asks for each path of `kind` with its access, as the file tools ask: a write is a high risk, and
/// one below the scratch root is judged like one in the project.
pub(crate) fn filesystem_intent(
    kind: PermissionResourceKind,
    accesses: &[(&Path, PermissionResourceAccess)],
    cwd: &Path,
) -> PermissionIntent {
    let scratch = scratch::permission_root().map(PathBuf::from);
    let resources = accesses
        .iter()
        .map(|(path, access)| {
            let root = scratch.as_deref().filter(|scratch| {
                *access == PermissionResourceAccess::Write
                    && physical_boundary_check(scratch, path) == Some(true)
            });
            filesystem_permission_resource(kind.clone(), path, access.clone(), root.unwrap_or(cwd))
        })
        .collect();
    let risk = match accesses
        .iter()
        .any(|(_, access)| *access == PermissionResourceAccess::Write)
    {
        true => PermissionRisk::High,
        false => PermissionRisk::Low,
    };
    PermissionIntent::new(
        PermissionScopes {
            scopes: accesses
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect(),
            ..PermissionScopes::default()
        },
        resources,
        risk,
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

/// The trusted source of the tool `tool` in the registry, as the permission checks name it.
fn trusted_source(ctx: &ToolContext, tool: &str) -> Option<TrustedToolSource> {
    ctx.registry
        .get(tool)
        .and_then(|entry| TrustedToolSource::from_registered(&entry))
}

/// What the rules say of `intent` of the tool `tool` without asking anyone.
fn standing(
    ctx: &ToolContext,
    tool: &str,
    intent: &PermissionIntent,
    input: &Value,
) -> UnaskedStanding {
    let source = trusted_source(ctx, tool);
    ctx.permissions.standing_unasked(
        &ToolKey::native(tool),
        intent,
        input,
        source
            .as_ref()
            .map(|source| (source.subject().clone(), source.executor().clone())),
        source
            .as_ref()
            .is_some_and(TrustedToolSource::builtin_allows),
    )
}

/// Asks for `intent` of the tool `tool` while the call runs, as dispatch asks before it runs,
/// refusing the call when the space, the rules or the user do. With [`WhenUnsettled::Allow`], the
/// user is asked only when a rule asks about `intent`. The space may change while the question is
/// open, so it holds the call again after a yes.
pub(crate) async fn ask(
    ctx: &ToolContext,
    tool: &str,
    intent: PermissionIntent,
    input: &Value,
    refused: &str,
    unsettled: WhenUnsettled,
) -> Result<(), ToolError> {
    let denied = |why: &str| ToolError::new(ToolFailure::Denied, format!("{refused}: {why}"));
    let within_space = || {
        let allowed = ctx.space.check(LimitPart::Tool, ctx.limited_as(tool));
        allowed.map_err(|refusal| denied(&refusal.to_string()))
    };
    within_space()?;
    if let Some(refusal) = ctx.outside_read_roots(&intent) {
        return Err(denied(refusal));
    }
    let source = trusted_source(ctx, tool);
    let identity = source
        .as_ref()
        .map(|source| (source.subject().clone(), source.executor().clone()));
    let builtin_allows = source
        .as_ref()
        .is_some_and(TrustedToolSource::builtin_allows);
    let intent = ctx.in_prompt(tool, intent);
    if unsettled == WhenUnsettled::Allow {
        match standing(ctx, tool, &intent, input) {
            UnaskedStanding::Denies(error) => return Err(denied(&error.to_string())),
            UnaskedStanding::Asks(_) => {}
            UnaskedStanding::Allows | UnaskedStanding::Unsettled => return Ok(()),
        }
    }
    ctx.permissions
        .enforce_with_intent(
            &ToolKey::native(tool),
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
        .map_err(|error| denied(&error.to_string()))?;
    within_space()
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
        let header = match (self.action, &self.template) {
            (TypstAction::Templates, _) => self.action.name().to_owned(),
            (TypstAction::New, Some(template)) => format!(
                "{} {} from {template}",
                self.action.name(),
                relative_path(&self.raw_path, root)
            ),
            (action, _) => format!("{} {}", action.name(), relative_path(&self.raw_path, root)),
        };
        HeaderFuture::Ready(HeaderResult::plain(header))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(true)
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(false)
    }

    /// An output path with a page placeholder is recorded as the folder its pages go below, since
    /// the files it names are known only once the document compiled.
    fn record_scope(&self, ctx: &ToolContext, root: &Path) -> Option<RecordScope> {
        match self.target.get().and_then(Target::out_folder) {
            Some(folder) => RecordScope::of_files(&[folder.to_path_buf()], root),
            None => RecordScope::of_files(&self.mutation_targets(ctx), root),
        }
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

    /// A compilation asks to read the main file, and `compile` to write its output when the output
    /// names one file, as the file tools ask, so the rules that hold their reads and writes hold
    /// it too. Pages written through a placeholder ask once the document compiled. `templates`
    /// asks to list the project's templates folder, and `new` to read the files of a user or
    /// project template and to write the files it creates.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if self.action == TypstAction::Preview && !ctx.model.supports_vision() {
                return Err(ToolError::new(ToolFailure::InvalidInput, NO_VISION));
            }
            let cwd = ctx.permissions.project_cwd();
            match self.action {
                TypstAction::Templates => {
                    let folder = project_dir(&cwd);
                    return Ok(Some(filesystem_intent(
                        PermissionResourceKind::Directory,
                        &[(folder.as_path(), PermissionResourceAccess::List)],
                        &cwd,
                    )));
                }
                TypstAction::New => {
                    let planned = self.planned(ctx).await?;
                    let reads = planned
                        .reads
                        .iter()
                        .map(|path| (path.as_path(), PermissionResourceAccess::Read));
                    let writes = planned
                        .writes
                        .iter()
                        .map(|path| (path.as_path(), PermissionResourceAccess::Write));
                    let accesses: Vec<(&Path, PermissionResourceAccess)> =
                        reads.chain(writes).collect();
                    return Ok(Some(filesystem_intent(
                        PermissionResourceKind::File,
                        &accesses,
                        &cwd,
                    )));
                }
                TypstAction::Compile | TypstAction::Check | TypstAction::Preview => {}
            }
            let target = self.target(ctx).await?;
            let accesses: Vec<(&Path, PermissionResourceAccess)> =
                [(target.source.as_path(), PermissionResourceAccess::Read)]
                    .into_iter()
                    .chain(
                        target
                            .known_out()
                            .map(|out| (out.as_path(), PermissionResourceAccess::Write)),
                    )
                    .collect();
            Ok(Some(filesystem_intent(
                PermissionResourceKind::File,
                &accesses,
                &cwd,
            )))
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            match self.run(ctx, packages::download).await {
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

/// Refuses `access` to `files` where the agent's space does not open them.
async fn check_open(
    ctx: &ToolContext,
    files: &[PathBuf],
    access: PermissionResourceAccess,
) -> Result<(), ToolError> {
    let accesses: Vec<(&Path, PermissionResourceAccess)> = files
        .iter()
        .map(|file| (file.as_path(), access.clone()))
        .collect();
    let cwd = ctx.permissions.project_cwd();
    let intent = filesystem_intent(PermissionResourceKind::File, &accesses, &cwd);
    let permissions = Arc::clone(&ctx.permissions);
    smol::unblock(move || permissions.check_walls(&intent.resources))
        .await
        .map_err(|error| ToolError::new(ToolFailure::Denied, error.to_string()))
}

impl TypstCall {
    async fn run(
        &self,
        ctx: &ToolContext,
        download: Download,
    ) -> Result<(TypstOutput, Value), ToolError> {
        match self.action {
            TypstAction::Templates => return Ok(self.list_templates(ctx).await),
            TypstAction::New => return self.create(ctx).await,
            TypstAction::Compile | TypstAction::Check | TypstAction::Preview => {}
        }
        let target = self.target(ctx).await?.clone();
        let store = crate::media::store_for(ctx.tool_output_store.as_deref())
            .ok_or_else(|| ToolError::new(ToolFailure::Other, NO_STATE))?;
        editors::saved_before(ctx, &self.raw_path, target.source.clone(), None).await;
        let (compiled, read, downloaded) = self.compile(ctx, &target, download).await?;
        let outputs = match (&target.out, compiled.succeeded()) {
            (Some(template), true) => {
                let (template, format, source) =
                    (template.clone(), self.options.format, target.source.clone());
                let folder = target.out_folder().map(Path::to_path_buf);
                let (pages, page_count) = (compiled.pages.clone(), compiled.page_count);
                smol::unblock(move || {
                    let named = Named {
                        template: &template,
                        folder: folder.as_deref(),
                        format,
                    };
                    concrete_outputs(&named, &pages, page_count, &source, &read)
                })
                .await?
            }
            _ => Vec::new(),
        };
        let _guards = self.claim_outputs(ctx, &target, &outputs).await?;
        let cwd = ctx.permissions.project_cwd();
        let action = self.action;
        let format = self.options.format;
        let cancel = ctx.cancel.clone();
        let (mut output, mut value) = smol::unblock(move || {
            let stop = || cancel.is_cancelled();
            finish(
                action, format, &target, compiled, &outputs, &store, &cwd, &stop,
            )
        })
        .await?;
        if !downloaded.is_empty() {
            let named: Vec<String> = downloaded.iter().map(ToString::to_string).collect();
            output
                .text
                .push_str(&format!("\n{DOWNLOADED} {}.", named.join(", ")));
            value[DOWNLOADED_FIELD] = json!(named);
        }
        Ok((output, value))
    }

    /// Creates the files the template plan holds, which preflight asked to write.
    async fn create(&self, ctx: &ToolContext) -> Result<(TypstOutput, Value), ToolError> {
        self.planned(ctx).await?;
        let plan = self
            .plan
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| ToolError::new(ToolFailure::Other, PLAN_TAKEN))?;
        let cwd = ctx.permissions.project_cwd();
        let main = plan.main().to_owned();
        let created = smol::unblock(move || plan.create())
            .await
            .map_err(template_error)?;
        let template = self.template.clone().unwrap_or_default();
        let written: Vec<String> = created
            .iter()
            .map(|file| cwd.join(file).display().to_string())
            .collect();
        let text = format!(
            "Created {main} from the {template} template: {}. Edit the values in its data block, then check it.",
            created.join(", ")
        );
        let output = TypstOutput {
            action: TypstAction::New,
            path: cwd.join(&main).display().to_string(),
            written,
            media: Vec::new(),
            pages: 0,
            shown: Vec::new(),
            previews: Vec::new(),
            templates: Vec::new(),
            errors: 0,
            warnings: 0,
            text,
        };
        Ok((output, json!({FILES_FIELD: created, MAIN_FIELD: main})))
    }

    /// Compiles the document, asking to read the files each compilation opened before anything
    /// else, then downloading the Universe packages it misses once the rules or the user allow
    /// it, and compiling again. A package whose failing import is in a package this call
    /// downloaded needs no new answer, unless a rule asks about or denies it; any other missing
    /// package asks. A download that fails, or one past the limits, ends the rounds with an error
    /// beside the document's own. Gives the files read, each as a link leads, and the packages
    /// downloaded.
    async fn compile(
        &self,
        ctx: &ToolContext,
        target: &Target,
        download: Download,
    ) -> Result<(Compiled, Vec<PathBuf>, Vec<PackageId>), ToolError> {
        let output = OutputOptions {
            format: self.options.format,
            pages: self.options.pages.clone(),
            ppi: self.options.ppi,
            pdf_standards: self.options.standards.clone(),
            max_pages: (self.action == TypstAction::Preview).then_some(MAX_PREVIEW_PAGES),
            layout_only: self.action == TypstAction::Check,
            max_bytes: None,
        };
        let mut request = engine::request(target.root.clone(), target.main.clone(), output)
            .map_err(|error| {
                ToolError::new(ToolFailure::Other, format!("{NO_REQUEST}: {error}"))
            })?;
        request.inputs = self.options.inputs.clone();
        let installs = Self::installs_packages(ctx);
        let mut read: Vec<PathBuf> = Vec::new();
        let mut downloaded: Vec<PackageId> = Vec::new();
        let mut rounds = 0;
        loop {
            let cancel = ctx.cancel.clone();
            let job = request.clone();
            let mut compiled =
                smol::unblock(move || engine::compile(job, &|| cancel.is_cancelled()))
                    .await
                    .map_err(engine_error)?;
            self.ask_reads(ctx, target, &compiled, &mut read).await?;
            let missing: Vec<PackageId> = compiled
                .missing_packages
                .iter()
                .filter(|package| {
                    package.0.namespace == UNIVERSE_NAMESPACE && !downloaded.contains(package)
                })
                .cloned()
                .collect();
            if missing.is_empty() {
                return Ok((compiled, read, downloaded));
            }
            if !installs {
                hint_missing(&mut compiled, &missing, NO_DOWNLOADS);
                return Ok((compiled, read, downloaded));
            }
            if rounds == MAX_PACKAGE_ROUNDS {
                hint_missing(
                    &mut compiled,
                    &missing,
                    &format!(
                        "{NOT_DOWNLOADED}: the document still missed packages after {MAX_PACKAGE_ROUNDS} rounds of downloads, each for the packages the ones before it import."
                    ),
                );
                return Ok((compiled, read, downloaded));
            }
            if downloaded.len() + missing.len() > MAX_PACKAGE_DOWNLOADS {
                hint_missing(
                    &mut compiled,
                    &missing,
                    &format!(
                        "{NOT_DOWNLOADED}: one call downloads at most {MAX_PACKAGE_DOWNLOADS} packages, and the document needs more."
                    ),
                );
                return Ok((compiled, read, downloaded));
            }
            let (imported, direct): (Vec<PackageId>, Vec<PackageId>) = missing
                .iter()
                .cloned()
                .partition(|package| imported_by(&compiled, package, &downloaded));
            for (packages, unsettled) in [
                (&direct, WhenUnsettled::Ask),
                (&imported, WhenUnsettled::Allow),
            ] {
                if !packages.is_empty() {
                    ask(
                        ctx,
                        NAME,
                        download_intent(packages),
                        &self.input,
                        DOWNLOAD_REFUSED,
                        unsettled,
                    )
                    .await?;
                }
            }
            for package in missing {
                if ctx.cancel.is_cancelled() {
                    return Err(engine_error(TypstError::Cancelled));
                }
                let (fetched, dirs) = (package.clone(), request.packages.clone());
                if let Err(error) = smol::unblock(move || download(&fetched, &dirs)).await {
                    compiled
                        .diagnostics
                        .push(error_diagnostic(error.to_string()));
                    return Ok((compiled, read, downloaded));
                }
                downloaded.push(package);
            }
            rounds += 1;
        }
    }

    /// Asks to read the files `compiled` opened that no earlier compilation of this call did, each
    /// by the path it was opened at once its links resolved, so a rule on the file holds whatever
    /// name the document uses. Whether a file closed to the agent's space is there stays untold.
    async fn ask_reads(
        &self,
        ctx: &ToolContext,
        target: &Target,
        compiled: &Compiled,
        read: &mut Vec<PathBuf>,
    ) -> Result<(), ToolError> {
        let named: Vec<PathBuf> = compiled
            .files
            .iter()
            .map(|file| target.root.join(file))
            .collect();
        check_open(ctx, &named, PermissionResourceAccess::Read).await?;
        let unasked: Vec<PathBuf> = compiled
            .opened
            .iter()
            .filter(|path| **path != target.source && !read.contains(path))
            .cloned()
            .collect();
        if unasked.is_empty() {
            return Ok(());
        }
        let accesses: Vec<(&Path, PermissionResourceAccess)> = unasked
            .iter()
            .map(|path| (path.as_path(), PermissionResourceAccess::Read))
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
            READ_REFUSED,
            WhenUnsettled::Ask,
        )
        .await?;
        read.extend(unasked);
        Ok(())
    }

    /// Every template the project can start from, leaving out those [`Self::catalog`] does.
    async fn list_templates(&self, ctx: &ToolContext) -> (TypstOutput, Value) {
        let catalog = self.catalog(ctx).await;
        listed_templates(&catalog, &ctx.permissions.project_cwd())
    }

    /// Every template the project can start from, leaving out a user or project template whose
    /// `typst.toml` a rule denies reading, without asking anyone.
    async fn catalog(&self, ctx: &ToolContext) -> Catalog {
        let cwd = ctx.permissions.project_cwd();
        let discovered = cwd.clone();
        let mut catalog = smol::unblock(move || Catalog::discover(&discovered)).await;
        let manifests: Vec<(String, PathBuf)> = [Source::User, Source::Project]
            .into_iter()
            .flat_map(|source| catalog.manifests(source))
            .collect();
        for (name, manifest) in manifests {
            let intent = filesystem_intent(
                PermissionResourceKind::File,
                &[(manifest.as_path(), PermissionResourceAccess::Read)],
                &cwd,
            );
            let withheld = ctx.outside_read_roots(&intent).is_some()
                || matches!(
                    standing(ctx, NAME, &intent, &self.input),
                    UnaskedStanding::Denies(_)
                );
            if withheld {
                catalog.withhold(&name, MANIFEST_WITHHELD);
            }
        }
        catalog
    }

    /// Asks to write `outputs` and holds them from other calls while they are written, when the
    /// output path named pages, so dispatch knew no file before the call ran. A path that named
    /// one file was asked and held before, and may have closed to the agent's space since.
    async fn claim_outputs(
        &self,
        ctx: &ToolContext,
        target: &Target,
        outputs: &[PathBuf],
    ) -> Result<Option<PathGuards>, ToolError> {
        if outputs.is_empty() {
            return Ok(None);
        }
        if target.known_out().is_some() {
            check_open(ctx, outputs, PermissionResourceAccess::Write).await?;
            return Ok(None);
        }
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
        ask(
            ctx,
            NAME,
            intent,
            &self.input,
            WRITE_REFUSED,
            WhenUnsettled::Ask,
        )
        .await?;
        let claimed = ctx
            .cancel
            .race(future::or(
                async { Some(ctx.path_locks.acquire(outputs, &[]).await) },
                async {
                    Timer::after(OUTPUT_LOCK_WAIT).await;
                    None
                },
            ))
            .await
            .map_err(|_| engine_error(TypstError::Cancelled))?;
        claimed.map(Some).ok_or_else(|| {
            ToolError::new(
                ToolFailure::Other,
                format!("{OUTPUT_BUSY}. {NOTHING_WRITTEN}"),
            )
        })
    }
}

/// What starting `raw`, named from the project at `cwd`, from `template` of `catalog` creates,
/// refused when `raw` leads out of the project.
fn plan_new(catalog: &Catalog, raw: &str, template: &str, cwd: &Path) -> Result<Plan, ToolError> {
    let outside = || template_error(TemplateError::Outside(raw.to_owned()));
    let named =
        resolve_path(raw, cwd).map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
    let main = Path::new(&named)
        .strip_prefix(cwd)
        .ok()
        .and_then(|main| {
            main.components()
                .map(|name| name.as_os_str().to_str())
                .collect::<Option<Vec<&str>>>()
        })
        .map(|names| names.join("/"))
        .ok_or_else(outside)?;
    catalog.plan(template, cwd, &main).map_err(template_error)
}

fn template_error(error: TemplateError) -> ToolError {
    let failure = match error {
        TemplateError::Write { .. } => ToolFailure::Other,
        _ => ToolFailure::InvalidInput,
    };
    ToolError::new(failure, error.to_string())
}

/// Every template in `catalog`, with a warning for each one skipped, as the project at `cwd`
/// lists them.
fn listed_templates(catalog: &Catalog, cwd: &Path) -> (TypstOutput, Value) {
    let templates = catalog.summaries();
    let mut text = format!(
        "{}: {}.",
        counted(templates.len(), TEMPLATE_NOUN),
        templates
            .iter()
            .map(|template| template.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    for skipped in &catalog.skipped {
        text.push_str(&format!("\nwarning: {skipped}"));
    }
    let value = json!({TEMPLATES_FIELD: templates, SKIPPED_FIELD: catalog.skipped});
    let output = TypstOutput {
        action: TypstAction::Templates,
        path: project_dir(cwd).display().to_string(),
        written: Vec::new(),
        media: Vec::new(),
        pages: 0,
        shown: Vec::new(),
        previews: Vec::new(),
        templates,
        errors: 0,
        warnings: catalog.skipped.len(),
        text,
    };
    (output, value)
}

/// An output path as the call named it: the path, possibly with a page placeholder, the deepest
/// folder above the placeholder, and the format written.
struct Named<'a> {
    template: &'a Path,
    folder: Option<&'a Path>,
    format: Format,
}

/// The files `named` names for the `pages` of a document of `page_count` pages, each as a link
/// leads, refused when one would replace the main file `source` or a file in `read`, two name the
/// same file, a path without a placeholder leads elsewhere than when it was approved, or a page
/// leads outside the folder above the placeholder, which the call's record covers.
fn concrete_outputs(
    named: &Named,
    pages: &[usize],
    page_count: usize,
    source: &Path,
    read: &[PathBuf],
) -> Result<Vec<PathBuf>, ToolError> {
    let refused = |message: String| ToolError::new(ToolFailure::InvalidInput, message);
    let mut outputs = Vec::new();
    let folder = named
        .folder
        .map(|folder| canonical(&folder.to_string_lossy()))
        .transpose()?;
    for path in output_paths(named.template, named.format, pages, page_count)? {
        let path = canonical(&path.to_string_lossy())?;
        if folder.is_none() && path != named.template {
            return Err(refused(format!("{OUTPUT_MOVED}. {NOTHING_WRITTEN}")));
        }
        if folder
            .as_ref()
            .is_some_and(|folder| !path.starts_with(folder))
        {
            return Err(refused(format!(
                "{OUTPUT_OUTSIDE_FOLDER}: {}. {NOTHING_WRITTEN}",
                path.display()
            )));
        }
        if path == source {
            return Err(refused(SOURCE_AS_OUTPUT.to_owned()));
        }
        if read.contains(&path) {
            return Err(refused(format!(
                "{OUTPUT_IS_INPUT}: {}. {NOTHING_WRITTEN}",
                path.display()
            )));
        }
        if outputs.contains(&path) {
            return Err(refused(format!(
                "{OUTPUTS_COLLIDE}: {}. {NOTHING_WRITTEN}",
                path.display()
            )));
        }
        outputs.push(path);
    }
    Ok(outputs)
}

/// An error a call adds to a compilation's own.
fn error_diagnostic(message: String) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        location: None,
        message,
        hints: Vec::new(),
        trace: Vec::new(),
    }
}

/// Tells for each of `missing` that it `why`: in a hint on the errors that name it, or in an
/// error of its own when none does.
fn hint_missing(compiled: &mut Compiled, missing: &[PackageId], why: &str) {
    for package in missing {
        let named = package.to_string();
        let hint = Hint {
            message: format!("{named} {why}"),
            location: None,
        };
        let mut mentioned = false;
        for diagnostic in compiled
            .diagnostics
            .iter_mut()
            .filter(|diagnostic| diagnostic.message.contains(&named))
        {
            diagnostic.hints.push(hint.clone());
            mentioned = true;
        }
        if !mentioned {
            compiled.diagnostics.push(Diagnostic {
                hints: vec![hint],
                ..error_diagnostic(format!("{named} {NOT_DOWNLOADED}"))
            });
        }
    }
}

/// Whether the failing import of `package` in `compiled` is in a file of a package in
/// `downloaded`, so the answer that allowed that package covers it.
fn imported_by(compiled: &Compiled, package: &PackageId, downloaded: &[PackageId]) -> bool {
    let named = package.to_string();
    compiled
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.contains(&named))
        .filter_map(|diagnostic| diagnostic.location.as_ref())
        .any(|at| {
            downloaded.iter().any(|importer| {
                at.file
                    .strip_prefix(&importer.to_string())
                    .is_some_and(|rest| rest.starts_with(PACKAGE_PATH_SEPARATOR))
            })
        })
}

/// Writes what `compiled` produced to `outputs` and keeps it as `action` asks, and reports it. A
/// write that fails names the files written before it, and no file is written once `stop`
/// answers true.
#[allow(clippy::too_many_arguments)]
fn finish(
    action: TypstAction,
    format: Format,
    target: &Target,
    mut compiled: Compiled,
    outputs: &[PathBuf],
    store: &MediaStore,
    cwd: &Path,
    stop: &dyn Fn() -> bool,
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
        templates: Vec::new(),
        errors: errors.len(),
        warnings: warnings.len(),
        text: String::new(),
    };
    let mut value = json!({
        "pages": compiled.page_count,
        ERRORS_FIELD: errors.iter().map(|diagnostic| traced_value(diagnostic)).collect::<Vec<_>>(),
        WARNINGS_FIELD: warnings.iter().map(|diagnostic| traced_value(diagnostic)).collect::<Vec<_>>(),
    });
    let succeeded = compiled.succeeded();
    match action {
        TypstAction::Compile => {
            let mut out = Value::Null;
            if succeeded {
                for (path, bytes) in outputs.iter().zip(&compiled.output) {
                    let failed = |error: ToolError| partly_written(error, &output.written, cwd);
                    if stop() {
                        return Err(failed(engine_error(TypstError::Cancelled)));
                    }
                    write(path, bytes).map_err(failed)?;
                    output.written.push(path.display().to_string());
                    let media = keep(store, bytes)
                        .map_err(|error| partly_written(error, &output.written, cwd))?;
                    output.media.push(media);
                }
                let named: Vec<String> = outputs.iter().map(|path| shown(path)).collect();
                out = match format {
                    Format::Pdf => named.first().cloned().map_or(Value::Null, Value::from),
                    _ => Value::from(named),
                };
            }
            value[OUT_FIELD] = out;
        }
        TypstAction::Preview => {
            let pages = std::mem::take(&mut compiled.pages);
            for (page, png) in pages.into_iter().zip(std::mem::take(&mut compiled.output)) {
                let mut image = prepare_bytes(&format!("page {page}"), &png)?.source;
                image.store_in(store).map_err(|error| {
                    ToolError::new(ToolFailure::Other, format!("{STORE_FAILED}: {error}"))
                })?;
                output.previews.push(image);
                output.shown.push(page);
            }
            value[SHOWN_FIELD] = json!(output.shown);
        }
        TypstAction::Check | TypstAction::Templates | TypstAction::New => {}
    }
    output.text = report(&output, &shown(&target.source), &errors, &warnings, cwd);
    Ok((output, value))
}

/// `error` with the files a compilation wrote before it, in full, or that it wrote none.
pub(super) fn partly_written(error: ToolError, written: &[String], cwd: &Path) -> ToolError {
    let told = match written {
        [] => NOTHING_WRITTEN.to_owned(),
        written => format!(
            "{WRITTEN_BEFORE} {}.",
            written
                .iter()
                .map(|path| relative_path(path, cwd))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    ToolError::new(error.failure, format!("{}. {told}", error.message))
}

fn of_severity(diagnostics: &[Diagnostic], severity: Severity) -> Vec<&Diagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == severity)
        .collect()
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
    let trace = trace(diagnostic);
    if !trace.is_empty() {
        line.push_str(&format!("\n  trace: {}", trace.join(", ")));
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
    let pages = counted(output.pages, PAGE_NOUN);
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

pub(super) fn listed_pages(pages: &[usize]) -> String {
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

/// Writes `bytes` to `path` once it still leads where it led when asked for, checked before the
/// folders it needs are made, so none is made through a link, and again after.
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let failed = |why: String| {
        ToolError::new(
            ToolFailure::Other,
            format!("{WRITE_FAILED}: {}: {why}", path.display()),
        )
    };
    let still_leads_there = || incremental_canonicalize(path).as_deref() == Some(path);
    if !still_leads_there() {
        return Err(failed(OUTPUT_MOVED.to_owned()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| failed(error.to_string()))?;
    }
    if !still_leads_there() {
        return Err(failed(OUTPUT_MOVED.to_owned()));
    }
    save(path, bytes, None)
        .map(|_| ())
        .map_err(|error| failed(error.to_string()))
}

pub(super) fn keep(store: &MediaStore, bytes: &[u8]) -> Result<StoredMedia, ToolError> {
    store
        .put(bytes)
        .map_err(|error| ToolError::new(ToolFailure::Other, format!("{STORE_FAILED}: {error}")))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_config::spaces::SpaceContext;
    use caudra_config::{Effect, PermissionRule, PermissionsConfig};
    use caudra_storage::StateDir;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::{Access, ItemKind};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use caudra_typst::templates::{EXISTS, OUTSIDE as NOT_IN_PROJECT};
    use flume::Receiver;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::code::hosted::HostedCall;
    use crate::code::typst::skill::package_block;
    use crate::permissions::{PermissionAnswer, PermissionManager};
    use crate::spaces::tests::Fixture;
    use crate::tools::test_support::{stub_ctx_asking, stub_ctx_in};
    use crate::types::ToolDoneEvent;
    use crate::{AgentEvent, AgentMode, Envelope, EventSender};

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
    const CALL_ID: &str = "typst-call";
    #[cfg(unix)]
    const SECRET: &str = "secret.txt";
    #[cfg(unix)]
    const NOTES: &str = "notes.txt";
    #[cfg(unix)]
    const READS_NOTES: &str = "= Report\n#read(\"notes.txt\")";
    const READS_DATA: &str = "= Report\n#read(\"data-1.txt\")";
    const DATA: &str = "data-1.txt";
    const PAGE_MAIN: &str = "page-1.typ";
    const ONE_PAGE: &str = "= Page";
    const IMPORTS_MISSING: &str = "#import \"@preview/caudra-not-a-package:0.1.0\": *";
    const MISSING_PACKAGE: &str = "@preview/caudra-not-a-package:0.1.0";
    const CHAPTER_ERROR: &str = "#let f() = nonexistent";
    const CALLS_CHAPTER: &str = "= Report\n#import \"chapter.typ\": f\n#f()";
    const CHAPTER_CALL: &str = "report.typ:3";
    const CETZ: &str = "@preview/cetz:0.5.3";
    /// The package CeTZ imports for number formatting.
    const OXIFMT: &str = "@preview/oxifmt:1.0.0";
    const CACHED_BEFORE: &str = "the test's package cache must start without the package";
    const ASKED_AGAIN: &str = "a call that finds the package cached must ask nothing";
    const OUTER_SUFFIX: &str = "-outer";
    const INNER_SUFFIX: &str = "-inner";
    const FAKE_VERSION: &str = "0.1.0";
    const MANIFEST: &str = "typst.toml";
    #[cfg(unix)]
    const OUT_FOLDER: &str = "out";
    #[cfg(unix)]
    const SUB_FOLDER: &str = "sub";
    #[cfg(unix)]
    const OUTSIDE_FOLDER: &str = "elsewhere";
    const LIBRARY: &str = "lib.typ";
    /// More pages than a preview shows, and than PNG or SVG output renders at once.
    const MANY_PAGES: usize = 70;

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
            Self::with(main, |root| stub_ctx_in(root, rules))
        }

        /// A project whose permission prompts go out on the returned channel, for the test to
        /// answer through the context's permissions, under the configured `rules`.
        fn asking(main: &str, rules: Vec<PermissionRule>) -> (Self, Receiver<Envelope>) {
            let (tx, events) = flume::unbounded();
            let project = Self::with(main, |root| {
                let permissions = Arc::new(PermissionManager::new_nonpersistent(
                    PermissionsConfig {
                        rules,
                        ..PermissionsConfig::default()
                    },
                    root.to_owned(),
                    Arc::default(),
                ));
                stub_ctx_asking(&AgentMode::Build, permissions, &EventSender::new(tx, 0))
            });
            (project, events)
        }

        fn with(main: &str, ctx: impl FnOnce(&Path) -> ToolContext) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap().join(PROJECT);
            fs::create_dir(&root).unwrap();
            fs::write(root.join(MAIN), main).unwrap();
            let mut ctx = ctx(&root);
            crate::tools::native::register(&ctx.registry).unwrap();
            let state = StateDir::from_path(dir.path().join(STATE));
            ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
            Self {
                _dir: dir,
                root,
                ctx,
            }
        }

        /// Puts the agent into `space`.
        fn enter(&mut self, space: SpaceContext) {
            self.ctx.permissions.enter(&space);
            self.ctx.space = space;
        }

        fn call(&self, input: Value) -> Result<(TypstOutput, Value), ToolError> {
            smol::block_on(
                TypstCall::parse(&input)
                    .unwrap()
                    .run(&self.ctx, packages::download),
            )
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
    fn a_document_is_told_nothing_of_a_file_closed_to_its_space() {
        let spaces = Fixture::new(DecidedBy::Operator);
        let closed = spaces.others_inside().join(DATA);
        let main = spaces.cwd.join(MAIN);
        let named = closed.strip_prefix(&spaces.cwd).unwrap().display();
        fs::write(&main, format!("#read(\"{named}\")")).unwrap();
        let mut project = Project::new(ONE_PAGE);
        project.enter(spaces.context(spaces.home));
        let check = || {
            let error = project.call(json!({"action": "check", "path": main}));
            error.unwrap_err().message
        };
        let missing = check();
        fs::write(&closed, CHAPTER_TEXT).unwrap();
        assert_eq!(check(), missing);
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

    fn rule(scope: &str, effect: Effect) -> Vec<PermissionRule> {
        vec![PermissionRule {
            tool: ToolKey::native(NAME),
            scope: Some(scope.to_owned()),
            effect,
        }]
    }

    fn deny(scope: &str) -> Vec<PermissionRule> {
        rule(scope, Effect::Deny)
    }

    fn refused_as(error: ToolError, failure: ToolFailure, message: &str) {
        assert_eq!(error.failure, failure, "{}", error.message);
        assert!(error.message.contains(message), "{}", error.message);
    }

    #[test_case(&scratch::permission_root().unwrap(), PermissionResourceAccess::Write, false ; "written_below_the_scratch_root")]
    #[test_case(&scratch::permission_root().unwrap(), PermissionResourceAccess::Read, true ; "read_below_the_scratch_root")]
    #[test_case("/", PermissionResourceAccess::Write, true ; "written_elsewhere")]
    fn a_file_outside_the_project_counts_as_inside_only_when_written_to_scratch(
        folder: &str,
        access: PermissionResourceAccess,
        outside: bool,
    ) {
        let project = TempDir::new().unwrap();
        let file = Path::new(folder).join(PDF);
        let kind = PermissionResourceKind::File;
        let intent = filesystem_intent(kind, &[(&file, access)], project.path());
        assert_eq!(intent.resources[0].requires_prompt, outside);
    }

    #[test_case("compile" ; "compile")]
    #[test_case("check" ; "check")]
    fn every_call_asks_to_read_the_main_file(action: &str) {
        let project = Project::under(TWO_PAGES, deny(MAIN));
        let done = project.dispatched(json!({"action": action, "path": MAIN}));
        assert!(done.is_error, "{:?}", done.output);
        assert_eq!(project.files(), [MAIN]);
    }

    #[test_case("file_read", MAIN ; "a_file_read_deny_on_the_main_file")]
    #[test_case("file_read", CHAPTER ; "a_file_read_deny_on_a_file_it_includes")]
    #[test_case("file_write", PDF ; "a_file_write_deny_on_the_output")]
    fn file_tool_denials_hold_typst_too(tool: &str, scope: &str) {
        let project = Project::under(
            INCLUDES_CHAPTER,
            vec![PermissionRule {
                tool: ToolKey::native(tool),
                scope: Some(scope.to_owned()),
                effect: Effect::Deny,
            }],
        );
        fs::write(project.root.join(CHAPTER), CHAPTER_TEXT).unwrap();
        let done = project.dispatched(json!({"action": "compile", "path": MAIN}));
        assert!(done.is_error, "{:?}", done.output);
        assert!(!project.root.join(PDF).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_read_through_a_link_asks_as_the_file_it_leads_to() {
        let project = Project::under(READS_NOTES, deny(SECRET));
        fs::write(project.root.join(SECRET), CHAPTER_TEXT).unwrap();
        std::os::unix::fs::symlink(project.root.join(SECRET), project.root.join(NOTES)).unwrap();
        let error = project
            .call(json!({"action": "check", "path": MAIN}))
            .unwrap_err();
        refused_as(error, ToolFailure::Denied, READ_REFUSED);
    }

    #[test]
    fn pages_cannot_replace_the_main_file() {
        let project = Project::new(TWO_PAGES);
        fs::write(project.root.join(PAGE_MAIN), ONE_PAGE).unwrap();
        let error = project
            .call(json!({"action": "compile", "path": PAGE_MAIN, "format": "svg", "out": "page-{p}.typ"}))
            .unwrap_err();
        assert_eq!(error.message, SOURCE_AS_OUTPUT);
        assert_eq!(
            fs::read_to_string(project.root.join(PAGE_MAIN)).unwrap(),
            ONE_PAGE
        );
    }

    #[test]
    fn pages_cannot_replace_a_file_the_document_reads() {
        let project = Project::new(READS_DATA);
        fs::write(project.root.join(DATA), CHAPTER_TEXT).unwrap();
        let error = project
            .call(
                json!({"action": "compile", "path": MAIN, "format": "svg", "out": "data-{p}.txt"}),
            )
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTPUT_IS_INPUT);
        assert_eq!(
            fs::read_to_string(project.root.join(DATA)).unwrap(),
            CHAPTER_TEXT
        );
    }

    #[cfg(unix)]
    #[test]
    fn two_pages_cannot_go_to_one_file() {
        let project = Project::new(TWO_PAGES);
        fs::create_dir(project.root.join("pages")).unwrap();
        fs::write(project.root.join("pages/2.svg"), CHAPTER_TEXT).unwrap();
        std::os::unix::fs::symlink("2.svg", project.root.join("pages/1.svg")).unwrap();
        let error = project
            .call(
                json!({"action": "compile", "path": MAIN, "format": "svg", "out": "pages/{p}.svg"}),
            )
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTPUTS_COLLIDE);
        assert_eq!(
            fs::read_to_string(project.root.join("pages/2.svg")).unwrap(),
            CHAPTER_TEXT
        );
    }

    #[test]
    fn pages_ask_to_write_the_files_they_name() {
        let project = Project::under(TWO_PAGES, deny("report-2.svg"));
        let error = project
            .call(json!({"action": "compile", "path": MAIN, "format": "svg"}))
            .unwrap_err();
        refused_as(error, ToolFailure::Denied, WRITE_REFUSED);
        assert_eq!(project.files(), [MAIN]);
    }

    #[test]
    fn a_write_that_fails_names_the_pages_written_before_it() {
        let project = Project::new(TWO_PAGES);
        fs::write(project.root.join("2"), CHAPTER_TEXT).unwrap();
        let error = project
            .call(
                json!({"action": "compile", "path": MAIN, "format": "svg", "out": "{p}/page.svg"}),
            )
            .unwrap_err();
        refused_as(
            error,
            ToolFailure::Other,
            &format!("{WRITTEN_BEFORE} 1/page.svg."),
        );
        assert!(project.root.join("1/page.svg").is_file());
    }

    #[test]
    fn a_read_only_session_downloads_no_package() {
        let mut project = Project::new(IMPORTS_MISSING);
        project.ctx.mode = AgentMode::ReadOnly;
        let (output, value) = project
            .call(json!({"action": "check", "path": MAIN}))
            .unwrap();
        assert!(output.errors > 0, "{}", output.text);
        let hints = value[ERRORS_FIELD].to_string();
        assert!(
            hints.contains(&format!("{MISSING_PACKAGE} {NO_DOWNLOADS}")),
            "{hints}"
        );
    }

    type Called = Result<(TypstOutput, Value), ToolError>;

    /// Runs `input`, fetching packages through `download` and giving every prompt `answer`, and
    /// gives the URLs each prompt named with what the call gave.
    async fn answering(
        project: &Project,
        events: &Receiver<Envelope>,
        input: Value,
        answer: PermissionAnswer,
        download: Download,
    ) -> (Vec<Vec<String>>, Called) {
        let call = TypstCall::parse(&input).unwrap();
        let ctx = project.ctx.clone();
        let mut running = smol::spawn(async move { call.run(&ctx, download).await });
        let mut asked = Vec::new();
        loop {
            let prompt = future::or(
                async {
                    loop {
                        if let AgentEvent::PermissionRequest(request) =
                            events.recv_async().await.unwrap().event
                        {
                            return Ok(request);
                        }
                    }
                },
                async { Err(Box::new((&mut running).await)) },
            )
            .await;
            match prompt {
                Ok(request) => {
                    assert!(project.ctx.permissions.answer(&request.id, answer.clone()));
                    asked.push(request.scopes);
                }
                Err(called) => return (asked, *called),
            }
        }
    }

    /// A package source for the tests that needs no network: `<prefix>-outer` imports
    /// `<prefix>-inner` of the same version, which imports nothing.
    fn fake_download(package: &PackageId, dirs: &PackageDirs) -> Result<(), DownloadError> {
        let (name, version) = (package.0.name.as_str(), package.0.version.to_string());
        let library = match name.strip_suffix(OUTER_SUFFIX) {
            Some(prefix) => format!(
                "#import \"@{UNIVERSE_NAMESPACE}/{prefix}{INNER_SUFFIX}:{version}\": inner\n#let outer = inner"
            ),
            None => "#let inner = [Inner]".to_owned(),
        };
        let folder = dirs
            .cache
            .join(UNIVERSE_NAMESPACE)
            .join(name)
            .join(&version);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join(MANIFEST),
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nentrypoint = \"{LIBRARY}\"\n"),
        )
        .unwrap();
        fs::write(folder.join(LIBRARY), library).unwrap();
        Ok(())
    }

    /// The outer and inner packages of [`fake_download`] under `prefix`, which each test names
    /// on its own, since the tests of one run share the package cache.
    fn fake_packages(prefix: &str) -> [PackageId; 2] {
        [OUTER_SUFFIX, INNER_SUFFIX].map(|suffix| {
            format!("@{UNIVERSE_NAMESPACE}/{prefix}{suffix}:{FAKE_VERSION}")
                .parse()
                .unwrap()
        })
    }

    /// A project whose main file uses the outer package of `packages`, prompting under `rules`.
    fn using_outer(
        packages: &[PackageId; 2],
        rules: Vec<PermissionRule>,
    ) -> (Project, Receiver<Envelope>) {
        Project::asking(
            &format!("#import \"{}\": outer\n#outer", packages[0]),
            rules,
        )
    }

    fn cached(package: &PackageId) -> bool {
        engine::package_dirs()
            .unwrap()
            .find(&package.0)
            .unwrap()
            .is_some()
    }

    #[test]
    fn allowing_a_package_allows_the_packages_it_imports_in_the_same_call() {
        let packages = fake_packages("caudra-test-one-prompt");
        let (project, events) = using_outer(&packages, Vec::new());
        let input = json!({"action": "check", "path": MAIN});
        let (asked, called) = smol::block_on(answering(
            &project,
            &events,
            input,
            PermissionAnswer::AllowOnce,
            fake_download,
        ));
        assert_eq!(asked, [[archive_url(&packages[0])]]);
        let (output, value) = called.unwrap();
        let named = packages.map(|package| package.to_string());
        assert_eq!(value[ERRORS_FIELD], json!([]));
        assert_eq!(value[DOWNLOADED_FIELD], json!(named));
        assert!(
            output
                .text
                .ends_with(&format!("{DOWNLOADED} {}.", named.join(", "))),
            "{}",
            output.text
        );
    }

    #[test]
    fn a_denied_download_stops_the_call() {
        let packages = fake_packages("caudra-test-denied");
        let (project, events) = using_outer(&packages, Vec::new());
        let input = json!({"action": "check", "path": MAIN});
        let (asked, called) = smol::block_on(answering(
            &project,
            &events,
            input,
            PermissionAnswer::Deny,
            fake_download,
        ));
        assert_eq!(asked, [[archive_url(&packages[0])]]);
        refused_as(called.unwrap_err(), ToolFailure::Denied, DOWNLOAD_REFUSED);
        assert!(!packages.iter().any(cached));
    }

    /// A rule on an imported package's archive still holds once the user allowed the package
    /// importing it: a deny refuses the call without asking, and an ask asks.
    #[test_case(Effect::Deny, "caudra-test-deny-rule", false ; "denied")]
    #[test_case(Effect::Ask, "caudra-test-ask-rule", true ; "asked_about")]
    fn a_rule_on_an_imported_package_still_holds(effect: Effect, prefix: &str, asks: bool) {
        let packages = fake_packages(prefix);
        let (project, events) = using_outer(&packages, rule(&archive_url(&packages[1]), effect));
        let input = json!({"action": "check", "path": MAIN});
        let (asked, called) = smol::block_on(answering(
            &project,
            &events,
            input,
            PermissionAnswer::AllowOnce,
            fake_download,
        ));
        let prompts: Vec<&PackageId> = match asks {
            true => packages.iter().collect(),
            false => vec![&packages[0]],
        };
        let expected: Vec<Vec<String>> = prompts
            .into_iter()
            .map(|package| vec![archive_url(package)])
            .collect();
        assert_eq!(asked, expected);
        match asks {
            true => assert_eq!(called.unwrap().1[ERRORS_FIELD], json!([])),
            false => {
                refused_as(called.unwrap_err(), ToolFailure::Denied, DOWNLOAD_REFUSED);
                assert!(!cached(&packages[1]));
            }
        }
    }

    /// The user stops sharing a project with the agent's space while the call asks for a package.
    #[test_case("caudra-test-closed-main", |shared| json!({"action": "check", "path": shared.join(MAIN)}) ; "the_document")]
    #[test_case("caudra-test-closed-out", |shared| json!({"action": "compile", "path": MAIN, "out": shared.join(PDF)}) ; "the_output")]
    fn a_file_that_closes_during_the_call_is_left_alone(prefix: &str, input: fn(&Path) -> Value) {
        let spaces = Fixture::new(DecidedBy::Operator);
        let item = spaces.project.to_string();
        spaces.share(ItemKind::Project, &item, Some(Access::Use));
        let (mut project, events) = using_outer(&fake_packages(prefix), Vec::new());
        project.enter(spaces.context(spaces.other));
        fs::copy(project.root.join(MAIN), spaces.cwd.join(MAIN)).unwrap();
        let call = TypstCall::parse(&input(&spaces.cwd)).unwrap();
        let ctx = project.ctx.clone();
        let running = smol::spawn(async move { call.run(&ctx, fake_download).await });
        let request = loop {
            if let AgentEvent::PermissionRequest(request) = events.recv().unwrap().event {
                break request;
            }
        };
        spaces.share(ItemKind::Project, &item, None);
        let permissions = &project.ctx.permissions;
        assert!(permissions.answer(&request.id, PermissionAnswer::AllowOnce));
        let error = smol::block_on(running).unwrap_err();
        assert_eq!(error.failure, ToolFailure::Denied, "{}", error.message);
        assert!(!spaces.cwd.join(PDF).exists());
    }

    /// A document that imports two missing packages itself asks for each, though the user
    /// allowed the first: only the packages a downloaded package imports come without asking.
    #[test]
    fn a_package_the_document_imports_itself_asks_though_another_was_allowed() {
        let [_, first] = fake_packages("caudra-test-direct-first");
        let [_, second] = fake_packages("caudra-test-direct-second");
        let (project, events) = Project::asking(
            &format!(
                "#import \"{first}\": inner\n#import \"{second}\": inner as other\n#inner #other"
            ),
            Vec::new(),
        );
        let input = json!({"action": "check", "path": MAIN});
        let (asked, called) = smol::block_on(answering(
            &project,
            &events,
            input,
            PermissionAnswer::AllowOnce,
            fake_download,
        ));
        assert_eq!(asked, [[archive_url(&first)], [archive_url(&second)]]);
        assert_eq!(called.unwrap().1[ERRORS_FIELD], json!([]));
    }

    /// The test binary's own package cache, which nextest makes anew for each run, starts without
    /// the packages. The first call asks once, to download CeTZ, also downloads the package CeTZ
    /// imports, and runs CeTZ's wasm plugin. A second call finds both cached and asks nothing.
    #[test]
    #[ignore = "downloads @preview/cetz:0.5.3 from Typst Universe"]
    fn a_universe_package_downloads_once_allowed_and_later_calls_ask_nothing() {
        let (project, events) = Project::asking(&package_block(), Vec::new());
        let [cetz, oxifmt]: [PackageId; 2] = [CETZ, OXIFMT].map(|package| package.parse().unwrap());
        for package in [&cetz, &oxifmt] {
            assert!(!cached(package), "{CACHED_BEFORE}");
        }
        let input = json!({"action": "compile", "path": MAIN});
        let allowing = |input| {
            answering(
                &project,
                &events,
                input,
                PermissionAnswer::AllowOnce,
                packages::download,
            )
        };
        smol::block_on(async {
            let (asked, called) = allowing(input.clone()).await;
            assert_eq!(asked, [[archive_url(&cetz)]]);
            assert_eq!(
                called.unwrap().1,
                json!({"out": PDF, "pages": 1, "errors": [], "warnings": [], "downloaded": [CETZ, OXIFMT]})
            );
            for package in [&cetz, &oxifmt] {
                assert!(cached(package), "{package}");
            }
            fs::remove_file(project.root.join(PDF)).unwrap();
            let (asked, called) = allowing(input).await;
            assert!(asked.is_empty(), "{ASKED_AGAIN}: {asked:?}");
            assert_eq!(called.unwrap().1[ERRORS_FIELD], json!([]));
            assert!(
                fs::read(project.root.join(PDF))
                    .unwrap()
                    .starts_with(PDF_MAGIC)
            );
        });
    }

    #[test]
    fn an_error_in_an_included_file_traces_back_to_the_main_file() {
        let project = Project::new(CALLS_CHAPTER);
        fs::write(project.root.join(CHAPTER), CHAPTER_ERROR).unwrap();
        let (output, value) = project
            .call(json!({"action": "check", "path": MAIN}))
            .unwrap();
        let error = &value[ERRORS_FIELD][0];
        assert_eq!(error["file"], CHAPTER);
        assert!(
            error["trace"]
                .as_array()
                .unwrap()
                .contains(&json!(CHAPTER_CALL)),
            "{error}"
        );
        assert!(output.text.contains(CHAPTER_CALL), "{}", output.text);
    }

    #[test]
    fn a_preview_renders_only_the_pages_it_shows() {
        let project = Project::new(&format!(
            "#for _ in range({}) {{ pagebreak() }}",
            MANY_PAGES - 1
        ));
        let (output, value) = project
            .call(json!({"action": "preview", "path": MAIN, "pages": format!("1-{MANY_PAGES}")}))
            .unwrap();
        assert_eq!(output.pages, MANY_PAGES);
        assert_eq!(
            value[SHOWN_FIELD],
            json!((1..=MAX_PREVIEW_PAGES).collect::<Vec<_>>())
        );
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

    const LETTER: &str = "letter";
    const NEW_LETTER: &str = "letters/okafor.typ";
    const PROJECT_TEMPLATE: &str = ".caudra/typst-templates/letter";
    const PROJECT_TEMPLATE_MAIN: &str = ".caudra/typst-templates/letter/template/main.typ";
    const PROJECT_MANIFEST: &str = ".caudra/typst-templates/letter/typst.toml";
    const OWN_MANIFEST: &str = "[package]\nname = \"letter\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\ndescription = \"our letter\"\n\n[template]\npath = \"template\"\nentrypoint = \"main.typ\"\n";
    const OWN_LETTER: &str = "= Our letter\n";

    fn templates_by_name(value: &Value) -> BTreeMap<String, (String, String)> {
        value[TEMPLATES_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .map(|template| {
                (
                    template["name"].as_str().unwrap().to_owned(),
                    (
                        template["source"].as_str().unwrap().to_owned(),
                        template["description"].as_str().unwrap().to_owned(),
                    ),
                )
            })
            .collect()
    }

    #[test]
    fn templates_lists_the_builtin_ones_and_a_project_one_replaces_its_namesake() {
        let project = Project::new(TWO_PAGES);
        let builtin = project.call(json!({"action": "templates"})).unwrap().1;
        assert_eq!(templates_by_name(&builtin)[LETTER].0, "builtin");

        with_project_letter(&project);
        let (output, value) = project.call(json!({"action": "templates"})).unwrap();
        let listed = templates_by_name(&value);
        assert_eq!(
            listed[LETTER],
            ("project".to_owned(), "our letter".to_owned())
        );
        assert_eq!(listed["cv"].0, "builtin");
        assert_eq!(output.templates.len(), listed.len());
        assert_eq!(output.annotation(), format!("{} templates", listed.len()));
    }

    #[test]
    fn templates_asks_nothing_in_the_project() {
        let project = Project::new(TWO_PAGES);
        let done = project.dispatched(json!({"action": "templates"}));
        assert!(!done.is_error, "{:?}", done.output);
    }

    #[test]
    fn new_starts_a_document_from_a_template() {
        let project = Project::new(TWO_PAGES);
        let (output, value) = project
            .call(json!({"action": "new", "path": NEW_LETTER, "template": LETTER}))
            .unwrap();
        assert_eq!(value, json!({"files": [NEW_LETTER], "main": NEW_LETTER}));
        assert_eq!(
            output.written,
            [project.root.join(NEW_LETTER).display().to_string()]
        );
        let (checked, _) = project
            .call(json!({"action": "check", "path": NEW_LETTER}))
            .unwrap();
        assert_eq!(
            (checked.errors, checked.warnings),
            (0, 0),
            "{}",
            checked.text
        );
    }

    #[test]
    fn new_never_replaces_a_file() {
        let project = Project::new(TWO_PAGES);
        let error = project
            .call(json!({"action": "new", "path": MAIN, "template": LETTER}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, EXISTS);
        assert_eq!(
            fs::read_to_string(project.root.join(MAIN)).unwrap(),
            TWO_PAGES
        );
    }

    #[test_case("../outside.typ" ; "a_parent_folder")]
    #[test_case("/tmp/outside.typ" ; "an_absolute_path")]
    fn new_refuses_a_path_outside_the_project(path: &str) {
        let project = Project::new(TWO_PAGES);
        let error = project
            .call(json!({"action": "new", "path": path, "template": LETTER}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, NOT_IN_PROJECT);
        assert_eq!(project.files(), [MAIN]);
    }

    #[test]
    fn new_asks_to_write_each_file_it_creates() {
        let project = Project::under(TWO_PAGES, deny(NEW_LETTER));
        let done =
            project.dispatched(json!({"action": "new", "path": NEW_LETTER, "template": LETTER}));
        assert!(done.is_error, "{:?}", done.output);
        assert_eq!(project.files(), [MAIN]);
    }

    /// A project's own letter template, its starting file at [`PROJECT_TEMPLATE_MAIN`].
    fn with_project_letter(project: &Project) {
        let folder = project.root.join(PROJECT_TEMPLATE);
        fs::create_dir_all(folder.join("template")).unwrap();
        fs::write(folder.join(MANIFEST), OWN_MANIFEST).unwrap();
        fs::write(folder.join("template/main.typ"), OWN_LETTER).unwrap();
    }

    #[test]
    fn new_asks_to_read_a_project_templates_files() {
        let project = Project::under(TWO_PAGES, deny(PROJECT_TEMPLATE_MAIN));
        with_project_letter(&project);
        let done =
            project.dispatched(json!({"action": "new", "path": NEW_LETTER, "template": LETTER}));
        assert!(done.is_error, "{:?}", done.output);
        assert!(!project.root.join(NEW_LETTER).exists());
    }

    #[test]
    fn templates_leaves_out_one_whose_manifest_a_rule_denies() {
        let project = Project::under(TWO_PAGES, deny(PROJECT_MANIFEST));
        with_project_letter(&project);
        let (_, value) = project.call(json!({"action": "templates"})).unwrap();
        assert!(!templates_by_name(&value).contains_key(LETTER), "{value}");
        let skipped = value[SKIPPED_FIELD].to_string();
        assert!(skipped.contains(MANIFEST_WITHHELD), "{skipped}");
        let error = project
            .call(json!({"action": "new", "path": NEW_LETTER, "template": LETTER}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, MANIFEST_WITHHELD);
    }

    #[cfg(unix)]
    #[test]
    fn a_page_that_leads_outside_the_folder_out_names_is_refused() {
        let project = Project::new(TWO_PAGES);
        let elsewhere = project.root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir(project.root.join("pages")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, project.root.join("pages/1")).unwrap();
        let error = project
            .call(json!({"action": "compile", "path": MAIN, "format": "svg", "out": "pages/{p}/page.svg"}))
            .unwrap_err();
        refused_as(error, ToolFailure::InvalidInput, OUTPUT_OUTSIDE_FOLDER);
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn an_output_whose_folder_became_a_link_is_not_written() {
        let project = Project::new(TWO_PAGES);
        let elsewhere = project.root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, project.root.join("out")).unwrap();
        let error = write(&project.root.join("out").join(PDF), PDF_MAGIC).unwrap_err();
        refused_as(error, ToolFailure::Other, OUTPUT_MOVED);
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn new_needs_a_template() {
        let refused = TypstCall::parse(&json!({"action": "new", "path": NEW_LETTER}))
            .err()
            .unwrap();
        assert!(refused.to_string().contains(TEMPLATE_REQUIRED), "{refused}");
    }

    #[test]
    fn an_unknown_pdf_standard_is_refused() {
        assert!(pdf_standards("pdf/z-9").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_write_through_a_folder_that_became_a_link_makes_nothing_where_it_leads() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let elsewhere = root.join(OUTSIDE_FOLDER);
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(OUT_FOLDER)).unwrap();

        let error =
            write(&root.join(OUT_FOLDER).join(SUB_FOLDER).join(PDF), PDF_MAGIC).unwrap_err();

        assert!(error.message.contains(OUTPUT_MOVED), "{}", error.message);
        assert!(!elsewhere.join(SUB_FOLDER).exists());
    }
}
