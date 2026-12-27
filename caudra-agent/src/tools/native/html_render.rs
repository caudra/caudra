use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::AgentRequest;
use caudra_browser::render::{Frame, MAX_SIDE, MIN_SIDE, SIZE_REFUSED, Theme};
use caudra_config::limits::LimitPart;
use caudra_config::spaces::SpaceContext;
use caudra_storage::media::{MediaHash, MediaStore, StoredMedia};
use caudra_storage::{StateDir, atomic_write_permissions};
use serde_json::{Value, json};
use url::Url;

use crate::code::render;
use crate::scratch;
use crate::tools::native::browser;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext};
use crate::types::{RenderDisplay, ToolOutput};

mod svg;
mod visuals;

pub const NAME: &str = "html_render";
pub const DESCRIPTION: &str = "Publish a standalone SVG, interactive chart, sortable table or HTML page through the code tool's render module. Check a draft or stored render with render.screenshot. Each file can be up to 2 MiB.";
pub const UNAVAILABLE: &str =
    "render is unavailable. Use the TUI or an ACP client with caudra/structuredOutput enabled.";
pub const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_TITLE: &str = "HTML preview";
pub const SELF_MEDIA_PREFIX: &str = "/api/n/self/media/";
const MAX_TITLE_BYTES: usize = 256;
const PREVIEW_FILE_MODE: u32 = 0o600;
const RENDERS_DIRECTORY: &str = "renders";
const HTML_EXTENSION: &str = "html";
const SVG_EXTENSION: &str = "svg";
const TOO_LARGE: &str =
    "The rendered file exceeds 2 MiB. Reduce the data or use sheet for a large table.";
const INVALID_TITLE: &str = "The title must be at most 256 bytes and contain no control characters";
const HTML_CSP: &str = "default-src 'none'; script-src https: 'unsafe-inline'; style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'";
/// [`HTML_CSP`] without anything from the web.
const OFFLINE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'";
const HASH_MISMATCH: &str = "The preview failed its content hash check";
const SVG_FIELD: &str = "svg";
const CHART_ACTION: &str = "chart";
const TABLE_ACTION: &str = "table";
const SPEC_FIELD: &str = "spec";
const DISPLAY_FIELD: &str = "display";
pub const SVG_TITLE: &str = "SVG preview";
const INVALID_DISPLAY: &str = "Choose display: 'inline' or 'artifact'.";
const ACTION_FIELD: &str = "action";
const SCREENSHOT_ACTION: &str = "screenshot";
const HTML_FIELD: &str = "html";
const MEDIA_FIELD: &str = "media";
const WIDTH_FIELD: &str = "width";
const HEIGHT_FIELD: &str = "height";
const FULL_PAGE_FIELD: &str = "full_page";
const THEME_FIELD: &str = "theme";
const PATH_FIELD: &str = "path";
const PNG_FIELD: &str = "png";
const SCREENSHOT_HEADER: &str = "Page screenshot";
const UNKNOWN_ACTION: &str = "Use svg, chart, table or screenshot, or omit action for HTML.";
const ONE_SOURCE: &str = "render.screenshot needs exactly one of `media`, `html` or `svg`";
const INVALID_MEDIA: &str = "`media` must be the sha256 of a published visual";
const INVALID_FULL_PAGE: &str = "`full_page` must be true or false";
const INVALID_THEME: &str = "`theme` must be \"light\" or \"dark\"";
const NO_LOCAL_SCRATCH: &str = "render.screenshot saves to this machine's scratch directory, and this session's tools run on another machine";
const NO_IMAGE: &str = "the browser answered without an image";

pub struct HtmlRender;

