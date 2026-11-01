//! `image_generate`: produce a raster image and write it to disk.
//!
//! Runs on the image model picked on the Images page of `/model`, else
//! `[images] model`, else the first backend signed in. The tool name and
//! schema are backend-neutral, so a backend can be added or switched without
//! breaking a model-facing contract or existing permission rules.
//!
//! The result is the saved path, not the pixels: a generated image costs vision
//! tokens on every later turn it stays in history, so the model pays that only
//! when it explicitly calls `view_image`.

use std::borrow::Cow;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use async_lock::Mutex;
use caudra_config::images::ImageSpec;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::images::{
    GeneratedImage, ImageCost, ImageEndpoint, ImageModel, ImageRequest, ImageSize, ImageUsage,
    generate, image_cost, image_entry, resolve_backend, select,
};
use caudra_providers::{ImageMediaType, ImageSource, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::media::MediaStore;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_workspace::{
    Mutation, MutationCondition, MutationKind, MutationRequest, OperationState, ResourceId,
    ResourceRevision, WorkspacePath, WorkspaceSession, WriteContent,
};
use image::ImageFormat;
use serde_json::Value;

use crate::permissions::{PermissionAuthorityProfile, PermissionResourceAccess, PermissionRisk};
use crate::tools::image_bytes::{
    RemoteImageResource, prepare, read_remote, remote_permission_resource, resolve_remote,
    unresolved_remote_permission_resource,
};
use crate::tools::json_repair::ToolSpend;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent, PermissionScopes,
    PlanModeAccess, Tool, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{
    BoxFuture, DescriptionContext, ToolAudience, ToolContext, relative_path, relative_path_in,
    resolve_path_in,
};
use crate::types::{ImageProvenance, ToolInput, ToolOutput};

pub const DESCRIPTION: &str = "Generate a raster image from a text prompt and save it as a PNG. Use for AI-created bitmap visuals: illustrations, textures, sprites, photos, and mockups. Runs on the image model the user picked, and a call can cost money.

- Do not use when the asset is better authored directly as SVG, HTML/CSS, or canvas, or when extending an existing icon or logo system.
- Returns the saved path only. Call `view_image` on it when you need to see the result.
- One image per call. For several distinct assets, call once per asset.
- Reference images are passed with `images` and are described in prompt order; label their roles in `prompt`, e.g. \"Image 1: style reference\".
- Each model rounds `size` and `aspect_ratio` to what it supports; the result names any setting it ignored.
- Never overwrites: local outputs are versioned; remote output conflicts require a newly authorized path.";

const MAX_VERSION: u32 = 999;
const REMOTE_OUTPUT_CONFLICT: &str =
    "remote output already exists; choose and authorize a different path";
const CONFLICT_CODE: &str = "conflict";
const PNG_EXTENSION: &str = "png";
const SAVED: &str = "Generated image saved to";
const VIEW_HINT: &str = "Call view_image on it to see the result.";
const IGNORED: &str = "Not honoured:";
const UNROUNDED: u32 = 1;
/// A prompt is prose, and the model writes it with the emphasis and the
/// backticks prose is written with.
const PROMPT_LANGUAGE: &str = "markdown";

static PROMPT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Description of the image to generate.",
};
static OUT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Output file path, relative to the project directory unless absolute. Written as a PNG.",
};
static QUALITY_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "One of the model's quality levels, such as low, medium or high. Leave it out for the model's default.",
};
static SIZE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "`auto`, exact `WIDTHxHEIGHT` pixels, or a resolution tier: `1K`, `2K` or `4K`.",
};
static ASPECT_RATIO_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Aspect ratio as `W:H`, such as `16:9`. Combines with a tier in `size`, not with exact pixels.",
};
static SEED_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Seed for a repeatable result, on models that take one.",
};
static IMAGE_PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "",
};
static IMAGES_PARAM: ParamSchema = ParamSchema::Array {
    items: &IMAGE_PATH_PARAM,
    description: "Reference image paths, relative to the project directory unless absolute.",
};
static PROPERTIES: &[Property] = &[
    ("prompt", &PROMPT_PARAM, true, &[]),
    ("out", &OUT_PARAM, true, &["path", "file_path"]),
    ("quality", &QUALITY_PARAM, false, &[]),
    ("size", &SIZE_PARAM, false, &[]),
    ("aspect_ratio", &ASPECT_RATIO_PARAM, false, &[]),
    ("seed", &SEED_PARAM, false, &[]),
    ("images", &IMAGES_PARAM, false, &["reference_images"]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: false,
};

pub struct ImageGenerate;

impl Tool for ImageGenerate {
    fn name(&self) -> &str {
        crate::tools::IMAGE_GENERATE_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }

    fn tool_kind(&self) -> Option<&str> {
        Some("write")
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        parse_call(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
}

fn parse_call(input: &Value) -> Result<ImageGenerateCall, ParseError> {
    let input = validate(&SCHEMA, input.clone())?;
    let prompt = required_str(&input, "prompt")?.to_owned();
    let raw_out = required_str(&input, "out")?.to_owned();
    let optional = |key| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let size =
        ImageSize::parse(optional("size"), optional("aspect_ratio")).map_err(ParseError::custom)?;

    let raw_references = match input.get("images").and_then(Value::as_array) {
        Some(paths) => paths
            .iter()
            .map(|path| {
                path.as_str()
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| ParseError::custom("images entries must be strings"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };

    Ok(ImageGenerateCall {
        prompt,
        raw_out,
        quality: optional("quality").map(ToOwned::to_owned),
        size,
        seed: input.get("seed").and_then(Value::as_u64),
        raw_references,
        local: OnceLock::new(),
        remote: Mutex::new(None),
    })
}

fn required_str<'a>(input: &'a Value, key: &str) -> Result<&'a str, ParseError> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ParseError::custom(format!("{key} is required")))
}

struct ImageGenerateCall {
    prompt: String,
    raw_out: String,
    quality: Option<String>,
    size: ImageSize,
    seed: Option<u64>,
    raw_references: Vec<String>,
    /// Resolved against the session's directory once a context names it, so
    /// the permission scope, the path locks, and the write agree on one file.
    local: OnceLock<LocalPaths>,
    remote: Mutex<Option<RemoteGeneratePlan>>,
}

struct LocalPaths {
    out: String,
    references: Vec<String>,
}

#[derive(Clone)]
struct RemoteGeneratePlan {
    out: WorkspacePath,
    references: Vec<RemoteImageResource>,
}

impl ToolInvocation for ImageGenerateCall {
    fn start_header(&self) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(relative_path(&self.raw_out)))
    }

    /// The same value the stream drew, so the prompt the reader was watching
    /// does not move when the call starts. It stays for the whole generation,
    /// which is the long part, and the header's parentheses stay free of a
    /// payload no row could hold.
    fn start_input(&self) -> Option<ToolInput> {
        Some(ToolInput::Code {
            language: PROMPT_LANGUAGE.to_owned(),
            code: self.prompt.clone(),
        })
    }

    fn mutation_targets(&self, ctx: &ToolContext) -> Vec<PathBuf> {
        self.local_targets(ctx, |local| vec![PathBuf::from(&local.out)])
    }

    fn read_targets(&self, ctx: &ToolContext) -> Vec<PathBuf> {
        self.local_targets(ctx, |local| {
            local.references.iter().map(PathBuf::from).collect()
        })
    }

    fn plan_mode_access(&self) -> PlanModeAccess {
        PlanModeAccess::Refused
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(
            self.local
                .get()
                .map(|local| PermissionScopes::single(local.out.clone())),
        ))
    }

    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            let Some(session) = ctx.workspace_session.as_ref() else {
                self.local(ctx)?;
                return Ok(None);
            };
            let plan = self.resolve_remote_plan(session).await?;
            let intent = remote_generate_intent(session, &plan);
            *self.remote.lock().await = Some(plan);
            Ok(Some(intent))
        })
    }

    fn remote_workspace_effect(&self, ctx: &ToolContext) -> bool {
        ctx.workspace_session.is_some()
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            match self.run(ctx).await {
                Ok((output, Some(path))) => ToolExecResult::from(Ok(output))
                    .with_written_path(Some(path))
                    .with_remote_written_paths(),
                Ok((output, None)) => ToolExecResult::from(Ok(output)),
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl ImageGenerateCall {
    fn local(&self, ctx: &ToolContext) -> Result<&LocalPaths, ToolError> {
        if let Some(local) = self.local.get() {
            return Ok(local);
        }
        let cwd = ctx.permissions.project_cwd();
        let resolve = |path: &str| {
            resolve_path_in(path, &cwd)
                .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))
        };
        let local = LocalPaths {
            out: resolve(&self.raw_out)?,
            references: self
                .raw_references
                .iter()
                .map(|path| resolve(path))
                .collect::<Result<_, _>>()?,
        };
        Ok(self.local.get_or_init(|| local))
    }

    /// What `targets` names of the local paths: nothing in a remote session,
    /// whose files dispatch neither locks nor records.
    fn local_targets(
        &self,
        ctx: &ToolContext,
        targets: impl FnOnce(&LocalPaths) -> Vec<PathBuf>,
    ) -> Vec<PathBuf> {
        match ctx.workspace_session {
            Some(_) => Vec::new(),
            None => self.local(ctx).map(targets).unwrap_or_default(),
        }
    }

    async fn run(self, ctx: &ToolContext) -> Result<(ToolOutput, Option<String>), ToolError> {
        let configured = ctx.config.images.model.clone();
        let (spec, endpoint) = smol::unblock(move || {
            let dir = StateDir::resolve().map_err(|error| error.to_string())?;
            let selection = select(&dir, configured.as_ref(), &ProvidersConfig::load())
                .map_err(|error| error.to_string())?;
            let endpoint =
                resolve_backend(&dir, &selection.backend).map_err(|error| error.to_string())?;
            Ok::<_, String>((selection.spec, endpoint))
        })
        .await?;
        if let Some(entry) = image_entry(&spec.backend, &[&spec.model]) {
            check_request(
                &entry,
                &spec,
                self.raw_references.len(),
                self.quality.as_deref(),
            )
            .map_err(|message| ToolError::new(ToolFailure::InvalidInput, message))?;
        }

        let remote_plan = if let Some(session) = ctx.workspace_session.as_ref() {
            Some(match self.remote.lock().await.clone() {
                Some(plan) => plan,
                None => self.resolve_remote_plan(session).await?,
            })
        } else {
            None
        };
        let references = match (ctx.workspace_session.as_ref(), remote_plan.as_ref()) {
            (Some(session), Some(plan)) => {
                read_remote_references(session, &plan.references).await?
            }
            _ => {
                let paths = self.local(ctx)?.references.clone();
                smol::unblock(move || read_references(&paths)).await?
            }
        };

        let request = ImageRequest {
            prompt: &self.prompt,
            model: &spec.model,
            quality: self.quality.as_deref(),
            size: self.size,
            references: &references,
            seed: self.seed,
        };
        let mut booking = Booking::new(ctx, &endpoint, &request);
        let generated = generate(&endpoint, &request, &booking.accepted)
            .await
            .map_err(|error| error.to_string())?;
        let cost = booking.book(&generated.model, &generated.usage);
        let provenance = ImageProvenance {
            model: ImageSpec::new(&endpoint.backend, &generated.model).to_string(),
            cost,
        };
        let note = note(&provenance, &generated.warnings);
        let png = smol::unblock(move || as_png(generated)).await?;

        match (ctx.workspace_session.as_ref(), remote_plan) {
            (Some(session), Some(plan)) => {
                let saved = save_remote(session, &plan.out, png).await?;
                let path = saved.path.as_str().to_owned();
                Ok((remote_saved_output(&saved, &plan.out, &note), Some(path)))
            }
            _ => {
                let requested = self.local(ctx)?.out.clone();
                let cwd = ctx.permissions.project_cwd();
                let store = crate::media::store_for(ctx.tool_output_store.as_deref());
                smol::unblock(move || {
                    save(&requested, &cwd, &png, provenance, &note, store.as_ref())
                })
                .await
                .map(|output| (output, None))
                .map_err(ToolError::from)
            }
        }
    }

    async fn resolve_remote_plan(
        &self,
        session: &WorkspaceSession,
    ) -> Result<RemoteGeneratePlan, ToolError> {
        let out = WorkspacePath::new(self.raw_out.clone()).map_err(|error| {
            ToolError::new(
                ToolFailure::InvalidInput,
                format!("invalid remote output path: {error}"),
            )
        })?;
        let mut references = Vec::with_capacity(self.raw_references.len());
        for raw in &self.raw_references {
            let path = WorkspacePath::new(raw.clone()).map_err(|error| {
                ToolError::new(
                    ToolFailure::InvalidInput,
                    format!("invalid remote reference path: {error}"),
                )
            })?;
            references.push(resolve_remote(session, &path).await?);
        }
        Ok(RemoteGeneratePlan { out, references })
    }
}

