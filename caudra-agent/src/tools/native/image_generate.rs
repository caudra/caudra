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
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use caudra_config::images::ImageSpec;
use caudra_config::limits::ModelUse;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::{Price, SpaceContext, SpaceView};
use caudra_providers::images::{
    GeneratedImage, ImageCost, ImageEndpoint, ImageModel, ImagePricing, ImageRequest, ImageSize,
    ImageUsage, chat_cost, generate, image_cost, image_entry, image_pricing, list_price_backend,
    resolve_backend, select,
};
use caudra_providers::spending::{self, Charge};
use caudra_providers::{AgentError, Billing, ImageMediaType, ImageSource, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::media::MediaStore;
use caudra_storage::spaces::SpaceSpend;
use caudra_storage::usage_ledger::LedgerPurpose;
use image::ImageFormat;
use jiff::Timestamp;
use serde_json::Value;

use crate::permissions::{
    PermissionManager, PermissionResourceAccess, PermissionResourceKind,
    filesystem_permission_resource,
};
use crate::tools::image_bytes::{prepare, tokens_of_pixels};
use crate::tools::json_repair::ToolSpend;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent, PermissionScopes,
    PlanModeAccess, Tool, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{
    BoxFuture, DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path,
};
use crate::types::{ImageProvenance, ToolInput, ToolOutput};

pub const DESCRIPTION: &str = "Generate a raster image from a text prompt and save it as a PNG. Use for AI-created bitmap visuals: illustrations, textures, sprites, photos, and mockups. Runs on the image model the user picked, and a call can cost money.

- Do not use when the asset is better authored directly as SVG, HTML/CSS, or canvas, or when extending an existing icon or logo system.
- Returns the saved path only. Call `view_image` on it when you need to see the result.
- One image per call. For several distinct assets, call once per asset.
- Reference images are passed with `images` and are described in prompt order; label their roles in `prompt`, e.g. \"Image 1: style reference\".
- Each model rounds `size` and `aspect_ratio` to what it supports; the result names any setting it ignored.
- Never overwrites: outputs are versioned.";

const MAX_VERSION: u32 = 999;
const PNG_EXTENSION: &str = "png";
const SAVED: &str = "Generated image saved to";
const VIEW_HINT: &str = "Call view_image on it to see the result.";
const IGNORED: &str = "Not honoured:";
const UNROUNDED: u32 = 1;
/// How large an image counts whose size the backend was left to choose.
const USUAL_PIXELS: u64 = 1024 * 1024;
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
}

struct LocalPaths {
    out: String,
    references: Vec<String>,
}