impl Tool for HtmlRender {
    fn name(&self) -> &str {
        NAME
    }
    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": [SCREENSHOT_ACTION, SVG_FIELD, CHART_ACTION, TABLE_ACTION]},
            SVG_FIELD: {"type": "string", "description": "Standalone SVG document with a viewBox"},
            SPEC_FIELD: {"type":"object", "description":"Chart or table options and rows"},
            DISPLAY_FIELD: {"type":"string", "enum":["inline","artifact"]},
            HTML_FIELD: {"type": "string", "description": "HTML source, at most 2 MiB in UTF-8"},
            "title": {"type": "string", "description": "Optional page title, at most 256 bytes"},
            MEDIA_FIELD: {"type": "string", "description": "For screenshot: the sha256 of a published page, in place of html"},
            WIDTH_FIELD: {"type": "integer", "description": "For screenshot: viewport width in pixels"},
            HEIGHT_FIELD: {"type": "integer", "description": "For screenshot: viewport height in pixels"},
            FULL_PAGE_FIELD: {"type": "boolean", "description": "For screenshot: capture the whole page"},
            THEME_FIELD: {"type": "string", "enum": [Theme::Light.name(), Theme::Dark.name()], "description": "For screenshot: the theme the page is told about"}
        }, "additionalProperties": false})
    }
    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }
    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        if input[ACTION_FIELD] == SCREENSHOT_ACTION {
            return Ok(Box::new(ScreenshotCall::parse(input)?));
        }
        Ok(Box::new(RenderCall::parse(input)?))
    }
}

struct RenderCall {
    document: Document,
    title: Option<String>,
    display: RenderDisplay,
}

impl RenderCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input[ACTION_FIELD].as_str();
        let input = match action {
            Some(CHART_ACTION | TABLE_ACTION) => &input[SPEC_FIELD],
            Some(SVG_FIELD) | None => input,
            _ => return Err(ParseError::custom(UNKNOWN_ACTION)),
        };
        let display = match input.get(DISPLAY_FIELD) {
            Some(value) => serde_json::from_value(value.clone())
                .map_err(|_| ParseError::custom(INVALID_DISPLAY))?,
            None if action.is_none() => RenderDisplay::Artifact,
            None => RenderDisplay::Inline,
        };
        let title = input
            .get("title")
            .filter(|value| !value.is_null())
            .map(|value| {
                let title = value
                    .as_str()
                    .ok_or_else(|| ParseError::custom(INVALID_TITLE))?;
                if title.len() > MAX_TITLE_BYTES || title.chars().any(char::is_control) {
                    return Err(ParseError::custom(INVALID_TITLE));
                }
                Ok(title.to_owned())
            })
            .transpose()?;
        let document = match action {
            Some(SVG_FIELD) => Document::svg(
                input[SVG_FIELD]
                    .as_str()
                    .ok_or_else(|| ParseError::custom("svg must be a string"))?,
            ),
            Some(CHART_ACTION) => visuals::chart(input).and_then(|html| Document::html(&html)),
            Some(TABLE_ACTION) => visuals::table(input).and_then(|html| Document::html(&html)),
            _ => {
                let html = input[HTML_FIELD]
                    .as_str()
                    .ok_or_else(|| ParseError::custom("html must be a string"))?;
                match display {
                    RenderDisplay::Inline => Document::html(&visuals::inline(html)),
                    RenderDisplay::Artifact => Document::html(html),
                }
            }
        }
        .map_err(ParseError::custom)?;
        Ok(Self {
            document,
            title,
            display,
        })
    }

    fn publish(self, store: &MediaStore) -> Result<ToolOutput, String> {
        let Self {
            document,
            title,
            display,
        } = self;
        let media = store
            .put(document.page.as_bytes())
            .map_err(|error| error.to_string())?;
        let bytes = media.bytes;
        Ok(match document.view_box {
            Some(view_box) => ToolOutput::SvgRender {
                media,
                bytes,
                title,
                display,
                view_box,
            },
            None => ToolOutput::HtmlRender {
                media,
                bytes,
                title,
                display,
            },
        })
    }
}

#[derive(Debug, PartialEq)]
struct Document {
    page: String,
    view_box: Option<[f64; 4]>,
}