/// Refuses what the model file says the model cannot take, before anything
/// is sent or billed.
fn check_request(
    entry: &ImageModel,
    spec: &ImageSpec,
    references: usize,
    quality: Option<&str>,
) -> Result<(), String> {
    let max_references = entry.max_references as usize;
    if references > max_references {
        return Err(match max_references {
            0 => format!("{spec} takes no reference images"),
            max => format!("{spec} takes at most {max} reference images, not {references}"),
        });
    }
    match quality {
        Some(quality)
            if !entry.qualities.is_empty() && !entry.qualities.iter().any(|q| q == quality) =>
        {
            Err(format!(
                "{spec} has no quality `{quality}`; use one of {}",
                entry.qualities.join(", ")
            ))
        }
        _ => Ok(()),
    }
}

/// Books a generation the backend accepted, once: what it used when it
/// finished, else an estimate when it failed or was dropped after that.
struct Booking<'a> {
    ctx: &'a ToolContext,
    endpoint: &'a ImageEndpoint,
    model: &'a str,
    quality: Option<&'a str>,
    estimate: ImageUsage,
    accepted: AtomicBool,
    booked: bool,
}

impl<'a> Booking<'a> {
    fn new(ctx: &'a ToolContext, endpoint: &'a ImageEndpoint, request: &ImageRequest<'a>) -> Self {
        let output_pixels = request
            .size
            .dimensions(UNROUNDED)
            .map_or(0, |(width, height)| u64::from(width) * u64::from(height));
        Self {
            ctx,
            endpoint,
            model: request.model,
            quality: request.quality,
            estimate: ImageUsage {
                images: 1,
                output_pixels,
                input_images: u32::try_from(request.references.len()).unwrap_or(u32::MAX),
                ..ImageUsage::default()
            },
            accepted: AtomicBool::new(false),
            booked: false,
        }
    }

