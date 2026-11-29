//! `browser`: the built-in browser of `caudra serve`, reached from a `code` snippet through the
//! `browser` module. A session the server hosts reaches it in process; a terminal's session
//! reaches it over the server's socket while the server runs.

use std::borrow::Cow;
use std::fs;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::{
    AGENT_PROTOCOL_VERSION, AgentCall, AgentReply, AgentRequest, DownloadedFile, MAX_HTML_BYTES,
    PageHtml,
};
use caudra_browser::marks::JPEG;
use caudra_browser::prerender::NetworkRules;
use caudra_config::Feature;
use futures_lite::future;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use workcell_mcp_web::{
    MAX_EXTRACTED_TEXT_BYTES, MAX_PDF_RESPONSE_BYTES, NativePdfExtractor, PageRenderer,
    PdfExtractor, PrivateAllowlist, RenderError, RenderRequest, RenderedPage,
    extract_html_for_prompt, normalize_pdf_text, truncate_model_output,
};

use crate::browser_run::{Driver, RunSpec, SideComposer, Sleep};
use crate::scratch;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionScopes, Tool,
    ToolEffect, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext};
use crate::types::{AgentEvent, TextOutput, ToolOutput};

pub const NAME: &str = "browser";
pub const DESCRIPTION: &str = "Drive the built-in browser of `caudra serve` through the `browser` module in the code tool: `await browser.open(url)`, then `observe`, `perform`, `read`, `screenshot` and the rest, or `run` a goal that the decision engine drives step by step. See `help(\"browser\")` in a snippet.";
pub const UNAVAILABLE: &str = "browser is unavailable: it needs `[experimental] serve`, and a `caudra serve` running for this state directory";
const ACTION_FIELD: &str = "action";
const PATH_FIELD: &str = "path";
const PNG_FIELD: &str = "png";
const BYTES_FIELD: &str = "bytes";
const TAB_FIELD: &str = "tab";
const SCREENSHOT_ACTION: &str = "screenshot";
const PATH_REQUIRED: &str = "screenshot needs `path`, where to save the PNG";
const PATH_ONLY_FOR_SCREENSHOT: &str = "`path` is for screenshot only";
const NO_IMAGE: &str = "the browser answered a screenshot without an image";
const NO_LOCAL_SCRATCH: &str = "observe saves marks and crops to this machine's scratch directory, and this session's tools run on another machine";
const PDF_TOO_LARGE: &str = "the download is larger than read takes";
const NOT_A_PDF: &str = "read takes PDF downloads only";
const PDF_UNREADABLE: &str = "the PDF text could not be extracted";
const PDF_TOO_SLOW: &str = "the PDF text was not extracted";
/// Webfetch's default deadline for a whole fetch.
const PDF_READ_TIMEOUT: Duration = Duration::from_secs(30);
const READ_ACTION: &str = "read";
const RUN_ACTION: &str = "run";
const STEP_ACTION: &str = "step";
const IMAGES_DIRECTORY: &str = "browser";
const MARKS_FIELD: &str = "marks";
const CROPS_FIELD: &str = "crops";
const DATA_FIELD: &str = "data";
const MIME_FIELD: &str = "mime";
const PDF_MAGIC: &[u8] = b"%PDF-";
const MIB: usize = 1024 * 1024;
const ACTIONS: &[&str] = &[
    "status",
    "open",
    "navigate",
    "observe",
    "perform",
    READ_ACTION,
    SCREENSHOT_ACTION,
    "evaluate",
    "console",
    "network",
    "wait_for",
    "dialog",
    RUN_ACTION,
    STEP_ACTION,
];
const OPS: &[&str] = &[
    "click",
    "type",
    "select",
    "press",
    "scroll_up",
    "scroll_down",
    "wait",
];
const FORMATS: &[&str] = &["markdown", "text"];
const DRIVERS: &[&str] = &["auto", "decisions", "agent"];
const IMAGE_MODES: &[&str] = &["auto", "off"];