impl Document {
    fn svg(page: &str) -> Result<Self, String> {
        if page.len() > MAX_HTML_BYTES {
            return Err(TOO_LARGE.into());
        }
        let view_box = svg::validate(page)?;
        Ok(Self {
            page: page.to_owned(),
            view_box: Some(view_box),
        })
    }

    fn html(html: &str) -> Result<Self, String> {
        let page = framed(HTML_CSP, html);
        if page.len() > MAX_HTML_BYTES {
            return Err(TOO_LARGE.into());
        }
        Ok(Self {
            page,
            view_box: None,
        })
    }

    /// This document as `space` shows it: a page loads nothing from the web
    /// where websites are limited, since a page can send what it knows with
    /// the address of an image.
    fn held_to(mut self, space: &SpaceContext) -> Result<Self, String> {
        let view = space.current().map_err(|refusal| refusal.to_string())?;
        if view.limits().limits_part(LimitPart::Website)
            && let Some(html) = self.page.strip_prefix(&framed(HTML_CSP, ""))
        {
            self.page = framed(OFFLINE_CSP, html);
        }
        Ok(self)
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.tool_available(NAME)
        && ctx.tool_output_store.is_some()
        && ctx
            .session_id
            .as_ref()
            .is_some_and(|session| render::available(session.id()))
}

impl ToolInvocation for RenderCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(
            self.title
                .as_deref()
                .unwrap_or(if self.document.view_box.is_some() {
                    SVG_TITLE
                } else {
                    DEFAULT_TITLE
                })
                .to_owned(),
        ))
    }
    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            if !available(ctx) {
                return ToolExecResult::failed(ToolFailure::Other, UNAVAILABLE);
            }
            let Some(outputs) = &ctx.tool_output_store else {
                return ToolExecResult::failed(ToolFailure::Other, UNAVAILABLE);
            };
            let store = MediaStore::new(outputs.state_dir());
            let space = ctx.space.clone();
            let mut call = *self;
            let published = smol::unblock(move || {
                call.document = call.document.held_to(&space)?;
                call.publish(&store)
            });
            ToolExecResult::from(published.await)
        })
    }
}

/// `html` as it is stored: under the policy the page itself declares.
fn framed(policy: &str, html: &str) -> String {
    format!(
        "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">{html}"
    )
}

/// The page `store` holds under `hash`, once its bytes still match it.
fn stored_page(store: &MediaStore, hash: &MediaHash) -> Result<String, String> {
    let path = store.path(hash);
    if fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .len()
        > (MAX_HTML_BYTES + framed(HTML_CSP, "").len()) as u64
    {
        return Err(TOO_LARGE.into());
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    if MediaHash::of(&bytes) != *hash {
        return Err(HASH_MISMATCH.into());
    }
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

enum Source {
    Media(MediaHash),
    Draft(Document),
}

struct ScreenshotCall {
    source: Source,
    frame: Frame,
    auto_height: bool,
}

impl ScreenshotCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let given = |field| input.get(field).filter(|value| !value.is_null());
        let source = match (given(MEDIA_FIELD), given(HTML_FIELD), given(SVG_FIELD)) {
            (Some(media), None, None) => Source::Media(
                media
                    .as_str()
                    .and_then(|media| media.parse().ok())
                    .ok_or_else(|| ParseError::custom(INVALID_MEDIA))?,
            ),
            (None, Some(Value::String(html)), None) => {
                Source::Draft(Document::html(html).map_err(ParseError::custom)?)
            }
            (None, None, Some(Value::String(svg))) => {
                Source::Draft(Document::svg(svg).map_err(ParseError::custom)?)
            }
            _ => return Err(ParseError::custom(ONE_SOURCE)),
        };
        let side = |field| {
            given(field)
                .map(|side| {
                    side.as_u64()
                        .and_then(|side| u32::try_from(side).ok())
                        .ok_or_else(|| ParseError::custom(SIZE_REFUSED))
                })
                .transpose()
        };
        let full_page = given(FULL_PAGE_FIELD)
            .map(|full| {
                full.as_bool()
                    .ok_or_else(|| ParseError::custom(INVALID_FULL_PAGE))
            })
            .transpose()?
            .unwrap_or_default();
        let theme = given(THEME_FIELD)
            .map(|theme| {
                serde_json::from_value(theme.clone()).map_err(|_| ParseError::custom(INVALID_THEME))
            })
            .transpose()?
            .unwrap_or_default();
        let frame = Frame::new(side(WIDTH_FIELD)?, side(HEIGHT_FIELD)?, full_page, theme)
            .map_err(ParseError::custom)?;
        Ok(Self {
            source,
            frame,
            auto_height: given(HEIGHT_FIELD).is_none(),
        })
    }
}