    fn book(&mut self, answered: &str, usage: &ImageUsage) -> ImageCost {
        self.booked = true;
        let cost = image_cost(
            &self.endpoint.backend,
            &[answered, self.model],
            self.quality,
            usage,
            self.endpoint.billing,
        );
        self.ctx.json_repair.record_spend(ToolSpend {
            usage: TokenUsage {
                input: usage
                    .text_input_tokens
                    .saturating_add(usage.image_input_tokens),
                output: usage.output_tokens,
                ..TokenUsage::default()
            },
            cost: cost.usd(),
            billing: self.endpoint.billing,
            provider: self.endpoint.backend.clone(),
            model: answered.to_owned(),
            purpose: LedgerPurpose::Image,
        });
        cost
    }
}

impl Drop for Booking<'_> {
    fn drop(&mut self) {
        if !self.booked && self.accepted.load(Ordering::Acquire) {
            let estimate = std::mem::take(&mut self.estimate);
            self.book(self.model, &estimate);
        }
    }
}

/// The saved note's tail: which model drew it, its cost, and what it ignored.
fn note(provenance: &ImageProvenance, warnings: &[String]) -> String {
    let mut note = format!("Drawn by {}.", provenance.header());
    if !warnings.is_empty() {
        note.push_str(&format!(" {IGNORED} {}.", warnings.join("; ")));
    }
    note
}

/// The file is always a PNG, whatever the backend returned.
fn as_png(generated: GeneratedImage) -> Result<Vec<u8>, String> {
    if generated.media_type == ImageMediaType::Png {
        return Ok(generated.bytes);
    }
    let decoded = image::load_from_memory(&generated.bytes)
        .map_err(|error| format!("cannot read the generated image: {error}"))?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|error| format!("cannot convert the generated image to PNG: {error}"))?;
    Ok(png)
}

fn read_references(paths: &[String]) -> Result<Vec<ImageSource>, ToolError> {
    paths
        .iter()
        .map(|path| prepare(path).map(|image| image.source))
        .collect()
}

async fn read_remote_references(
    session: &WorkspaceSession,
    resources: &[RemoteImageResource],
) -> Result<Vec<ImageSource>, ToolError> {
    let mut references = Vec::with_capacity(resources.len());
    for resource in resources {
        references.push(read_remote(session, resource).await?.source);
    }
    Ok(references)
}

fn remote_generate_intent(
    session: &WorkspaceSession,
    plan: &RemoteGeneratePlan,
) -> PermissionIntent {
    let mut resources = Vec::with_capacity(plan.references.len() + 1);
    resources.push(unresolved_remote_permission_resource(
        session,
        &plan.out,
        PermissionResourceAccess::Write,
    ));
    resources.extend(plan.references.iter().map(|reference| {
        remote_permission_resource(
            session,
            &reference.scope,
            &reference.path,
            PermissionResourceAccess::Read,
            false,
        )
    }));
    PermissionIntent::new(
        PermissionScopes::single(format!("generate remote image {}", plan.out)),
        resources,
        PermissionRisk::High,
    )
    .with_authority(PermissionAuthorityProfile::RemoteResource)
}

#[derive(Debug)]
struct RemoteSavedImage {
    path: WorkspacePath,
    resource_id: ResourceId,
    revision: ResourceRevision,
    versioned: bool,
}