static ACTION_PARAM: ParamSchema = ParamSchema::Enum {
    variants: ACTIONS,
    description: "What to do.",
};
static TAB_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Tab id from status or open; the active tab when omitted.",
};
static URL_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "http, https, data: or about:blank URL, for open, navigate and the start of a run; part of the URL to wait for, for wait_for.",
};
static MARKS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Bool,
    description: "Whether observe also saves the viewport with a numbered box on each element in view.",
};
static CROP_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "An element id.",
};
static CROPS_PARAM: ParamSchema = ParamSchema::Array {
    items: &CROP_PARAM,
    description: "Element ids observe also saves an image of, up to 8.",
};
static OP_PARAM: ParamSchema = ParamSchema::Enum {
    variants: OPS,
    description: "What perform does.",
};
static ELEMENT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Element id from the latest observe, such as e12, for perform; the page when omitted.",
};
static GUARD_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "The element's guard from the same observe, for perform.",
};
static VALUE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For perform: the text to type, the option to select, the key to press (Enter by default), or the most milliseconds to wait.",
};
static FORMAT_PARAM: ParamSchema = ParamSchema::Enum {
    variants: FORMATS,
    description: "What read returns: markdown when omitted, or text.",
};
static DOWNLOAD_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Guid of a finished PDF download from status, for read in place of a tab.",
};
static EXPRESSION_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "JavaScript expression to evaluate in the page, for evaluate.",
};
static TEXT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Text to wait for, for wait_for; the prompt's answer, for dialog; the text of the field a resumed run stopped on, for run and step.",
};
static GOAL_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "What run and step drive the page toward, such as \"subscribe with the email in inputs\".",
};
static INPUTS_PARAM: ParamSchema = ParamSchema::Any {
    description: "Object of up to 32 named strings a run types into fields, such as {\"email\": \"...\"}. The engine gets the names, and sees a value once a field other than a password or one-time code field shows it.",
};
static DRIVER_PARAM: ParamSchema = ParamSchema::Enum {
    variants: DRIVERS,
    description: "Who picks each step of run and step: `[browser] driver` when omitted.",
};
static MAX_STEPS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Most actions one run call takes, 60 by default.",
};
static MAX_DECISIONS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Most decision requests one run call makes, 120 by default.",
};
static ORIGIN_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "An origin, such as https://example.com.",
};
static ALLOWED_ORIGINS_PARAM: ParamSchema = ParamSchema::Array {
    items: &ORIGIN_PARAM,
    description: "Origins a run may act on; it stops on a page elsewhere.",
};
static IMAGES_PARAM: ParamSchema = ParamSchema::Enum {
    variants: IMAGE_MODES,
    description: "Whether the decision engine also sees the page: `auto` when the endpoint takes images, or `off`.",
};
static RESUME_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Run id to resume, from a run or step result.",
};
static GUIDANCE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Advice a resumed run adds to its goal.",
};
static SELECTOR_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "CSS selector to wait for, for wait_for.",
};
static TIMEOUT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Most milliseconds wait_for waits, up to 60000.",
};
static ACCEPT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Bool,
    description: "Whether dialog accepts the open JavaScript dialog.",
};
static PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Where screenshot saves the PNG, relative to the project unless absolute.",
};
static PROFILE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Named profile from status to open the tab in, for open; the project's profile when omitted.",
};
static INCOGNITO_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Bool,
    description: "Whether open uses a throwaway context that shares no cookies or storage and is gone once the tab closes.",
};
static PROPERTIES: &[Property] = &[
    (ACTION_FIELD, &ACTION_PARAM, true, &[]),
    (TAB_FIELD, &TAB_PARAM, false, &[]),
    ("url", &URL_PARAM, false, &[]),
    (MARKS_FIELD, &MARKS_PARAM, false, &[]),
    (CROPS_FIELD, &CROPS_PARAM, false, &[]),
    ("op", &OP_PARAM, false, &[]),
    ("element", &ELEMENT_PARAM, false, &[]),
    ("guard", &GUARD_PARAM, false, &[]),
    ("value", &VALUE_PARAM, false, &[]),
    ("format", &FORMAT_PARAM, false, &[]),
    ("download", &DOWNLOAD_PARAM, false, &[]),
    ("expression", &EXPRESSION_PARAM, false, &[]),
    ("text", &TEXT_PARAM, false, &[]),
    ("selector", &SELECTOR_PARAM, false, &[]),
    ("timeout_ms", &TIMEOUT_PARAM, false, &[]),
    ("accept", &ACCEPT_PARAM, false, &[]),
    (PATH_FIELD, &PATH_PARAM, false, &[]),
    ("profile", &PROFILE_PARAM, false, &[]),
    ("incognito", &INCOGNITO_PARAM, false, &[]),
    ("goal", &GOAL_PARAM, false, &[]),
    ("inputs", &INPUTS_PARAM, false, &[]),
    ("driver", &DRIVER_PARAM, false, &[]),
    ("max_steps", &MAX_STEPS_PARAM, false, &[]),
    ("max_decisions", &MAX_DECISIONS_PARAM, false, &[]),
    ("allowed_origins", &ALLOWED_ORIGINS_PARAM, false, &[]),
    ("images", &IMAGES_PARAM, false, &[]),
    ("resume", &RESUME_PARAM, false, &[]),
    ("guidance", &GUIDANCE_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: true,
};

/// What the agent's calls await: the server's reply.
pub type Answer = Pin<Box<dyn Future<Output = AgentReply> + Send>>;

/// How this process's sessions reach the server's browsers.
pub trait BrowserReach: Send + Sync {
    fn call(&self, call: AgentCall) -> Answer;
    /// Why no call can succeed now, with what fixes it, as far as is known without making one.
    fn unavailable(&self) -> Option<String>;
}

static REACH: RwLock<Option<Arc<dyn BrowserReach>>> = RwLock::new(None);

/// Makes `reach` the way this process's sessions reach a browser, in place of any before it.
pub fn install(reach: Arc<dyn BrowserReach>) {
    *REACH.write().unwrap_or_else(PoisonError::into_inner) = Some(reach);
}

fn reach() -> Option<Arc<dyn BrowserReach>> {
    REACH.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Why the `browser` module cannot answer in `ctx`'s session, `None` when it can.
pub fn unavailable(ctx: &ToolContext) -> Option<String> {
    if !ctx.config.features.enabled(Feature::Serve) {
        return Some(UNAVAILABLE.to_owned());
    }
    match reach() {
        Some(reach) => reach.unavailable(),
        None => Some(UNAVAILABLE.to_owned()),
    }
}

pub struct BrowserTool;

impl Tool for BrowserTool {
    fn name(&self) -> &str {
        NAME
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

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let Value::Object(mut fields) = validate(&SCHEMA, input.clone())? else {
            return Err(ParseError::custom("input must be an object"));
        };
        let path = fields
            .remove(PATH_FIELD)
            .and_then(|path| path.as_str().map(str::to_owned));
        let screenshot =
            fields.get(ACTION_FIELD).and_then(Value::as_str) == Some(SCREENSHOT_ACTION);
        let save_to = match (screenshot, path) {
            (true, Some(path)) => Some(path),
            (true, None) => return Err(ParseError::custom(PATH_REQUIRED)),
            (false, Some(_)) => return Err(ParseError::custom(PATH_ONLY_FOR_SCREENSHOT)),
            (false, None) => None,
        };
        let request = match fields.get(ACTION_FIELD).and_then(Value::as_str) {
            Some(READ_ACTION) => {
                fields.remove(ACTION_FIELD);
                Request::Read(parsed(fields)?)
            }
            Some(action @ (RUN_ACTION | STEP_ACTION)) => {
                let once = action == STEP_ACTION;
                fields.remove(ACTION_FIELD);
                Request::Run {
                    spec: parsed(fields)?,
                    once,
                }
            }
            _ => Request::Agent(parsed(fields)?),
        };
        Ok(Box::new(BrowserCall { request, save_to }))
    }
}

fn parsed<T: DeserializeOwned>(fields: Map<String, Value>) -> Result<T, ParseError> {
    serde_json::from_value(Value::Object(fields))
        .map_err(|error| ParseError::custom(error.to_string()))
}

enum Request {
    Agent(AgentRequest),
    Read(Read),
    /// `run`, or `step` when `once`: the decision engine drives the page toward a goal.
    Run {
        spec: RunSpec,
        once: bool,
    },
}

/// A `read`: the agent extracts what the page or PDF says, after the server sent it over.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    #[serde(default)]
    tab: Option<String>,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    download: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    #[default]
    Markdown,
    Text,
}

struct BrowserCall {
    request: Request,
    /// Where a screenshot goes, and only a screenshot has one.
    save_to: Option<String>,
}

impl ToolInvocation for BrowserCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(header(&self.request)))
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        let read_only = match &self.request {
            Request::Agent(request) => request.is_read_only() && self.save_to.is_none(),
            Request::Read(_) => true,
            Request::Run { .. } => false,
        };
        match read_only {
            true => ToolEffect::ReadOnly,
            false => registered,
        }
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(
            self.save_to.clone().map(PermissionScopes::single),
        ))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let answer = match self.request {
                Request::Agent(request @ AgentRequest::Observe { .. }) => {
                    observe(ctx, request).await
                }
                Request::Agent(request) => ask(ctx, request).await,
                Request::Read(read) => self::read(ctx, read).await,
                Request::Run { spec, once } => drive(ctx, spec, once).await,
            };
            let (answer, written) = match (answer, self.save_to) {
                (Ok(shot), Some(path)) => {
                    let saving = ctx.permissions.project_cwd().join(path);
                    let written = saving.to_string_lossy().into_owned();
                    (
                        smol::unblock(move || save(shot, &saving)).await,
                        Some(written),
                    )
                }
                (answer, _) => (answer, None),
            };
            match answer {
                Ok(value) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value.clone());
                    }
                    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                    ToolExecResult::from(Ok(ToolOutput::Plain(TextOutput::of_kind(text, NAME))))
                        .with_written_path(written)
                }
                Err(message) => ToolExecResult::failed(ToolFailure::Other, message),
            }
        })
    }
}