impl Source {
    /// The page to draw and the hash that names its screenshot.
    fn page(self, store: &MediaStore) -> Result<(MediaHash, Document), String> {
        match self {
            Self::Media(hash) => {
                let page = stored_page(store, &hash)?;
                let is_html = [HTML_CSP, OFFLINE_CSP]
                    .iter()
                    .any(|policy| page.starts_with(&framed(policy, "")));
                let document = if is_html {
                    Document {
                        page,
                        view_box: None,
                    }
                } else {
                    Document::svg(&page).map_err(|_| INVALID_MEDIA)?
                };
                Ok((hash, document))
            }
            Self::Draft(document) => Ok((MediaHash::of(document.page.as_bytes()), document)),
        }
    }
}

/// One file per page and frame, so asking again replaces the screenshot rather than adding one.
fn screenshot_name(hash: &MediaHash, frame: &Frame) -> String {
    let Frame {
        width,
        height,
        full_page,
        theme,
    } = frame;
    let extent = if *full_page { "-full" } else { "" };
    format!("{hash}-{width}x{height}{extent}-{}.png", theme.name())
}

impl ToolInvocation for ScreenshotCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(SCREENSHOT_HEADER.to_owned()))
    }
    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let Some(outputs) = ctx.tool_output_store.as_ref().filter(|_| available(ctx)) else {
                return ToolExecResult::failed(ToolFailure::Other, UNAVAILABLE);
            };
            let Some(scratch) = scratch::local_dir(ctx.space.shown().space()) else {
                return ToolExecResult::failed(ToolFailure::Other, NO_LOCAL_SCRATCH);
            };
            let store = MediaStore::new(outputs.state_dir());
            let space = ctx.space.clone();
            let ScreenshotCall {
                source,
                mut frame,
                auto_height,
            } = *self;
            let shot = async {
                let (hash, Document { page, view_box }) = smol::unblock(move || {
                    let (hash, document) = source.page(&store)?;
                    Ok::<_, String>((hash, document.held_to(&space)?))
                })
                .await?;
                if auto_height && let Some([_, _, width, height]) = view_box {
                    frame.height = (f64::from(frame.width) * (height / width))
                        .round()
                        .clamp(f64::from(MIN_SIDE), f64::from(MAX_SIDE))
                        as u32;
                }
                let path = scratch
                    .join(RENDERS_DIRECTORY)
                    .join(screenshot_name(&hash, &frame));
                let shot = browser::ask(
                    ctx,
                    AgentRequest::Render {
                        page,
                        frame,
                        svg: view_box.is_some(),
                    },
                )
                .await?;
                smol::unblock(move || save_png(&shot, &path)).await
            };
            match shot.await {
                Ok(saved) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(saved.clone());
                    }
                    let path = saved[PATH_FIELD].as_str().unwrap_or_default().to_owned();
                    ToolExecResult::from(Ok(ToolOutput::SavedImage {
                        text: format!(
                            "Saved a {}x{} screenshot of the page to {path}",
                            saved[WIDTH_FIELD], saved[HEIGHT_FIELD]
                        ),
                        path,
                        media: None,
                        generated: None,
                    }))
                }
                Err(message) => ToolExecResult::failed(ToolFailure::Other, message),
            }
        })
    }
}