async fn save_remote(
    session: &WorkspaceSession,
    requested: &WorkspacePath,
    bytes: Vec<u8>,
) -> Result<RemoteSavedImage, String> {
    let service = session
        .workspace()
        .services()
        .mutation
        .as_ref()
        .ok_or_else(|| "remote image writes are unavailable".to_owned())?;
    {
        let candidate = requested.clone();
        let request = MutationRequest {
            mutations: vec![Mutation::Write {
                path: candidate.clone(),
                content: WriteContent::Bytes(bytes.clone()),
                condition: MutationCondition::MustNotExist,
            }],
        };
        let status = match service
            .execute(session.binding(), session.cursor(), &request)
            .await
        {
            Ok(status) => status,
            Err(caudra_workspace::WorkspaceError::Conflict) => {
                return Err(REMOTE_OUTPUT_CONFLICT.into());
            }
            Err(error) => return Err(format!("cannot write remote image {candidate}: {error}")),
        };
        let result = match status.state {
            OperationState::Completed { result, .. } => result,
            OperationState::Failed {
                error,
                side_effects_possible: false,
            } if error.code.as_str() == CONFLICT_CODE => return Err(REMOTE_OUTPUT_CONFLICT.into()),
            OperationState::Failed { error, .. } => {
                return Err(format!(
                    "remote image write failed (code {})",
                    error.code.as_str()
                ));
            }
            OperationState::Cancelled { .. } => {
                return Err("remote image write was cancelled".to_owned());
            }
            OperationState::Indeterminate { .. } => {
                return Err("remote image write outcome is indeterminate".to_owned());
            }
            OperationState::NeverSeen
            | OperationState::Prepared
            | OperationState::Running
            | OperationState::Forgotten => {
                return Err("remote image write did not reach a durable terminal state".to_owned());
            }
        };
        if !result.committed
            || result.rolled_back
            || result.results.len() != 1
            || result.results[0].kind != MutationKind::Create
            || result.results[0].path != candidate
            || result.results[0].destination.is_some()
        {
            return Err("remote image write returned an invalid mutation result".to_owned());
        }
        let mutation_revision = result.results[0]
            .revision
            .as_ref()
            .ok_or_else(|| "remote image write returned no revision".to_owned())?;
        let resource = resolve_remote(session, &candidate)
            .await
            .map_err(|error| error.message)?;
        if &resource.revision != mutation_revision || resource.size_bytes != bytes.len() as u64 {
            return Err("remote image write could not be verified".to_owned());
        }
        Ok(RemoteSavedImage {
            path: resource.path,
            resource_id: resource.resource_id,
            revision: resource.revision,
            versioned: false,
        })
    }
}

fn remote_saved_output(
    saved: &RemoteSavedImage,
    requested: &WorkspacePath,
    note: &str,
) -> ToolOutput {
    let mut message = format!(
        "{SAVED} {} (resource {}, revision {}). {note} {VIEW_HINT}",
        saved.path,
        saved.resource_id.as_str(),
        saved.revision.as_str()
    );
    if saved.versioned {
        message.push_str(&format!(
            " The requested path {requested} already existed, so the new image was versioned rather than overwriting it."
        ));
    }
    ToolOutput::Plain(message.into())
}

/// The message names the file relative to `cwd`, the session's directory, so
/// the model can hand it to `view_image`, which resolves against the same one.
fn save(
    requested: &str,
    cwd: &Path,
    bytes: &[u8],
    provenance: ImageProvenance,
    note: &str,
    store: Option<&MediaStore>,
) -> Result<ToolOutput, String> {
    if let Some(parent) = Path::new(requested).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let saved = non_overwriting_path(requested)?;
    std::fs::write(&saved, bytes).map_err(|e| format!("cannot write {saved}: {e}"))?;

    let mut message = format!(
        "{SAVED} {}. {note} {VIEW_HINT}",
        relative_path_in(&saved, cwd)
    );
    if saved != requested {
        message.push_str(&format!(
            " The requested path {} already existed, so the new image was versioned rather than overwriting it.",
            relative_path_in(requested, cwd)
        ));
    }
    Ok(ToolOutput::SavedImage {
        media: store.and_then(|store| {
            store
                .put(bytes)
                .inspect_err(
                    |error| tracing::warn!(%error, "generated image media snapshot unavailable"),
                )
                .ok()
        }),
        path: saved,
        text: message,
        generated: Some(provenance),
    })
}