/// Sends `request` to the browser of the session's project and returns the server's answer.
pub(crate) async fn ask(ctx: &ToolContext, request: AgentRequest) -> Result<Value, String> {
    let reach = reach().ok_or(UNAVAILABLE)?;
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: ctx.permissions.project_cwd(),
        session: ctx.session_id.as_ref().map(ToString::to_string),
        request,
    };
    reach.call(call).await.into()
}

/// The browser `webfetch` renders a low-signal page in when `ctx`'s session can reach one.
pub fn page_renderer(ctx: &ToolContext) -> Option<Arc<dyn PageRenderer>> {
    unavailable(ctx).is_none().then(|| {
        Arc::new(Prerenderer {
            directory: ctx.permissions.project_cwd(),
        }) as Arc<dyn PageRenderer>
    })
}

/// Renders pages in a throwaway context of the browser of the project at `directory`.
struct Prerenderer {
    directory: PathBuf,
}

#[async_trait]
impl PageRenderer for Prerenderer {
    async fn render(&self, request: RenderRequest) -> Result<RenderedPage, RenderError> {
        let reach = reach().ok_or_else(|| RenderError(UNAVAILABLE.to_owned()))?;
        let call = AgentCall {
            version: AGENT_PROTOCOL_VERSION,
            directory: self.directory.clone(),
            session: None,
            request: AgentRequest::Prerender {
                url: request.url.to_string(),
                rules: NetworkRules {
                    policy: request.policy,
                    allowlist: PrivateAllowlist::clone(&request.allowlist),
                },
                timeout_ms: u64::try_from(request.timeout.as_millis()).unwrap_or(u64::MAX),
            },
        };
        let answer: Result<Value, String> = reach.call(call).await.into();
        let page = answer.and_then(|page| {
            serde_json::from_value::<PageHtml>(page).map_err(|error| error.to_string())
        });
        match page {
            Ok(page) => Ok(RenderedPage {
                url: Url::parse(&page.url).unwrap_or(request.url),
                html: page.html,
                truncated: page.truncated,
            }),
            Err(error) => {
                tracing::debug!(url = %request.url, %error, "webfetch kept the fetched page, the browser did not render it");
                Err(RenderError(error))
            }
        }
    }
}