impl ToolInvocation for ImageGenerateCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(relative_path(&self.raw_out, root)))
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
            self.check_references(ctx).await?;
            free_name(&self.local(ctx)?.out, &ctx.permissions)?;
            Ok(None)
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            match self.run(ctx).await {
                Ok(output) => ToolExecResult::from(Ok(output)),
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
            resolve_path(path, &cwd)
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

    fn local_targets(
        &self,
        ctx: &ToolContext,
        targets: impl FnOnce(&LocalPaths) -> Vec<PathBuf>,
    ) -> Vec<PathBuf> {
        self.local(ctx).map(targets).unwrap_or_default()
    }

    /// Refuses reference images the file tools would be refused, because
    /// nothing asks before they are read.
    async fn check_references(&self, ctx: &ToolContext) -> Result<(), ToolError> {
        for reference in &self.local(ctx)?.references {
            ctx.check_unasked(
                reference,
                PermissionResourceKind::File,
                PermissionResourceAccess::Read,
            )
            .await?;
        }
        Ok(())
    }

    async fn run(self, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let configured = ctx.config.images.model.clone();
        let space = ctx.space.clone();
        let failed = |error: AgentError| match error {
            AgentError::Refused(refusal) => ToolError::from(ctx.space.refuse(*refusal)),
            error => ToolError::from(error.to_string()),
        };
        let (dir, spec, backend) = smol::unblock(move || {
            let dir = StateDir::resolve().map_err(|error| AgentError::Config {
                message: error.to_string(),
            })?;
            let view = space.current()?;
            let providers = ProvidersConfig::load();
            let selection = select(&dir, configured.as_ref(), &providers, view.limits())?;
            Ok::<_, AgentError>((dir, selection.spec, selection.backend))
        })
        .await
        .map_err(failed)?;
        if let Some(entry) = image_entry(&spec.backend, &[&spec.model]) {
            check_request(
                &entry,
                &spec,
                self.raw_references.len(),
                self.quality.as_deref(),
            )
            .map_err(|message| ToolError::new(ToolFailure::InvalidInput, message))?;
        }

        self.check_references(ctx).await?;
        let paths = self.local(ctx)?.references.clone();
        let references = smol::unblock(move || read_references(&paths)).await?;

        let request = ImageRequest {
            prompt: &self.prompt,
            model: &spec.model,
            quality: self.quality.as_deref(),
            size: self.size,
            references: &references,
            seed: self.seed,
        };
        let view = admit(&ctx.space, &spec).await?;
        // Last, so that an account blocked while the references were read is
        // not used.
        let endpoint = smol::unblock(move || resolve_backend(&dir, &backend, view.limits()))
            .await
            .map_err(failed)?;
        let mut booking = Booking::new(ctx, &endpoint, &request);
        let generated = generate(&endpoint, &request, &booking.accepted)
            .await
            .map_err(|error| error.to_string())?;
        let (cost, charge) = booking.book(&generated.model, &generated.usage);
        charge.settled().await;
        let provenance = ImageProvenance {
            model: ImageSpec::new(&endpoint.backend, &generated.model).to_string(),
            cost,
        };
        let note = note(&provenance, &generated.warnings);
        let png = smol::unblock(move || as_png(generated)).await?;

        let requested = self.local(ctx)?.out.clone();
        let permissions = Arc::clone(&ctx.permissions);
        let store = crate::media::store_for(ctx.tool_output_store.as_deref());
        smol::unblock(move || {
            save(
                &requested,
                &permissions,
                &png,
                provenance,
                &note,
                store.as_ref(),
            )
        })
        .await
    }
}