/// Generations are expensive and unreproducible, so an existing file is never
/// clobbered: `art.png` becomes `art-v2.png`, then `art-v3.png`.
fn non_overwriting_path(requested: &str) -> Result<String, String> {
    if !Path::new(requested).exists() {
        return Ok(requested.to_owned());
    }
    let path = Path::new(requested);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| PNG_EXTENSION.to_owned());

    for version in 2..=MAX_VERSION {
        let candidate = dir.join(format!("{stem}-v{version}.{ext}"));
        if !candidate.exists() {
            return Ok(candidate.to_string_lossy().into_owned());
        }
    }
    Err(format!(
        "every filename from {stem}-v2.{ext} to {stem}-v{MAX_VERSION}.{ext} is taken in {}",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use async_trait::async_trait;
    use caudra_config::images::ImageWire;
    use caudra_providers::Billing;
    use caudra_workspace::{
        AuthenticatedPrincipalId, AuthorityIdentity, ByteContent, CancellationResult, CwdHandle,
        ListPage, ListRequest, MutationEntryResult, MutationResult, OperationError,
        OperationHandle, OperationPhase, OperationProgress, OperationStatus, ProjectIdentity,
        ProjectKey, ReadBytesRequest, ReadTextRequest, ResourceScope, ResourceSelector,
        SequenceMetadata, SessionBindingId, SessionWorkspaceBinding, SourceTrustAnchor,
        TextContent, WorkspaceCapabilities, WorkspaceCapability, WorkspaceCursor, WorkspaceError,
        WorkspaceHandle, WorkspaceMutationService, WorkspaceReadService, WorkspaceResource,
        WorkspaceServices,
    };
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::tools::image_bytes::test_support::{png, write};
    use crate::tools::test_support::{stub_ctx, stub_ctx_in};

    const PROMPT: &str = "a red square";
    const NOTE: &str = "Drawn by a test model.";
    const SESSION_OUT: &str = "art/session-out.png";
    const SESSION_REFERENCE: &str = "session-reference.png";

    fn provenance() -> ImageProvenance {
        ImageProvenance {
            model: "openai/gpt-image-2.5-flare".to_owned(),
            cost: ImageCost::Reported(0.04),
        }
    }
    /// Schema-layer wording: `validate` rejects these before `parse_call` runs.
    const MSG_MISSING: &str = "required, expected";
    const BLANK_PROMPT: &str = "prompt is required";
    const EXHAUSTED: &str = "is taken in";
    const REMOTE_OUT: &str = "generated/remote-only-output-canary.png";
    const REMOTE_SECRET: &str = "https://secret.example bearer-secret";

    #[derive(Clone, Copy)]
    enum MutationOutcome {
        Complete,
        Conflict,
        Indeterminate,
        FailedWithSecret,
        ReplaceResult,
    }

    struct ImageMutationService {
        binding: SessionWorkspaceBinding,
        bytes: Vec<u8>,
        conflict_first: bool,
        outcome: MutationOutcome,
        attempts: StdMutex<Vec<Mutation>>,
        latest_path: StdMutex<Option<WorkspacePath>>,
    }

    impl ImageMutationService {
        fn resource(&self, path: WorkspacePath) -> WorkspaceResource {
            WorkspaceResource {
                project: self.binding.project().clone(),
                scope: ResourceScope::new(
                    vec![ResourceId::new("root").unwrap()],
                    ResourceId::new("generated-resource").unwrap(),
                )
                .unwrap(),
                path: Some(path),
                kind: caudra_workspace::ResourceKind::File,
                revision: Some(ResourceRevision::new("generated-revision").unwrap()),
                size_bytes: Some(self.bytes.len() as u64),
            }
        }

        fn status(&self, state: OperationState<MutationResult>) -> OperationStatus<MutationResult> {
            OperationStatus {
                handle: OperationHandle {
                    preparation_id: caudra_workspace::OperationId::new("prepare").unwrap(),
                    invocation_id: Some(caudra_workspace::OperationId::new("invoke").unwrap()),
                    execution_id: Some(caudra_workspace::OperationId::new("execute").unwrap()),
                    expires_at_unix_ms: None,
                },
                state,
                progress: Vec::<OperationProgress>::new(),
                progress_metadata: SequenceMetadata {
                    first_retained_sequence: None,
                    next_sequence: 0,
                    gap_before_first: false,
                },
            }
        }
    }

    #[async_trait]
    impl WorkspaceReadService for ImageMutationService {
        async fn resolve(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            path: &WorkspacePath,
        ) -> Result<WorkspaceResource, WorkspaceError> {
            Ok(self.resource(path.clone()))
        }

        async fn resolve_directory(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _path: &WorkspacePath,
        ) -> Result<caudra_workspace::ResolvedWorkspaceDirectory, WorkspaceError> {
            Err(WorkspaceError::Unavailable)
        }

        async fn stat(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            resource: &ResourceSelector,
        ) -> Result<WorkspaceResource, WorkspaceError> {
            assert!(
                matches!(resource, ResourceSelector::Id(id) if id.as_str() == "generated-resource")
            );
            let path = self.latest_path.lock().unwrap().clone().unwrap();
            Ok(self.resource(path))
        }

        async fn list(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _request: &ListRequest,
        ) -> Result<ListPage, WorkspaceError> {
            Err(WorkspaceError::Unavailable)
        }

        async fn read_text(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _request: &ReadTextRequest,
        ) -> Result<TextContent, WorkspaceError> {
            Err(WorkspaceError::Unavailable)
        }

        async fn read_bytes(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _request: &ReadBytesRequest,
        ) -> Result<ByteContent, WorkspaceError> {
            Err(WorkspaceError::Unavailable)
        }
    }

    #[async_trait]
    impl WorkspaceMutationService for ImageMutationService {
        async fn execute(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            request: &MutationRequest,
        ) -> Result<OperationStatus<MutationResult>, WorkspaceError> {
            let mutation = request.mutations.first().unwrap().clone();
            let Mutation::Write {
                path,
                content,
                condition,
            } = &mutation
            else {
                panic!("image generation must only write")
            };
            assert_eq!(condition, &MutationCondition::MustNotExist);
            assert!(matches!(content, WriteContent::Bytes(bytes) if bytes == &self.bytes));
            let mut attempts = self.attempts.lock().unwrap();
            attempts.push(mutation.clone());
            if self.conflict_first && attempts.len() == 1 {
                return Err(WorkspaceError::Conflict);
            }
            *self.latest_path.lock().unwrap() = Some(path.clone());
            let state = match self.outcome {
                MutationOutcome::Conflict => OperationState::Failed {
                    error: OperationError {
                        code: caudra_workspace::OperationId::new(CONFLICT_CODE).unwrap(),
                        message: "condition did not match".to_owned(),
                    },
                    side_effects_possible: false,
                },
                MutationOutcome::Indeterminate => OperationState::Indeterminate {
                    side_effects_possible: true,
                },
                MutationOutcome::FailedWithSecret => OperationState::Failed {
                    error: OperationError {
                        code: caudra_workspace::OperationId::new("remote-failure").unwrap(),
                        message: REMOTE_SECRET.to_owned(),
                    },
                    side_effects_possible: true,
                },
                MutationOutcome::Complete | MutationOutcome::ReplaceResult => {
                    OperationState::Completed {
                        result: MutationResult {
                            committed: true,
                            rolled_back: false,
                            atomic_across_files: true,
                            results: vec![MutationEntryResult {
                                kind: if matches!(self.outcome, MutationOutcome::ReplaceResult) {
                                    MutationKind::Write
                                } else {
                                    MutationKind::Create
                                },
                                path: path.clone(),
                                destination: None,
                                revision: Some(
                                    ResourceRevision::new("generated-revision").unwrap(),
                                ),
                            }],
                        },
                        side_effects_possible: true,
                    }
                }
            };
            Ok(self.status(state))
        }

        async fn status(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _operation: &OperationHandle,
        ) -> Result<OperationStatus<MutationResult>, WorkspaceError> {
            Err(WorkspaceError::Unavailable)
        }

        async fn cancel(
            &self,
            _binding: &SessionWorkspaceBinding,
            _cursor: &WorkspaceCursor,
            _operation: &OperationHandle,
        ) -> Result<CancellationResult, WorkspaceError> {
            Ok(CancellationResult {
                state: OperationPhase::Cancelled,
                cancellation_requested: true,
            })
        }
    }

    fn remote_session(
        bytes: Vec<u8>,
        conflict_first: bool,
        outcome: MutationOutcome,
    ) -> (WorkspaceSession, Arc<ImageMutationService>) {
        let authority = AuthorityIdentity::new(
            SourceTrustAnchor::new("test-anchor").unwrap(),
            "test-authority",
            "test-workspace",
            "test-generation",
            "test-namespace",
        )
        .unwrap();
        let principal = AuthenticatedPrincipalId::new(authority.clone(), "principal").unwrap();
        let project = ProjectIdentity::new(authority.clone(), ProjectKey::new("project").unwrap());
        let binding = SessionWorkspaceBinding::new(
            SessionBindingId::new("session").unwrap(),
            authority.clone(),
            principal,
            project,
        )
        .unwrap();
        let service = Arc::new(ImageMutationService {
            binding: binding.clone(),
            bytes,
            conflict_first,
            outcome,
            attempts: StdMutex::new(Vec::new()),
            latest_path: StdMutex::new(None),
        });
        let workspace = WorkspaceHandle::new(
            authority,
            WorkspaceCapabilities::from([
                WorkspaceCapability::Resolve,
                WorkspaceCapability::Stat,
                WorkspaceCapability::MutationExecute,
            ]),
            WorkspaceServices {
                read: Some(service.clone()),
                mutation: Some(service.clone()),
                ..WorkspaceServices::default()
            },
        )
        .unwrap();
        let cursor = WorkspaceCursor::new(
            &binding,
            ResourceScope::root(ResourceId::new("root").unwrap()),
            1,
            CwdHandle::new("cwd").unwrap(),
        );
        (
            WorkspaceSession::new(workspace, binding, cursor).unwrap(),
            service,
        )
    }

    fn call(input: Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        ImageGenerate.parse(&input)
    }

    fn text(output: &ToolOutput) -> String {
        match output {
            ToolOutput::Plain(t) => t.text.clone(),
            other => panic!("expected plain output, got {other:?}"),
        }
    }

    fn saved_image(output: &ToolOutput) -> (&str, &str) {
        match output {
            ToolOutput::SavedImage { path, text, .. } => (path, text),
            other => panic!("expected a saved image, got {other:?}"),
        }
    }

    #[test]
    fn a_fresh_path_is_used_as_requested() {
        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("art.png").to_string_lossy().into_owned();

        assert_eq!(non_overwriting_path(&requested).unwrap(), requested);
    }

    #[test]
    fn an_existing_path_is_versioned_rather_than_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let requested = write(&dir, "art.png", &png(1, 1));

        let picked = non_overwriting_path(&requested).unwrap();

        assert_eq!(picked, dir.path().join("art-v2.png").to_string_lossy());
        assert_eq!(std::fs::read(&requested).unwrap(), png(1, 1));
    }

    #[test]
    fn versioning_skips_over_versions_that_already_exist() {
        let dir = tempfile::tempdir().unwrap();
        let requested = write(&dir, "art.png", &png(1, 1));
        write(&dir, "art-v2.png", &png(1, 1));
        write(&dir, "art-v3.png", &png(1, 1));

        let picked = non_overwriting_path(&requested).unwrap();

        assert_eq!(picked, dir.path().join("art-v4.png").to_string_lossy());
    }

    #[test]
    fn an_exhausted_version_range_is_an_error_not_an_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let requested = write(&dir, "art.png", &[]);
        for version in 2..=MAX_VERSION {
            write(&dir, &format!("art-v{version}.png"), &[]);
        }

        let error = non_overwriting_path(&requested).unwrap_err();

        assert!(error.contains(EXHAUSTED), "{error}");
    }

    #[test]
    fn saving_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b/art.png");
        let requested = nested.to_string_lossy().into_owned();

        let output = save(&requested, dir.path(), &png(2, 2), provenance(), NOTE, None).unwrap();

        assert!(nested.exists());
        assert!(saved_image(&output).1.contains(SAVED), "{output:?}");
    }

    #[test]
    fn the_saved_message_points_the_model_at_view_image() {
        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("art.png").to_string_lossy().into_owned();

        let output = save(&requested, dir.path(), &png(2, 2), provenance(), NOTE, None).unwrap();
        let (path, message) = saved_image(&output);

        assert_eq!(path, requested);
        assert!(message.contains(VIEW_HINT), "{message}");
        assert!(!message.contains("versioned"), "{message}");
    }

    #[test]
    fn the_saved_message_explains_a_version_bump() {
        let dir = tempfile::tempdir().unwrap();
        let requested = write(&dir, "art.png", &png(1, 1));

        let output = save(&requested, dir.path(), &png(2, 2), provenance(), NOTE, None).unwrap();
        let (path, message) = saved_image(&output);

        assert_eq!(path, dir.path().join("art-v2.png").to_string_lossy());
        assert_eq!(std::fs::read(path).unwrap(), png(2, 2));
        assert!(message.contains("already existed"), "{message}");
        assert!(message.contains("art-v2.png"), "{message}");
    }

    #[test]
    fn schema_requires_a_prompt_and_an_output_path() {
        let schema = to_json_schema(&SCHEMA);
        assert_eq!(schema["required"], serde_json::json!(["prompt", "out"]));
    }

    #[test_case((); "saved_image_media_survives_file_changes")]
    fn generated_image_has_a_media_snapshot(_: ()) {
        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("art.png").to_string_lossy().into_owned();
        let store = MediaStore::new(&StateDir::from_path(dir.path().join("state")));
        let bytes = png(2, 2);
        let output = save(
            &requested,
            dir.path(),
            &bytes,
            provenance(),
            NOTE,
            Some(&store),
        )
        .unwrap();
        let ToolOutput::SavedImage {
            media: Some(media), ..
        } = output
        else {
            panic!("missing generated image snapshot")
        };
        std::fs::write(&requested, png(1, 1)).unwrap();
        assert_eq!(std::fs::read(store.path(&media.sha256)).unwrap(), bytes);
    }

    #[test_case(serde_json::json!({"out": "a.png"}), MSG_MISSING ; "missing_prompt")]
    #[test_case(serde_json::json!({"prompt": PROMPT}), MSG_MISSING ; "missing_out")]
    #[test_case(serde_json::json!({"prompt": "  ", "out": "a.png"}), BLANK_PROMPT ; "blank_prompt_survives_the_schema")]
    #[test_case(serde_json::json!({"prompt": PROMPT, "out": "a.png", "size": "huge"}), "must be auto" ; "bad_size")]
    #[test_case(serde_json::json!({"prompt": PROMPT, "out": "a.png", "size": "1024x1024", "aspect_ratio": "16:9"}), "not both" ; "pixels_and_ratio")]
    fn invalid_input_is_rejected_at_parse_time(input: Value, expected: &str) {
        let error = call(input).err().expect("parse should fail").to_string();
        assert!(error.contains(expected), "{error}");
    }

    #[test]
    fn out_accepts_the_path_alias() {
        let parsed = validate(
            &SCHEMA,
            serde_json::json!({"prompt": PROMPT, "path": "a.png"}),
        )
        .expect("alias should resolve");
        assert_eq!(parsed["out"], serde_json::json!("a.png"));
    }

    #[test]
    fn size_and_ratio_parse_into_one_request_size() {
        let parsed = parse_call(&serde_json::json!({
            "prompt": PROMPT,
            "out": "a.png",
            "size": "2K",
            "aspect_ratio": "16:9",
            "seed": 7,
        }))
        .unwrap();
        assert_eq!(parsed.size.to_string(), "16:9 2K");
        assert_eq!(parsed.seed, Some(7));
        assert_eq!(parsed.quality, None);
    }

    fn entry(max_references: u32, qualities: &[&str]) -> ImageModel {
        serde_json::from_value(serde_json::json!({
            "backend": "openai",
            "id": "gpt-image-2.5-flare",
            "display_name": "GPT Image",
            "pricing": {"type": "per_image", "image": 0.04},
            "max_references": max_references,
            "qualities": qualities,
            "source": "test",
        }))
        .unwrap()
    }

    #[test_case(0, &[], 1, None, Some("takes no reference images"); "text_only")]
    #[test_case(2, &[], 3, None, Some("at most 2 reference images, not 3"); "too_many")]
    #[test_case(4, &["low", "high"], 1, Some("ultra"), Some("use one of low, high"); "unknown_quality")]
    #[test_case(4, &[], 1, Some("ultra"), None; "no_quality_list_lets_it_through")]
    #[test_case(4, &["low", "high"], 4, Some("high"), None; "within_limits")]
    fn requests_are_checked_against_the_model_file(
        max_references: u32,
        qualities: &[&str],
        references: usize,
        quality: Option<&str>,
        refused: Option<&str>,
    ) {
        let spec: ImageSpec = "openai/gpt-image-2.5-flare".parse().unwrap();
        let result = check_request(
            &entry(max_references, qualities),
            &spec,
            references,
            quality,
        );
        match refused {
            Some(expected) => assert!(result.unwrap_err().contains(expected)),
            None => result.unwrap(),
        }
    }

    #[test]
    fn the_note_names_the_model_its_cost_and_what_it_ignored() {
        let note = note(&provenance(), &["this backend ignores seed".to_owned()]);
        assert_eq!(
            note,
            "Drawn by openai/gpt-image-2.5-flare · $0.04. Not honoured: this backend ignores seed."
        );
    }

    fn endpoint(billing: Billing) -> ImageEndpoint {
        ImageEndpoint {
            backend: "bfl".to_owned(),
            wire: ImageWire::Bfl,
            base_url: "https://api.bfl.ai/v1".to_owned(),
            headers: Vec::new(),
            billing,
            account: String::new(),
        }
    }

    fn request() -> ImageRequest<'static> {
        ImageRequest {
            prompt: PROMPT,
            model: "flux-2-pro",
            quality: None,
            size: ImageSize::pixels(1024, 1024),
            references: &[],
            seed: None,
        }
    }

    #[test_case(false, 0; "never_accepted_costs_nothing")]
    #[test_case(true, 1; "accepted_then_dropped_is_booked_once")]
    fn a_dropped_generation_books_only_what_was_accepted(accepted: bool, booked: usize) {
        let ctx = stub_ctx(&AgentMode::Build);
        let endpoint = endpoint(Billing::Api);
        let request = request();
        let booking = Booking::new(&ctx, &endpoint, &request);
        booking.accepted.store(accepted, Ordering::Release);
        drop(booking);
        let spent = ctx.json_repair.take_usage();
        assert_eq!(spent.len(), booked);
        assert!(
            spent
                .iter()
                .all(|spend| spend.purpose == LedgerPurpose::Image)
        );
    }

    #[test]
    fn a_finished_generation_is_booked_once_with_what_it_used() {
        let ctx = stub_ctx(&AgentMode::Build);
        let endpoint = endpoint(Billing::Api);
        let request = request();
        let mut booking = Booking::new(&ctx, &endpoint, &request);
        booking.accepted.store(true, Ordering::Release);
        let usage = ImageUsage {
            images: 1,
            output_tokens: 42,
            reported_cost: Some(0.05),
            ..ImageUsage::default()
        };
        assert_eq!(
            booking.book("flux-2-pro-2026", &usage),
            ImageCost::Reported(0.05)
        );
        drop(booking);
        let spent = ctx.json_repair.take_usage();
        assert_eq!(spent.len(), 1);
        assert_eq!(spent[0].cost, Some(0.05));
        assert_eq!(spent[0].usage.output, 42);
        assert_eq!(spent[0].model, "flux-2-pro-2026");
        assert_eq!(spent[0].provider, "bfl");
    }

    #[test]
    fn a_jpeg_is_saved_as_a_png() {
        let jpeg = {
            let mut bytes = Vec::new();
            image::DynamicImage::new_rgb8(2, 2)
                .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
                .unwrap();
            bytes
        };
        let png = as_png(GeneratedImage {
            bytes: jpeg,
            media_type: ImageMediaType::Jpeg,
            model: "model".to_owned(),
            usage: ImageUsage::default(),
            warnings: Vec::new(),
        })
        .unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }

    const PROMPT_IS_THE_BODY: &str = "a generation carries its prompt as the card's body, so the \
        text the reader watched arrive is the text that stays through the wait; the header's \
        parentheses are no place for a payload";

    /// The reported bug: the whole prompt was returned as the start annotation
    /// and `push_header` writes an annotation as ` (…)` with no cap, so a
    /// paragraph wrapped across the header the moment the call started.
    #[test]
    fn a_generation_carries_its_prompt_as_a_body_and_annotates_nothing() {
        let parsed = parse_call(&serde_json::json!({ "prompt": PROMPT, "out": "a.png" }))
            .expect("parse should succeed");

        assert_eq!(
            parsed.start_input(),
            Some(ToolInput::Code {
                language: PROMPT_LANGUAGE.to_owned(),
                code: PROMPT.to_owned(),
            }),
            "{PROMPT_IS_THE_BODY}"
        );
        assert_eq!(parsed.start_annotation(), None, "{PROMPT_IS_THE_BODY}");
    }

    #[test]
    fn relative_paths_resolve_against_the_session_directory() {
        let session = tempfile::tempdir().unwrap();
        let ctx = stub_ctx_in(session.path(), Vec::new());
        let project = ctx.permissions.project_cwd();
        assert_ne!(Some(&project), std::env::current_dir().ok().as_ref());
        let call = parse_call(&serde_json::json!({
            "prompt": PROMPT,
            "out": SESSION_OUT,
            "images": [SESSION_REFERENCE],
        }))
        .expect("parse should succeed");

        assert!(smol::block_on(call.preflight(&ctx)).unwrap().is_none());
        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap().scopes;

        assert_eq!(scopes, [project.join(SESSION_OUT).display().to_string()]);
        assert_eq!(call.mutation_targets(&ctx), [project.join(SESSION_OUT)]);
        assert_eq!(call.read_targets(&ctx), [project.join(SESSION_REFERENCE)]);
    }

    #[test]
    fn the_saved_message_names_the_file_relative_to_the_session_directory() {
        let session = tempfile::tempdir().unwrap();
        let requested = session.path().join(SESSION_OUT);

        let output = save(
            &requested.to_string_lossy(),
            session.path(),
            &png(2, 2),
            provenance(),
            NOTE,
            None,
        )
        .unwrap();

        assert!(
            saved_image(&output)
                .1
                .starts_with(&format!("{SAVED} {SESSION_OUT}.")),
            "{output:?}"
        );
    }

    #[test]
    fn a_reference_that_is_not_an_image_fails_before_any_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "notes.txt", b"just text");

        let error = read_references(&[path]).unwrap_err();

        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert!(error.message.contains("is not an image"), "{error}");
    }

    #[test]
    fn references_are_prepared_in_the_order_given() {
        let dir = tempfile::tempdir().unwrap();
        let first = write(&dir, "one.png", &png(2, 2));
        let second = write(&dir, "two.png", &png(3, 3));

        let sources = read_references(&[first, second]).unwrap();

        assert_eq!(sources.len(), 2);
        assert!(sources.iter().all(|s| s.media_type == ImageMediaType::Png));
        assert_ne!(sources[0].data(), sources[1].data());
    }

    #[test]
    fn generation_is_blocked_in_plan_mode() {
        let parsed = call(serde_json::json!({"prompt": PROMPT, "out": "a.png"})).unwrap();
        assert_eq!(parsed.plan_mode_access(), PlanModeAccess::Refused);
    }

    #[test]
    fn remote_generation_does_not_write_an_unauthorized_version_on_conflict() {
        let bytes = png(2, 2);
        let (session, service) = remote_session(bytes.clone(), true, MutationOutcome::Complete);
        let requested = WorkspacePath::new(REMOTE_OUT).unwrap();

        let error = smol::block_on(save_remote(&session, &requested, bytes)).unwrap_err();
        assert_eq!(error, REMOTE_OUTPUT_CONFLICT);
        let attempts = service.attempts.lock().unwrap();
        assert_eq!(attempts.len(), 1);
        assert!(attempts.iter().all(|mutation| matches!(
            mutation,
            Mutation::Write {
                condition: MutationCondition::MustNotExist,
                ..
            }
        )));
        assert!(!Path::new(REMOTE_OUT).exists());
    }

    #[test]
    fn remote_generation_output_authority_is_path_and_cursor_specific() {
        let (session, _) = remote_session(Vec::new(), false, MutationOutcome::Complete);
        let first_path = WorkspacePath::new("generated/first.png").unwrap();
        let second_path = WorkspacePath::new("generated/second.png").unwrap();
        let first = remote_generate_intent(
            &session,
            &RemoteGeneratePlan {
                out: first_path.clone(),
                references: Vec::new(),
            },
        );
        let second = remote_generate_intent(
            &session,
            &RemoteGeneratePlan {
                out: second_path,
                references: Vec::new(),
            },
        );

        assert_ne!(first.resources[0].value, second.resources[0].value);
        assert_ne!(first.resources[0].value, "root");
        assert!(!first.resources[0].value.contains(first_path.as_str()));
        assert!(matches!(
            &first.resources[0].kind,
            crate::permissions::PermissionResourceKind::RemoteFile { identity }
                if identity.authority.workspace_generation() == "test-generation"
                    && identity.principal.subject() == "principal"
                    && identity.project.key().as_str() == "project"
        ));
    }

    #[test]
    fn remote_generation_does_not_retry_a_terminal_create_conflict() {
        let bytes = png(2, 2);
        let (conflict_session, conflict_service) =
            remote_session(bytes.clone(), false, MutationOutcome::Conflict);
        let requested = WorkspacePath::new(REMOTE_OUT).unwrap();

        let error =
            smol::block_on(save_remote(&conflict_session, &requested, bytes.clone())).unwrap_err();

        assert_eq!(error, REMOTE_OUTPUT_CONFLICT);
        assert_eq!(conflict_service.attempts.lock().unwrap().len(), 1);
    }

    #[test]
    fn remote_generation_rejects_a_replace_result_for_a_create() {
        let bytes = png(2, 2);
        let (session, _) = remote_session(bytes.clone(), false, MutationOutcome::ReplaceResult);
        let error = smol::block_on(save_remote(
            &session,
            &WorkspacePath::new(REMOTE_OUT).unwrap(),
            bytes,
        ))
        .unwrap_err();

        assert!(error.contains("invalid mutation result"), "{error}");
    }

    #[test]
    fn remote_generation_never_retries_an_indeterminate_mutation() {
        let bytes = png(2, 2);
        let (session, service) =
            remote_session(bytes.clone(), false, MutationOutcome::Indeterminate);
        let error = smol::block_on(save_remote(
            &session,
            &WorkspacePath::new(REMOTE_OUT).unwrap(),
            bytes,
        ))
        .unwrap_err();

        assert!(error.contains("outcome is indeterminate"), "{error}");
        assert_eq!(service.attempts.lock().unwrap().len(), 1);
    }

    #[test]
    fn remote_generation_does_not_leak_transport_secrets() {
        let bytes = png(2, 2);
        let (session, _) = remote_session(bytes.clone(), false, MutationOutcome::FailedWithSecret);
        let error = smol::block_on(save_remote(
            &session,
            &WorkspacePath::new(REMOTE_OUT).unwrap(),
            bytes,
        ))
        .unwrap_err();

        assert!(!error.contains(REMOTE_SECRET), "{error}");
        assert!(!error.contains("secret.example"), "{error}");
        assert!(error.contains("remote-failure"), "{error}");
    }

    #[test]
    fn remote_result_contains_only_display_path_and_opaque_file_identity() {
        let saved = RemoteSavedImage {
            path: WorkspacePath::new(REMOTE_OUT).unwrap(),
            resource_id: ResourceId::new("opaque-resource").unwrap(),
            revision: ResourceRevision::new("opaque-revision").unwrap(),
            versioned: false,
        };
        let message = text(&remote_saved_output(
            &saved,
            &WorkspacePath::new(REMOTE_OUT).unwrap(),
            NOTE,
        ));

        assert!(message.contains(REMOTE_OUT), "{message}");
        assert!(message.contains("opaque-resource"), "{message}");
        assert!(message.contains("opaque-revision"), "{message}");
        assert!(!message.contains("/tmp/"), "{message}");
        assert!(!message.contains("https://"), "{message}");
        assert!(!message.contains("bearer"), "{message}");
    }
}