/// Runs or resumes a decision-driven run, telling the card of the call that started it each step.
async fn drive(ctx: &ToolContext, spec: RunSpec, once: bool) -> Result<Value, String> {
    let reach = reach().ok_or(UNAVAILABLE)?;
    let events = ctx.event_tx.clone();
    let card = ctx
        .local_root_tool_use_id
        .clone()
        .or_else(|| ctx.tool_use_id.clone());
    let driver = Driver {
        reach,
        directory: ctx.permissions.project_cwd(),
        decisions: ctx.permissions.decisions(),
        composer: Arc::new(SideComposer {
            provider: Arc::clone(&ctx.chat_provider),
            model: Arc::clone(&ctx.chat_model),
            timeouts: ctx.timeouts,
            model_policy: Arc::clone(&ctx.model_policy),
            cancel: ctx.cancel.clone(),
            events: ctx.event_tx.clone(),
        }),
        progress: Box::new(move |annotation| {
            if let Some(id) = card.clone() {
                events.try_send(AgentEvent::ToolAnnotation { id, annotation });
            }
        }),
        configured: ctx.config.browser.driver.unwrap_or_default(),
        session: ctx.session_id.as_ref().map(ToString::to_string),
        clock: Arc::new(Sleep),
    };
    let answer = driver.call(spec, once).await;
    (driver.progress)(String::new());
    answer
}

/// Writes a screenshot's PNG to `path` and answers with where, in place of the image.
fn save(shot: Value, path: &Path) -> Result<Value, String> {
    let Value::Object(mut fields) = shot else {
        return Err(NO_IMAGE.to_owned());
    };
    let png = fields
        .remove(PNG_FIELD)
        .and_then(|png| png.as_str().map(|png| STANDARD.decode(png)))
        .ok_or(NO_IMAGE)?
        .map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    fs::write(path, &png).map_err(|error| format!("{}: {error}", path.display()))?;
    fields.insert(PATH_FIELD.to_owned(), json!(path));
    fields.insert(BYTES_FIELD.to_owned(), json!(png.len()));
    Ok(Value::Object(fields))
}

/// Observes, and saves the images the observation holds to the scratch directory, answering with
/// where each went in place of its bytes.
async fn observe(ctx: &ToolContext, request: AgentRequest) -> Result<Value, String> {
    let observed = ask(ctx, request).await?;
    if observed.get(MARKS_FIELD).is_none() && observed.get(CROPS_FIELD).is_none() {
        return Ok(observed);
    }
    let directory = scratch::local_dir()
        .ok_or(NO_LOCAL_SCRATCH)?
        .join(IMAGES_DIRECTORY);
    smol::unblock(move || save_images(observed, &directory)).await
}

fn save_images(mut observed: Value, directory: &Path) -> Result<Value, String> {
    fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    let tab = file_safe(observed[TAB_FIELD].as_str().unwrap_or_default());
    if let Some(marks) = observed.get_mut(MARKS_FIELD) {
        save_image(marks, &directory.join(format!("{tab}-marks")))?;
    }
    for crop in observed
        .get_mut(CROPS_FIELD)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let element = file_safe(crop["element"].as_str().unwrap_or_default());
        save_image(crop, &directory.join(format!("{tab}-{element}")))?;
    }
    Ok(observed)
}

