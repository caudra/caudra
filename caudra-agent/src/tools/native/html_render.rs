use std::borrow::Cow;
use std::env;
use std::fs;
use std::path::PathBuf;

use caudra_config::Feature;
use caudra_storage::media::{MediaHash, MediaStore, StoredMedia};
use caudra_storage::{StateDir, atomic_write_permissions};
use serde_json::{Value, json};
use url::Url;

use crate::code::render;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext};
use crate::types::ToolOutput;

pub const NAME: &str = "html_render";
pub const DESCRIPTION: &str = "Publish an HTML page in the session through `await render.html(html, title=None)` in the code tool. The page is sandboxed, cannot access the app's origin, and cannot make fetch or WebSocket requests. HTTPS scripts, styles and images are allowed. HTML is limited to 2 MiB.";
pub const UNAVAILABLE: &str = "render is unavailable. Enable experimental.serve and use the TUI or an ACP client with caudra/structuredOutput enabled.";
pub const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_TITLE: &str = "HTML preview";
const MAX_TITLE_BYTES: usize = 256;
const PREVIEW_FILE_MODE: u32 = 0o600;
const PREVIEW_DIRECTORY: &str = "renders";
const TOO_LARGE: &str = "HTML exceeds the 2 MiB limit";
const INVALID_TITLE: &str = "The title must be at most 256 bytes and contain no control characters";
const HTML_CSP: &str = "default-src 'none'; script-src https: 'unsafe-inline'; style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'";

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
            "html": {"type": "string", "description": "HTML source, at most 2 MiB in UTF-8"},
            "title": {"type": "string", "description": "Optional page title, at most 256 bytes"}
        }, "required": ["html"], "additionalProperties": false})
    }
    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }
    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let html = input
            .get("html")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError::custom("html must be a string"))?;
        if html.len() > MAX_HTML_BYTES {
            return Err(ParseError::custom(TOO_LARGE));
        }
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
        Ok(Box::new(RenderCall {
            html: html.to_owned(),
            title,
        }))
    }
}

struct RenderCall {
    html: String,
    title: Option<String>,
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.config.features.enabled(Feature::Serve)
        && ctx.tool_available(NAME)
        && ctx.tool_output_store.is_some()
        && ctx
            .session_id
            .as_ref()
            .is_some_and(|session| render::available(session.id()))
}

impl ToolInvocation for RenderCall {
    fn start_header(&self) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(
            self.title.as_deref().unwrap_or(DEFAULT_TITLE).to_owned(),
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
            ToolExecResult::from(smol::unblock(move || self.publish(&store)).await)
        })
    }
}

impl RenderCall {
    fn publish(self, store: &MediaStore) -> Result<ToolOutput, String> {
        let page = format!(
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{HTML_CSP}\">{}",
            self.html
        );
        let media = store
            .put(page.as_bytes())
            .map_err(|error| error.to_string())?;
        Ok(ToolOutput::HtmlRender {
            bytes: media.bytes,
            media,
            title: self.title,
        })
    }
}

pub fn url(media: &StoredMedia) -> String {
    format!("/api/media/{}", media.sha256)
}

/// A local wrapper preserves the iframe sandbox even when opened as a file.
pub fn local_preview(media: &StoredMedia) -> Result<PathBuf, String> {
    let directory = env::temp_dir().join(PREVIEW_DIRECTORY);
    let path = directory.join(format!("{}.html", media.sha256));
    if path.is_file() {
        return Ok(path);
    }
    let state = StateDir::resolve().map_err(|error| error.to_string())?;
    let store = MediaStore::new(&state);
    let bytes = fs::read(store.path(&media.sha256)).map_err(|error| error.to_string())?;
    if MediaHash::of(&bytes) != media.sha256 {
        return Err("The HTML preview failed its content hash check".into());
    }
    let source = String::from_utf8(bytes).map_err(|error| error.to_string())?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let source = source
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>HTML preview</title><iframe sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" style=\"border:0;width:100%;height:98vh\" srcdoc=\"{source}\"></iframe>"
    );
    atomic_write_permissions(&path, page.as_bytes(), PREVIEW_FILE_MODE)
        .map_err(|error| error.to_string())?;
    Ok(path)
}

pub fn local_preview_target(target: &str) -> Option<PathBuf> {
    let url = Url::parse(target).ok()?;
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?;
    if path.parent()? != env::temp_dir().join(PREVIEW_DIRECTORY) || path.extension()? != "html" {
        return None;
    }
    path.file_stem()?.to_str()?.parse::<MediaHash>().ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::{
        HTML_CSP, HtmlRender, MAX_HTML_BYTES, PREVIEW_DIRECTORY, RenderCall, TOO_LARGE,
        local_preview_target, url,
    };
    use crate::AgentMode;
    use crate::ToolOutput;
    use crate::code::module::HostModule;
    use crate::code::render::RenderHost;
    use crate::code::tool_module::{ToolModule, output_value};
    use crate::tools::Tool;
    use crate::tools::test_support::stub_ctx;
    use caudra_config::FeatureFlags;
    use caudra_storage::StateDir;
    use caudra_storage::id::{CaudraId, SessionRef};
    use caudra_storage::media::{MediaHash, MediaStore};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use serde_json::json;
    use std::env;
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    const HTML: &str = "<h1>Preview</h1>";
    const TITLE: &str = "Preview";

    #[test_case(true; "only_generated_preview_paths")]
    #[test_case(false; "other_files_are_refused")]
    fn preview_links_are_confined(preview: bool) {
        let root = env::temp_dir();
        let directory = if preview {
            root.join(PREVIEW_DIRECTORY)
        } else {
            root
        };
        let path = directory.join(format!("{}.html", MediaHash::of(HTML.as_bytes())));
        let url = Url::from_file_path(&path).unwrap();
        assert_eq!(local_preview_target(url.as_str()), preview.then_some(path));
    }

    #[test_case(MAX_HTML_BYTES, true; "at_cap")]
    #[test_case(MAX_HTML_BYTES + 1, false; "over_cap")]
    fn html_size_is_bounded(bytes: usize, accepted: bool) {
        let parsed = HtmlRender.parse(&json!({"html": "x".repeat(bytes)}));
        assert_eq!(parsed.is_ok(), accepted);
        if let Err(error) = parsed {
            assert!(error.to_string().contains(TOO_LARGE));
        }
    }

    #[test_case((); "stored_and_returned")]
    fn render_stores_html(_: ()) {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_owned()));
        let output = RenderCall {
            html: HTML.into(),
            title: Some(TITLE.into()),
        }
        .publish(&store)
        .unwrap();
        let ToolOutput::HtmlRender {
            media,
            title,
            bytes,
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

    #[test_case(false, false; "experiment_off")]
    #[test_case(true, false; "no_capable_client")]
    #[test_case(true, true; "capable_client")]
    fn module_requires_experiment_and_host(enabled: bool, host: bool) {
        let temp = TempDir::new().unwrap();
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.config.features = if enabled {
            FeatureFlags::all()
        } else {
            FeatureFlags::default()
        };
        super::super::register(&ctx.registry, ctx.config.features).unwrap();
        let session = CaudraId::generate();
        ctx.session_id = Some(SessionRef::from(session));
        ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(StateDir::from_path(
            temp.path().to_owned(),
        ))));
        let guard = host.then(|| RenderHost::new(session, || true));
        assert_eq!(
            ToolModule::render(&ctx).unavailable().is_none(),
            enabled && host
        );
        drop(guard);
        assert!(ToolModule::render(&ctx).unavailable().is_some());
    }
}
