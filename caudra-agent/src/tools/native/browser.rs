//! `browser`: the built-in browser of `caudra serve`, reached from a `code` snippet through the
//! `browser` module. A session the server hosts reaches it in process; a terminal's session
//! reaches it over the server's socket while the server runs.

use std::borrow::Cow;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::{AGENT_PROTOCOL_VERSION, AgentCall, AgentReply, AgentRequest};
use caudra_config::Feature;
use serde_json::{Value, json};

use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionScopes, Tool,
    ToolEffect, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext};
use crate::types::{TextOutput, ToolOutput};

pub const NAME: &str = "browser";
pub const DESCRIPTION: &str = "Drive the built-in browser of `caudra serve` through the `browser` module in the code tool: `await browser.open(url)`, then `snapshot`, `act`, `screenshot` and the rest. See `help(\"browser\")` in a snippet.";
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
const ACTIONS: &[&str] = &[
    "status",
    "open",
    "navigate",
    "snapshot",
    SCREENSHOT_ACTION,
    "act",
    "evaluate",
    "console",
    "network",
    "wait_for",
    "dialog",
];
const ACT_KINDS: &[&str] = &["click", "hover", "fill", "type", "select", "press"];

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
    description: "http, https, data: or about:blank URL, for open and navigate; part of the URL to wait for, for wait_for.",
};
static REF_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Element ref from the latest snapshot, such as @e12, for act.",
};
static KIND_PARAM: ParamSchema = ParamSchema::Enum {
    variants: ACT_KINDS,
    description: "What act does to the element.",
};
static VALUE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Text for fill and type, the option for select, the key for press.",
};
static EXPRESSION_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "JavaScript expression to evaluate in the page, for evaluate.",
};
static TEXT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Text to wait for, for wait_for; the prompt's answer, for dialog.",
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
    ("ref", &REF_PARAM, false, &[]),
    ("kind", &KIND_PARAM, false, &[]),
    ("value", &VALUE_PARAM, false, &[]),
    ("expression", &EXPRESSION_PARAM, false, &[]),
    ("text", &TEXT_PARAM, false, &[]),
    ("selector", &SELECTOR_PARAM, false, &[]),
    ("timeout_ms", &TIMEOUT_PARAM, false, &[]),
    ("accept", &ACCEPT_PARAM, false, &[]),
    (PATH_FIELD, &PATH_PARAM, false, &[]),
    ("profile", &PROFILE_PARAM, false, &[]),
    ("incognito", &INCOGNITO_PARAM, false, &[]),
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
        let request = serde_json::from_value(Value::Object(fields))
            .map_err(|error| ParseError::custom(error.to_string()))?;
        Ok(Box::new(BrowserCall { request, save_to }))
    }
}

struct BrowserCall {
    request: AgentRequest,
    /// Where a screenshot goes, and only a screenshot has one.
    save_to: Option<String>,
}

impl ToolInvocation for BrowserCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(header(&self.request)))
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match self.request.is_read_only() && self.save_to.is_none() {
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
            let answer = ask(ctx, self.request).await;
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
        request,
    };
    reach.call(call).await.into()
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

fn header(request: &AgentRequest) -> String {
    let value = serde_json::to_value(request).unwrap_or_default();
    let action = value[ACTION_FIELD].as_str().unwrap_or(NAME);
    match ["url", "ref", "expression", TAB_FIELD]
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

    use caudra_config::FeatureFlags;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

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
    fn the_agent_cannot_ask_for_a_download(input: Value) {
        assert!(BrowserTool.parse(&input).is_err());
    }

    #[test_case(json!({"action": "screenshot"}), PATH_REQUIRED ; "screenshot_without_path")]
    #[test_case(json!({"action": "snapshot", "path": SHOT_FILE}), PATH_ONLY_FOR_SCREENSHOT ; "path_off_screenshot")]
    fn only_a_screenshot_takes_a_path(input: Value, error: &str) {
        let Err(refusal) = BrowserTool.parse(&input) else {
            panic!("{input} parsed");
        };
        assert!(refusal.to_string().contains(error), "{refusal}");
    }

    #[test_case(json!({"action": "snapshot"}), ToolEffect::ReadOnly ; "snapshot_reads")]
    #[test_case(json!({"action": "console"}), ToolEffect::ReadOnly ; "console_reads")]
    #[test_case(json!({"action": "evaluate", "expression": "1"}), ToolEffect::Mutating ; "evaluate_changes")]
    #[test_case(json!({"action": "act", "ref": "@e1", "kind": "click"}), ToolEffect::Mutating ; "act_changes")]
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

    #[test]
    fn a_refusal_reaches_the_agent_in_the_servers_words() {
        let (_fake, _turn) = installed(None, AgentReply::Error(NO_SERVER.to_owned()));
        let ctx = served_ctx(true);
        let call = BrowserTool.parse(&json!({"action": "status"})).unwrap();

        let result = smol::block_on(call.execute(&ctx));

        assert!(result.is_error);
        assert_eq!(result.output.unwrap_err(), NO_SERVER);
    }
}