/// Writes `image`'s bytes to `stem` with the extension its type takes, and puts the path in
/// place of the bytes.
fn save_image(image: &mut Value, stem: &Path) -> Result<(), String> {
    let extension = match image[MIME_FIELD].as_str() == Some(JPEG) {
        true => "jpg",
        false => "png",
    };
    let Some(fields) = image.as_object_mut() else {
        return Err(NO_IMAGE.to_owned());
    };
    let bytes = fields
        .remove(DATA_FIELD)
        .and_then(|data| data.as_str().map(|data| STANDARD.decode(data)))
        .ok_or(NO_IMAGE)?
        .map_err(|error| error.to_string())?;
    let path = stem.with_extension(extension);
    fs::write(&path, bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    fields.insert(PATH_FIELD.to_owned(), json!(path));
    Ok(())
}

fn file_safe(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// What the page or the PDF download `read` names says, extracted as webfetch extracts a page.
async fn read(ctx: &ToolContext, read: Read) -> Result<Value, String> {
    let undecodable = |error: serde_json::Error| error.to_string();
    match read.download {
        Some(guid) => {
            let file: DownloadedFile =
                serde_json::from_value(ask(ctx, AgentRequest::Download { guid }).await?)
                    .map_err(undecodable)?;
            let deadline = async {
                smol::Timer::after(PDF_READ_TIMEOUT).await;
                Err(format!(
                    "{PDF_TOO_SLOW} in {} seconds",
                    PDF_READ_TIMEOUT.as_secs()
                ))
            };
            future::or(smol::unblock(move || read_pdf(file)), deadline).await
        }
        None => {
            let page: PageHtml =
                serde_json::from_value(ask(ctx, AgentRequest::Html { tab: read.tab }).await?)
                    .map_err(undecodable)?;
            Ok(smol::unblock(move || read_page(page, read.format)).await)
        }
    }
}

fn read_page(page: PageHtml, format: Format) -> Value {
    let extracted = extract_html_for_prompt(&page.html, format == Format::Markdown, &page.url);
    let cut = page
        .truncated
        .then(|| format!("the first {} MiB of the page", MAX_HTML_BYTES / MIB));
    let bounded = truncate_model_output(&extracted.output, cut.as_deref());
    json!({
        "tab": page.tab,
        "url": page.url,
        "title": extracted.title.unwrap_or(page.title),
        "content": bounded.text,
        "format": format,
        "low_signal": extracted.low_signal,
        "truncated": bounded.truncated,
        "untrusted": true,
    })
}

fn read_pdf(file: DownloadedFile) -> Result<Value, String> {
    let unreadable = |error: std::io::Error| format!("{}: {error}", file.path.display());
    let size = fs::metadata(&file.path).map_err(unreadable)?.len();
    if size > MAX_PDF_RESPONSE_BYTES as u64 {
        return Err(format!(
            "{PDF_TOO_LARGE}: {} MiB at most",
            MAX_PDF_RESPONSE_BYTES / MIB
        ));
    }
    let bytes = fs::read(&file.path).map_err(unreadable)?;
    if !bytes.starts_with(PDF_MAGIC) {
        return Err(NOT_A_PDF.to_owned());
    }
    let extracted = catch_unwind(AssertUnwindSafe(|| NativePdfExtractor.extract(&bytes)))
        .ok()
        .and_then(Result::ok)
        .ok_or(PDF_UNREADABLE)?;
    let cut = extracted.truncated.then(|| {
        format!(
            "the first {} MiB of the PDF text",
            MAX_EXTRACTED_TEXT_BYTES / MIB
        )
    });
    let bounded = truncate_model_output(&normalize_pdf_text(&extracted.text), cut.as_deref());
    Ok(json!({
        "download": file.guid,
        "name": file.name,
        "url": file.url,
        "title": extracted.title,
        "content": bounded.text,
        "format": Format::Text,
        "pages": extracted.page_count,
        "truncated": bounded.truncated,
        "untrusted": true,
    }))
}

fn header(request: &Request) -> String {
    let value = match request {
        Request::Agent(request) => serde_json::to_value(request).unwrap_or_default(),
        Request::Read(read) => {
            json!({ ACTION_FIELD: READ_ACTION, TAB_FIELD: read.tab, "download": read.download })
        }
        Request::Run { spec, once } => json!({
            ACTION_FIELD: if *once { STEP_ACTION } else { RUN_ACTION },
            "goal": spec.goal,
            "resume": spec.resume,
        }),
    };
    let action = value[ACTION_FIELD].as_str().unwrap_or(NAME);
    match [
        "goal",
        "resume",
        "url",
        "element",
        "expression",
        "download",
        TAB_FIELD,
    ]
    .iter()
    .find_map(|field| value[*field].as_str())
    {
        Some(detail) => format!("{action} {detail}"),
        None => action.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;

    use caudra_config::FeatureFlags;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_mcp_web::UrlPolicy;

    use super::*;
    use crate::AgentMode;
    use crate::code::hosted::HostedCall;
    use crate::code::module::HostModule;
    use crate::code::tool_module::ToolModule;
    use crate::tools::test_support::stub_ctx;

    const NO_SERVER: &str = "no server runs";
    const SHOT_FILE: &str = "shots/page.png";
    const PNG: &[u8] = b"\x89PNG fixture";
    const TAB: &str = "8A1F";
    const CALLED_AS: &str = "browser.screenshot";
    const URL: &str = "https://example.com/";
    const PROFILE: &str = "work";
    const GUID: &str = "5d1f";
    const PAGE_TITLE: &str = "Article";
    /// An article as Chromium hands it over once the page's script wrote it.
    const RENDERED_ARTICLE: &str = "<html><head><title>Article</title></head><body><nav><a href=\"/\">Home</a></nav><main><article><h1>Rendered story</h1><p>The script wrote this story once the page loaded, long after the server sent an empty main element.</p><p>Readers who fetch the raw page see nothing, while the browser sees every paragraph the script added to the article.</p><p>That is why read asks the browser for its HTML rather than fetching the address again.</p></article></main></body></html>";
    const STORY_HEADING: &str = "# Rendered story";
    const NAV_ONLY: &str = "<html><head><title>Menu</title></head><body><nav><a href=\"/a\">A</a> <a href=\"/b\">B</a></nav></body></html>";
    const PDF_WORDS: &str = "Quarterly figures";
    const PNG_BYTES: &[u8] = b"\x89PNG marks";
    const JPEG_BYTES: &[u8] = b"\xFF\xD8 crop";
    const RENDER_MILLIS: u64 = 3_000;

    /// Every test installs its own reach in the one process-wide slot, so they take turns.
    static SLOT: Mutex<()> = Mutex::new(());

    struct Fake {
        reason: Option<&'static str>,
        reply: AgentReply,
        calls: Mutex<Vec<AgentCall>>,
    }

    impl BrowserReach for Fake {
        fn call(&self, call: AgentCall) -> Answer {
            self.calls.lock().unwrap().push(call);
            let reply = self.reply.clone();
            Box::pin(async move { reply })
        }

        fn unavailable(&self) -> Option<String> {
            self.reason.map(str::to_owned)
        }
    }

    fn installed(
        reason: Option<&'static str>,
        reply: AgentReply,
    ) -> (Arc<Fake>, MutexGuard<'static, ()>) {
        let turn = SLOT.lock().unwrap_or_else(PoisonError::into_inner);
        let fake = Arc::new(Fake {
            reason,
            reply,
            calls: Mutex::default(),
        });
        install(Arc::clone(&fake) as Arc<dyn BrowserReach>);
        (fake, turn)
    }

    fn served_ctx(serve: bool) -> ToolContext {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.config.features = match serve {
            true => FeatureFlags::all(),
            false => FeatureFlags::default(),
        };
        super::super::register(&ctx.registry, ctx.config.features).unwrap();
        ctx
    }

    #[test_case(false, None, Some(UNAVAILABLE) ; "serve_off")]
    #[test_case(true, Some(NO_SERVER), Some(NO_SERVER) ; "no_server_reachable")]
    #[test_case(true, None, None ; "server_reachable_with_a_browser")]
    fn the_module_answers_only_with_serve_on_and_a_server_reachable(
        serve: bool,
        reach_says: Option<&'static str>,
        unavailable: Option<&str>,
    ) {
        let (_fake, _turn) = installed(reach_says, AgentReply::Ok(json!({})));
        let ctx = served_ctx(serve);

        assert_eq!(
            ToolModule::browser(&ctx).unavailable().as_deref(),
            unavailable
        );
    }

    #[test_case(json!({"action": "install"}) ; "install_action")]
    #[test_case(json!({"action": "status", "flavor": "full", "consent": true}) ; "consent_fields")]
    #[test_case(json!({"action": "html"}) ; "raw_html")]
    #[test_case(json!({"action": "download", "guid": GUID}) ; "download_path")]
    #[test_case(json!({"action": "read", "op": "click"}) ; "read_with_a_perform_field")]
    #[test_case(json!({"action": "prerender", "url": URL}) ; "prerender")]
    fn the_agent_cannot_ask_for_a_download(input: Value) {
        assert!(BrowserTool.parse(&input).is_err());
    }

    #[test_case(json!({"action": "screenshot"}), PATH_REQUIRED ; "screenshot_without_path")]
    #[test_case(json!({"action": "observe", "path": SHOT_FILE}), PATH_ONLY_FOR_SCREENSHOT ; "path_off_screenshot")]
    fn only_a_screenshot_takes_a_path(input: Value, error: &str) {
        let Err(refusal) = BrowserTool.parse(&input) else {
            panic!("{input} parsed");
        };
        assert!(refusal.to_string().contains(error), "{refusal}");
    }

    #[test_case(json!({"action": "observe", "marks": true}), ToolEffect::ReadOnly ; "observe_reads")]
    #[test_case(json!({"action": "read", "format": "text"}), ToolEffect::ReadOnly ; "read_reads")]
    #[test_case(json!({"action": "console"}), ToolEffect::ReadOnly ; "console_reads")]
    #[test_case(json!({"action": "evaluate", "expression": "1"}), ToolEffect::Mutating ; "evaluate_changes")]
    #[test_case(json!({"action": "perform", "op": "click", "element": "e1", "guard": "g"}), ToolEffect::Mutating ; "perform_changes")]
    #[test_case(json!({"action": "screenshot", "path": SHOT_FILE}), ToolEffect::Mutating ; "screenshot_writes")]
    fn calls_that_change_something_ask_like_any_change(input: Value, effect: ToolEffect) {
        let call = BrowserTool.parse(&input).unwrap();

        assert_eq!(call.call_effect(ToolEffect::Mutating), effect);
    }

    #[test]
    fn a_screenshot_lands_in_a_file_and_the_snippet_gets_its_path() {
        let project = TempDir::new().unwrap();
        let path = project.path().join(SHOT_FILE);
        let (fake, _turn) = installed(
            None,
            AgentReply::Ok(json!({"tab": TAB, PNG_FIELD: STANDARD.encode(PNG)})),
        );
        let mut ctx = served_ctx(true);
        let hosted = HostedCall::new(NAME, CALLED_AS.to_owned());
        ctx.hosted = Some(hosted.clone());
        let call = BrowserTool
            .parse(&json!({"action": "screenshot", "tab": TAB, "path": path}))
            .unwrap();

        let result = smol::block_on(call.execute(&ctx));

        assert!(!result.is_error, "{:?}", result.output);
        assert_eq!(fs::read(&path).unwrap(), PNG);
        assert_eq!(
            hosted.take(),
            Some(json!({"tab": TAB, PATH_FIELD: path, BYTES_FIELD: PNG.len()}))
        );
        assert_eq!(
            fake.calls.lock().unwrap()[0].request,
            AgentRequest::Screenshot {
                tab: Some(TAB.to_owned())
            }
        );
    }

    #[test]
    fn an_open_names_its_profile_and_incognito() {
        let (fake, _turn) = installed(None, AgentReply::Ok(json!({"tab": TAB})));
        let ctx = served_ctx(true);
        let call = BrowserTool
            .parse(&json!({"action": "open", "url": URL, "profile": PROFILE, "incognito": true}))
            .unwrap();

        let result = smol::block_on(call.execute(&ctx));

        assert!(!result.is_error, "{:?}", result.output);
        assert_eq!(
            fake.calls.lock().unwrap()[0].request,
            AgentRequest::Open {
                url: URL.to_owned(),
                profile: Some(PROFILE.to_owned()),
                incognito: true,
            }
        );
    }

    fn page(html: &str) -> AgentReply {
        AgentReply::Ok(json!(PageHtml {
            tab: TAB.to_owned(),
            url: URL.to_owned(),
            title: PAGE_TITLE.to_owned(),
            html: html.to_owned(),
            truncated: false,
            untrusted: true,
        }))
    }

    fn read_with(reply: AgentReply, input: Value) -> (Value, Vec<AgentCall>) {
        let (fake, _turn) = installed(None, reply);
        let mut ctx = served_ctx(true);
        let hosted = HostedCall::new(NAME, READ_ACTION.to_owned());
        ctx.hosted = Some(hosted.clone());
        let result = smol::block_on(BrowserTool.parse(&input).unwrap().execute(&ctx));
        assert!(!result.is_error, "{:?}", result.output);
        let calls = fake.calls.lock().unwrap().clone();
        (hosted.take().unwrap(), calls)
    }

    #[test]
    fn read_extracts_the_markdown_of_the_page_the_browser_rendered() {
        let (read, calls) = read_with(
            page(RENDERED_ARTICLE),
            json!({"action": "read", "tab": TAB}),
        );

        assert_eq!(
            calls[0].request,
            AgentRequest::Html {
                tab: Some(TAB.to_owned())
            }
        );
        let content = read["content"].as_str().unwrap();
        assert!(content.contains(STORY_HEADING), "{content}");
        assert!(!content.contains("Home"), "{content}");
        assert_eq!(
            (
                &read["format"],
                &read["low_signal"],
                &read["untrusted"],
                &read["tab"]
            ),
            (&json!("markdown"), &json!(false), &json!(true), &json!(TAB))
        );
    }

    #[test]
    fn read_of_a_page_with_only_navigation_says_it_found_little() {
        let (read, _) = read_with(page(NAV_ONLY), json!({"action": "read", "format": "text"}));

        assert_eq!(
            (&read["format"], &read["low_signal"]),
            (&json!("text"), &json!(true))
        );
    }

    #[test]
    fn read_of_a_pdf_download_extracts_its_text() {
        let downloads = TempDir::new().unwrap();
        let path = downloads.path().join(GUID);
        fs::write(&path, one_page_pdf(PDF_WORDS)).unwrap();
        let file = DownloadedFile {
            guid: GUID.to_owned(),
            name: "figures.pdf".to_owned(),
            url: URL.to_owned(),
            path,
            untrusted: true,
        };

        let (read, calls) = read_with(
            AgentReply::Ok(json!(file)),
            json!({"action": "read", "download": GUID}),
        );

        assert_eq!(
            calls[0].request,
            AgentRequest::Download {
                guid: GUID.to_owned()
            }
        );
        assert!(
            read["content"].as_str().unwrap().contains(PDF_WORDS),
            "{read}"
        );
        assert_eq!(
            (&read["pages"], &read["download"]),
            (&json!(1), &json!(GUID))
        );
    }

    #[test]
    fn observed_images_land_in_files_and_the_snippet_gets_their_paths() {
        let directory = TempDir::new().unwrap();
        let observed = json!({
            "tab": TAB,
            MARKS_FIELD: { MIME_FIELD: "image/png", "width": 2, "height": 1, DATA_FIELD: STANDARD.encode(PNG_BYTES) },
            CROPS_FIELD: [{ "element": "e4", MIME_FIELD: JPEG, "width": 1, "height": 1, DATA_FIELD: STANDARD.encode(JPEG_BYTES) }],
        });

        let saved = save_images(observed, directory.path()).unwrap();

        let marks = directory.path().join(format!("{TAB}-marks.png"));
        let crop = directory.path().join(format!("{TAB}-e4.jpg"));
        assert_eq!(saved[MARKS_FIELD][PATH_FIELD], json!(marks));
        assert_eq!(saved[CROPS_FIELD][0][PATH_FIELD], json!(crop));
        assert!(saved[MARKS_FIELD].get(DATA_FIELD).is_none());
        assert_eq!(
            (fs::read(marks).unwrap(), fs::read(crop).unwrap()),
            (PNG_BYTES.to_vec(), JPEG_BYTES.to_vec())
        );
    }

    /// A one-page PDF that shows `words`.
    fn one_page_pdf(words: &str) -> Vec<u8> {
        let stream = format!("BT /F1 18 Tf 72 720 Td ({words}) Tj ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let xref = pdf.len();
        let size = objects.len() + 1;
        pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n")
                .as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_refusal_reaches_the_agent_in_the_servers_words() {
        let (_fake, _turn) = installed(None, AgentReply::Error(NO_SERVER.to_owned()));
        let ctx = served_ctx(true);
        let call = BrowserTool.parse(&json!({"action": "status"})).unwrap();

        let result = smol::block_on(call.execute(&ctx));

        assert!(result.is_error);
        assert_eq!(result.output.unwrap_err(), NO_SERVER);
    }

    #[test_case(false, None, false ; "serve_off")]
    #[test_case(true, Some(NO_SERVER), false ; "no_server_reachable")]
    #[test_case(true, None, true ; "server_reachable_with_a_browser")]
    fn webfetch_gets_a_renderer_only_where_a_browser_answers(
        serve: bool,
        reach_says: Option<&'static str>,
        renders: bool,
    ) {
        let (_fake, _turn) = installed(reach_says, AgentReply::Ok(json!({})));

        assert_eq!(page_renderer(&served_ctx(serve)).is_some(), renders);
    }

    fn render_request() -> RenderRequest {
        RenderRequest {
            url: Url::parse(URL).unwrap(),
            policy: UrlPolicy::PublicInternet,
            allowlist: Arc::new(PrivateAllowlist::default()),
            timeout: Duration::from_millis(RENDER_MILLIS),
            cancellation: Default::default(),
        }
    }

    #[test]
    fn a_render_asks_the_server_to_prerender_under_the_fetchs_rules() {
        let page = PageHtml {
            tab: TAB.to_owned(),
            url: URL.to_owned(),
            title: PAGE_TITLE.to_owned(),
            html: RENDERED_ARTICLE.to_owned(),
            truncated: true,
            untrusted: true,
        };
        let (fake, _turn) = installed(None, AgentReply::Ok(json!(page)));
        let renderer = page_renderer(&served_ctx(true)).unwrap();

        let rendered = smol::block_on(renderer.render(render_request())).unwrap();

        assert_eq!(
            (
                rendered.url.as_str(),
                rendered.html.as_str(),
                rendered.truncated
            ),
            (URL, RENDERED_ARTICLE, true)
        );
        let calls = fake.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|call| &call.request).collect::<Vec<_>>(),
            [&AgentRequest::Prerender {
                url: URL.to_owned(),
                rules: NetworkRules {
                    policy: UrlPolicy::PublicInternet,
                    allowlist: PrivateAllowlist::default(),
                },
                timeout_ms: RENDER_MILLIS,
            }]
        );
    }

    #[test]
    fn a_render_the_server_refuses_fails_in_its_words() {
        let (_fake, _turn) = installed(None, AgentReply::Error(NO_SERVER.to_owned()));
        let renderer = page_renderer(&served_ctx(true)).unwrap();

        let failed = smol::block_on(renderer.render(render_request())).unwrap_err();

        assert_eq!(failed.0, NO_SERVER);
    }
}