/// Asks `space` whether `spec` may be sent a request now, at its list price,
/// and returns what holds there now.
async fn admit(space: &SpaceContext, spec: &ImageSpec) -> Result<Arc<SpaceView>, ToolError> {
    let entry = image_entry(list_price_backend(&spec.backend), &[&spec.model]);
    let price = match entry
        .as_ref()
        .map(|entry| image_pricing(entry, Timestamp::now()))
    {
        None | Some(ImagePricing::Subscription | ImagePricing::Unknown) => Price::Unknown,
        Some(_) => Price::Known,
    };
    let (space, spec) = (space.clone(), spec.to_string());
    smol::unblock(move || space.check_request(ModelUse::Image, &spec, price))
        .await
        .map_err(ToolError::from)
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
            .map_or(USUAL_PIXELS, |(width, height)| {
                u64::from(width) * u64::from(height)
            });
        Self {
            ctx,
            endpoint,
            model: request.model,
            quality: request.quality,
            estimate: ImageUsage {
                images: 1,
                output_pixels,
                output_tokens: tokens_of_pixels(output_pixels),
                input_images: u32::try_from(request.references.len()).unwrap_or(u32::MAX),
                ..ImageUsage::default()
            },
            accepted: AtomicBool::new(false),
            booked: false,
        }
    }

    /// What the generation cost the user, and the charge to the space, which
    /// pays list prices for a subscription too. The pixels of a backend that
    /// names no tokens are counted and priced as tokens.
    fn book(&mut self, answered: &str, usage: &ImageUsage) -> (ImageCost, Charge) {
        self.booked = true;
        let ended = Timestamp::now();
        let tokens = TokenUsage {
            input: u64::from(usage.text_input_tokens) + u64::from(usage.image_input_tokens),
            output: u64::from(usage.output_tokens),
            ..TokenUsage::default()
        };
        let mut counted = usage.clone();
        if tokens.context_tokens() == 0 {
            counted.output_tokens = tokens_of_pixels(usage.output_pixels);
        }
        let cost = |billing| {
            let models = [answered, self.model];
            let backend = list_price_backend(&self.endpoint.backend);
            image_cost(backend, &models, self.quality, &counted, billing, ended)
        };
        let image = cost(Billing::Api).usd().unwrap_or_default();
        let chat = chat_cost(&usage.chat).unwrap_or_default();
        let drawn = tokens.input + u64::from(counted.output_tokens);
        let spend = SpaceSpend::new(image + chat, drawn + usage.chat.context_tokens());
        let cost = cost(self.endpoint.billing);
        self.ctx.json_repair.record_spend(ToolSpend {
            usage: tokens,
            cost: cost.usd(),
            billing: self.endpoint.billing,
            provider: UsageClass::Images.usage_provider(&self.endpoint.backend),
            model: answered.to_owned(),
            purpose: LedgerPurpose::Image,
            provider_account: (!self.endpoint.provider_account.is_empty())
                .then(|| self.endpoint.provider_account.clone()),
        });
        (cost, spending::charge(&self.ctx.space, spend))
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

/// The name the file gets. It is checked, because a link at `requested` can
/// lead to another folder than the one a new name is in.
fn free_name(requested: &str, permissions: &PermissionManager) -> Result<String, ToolError> {
    let name = non_overwriting_path(requested)?;
    let file = filesystem_permission_resource(
        PermissionResourceKind::File,
        Path::new(&name),
        PermissionResourceAccess::Write,
        &permissions.project_cwd(),
    );
    permissions
        .check_walls(&[file])
        .map_err(|error| ToolError::new(ToolFailure::Denied, error.to_string()))?;
    Ok(name)
}

/// The message names the file relative to the session's directory, so the
/// model can hand it to `view_image`, which resolves against the same one.
fn save(
    requested: &str,
    permissions: &PermissionManager,
    bytes: &[u8],
    provenance: ImageProvenance,
    note: &str,
    store: Option<&MediaStore>,
) -> Result<ToolOutput, ToolError> {
    let cwd = &permissions.project_cwd();
    let saved = free_name(requested, permissions)?;
    if let Some(parent) = Path::new(requested).parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    File::create_new(&saved)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|e| format!("cannot write {saved}: {e}"))?;

    let mut message = format!("{SAVED} {}. {note} {VIEW_HINT}", relative_path(&saved, cwd));
    if saved != requested {
        message.push_str(&format!(
            " The requested path {} already existed, so the new image was versioned rather than overwriting it.",
            relative_path(requested, cwd)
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
/// clobbered: `art.png` becomes `art-v2.png`, then `art-v3.png`. A link takes
/// its name even when it leads nowhere.
fn non_overwriting_path(requested: &str) -> Result<String, String> {
    let is_taken = |path: &Path| fs::symlink_metadata(path).is_ok();
    if !is_taken(Path::new(requested)) {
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
        if !is_taken(&candidate) {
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

    use caudra_config::images::ImageWire;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::GENERAL;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::spaces::tests::Fixture;
    #[cfg(unix)]
    use crate::spaces::tests::only_in_projects;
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
    const NOT_AN_IMAGE: &str = "is not an image";
    const MODEL_WITHOUT_ACCOUNT: &str = "bfl/flux-2-pro";

    fn call(input: Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        ImageGenerate.parse(&input)
    }

    fn save_in(cwd: &Path, requested: &str, bytes: &[u8]) -> ToolOutput {
        save_with(&permissions_in(cwd), requested, bytes).unwrap()
    }

    fn save_with(
        permissions: &PermissionManager,
        requested: &str,
        bytes: &[u8],
    ) -> Result<ToolOutput, ToolError> {
        save(requested, permissions, bytes, provenance(), NOTE, None)
    }

    fn permissions_in(cwd: &Path) -> Arc<PermissionManager> {
        stub_ctx_in(cwd, Vec::new()).permissions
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

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_missing_file_is_not_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("art.png");
        let elsewhere = dir.path().join("elsewhere.png");
        std::os::unix::fs::symlink(&elsewhere, &requested).unwrap();
        let requested = requested.to_string_lossy();

        let output = save_in(dir.path(), &requested, &png(1, 1));

        assert!(saved_image(&output).0.ends_with("art-v2.png"), "{output:?}");
        assert!(!elsewhere.exists());
    }

    /// A link beside the project leads into it, so the call may write there, but
    /// not to a new name beside the link.
    #[cfg(unix)]
    #[test]
    fn a_new_name_is_checked_like_the_one_the_call_asked_for() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let ctx = stub_ctx_in(&fixture.cwd, Vec::new());
        let permissions = &ctx.permissions;
        permissions.enter(&only_in_projects(&fixture.context(fixture.home)));
        let [drawn, link] = [
            fixture.cwd.join("art.png"),
            fixture.cwd.with_file_name("art.png"),
        ];
        std::fs::write(&drawn, png(1, 1)).unwrap();
        std::os::unix::fs::symlink(&drawn, &link).unwrap();
        let before_paying = |out: &Path| {
            let call = parse_call(&serde_json::json!({ "prompt": PROMPT, "out": out })).unwrap();
            smol::block_on(call.preflight(&ctx)).map(drop)
        };
        let save =
            |out: &Path| save_with(permissions, &out.to_string_lossy(), &png(1, 1)).map(drop);

        for refused in [before_paying(&link), save(&link)] {
            let refused = refused.unwrap_err();
            assert_eq!(refused.failure, ToolFailure::Denied, "{refused}");
        }
        assert!(!link.with_file_name("art-v2.png").exists());
        for allowed in [before_paying(&drawn), save(&drawn)] {
            allowed.unwrap();
        }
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

        let output = save_in(dir.path(), &requested, &png(2, 2));

        assert!(nested.exists());
        assert!(saved_image(&output).1.contains(SAVED), "{output:?}");
    }

    #[test]
    fn the_saved_message_points_the_model_at_view_image() {
        let dir = tempfile::tempdir().unwrap();
        let requested = dir.path().join("art.png").to_string_lossy().into_owned();

        let output = save_in(dir.path(), &requested, &png(2, 2));
        let (path, message) = saved_image(&output);

        assert_eq!(path, requested);
        assert!(message.contains(VIEW_HINT), "{message}");
        assert!(!message.contains("versioned"), "{message}");
    }

    #[test]
    fn the_saved_message_explains_a_version_bump() {
        let dir = tempfile::tempdir().unwrap();
        let requested = write(&dir, "art.png", &png(1, 1));

        let output = save_in(dir.path(), &requested, &png(2, 2));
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
            &permissions_in(dir.path()),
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

    fn endpoint() -> ImageEndpoint {
        ImageEndpoint {
            backend: "bfl".to_owned(),
            wire: ImageWire::Bfl,
            base_url: "https://api.bfl.ai/v1".to_owned(),
            headers: Vec::new(),
            billing: Billing::Api,
            provider_account: String::new(),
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
        let endpoint = endpoint();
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
        let endpoint = endpoint();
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
            booking.book("flux-2-pro-2026", &usage).0,
            ImageCost::Reported(0.05)
        );
        drop(booking);
        let spent = ctx.json_repair.take_usage();
        assert_eq!(spent.len(), 1);
        assert_eq!(spent[0].cost, Some(0.05));
        assert_eq!(spent[0].usage.output, 42);
        assert_eq!(spent[0].model, "flux-2-pro-2026");
        assert_eq!(
            spent[0].provider,
            UsageClass::Images.usage_provider(&endpoint.backend)
        );
    }

    #[test_case("chatgpt", "gpt-image-2.5-flare", "openai", 1_056; "a_plan_without_prices")]
    #[test_case("chatgpt", "gpt-image-2.5-flare", "openai", 0; "a_price_per_token_without_tokens")]
    #[test_case("bfl", "flux-2-pro", "bfl", 0; "a_backend_that_names_no_tokens")]
    fn a_space_pays_the_list_prices_of_an_image_a_plan_covers(
        backend: &str,
        model: &str,
        listed_by: &str,
        output_tokens: u32,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let endpoint = ImageEndpoint {
            backend: backend.to_owned(),
            billing: Billing::Subscription,
            ..endpoint()
        };
        let request = ImageRequest { model, ..request() };
        let mut booking = Booking::new(&ctx, &endpoint, &request);
        let usage = ImageUsage {
            images: 1,
            output_pixels: USUAL_PIXELS,
            output_tokens,
            chat: TokenUsage {
                input: 1_000,
                output: 200,
                ..TokenUsage::default()
            },
            ..ImageUsage::default()
        };
        let (cost, charge) = booking.book(model, &usage);
        smol::block_on(charge.settled());

        let spent = SessionDatabase::open_state(&state)
            .unwrap()
            .spaces()
            .spend(&[GENERAL].into(), 0..u32::MAX.into())
            .unwrap();
        assert_eq!(cost, ImageCost::Subscription);
        let now = Timestamp::now();
        let drawn = match output_tokens {
            0 => tokens_of_pixels(USUAL_PIXELS),
            tokens => tokens,
        };
        let counted = ImageUsage {
            output_tokens: drawn,
            ..usage
        };
        let image = image_cost(listed_by, &[model], None, &counted, Billing::Api, now);
        let (image, chat) = (image.usd().unwrap(), chat_cost(&counted.chat).unwrap());
        assert!(image > 0.0 && chat > 0.0);
        let tokens = u64::from(drawn) + counted.chat.context_tokens();
        assert_eq!(spent, SpaceSpend::new(image + chat, tokens));
    }

    #[test_case("bfl/nobody-lists-this", serde_json::json!({"models": {"images": {"only": ["openai/*"]}}}), false; "a_model_the_space_blocks")]
    #[test_case("bfl/nobody-lists-this", serde_json::json!({"budget": {"usd": 1.0, "per": "day"}}), false; "a_model_nobody_can_price")]
    #[test_case("bfl/nobody-lists-this", serde_json::json!({"budget": {"tokens": 1, "per": "day"}}), true; "a_budget_in_tokens")]
    #[test_case("chatgpt/gpt-image-2.5-flare", serde_json::json!({"budget": {"usd": 1.0, "per": "day"}}), true; "a_model_of_a_plan")]
    fn a_space_decides_which_image_models_are_asked(spec: &str, limits: Value, sent: bool) {
        let space = SpaceContext::detached()
            .with_limits(PROMPT, serde_json::from_value(limits).unwrap())
            .unwrap();
        let spec: ImageSpec = spec.parse().unwrap();
        assert_eq!(smol::block_on(admit(&space, &spec)).is_ok(), sent);
    }

    #[test]
    fn a_space_finds_what_refused_an_image_call() {
        let directory = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let deleted = spaces.made(PROMPT);
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = SpaceContext::enter(&state, None, deleted).unwrap();
        spaces.delete(deleted, GENERAL, PROMPT).unwrap();

        let call = parse_call(&serde_json::json!({"prompt": PROMPT, "out": SESSION_OUT})).unwrap();
        let refused = smol::block_on(call.run(&ctx)).unwrap_err();

        assert!(ctx.space.refusal_in(&refused.message).is_some());
    }

    #[test]
    fn the_account_of_an_image_is_chosen_after_the_references_a_space_opens_are_read() {
        let spaces = Fixture::new(DecidedBy::Operator);
        let reference = spaces.cwd.join("notes.txt");
        std::fs::write(&reference, b"just text").unwrap();

        let failed = [spaces.home, spaces.other].map(|space| {
            let mut ctx = stub_ctx(&AgentMode::Build);
            ctx.config.images.model = Some(MODEL_WITHOUT_ACCOUNT.parse().unwrap());
            ctx.permissions.enter(&spaces.context(space));
            let call = parse_call(&serde_json::json!({
                "prompt": PROMPT,
                "out": SESSION_OUT,
                "images": [reference],
            }))
            .unwrap();
            smol::block_on(call.run(&ctx)).unwrap_err()
        });

        assert!(failed[0].message.contains(NOT_AN_IMAGE), "{}", failed[0]);
        assert_eq!(failed[1].failure, ToolFailure::Denied, "{}", failed[1]);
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

        let output = save_in(session.path(), &requested.to_string_lossy(), &png(2, 2));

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
        assert!(error.message.contains(NOT_AN_IMAGE), "{error}");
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
}