/// Writes the PNG of a render's `shot` to `path` and answers with where and how large it is.
fn save_png(shot: &Value, path: &Path) -> Result<Value, String> {
    let png = shot[PNG_FIELD].as_str().ok_or(NO_IMAGE)?.as_bytes();
    let png = STANDARD.decode(png).map_err(|error| error.to_string())?;
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    }
    atomic_write_permissions(path, &png, PREVIEW_FILE_MODE)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(
        json!({ PATH_FIELD: path, WIDTH_FIELD: shot[WIDTH_FIELD], HEIGHT_FIELD: shot[HEIGHT_FIELD] }),
    )
}

pub fn url(media: &StoredMedia) -> String {
    format!("{SELF_MEDIA_PREFIX}{}", media.sha256)
}

/// A local wrapper preserves the iframe sandbox even when opened as a file.
pub fn local_preview(media: &StoredMedia) -> Result<PathBuf, String> {
    let path = preview_path(media, HTML_EXTENSION)?;
    if path.is_file() {
        return Ok(path);
    }
    let state = StateDir::resolve().map_err(|error| error.to_string())?;
    let source = stored_page(&MediaStore::new(&state), &media.sha256)?;
    atomic_write_permissions(&path, wrapper(&source).as_bytes(), PREVIEW_FILE_MODE)
        .map_err(|error| error.to_string())?;
    Ok(path)
}

/// The document that shows `page` in a sandboxed frame. Around a page that loads
/// nothing from the web it has the same policy, so the page cannot open another
/// address in its frame either.
fn wrapper(page: &str) -> String {
    let source = page
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let frame = format!(
        "<meta charset=\"utf-8\"><title>HTML preview</title><iframe sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" style=\"border:0;width:100%;height:98vh\" srcdoc=\"{source}\"></iframe>"
    );
    if page.starts_with(&framed(OFFLINE_CSP, "")) {
        framed(OFFLINE_CSP, &frame)
    } else {
        format!("<!doctype html>{frame}")
    }
}

pub fn local_svg_preview(media: &StoredMedia) -> Result<PathBuf, String> {
    let path = preview_path(media, SVG_EXTENSION)?;
    let state = StateDir::resolve().map_err(|error| error.to_string())?;
    let source = stored_page(&MediaStore::new(&state), &media.sha256)?;
    svg::validate(&source)?;
    atomic_write_permissions(&path, source.as_bytes(), PREVIEW_FILE_MODE)
        .map_err(|error| error.to_string())?;
    Ok(path)
}

fn preview_path(media: &StoredMedia, extension: &str) -> Result<PathBuf, String> {
    let directory = scratch::previews().map_err(|error| error.to_string())?;
    Ok(directory.join(format!("{}.{extension}", media.sha256)))
}

pub fn local_preview_target(target: &str) -> Option<PathBuf> {
    let url = Url::parse(target).ok()?;
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?;
    if path.parent()? != scratch::previews().ok()?
        || !matches!(path.extension()?.to_str()?, HTML_EXTENSION | SVG_EXTENSION)
    {
        return None;
    }
    path.file_stem()?.to_str()?.parse::<MediaHash>().ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::{
        HASH_MISMATCH, HEIGHT_FIELD, HTML_CSP, HTML_FIELD, HtmlRender, INVALID_FULL_PAGE,
        INVALID_MEDIA, INVALID_THEME, MAX_HTML_BYTES, OFFLINE_CSP, ONE_SOURCE, PATH_FIELD,
        PNG_FIELD, RENDERS_DIRECTORY, RenderCall, ScreenshotCall, Source, TOO_LARGE,
        UNKNOWN_ACTION, WIDTH_FIELD, framed, local_preview_target, save_png, screenshot_name, url,
        wrapper,
    };
    use crate::AgentMode;
    use crate::ToolOutput;
    use crate::code::module::HostModule;
    use crate::code::render::RenderHost;
    use crate::code::tool_module::{ToolModule, output_value};
    use crate::scratch;
    use crate::tools::test_support::stub_ctx;
    use crate::tools::{Tool, ToolContext};
    use crate::types::RenderDisplay;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_browser::render::{
        Frame, MAX_FULL_PAGE_HEIGHT, MAX_SIDE, MIN_SIDE, SIZE_REFUSED, Theme,
    };
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::media::{MediaHash, MediaStore};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use serde_json::Value;
    use serde_json::json;
    use std::env;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    const HTML: &str = "<h1>Preview</h1>";
    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 320"><text x="10" y="20">A</text></svg>"#;
    const TITLE: &str = "Preview";
    const MEDIA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const PNG: &[u8] = b"\x89PNG fixture";
    const LIMITED: &str = "limited";

    /// A context that can publish as soon as a [`RenderHost`] shows its
    /// session.
    fn publishing(temp: &TempDir) -> (ToolContext, SessionId) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        super::super::register(&ctx.registry).unwrap();
        let session = SessionId::generate();
        ctx.session_id = Some(SessionRef::from(session));
        let state = StateDir::from_path(temp.path().to_owned());
        ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
        (ctx, session)
    }

    #[test_case(true; "only_generated_preview_paths")]
    #[test_case(false; "other_files_are_refused")]
    fn preview_links_are_confined(preview: bool) {
        let directory = if preview {
            scratch::previews().unwrap()
        } else {
            env::temp_dir()
        };
        let path = directory.join(format!("{}.html", MediaHash::of(HTML.as_bytes())));
        let url = Url::from_file_path(&path).unwrap();
        assert_eq!(local_preview_target(url.as_str()), preview.then_some(path));
    }

    #[test_case(MAX_HTML_BYTES, true; "at_cap")]
    #[test_case(MAX_HTML_BYTES + 1, false; "over_cap")]
    fn html_size_is_bounded(bytes: usize, accepted: bool) {
        let parsed =
            HtmlRender.parse(&json!({"html": "x".repeat(bytes - framed(HTML_CSP, "").len())}));
        assert_eq!(parsed.is_ok(), accepted);
        if let Err(error) = parsed {
            assert!(error.to_string().contains(TOO_LARGE));
        }
    }

    #[test_case((); "stored_and_returned")]
    fn render_stores_html(_: ()) {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_owned()));
        let output = RenderCall::parse(&json!({"html":HTML, "title":TITLE}))
            .unwrap()
            .publish(&store)
            .unwrap();
        let ToolOutput::HtmlRender {
            media,
            title,
            bytes,
            display: RenderDisplay::Artifact,
        } = &output
        else {
            panic!("expected HtmlRender")
        };
        let page = fs::read_to_string(store.path(&media.sha256)).unwrap();
        assert!(page.ends_with(HTML));
        assert!(page.contains(HTML_CSP));
        assert_eq!(*bytes, page.len() as u64);
        assert_eq!(title.as_deref(), Some(TITLE));
        assert_eq!(media.sha256, MediaHash::of(page.as_bytes()));
        assert_eq!(
            output_value(&output).unwrap(),
            json!({"media": media, "url": url(media), "title": TITLE})
        );
    }

    #[test_case(false; "no_capable_client")]
    #[test_case(true; "capable_client")]
    fn module_requires_a_host(host: bool) {
        let temp = TempDir::new().unwrap();
        let (ctx, session) = publishing(&temp);
        let guard = host.then(|| RenderHost::new(session, || true));
        assert_eq!(ToolModule::render(&ctx).unavailable().is_none(), host);
        drop(guard);
        assert!(ToolModule::render(&ctx).unavailable().is_some());
    }

    #[test_case(json!({}), HTML_CSP; "no_limit")]
    #[test_case(json!({"tools": {"except": ["shell"]}}), HTML_CSP; "a_limit_on_tools")]
    #[test_case(json!({"websites": {"only": ["docs.rs"]}}), OFFLINE_CSP; "the_only_websites")]
    #[test_case(json!({"websites": {"except": ["docs.rs"]}}), OFFLINE_CSP; "a_blocked_website")]
    fn a_page_loads_from_the_web_unless_websites_are_limited(limits: Value, policy: &str) {
        let temp = TempDir::new().unwrap();
        let (mut ctx, session) = publishing(&temp);
        let _host = RenderHost::new(session, || true);
        ctx.space = SpaceContext::detached()
            .with_limits(LIMITED, serde_json::from_value(limits).unwrap())
            .unwrap();
        let call = HtmlRender.parse(&json!({"html": HTML})).unwrap();

        let output = smol::block_on(call.execute(&ctx)).output.unwrap();

        let ToolOutput::HtmlRender { media, .. } = output else {
            panic!("expected HtmlRender")
        };
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_owned()));
        let (_, document) = Source::Media(media.sha256).page(&store).unwrap();
        assert_eq!(document.page, framed(policy, HTML));
        let open = ScreenshotCall::parse(&json!({"html": HTML})).unwrap();
        let (_, draft) = open.source.page(&store).unwrap();
        assert_eq!(draft.held_to(&ctx.space).unwrap(), document);
    }

    #[test_case(HTML_CSP, false; "a_page_from_the_web")]
    #[test_case(OFFLINE_CSP, true; "a_page_that_loads_nothing")]
    fn a_local_preview_has_the_policy_of_a_page_that_loads_nothing(policy: &str, kept: bool) {
        let page = framed(policy, HTML);
        let preview = wrapper(&page);
        assert_eq!(preview.starts_with(&framed(OFFLINE_CSP, "")), kept);
        assert!(preview.contains("srcdoc=\"&lt;!doctype html&gt;"));
    }

    #[test_case(json!({"action":"svg", "svg":SVG, "display":"artifact"}), RenderDisplay::Artifact; "expanded_svg")]
    #[test_case(json!({"html":HTML, "display":"inline"}), RenderDisplay::Inline; "inline_page")]
    #[test_case(json!({"action":"chart", "spec":{"type":"bar","x":"label","y":"n","rows":[{"label":"a","n":2}]}}), RenderDisplay::Inline; "inline_chart")]
    #[test_case(json!({"action":"table", "spec":{"rows":[{"n":2}],"display":"artifact"}}), RenderDisplay::Artifact; "expanded_table")]
    fn display_is_independent_of_format(input: Value, expected: RenderDisplay) {
        assert_eq!(RenderCall::parse(&input).unwrap().display, expected);
    }

    #[test]
    fn svg_round_trips_as_a_standalone_file() {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_owned()));
        let output = RenderCall::parse(&json!({"action":"svg", "svg":SVG, "title":TITLE}))
            .unwrap()
            .publish(&store)
            .unwrap();
        let ToolOutput::SvgRender {
            media,
            view_box,
            display: RenderDisplay::Inline,
            ..
        } = &output
        else {
            panic!("expected inline SVG")
        };
        assert_eq!(*view_box, [0., 0., 640., 320.]);
        assert_eq!(fs::read(store.path(&media.sha256)).unwrap(), SVG.as_bytes());
        assert_eq!(
            output_value(&output).unwrap(),
            json!({"media":media,"url":url(media),"title":TITLE})
        );
        let stored = Source::Media(media.sha256.clone()).page(&store).unwrap();
        let draft = ScreenshotCall::parse(&json!({"svg":SVG}))
            .unwrap()
            .source
            .page(&store)
            .unwrap();
        assert_eq!(stored, draft);
        let other = store.put(HTML.as_bytes()).unwrap();
        assert_eq!(
            Source::Media(other.sha256).page(&store).unwrap_err(),
            INVALID_MEDIA
        );
    }

    #[test_case(json!({"action": "screenshot", "html": HTML, "svg": SVG}), ONE_SOURCE ; "both_drafts")]
    #[test_case(json!({"action": "screenshot"}), ONE_SOURCE ; "no_page")]
    #[test_case(json!({"action": "screenshot", "media": MEDIA, "html": HTML}), ONE_SOURCE ; "both_pages")]
    #[test_case(json!({"action": "screenshot", "media": "page"}), INVALID_MEDIA ; "media_is_no_hash")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "width": MIN_SIDE - 1}), SIZE_REFUSED ; "too_narrow")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "height": MAX_SIDE + 1}), SIZE_REFUSED ; "too_tall")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "width": -1}), SIZE_REFUSED ; "negative")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "width": 400.5}), SIZE_REFUSED ; "fractional")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "full_page": "yes"}), INVALID_FULL_PAGE ; "full_page_is_no_bool")]
    #[test_case(json!({"action": "screenshot", "html": HTML, "theme": "sepia"}), INVALID_THEME ; "unknown_theme")]
    #[test_case(json!({"action": "screenshot", "html": "x".repeat(MAX_HTML_BYTES + 1)}), TOO_LARGE ; "draft_over_cap")]
    #[test_case(json!({"action": "zoom", "html": HTML}), UNKNOWN_ACTION ; "unknown_action")]
    fn screenshot_arguments_are_checked(input: Value, refusal: &str) {
        let Err(error) = HtmlRender.parse(&input) else {
            panic!("{input} parsed");
        };
        assert!(error.to_string().contains(refusal), "{error}");
    }

    #[test_case(json!({}), Frame::new(None, None, false, Theme::Light) ; "defaults")]
    #[test_case(json!({"width": MAX_SIDE, "height": MIN_SIDE, "full_page": true, "theme": "dark"}), Frame::new(Some(MAX_SIDE), Some(MIN_SIDE), true, Theme::Dark) ; "every_option")]
    fn a_screenshot_frame_takes_the_options(options: Value, expected: Result<Frame, String>) {
        let mut input = options;
        input[HTML_FIELD] = json!(HTML);
        let Ok(call) = ScreenshotCall::parse(&input) else {
            panic!("{input} was refused");
        };
        assert_eq!(Ok(call.frame), expected);
    }

    /// A draft and the page `render.html` stored from it are the same page under the same hash.
    #[test]
    fn a_screenshot_draws_the_page_render_html_stores() {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_owned()));
        let output = RenderCall::parse(&json!({"html": HTML}))
            .unwrap()
            .publish(&store)
            .unwrap();
        let ToolOutput::HtmlRender { media, .. } = output else {
            panic!("expected HtmlRender")
        };

        let stored = Source::Media(media.sha256.clone()).page(&store).unwrap();
        let draft = ScreenshotCall::parse(&json!({"html": HTML}))
            .unwrap()
            .source
            .page(&store)
            .unwrap();

        assert_eq!(stored, draft);
        assert_eq!(stored.0, media.sha256);
        fs::write(store.path(&media.sha256), HTML).unwrap();
        assert_eq!(
            Source::Media(media.sha256).page(&store),
            Err(HASH_MISMATCH.to_owned())
        );
    }

    #[test]
    fn a_screenshot_lands_in_the_file_the_snippet_gets() {
        let temp = TempDir::new().unwrap();
        let frame = Frame::new(None, None, true, Theme::Dark).unwrap();
        let path = temp
            .path()
            .join(RENDERS_DIRECTORY)
            .join(screenshot_name(&MediaHash::of(HTML.as_bytes()), &frame));
        let shot = json!({PNG_FIELD: STANDARD.encode(PNG), WIDTH_FIELD: frame.width, HEIGHT_FIELD: MAX_FULL_PAGE_HEIGHT});

        let saved = save_png(&shot, &path).unwrap();

        assert_eq!(fs::read(&path).unwrap(), PNG);
        assert_eq!(
            saved,
            json!({PATH_FIELD: path, WIDTH_FIELD: frame.width, HEIGHT_FIELD: MAX_FULL_PAGE_HEIGHT})
        );
    }
}
