//! Drives a real headless Chromium: the one discovery finds, such as Playwright's under
//! `~/.cache/ms-playwright`. Each test prints why it skipped when none is installed.

#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::future::Future;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::agent::{
    self, AgentRequest, Caller, DownloadedFile, NO_DOWNLOAD, NO_FRAME, NO_MATCH, ONE_CONDITION,
    PageHtml, SCHEME_REFUSED, SHELL_PASSES_LIMITS, Until, Waited,
};
use caudra_browser::approval::{APPROVAL_ENDED, APPROVAL_OPEN, APPROVED_NOT_RUN};
use caudra_browser::busy::{BUSY_AFTER, Busy, PAUSE_DEADLINE, PROBE_DEADLINE};
use caudra_browser::capture::{
    CaptureError, CaptureInfo, CaptureKind, CaptureSession, CaptureState, CapturedFile, NO_CAPTURE,
    ONE_TRACE, OVER_QUOTA, STOP_IT_FIRST, TAKEN_OVER,
};
use caudra_browser::cookies::{self, Cookies};
use caudra_browser::deck_export::{
    self, Asset, ENTRY, ExportFormat, ExportOptions, Exported, MISSING_ASSET, PAGE_FAILED,
    PrintAssets,
};
use caudra_browser::discover::{Flavor, Found, Places, Source, discover};
use caudra_browser::dom::{self, ResourceError};
use caudra_browser::emulation::{Cache, Emulation, NetworkSetting, PROCESS_WIDE, Preset};
use caudra_browser::extensions::HEADLESS_SHELL;
use caudra_browser::filters::{FilterEngine, FilterLists};
use caudra_browser::frames::FRAME_GONE;
use caudra_browser::hold::{HANDOFF_NEEDS_SESSION, HandBack, HandBackState, Held, NOT_WAITER};
use caudra_browser::marks::PNG;
use caudra_browser::names::TAB_ID_SHAPE;
use caudra_browser::network::{Filter, NO_REQUEST, StatusClass, StatusFilter};
use caudra_browser::observe::{Challenge, Element, Observation, Op, STALE_ELEMENT, Viewport};
use caudra_browser::perform::{
    AMBIGUOUS_LABEL, CAPTCHA_POINT, ChangeKind, NO_SUCH_LABEL, NOT_EDITABLE, OCCLUDED,
    OUTSIDE_VIEW, Outcome, Settle, VIEW_CHANGED,
};
use caudra_browser::performance::{
    ALREADY_TRACING, CaptureOptions, FREEZES, NO_HEAP_QUERY, NOT_A_SNAPSHOT,
};
use caudra_browser::policy::{Paused, RequestPolicy, Verdict};
use caudra_browser::prerender::{MAX_PRERENDER, NetworkRules};
use caudra_browser::render::{Frame, MAX_FULL_PAGE_HEIGHT, MIN_SIDE, Theme};
use caudra_browser::routes::{
    Fulfill, MAX_DELAY_MS, ROUTE_BLOCKED, ROUTE_FULFILLED, RouteAction, RouteSummary,
};
use caudra_browser::supervisor::{ProfileCheck, RELOADED, RETIRED};
use caudra_browser::tabs::{CAPTURE_DEADLINE, Files, Naming, ViewerSession};
use caudra_browser::upload::{
    Attached, NO_FILE_CHOOSER, ONE_FILE_ONLY, SELECTOR_NOT_A_FILE_INPUT, Uploaded,
};
use caudra_browser::viewer::{self, Outgoing, PAGE_CHANGED, ProjectView};
use caudra_browser::wire::{
    ApprovalOp, BrowserOp, ClientMessage, DomInputError, DomInputKind, DomTarget, DomTouchPoint,
    DomainCookies, DownloadState, FrameHeader, KeyEvent, KeyInput, MouseButton, MouseEvent, Owner,
    RegionHeader, ServerMessage, ShotArea, TabApproval, TabSummary, TouchEvent, UploadFile,
    ViewerKind, decode_frame,
};
use caudra_browser::{
    Browser, BrowserError, CdpError, Launch, Profile, Sandbox, Supervisor, TabNames, Webgl,
    WebglMode,
};
use caudra_config::WebUserAgent;
use caudra_config::browser::{BrowserWebgl, FilterList};
use image::{Rgba, RgbaImage};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;
use workcell_web::{
    PageRenderer, PrivateAllowlist, PrivateHost, RenderError, RenderRequest, RenderedPage,
    SharedAllowlist, UrlPolicy, WebToolDependencies, WebToolGroup, WebfetchFormat, WebfetchInput,
    WebfetchPdfMode, WebsearchExecutionConfiguration,
};

const DEADLINE: Duration = Duration::from_secs(30);
/// Hosts such as containers or Ubuntu's AppArmor forbid the namespaces Chromium's sandbox needs.
const ALLOW_UNSANDBOXED: bool = true;
const POLL: Duration = Duration::from_millis(50);
const LAB: &str = "/lab";
const SECOND: &str = "/second";
const LAB_TITLE: &str = "Lab";
const CLICKED: &str = "clicked";
const CONSOLE_LINE: &str = "lab ready";
const TYPED: &str = "Ada";
const DIALOG_TEXT: &str = "paused";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const LAB_PAGE: &str = r#"<!doctype html><title>Lab</title>
<style>@keyframes pulse { to { opacity: 0.5 } } button { animation: pulse 0.3s infinite alternate }</style>
<button style="position:fixed;inset:0;width:100%;height:100%" onclick="document.title='clicked'">Go</button>
<input aria-label="Name" style="position:fixed;bottom:0">
<script>console.log('lab ready')</script>"#;
const SECOND_PAGE: &str = "<!doctype html><title>Second</title><p>second page</p>";
const SECOND_TEXT: &str = "second page";
const HIDDEN: &str = "hidden";
const VISIBLE: &str = "visible";
const VISIBILITY: &str = "document.visibilityState";
const CLIP_SIDE: u32 = 200;
const PING: f64 = 7.0;
const PONG: &str = r#"{"type":"pong","t":7.0}"#;
const ANSWER_WITHIN: Duration = Duration::from_secs(1);
const SLACK: Duration = Duration::from_secs(1);
/// Holds the favicon fetch until the test calls `releaseIcon()`.
const HELD_ICON_PAGE: &str = r#"<!doctype html><title>Before</title><link rel="icon" href="https://icon.invalid/icon">
<script>window.fetch = () => new Promise(answer => { window.releaseIcon = () => answer(new Response(new Blob(['icon'], { type: 'image/png' }))); });</script>"#;
const ICON_REQUESTED: &str = "typeof releaseIcon == 'function'";
const RENAME: &str = "document.title = 'After'";
const RENAMED: &str = "After";
const RELEASE_ICON: &str = "releaseIcon()";
const FRAMED_PAGE: &str = "<!doctype html><title>Outer</title><body>";
const OUTER_TITLE: &str = "Outer";
/// Adds a frame with a title of its own and alerts once it loaded, so the dialog reaches the
/// browser after anything the frame reported.
const ADD_TITLED_FRAME: &str = "const frame = document.createElement('iframe'); frame.srcdoc = '<title>Inner</title>'; frame.onload = () => setTimeout(() => alert('framed')); document.body.append(frame)";
const HTML: &str = "text/html";
const CSS: &str = "text/css";
const SVG: &str = "image/svg+xml";
const DOM: &str = "/dom";
const DOM_STYLES_PATH: &str = "/dom.css";
const DOT: &str = "/dot.svg";
/// A page with handlers and a script the copy must never carry, a stylesheet and an image the
/// copy loads through the proxy, a canvas it paints from captures, and a touch target.
const DOM_PAGE: &str = r#"<!doctype html><meta name="viewport" content="width=device-width"><title>Dom</title>
<link rel="stylesheet" href="/dom.css">
<button id="go" onclick="document.title = 'clicked'; this.insertAdjacentHTML('afterend', '<p id=done>done</p>')">Go</button>
<input id="name" oninput="document.title = 'typed:' + this.value">
<div id="pad"></div>
<canvas id="paint" width="200" height="100"></canvas>
<img id="dot" src="/dot.svg" width="20" height="20">
<script>
pad.addEventListener('touchend', () => { document.title = 'touched' });
const paint = document.getElementById('paint').getContext('2d');
paint.fillStyle = '#e33';
paint.fillRect(0, 0, 200, 100);
</script>"#;
const DOM_STYLES: &str = "#go { width: 200px; height: 60px } #pad { width: 200px; height: 100px; background: url(dot.svg) } canvas { display: block }";
const DOT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><circle cx="10" cy="10" r="8" fill="teal"/></svg>"#;
const PROJECT: &str = "p1";
const SESSION: &str = "s1";
const OTHER_SESSION: &str = "s2";
const HAND_BACK_NOTE: &str = "signed in";
const SECOND_TITLE: &str = "Second";
const HANDOFF_REASON: &str = "solve the captcha";
const APPROVAL_REASON: &str = "Press Go for the user";
const REJECT_NOTE: &str = "not yet";
const GO: &str = "Go";
const SHORT_SLICE: Duration = Duration::from_millis(50);
const UNKNOWN_TAB: &str = "tab_unknown";
const NEVER_SHOWN: &str = "never shown";
const RECORD_KEYS: &str = "window.keys = 0; addEventListener('keydown', () => window.keys++); 1";
const KEYS_TYPED: &str = "window.keys";
const AWAIT_FINISH: &str = "new Promise(resolve => window.finish = resolve)";
const FINISH: &str = "window.finish(1)";
const OTHER_PROJECT: &str = "p2";
const DOWNLOAD: &str = "/download";
const DOWNLOAD_BODY: &str = "downloaded";
const OCTET_STREAM: &str = "application/octet-stream";
const BLANK: &str = "about:blank";
const TAB_PREFIX: &str = "tab_";
/// Words in the name of a tab the user or a page opened.
const WORDS: usize = 3;
const DOCS_LOGIN: &str = "docs login";
const DOCS_LOGIN_TAB: &str = "tab_docs-login";
const DOCS_LOGIN_TAB_AGAIN: &str = "tab_docs-login-2";
const PROFILE: &str = "lab";
const OTHER_PROFILE: &str = "other";
const PROFILES: &str = "profiles";
const FILES: &str = "files";
const LOCKS: &str = "locks";
const DOWNLOADS: &str = "downloads";
const INCOGNITO: &str = "incognito";
const CAPTURES: &str = "captures";
const MISSING_CAPTURE: &str = "cap_000000000000";
const SHOWN: &str = "project-downloads";
const FILTERS: &str = "filters";
const STALE_CONTEXT: &str = "stale";
const SET_COOKIE: &str = "document.cookie = 'visit=1; max-age=3600'";
const COOKIES: &str = "document.cookie";
const COOKIE: &str = "visit=1";
const NO_COOKIES: &str = "";
const COOKIES_TXT: &str = "cookies.txt";
const LOOPBACK: &str = "127.0.0.1";
const IMPORTED_NAME: &str = "imported";
const EXPORT_JSON: &str = "cookies.json";
const PARTITIONED_NAME: &str = "partitioned";
const PARTITIONED_EXPORT: &str = r#"[{ "name": "partitioned", "value": "yes", "domain": "127.0.0.1", "secure": true, "partitionKey": { "topLevelSite": "https://example.org", "hasCrossSiteAncestor": true } }]"#;
const IMPORTED_COOKIE: &str = "imported=yes";
/// A session cookie and an expired one for the lab's site, and one for a domain not asked for.
const IMPORTED_COOKIES: &str = "127.0.0.1\tFALSE\t/\tFALSE\t0\timported\tyes\n\
    127.0.0.1\tFALSE\t/\tFALSE\t1000\texpired\tno\n\
    .example.org\tTRUE\t/\tFALSE\t0\tunasked\tno\n";
const RESOURCES: &str = "/f/self/browser/p1/dom/res";
const FULL_SNAPSHOT: u64 = 2;
const PAGE_ONLY: [&str; 4] = ["onclick", "oninput", "addEventListener", "fillRect"];
const DONE: &str = "done";
const TOUCHED: &str = "touched";
const UNKNOWN_DOC: &str = "not-a-document";
const UNKNOWN_NODE: u32 = 999_999;
const UNKNOWN_RESOURCE: u32 = 999_999;
const REGION_SIDE: (u32, u32) = (200, 100);
const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8];
const ALERT: &str = "/alert";
/// Opens an alert while it loads: the image is HTML, which fails to decode.
const ALERT_PAGE: &str = r#"<!doctype html><title>Alert</title><img src="/not-an-image" onerror="alert('loading')"><input id="name">"#;
const ALERT_TEXT: &str = "loading";
/// How soon a viewer opening a page that alerts while loading shows the tab and its dialog: well
/// before a call the dialog holds would time out.
const DIALOG_WITHIN: Duration = Duration::from_secs(10);
/// A page on no local host, which stops the tab recording node stacks.
const ELSEWHERE: &str = "data:text/html,<title>Elsewhere</title>";
const LEAVING: &str = "/leaving";
/// Asks before it unloads once its draft holds text.
const LEAVING_PAGE: &str = r#"<!doctype html><title>Leaving</title><input aria-label="Draft">
<script>addEventListener('beforeunload', event => { if (document.querySelector('input').value) event.preventDefault() })</script>"#;
const DRAFT: &str = "Draft";
const BEFORE_UNLOAD: &str = "beforeunload";
const RELOADING: &str = "/reloading";
/// Reloads into the same page once another tab of its origin writes to local storage, titled
/// [`RELOADED_TITLE`] from then on.
const RELOADING_PAGE: &str = r#"<!doctype html><title>Lab</title>
<button style="position:fixed;inset:0;width:100%;height:100%" onclick="document.title='clicked'">Go</button>
<script>addEventListener('storage', () => location.reload()); if (sessionStorage.loaded) document.title = 'Reloaded'; sessionStorage.loaded = 1</script>"#;
const RELOADED_TITLE: &str = "Reloaded";
const RELOAD_OTHERS: &str = "localStorage.setItem('reload', '1'); 1";
const CROWDED: &str = "/crowded";
/// More buttons than an observation lists, between a Send at the top and another at the end of a
/// page far taller than the viewport.
const CROWDED_PAGE: &str = r#"<!doctype html><title>Crowded</title><style>button { display: block; height: 40px }</style>
<button>Send</button><script>for (let i = 0; i < 300; i++) document.body.append(Object.assign(document.createElement('button'), { textContent: `Item ${i}` }));
document.body.append(Object.assign(document.createElement('button'), { textContent: 'Send' }))</script>"#;
const SEND: &str = "Send";
const CROWDED_BUTTONS: usize = 302;
const STACKED: &str = "/stacked";
/// More buttons than an observation lists, stacked bottom up from the last, so the ones a scroll
/// brings into view are not the next in the document.
const STACKED_PAGE: &str = r#"<!doctype html><title>Stacked</title><style>body { height: 13000px } button { position: absolute; height: 40px }</style>
<body><script>for (let i = 0; i <= 300; i++) document.body.append(Object.assign(document.createElement('button'), { textContent: `Item ${i}`, style: `top: ${(300 - i) * 40}px` }))</script>"#;
const WRAPPED: &str = "/wrapped";
/// A password field inside a text-role wrapper, which is what the label names.
const WRAPPED_PAGE: &str = r#"<!doctype html><title>Wrapped</title><div role="textbox" aria-label="Passcode"><input type="password"></div>"#;
const PASSCODE: &str = "Passcode";
const PASSCODE_VALUE: &str = "hunter2";
const HIDDEN_FIELD: &str = "/hidden-field";
/// A text-role wrapper whose only field is hidden, beside a field that takes typing.
const HIDDEN_FIELD_PAGE: &str = r#"<!doctype html><title>Hidden</title><div role="textbox" aria-label="Note" style="height:20px"><input type="hidden" id="note"></div><input aria-label="Other" id="other">"#;
/// How soon the user's answer to a dialog closes it while the agent's action under way holds the
/// tab: well before the 10.5 s their other input waits for that action.
const ANSWERED_WITHIN: Duration = Duration::from_secs(5);
const VIEWER_ENDED: &str = "the DOM viewer ended";
const NO_MESSAGE: &str = "the DOM viewer sent no such message in time";
const DOM_VIEWER_STUCK: &str = "the DOM viewer stopped answering";
const INPUT_QUEUE: usize = 16;
const RENDER_SIDES: (u32, u32) = (300, 200);
/// Only a native SVG matches `svg:root`; a script-capable frame paints red instead.
const THEMED_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 3 2">
<style>
svg:root > rect { fill: blue }
@media (prefers-color-scheme: dark) { svg:root > rect { fill: yellow } }
</style>
<rect width="3" height="2"/>
<image href="{other}/pixel" width="1" height="1"/>
<script>document.querySelector('rect').style.fill = 'red'</script>
</svg>"#;
const TALL_PAGE: u32 = 1500;
/// Red unless a request the page makes fails while it runs in an opaque origin, and red again
/// should a fetch get through.
const CONNECTING_PAGE: &str = r#"<!doctype html><style>body { margin: 0; background: #f00 }</style><body><script>
let blocked = false;
try { const request = new XMLHttpRequest(); request.open('GET', 'data:text/plain,x', false); request.send(); } catch { blocked = true; }
if (blocked && origin === 'null') document.body.style.background = '#0f0';
fetch('data:text/plain,x').then(() => { document.body.style.background = '#f00'; });
</script>"#;
/// Green where the page cannot open a WebRTC connection.
const CALLING_PAGE: &str = r#"<!doctype html><style>body { margin: 0; background: #f00 }</style><body><script>
try { new RTCPeerConnection(); } catch { document.body.style.background = '#0f0'; }
</script>"#;
const BLOCKED: &str = "blocked";
const BLOCKED_COLOUR: [u8; 3] = [0, 255, 0];
const CONNECTED_COLOUR: [u8; 3] = [255, 0, 0];
const LIGHT_COLOUR: [u8; 3] = [0, 0, 255];
const DARK_COLOUR: [u8; 3] = [255, 255, 0];
const RENDER_ESCAPED: &str = "the render reached the network or ran outside an opaque origin";
const SELECT: &str = "/select";
const SELECT_PAGE: &str = r#"<!doctype html><title>Select</title>
<style>body { margin: 0; font: 20px/30px monospace } p { margin: 0; white-space: nowrap } div { height: 3000px }</style>
<p id="first">alpha bravo charlie delta</p><p>echo foxtrot golf hotel</p><div></div>"#;
/// The left edge and vertical middle of each character of `#first`, in page CSS pixels.
const CHARACTER_SPOTS: &str = r#"(() => {
  const text = document.getElementById('first').firstChild;
  return [...text.data].map((_, at) => {
    const range = document.createRange();
    range.setStart(text, at);
    range.setEnd(text, at + 1);
    const box = range.getBoundingClientRect();
    return [box.left + 1, box.top + box.height / 2];
  });
})()"#;
const FIRST_LINE: &str = "alpha bravo charlie delta";
const SELECT_VIEWPORT: (u32, u32) = (800, 600);
const SHIFT: u32 = 8;
const LEFT_HELD: u32 = 1;
const CURSORS: &str = "/cursors";
const CURSORS_PAGE: &str = r#"<!doctype html><title>Cursors</title>
<style>body { margin: 0; font: 20px/30px sans-serif } .spot { position: absolute; left: 0; width: 300px; height: 30px; margin: 0; padding: 0; border: 0 }</style>
<a class="spot" href="/second" style="top: 0">a link</a><input class="spot" style="top: 50px">
<div class="spot" style="top: 100px; cursor: url(cursor.png), move"></div>
<p class="spot" style="top: 150px">words to read</p>"#;
/// Points of `/cursors` in page CSS pixels and the cursor each shows, no two in a row the same.
const CURSOR_SPOTS: [(f64, f64, &str); 5] = [
    (10.0, 15.0, "pointer"),
    (10.0, 65.0, "text"),
    (10.0, 115.0, "move"),
    (10.0, 300.0, "default"),
    (10.0, 165.0, "text"),
];
const SCREENCAST_SENT_NOTHING: &str = "the screencast viewer sent no such message in time";
const SCREENCAST_ENDED: &str = "the screencast viewer ended";
const JSON: &str = "application/json";
const JAVASCRIPT: &str = "text/javascript";
const ORIGIN: &str = "/origin";
const ORIGIN_SCRIPT_PATH: &str = "/origin.js";
const ORIGIN_SCRIPT_MAP_PATH: &str = "/origin.js.map";
const ORIGIN_STYLES_PATH: &str = "/origin.css";
const ORIGIN_STYLES_MAP_PATH: &str = "/origin.css.map";
const ORIGIN_SCRIPT: &str = "const made = document.createElement('button');
made.id = 'made';
made.textContent = 'Made';
made.addEventListener('click', () => console.log('clicked'));
document.body.append(made);
//# sourceMappingURL=origin.js.map
";
const CREATE_LINE: &str = "const made: HTMLButtonElement = document.createElement('button');";
/// Maps line `n` of the script to line `n + 10` of `src/app.ts`, both from 0.
const ORIGIN_SCRIPT_MAP: &str = r#"{"version":3,"sources":["../src/app.ts"],"sourcesContent":["// app\n\n\n\n\n\n\n\n\n\nconst made: HTMLButtonElement = document.createElement('button');\nmade.id = 'made';\nmade.textContent = 'Made';\nmade.addEventListener('click', () => console.log('clicked'));\ndocument.body.append(made);\n"],"mappings":"AAUA;AACA;AACA;AACA;AACA"}"#;
const ORIGIN_STYLES: &str =
    "#static { color: teal }\n#made { color: navy }\n/*# sourceMappingURL=origin.css.map */\n";
/// Maps line `n` of the stylesheet to line `n + 2` of `src/styles.scss`, both from 0.
const ORIGIN_STYLES_MAP: &str =
    r#"{"version":3,"sources":["src/styles.scss"],"mappings":"AAEA;AACA"}"#;
const STATIC_LINE: &str = r#"<p id="static">Static text</p>"#;
const EVALED_SOURCE: &str = "const evaled = document.createElement('span');";
/// Two rules on one line of the page's own `<style>`, which starts on line 5, column 8.
const MINIFIED_STYLES: &str = "#made{font-weight:bold}button#made{font-style:italic}";
/// What comes before the inline script on its line, so the script starts mid-line.
const INLINE_LEAD: &str = "<b>Inline:</b>";
/// A page whose script and stylesheet have maps, whose next script evaluates a module the way
/// webpack's `eval` builds do (named by `sourceURL`, with its map inline), and whose last script
/// sits inline, mid-line, with a map of its own.
/// [`HEAVY_ASSETS`] images and as many scripts, which ask for nothing a filter list blocks.
static HEAVY_PAGE: LazyLock<String> = LazyLock::new(|| {
    let mut page = String::from("<!doctype html><title>Heavy</title>");
    for asset in 0..HEAVY_ASSETS / 2 {
        page.push_str(&format!(
            r#"<img src="{HEAVY_ASSET_PREFIX}{asset}.svg" width="4" height="4"><script src="{HEAVY_ASSET_PREFIX}{asset}.js"></script>"#
        ));
    }
    page
});

static ORIGIN_PAGE: LazyLock<String> = LazyLock::new(|| {
    let inline_map = |source: &str, content: &str| {
        let map = json!({ "version": 3, "sources": [source], "sourcesContent": [content], "mappings": "AAAA" });
        format!(
            "//# sourceMappingURL=data:application/json;base64,{}",
            STANDARD.encode(map.to_string())
        )
    };
    let module = format!(
        "{EVALED_SOURCE}\nevaled.id = 'evaled';\nevaled.textContent = 'Evaled';\ndocument.body.append(evaled);\n//# sourceURL=webpack://lab/./src/evaled.js\n{}",
        inline_map("webpack://lab/./src/evaled.js", EVALED_SOURCE)
    );
    let inline = "const inline = document.createElement('i'); inline.id = 'inline'; inline.textContent = 'Inline'; document.body.append(inline);";
    format!(
        "<!doctype html><title>Origin</title><link rel=\"stylesheet\" href=\"{ORIGIN_STYLES_PATH}\">\n{STATIC_LINE}\n<script src=\"{ORIGIN_SCRIPT_PATH}\"></script>\n<script>eval({})</script>\n<style>{MINIFIED_STYLES}</style>\n{INLINE_LEAD}<script>{inline}\n{}</script>",
        serde_json::to_string(&module).unwrap(),
        inline_map("src/inline.ts", inline)
    )
});

const FORM: &str = "/form";
const UPLOAD: &str = "/upload-form";
/// Two file inputs the page hides, as upload widgets do: one a label opens, and one taking many
/// files that a button opens. Each change titles the page with the input and its files.
const UPLOAD_PAGE: &str = r#"<!doctype html><title>Upload</title>
<label for="resume" style="cursor: pointer">Attach resume</label>
<input id="resume" type="file" style="display: none">
<button onclick="document.getElementById('photos').click()">Add photos</button>
<input id="photos" type="file" multiple style="display: none">
<input id="note" aria-label="Note">
<script>
for (const input of document.querySelectorAll('input[type="file"]')) {
  input.addEventListener('change', () => document.title = [input.id, ...Array.from(input.files, (file) => `${file.name}:${file.size}`)].join(' '));
}
</script>"#;
const RESUME_SELECTOR: &str = "#resume";
const RESUME_LABEL: &str = "Attach resume";
const PHOTOS_BUTTON: &str = "Add photos";
const RESUME: (&str, &[u8]) = ("resume.pdf", b"%PDF-1.7 not quite a resume");
const PHOTO: (&str, &[u8]) = ("photo.bin", &[0xff, 0xd8, 0x00, 0x80]);
const RESUME_COUNT: &str = "document.getElementById('resume').files.length";
/// A form, a scroll container, a button in a shadow root, one in a frame, one a veil covers and a
/// link.
const FORM_PAGE: &str = r#"<!doctype html><title>Form</title>
<style>body { margin: 8px; font: 14px sans-serif } iframe { width: 200px; height: 40px; border: 0 }</style>
<form onsubmit="event.preventDefault(); const f = this.elements; document.title = ['sent', f.fullname.value, f.plan.value, f.terms.checked].join(':')">
<label>Full name <input name="fullname"></label>
<label>Password <input name="secret" type="password" value="hunter2"></label>
<select name="plan" aria-label="Plan"><option value="free">Free</option><option value="pro">Pro plan</option></select>
<label><input name="terms" type="checkbox"> Terms</label>
<button>Send</button>
</form>
<p>Fill the form to sign up.</p>
<div aria-label="Log" style="height:60px;width:200px;overflow:auto"><div style="height:400px">log start</div></div>
<span id="host"></span>
<iframe srcdoc="<button onclick=&quot;parent.document.title='framed'&quot;>Inner</button>"></iframe>
<div style="position:relative;width:120px"><button onclick="document.title='covered'">Hidden</button><div id="veil" style="position:absolute;inset:0;background:#fff">Veil</div></div>
<a href="/second">Next page</a>
<script>host.attachShadow({ mode: 'open' }).innerHTML = '<button onclick="document.title=&quot;shadow&quot;">Shadow</button>';</script>"#;
const FRAME_BOX: &str = "(({ left, top, width, height }) => [left, top, width, height].map(Math.round))(document.querySelector('iframe').getBoundingClientRect())";
const FORM_TEXT: &str = "Fill the form to sign up.";
const SENT: &str = "sent:Ada:pro:true";
const COMBO: &str = "/combo";
/// A field whose suggestions appear in the list it controls in a task after each keystroke, often
/// before the settle that follows the typing starts.
const COMBO_PAGE: &str = r#"<!doctype html><title>Combo</title>
<input id="city" role="combobox" aria-label="City" aria-autocomplete="list" aria-controls="cities" aria-expanded="false">
<ul id="cities" role="listbox"></ul>
<script>
city.addEventListener('input', () => setTimeout(() => {
  cities.innerHTML = ['Paris', 'Porto', 'Prague'].filter(name => name.toLowerCase().startsWith(city.value.toLowerCase())).map(name => `<li role="option" onclick="city.value='${name}'; cities.innerHTML=''; document.title='picked:${name}'">${name}</li>`).join('');
  city.setAttribute('aria-expanded', 'true');
}));
</script>"#;
const PICKED: &str = "picked:Porto";
const MODAL: &str = "/modal";
const MODAL_PAGE: &str = r#"<!doctype html><title>Modal</title>
<button onclick="confirmation.showModal()">Open</button>
<dialog id="confirmation"><p>Are you sure?</p><button onclick="confirmation.close(); document.title='confirmed'">Confirm</button></dialog>"#;
const EDITOR: &str = "/editor";
/// A rich text editor inside a wrapper that has the textbox role, one the agent types lines into,
/// and a field with text.
const EDITOR_PAGE: &str = r#"<!doctype html><title>Editor</title>
<div role="textbox" aria-label="Headline"><div id="headline" contenteditable="true"><p>Old headline</p></div></div>
<div id="post" contenteditable="true" aria-label="Post"><p>Old post</p></div>
<input id="field" aria-label="Name" value="Grace">"#;
const NEW_HEADLINE: &str = "New headline";
const POST_LINES: [&str; 2] = ["First line", "Second line"];
const LINES_OF_POST: &str = "post.innerText.split('\\n').filter(line => line.trim())";
const ARTICLE: &str = "/article";
/// An article only the page's script writes.
const ARTICLE_PAGE: &str = r#"<!doctype html><title>Article</title><nav><a href="/">Home</a></nav><main id="main"></main>
<script>main.innerHTML = '<article><h1>Rendered story</h1><p>The script wrote this story.</p></article>'</script>"#;
const ARTICLE_HEADING: &str = "<h1>Rendered story</h1>";
const LATE: &str = "/late";
/// A page whose script shows its text a while after it loaded.
const LATE_PAGE: &str = r#"<!doctype html><title>Late</title><script>addEventListener('load', () => setTimeout(() => document.body.append('Rendered late'), 300))</script>"#;
const LATE_TEXT: &str = "Rendered late";
/// How long a wait for what never shows waits.
const BRIEF_WAIT_MS: u64 = 200;
const RESTED: &str = "Rested";
const INVALID_SELECTOR: &str = "main[";
const SYNTAX_ERROR: &str = "SyntaxError";
const NEVER_SHOWN_SELECTOR: &str = "#never-shown";
const MAIN: &str = "main";
const BUSY: &str = "/busy";
const BUSY_MS: u64 = 5000;
/// Keeps its renderer busy for [`BUSY_MS`] just after it loads, so it answers nothing meanwhile.
const BUSY_PAGE: &str = "<!doctype html><title>Busy</title><script>addEventListener('load', () => setTimeout(() => { const end = Date.now() + 5000; while (Date.now() < end); }, 100))</script>";
const FILTER_LIST_PATH: &str = "/filters.txt";
/// Blocks the ad page's script and pixel and hides its ad box, on any site.
const FILTER_LIST: &str = "! Title: Lab filters\n/ads/banner.js\n/ads/pixel.svg\n##.ad-box\n";
const ADS: &str = "/ads";
const BANNER_PATH: &str = "/ads/banner.js";
const PIXEL_PATH: &str = "/ads/pixel.svg";
const BANNER_SCRIPT: &str = "window.bannerRan = true;";
const ADS_PAGE: &str = r#"<!doctype html><title>Ads</title>
<div class="ad-box" id="ad">Buy now</div><p id="story">The story</p>
<script src="/ads/banner.js"></script><img src="/ads/pixel.svg">"#;
const BANNER_RAN: &str = "typeof window.bannerRan";
const NOT_RAN: &str = "undefined";
const AD_DISPLAY: &str = "getComputedStyle(document.getElementById('ad')).display";
const STORY_DISPLAY: &str = "getComputedStyle(document.getElementById('story')).display";
const HIDDEN_DISPLAY: &str = "none";
const SHOWN_DISPLAY: &str = "block";
const BLOCKED_ADS: u64 = 2;
const SHOWS_BANNER_SOURCE: &str = "document.body.innerText.includes('bannerRan')";
/// Fetches the second page from the tab's own origin, as a page's script would.
const FETCH_SECOND: &str =
    "fetch('/second').then(response => response.ok ? 'loaded' : 'failed', () => 'blocked')";
const FETCHED: &str = "loaded";
/// Posts random bytes, which are not UTF-8, as a form's file the way an upload does.
const UPLOAD_BINARY: &str = "(() => { const body = new Uint8Array(125049); for (let at = 0; at < body.length; at += 65536) crypto.getRandomValues(body.subarray(at, at + 65536)); const form = new FormData(); form.append('file', new Blob([body]), 'random.bin'); return fetch('/upload', { method: 'POST', body: form }).then(response => response.ok ? 'loaded' : 'failed', () => 'blocked'); })()";
const CONTENT_LENGTH: &str = "content-length";
const OK: &str = "200 OK";
const FOUND: &str = "302 Found";
const MISSING_STATUS: &str = "404 Not Found";
/// A page whose script makes the requests the network tests read: one with a token in its URL,
/// one the server does not have, a redirect, and a sign-in that sets a session cookie.
const NET: &str = "/net";
const NET_API: &str = "/net/api";
const NET_MISSING: &str = "/net/missing";
const NET_REDIRECT: &str = "/net/redirect";
const NET_LOGIN: &str = "/net/login";
const NET_STYLES: &str = "/net/styles.css";
const NET_SECOND: &str = "/net/second";
const NET_CANARY: &str = "c4n4ry-n3t-s3cret";
const NET_DONE: &str = "Net done";
const NET_TITLE: &str = "document.title";
const NET_LOGIN_BODY: &str = r#"{"ok":true}"#;
const REVEAL_REASON: &str = "Check the session cookie the login set";
/// The page spells the canary backwards, so its own source, which a HAR keeps unmasked, never
/// holds it.
static NET_PAGE: LazyLock<String> = LazyLock::new(|| {
    let reversed: String = NET_CANARY.chars().rev().collect();
    format!(
        r#"<!doctype html><title>Net</title><link rel="stylesheet" href="{NET_STYLES}">
<script>
(async () => {{
  const secret = [...'{reversed}'].reverse().join('');
  const read = async (...asked) => (await fetch(...asked)).text();
  await read(`{NET_API}?token=${{secret}}`);
  await read('{NET_MISSING}');
  await read('{NET_REDIRECT}');
  await read('{NET_LOGIN}', {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/x-www-form-urlencoded', 'X-Csrf-Token': secret }},
    body: `user=ada&password=${{secret}}`,
  }});
  document.title = '{NET_DONE}';
}})();
</script>"#
    )
});
static NET_API_BODY: LazyLock<String> =
    LazyLock::new(|| format!(r#"{{"access_token":"{NET_CANARY}","user":"ada"}}"#));
const FETCH_BLOCKED: &str = "blocked";
const AGENT_POLICY: &str = "the agent's own policy";
const ASKING: &str = "/asking";
const ASKED: &str = "/asked";
/// Asks for the second page in a frame and by itself, then for [`ASKED`] whatever came of it.
const ASKING_PAGE: &str = "<!doctype html><title>Asking</title><body><script>const frame = document.createElement('iframe'); frame.src = origin + '/second'; document.body.append(frame); fetch(origin + '/second').catch(() => {}).then(() => fetch(origin + '/asked'))</script>";
const RELAY: &str = "/relay.js";
/// A service worker that sends each request of the pages it controls itself.
const RELAY_BODY: &str = "addEventListener('activate', event => event.waitUntil(clients.claim())); addEventListener('fetch', event => event.respondWith(fetch(event.request)));";
const CONTROLLED_BY_RELAY: &str = "navigator.serviceWorker.register('/relay.js').then(() => navigator.serviceWorker.controller || new Promise(taken => navigator.serviceWorker.oncontrollerchange = taken)).then(() => true)";
const IS_CONTROLLED: &str = "navigator.serviceWorker.controller !== null";
const CTRL_CLICK_SECOND: &str = "{ const link = document.createElement('a'); link.href = '/second'; link.dispatchEvent(new MouseEvent('click', { ctrlKey: true })) }";
const GO_BACK: &str = "setTimeout(() => history.back()), true";
/// Opens the second page as a popup and says whether it loaded: a page that did not is of another
/// origin, which its opener may not read.
const OPEN_SECOND: &str = "(async () => { const popup = open('/second'); for (;;) { try { if (popup.location.href !== 'about:blank') return 'loaded'; } catch { return 'blocked'; } await new Promise(tick => setTimeout(tick, 20)); } })()";
const HEAVY: &str = "/heavy";
const HEAVY_ASSET_PREFIX: &str = "/heavy/";
const HEAVY_ASSETS: usize = 200;
const OVERHEAD_RUNS: usize = 9;
const OVERHEAD_DECISIONS: u32 = 10_000;
/// The load time of the page in its own clock, in milliseconds.
const LOAD_MILLIS: &str = "performance.getEntriesByType('navigation')[0].duration";
const AHEAD: &str = "/ahead";
/// Has Chromium connect to [`OTHER_SITE`] and load its second page ahead of a visit. It asks for
/// [`ASKED`] after more requests than Chromium takes to do so.
const AHEAD_PAGE: &str = r#"<!doctype html><title>Ahead</title><link rel="preconnect" href="{other}">
<script type="speculationrules">{ "prefetch": [{ "urls": ["{other}/second"] }], "prerender": [{ "urls": ["{other}/second"] }] }</script>
<script type="module">for (let image = 0; image < 5; image++) await fetch('/image'); fetch('/asked')</script>"#;
const SCRIPTED: &str = "/scripted";
/// A story only the page's script writes, long enough to read as the page's content.
const SCRIPTED_PAGE: &str = r#"<!doctype html><title>Scripted</title><main id="main"></main>
<script>main.innerHTML = '<article><h1>Scripted story</h1><p>' + 'The script wrote every word of this story, which the server never sent. '.repeat(6) + '</p></article>'</script>"#;
const SCRIPTED_TEXT: &str = "The script wrote every word of this story";
const REDIRECT: &str = "/redirect";
const REACHING: &str = "/reaching";
const OTHER_SITE: &str = "{other}";
/// Reaches for [`OTHER_SITE`] every way a page can: a frame, an image, a fetch and a WebSocket.
const REACHING_PAGE: &str = r#"<!doctype html><title>Reaching</title><iframe src="{other}/frame"></iframe><img src="{other}/image">
<script>
try { new WebSocket('{other}/socket'.replace('http', 'ws')) } catch {}
fetch('{other}/fetch', { mode: 'no-cors' }).then(() => document.title = 'reached', () => document.title = 'blocked')
</script>"#;
const REACHED: &str = "reached";
const PARTING: &str = "/parting";
/// Asks [`OTHER_SITE`] for something as it leaves, at once and through a redirect of its own site.
const PARTING_PAGE: &str = r#"<!doctype html><title>Parting</title><script>
addEventListener('pagehide', () => {
  navigator.sendBeacon('{other}/beacon');
  new Image().src = '{other}/image';
  navigator.sendBeacon('/redirect');
});
window.listening = true;
</script>"#;
const PARTING_PATHS: [&str; 3] = ["/beacon", "/image", "/redirected"];
const PARTING_POPUP: &str = "(async () => { const popup = open('/parting'); while (!popup.listening) await new Promise(tick => setTimeout(tick, 20)); popup.close(); return true; })()";
/// Shows [`PARTING`] in a frame of another site than the page's, and then does `{then}`.
const PARTING_FRAME: &str = "(async () => { const frame = document.createElement('iframe'); const loaded = new Promise(done => frame.onload = done); frame.src = location.origin.replace('127.0.0.1', 'localhost') + '/parting'; document.body.append(frame); await loaded; {then}; return true; })()";
const THEN: &str = "{then}";
const FETCH_PATH: &str = "/fetch";
const SOCKET_PATH: &str = "/socket";
const ESCAPING: &str = "/escaping";
const WORKER_PATH: &str = "/worker.js";
/// Reaches for [`OTHER_SITE`] where request interception never looks: a preconnect, and the
/// WebSockets of a worker and a shared worker, which fetch from it too.
const ESCAPING_PAGE: &str = r#"<!doctype html><title>Escaping</title>
<link rel="preconnect" href="{other}"><link rel="prefetch" href="{other}/prefetch">
<script>
new Worker('/worker.js');
try { new SharedWorker('/worker.js') } catch {}
</script>"#;
const WORKER_SOURCE: &str = "try { new WebSocket('{other}/socket'.replace('http', 'ws')) } catch {}\nfetch('{other}/fetch').catch(() => {})";
const DOWNLOADING: &str = "/downloading";
const ATTACHMENT_PATH: &str = "/attachment";
const DOWNLOADING_PAGE: &str = r#"<!doctype html><title>Downloading</title><script>addEventListener('load', () => location.href = '/attachment')</script>"#;
const ATTACHMENT: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"kept.bin\"\r\nContent-Length: 4\r\nConnection: close\r\n\r\nkept";
const DOWNLOADED_NAME: &str = "kept.bin";
const COOKIE_HEADER: &str = "cookie:";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const EXTENSION: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/extension");
const EXTENSION_MARK: &str = "document.documentElement?.dataset.caudraExt ?? 'none'";
const MARKED: &str = "loaded";
const UNMARKED: &str = "none";
const LOADED: &str = "document.readyState";
const COMPLETE: &str = "complete";
const PAINTED: &str = "performance.getEntriesByName('first-contentful-paint').length > 0";
const WEBGL: &str = "/webgl";
/// Red where WebGL draws nothing, green where it does.
const WEBGL_PAGE: &str = r#"<!doctype html><title>WebGL</title><body style="margin:0;background:#f00"><canvas width="64" height="64"></canvas><p>Painted</p><script>const gl = document.querySelector('canvas').getContext('webgl', { preserveDrawingBuffer: true }); if (gl) { gl.clearColor(0, 1, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT) }</script>"#;
/// A point inside the canvas of [`WEBGL_PAGE`], across and down.
const CANVAS_MIDDLE: u32 = 32;
const HAS_WEBGL: &str = "!!gl";
const DRAWN: Rgba<u8> = Rgba([0, 255, 0, 255]);
const NOT_DRAWN: Rgba<u8> = Rgba([255, 0, 0, 255]);
const HOT: &str = "/hot";
const HOT_SCRIPT_PATH: &str = "/hot.js";
const HOT_SCRIPT_MAP_PATH: &str = "/hot.js.map";
const HOT_PAGE: &str =
    r#"<!doctype html><title>Hot</title><h1>Hot page</h1><script src="/hot.js"></script>"#;
/// Burns the CPU in `burnFor` for `ms` milliseconds, 150 of them as it loads.
const HOT_SCRIPT: &str = "function burnFor(ms) {
  const end = Date.now() + ms;
  let x = 0;
  while (Date.now() < end) {
    for (let i = 0; i < 100000; i++) x = (x * 31 + i) % 1000003;
  }
  return x;
}
window.burn = (ms) => burnFor(ms);
window.spin = () => setTimeout(() => { for (;;) burnFor(1000); }, 50);
window.churn = () => setTimeout(() => { (function next() { burnFor(1); Promise.resolve().then(next); })(); }, 50);
burnFor(150);
//# sourceMappingURL=hot.js.map
";
const HOT_FUNCTION: &str = "burnFor";
const HOT_SOURCE: &str = "src/hot.ts";
/// Where `burnFor` starts in [`HOT_SOURCE`], from 1: [`HOT_SCRIPT_MAP`] moves each line down 10.
const HOT_LINE: u64 = 11;
const BURN: &str = "burn(400)";
/// Gets the page stuck in a loop in `burnFor`, which never yields.
const SPIN: &str = "spin()";
/// Gets the page stuck in `burnFor` through an endless chain of microtasks.
const CHURN: &str = "churn()";
const STUCK: &str = "/stuck";
/// [`HOT_PAGE`] that gets stuck in [`CHURN`] once it loads.
const STUCK_PAGE: &str = r#"<!doctype html><title>Stuck</title><h1>Stuck page</h1><script src="/hot.js"></script><script>addEventListener('load', () => churn())</script>"#;
const DEBUGGER_STATEMENT: &str = "(() => { debugger; return document.readyState })()";
/// What a stuck page takes at most to map its frames, past finding it stuck.
const MAPPING_SLACK: Duration = Duration::from_secs(4);
const DEVTOOLS_INTERVAL_US: u32 = 1000;
/// Pages whose paths only the trace's other tabs load, so the trace file or summary naming them
/// shows those tabs leaked into it.
const NEIGHBOUR_PAGE: &str = "/neighbour-tab";
const OTHER_PROFILE_PAGE: &str = "/other-profile-tab";
const LCP_ELEMENT: &str = "h1";
static HOT_SCRIPT_MAP: LazyLock<String> = LazyLock::new(|| shifted_map(HOT_SCRIPT, HOT_SOURCE));
const LEAKY: &str = "/leaky";
const LEAKY_SCRIPT_PATH: &str = "/leaky.js";
const LEAKY_SCRIPT_MAP_PATH: &str = "/leaky.js.map";
const LEAKY_PAGE: &str =
    r#"<!doctype html><title>Leaky</title><h1>Leaky page</h1><script src="/leaky.js"></script>"#;
/// Keeps what `allocate` makes, and the DOM nodes `leak` detaches, each carrying
/// [`HEAP_CANARY`] in an attribute, its text, and a string a `LeakyThing` holds.
const LEAKY_SCRIPT: &str = "function makeThings(count) {
  const made = [];
  for (let i = 0; i < count; i++) made.push(new Array(64).fill(i));
  return made;
}
class LeakyThing { constructor(note) { this.note = note; } }
const secret = ['HEAP', 'CANARY', '7f3d'].join('');
window.kept = [];
window.leaked = [];
window.leakedThings = [];
window.allocate = (count) => window.kept.push(makeThings(count));
window.leak = (count) => {
  for (let i = 0; i < count; i++) {
    const div = document.createElement('div');
    div.className = secret;
    div.id = secret + i;
    div.textContent = secret;
    document.body.append(div);
    div.remove();
    window.leaked.push(div);
    window.leakedThings.push(new LeakyThing(secret + i));
  }
  return window.leaked.length;
};
//# sourceMappingURL=leaky.js.map
";
static LEAKY_SCRIPT_MAP: LazyLock<String> =
    LazyLock::new(|| shifted_map(LEAKY_SCRIPT, LEAKY_SOURCE));
const LEAKY_SOURCE: &str = "src/leaky.ts";
const LEAKY_FUNCTION: &str = "makeThings";
/// Where `makeThings` starts in [`LEAKY_SOURCE`], from 1.
const LEAKY_LINE: u64 = 11;
const LEAKY_CLASS: &str = "LeakyThing";
const DETACHED_DIV: &str = "<div>";
const HEAP_CANARY: &str = "HEAPCANARY7f3d";
const LEAKED_DIVS: u64 = 50;
const ALLOCATE: &str = "allocate(20000)";
const KEEP_JUNK: &str = "window.junk = makeThings(50000); 1";
const DROP_JUNK: &str = "window.junk = null; 1";
const COVERED: &str = "/covered";
const COVERED_SCRIPT_PATH: &str = "/covered.js";
const COVERED_SCRIPT_MAP_PATH: &str = "/covered.js.map";
const COVERED_STYLES_PATH: &str = "/covered.css";
const COVERED_PAGE: &str = r#"<!doctype html><title>Covered</title><link rel="stylesheet" href="/covered.css"><style>p { margin: 0 } .never-DEADCODECANARY91 { margin: 1px }</style><h1 class="shown">Covered</h1><p>covered</p><script src="/covered.js"></script><script>window.inlineRan = true;</script>"#;
/// Calls `showCovered` as it loads, never `neverCalled`, which holds [`COVERAGE_CANARY`].
const COVERED_SCRIPT: &str = "function showCovered() {
  document.title = 'Covered ready';
  return 1;
}
function neverCalled() {
  const canary = 'DEADCODECANARY91';
  return canary.length;
}
showCovered();
//# sourceMappingURL=covered.js.map
";
static COVERED_SCRIPT_MAP: LazyLock<String> =
    LazyLock::new(|| shifted_map(COVERED_SCRIPT, COVERED_SOURCE));
const COVERED_STYLES: &str = ".shown { color: teal }\n.never-DEADCODECANARY91 { color: red }\n";
const COVERED_SOURCE: &str = "src/covered.ts";
const COVERED_STYLES_FILE: &str = "covered.css";
const COVERED_INLINE: &str = "covered#inline";
const COVERED_TITLE: &str = "Covered ready";
const DEAD_FUNCTION: &str = "neverCalled";
/// Where `neverCalled` starts in [`COVERED_SOURCE`], from 1.
const DEAD_LINE: u64 = 15;
const COVERAGE_CANARY: &str = "DEADCODECANARY91";
const COVERAGE_EXTENSION: &str = ".coverage.json";
const SMALL_QUOTA: u64 = 64 * 1024;
/// [`FETCH_SECOND`] past the HTTP cache, so only the network answers it.
const FETCH_SECOND_UNCACHED: &str = "fetch('/second', { cache: 'no-store' }).then(response => response.ok ? 'loaded' : 'failed', () => 'blocked')";
const FETCH_REFUSED: &str = "blocked";
const THROTTLED_CPU: f64 = 4.0;
const VIEWER_VIEWPORT: (u32, u32) = (700, 500);
const VIEWPORT_WIDTH: &str = "innerWidth";
const ROUTED: &str = "/routed";
const ROUTED_PATTERN: &str = "*/routed";
const SECOND_PATTERN: &str = "*/second";
const MOCK_STATUS: u16 = 503;
const MOCK_HEADER: &str = "X-Mock";
const MOCK_HEADER_VALUE: &str = "yes";
const MOCK_BODY: &str = "mocked";
/// Fetches [`ROUTED`] past the HTTP cache, answered as `status|x-mock|body`.
const FETCH_ROUTED: &str = "fetch('/routed', { cache: 'no-store' }).then(response => response.text().then(text => [response.status, response.headers.get('x-mock'), text].join('|')), () => 'blocked')";
const MOCKED: &str = "503|yes|mocked";
const UNMOCKED_PREFIX: &str = "200||";
const ROUTE_DELAY_MS: u64 = 800;
/// The least a fetch [`ROUTE_DELAY_MS`] delays takes as the page measures it, below the delay for
/// the page's coarse clock.
const DELAYED_AT_LEAST_MS: f64 = 700.0;
const TIME_ROUTED: &str = "(async () => { const start = performance.now(); await fetch('/routed', { cache: 'no-store' }); return performance.now() - start; })()";
const START_ROUTED: &str = "window.routed = fetch('/routed', { cache: 'no-store' }).then(response => response.status, () => 'failed'); 1";
const ROUTED_ANSWER: &str = "window.routed";
const BLOCKED_FIELD: &str = "blocked";
const ROUTED_FIELD: &str = "routed";
const STATUS_FIELD: &str = "status";
const INTERCEPTED_FIELD: &str = "intercepted";
const WORKERS: &str = "/workers";
const WORKER_SCRIPT: &str = "/workers/worker.js";
/// The frame [`WORKERS_PAGE`] loads from `localhost`, another site than the lab's `127.0.0.1`.
const WORKERS_FRAME: &str = "/workers/frame";
const WORKER_DATA: &str = "/workers/data";
const FRAME_DATA: &str = "/workers/frame-data";
const WORKERS_DATA_BODY: &str = r#"{"from":"a worker or frame"}"#;
/// What fetching [`WORKER_DATA`] or [`FRAME_DATA`] answers, as `status|x-mock|body`.
const WORKERS_DATA_FETCHED: &str = r#"200||{"from":"a worker or frame"}"#;
const WORKER_HOT_FUNCTION: &str = "burnInWorker";
/// Fetches what it is told, past the HTTP cache, as [`FETCH_ROUTED`] answers, or burns 400 ms
/// in [`WORKER_HOT_FUNCTION`] when told `burn`.
const WORKER_SCRIPT_BODY: &str = "const fetched = url => fetch(url, { cache: 'no-store' }).then(response => response.text().then(text => [response.status, response.headers.get('x-mock'), text].join('|')), () => 'blocked');
function burnInWorker(ms) { const end = performance.now() + ms; let spun = 0; while (performance.now() < end) spun += Math.sqrt(spun + 1); return spun; }
onmessage = async ({ data }) => postMessage(data === 'burn' ? String(burnInWorker(400) > 0) : await fetched(data));";
/// Starts a worker and a frame of another site, which has a worker of its own and says it is
/// ready once that answered. `inWorker` and `inFrame` hand a message to either.
const WORKERS_PAGE: &str = r#"<!doctype html><title>Workers</title><script>
const worker = new Worker('/workers/worker.js');
window.inWorker = message => new Promise(resolve => { worker.onmessage = ({ data }) => resolve(data); worker.postMessage(message); });
const frame = document.createElement('iframe');
frame.src = location.origin.replace('127.0.0.1', 'localhost') + '/workers/frame';
const fromFrame = () => new Promise(resolve => addEventListener('message', function heard({ data, source }) { if (source === frame.contentWindow) { removeEventListener('message', heard); resolve(data); } }));
window.frameReady = fromFrame();
window.inFrame = message => { const answer = fromFrame(); frame.contentWindow.postMessage(message, '*'); return answer; };
document.documentElement.append(frame);
</script>"#;
const WORKERS_FRAME_PAGE: &str = r#"<!doctype html><title>Frame</title><script>
const fetched = url => fetch(url, { cache: 'no-store' }).then(response => response.text().then(text => [response.status, response.headers.get('x-mock'), text].join('|')), () => 'blocked');
addEventListener('message', async ({ data, source }) => source.postMessage(await fetched(data), '*'));
const worker = new Worker('/workers/worker.js');
worker.onmessage = ({ data }) => parent.postMessage(data, '*');
worker.postMessage('/workers/data');
</script>"#;
const FRAME_READY: &str = "window.frameReady";
/// At the site's root, so its scope covers [`WORKERS`].
const SERVICE_WORKER: &str = "/workers-sw.js";
const SERVICE_WORKER_BODY: &str = "addEventListener('fetch', () => {});";
const SERVICE_WORKER_ACTIVE: &str = "active";
const REGISTER_SERVICE_WORKER: &str = "navigator.serviceWorker.register('/workers-sw.js').then(() => navigator.serviceWorker.ready).then(registration => registration.active.state === 'activated' || registration.active.state === 'activating' ? 'active' : registration.active.state)";
const REALMS: &str = "/realms";
const REALMS_WORKER: &str = "/realms.js";
/// Hands code to `everywhere`, which runs it in the page, in a worker of the page, in a frame of
/// another site and in a worker of that frame, and answers with what each answered.
const REALMS_PAGE: &str = r#"<!doctype html><title>Realms</title><body><script>
const worker = new Worker('/realms.js');
const told = (target, code) => new Promise(answered => { const { port1, port2 } = new MessageChannel(); port1.onmessage = ({ data }) => answered(data); target.postMessage(code, { targetOrigin: '*', transfer: [port2] }); });
const here = async code => [await eval(code), await told(worker, code)];
onmessage = async ({ data, ports: [port] }) => port?.postMessage(await here(data));
if (top === self) {
  const frame = document.createElement('iframe');
  const framed = new Promise(loaded => frame.onload = loaded);
  frame.src = location.href.replace('127.0.0.1', 'localhost');
  document.body.append(frame);
  window.everywhere = async code => { await framed; return [...await here(code), ...await told(frame.contentWindow, code)]; };
}
</script>"#;
const REALMS_WORKER_BODY: &str =
    "onmessage = async ({ data, ports: [port] }) => port.postMessage(await eval(data));";
/// Names what a realm can start whose requests interception can miss.
const START_UNSEEN: &str = "(async () => { const started = []; const starts = { WebSocket: () => new WebSocket('{other}'.replace('http', 'ws')), WebSocketStream: () => new WebSocketStream('{other}'.replace('http', 'ws')), WebTransport: () => new WebTransport('{other}'.replace('http', 'https')), RTCPeerConnection: () => new RTCPeerConnection(), webkitRTCPeerConnection: () => new webkitRTCPeerConnection(), SharedWorker: () => new SharedWorker('data:text/javascript,'), ServiceWorker: () => navigator.serviceWorker.register('/workers-sw.js'), fetchLater: () => fetchLater('{other}', { activateAfter: 0 }) }; for (const [name, start] of Object.entries(starts)) { try { await start(); started.push(name); } catch {} } return started; })()";
const UNSEEN_IN_A_DOCUMENT: [&str; 8] = [
    "WebSocket",
    "WebSocketStream",
    "WebTransport",
    "RTCPeerConnection",
    "webkitRTCPeerConnection",
    "SharedWorker",
    "ServiceWorker",
    "fetchLater",
];
const UNSEEN_IN_A_WORKER: [&str; 3] = ["WebSocket", "WebSocketStream", "WebTransport"];
/// Signs in through `{other}` with FedCM, whose requests interception never sees.
const SIGN_IN: &str = "navigator.credentials.get({ identity: { providers: [{ configURL: '{other}/id.json', clientId: 'page' }] } })";
const MAKE_A_CREDENTIAL: &str = "navigator.credentials.create()";
const TAKEN_FROM_THE_PAGE: &str = "SecurityError: Caudra blocks";
const SIGN_INS_OFFERED: &str =
    "['IdentityCredential', 'PublicKeyCredential'].filter(name => name in window)";
/// Runs `{code}` in a blank popup as soon as it opened it, then loads `/second` and `/asked` in
/// frames of the popup.
const THROUGH_A_POPUP: &str = "(async () => { const popup = open('about:blank'); const started = popup.eval({code}); for (const path of ['/second', '/asked']) { const frame = popup.document.createElement('iframe'); const loaded = new Promise(done => frame.onload = done); frame.src = location.origin + path; popup.document.body.append(frame); await loaded; } return started; })()";
const CODE: &str = "{code}";
const IN_WORKER: &str = "inWorker";
const IN_FRAME: &str = "inFrame";
const BURN_MESSAGE: &str = "burn";
const IFRAME_TARGET: &str = "iframe";
const TARGET_FIELD: &str = "target";
const MS_FIELD: &str = "ms";
/// Shows the page its `src` names in a frame of its own, styled by `style`, beside a button.
const FRAMING: &str = "/framing";
const FRAMING_PAGE: &str = r#"<!doctype html><title>Framing</title><style>body { margin: 0; height: 3000px }</style>
<button style="position: absolute; left: 10px; top: 10px" onclick="document.title = 'saved'">Save</button>
<script>
const asked = new URLSearchParams(location.search);
const inner = document.createElement('iframe');
inner.style.cssText = 'position: absolute; ' + asked.get('style');
inner.src = asked.get('src');
document.body.append(inner);
</script>"#;
const FRAME_STYLE: &str =
    "left: 100px; top: 50px; width: 400px; height: 300px; border: 5px solid; padding: 7px";
/// Where [`FRAME_STYLE`] puts the frame's own viewport.
const FRAME_AT: [i64; 2] = [112, 62];
const NESTED_STYLE: &str = "left: 20px; top: 40px; width: 300px; height: 200px; border: 3px solid";
const NESTED_AT: [i64; 2] = [23, 43];
const BELOW_STYLE: &str = "left: 100px; top: 1500px; width: 400px; height: 300px; border: 0";
const SCALED_STYLE: &str = "left: 100px; top: 50px; width: 400px; height: 300px; border: 0; transform: scale(1.5); transform-origin: 0 0";
/// A page of controls a frame shows, which writes what it heard into its text.
const FRAMED: &str = "/framed";
const CONTROLS_PAGE: &str = r#"<!doctype html><title>Framed</title>
<style>body { margin: 0; height: 2000px } p { position: absolute; left: 10px; margin: 0 } button, input, select { width: 120px; height: 20px; box-sizing: border-box; vertical-align: top }</style>
<p style="position: fixed; left: 150px; top: 0"><output id="said">Words in the frame</output></p>
<p style="top: 10px"><button onclick="say('bought')">Buy</button></p>
<p style="top: 40px"><input aria-label="Name" oninput="say('name ' + this.value)" onkeydown="if (event.key === 'Enter') say('entered ' + this.value)"></p>
<p style="top: 70px"><select aria-label="Size" onchange="say('size ' + this.value)"><option>S</option><option>L</option></select></p>
<p style="top: 100px"><input aria-label="Secret" type="password" value="hunter2"></p>
<p style="top: 130px"><input aria-label="Code" autocomplete="one-time-code" value="123456"></p>
<p style="top: 160px"><span role="listbox" style="display: block; width: 120px; height: 40px; overflow: auto" aria-label="Log"><span style="display: block; height: 400px">Lines</span></span></p>
<p style="top: 240px"><button onclick="picked.click()">Attach</button><input id="picked" type="file" hidden onchange="say('picked ' + this.files[0].name)"></p>
<p style="top: 1500px"><button onclick="say('reached')">Deep</button></p>
<script>const say = (words) => (said.textContent = words); onmessage = ({ data }) => eval(data);</script>"#;
/// The same page under a URL a captcha's frame has.
const CAPTCHA_PATH: &str = "/recaptcha/anchor";
/// A canvas under a button, which writes what the pointer did there into its text.
const CANVAS: &str = "/canvas";
const CANVAS_PAGE: &str = r#"<!doctype html><title>Canvas</title><style>body { margin: 0; height: 2000px }</style>
<button style="display: block; width: 120px; height: 20px" onclick="said.textContent = 'pressed'">Undo</button>
<canvas width="300" height="200" aria-label="Room" style="display: block"></canvas>
<output id="said">Nothing yet</output>
<script>
const canvas = document.querySelector('canvas');
const at = (event) => event.offsetX + ',' + event.offsetY;
let from = null;
let moves = 0;
canvas.onmousedown = (event) => { from = at(event); moves = 0; };
canvas.onmousemove = (event) => { moves += event.buttons === 1 ? 1 : 0; };
canvas.onmouseup = (event) => { said.textContent = from === at(event) ? 'clicked ' + from : 'dragged ' + from + ' to ' + at(event) + (moves > 1 ? ' smoothly' : ' at once'); };
canvas.addEventListener('wheel', (event) => { event.preventDefault(); said.textContent = 'zoomed ' + event.deltaY + ' at ' + at(event); }, { passive: false });
</script>"#;
/// Where a point of its canvas lies in the page.
const CANVAS_TOP: f64 = 20.0;
/// A box to drag onto another, which tells what it got.
const DRAGGABLE: &str = "/draggable";
const DRAGGABLE_PAGE: &str = r#"<!doctype html><title>Draggable</title><style>body { margin: 0 } div { position: absolute; top: 10px; width: 80px; height: 80px }</style>
<div draggable="true" style="left: 10px" ondragstart="event.dataTransfer.setData('text/plain', 'a wall')">Wall</div>
<div style="left: 200px" ondragover="event.preventDefault()" ondrop="event.preventDefault(); this.textContent = 'got ' + event.dataTransfer.getData('text/plain')">Room</div>"#;
/// Long enough for a drag to begin, and shorter than one on a canvas that takes a second a move.
const CUT_SHORT: Duration = Duration::from_secs(3);
const FRAMED_TITLE: &str = "Framed";
const FRAMED_TEXT: &str = "Words in the frame";
/// Where [`CONTROLS_PAGE`] has its first button.
const BUY_BOX: [i64; 4] = [10, 10, 120, 20];
const LOCALHOST: &str = "localhost";
const PLAYWRIGHT_SHELLS: &str = ".cache/ms-playwright";
const SHELL_PREFIX: &str = "chromium_headless_shell-";
const SHELL_LAYOUT: &str = "chrome-headless-shell-linux64/chrome-headless-shell";

struct Lab {
    supervisor: Arc<Supervisor>,
    profile: PathBuf,
    site: String,
    state: TempDir,
    /// What the agent's tabs are held to from its next call on.
    policy: Mutex<Option<Arc<dyn RequestPolicy>>>,
}

impl Lab {
    fn hold_to(&self, policy: Option<Arc<dyn RequestPolicy>>) {
        *self.policy.lock().unwrap() = policy;
    }

    /// Holds the agent to a policy that blocks `path` of any site.
    fn block(&self, path: &'static str) {
        self.hold_to(Some(Arc::new(move |request: &Paused<'_>| {
            match request.url.ends_with(path) {
                true => Verdict::Block(AGENT_POLICY.into()),
                false => Verdict::Allow,
            }
        })));
    }

    /// Another profile's browser beside the lab's, on the same executable.
    fn other_profile(&self) -> Arc<Supervisor> {
        supervisor(
            self.supervisor.executable().clone(),
            self.state.path(),
            OTHER_PROFILE,
        )
    }

    /// Project [`PROJECT`] as its viewers see it, in the lab's browser only.
    fn view(&self) -> ProjectView {
        project_view(&self.supervisor, PROJECT)
    }
}

/// Project `project` as its viewers see it, in `supervisor`'s browser only.
fn project_view(supervisor: &Arc<Supervisor>, project: &str) -> ProjectView {
    let (listing, holding) = (Arc::clone(supervisor), Arc::clone(supervisor));
    let (listed, held) = (project.to_owned(), project.to_owned());
    ProjectView {
        project: project.to_owned(),
        retired: CancellationToken::new(),
        tabs: Arc::new(move || match listing.current() {
            Some(browser) => browser.tabs_message(&listed),
            None => ServerMessage::Tabs {
                tabs: Vec::new(),
                active: None,
            },
        }),
        holding: Arc::new(move |tab| {
            holding
                .current()
                .filter(|browser| browser.belongs(tab, &held))
        }),
        tabs_changed: watch::channel(0).1,
    }
}

fn supervisor(executable: Found, state: &Path, name: &str) -> Arc<Supervisor> {
    supervisor_loading(executable, state, name, no_extensions(), WebUserAgent::Auto)
}

fn no_extensions() -> ProfileCheck {
    Arc::new(|| Ok(Some(Vec::new())))
}

/// A supervisor whose profile loads the extensions `extensions` names at each launch, and whose
/// browser tells sites it is what `user_agent` says.
fn supervisor_loading(
    executable: Found,
    state: &Path,
    name: &str,
    extensions: ProfileCheck,
    user_agent: WebUserAgent,
) -> Arc<Supervisor> {
    supervisor_rendering(
        executable,
        state,
        name,
        extensions,
        user_agent,
        BrowserWebgl::Auto,
    )
}

/// [`supervisor_loading`] whose browser renders WebGL as `webgl` says.
fn supervisor_rendering(
    executable: Found,
    state: &Path,
    name: &str,
    extensions: ProfileCheck,
    user_agent: WebUserAgent,
    webgl: BrowserWebgl,
) -> Arc<Supervisor> {
    let files = state.join(FILES).join(name);
    Supervisor::new(Launch {
        executable,
        profile: Profile {
            name: name.to_owned(),
            dir: state.join(PROFILES).join(name),
            lock: state.join(LOCKS).join(name),
        },
        extensions,
        files: Files {
            downloads: files.join(DOWNLOADS),
            uploads: files.join("uploads"),
            incognito: files.join(INCOGNITO),
            shown: state.join(SHOWN),
            captures: files.join(CAPTURES),
        },
        log: state.join(format!("{name}.log")),
        sandbox: Sandbox::of_this_machine(ALLOW_UNSANDBOXED),
        names: TabNames::default(),
        user_agent,
        webgl,
    })
}

/// A browser on a fresh profile and a loopback site, or `None` with the reason printed.
fn lab() -> Option<Lab> {
    lab_loading(no_extensions(), WebUserAgent::Auto)
}

/// [`lab`] whose profile loads the extensions `extensions` names at each launch and whose browser
/// tells sites it is what `user_agent` says, `None` with the reason printed where the browser
/// found runs none.
fn lab_loading(extensions: ProfileCheck, user_agent: WebUserAgent) -> Option<Lab> {
    lab_launching(|found, state| supervisor_loading(found, state, PROFILE, extensions, user_agent))
}

/// [`lab`] whose browser renders WebGL as `webgl` says.
fn lab_rendering(webgl: BrowserWebgl) -> Option<Lab> {
    lab_launching(|found, state| {
        supervisor_rendering(
            found,
            state,
            PROFILE,
            no_extensions(),
            WebUserAgent::Auto,
            webgl,
        )
    })
}

fn lab_launching(supervised: impl FnOnce(Found, &Path) -> Arc<Supervisor>) -> Option<Lab> {
    let state = TempDir::new().unwrap();
    let found = match discover(&Places::of_this_machine(None, state.path().join("cache"))) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("skipped: {error}");
            return None;
        }
    };
    if found.flavor == Flavor::HeadlessShell {
        eprintln!("skipped: {HEADLESS_SHELL}");
        return None;
    }
    Some(Lab {
        supervisor: supervised(found, state.path()),
        profile: state.path().join(PROFILES).join(PROFILE),
        site: serve_site(),
        state,
        policy: Mutex::default(),
    })
}

/// Answers each connection on a thread of its own: Chromium opens sockets it may never use, and
/// one left waiting would hold up every request after it.
fn serve_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap_or_default();
                let body_length = content_length(&mut reader);
                let _ = io::copy(&mut reader.take(body_length), &mut io::sink());
                let (content_type, body) = page(&request);
                let (status, headers) = exchange(&request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{headers}Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    site
}

/// The `Content-Length` of the request whose headers `reader` reads up to their end.
fn content_length(reader: &mut impl BufRead) -> u64 {
    let mut length = 0;
    let mut header = String::new();
    while reader.read_line(&mut header).is_ok_and(|read| read > 0) && header != "\r\n" {
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case(CONTENT_LENGTH)
        {
            length = value.trim().parse().unwrap_or_default();
        }
        header.clear();
    }
    length
}

/// The status and headers beyond the type the site answers a request line with.
fn exchange(request: &str) -> (&'static str, String) {
    match request.split_whitespace().nth(1).unwrap_or_default() {
        NET_MISSING => (MISSING_STATUS, String::new()),
        NET_REDIRECT => (FOUND, format!("Location: {NET_API}?page=2\r\n")),
        NET_LOGIN => (
            OK,
            format!("Set-Cookie: sid={NET_CANARY}; HttpOnly; Path=/\r\n"),
        ),
        _ => (OK, String::new()),
    }
}

/// The type and body the site answers a request line with.
fn page(request: &str) -> (&'static str, &'static str) {
    match request.split_whitespace().nth(1).unwrap_or_default() {
        NET => (HTML, NET_PAGE.as_str()),
        NET_STYLES => (CSS, DOM_STYLES),
        NET_LOGIN => (JSON, NET_LOGIN_BODY),
        NET_SECOND => (HTML, SECOND_PAGE),
        api if api.starts_with(NET_API) => (JSON, NET_API_BODY.as_str()),
        SECOND => (HTML, SECOND_PAGE),
        DOWNLOAD => (OCTET_STREAM, DOWNLOAD_BODY),
        DOM => (HTML, DOM_PAGE),
        DOM_STYLES_PATH => (CSS, DOM_STYLES),
        DOT => (SVG, DOT_SVG),
        ALERT => (HTML, ALERT_PAGE),
        LEAVING => (HTML, LEAVING_PAGE),
        RELOADING => (HTML, RELOADING_PAGE),
        WRAPPED => (HTML, WRAPPED_PAGE),
        BUSY => (HTML, BUSY_PAGE),
        WEBGL => (HTML, WEBGL_PAGE),
        HIDDEN_FIELD => (HTML, HIDDEN_FIELD_PAGE),
        CROWDED => (HTML, CROWDED_PAGE),
        STACKED => (HTML, STACKED_PAGE),
        SELECT => (HTML, SELECT_PAGE),
        CURSORS => (HTML, CURSORS_PAGE),
        ORIGIN => (HTML, ORIGIN_PAGE.as_str()),
        FORM => (HTML, FORM_PAGE),
        framing if framing.starts_with(FRAMING) => (HTML, FRAMING_PAGE),
        FRAMED | CAPTCHA_PATH => (HTML, CONTROLS_PAGE),
        CANVAS => (HTML, CANVAS_PAGE),
        DRAGGABLE => (HTML, DRAGGABLE_PAGE),
        UPLOAD => (HTML, UPLOAD_PAGE),
        COMBO => (HTML, COMBO_PAGE),
        MODAL => (HTML, MODAL_PAGE),
        EDITOR => (HTML, EDITOR_PAGE),
        ARTICLE => (HTML, ARTICLE_PAGE),
        LATE => (HTML, LATE_PAGE),
        FILTER_LIST_PATH => (CSS, FILTER_LIST),
        ADS => (HTML, ADS_PAGE),
        BANNER_PATH => (JAVASCRIPT, BANNER_SCRIPT),
        PIXEL_PATH => (SVG, DOT_SVG),
        HEAVY => (HTML, HEAVY_PAGE.as_str()),
        asset if asset.starts_with(HEAVY_ASSET_PREFIX) && asset.ends_with(".js") => {
            (JAVASCRIPT, BANNER_SCRIPT)
        }
        asset if asset.starts_with(HEAVY_ASSET_PREFIX) => (SVG, DOT_SVG),
        ORIGIN_SCRIPT_PATH => (JAVASCRIPT, ORIGIN_SCRIPT),
        ORIGIN_SCRIPT_MAP_PATH => (JSON, ORIGIN_SCRIPT_MAP),
        ORIGIN_STYLES_PATH => (CSS, ORIGIN_STYLES),
        ORIGIN_STYLES_MAP_PATH => (JSON, ORIGIN_STYLES_MAP),
        HOT => (HTML, HOT_PAGE),
        STUCK => (HTML, STUCK_PAGE),
        HOT_SCRIPT_PATH => (JAVASCRIPT, HOT_SCRIPT),
        HOT_SCRIPT_MAP_PATH => (JSON, HOT_SCRIPT_MAP.as_str()),
        LEAKY => (HTML, LEAKY_PAGE),
        LEAKY_SCRIPT_PATH => (JAVASCRIPT, LEAKY_SCRIPT),
        LEAKY_SCRIPT_MAP_PATH => (JSON, LEAKY_SCRIPT_MAP.as_str()),
        COVERED => (HTML, COVERED_PAGE),
        COVERED_SCRIPT_PATH => (JAVASCRIPT, COVERED_SCRIPT),
        COVERED_SCRIPT_MAP_PATH => (JSON, COVERED_SCRIPT_MAP.as_str()),
        COVERED_STYLES_PATH => (CSS, COVERED_STYLES),
        WORKERS => (HTML, WORKERS_PAGE),
        WORKER_SCRIPT => (JAVASCRIPT, WORKER_SCRIPT_BODY),
        SERVICE_WORKER => (JAVASCRIPT, SERVICE_WORKER_BODY),
        WORKERS_FRAME => (HTML, WORKERS_FRAME_PAGE),
        WORKER_DATA | FRAME_DATA => (JSON, WORKERS_DATA_BODY),
        REALMS => (HTML, REALMS_PAGE),
        REALMS_WORKER => (JAVASCRIPT, REALMS_WORKER_BODY),
        _ => (HTML, LAB_PAGE),
    }
}

async fn run(lab: &Lab, request: AgentRequest) -> Result<Value, BrowserError> {
    run_as(lab, Some(SESSION), request).await
}

async fn run_as(
    lab: &Lab,
    session: Option<&str>,
    request: AgentRequest,
) -> Result<Value, BrowserError> {
    let policy = lab.policy.lock().unwrap().clone();
    let caller = Caller { session, policy };
    agent::run(&lab.supervisor, PROJECT, caller, request).await
}

/// Retries `check` until it yields a value or [`DEADLINE`] passes.
async fn eventually<T, F: Future<Output = Option<T>>>(mut check: impl FnMut() -> F) -> T {
    time::timeout(DEADLINE, async {
        loop {
            if let Some(value) = check().await {
                return value;
            }
            time::sleep(POLL).await;
        }
    })
    .await
    .expect("condition never held")
}

async fn evaluate(lab: &Lab, tab: &str, expression: &str) -> Value {
    let reply = run(
        lab,
        AgentRequest::Evaluate {
            tab: Some(tab.to_owned()),
            expression: expression.to_owned(),
            frame: None,
        },
    )
    .await
    .unwrap();
    reply["value"].clone()
}

async fn open(lab: &Lab, path: &str) -> String {
    open_url(lab, format!("{}{path}", lab.site)).await
}

async fn open_url(lab: &Lab, url: String) -> String {
    let opened = run(
        lab,
        AgentRequest::Open {
            url,
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    opened["tab"].as_str().unwrap().to_owned()
}

/// Opens `path`, shows it for as long as the session lives, and waits until it paints. The first
/// paint in a browser waits for its GPU process to start, which takes seconds while many browsers
/// start at once.
async fn open_painted(lab: &Lab, path: &str) -> (String, ViewerSession) {
    let tab = open(lab, path).await;
    let browser = lab.supervisor.current().unwrap();
    let shown = browser.attach(&tab).await.unwrap();
    eventually(|| async { (evaluate(lab, &tab, PAINTED).await == json!(true)).then_some(()) })
        .await;
    (tab, shown)
}

async fn open_incognito(lab: &Lab, path: &str) -> String {
    let opened = run(
        lab,
        AgentRequest::Open {
            url: format!("{}{path}", lab.site),
            profile: None,
            incognito: true,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    opened["tab"].as_str().unwrap().to_owned()
}

async fn observe(lab: &Lab, marks: bool, crops: &[&Element]) -> Observation {
    let observed = run(
        lab,
        AgentRequest::Observe {
            tab: None,
            marks,
            crops: crops.iter().map(|element| element.id.clone()).collect(),
            run: None,
            origins: None,
        },
    )
    .await
    .unwrap();
    serde_json::from_value(observed).unwrap()
}

/// The element of `observation` labelled `label`.
fn element(observation: &Observation, label: &str) -> Element {
    observation
        .elements
        .iter()
        .find(|element| element.label == label)
        .unwrap_or_else(|| panic!("no {label} in {:#?}", observation.elements))
        .clone()
}

/// `url` as a frame styled by `style` in a page of its own on `site`.
fn framing(site: &str, url: &str, style: &str) -> String {
    let mut framing = Url::parse(site).unwrap().join(FRAMING).unwrap();
    framing
        .query_pairs_mut()
        .append_pair("src", url)
        .append_pair("style", style);
    framing.into()
}

/// The lab's site under a host name of another site.
fn other_site(lab: &Lab) -> String {
    lab.site.replace(LOOPBACK, LOCALHOST)
}

/// Opens [`FRAMED`] of `site` in a frame styled by `style`, once an observation reads it.
async fn open_framed(lab: &Lab, site: &str, style: &str) -> (String, Observation) {
    let page = framing(&lab.site, &format!("{site}{FRAMED}"), style);
    let tab = open(lab, page.strip_prefix(&lab.site).unwrap()).await;
    (tab, framed_observation(lab, 1).await)
}

/// The first observation that reads `frames` frames.
async fn framed_observation(lab: &Lab, frames: usize) -> Observation {
    observed_until(lab, |observed| observed.frames.len() == frames).await
}

/// The first observation that `shows` what it should.
async fn observed_until(lab: &Lab, shows: impl Fn(&Observation) -> bool) -> Observation {
    eventually(|| async {
        let observed = observe(lab, false, &[]).await;
        shows(&observed).then_some(observed)
    })
    .await
}

/// Waits until an observation reads `words`.
async fn said(lab: &Lab, words: &str) {
    observed_until(lab, |observed| observed.text.contains(words)).await;
}

/// Runs `script` in the framed page, which hears it from the page around it.
async fn in_frame(lab: &Lab, tab: &str, script: &str) {
    let message = format!("frames[0].postMessage({}, '*')", json!(script));
    evaluate(lab, tab, &message).await;
}

/// Runs `op` on `element`, or on the page when `None`.
async fn act(
    lab: &Lab,
    op: Op,
    element: Option<&Element>,
    value: Option<&str>,
) -> Result<Outcome, BrowserError> {
    let done = run(
        lab,
        AgentRequest::Perform {
            tab: None,
            op,
            element: element.map(|element| element.id.clone()),
            guard: element.map(|element| element.guard.clone()),
            value: value.map(str::to_owned),
            label: None,
            role: None,
            approve: None,
            at: None,
            to: None,
        },
    )
    .await?;
    Ok(serde_json::from_value(done).unwrap())
}

/// Runs `op` at point `at`, ending at `to`, which `guard` is the view guard of.
async fn act_at(
    lab: &Lab,
    op: Op,
    at: [f64; 2],
    to: Option<[f64; 2]>,
    guard: &str,
) -> Result<Outcome, BrowserError> {
    let done = run(lab, pointing(op, at, to, guard, None)).await?;
    Ok(serde_json::from_value(done).unwrap())
}

fn pointing(
    op: Op,
    at: [f64; 2],
    to: Option<[f64; 2]>,
    guard: &str,
    approve: Option<&str>,
) -> AgentRequest {
    AgentRequest::Perform {
        tab: None,
        op,
        element: None,
        guard: Some(guard.to_owned()),
        value: None,
        label: None,
        role: None,
        at: Some(at),
        to,
        approve: approve.map(str::to_owned),
    }
}

/// Runs `op` on the element labelled `label`, of role `role` when given.
async fn act_on(
    lab: &Lab,
    op: Op,
    label: &str,
    role: Option<&str>,
    value: Option<&str>,
) -> Result<Outcome, BrowserError> {
    let done = run(
        lab,
        AgentRequest::Perform {
            tab: None,
            op,
            element: None,
            guard: None,
            value: value.map(str::to_owned),
            label: Some(label.to_owned()),
            role: role.map(str::to_owned),
            approve: None,
            at: None,
            to: None,
        },
    )
    .await?;
    Ok(serde_json::from_value(done).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_reads_and_drives_a_page() {
    let Some(lab) = lab() else { return };
    let opened = run(
        &lab,
        AgentRequest::Open {
            url: format!("{}{LAB}", lab.site),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap().to_owned();
    assert_eq!(
        (opened["title"].as_str(), opened["loaded"].as_bool()),
        (Some(LAB_TITLE), Some(true))
    );
    assert_eq!(
        lab.supervisor.current().unwrap().owner(&tab),
        Some(Owner::Agent)
    );

    let console = eventually(|| async {
        let console = run(&lab, AgentRequest::Console { tab: None })
            .await
            .unwrap();
        console["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["text"] == CONSOLE_LINE))
            .then_some(console)
    })
    .await;
    assert_eq!(console["untrusted"], true);
    let network = run(
        &lab,
        AgentRequest::Network {
            tab: None,
            filter: Filter::default(),
        },
    )
    .await
    .unwrap();
    let document = &network["requests"][0];
    assert_eq!(
        (document["url"].as_str(), document["status"].as_u64()),
        (Some(format!("{}{LAB}", lab.site).as_str()), Some(200))
    );

    let observed = observe(&lab, false, &[]).await;
    assert!(observed.untrusted);
    let button = element(&observed, "Go");
    let field = element(&observed, "Name");
    assert_eq!(
        element(&observe(&lab, false, &[]).await, "Go").id,
        button.id
    );

    act(&lab, Op::Type, Some(&field), Some(TYPED))
        .await
        .unwrap();
    assert_eq!(
        evaluate(&lab, &tab, "document.querySelector('input').value").await,
        TYPED
    );
    act(&lab, Op::Click, Some(&button), None).await.unwrap();
    assert_eq!(evaluate(&lab, &tab, "document.title").await, CLICKED);

    let paused = run(
        &lab,
        AgentRequest::Evaluate {
            tab: None,
            expression: format!("alert('{DIALOG_TEXT}')"),
            frame: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(paused["dialog"]["message"], DIALOG_TEXT);
    let answer = AgentRequest::Dialog {
        tab: None,
        accept: true,
        text: None,
    };
    run(&lab, answer).await.unwrap();
    assert_eq!(evaluate(&lab, &tab, "1 + 1").await, 2);

    let shot = run(&lab, AgentRequest::Screenshot { tab: None })
        .await
        .unwrap();
    let png = STANDARD.decode(shot["png"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(PNG_MAGIC));

    run(
        &lab,
        AgentRequest::Navigate {
            tab: None,
            url: format!("{}{SECOND}", lab.site),
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let stale = act(&lab, Op::Click, Some(&button), None).await.unwrap_err();
    assert!(stale.to_string().contains(STALE_ELEMENT), "{stale}");
    let refused = run(
        &lab,
        AgentRequest::Open {
            url: "file:///etc/passwd".to_owned(),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await;
    assert_eq!(
        refused,
        Err(BrowserError::Refused(SCHEME_REFUSED.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_observation_lists_a_forms_controls_through_shadow_roots_and_frames() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, FORM).await;

    let observed = observe(&lab, false, &[]).await;
    let again = observe(&lab, false, &[]).await;

    let name = element(&observed, "Full name");
    assert_eq!(
        (name.role.as_str(), name.value.as_deref()),
        ("textbox", Some(""))
    );
    assert_eq!(name.ops, [Op::Click, Op::Type, Op::Press]);
    let secret = element(&observed, "Password");
    assert_eq!(
        (secret.sensitive, secret.value, secret.filled),
        (true, None, Some(true))
    );
    let plan = element(&observed, "Plan");
    assert_eq!(
        (plan.role.as_str(), plan.ops.as_slice()),
        ("combobox", [Op::Select].as_slice())
    );
    assert_eq!(
        plan.options
            .iter()
            .map(|option| option.label.as_str())
            .collect::<Vec<_>>(),
        ["Free", "Pro plan"]
    );
    assert_eq!(element(&observed, "Terms").checked, Some(false));
    assert_eq!(element(&observed, "Log").ops, [Op::ScrollDown]);
    assert_eq!(element(&observed, "Next page").role, "link");
    let inner = element(&observed, "Inner");
    let shadow = element(&observed, "Shadow");
    assert!(inner.in_viewport && shadow.in_viewport);
    let frame = evaluate(&lab, &tab, FRAME_BOX).await;
    let [x, y, width, height] = inner.bbox;
    let (left, top) = (frame[0].as_i64().unwrap(), frame[1].as_i64().unwrap());
    assert!(
        x >= left
            && y >= top
            && x + width <= left + frame[2].as_i64().unwrap()
            && y + height <= top + frame[3].as_i64().unwrap(),
        "the frame's button {:?} lies in the frame {frame}",
        inner.bbox
    );
    assert!(observed.text.contains(FORM_TEXT), "{}", observed.text);
    assert_eq!(observed.left_out.elements, 0);
    assert_eq!(again.page_key, observed.page_key);
    assert_eq!(
        again
            .elements
            .iter()
            .map(|element| (&element.id, &element.guard))
            .collect::<Vec<_>>(),
        observed
            .elements
            .iter()
            .map(|element| (&element.id, &element.guard))
            .collect::<Vec<_>>(),
        "ids and guards hold while nothing changes"
    );
}

fn at([x, y]: [i64; 2], [left, top, width, height]: [i64; 4]) -> [i64; 4] {
    [x + left, y + top, width, height]
}

/// A frame of another site runs in a renderer of its own; one on another port of the same host
/// shares the page's.
#[test_case(true ; "of_another_site")]
#[test_case(false ; "of_another_origin_on_the_same_site")]
#[tokio::test(flavor = "multi_thread")]
async fn an_observation_reads_a_frame_of_another_origin(cross_site: bool) {
    let Some(lab) = lab() else { return };
    let site = match cross_site {
        true => other_site(&lab),
        false => serve_site(),
    };

    let (tab, observed) = open_framed(&lab, &site, FRAME_STYLE).await;

    let [frame] = observed.frames.as_slice() else {
        panic!("one frame expected: {:?}", observed.frames);
    };
    assert_eq!((frame.id.as_str(), &frame.origin), ("f1", &site));
    assert_eq!(frame.url, format!("{site}{FRAMED}"));
    let buy = element(&observed, "Buy");
    assert_eq!(buy.bbox, at(FRAME_AT, BUY_BOX));
    assert!(buy.id.starts_with("f1e") && buy.in_viewport, "{buy:?}");
    assert!(!element(&observed, "Save").id.starts_with('f'));
    assert!(!element(&observed, "Deep").in_viewport);
    assert_eq!(element(&observed, FRAMED_TITLE).role, "document");
    assert!(
        observed
            .text
            .contains(&format!("[frame f1 {site}]\n{FRAMED_TEXT}")),
        "{}",
        observed.text
    );
    for secret in ["Secret", "Code"] {
        let field = element(&observed, secret);
        assert_eq!((field.sensitive, field.value), (true, None));
    }
    assert_eq!(observed.left_out.frames, [""; 0]);

    evaluate(&lab, &tab, "scrollTo(0, 30)").await;
    let scrolled = observe(&lab, false, &[]).await;
    let [x, y, ..] = buy.bbox;
    assert_eq!(element(&scrolled, "Buy").bbox[..2], [x, y - 30]);
    assert_eq!(element(&scrolled, "Buy").guard, buy.guard);
    assert_ne!(scrolled.view_guard, observed.view_guard);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nested_frame_and_a_scaled_one_lie_where_the_viewport_shows_them() {
    let Some(lab) = lab() else { return };
    let framed = format!("{}{FRAMED}", lab.site);
    let nested = framing(&other_site(&lab), &framed, NESTED_STYLE);
    let page = framing(&lab.site, &nested, FRAME_STYLE);
    open(&lab, page.strip_prefix(&lab.site).unwrap()).await;
    let observed = framed_observation(&lab, 2).await;
    let [x, y] = NESTED_AT;
    let buy = element(&observed, "Buy");
    assert_eq!(buy.bbox, at(FRAME_AT, at([x, y], BUY_BOX)));

    act(&lab, Op::Click, Some(&buy), None).await.unwrap();
    said(&lab, "bought").await;

    let (_, observed) = open_framed(&lab, &other_site(&lab), SCALED_STYLE).await;
    let buy = element(&observed, "Buy");
    assert_eq!(buy.bbox, [115, 65, 180, 30]);
    act(&lab, Op::Click, Some(&buy), None).await.unwrap();
    said(&lab, "bought").await;
}

#[test_case(true ; "of_another_site")]
#[test_case(false ; "of_another_origin_on_the_same_site")]
#[tokio::test(flavor = "multi_thread")]
async fn every_op_works_in_a_frame_by_id_and_by_label(cross_site: bool) {
    let Some(lab) = lab() else { return };
    let site = match cross_site {
        true => other_site(&lab),
        false => serve_site(),
    };
    let (_, observed) = open_framed(&lab, &site, FRAME_STYLE).await;

    let clicked = act(&lab, Op::Click, Some(&element(&observed, "Buy")), None)
        .await
        .unwrap();
    said(&lab, "bought").await;
    assert_eq!(clicked.at, Some([182.0, 82.0]));
    let typed = act(
        &lab,
        Op::Type,
        Some(&element(&observed, "Name")),
        Some("Ada"),
    )
    .await
    .unwrap();
    said(&lab, "name Ada").await;
    let changed: Vec<_> = typed
        .changes
        .iter()
        .map(|change| {
            (
                change.change,
                change.label.as_str(),
                change.value.as_deref(),
            )
        })
        .collect();
    assert_eq!(changed, [(ChangeKind::Changed, "Name", Some("Ada"))]);
    act_on(&lab, Op::Press, "Name", None, None).await.unwrap();
    said(&lab, "entered Ada").await;
    act_on(&lab, Op::Select, "Size", None, Some("L"))
        .await
        .unwrap();
    said(&lab, "size L").await;
    let log = act_on(&lab, Op::ScrollDown, "Log", None, None)
        .await
        .unwrap();
    assert!(log.scrolled.is_some_and(|by| by.after > by.before));
    act_on(&lab, Op::Click, "Deep", None, None).await.unwrap();
    let document = act_on(&lab, Op::ScrollUp, FRAMED_TITLE, None, None)
        .await
        .unwrap();
    assert!(document.scrolled.is_some_and(|by| by.after < by.before));
    said(&lab, "reached").await;
}

/// What `click` on `element` is refused with, once an observation shows that `changed`.
async fn refused_once(
    lab: &Lab,
    element: &Element,
    changed: impl Fn(&Observation) -> bool,
) -> String {
    observed_until(lab, changed).await;
    act(lab, Op::Click, Some(element), None)
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_op_in_a_frame_is_refused_once_its_element_is_not_what_it_was() {
    let Some(lab) = lab() else { return };
    let (tab, observed) = open_framed(&lab, &other_site(&lab), FRAME_STYLE).await;
    let buy = element(&observed, "Buy");
    let lists = |label: &'static str| {
        move |now: &Observation| now.elements.iter().any(|element| element.label == label)
    };

    let over = "document.body.insertAdjacentHTML('beforeend', '<div role=button style=\"position: fixed; inset: 0\">Veil</div>')";
    in_frame(&lab, &tab, over).await;
    let covered = refused_once(&lab, &buy, lists("Veil")).await;
    assert!(
        covered.contains(OCCLUDED) && covered.contains("Veil"),
        "{covered}"
    );
    assert!(covered.contains("(f1e"), "{covered}");

    evaluate(&lab, &tab, over).await;
    in_frame(&lab, &tab, "document.body.lastElementChild.remove()").await;
    let veiled =
        |now: &Observation| lists("Veil")(now) && !element(now, "Veil").id.starts_with('f');
    let covered = refused_once(&lab, &buy, veiled).await;
    assert!(
        covered.contains(OCCLUDED) && !covered.contains("(f1e"),
        "{covered}"
    );

    evaluate(&lab, &tab, "document.body.lastElementChild.remove()").await;
    in_frame(
        &lab,
        &tab,
        "document.querySelector('button').textContent = 'Sell'",
    )
    .await;
    let stale = refused_once(&lab, &buy, lists("Sell")).await;
    assert!(stale.contains(STALE_ELEMENT), "{stale}");

    in_frame(&lab, &tab, "location.reload()").await;
    let reloaded = |now: &Observation| now.frames.first().is_some_and(|frame| frame.id == "f2");
    let gone = refused_once(&lab, &buy, reloaded).await;
    assert!(
        gone.contains(FRAME_GONE) && gone.contains(&buy.id),
        "{gone}"
    );
    said(&lab, FRAMED_TEXT).await;
}

/// Neither the captcha a frame names nor one it moved to is read.
#[tokio::test(flavor = "multi_thread")]
async fn a_captchas_frame_is_reported_and_not_read() {
    let Some(lab) = lab() else { return };
    let site = other_site(&lab);
    let captcha = format!("{site}{CAPTCHA_PATH}");
    let unread = |now: Observation| {
        assert_eq!(now.challenge, Some(Challenge::Captcha));
        assert_eq!(now.left_out.frames, [site.as_str()]);
        assert!(!now.text.contains(FRAMED_TEXT), "{}", now.text);
        assert!(now.elements.iter().all(|element| element.label != "Buy"));
    };

    let page = framing(&lab.site, &captcha, FRAME_STYLE);
    open(&lab, page.strip_prefix(&lab.site).unwrap()).await;
    unread(observe(&lab, false, &[]).await);

    let (tab, _) = open_framed(&lab, &site, FRAME_STYLE).await;
    evaluate(&lab, &tab, &format!("frames[0].location = '{captcha}'")).await;
    unread(observed_until(&lab, |now| now.challenge.is_some()).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crowded_frame_leaves_the_pages_elements_listed() {
    let Some(lab) = lab() else { return };
    let crowded = format!("{}{CROWDED}", other_site(&lab));
    let page = framing(&lab.site, &crowded, FRAME_STYLE);
    open(&lab, page.strip_prefix(&lab.site).unwrap()).await;

    let observed = framed_observation(&lab, 1).await;

    assert!(!element(&observed, "Save").id.starts_with('f'));
    assert!(observed.elements.len() < CROWDED_BUTTONS);
    let listed = observed.elements.len() + observed.left_out.elements;
    assert!(listed > CROWDED_BUTTONS, "{listed}");
    let refused = act_on(&lab, Op::Click, SEND, None, None).await.unwrap_err();
    assert!(refused.to_string().contains(AMBIGUOUS_LABEL), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_chooser_a_frame_opens_takes_the_upload() {
    let Some(lab) = lab() else { return };
    open_framed(&lab, &other_site(&lab), FRAME_STYLE).await;

    act_on(&lab, Op::Click, "Attach", None, None).await.unwrap();
    let uploaded = eventually(|| async {
        upload(&lab, None, None, &[("plan.txt", b"walls")])
            .await
            .ok()
    })
    .await;

    assert_eq!(uploaded.files[0].name, "plan.txt");
    said(&lab, "picked plan.txt").await;
}

#[test_case(false ; "in_the_page")]
#[test_case(true ; "in_a_frame")]
#[tokio::test(flavor = "multi_thread")]
async fn a_canvas_takes_ops_at_points(framed: bool) {
    let Some(lab) = lab() else { return };
    let [left, top] = match framed {
        true => {
            let canvas = format!("{}{CANVAS}", other_site(&lab));
            let page = framing(&lab.site, &canvas, FRAME_STYLE);
            open(&lab, page.strip_prefix(&lab.site).unwrap()).await;
            framed_observation(&lab, 1).await;
            FRAME_AT.map(|side| side as f64)
        }
        false => {
            open(&lab, CANVAS).await;
            [0.0, 0.0]
        }
    };
    let on_canvas = |[x, y]: [f64; 2]| [left + x, top + CANVAS_TOP + y];
    let guard = observe(&lab, false, &[]).await.view_guard;

    let clicked = act_at(&lab, Op::Click, on_canvas([60.0, 50.0]), None, &guard)
        .await
        .unwrap();
    assert_eq!(clicked.at, Some(on_canvas([60.0, 50.0])));
    said(&lab, "clicked 60,50").await;
    let (from, to) = (on_canvas([50.0, 40.0]), on_canvas([150.0, 100.0]));
    act_at(&lab, Op::Drag, from, Some(to), &guard)
        .await
        .unwrap();
    said(&lab, "dragged 50,40 to 150,100 smoothly").await;
    act_at(&lab, Op::ScrollDown, from, None, &guard)
        .await
        .unwrap();
    said(&lab, "zoomed 100 at 50,40").await;
    act_at(&lab, Op::ScrollUp, from, None, &guard)
        .await
        .unwrap();
    said(&lab, "zoomed -100 at 50,40").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_point_of_a_page_that_moved_since_is_refused() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, CANVAS).await;
    let shot = run(&lab, AgentRequest::Screenshot { tab: None })
        .await
        .unwrap();
    let observed = observe(&lab, false, &[]).await;
    let guard = observed.view_guard.as_str();
    assert_eq!(shot["view_guard"], guard);
    let Viewport { width, height, .. } = observed.viewport;
    assert_eq!(
        shot["viewport"],
        json!({ "width": width, "height": height })
    );
    let refused = async |at: [f64; 2], to: Option<[f64; 2]>| {
        let op = if to.is_some() { Op::Drag } else { Op::Click };
        act_at(&lab, op, at, to, guard)
            .await
            .unwrap_err()
            .to_string()
    };

    let past = [width as f64, 40.0];
    let outside = refused([40.0, 40.0], Some(past)).await;
    assert!(outside.contains(OUTSIDE_VIEW), "{outside}");
    // Below the canvas the wheel scrolls the page itself.
    act_at(&lab, Op::ScrollDown, [40.0, 400.0], None, guard)
        .await
        .unwrap();
    eventually(|| async { (evaluate(&lab, &tab, "scrollY").await == 100).then_some(()) }).await;
    let scrolled = refused([40.0, 40.0], None).await;
    assert!(scrolled.contains(VIEW_CHANGED), "{scrolled}");
    evaluate(&lab, &tab, "scrollTo(0, 0)").await;
    run(
        &lab,
        AgentRequest::Navigate {
            tab: None,
            url: format!("{}{CANVAS}", lab.site),
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let reloaded = refused([40.0, 40.0], None).await;
    assert!(reloaded.contains(VIEW_CHANGED), "{reloaded}");
    assert!(!observe(&lab, false, &[]).await.text.contains("clicked"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_point_on_a_captcha_is_refused() {
    let Some(lab) = lab() else { return };
    let captcha = format!("{}{CAPTCHA_PATH}", other_site(&lab));
    let page = framing(&lab.site, &captcha, FRAME_STYLE);
    open(&lab, page.strip_prefix(&lab.site).unwrap()).await;
    let guard = observe(&lab, false, &[]).await.view_guard;

    let refused = act_at(&lab, Op::Click, [180.0, 82.0], None, &guard)
        .await
        .unwrap_err();

    assert!(refused.to_string().contains(CAPTCHA_POINT), "{refused}");
}

/// The page would else take every later move of the pointer for the drag's.
#[tokio::test(flavor = "multi_thread")]
async fn a_drag_cut_short_lets_the_button_go() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, CANVAS).await;
    let slow = "canvas.addEventListener('mousemove', (event) => { for (const until = Date.now() + 1000; event.buttons && Date.now() < until; ); }); canvas.addEventListener('mouseup', () => (document.title = 'released'))";
    evaluate(&lab, &tab, slow).await;
    let guard = observe(&lab, false, &[]).await.view_guard;

    let dragging = act_at(&lab, Op::Drag, [50.0, 60.0], Some([150.0, 120.0]), &guard);
    assert!(time::timeout(CUT_SHORT, dragging).await.is_err());

    observed_until(&lab, |now| now.title == "released").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_drops_what_a_page_lets_drag() {
    let Some(lab) = lab() else { return };
    open(&lab, DRAGGABLE).await;
    let guard = observe(&lab, false, &[]).await.view_guard;

    act_at(&lab, Op::Drag, [50.0, 50.0], Some([240.0, 50.0]), &guard)
        .await
        .unwrap();

    said(&lab, "got a wall").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_outlines_where_a_drag_goes_and_runs_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, CANVAS).await;
    let guard = observe(&lab, false, &[]).await.view_guard;
    let request = pointing(
        Op::Drag,
        [50.0, 60.0],
        Some([150.0, 120.0]),
        &guard,
        Some(APPROVAL_REASON),
    );

    let (call, approval) = asking_for(&lab, &tab, request).await;

    assert_eq!(approval.op, ApprovalOp::Page(Op::Drag));
    assert_eq!(approval.label.as_deref(), Some("Room"));
    assert_eq!(approval.rect, Some([38, 48, 124, 84]));
    let browser = lab.supervisor.current().unwrap();
    browser.approve(&tab, &approval.id).unwrap();
    assert_eq!(call.await.unwrap().unwrap()["approved"], true);
    said(&lab, "dragged 50,40 to 150,100 smoothly").await;
}

#[test_case(true ; "of_another_site")]
#[test_case(false ; "of_another_origin_on_the_same_site")]
#[tokio::test(flavor = "multi_thread")]
async fn a_script_runs_in_the_frame_it_names(cross_site: bool) {
    let Some(lab) = lab() else { return };
    let site = match cross_site {
        true => other_site(&lab),
        false => serve_site(),
    };
    let (tab, observed) = open_framed(&lab, &site, FRAME_STYLE).await;
    let evaluate_in = async |frame: &str| {
        let request = AgentRequest::Evaluate {
            tab: Some(tab.clone()),
            expression: "say('evaluated'), location.origin".to_owned(),
            frame: Some(frame.to_owned()),
        };
        run(&lab, request).await
    };

    let answer = evaluate_in(&observed.frames[0].id).await.unwrap();
    assert_eq!(answer["value"], site);
    said(&lab, "evaluated").await;

    let unknown = evaluate_in("e1").await.unwrap_err();
    assert!(unknown.to_string().contains(NO_FRAME), "{unknown}");
    in_frame(&lab, &tab, "location.reload()").await;
    observed_until(&lab, |now| {
        now.frames.first().is_some_and(|frame| frame.id == "f2")
    })
    .await;
    let gone = evaluate_in(&observed.frames[0].id).await.unwrap_err();
    assert!(gone.to_string().contains(FRAME_GONE), "{gone}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_observation_leaves_out_frames_of_origins_it_may_not_read() {
    let Some(lab) = lab() else { return };
    let site = other_site(&lab);
    open_framed(&lab, &site, FRAME_STYLE).await;
    let through = async |origins: &[&String]| -> Observation {
        let request = AgentRequest::Observe {
            tab: None,
            marks: false,
            crops: Vec::new(),
            run: None,
            origins: Some(origins.iter().map(|origin| (*origin).clone()).collect()),
        };
        serde_json::from_value(run(&lab, request).await.unwrap()).unwrap()
    };

    let page_only = through(&[&lab.site]).await;
    assert_eq!(page_only.left_out.frames, [site.as_str()]);
    assert!(page_only.frames.is_empty() && !page_only.text.contains(FRAMED_TEXT));
    assert!(
        page_only
            .elements
            .iter()
            .all(|element| element.label != "Buy")
    );

    let both = through(&[&lab.site, &site]).await;
    assert_eq!(both.frames.len(), 1);
}

/// The frame loaded before the policy, which then holds no request of it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_the_policy_blocks_is_neither_read_nor_acted_in() {
    let Some(lab) = lab() else { return };
    let site = other_site(&lab);
    let (tab, before) = open_framed(&lab, &site, FRAME_STYLE).await;
    let buy = element(&before, "Buy");
    let refused = BrowserError::Refused(AGENT_POLICY.to_owned());
    lab.block(FRAMED);

    let held = observe(&lab, false, &[]).await;
    assert_eq!(held.left_out.frames, [site.as_str()]);
    assert!(held.frames.is_empty() && !held.text.contains(FRAMED_TEXT));
    assert!(held.elements.iter().all(|element| element.label != "Buy"));

    let clicked = act(&lab, Op::Click, Some(&buy), None).await.unwrap_err();
    assert_eq!(
        clicked,
        BrowserError::Refused(format!("{}: {AGENT_POLICY}", buy.id))
    );
    let [x, y, width, height] = buy.bbox.map(|side| side as f64);
    let middle = [x + width / 2.0, y + height / 2.0];
    let pointed = act_at(&lab, Op::Click, middle, None, &before.view_guard).await;
    assert_eq!(pointed.unwrap_err(), refused);
    let evaluated = AgentRequest::Evaluate {
        tab: Some(tab),
        expression: "document.title".to_owned(),
        frame: Some(before.frames[0].id.clone()),
    };
    assert_eq!(run(&lab, evaluated).await.unwrap_err(), refused);

    lab.hold_to(None);
    assert!(!framed_observation(&lab, 1).await.text.contains("bought"));
}

/// Chromium holds a move of the pointer back until the next frame where a page listens for it,
/// which a window nobody watches draws none of.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_never_waits_for_a_window_nobody_watches() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, CANVAS).await;
    assert_eq!(evaluate(&lab, &tab, VISIBILITY).await, HIDDEN);
    let started = Instant::now();

    act_on(&lab, Op::Click, "Undo", None, None).await.unwrap();

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    said(&lab, "pressed").await;
}

/// The page around the frame has to scroll before the click reaches the element.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_brings_a_frame_below_the_fold_into_view() {
    let Some(lab) = lab() else { return };
    let (tab, observed) = open_framed(&lab, &other_site(&lab), BELOW_STYLE).await;
    let buy = element(&observed, "Buy");
    assert!(!buy.in_viewport);

    act(&lab, Op::Click, Some(&buy), None).await.unwrap();

    assert!(evaluate(&lab, &tab, "scrollY").await.as_f64() > Some(0.0));
    said(&lab, "bought").await;
}

/// Attaches `files` to the file input `label` or `selector` names, or with neither to the one
/// whose file chooser is open.
async fn upload(
    lab: &Lab,
    label: Option<&str>,
    selector: Option<&str>,
    files: &[(&str, &[u8])],
) -> Result<Uploaded, BrowserError> {
    let files = files
        .iter()
        .map(|(name, bytes)| UploadFile {
            name: (*name).to_owned(),
            data: STANDARD.encode(bytes),
        })
        .collect();
    let done = run(
        lab,
        AgentRequest::Upload {
            tab: None,
            element: None,
            guard: None,
            label: label.map(str::to_owned),
            role: None,
            selector: selector.map(str::to_owned),
            files,
        },
    )
    .await?;
    Ok(serde_json::from_value(done).unwrap())
}

fn attached((name, bytes): (&str, &[u8])) -> Attached {
    Attached {
        name: name.to_owned(),
        size: bytes.len() as u64,
    }
}

#[test_case(None, Some(RESUME_SELECTOR) ; "by_selector")]
#[test_case(Some(RESUME_LABEL), None ; "by_label")]
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_attaches_a_file_to_a_hidden_input_as_a_pick_does(
    label: Option<&str>,
    selector: Option<&str>,
) {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, UPLOAD).await;

    let uploaded = upload(&lab, label, selector, &[RESUME]).await.unwrap();

    assert_eq!(uploaded.files, [attached(RESUME)]);
    assert_eq!(evaluate(&lab, &tab, RESUME_COUNT).await, 1);
    assert_eq!(
        evaluate(&lab, &tab, "document.title").await,
        format!("resume {}:{}", RESUME.0, RESUME.1.len())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_answers_the_file_chooser_a_click_opened() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, UPLOAD).await;
    act_on(&lab, Op::Click, PHOTOS_BUTTON, None, None)
        .await
        .unwrap();

    let uploaded =
        eventually(|| async { upload(&lab, None, None, &[RESUME, PHOTO]).await.ok() }).await;

    assert_eq!(uploaded.files, [attached(RESUME), attached(PHOTO)]);
    assert_eq!(
        evaluate(&lab, &tab, "document.title").await,
        format!(
            "photos {}:{} {}:{}",
            RESUME.0,
            RESUME.1.len(),
            PHOTO.0,
            PHOTO.1.len()
        )
    );
    assert_eq!(
        upload(&lab, None, None, &[RESUME]).await,
        Err(BrowserError::Refused(NO_FILE_CHOOSER.to_owned()))
    );
}

#[test_case(Some(RESUME_SELECTOR), &[RESUME, PHOTO], ONE_FILE_ONLY ; "two_files_for_one")]
#[test_case(Some("#note"), &[RESUME], SELECTOR_NOT_A_FILE_INPUT ; "not_a_file_input")]
#[test_case(None, &[RESUME], NO_FILE_CHOOSER ; "no_chooser_open")]
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_the_input_cannot_take_attaches_nothing(
    selector: Option<&str>,
    files: &[(&str, &[u8])],
    refusal: &str,
) {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, UPLOAD).await;

    let uploaded = upload(&lab, None, selector, files).await;

    assert_eq!(uploaded, Err(BrowserError::Refused(refusal.to_owned())));
    assert_eq!(evaluate(&lab, &tab, RESUME_COUNT).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_fills_and_sends_a_form_and_follows_a_link() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, FORM).await;
    let observed = observe(&lab, false, &[]).await;

    let typed = act(
        &lab,
        Op::Type,
        Some(&element(&observed, "Full name")),
        Some(TYPED),
    )
    .await
    .unwrap();
    let chosen = act(
        &lab,
        Op::Select,
        Some(&element(&observed, "Plan")),
        Some("Pro plan"),
    )
    .await
    .unwrap();
    act(&lab, Op::Click, Some(&element(&observed, "Terms")), None)
        .await
        .unwrap();
    act(&lab, Op::Click, Some(&element(&observed, "Send")), None)
        .await
        .unwrap();

    assert_eq!(evaluate(&lab, &tab, "document.title").await, SENT);
    assert_eq!(chosen.chosen.as_deref(), Some("Pro plan"));
    let name = element(&observe(&lab, false, &[]).await, "Full name");
    assert_eq!(
        typed.guard,
        Some(name.guard),
        "the outcome's guard is the field's new one"
    );
    assert_eq!(name.value.as_deref(), Some(TYPED));

    let followed = act(
        &lab,
        Op::Click,
        Some(&element(&observed, "Next page")),
        None,
    )
    .await
    .unwrap();
    let navigated = followed.navigated.expect("the link navigated");
    assert_eq!(followed.settled, Settle::Navigated);
    assert_eq!(navigated.url, format!("{}{SECOND}", lab.site));
    assert!(navigated.loaded);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_element_and_a_covered_one_are_refused() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, FORM).await;
    let observed = observe(&lab, false, &[]).await;
    evaluate(
        &lab,
        &tab,
        "document.querySelector('form button').textContent = 'Delete'",
    )
    .await;

    let stale = act(&lab, Op::Click, Some(&element(&observed, "Send")), None)
        .await
        .unwrap_err();
    let covered = act(&lab, Op::Click, Some(&element(&observed, "Hidden")), None)
        .await
        .unwrap_err();

    assert!(stale.to_string().contains(STALE_ELEMENT), "{stale}");
    assert!(covered.to_string().contains(OCCLUDED), "{covered}");
    assert!(covered.to_string().contains("div#veil"), "{covered}");
    assert_eq!(evaluate(&lab, &tab, "document.title").await, "Form");
}

#[tokio::test(flavor = "multi_thread")]
async fn clicks_reach_into_shadow_roots_and_frames_and_containers_scroll() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, FORM).await;
    let observed = observe(&lab, false, &[]).await;

    act(&lab, Op::Click, Some(&element(&observed, "Shadow")), None)
        .await
        .unwrap();
    let shadow_title = evaluate(&lab, &tab, "document.title").await;
    act(&lab, Op::Click, Some(&element(&observed, "Inner")), None)
        .await
        .unwrap();
    let frame_title = evaluate(&lab, &tab, "document.title").await;
    let scrolled = act(&lab, Op::ScrollDown, Some(&element(&observed, "Log")), None)
        .await
        .unwrap()
        .scrolled
        .unwrap();

    assert_eq!(
        (shadow_title, frame_title),
        (json!("shadow"), json!("framed"))
    );
    assert!(scrolled.after > scrolled.before, "{scrolled:?}");
    assert_eq!(
        element(&observe(&lab, false, &[]).await, "Log").ops,
        [Op::ScrollUp, Op::ScrollDown]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_in_a_combobox_waits_for_its_suggestions() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, COMBO).await;
    let city = element(&observe(&lab, false, &[]).await, "City");

    let typed = act(&lab, Op::Type, Some(&city), Some("P")).await.unwrap();
    let suggested = observe(&lab, false, &[]).await;
    let city = Element {
        guard: typed.guard.clone().unwrap(),
        ..city
    };
    act(&lab, Op::Select, Some(&city), Some("Porto"))
        .await
        .unwrap();
    let waited = act(&lab, Op::Wait, None, Some("2000")).await.unwrap();

    assert_eq!(typed.settled, Settle::Changed);
    assert_eq!(element(&suggested, "Prague").role, "option");
    assert_eq!(evaluate(&lab, &tab, "document.title").await, PICKED);
    assert_eq!(waited.settled, Settle::Quiet);
}

#[tokio::test(flavor = "multi_thread")]
async fn perform_finds_an_element_by_its_label_and_lists_what_the_op_changed() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, COMBO).await;

    let typed = act_on(&lab, Op::Type, "city", None, Some("P"))
        .await
        .unwrap();
    let ambiguous = act_on(&lab, Op::Click, "p", Some("option"), None)
        .await
        .unwrap_err();
    act_on(&lab, Op::Click, "Porto", Some("option"), None)
        .await
        .unwrap();

    let changed: Vec<_> = typed
        .changes
        .iter()
        .map(|change| {
            (
                change.change,
                change.label.as_str(),
                change.value.as_deref(),
            )
        })
        .collect();
    assert!(
        changed.contains(&(ChangeKind::Changed, "City", Some("P"))),
        "{changed:?}"
    );
    for city in ["Paris", "Porto", "Prague"] {
        assert!(
            changed.contains(&(ChangeKind::Added, city, None)),
            "{changed:?}"
        );
    }
    assert!(
        ambiguous.to_string().contains(AMBIGUOUS_LABEL),
        "{ambiguous}"
    );
    assert_eq!(evaluate(&lab, &tab, "document.title").await, PICKED);
}

/// The second Send is past the elements an observation lists, yet a label still names neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_two_elements_share_is_ambiguous_past_the_listed_elements() {
    let Some(lab) = lab() else { return };
    open(&lab, CROWDED).await;

    let refused = act_on(&lab, Op::Click, SEND, None, None).await.unwrap_err();

    assert!(refused.to_string().contains(AMBIGUOUS_LABEL), "{refused}");
}

/// Scrolling a page with more elements than an observation lists brings other elements into the
/// listing, though the page holds the same ones throughout.
#[tokio::test(flavor = "multi_thread")]
async fn scrolling_past_the_listed_elements_changes_none() {
    let Some(lab) = lab() else { return };
    open(&lab, STACKED).await;

    let scrolled = act(&lab, Op::ScrollDown, None, None).await.unwrap();

    assert!(scrolled.scrolled.is_some());
    assert_eq!(scrolled.changes.len(), 0, "{:?}", scrolled.changes);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_modal_leaves_out_the_page_behind_it() {
    let Some(lab) = lab() else { return };
    open(&lab, MODAL).await;
    let before = observe(&lab, false, &[]).await;

    act(&lab, Op::Click, Some(&element(&before, "Open")), None)
        .await
        .unwrap();
    let after = observe(&lab, false, &[]).await;

    assert!(!before.left_out.behind_modal);
    assert!(after.left_out.behind_modal);
    assert_eq!(
        after
            .elements
            .iter()
            .map(|element| element.label.as_str())
            .collect::<Vec<_>>(),
        ["Confirm"]
    );
    assert!(after.text.contains("Are you sure?"), "{}", after.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_replaces_a_rich_editors_text_and_a_shortcut_selects_a_fields() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, EDITOR).await;
    let headline = element(&observe(&lab, false, &[]).await, "Headline");

    act(&lab, Op::Type, Some(&headline), Some(NEW_HEADLINE))
        .await
        .unwrap();
    let post = element(&observe(&lab, false, &[]).await, "Post");
    act(&lab, Op::Type, Some(&post), Some(&POST_LINES.join("\n")))
        .await
        .unwrap();
    let name = element(&observe(&lab, false, &[]).await, "Name");
    act(&lab, Op::Press, Some(&name), Some("ControlOrMeta+A"))
        .await
        .unwrap();
    act(&lab, Op::Press, Some(&name), Some("Backspace"))
        .await
        .unwrap();

    assert_eq!(
        evaluate(&lab, &tab, "headline.innerText.trim()").await,
        NEW_HEADLINE
    );
    assert_eq!(evaluate(&lab, &tab, LINES_OF_POST).await, json!(POST_LINES));
    assert_eq!(evaluate(&lab, &tab, "field.value").await, "");
}

/// Typing into a wrapper whose only field is hidden is refused, and nothing reaches the field that
/// had the focus.
#[tokio::test(flavor = "multi_thread")]
async fn typing_into_a_wrapper_of_a_hidden_field_types_nowhere() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HIDDEN_FIELD).await;
    let observed = observe(&lab, false, &[]).await;
    let other = element(&observed, "Other");
    act(&lab, Op::Type, Some(&other), Some(TYPED))
        .await
        .unwrap();

    let note = element(&observed, "Note");
    let refused = act(&lab, Op::Type, Some(&note), Some(DRAFT))
        .await
        .unwrap_err();

    assert!(refused.to_string().contains(NOT_EDITABLE), "{refused}");
    assert_eq!(evaluate(&lab, &tab, "other.value").await, TYPED);
}

#[tokio::test(flavor = "multi_thread")]
async fn marks_cover_the_viewport_and_crops_the_element() {
    let Some(lab) = lab() else { return };
    open(&lab, FORM).await;
    let send = element(&observe(&lab, false, &[]).await, "Send");

    let observed = observe(&lab, true, &[&send]).await;

    let marks = observed.marks.unwrap();
    let viewport = observed.viewport;
    assert_eq!(marks.mime, PNG);
    assert_eq!(
        (i64::from(marks.width), i64::from(marks.height)),
        (viewport.width, viewport.height)
    );
    let drawn = image::load_from_memory(&STANDARD.decode(&marks.data).unwrap()).unwrap();
    assert_eq!(drawn.width(), marks.width);
    let [crop] = observed.crops.as_slice() else {
        panic!("one crop expected");
    };
    let [_, _, width, height] = send.bbox;
    assert_eq!(crop.element, send.id);
    assert!(
        i64::from(crop.image.width) > width && i64::from(crop.image.height) > height,
        "the crop holds the button and a margin: {crop:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_html_is_what_the_pages_scripts_left() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, ARTICLE).await;

    let html: PageHtml = serde_json::from_value(
        run(
            &lab,
            AgentRequest::Html {
                tab: None,
                selector: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();

    assert_eq!(
        (html.tab.as_str(), html.title.as_str()),
        (tab.as_str(), "Article")
    );
    assert_eq!(html.url, format!("{}{ARTICLE}", lab.site));
    assert!(html.html.contains(ARTICLE_HEADING), "{}", html.html);
    assert!(!html.truncated && html.untrusted);
}

#[tokio::test(flavor = "multi_thread")]
async fn read_takes_the_html_of_the_element_a_selector_matches() {
    let Some(lab) = lab() else { return };
    open(&lab, ARTICLE).await;
    let html_of = |selector: &str| {
        let request = AgentRequest::Html {
            tab: None,
            selector: Some(selector.to_owned()),
        };
        run(&lab, request)
    };

    let main: PageHtml = serde_json::from_value(html_of("main").await.unwrap()).unwrap();
    let missing = html_of("#missing").await.unwrap_err();

    assert!(main.html.starts_with("<main"), "{}", main.html);
    assert!(main.html.contains(ARTICLE_HEADING), "{}", main.html);
    assert!(!main.html.contains("<nav>"), "{}", main.html);
    assert!(missing.to_string().contains(NO_MATCH), "{missing}");
}

#[tokio::test(flavor = "multi_thread")]
async fn navigate_waits_for_what_the_page_renders_and_a_missed_wait_says_so() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, ARTICLE).await;

    let navigated = run(
        &lab,
        AgentRequest::Navigate {
            tab: Some(tab),
            url: format!("{}{LATE}", lab.site),
            wait_for: Some(Until {
                text: Some(LATE_TEXT.to_owned()),
                ..Until::default()
            }),
        },
    )
    .await
    .unwrap();
    let missed = run(
        &lab,
        AgentRequest::WaitFor {
            tab: None,
            text: Some(ARTICLE_HEADING.to_owned()),
            selector: None,
            url: None,
            timeout_ms: Some(BRIEF_WAIT_MS),
        },
    )
    .await
    .unwrap();

    let waited: Waited = serde_json::from_value(navigated["waited"].clone()).unwrap();
    assert!(waited.met, "{navigated}");
    assert_eq!(missed["met"], false, "{missed}");
    assert!(
        missed["waited_ms"].as_u64() >= Some(BRIEF_WAIT_MS),
        "{missed}"
    );
}

fn waiting_for(selector: Option<&str>, url: Option<&str>) -> AgentRequest {
    AgentRequest::WaitFor {
        tab: None,
        text: None,
        selector: selector.map(str::to_owned),
        url: url.map(str::to_owned),
        timeout_ms: Some(2 * DEADLINE.as_millis() as u64),
    }
}

fn waiting_for_text(text: &str, within: Duration) -> AgentRequest {
    AgentRequest::WaitFor {
        tab: None,
        text: Some(text.to_owned()),
        selector: None,
        url: None,
        timeout_ms: Some(within.as_millis() as u64),
    }
}

/// A selector the page cannot parse and a wait for two things end the wait at once with why,
/// rather than as a wait whose time ran out.
#[test_case(Some(INVALID_SELECTOR), None, SYNTAX_ERROR ; "a_selector_that_is_not_one")]
#[test_case(Some(MAIN), Some(LAB), ONE_CONDITION ; "two_conditions")]
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_cannot_be_met_is_refused(
    selector: Option<&str>,
    url: Option<&str>,
    why: &str,
) {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;

    let refused = time::timeout(DEADLINE, run(&lab, waiting_for(selector, url)))
        .await
        .unwrap()
        .unwrap_err();

    assert!(refused.to_string().contains(why), "{refused}");
}

/// A page too busy to answer still ends a brief wait on time.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_ends_on_time_while_the_page_does_not_answer() {
    let Some(lab) = lab() else { return };
    open(&lab, BUSY).await;
    let brief = waiting_for_text(NEVER_SHOWN, Duration::from_millis(BRIEF_WAIT_MS));

    let missed = run(&lab, brief).await.unwrap();

    assert_eq!(missed["met"], false, "{missed}");
    assert!(missed["waited_ms"].as_u64() < Some(BUSY_MS), "{missed}");
}

/// A dialog that opens while the agent waits ends the wait with the dialog, well before the wait's
/// own time.
#[tokio::test(flavor = "multi_thread")]
async fn a_dialog_ends_a_wait_with_the_dialog() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let supervisor = Arc::clone(&lab.supervisor);
    let waiting = tokio::spawn(async move {
        agent::run(
            &supervisor,
            PROJECT,
            Some(SESSION),
            waiting_for(Some(NEVER_SHOWN_SELECTOR), None),
        )
        .await
    });
    let alerted = AgentRequest::Evaluate {
        tab: Some(tab),
        expression: format!("alert('{DIALOG_TEXT}')"),
        frame: None,
    };
    run(&lab, alerted).await.unwrap();

    let paused = answer(waiting).await.unwrap();

    assert_eq!(paused["dialog"]["message"], DIALOG_TEXT, "{paused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_streams_frames_and_its_input_takes_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    browser.hand_back(&tab, None).unwrap();
    let (to_viewer, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(
        Arc::clone(&lab.supervisor),
        lab.view(),
        incoming,
        out,
    ));
    to_viewer
        .send(ClientMessage::Attach {
            id: Some(tab.clone()),
        })
        .await
        .unwrap();

    let mut hello = None;
    let mut frames = 0;
    time::timeout(DEADLINE, async {
        while frames < 3 {
            match outgoing.recv().await.unwrap() {
                Outgoing::Text(text) => {
                    if let ServerMessage::Hello { kind, .. } = serde_json::from_str(&text).unwrap()
                    {
                        hello = Some(kind);
                    }
                }
                Outgoing::Frame(bytes) => {
                    let (header, jpeg) = decode_frame::<FrameHeader>(&bytes).unwrap();
                    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
                    to_viewer
                        .send(ClientMessage::Ack { seq: header.seq })
                        .await
                        .unwrap();
                    frames += 1;
                }
            }
        }
    })
    .await
    .expect("fewer than 3 frames");
    assert_eq!(hello, Some(ViewerKind::Screencast));

    for event in [MouseEvent::Pressed, MouseEvent::Released] {
        let click = ClientMessage::Mouse {
            event,
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        };
        to_viewer.send(click).await.unwrap();
    }
    eventually(|| async { (browser.owner(&tab) == Some(Owner::User)).then_some(()) }).await;
    let refused = run(
        &lab,
        AgentRequest::Evaluate {
            tab: Some(tab.clone()),
            expression: "1".to_owned(),
            frame: None,
        },
    )
    .await;
    assert_eq!(refused, Err(BrowserError::UserControls(tab.clone())));

    eventually(|| async {
        let summaries = browser.summaries(PROJECT);
        let title = summaries
            .iter()
            .find(|summary| summary.id == tab)?
            .title
            .clone();
        (title == CLICKED).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewers_input_never_takes_a_tab_the_agent_controls() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (to_viewer, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(
        Arc::clone(&lab.supervisor),
        lab.view(),
        incoming,
        out,
    ));
    let pressed = |event| ClientMessage::Mouse {
        event,
        x: 100.0,
        y: 100.0,
        button: MouseButton::Left,
        buttons: 1,
        click_count: 1,
        modifiers: 0,
    };
    for message in [
        ClientMessage::Attach {
            id: Some(tab.clone()),
        },
        pressed(MouseEvent::Pressed),
        pressed(MouseEvent::Released),
        ClientMessage::InsertText {
            text: CLICKED.to_owned(),
        },
        ClientMessage::Ping { t: PING },
    ] {
        to_viewer.send(message).await.unwrap();
    }
    time::timeout(DEADLINE, async {
        while let Some(message) = outgoing.recv().await {
            if let Outgoing::Text(text) = message
                && let Ok(ServerMessage::Pong { .. }) = serde_json::from_str(&text)
            {
                return;
            }
        }
    })
    .await
    .expect("no pong");

    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
    assert_ne!(
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab)
            .unwrap()
            .title,
        CLICKED
    );

    to_viewer.send(ClientMessage::TakeControl).await.unwrap();
    eventually(|| async { (browser.owner(&tab) == Some(Owner::User)).then_some(()) }).await;
}

/// The hold [`SESSION`] waits for once the user takes over `tab`, which its agent drove.
async fn take_over(browser: &Browser, tab: &str) -> Held {
    browser.claim_for_user(tab).await.unwrap();
    browser.awaited_by(PROJECT, Some(SESSION)).unwrap()
}

/// A tab the agent of [`SESSION`] opened, which the user then took over, and the hold of it.
async fn taken_over(lab: &Lab) -> (Arc<Browser>, String, Held) {
    let tab = open(lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let held = take_over(&browser, &tab).await;
    (browser, tab, held)
}

/// Awaits the end of [`SESSION`]'s hold `held` on a task of its own.
fn awaiting(lab: &Lab, held: &Held) -> tokio::task::JoinHandle<HandBack> {
    let supervisor = Arc::clone(&lab.supervisor);
    let Held { tab, hold } = held.clone();
    tokio::spawn(async move {
        let answer = agent::run(
            &supervisor,
            PROJECT,
            Some(SESSION),
            AgentRequest::AwaitHandBack { tab, hold },
        )
        .await
        .unwrap();
        serde_json::from_value(answer).unwrap()
    })
}

fn evaluating(tab: &str) -> AgentRequest {
    AgentRequest::Evaluate {
        tab: Some(tab.to_owned()),
        expression: "1".to_owned(),
        frame: None,
    }
}

fn opening(lab: &Lab) -> AgentRequest {
    AgentRequest::Open {
        url: format!("{}{LAB}", lab.site),
        profile: None,
        incognito: false,
        name: None,
        wait_for: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_back_wakes_the_waiting_session_with_the_note_and_whether_the_page_changed() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;
    let waiting = awaiting(&lab, &held);

    browser
        .navigate(&tab, &format!("{}{SECOND}", lab.site))
        .await
        .unwrap();
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .iter()
            .any(|summary| summary.id == tab && summary.title == SECOND_TITLE)
            .then_some(())
    })
    .await;
    browser
        .hand_back(&tab, Some(format!(" {HAND_BACK_NOTE} ")))
        .unwrap();
    let answer = time::timeout(DEADLINE, waiting).await.unwrap().unwrap();

    assert_eq!(
        (
            answer.state,
            answer.note.as_deref(),
            answer.changed,
            answer.title.as_deref()
        ),
        (
            HandBackState::HandedBack,
            Some(HAND_BACK_NOTE),
            true,
            Some(SECOND_TITLE)
        )
    );
    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
    assert_eq!(evaluate(&lab, &tab, "1").await, json!(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_takeover_keeps_the_first_hand_back_for_its_waiter() {
    let Some(lab) = lab() else { return };
    let (browser, tab, first) = taken_over(&lab).await;
    browser
        .hand_back(&tab, Some(HAND_BACK_NOTE.to_owned()))
        .unwrap();

    let second = take_over(&browser, &tab).await;
    let ended = time::timeout(DEADLINE, awaiting(&lab, &first))
        .await
        .unwrap()
        .unwrap();
    let again = awaiting(&lab, &first).await.unwrap();
    let pending = browser
        .await_hand_back(&tab, &second.hold, Some(SESSION), SHORT_SLICE)
        .await
        .unwrap();

    assert_ne!(first.hold, second.hold);
    assert_eq!(
        (ended.state, ended.note.as_deref()),
        (HandBackState::HandedBack, Some(HAND_BACK_NOTE))
    );
    assert_eq!(again, HandBack::closed(&tab));
    assert_eq!(pending, HandBack::waiting(&tab));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_after_a_hand_back_answers_it_and_leaves_the_tab_to_the_agent() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;
    browser.hand_back(&tab, None).unwrap();

    let answer: HandBack = serde_json::from_value(
        run(
            &lab,
            AgentRequest::Handoff {
                tab: Some(tab.clone()),
                reason: HANDOFF_REASON.to_owned(),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();

    assert_eq!(answer.state, HandBackState::HandedBack);
    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
    assert_eq!(
        awaiting(&lab, &held).await.unwrap().state,
        HandBackState::HandedBack
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_tab_keeps_its_page_from_the_agent_and_its_waiter_from_opening_tabs() {
    let Some(lab) = lab() else { return };
    let (_browser, tab, held) = taken_over(&lab).await;

    let status = run(&lab, AgentRequest::Status).await.unwrap();
    let listed = status["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["id"] == tab.as_str())
        .unwrap();

    assert_eq!(listed["held_by_user"], true);
    assert!(listed.get("url").is_none() && listed.get("title").is_none());
    assert_eq!(
        run(&lab, evaluating(&tab)).await,
        Err(BrowserError::UserHolds(held.clone()))
    );
    assert_eq!(
        run_as(&lab, Some(OTHER_SESSION), evaluating(&tab)).await,
        Err(BrowserError::UserControls(tab.clone()))
    );
    assert_eq!(
        run(&lab, opening(&lab)).await,
        Err(BrowserError::UserHolds(held))
    );
    assert!(
        run_as(&lab, Some(OTHER_SESSION), opening(&lab))
            .await
            .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_ends_the_agents_wait_on_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let supervisor = Arc::clone(&lab.supervisor);
    let waiting = tokio::spawn({
        let tab = tab.clone();
        async move {
            let request = AgentRequest::WaitFor {
                tab: Some(tab),
                text: Some(NEVER_SHOWN.to_owned()),
                selector: None,
                url: None,
                timeout_ms: Some(2 * DEADLINE.as_millis() as u64),
            };
            agent::run(&supervisor, PROJECT, Some(SESSION), request).await
        }
    });

    let held = take_over(&browser, &tab).await;

    let answer = time::timeout(DEADLINE, waiting).await.unwrap().unwrap();
    assert_eq!(answer, Err(BrowserError::UserHolds(held)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_the_user_started_stays_from_the_agent() {
    let Some(lab) = lab() else { return };
    let (browser, tab, _held) = taken_over(&lab).await;
    let (mut viewer, _input) = spawn_viewer(&lab, ViewerKind::Screencast, lab.view());

    browser
        .navigate(&tab, &format!("{}{DOWNLOAD}", lab.site))
        .await
        .ok();
    let ServerMessage::Download { download, .. } = next_text(&mut viewer, |message| {
        matches!(message, ServerMessage::Download { download, .. } if download.state == DownloadState::Completed)
    })
    .await
    else {
        unreachable!()
    };
    let status = run(&lab, AgentRequest::Status).await.unwrap();

    assert!(browser.download(&download.guid, PROJECT).is_some());
    assert!(browser.agent_download(&download.guid, PROJECT).is_none());
    assert_eq!(status["downloads"], json!([]));
    assert_eq!(
        run(
            &lab,
            AgentRequest::Download {
                guid: download.guid.clone()
            }
        )
        .await,
        Err(BrowserError::Refused(format!(
            "{NO_DOWNLOAD}: {}",
            download.guid
        )))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_capture_session_of_its_own_spools_a_stream_into_a_capture_the_project_lists() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let mut spool = browser
        .begin_capture(&tab, Some(SESSION), CaptureKind::Body)
        .unwrap();
    let capture = spool.id().to_owned();
    let session = CaptureSession::attach(&browser, &tab).await.unwrap();

    let evaluated = session
        .call(
            "Runtime.evaluate",
            json!({ "expression": "6 * 7", "returnByValue": true }),
        )
        .await
        .unwrap();
    let tree = session.call("Page.getFrameTree", json!({})).await.unwrap();
    let loaded = session
        .call(
            "Network.loadNetworkResource",
            json!({ "frameId": tree["frameTree"]["frame"]["id"], "url": format!("{}{SECOND}", lab.site),
                "options": { "disableCache": true, "includeCredentials": false } }),
        )
        .await
        .unwrap();
    let stream = loaded["resource"]["stream"].as_str().unwrap();
    session.stream_to(stream, &mut spool).await.unwrap();
    spool.publish(None).unwrap();
    let status = run(&lab, AgentRequest::Status).await.unwrap();
    let saved = run(
        &lab,
        AgentRequest::CaptureFile {
            capture: capture.clone(),
        },
    )
    .await
    .unwrap();

    assert_eq!(evaluated["result"]["value"], json!(42));
    let listed: Vec<CaptureInfo> = serde_json::from_value(status["captures"].clone()).unwrap();
    let listed: Vec<_> = listed
        .into_iter()
        .map(|info| (info.capture, info.tab, info.state, info.bytes))
        .collect();
    assert_eq!(
        listed,
        [(
            capture,
            tab.clone(),
            CaptureState::Ready,
            SECOND_PAGE.len() as u64
        )]
    );
    let file: CapturedFile = serde_json::from_value(saved).unwrap();
    assert_eq!(fs::read_to_string(&file.path).unwrap(), SECOND_PAGE);
    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_users_takeover_cancels_the_agents_capture_of_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let spool = browser
        .begin_capture(&tab, Some(SESSION), CaptureKind::Cpu)
        .unwrap();
    let capture = spool.id().to_owned();

    let held = take_over(&browser, &tab).await;
    let status = run(
        &lab,
        AgentRequest::CaptureStatus {
            capture: capture.clone(),
        },
    )
    .await
    .unwrap();

    let info: CaptureInfo = serde_json::from_value(status).unwrap();
    assert_eq!(
        info.state,
        CaptureState::Cancelled {
            reason: TAKEN_OVER.to_owned()
        }
    );
    assert!(spool.ended().is_cancelled());
    assert_eq!(
        browser
            .begin_capture(&tab, Some(SESSION), CaptureKind::Cpu)
            .map(drop),
        Err(BrowserError::UserHolds(held))
    );
    assert_eq!(
        run(
            &lab,
            AgentRequest::CaptureStatus {
                capture: MISSING_CAPTURE.to_owned()
            }
        )
        .await,
        Err(BrowserError::Refused(format!(
            "{NO_CAPTURE}: {MISSING_CAPTURE}"
        )))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_wait_keeps_the_tab_the_users_and_frees_the_session() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;

    run(
        &lab,
        AgentRequest::ForgetWait {
            tab: tab.clone(),
            hold: held.hold.clone(),
        },
    )
    .await
    .unwrap();

    let summary = browser
        .summaries(PROJECT)
        .into_iter()
        .find(|summary| summary.id == tab)
        .unwrap();
    assert_eq!((summary.owner, summary.hold), (Owner::User, None));
    assert_eq!(awaiting(&lab, &held).await.unwrap(), HandBack::closed(&tab));
    assert!(run(&lab, opening(&lab)).await.is_ok());
    browser.hand_back(&tab, None).unwrap();
    assert_eq!(browser.owner(&tab), Some(Owner::Unclaimed));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_wait_keeps_the_tab_the_users_and_frees_the_session() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;

    browser.stop_waiting(&tab).unwrap();
    let answer = awaiting(&lab, &held).await.unwrap();

    assert_eq!(answer.state, HandBackState::Stopped);
    assert_eq!(browser.owner(&tab), Some(Owner::User));
    assert_eq!(
        run(&lab, evaluating(&tab)).await,
        Err(BrowserError::UserControls(tab.clone()))
    );
    assert!(run(&lab, opening(&lab)).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_tab_that_goes_answers_closed() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;
    let waiting = awaiting(&lab, &held);
    let unknown = Held {
        tab: UNKNOWN_TAB.to_owned(),
        hold: held.hold.clone(),
    };

    browser.close_tab(&tab).await.unwrap();

    let answer = time::timeout(DEADLINE, waiting).await.unwrap().unwrap();
    assert_eq!(answer, HandBack::closed(&tab));
    assert_eq!(
        awaiting(&lab, &unknown).await.unwrap(),
        HandBack::closed(UNKNOWN_TAB)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_that_stops_ends_the_wait_as_closed() {
    let Some(lab) = lab() else { return };
    let (_browser, tab, held) = taken_over(&lab).await;
    let waiting = awaiting(&lab, &held);

    lab.supervisor.stop().await;

    let answer = time::timeout(DEADLINE, waiting).await.unwrap().unwrap();
    assert_eq!(answer, HandBack::closed(&tab));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_await_answers_waiting_after_its_slice_and_only_to_the_waiter() {
    let Some(lab) = lab() else { return };
    let (browser, tab, held) = taken_over(&lab).await;

    let answer = browser
        .await_hand_back(&tab, &held.hold, Some(SESSION), SHORT_SLICE)
        .await
        .unwrap();
    let other = browser
        .await_hand_back(&tab, &held.hold, Some(OTHER_SESSION), SHORT_SLICE)
        .await;

    assert_eq!(answer, HandBack::waiting(&tab));
    assert_eq!(other, Err(BrowserError::Refused(NOT_WAITER.to_owned())));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_hands_a_tab_over_for_a_reason_the_alert_carries() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let handoff = |session| {
        run_as(
            &lab,
            session,
            AgentRequest::Handoff {
                tab: Some(tab.clone()),
                reason: HANDOFF_REASON.to_owned(),
            },
        )
    };

    assert_eq!(
        handoff(None).await,
        Err(BrowserError::Refused(HANDOFF_NEEDS_SESSION.to_owned()))
    );
    let answer: HandBack = serde_json::from_value(handoff(Some(SESSION)).await.unwrap()).unwrap();

    assert_eq!(
        (answer.state, answer.hold),
        (
            HandBackState::Waiting,
            browser
                .awaited_by(PROJECT, Some(SESSION))
                .map(|held| held.hold)
        )
    );
    assert_eq!(browser.owner(&tab), Some(Owner::User));
    let alerts = browser.waiting();
    assert!(
        alerts.iter().any(|waiting| waiting.tab == tab
            && waiting.reason == HANDOFF_REASON
            && waiting.session.as_deref() == Some(SESSION)),
        "{alerts:?}"
    );
}

/// The request that asks the user to approve a click on the button labelled `label` of `tab`.
fn approving(tab: &str, label: &str) -> AgentRequest {
    AgentRequest::Perform {
        tab: Some(tab.to_owned()),
        op: Op::Click,
        element: None,
        guard: None,
        value: None,
        label: Some(label.to_owned()),
        role: None,
        approve: Some(APPROVAL_REASON.to_owned()),
        at: None,
        to: None,
    }
}

/// [`SESSION`]'s call asking the user to approve a click on Go in `tab`, on a task of its own
/// as it waits for the answer, and the approval once the tab shows it.
async fn asking(lab: &Lab, tab: &str) -> (JoinHandle<Result<Value, BrowserError>>, TabApproval) {
    asking_for(lab, tab, approving(tab, GO)).await
}

/// [`SESSION`]'s call of `request`, which asks the user about `tab`, as [`asking`] answers.
async fn asking_for(
    lab: &Lab,
    tab: &str,
    request: AgentRequest,
) -> (JoinHandle<Result<Value, BrowserError>>, TabApproval) {
    let supervisor = Arc::clone(&lab.supervisor);
    let call =
        tokio::spawn(async move { agent::run(&supervisor, PROJECT, Some(SESSION), request).await });
    let browser = lab.supervisor.current().unwrap();
    let approval = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab)
            .and_then(|summary| summary.approval)
    })
    .await;
    (call, approval)
}

async fn answer(call: JoinHandle<Result<Value, BrowserError>>) -> Result<Value, BrowserError> {
    time::timeout(DEADLINE, call).await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_op_waits_for_the_users_approval_and_runs_once_they_give_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let (call, approval) = asking(&lab, &tab).await;
    let blocked = run(&lab, evaluating(&tab)).await;
    let second = run(&lab, approving(&tab, GO)).await;
    let slice = browser
        .await_hand_back(&tab, &approval.id, Some(SESSION), SHORT_SLICE)
        .await
        .unwrap();
    let alerts = browser.waiting();
    let title_before = browser
        .summaries(PROJECT)
        .into_iter()
        .find(|summary| summary.id == tab)
        .unwrap()
        .title;
    browser.approve(&tab, &approval.id).unwrap();
    let ran = answer(call).await.unwrap();

    let open = Err(BrowserError::Refused(format!(
        "{APPROVAL_OPEN} {}",
        approval.id
    )));
    assert_eq!((blocked, second), (open.clone(), open));
    assert_eq!(slice, HandBack::waiting(&tab));
    assert!(
        alerts
            .iter()
            .any(|waiting| waiting.run == approval.id && waiting.reason == APPROVAL_REASON),
        "{alerts:?}"
    );
    assert_eq!(
        (
            approval.label.as_deref(),
            approval.session.as_str(),
            approval.rect.is_some()
        ),
        (Some(GO), SESSION, true)
    );
    assert_eq!(title_before, LAB_TITLE);
    assert_eq!(
        (ran["approved"].clone(), ran["op"].clone()),
        (json!(true), json!("click"))
    );
    assert_eq!(evaluate(&lab, &tab, "document.title").await, CLICKED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_op_never_runs_and_the_agent_hears_the_note() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, approval) = asking(&lab, &tab).await;

    browser
        .reject(&tab, &approval.id, Some(format!(" {REJECT_NOTE} ")))
        .unwrap();

    assert_eq!(
        answer(call).await,
        Ok(json!({ "tab": tab, "approved": false, "note": REJECT_NOTE }))
    );
    assert_eq!(evaluate(&lab, &tab, "document.title").await, LAB_TITLE);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_op_the_page_no_longer_matches_is_refused_when_approved() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let missing = run(&lab, approving(&tab, NEVER_SHOWN)).await;
    let (call, approval) = asking(&lab, &tab).await;

    browser
        .navigate(&tab, &format!("{}{SECOND}", lab.site))
        .await
        .unwrap();
    browser.approve(&tab, &approval.id).unwrap();
    let refusal = answer(call).await.unwrap_err().to_string();

    assert!(missing.is_err_and(|error| error.to_string().contains(NO_SUCH_LABEL)));
    assert!(
        refusal.starts_with(APPROVED_NOT_RUN) && refusal.contains(STALE_ELEMENT),
        "{refusal}"
    );
}

#[test_case(true ; "by_the_approval_bar")]
#[test_case(false ; "by_input")]
#[tokio::test(flavor = "multi_thread")]
async fn taking_the_tab_over_ends_the_approval_as_a_hold(by_the_bar: bool) {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, approval) = asking(&lab, &tab).await;

    match by_the_bar {
        true => browser.take_over_approval(&tab, &approval.id).unwrap(),
        false => browser.claim_for_user(&tab).await.unwrap(),
    }
    let answered = answer(call).await;
    let late = browser.approve(&tab, &approval.id);

    let held = browser.awaited_by(PROJECT, Some(SESSION)).unwrap();
    assert_eq!(held.hold, approval.id);
    assert_eq!(answered, Err(BrowserError::UserHolds(held)));
    assert!(late.is_err());
    assert_eq!(browser.owner(&tab), Some(Owner::User));
    browser.hand_back(&tab, None).unwrap();
    assert_eq!(evaluate(&lab, &tab, "document.title").await, LAB_TITLE);
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_tab_ends_its_approval() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, _approval) = asking(&lab, &tab).await;

    browser.close_tab(&tab).await.unwrap();

    assert_eq!(
        answer(call).await,
        Err(BrowserError::Refused(APPROVAL_ENDED.to_owned()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_goes_withdraws_its_approval() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, approval) = asking(&lab, &tab).await;

    call.abort();
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .any(|summary| summary.id == tab && summary.approval.is_none())
            .then_some(())
    })
    .await;

    assert!(browser.approve(&tab, &approval.id).is_err());
    assert_eq!(evaluate(&lab, &tab, "1").await, json!(1));
    assert_eq!(evaluate(&lab, &tab, "document.title").await, LAB_TITLE);
}

/// The user approves while the agent's action under way holds the tab, and the call that asked
/// goes before the op could run: the op never runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_op_whose_call_went_never_runs() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, approval) = asking(&lab, &tab).await;
    let fence = browser.fence(&tab).unwrap();
    let acting = fence.lock().await;

    browser.approve(&tab, &approval.id).unwrap();
    call.abort();
    let _ = call.await;
    drop(acting);

    assert_eq!(evaluate(&lab, &tab, "document.title").await, LAB_TITLE);
}

/// The page reloads into one that looks the same while the user is asked, and element ids start
/// again in the new document: the op the user approves for the old one never runs in it.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_never_runs_in_the_document_that_replaced_its_own() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, RELOADING).await;
    let other = open(&lab, RELOADING).await;
    let browser = lab.supervisor.current().unwrap();
    let (call, approval) = asking(&lab, &tab).await;

    assert_eq!(evaluate(&lab, &other, RELOAD_OTHERS).await, json!(1));
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .any(|summary| summary.id == tab && summary.title == RELOADED_TITLE)
            .then_some(())
    })
    .await;
    browser.approve(&tab, &approval.id).unwrap();

    assert!(answer(call).await.is_err());
    assert_eq!(evaluate(&lab, &tab, "document.title").await, RELOADED_TITLE);
}

/// The label names a wrapper around a password field: the field counts as sensitive, so the
/// approval never shows what the op would type.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_to_type_into_a_wrapped_password_field_hides_the_text() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, WRAPPED).await;
    let browser = lab.supervisor.current().unwrap();
    let supervisor = Arc::clone(&lab.supervisor);
    let request = AgentRequest::Perform {
        tab: Some(tab.clone()),
        op: Op::Type,
        element: None,
        guard: None,
        value: Some(PASSCODE_VALUE.to_owned()),
        label: Some(PASSCODE.to_owned()),
        role: None,
        approve: Some(APPROVAL_REASON.to_owned()),
        at: None,
        to: None,
    };
    let call =
        tokio::spawn(async move { agent::run(&supervisor, PROJECT, Some(SESSION), request).await });

    let approval = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab)
            .and_then(|summary| summary.approval)
    })
    .await;
    call.abort();

    assert_eq!(approval.label.as_deref(), Some(PASSCODE));
    assert_eq!(approval.value, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_users_input_waits_for_the_agents_action_under_way() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let fence = browser.fence(&tab).unwrap();
    let acting = fence.lock().await;

    let claiming = tokio::spawn({
        let browser = Arc::clone(&browser);
        let tab = tab.clone();
        async move { browser.claim_for_user(&tab).await }
    });
    eventually(|| async { (browser.owner(&tab) == Some(Owner::User)).then_some(()) }).await;

    assert!(!claiming.is_finished());
    drop(acting);
    time::timeout(DEADLINE, claiming)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn key_a() -> KeyInput {
    KeyInput {
        event: KeyEvent::KeyDown,
        key: "a".to_owned(),
        code: "KeyA".to_owned(),
        key_code: 65,
        text: "a".to_owned(),
        modifiers: 0,
        location: 0,
        repeat: false,
        commands: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn input_during_the_agents_action_reaches_the_page_only_after_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    evaluate(&lab, &tab, RECORD_KEYS).await;
    let watcher = browser.attach(&tab).await.unwrap();
    let page = |expression: &str| {
        watcher.call(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )
    };
    let (mut outgoing, to_viewer) = spawn_viewer(&lab, ViewerKind::Screencast, lab.view());
    to_viewer
        .send(ClientMessage::Attach {
            id: Some(tab.clone()),
        })
        .await
        .unwrap();
    let supervisor = Arc::clone(&lab.supervisor);
    let acting = tokio::spawn({
        let tab = tab.clone();
        async move {
            let request = AgentRequest::Evaluate {
                tab: Some(tab),
                expression: AWAIT_FINISH.to_owned(),
                frame: None,
            };
            agent::run(&supervisor, PROJECT, Some(SESSION), request).await
        }
    });
    let fence = browser.fence(&tab).unwrap();
    eventually(|| async { fence.try_lock().is_err().then_some(()) }).await;

    to_viewer.send(ClientMessage::TakeControl).await.unwrap();
    to_viewer.send(ClientMessage::Key(key_a())).await.unwrap();
    to_viewer
        .send(ClientMessage::Ping { t: 1.0 })
        .await
        .unwrap();
    next_text(&mut outgoing, |message| {
        matches!(message, ServerMessage::Pong { .. })
    })
    .await;
    let typed_during = page(KEYS_TYPED).await.unwrap();
    page(FINISH).await.unwrap();
    let answer = time::timeout(DEADLINE, acting).await.unwrap().unwrap();

    assert_eq!(typed_during["result"]["value"], 0);
    assert_eq!(browser.owner(&tab), Some(Owner::User));
    assert!(
        matches!(answer, Err(BrowserError::UserHolds(_))),
        "{answer:?}"
    );
    eventually(|| async { (page(KEYS_TYPED).await.ok()?["result"]["value"] == 1).then_some(()) })
        .await;
}

/// A page asking before it unloads holds the agent's navigation in a dialog: the call answers with
/// it at once, and the user's answer reaches the page while an agent action holds the tab. Their
/// input held back before the answer never reaches the page it leads to.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_asking_before_it_unloads_pauses_the_navigation_for_an_answer() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAVING).await;
    let draft = element(&observe(&lab, false, &[]).await, DRAFT);
    act(&lab, Op::Click, Some(&draft), None).await.unwrap();
    act(&lab, Op::Type, Some(&draft), Some(TYPED))
        .await
        .unwrap();
    let navigate = AgentRequest::Navigate {
        tab: None,
        url: format!("{}{SECOND}", lab.site),
        wait_for: None,
    };

    let paused = time::timeout(DIALOG_WITHIN, run(&lab, navigate))
        .await
        .expect("the navigation waited for the dialog")
        .unwrap();

    assert_eq!(paused["dialog"]["kind"], BEFORE_UNLOAD);
    let browser = lab.supervisor.current().unwrap();
    let fence = browser.fence(&tab).unwrap();
    let _acting = fence.lock().await;
    let (mut outgoing, to_viewer) = spawn_viewer(&lab, ViewerKind::Screencast, lab.view());
    for message in [
        ClientMessage::Attach {
            id: Some(tab.clone()),
        },
        ClientMessage::TakeControl,
        ClientMessage::Key(key_a()),
        ClientMessage::Dialog {
            id: paused["dialog"]["id"].as_u64().unwrap(),
            accept: true,
            text: String::new(),
        },
    ] {
        to_viewer.send(message).await.unwrap();
    }
    next_text(
        &mut outgoing,
        |message| matches!(message, ServerMessage::Error { message } if message == PAGE_CHANGED),
    )
    .await;
    time::timeout(
        ANSWERED_WITHIN,
        eventually(|| async {
            browser
                .summaries(PROJECT)
                .into_iter()
                .find(|summary| {
                    summary.id == tab && summary.title == SECOND_TITLE && summary.dialog.is_none()
                })
                .map(drop)
        }),
    )
    .await
    .expect("the answer waited for the agent's action");
    assert_eq!(browser.owner(&tab), Some(Owner::User));
}

/// Leaving a local page for one elsewhere stops recording node stacks first, which the page's
/// open dialog would hold until it closed: the navigation answers with the dialog at once instead.
#[tokio::test(flavor = "multi_thread")]
async fn navigating_away_from_a_local_page_with_a_dialog_open_answers_with_the_dialog() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, ALERT).await;
    let navigate = AgentRequest::Navigate {
        tab: Some(tab),
        url: ELSEWHERE.to_owned(),
        wait_for: None,
    };

    let paused = time::timeout(DIALOG_WITHIN, run(&lab, navigate))
        .await
        .expect("the navigation waited for the dialog")
        .unwrap();

    assert_eq!(paused["dialog"]["message"], ALERT_TEXT);
}

/// An answer to a dialog that closed already neither takes the tab from the agent nor answers
/// another dialog.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_to_a_dialog_that_closed_leaves_the_tab_to_the_agent() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAVING).await;
    let browser = lab.supervisor.current().unwrap();
    let (mut outgoing, to_viewer) = spawn_viewer(&lab, ViewerKind::Screencast, lab.view());
    for message in [
        ClientMessage::Attach {
            id: Some(tab.clone()),
        },
        ClientMessage::Dialog {
            id: u64::MAX,
            accept: true,
            text: String::new(),
        },
        ClientMessage::Ping { t: 1.0 },
    ] {
        to_viewer.send(message).await.unwrap();
    }

    next_text(&mut outgoing, |message| {
        matches!(message, ServerMessage::Pong { .. })
    })
    .await;

    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
}

/// Where a step of a gesture points: the left edge of a character of `#first`, or the bottom edge
/// of the viewport, where the web UI holds a pointer that a drag takes below the page.
#[derive(Clone, Copy)]
enum Spot {
    Character(usize),
    BottomEdge,
}

/// One mouse event of a gesture: what it does, where, its click count and its modifiers.
type Step = (MouseEvent, Spot, u32, u32);

/// `times` presses and releases at character `at`, counting up the way a double or triple click
/// does.
fn clicks(at: usize, times: u32, modifiers: u32) -> Vec<Step> {
    (1..=times)
        .flat_map(|count| {
            [MouseEvent::Pressed, MouseEvent::Released]
                .map(|event| (event, Spot::Character(at), count, modifiers))
        })
        .collect()
}

fn drag(from: Spot, to: Spot) -> Vec<Step> {
    vec![
        (MouseEvent::Pressed, from, 1, 0),
        (MouseEvent::Moved, to, 0, 0),
        (MouseEvent::Released, to, 1, 0),
    ]
}

/// Releases tab `tab`, so the first press of a viewer claims it.
fn hand_back(lab: &Lab, tab: &str) {
    lab.supervisor
        .current()
        .unwrap()
        .hand_back(tab, None)
        .unwrap();
}

enum Received {
    Message(ServerMessage),
    Frame(FrameHeader),
}

/// A screencast viewer of the `/select` page, driven the way the web UI drives its socket, that
/// acks every frame it receives.
struct Screencast {
    input: mpsc::Sender<ClientMessage>,
    output: mpsc::UnboundedReceiver<Outgoing>,
    spots: Vec<(f64, f64)>,
}

impl Screencast {
    /// Shows a new `/select` tab at [`SELECT_VIEWPORT`], released so the first press claims it.
    async fn select(lab: &Lab) -> Self {
        let tab = open(lab, SELECT).await;
        let mut viewer = Self::showing(lab, &tab).await;
        viewer.spots = serde_json::from_value(evaluate(lab, &tab, CHARACTER_SPOTS).await).unwrap();
        hand_back(lab, &tab);
        viewer
    }

    /// Shows tab `tab` at [`SELECT_VIEWPORT`].
    async fn showing(lab: &Lab, tab: &str) -> Self {
        let (input, incoming) = mpsc::channel(INPUT_QUEUE);
        let (out, output) = mpsc::unbounded_channel();
        tokio::spawn(viewer::run(
            Arc::clone(&lab.supervisor),
            lab.view(),
            incoming,
            out,
        ));
        let mut viewer = Self {
            input,
            output,
            spots: Vec::new(),
        };
        let (width, height) = SELECT_VIEWPORT;
        viewer
            .send(ClientMessage::Attach {
                id: Some(tab.to_owned()),
            })
            .await;
        viewer
            .send(ClientMessage::Resize {
                width,
                height,
                dpr: 1.0,
                mobile: false,
            })
            .await;
        viewer
            .until(|received| match received {
                Received::Message(ServerMessage::Viewport { width: shown, .. }) => {
                    (*shown == width).then_some(())
                }
                _ => None,
            })
            .await;
        viewer
    }

    async fn send(&self, message: ClientMessage) {
        self.input.send(message).await.unwrap();
    }

    /// Sends `gesture` the way the web UI sends a pointer's events.
    async fn perform(&self, gesture: &[Step]) {
        for &(event, spot, click_count, modifiers) in gesture {
            let (x, y) = match spot {
                Spot::Character(at) => self.spots[at],
                Spot::BottomEdge => (self.spots[0].0, f64::from(SELECT_VIEWPORT.1)),
            };
            let (button, buttons) = match event {
                MouseEvent::Pressed => (MouseButton::Left, LEFT_HELD),
                MouseEvent::Moved => (MouseButton::Left, LEFT_HELD),
                MouseEvent::Released => (MouseButton::Left, 0),
            };
            self.send(ClientMessage::Mouse {
                event,
                x,
                y,
                button,
                buttons,
                click_count,
                modifiers,
            })
            .await;
        }
    }

    /// The first message or frame that `pick` takes.
    async fn until<T>(&mut self, pick: impl Fn(&Received) -> Option<T>) -> T {
        time::timeout(DEADLINE, async {
            loop {
                let received = match self.output.recv().await.expect(SCREENCAST_ENDED) {
                    Outgoing::Text(text) => Received::Message(serde_json::from_str(&text).unwrap()),
                    Outgoing::Frame(bytes) => {
                        let (header, _) = decode_frame::<FrameHeader>(&bytes).unwrap();
                        self.send(ClientMessage::Ack { seq: header.seq }).await;
                        Received::Frame(header)
                    }
                };
                if let Some(found) = pick(&received) {
                    return found;
                }
            }
        })
        .await
        .expect(SCREENCAST_SENT_NOTHING)
    }
}

#[test_case(drag(Spot::Character(6), Spot::Character(19)), "bravo charlie" ; "drag")]
#[test_case(clicks(13, 2, 0), "charlie" ; "double_click")]
#[test_case(clicks(13, 3, 0), FIRST_LINE ; "triple_click")]
#[test_case([clicks(0, 1, 0), clicks(11, 1, SHIFT)].concat(), "alpha bravo" ; "shift_click")]
#[tokio::test(flavor = "multi_thread")]
async fn a_screencast_viewer_selects_text_with_the_mouse(gesture: Vec<Step>, selected: &str) {
    let Some(lab) = lab() else { return };
    let mut viewer = Screencast::select(&lab).await;
    viewer.perform(&gesture).await;
    viewer
        .until(|received| match received {
            Received::Message(ServerMessage::Selection { text, .. }) => {
                (text.trim() == selected).then_some(())
            }
            _ => None,
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screencast_viewer_hears_the_page_cursor_under_its_pointer() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, CURSORS).await;
    let mut viewer = Screencast::showing(&lab, &tab).await;
    hand_back(&lab, &tab);
    for (x, y, expected) in CURSOR_SPOTS {
        viewer
            .send(ClientMessage::Mouse {
                event: MouseEvent::Moved,
                x,
                y,
                button: MouseButton::None,
                buttons: 0,
                click_count: 0,
                modifiers: 0,
            })
            .await;
        viewer
            .until(|received| match received {
                Received::Message(ServerMessage::Cursor { cursor, .. }) => {
                    (cursor == expected).then_some(())
                }
                _ => None,
            })
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screencast_selection_dragged_to_the_bottom_scrolls_the_page() {
    let Some(lab) = lab() else { return };
    let mut viewer = Screencast::select(&lab).await;
    viewer
        .perform(&drag(Spot::Character(0), Spot::BottomEdge)[..2])
        .await;
    viewer
        .until(|received| match received {
            Received::Frame(header) => (header.scroll_y > 0.0).then_some(()),
            _ => None,
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_watched_windows_render() {
    let Some(lab) = lab() else { return };
    let watched = open(&lab, LAB).await;
    let other = open(&lab, SECOND).await;
    let browser = lab.supervisor.current().unwrap();
    let state = |tab: String| {
        let lab = &lab;
        async move { evaluate(lab, &tab, VISIBILITY).await }
    };
    eventually(|| async { (state(watched.clone()).await == HIDDEN).then_some(()) }).await;

    let viewer = browser.attach(&watched).await.unwrap();
    assert_eq!(state(watched.clone()).await, VISIBLE);
    assert_eq!(state(other.clone()).await, HIDDEN);

    drop(viewer);
    eventually(|| async { (state(watched.clone()).await == HIDDEN).then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_browser_starts_again_with_each_projects_tabs_under_their_names() {
    let Some(lab) = lab() else { return };
    let first = open(&lab, LAB).await;
    let second = open(&lab, SECOND).await;
    open_incognito(&lab, LAB).await;
    let crashed = lab.supervisor.current().unwrap();
    let theirs = format!("{}{DOM}", lab.site);
    let users = crashed
        .open(&theirs, Owner::User, OTHER_PROJECT, false, Naming::Words)
        .await
        .unwrap();
    eventually(|| async {
        crashed
            .summaries(OTHER_PROJECT)
            .iter()
            .any(|tab| tab.url == theirs)
            .then_some(())
    })
    .await;
    let mut events = lab.supervisor.subscribe();

    kill_browser(&lab.profile);
    time::timeout(DEADLINE, async {
        while !matches!(
            *events.recv().await.unwrap(),
            ServerMessage::Restarted { .. }
        ) {}
    })
    .await
    .expect("the browser never restarted");

    let restarted = lab.supervisor.current().unwrap();
    let expected = [
        (
            PROJECT.to_owned(),
            format!("{}{LAB}", lab.site),
            Owner::Agent,
            first,
        ),
        (
            PROJECT.to_owned(),
            format!("{}{SECOND}", lab.site),
            Owner::Agent,
            second,
        ),
        (OTHER_PROJECT.to_owned(), theirs, Owner::User, users),
    ];
    assert!(crashed.is_closed());
    eventually(|| async {
        let mut restored: Vec<_> = [PROJECT, OTHER_PROJECT]
            .into_iter()
            .flat_map(|project| {
                restarted
                    .summaries(project)
                    .into_iter()
                    .filter(|tab| !tab.incognito)
                    .map(move |tab| (project.to_owned(), tab.url, tab.owner, tab.id))
            })
            .collect();
        restored.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
        (restored == expected).then_some(())
    })
    .await;
}

/// Whether `id` is `tab_` and three words, as the user's tabs and popups are named.
fn worded(id: &str) -> bool {
    id.strip_prefix(TAB_PREFIX)
        .is_some_and(|body| body.split('-').count() == WORDS)
}

#[tokio::test(flavor = "multi_thread")]
async fn tabs_go_by_the_agents_name_their_sites_or_three_words() {
    let Some(lab) = lab() else { return };
    let opening = |name: Option<&str>| AgentRequest::Open {
        url: format!("{}{LAB}", lab.site),
        profile: None,
        incognito: false,
        name: name.map(str::to_owned),
        wait_for: None,
    };
    let tab_of =
        |reply: Result<Value, BrowserError>| reply.unwrap()["tab"].as_str().unwrap().to_owned();

    let named = tab_of(run(&lab, opening(Some(DOCS_LOGIN))).await);
    let again = tab_of(run(&lab, opening(Some(DOCS_LOGIN))).await);
    let sited = tab_of(run(&lab, opening(None)).await);
    let browser = lab.supervisor.current().unwrap();
    let users = browser
        .open(BLANK, Owner::User, PROJECT, false, Naming::Words)
        .await
        .unwrap();
    evaluate(
        &lab,
        &named,
        &format!("window.open('{}{SECOND}'), true", lab.site),
    )
    .await;
    let popup = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .map(|tab| tab.id)
            .find(|tab| ![&named, &again, &sited, &users].contains(&tab))
    })
    .await;

    assert_eq!(
        [named.as_str(), again.as_str()],
        [DOCS_LOGIN_TAB, DOCS_LOGIN_TAB_AGAIN]
    );
    let port = lab.site.rsplit(':').next().unwrap();
    assert_eq!(sited, format!("{TAB_PREFIX}127-0-0-1-{port}-lab"));
    assert!(worded(&users), "{users}");
    assert!(worded(&popup), "{popup}");
}

#[test_case("docs-login" ; "bare")]
#[test_case("tsk_docs-login" ; "foreign_prefix")]
#[tokio::test(flavor = "multi_thread")]
async fn a_tab_named_without_its_prefix_is_refused_with_the_form_it_takes(tab: &str) {
    let Some(lab) = lab() else { return };

    let refused = run(&lab, evaluating(tab)).await;

    assert!(
        matches!(&refused, Err(BrowserError::Refused(reason)) if reason.ends_with(TAB_ID_SHAPE)),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_racing_a_crash_gets_a_browser_with_the_tabs_reopened() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let crashed = lab.supervisor.current().unwrap();

    kill_browser(&lab.profile);
    eventually(|| async { crashed.is_closed().then_some(()) }).await;
    let racing = lab.supervisor.browser().await;

    let restarted = racing.expect("a call racing the crash failed");
    assert!(!Arc::ptr_eq(&restarted, &crashed));
    let lab_url = format!("{}{LAB}", lab.site);
    eventually(|| async {
        let restored = lab.supervisor.current()?.summaries(PROJECT);
        restored.iter().any(|tab| tab.url == lab_url).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_page_finds_the_profiles_own_context_and_never_becomes_a_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let found = browser.probe_finds_the_default_context().await.unwrap();

    assert!(found);
    let listed: Vec<String> = browser
        .summaries(PROJECT)
        .into_iter()
        .map(|summary| summary.id)
        .collect();
    assert_eq!(listed, [tab]);
}

#[test_case(false ; "while_it_starts")]
#[test_case(true ; "while_it_restarts_after_a_crash")]
#[tokio::test(flavor = "multi_thread")]
async fn a_retired_profile_never_starts_again(crash: bool) {
    let Some(lab) = lab() else { return };
    if crash {
        open(&lab, LAB).await;
        kill_browser(&lab.profile);
    }
    let supervisor = Arc::clone(&lab.supervisor);
    let starting = tokio::spawn(async move { supervisor.browser().await });
    if !crash {
        eventually(|| async { browser_process(&lab.profile).map(drop) }).await;
    }

    lab.supervisor.retire().await;
    let _ = starting.await.unwrap();

    assert!(lab.supervisor.current().is_none());
    assert!(
        matches!(lab.supervisor.browser().await, Err(BrowserError::Refused(reason)) if reason == RETIRED)
    );
    eventually(|| async { browser_process(&lab.profile).is_none().then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incognito_popup_stays_incognito_and_outlives_its_opener() {
    let Some(lab) = lab() else { return };
    let opener = open_incognito(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let popup_url = format!("{}{SECOND}", lab.site);

    evaluate(&lab, &opener, &format!("window.open('{popup_url}'), true")).await;
    let popup = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|tab| tab.id != opener && tab.url == popup_url)
    })
    .await;
    browser.close_tab(&opener).await.unwrap();
    eventually(|| async { (!browser.belongs(&opener, PROJECT)).then_some(()) }).await;

    assert!(popup.incognito);
    assert_eq!(evaluate(&lab, &popup.id, COOKIES).await, NO_COOKIES);
    assert_eq!(browser.browser_contexts().await.unwrap().len(), 1);
    browser.close_tab(&popup.id).await.unwrap();
    eventually(|| async {
        browser
            .browser_contexts()
            .await
            .unwrap()
            .is_empty()
            .then_some(())
    })
    .await;
}

#[test_case(ViewerKind::Screencast ; "screencast")]
#[test_case(ViewerKind::Dom ; "dom")]
#[tokio::test(flavor = "multi_thread")]
async fn a_download_reaches_only_the_project_that_started_it(kind: ViewerKind) {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (mut own, _own_input) = spawn_viewer(&lab, kind, lab.view());
    let (mut other, _other_input) =
        spawn_viewer(&lab, kind, project_view(&lab.supervisor, OTHER_PROJECT));
    next_text(&mut other, |message| {
        matches!(message, ServerMessage::Tabs { .. })
    })
    .await;

    browser
        .navigate(&tab, &format!("{}{DOWNLOAD}", lab.site))
        .await
        .ok();
    let ServerMessage::Download { download, path, .. } = next_text(&mut own, |message| {
        matches!(message, ServerMessage::Download { download, .. } if download.state == DownloadState::Completed)
    })
    .await
    else {
        unreachable!()
    };
    let (mut later, _later_input) = spawn_viewer(&lab, kind, lab.view());
    let ServerMessage::Download {
        download: replayed,
        path: replayed_path,
        ..
    } = next_text(&mut later, |message| {
        matches!(message, ServerMessage::Download { .. })
    })
    .await
    else {
        unreachable!()
    };
    assert_eq!((&replayed, &replayed_path), (&download, &path));
    let path = path.unwrap();
    assert!(
        path.parent()
            .unwrap()
            .ends_with(Path::new(SHOWN).join(PROJECT)),
        "{}",
        path.display()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), DOWNLOAD_BODY);
    let marker = browser
        .open(BLANK, Owner::User, OTHER_PROJECT, false, Naming::Words)
        .await
        .unwrap();
    let heard = next_text(&mut other, |message| {
        matches!(message, ServerMessage::Download { .. })
            || matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|tab| tab.id == marker))
    })
    .await;

    assert!(matches!(heard, ServerMessage::Tabs { .. }), "{heard:?}");
    assert!(browser.download(&download.guid, PROJECT).is_some());
    assert!(browser.download(&download.guid, OTHER_PROJECT).is_none());
}

/// Such a frame leaves the page's own session as it moves to a renderer of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_from_a_frame_of_another_site_is_its_projects() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let downloading = format!("frame.src = frame.src.replace('{PARTING}', '{DOWNLOAD}')");
    evaluate(&lab, &tab, &PARTING_FRAME.replace(THEN, &downloading)).await;

    eventually(|| async { (browser.downloads(PROJECT).len() == 1).then_some(()) }).await;
}

#[test_case(ViewerKind::Screencast ; "screencast")]
#[test_case(ViewerKind::Dom ; "dom")]
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_neither_closes_nor_shows_another_projects_tab(kind: ViewerKind) {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let theirs = browser
        .open(BLANK, Owner::User, OTHER_PROJECT, false, Naming::Words)
        .await
        .unwrap();
    let (mut outgoing, input) = spawn_viewer(&lab, kind, lab.view());
    next_text(&mut outgoing, |message| {
        matches!(message, ServerMessage::Tabs { .. })
    })
    .await;

    for message in [
        ClientMessage::CloseTab { id: theirs.clone() },
        ClientMessage::SwitchTab { id: theirs.clone() },
    ] {
        input.send(message).await.unwrap();
        let refused = next_text(&mut outgoing, |message| {
            matches!(message, ServerMessage::Error { .. })
        })
        .await;
        assert_eq!(
            refused,
            ServerMessage::Error {
                message: BrowserError::NoTab(theirs.clone()).to_string()
            }
        );
    }
    assert!(browser.belongs(&theirs, OTHER_PROJECT));
}

/// A viewer of `kind` on `view`, its output, and its input.
fn spawn_viewer(
    lab: &Lab,
    kind: ViewerKind,
    view: ProjectView,
) -> (
    mpsc::UnboundedReceiver<Outgoing>,
    mpsc::Sender<ClientMessage>,
) {
    let (input, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, outgoing) = mpsc::unbounded_channel();
    let supervisor = Arc::clone(&lab.supervisor);
    match kind {
        ViewerKind::Screencast => tokio::spawn(viewer::run(supervisor, view, incoming, out)),
        ViewerKind::Dom => tokio::spawn(dom::run(
            supervisor,
            view,
            incoming,
            out,
            RESOURCES.to_owned(),
        )),
    };
    (outgoing, input)
}

/// The next text message from a viewer that `wanted` picks.
async fn next_text(
    outgoing: &mut mpsc::UnboundedReceiver<Outgoing>,
    wanted: impl Fn(&ServerMessage) -> bool,
) -> ServerMessage {
    time::timeout(DEADLINE, async {
        loop {
            if let Outgoing::Text(text) = outgoing.recv().await.expect(VIEWER_ENDED)
                && let Ok(message) = serde_json::from_str::<ServerMessage>(&text)
                && wanted(&message)
            {
                return message;
            }
        }
    })
    .await
    .expect(NO_MESSAGE)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_profiles_keep_their_cookies_apart() {
    let Some(lab) = lab() else { return };
    let other = lab.other_profile();
    let first = open(&lab, LAB).await;
    evaluate(&lab, &first, SET_COOKIE).await;

    let opened = agent::run(
        &other,
        PROJECT,
        Some(SESSION),
        AgentRequest::Open {
            url: format!("{}{LAB}", lab.site),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let seen = agent::run(
        &other,
        PROJECT,
        Some(SESSION),
        AgentRequest::Evaluate {
            tab: opened["tab"].as_str().map(str::to_owned),
            expression: COOKIES.to_owned(),
            frame: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(seen["value"], NO_COOKIES);
    assert_eq!(evaluate(&lab, &first, COOKIES).await, COOKIE);
    other.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imported_cookies_reach_the_domains_asked_for_only() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let source = lab.state.path().join(COOKIES_TXT);
    fs::write(&source, IMPORTED_COOKIES).unwrap();
    let asked = cookies::domains(&[LOOPBACK.to_owned()]).unwrap();

    let read = Cookies::read(&source, asked, &[]).unwrap();
    let browser = lab.supervisor.browser().await.unwrap();
    let report = read.import(&browser, cookies::now()).await.unwrap();

    assert_eq!(
        report.domains,
        [DomainCookies {
            domain: LOOPBACK.to_owned(),
            cookies: 1,
            expired: 1,
            ..DomainCookies::default()
        }]
    );
    assert_eq!(evaluate(&lab, &tab, COOKIES).await, IMPORTED_COOKIE);
    assert_eq!(
        browser.cookie_names().await.unwrap(),
        [(LOOPBACK.to_owned(), IMPORTED_NAME.to_owned())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_imported_partitioned_cookie_keeps_its_partition() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let source = lab.state.path().join(EXPORT_JSON);
    fs::write(&source, PARTITIONED_EXPORT).unwrap();
    let asked = cookies::domains(&[LOOPBACK.to_owned()]).unwrap();

    let read = Cookies::read(&source, asked, &[]).unwrap();
    let browser = lab.supervisor.browser().await.unwrap();
    let report = read.import(&browser, cookies::now()).await.unwrap();

    assert_eq!(
        report.domains,
        [DomainCookies {
            domain: LOOPBACK.to_owned(),
            cookies: 1,
            ..DomainCookies::default()
        }]
    );
    assert_eq!(
        browser.cookie_names().await.unwrap(),
        [(LOOPBACK.to_owned(), PARTITIONED_NAME.to_owned())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_browser_keeps_the_cookies_it_just_got() {
    let Some(lab) = lab() else { return };
    let first = open(&lab, LAB).await;
    evaluate(&lab, &first, SET_COOKIE).await;

    lab.supervisor.stop().await;
    let again = open(&lab, LAB).await;

    assert_eq!(evaluate(&lab, &again, COOKIES).await, COOKIE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_another_process_runs_starts_only_once_it_stops() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let rival = supervisor(
        lab.supervisor.executable().clone(),
        lab.state.path(),
        PROFILE,
    );

    let refused = rival.browser().await.map(drop);
    lab.supervisor.stop().await;
    let started = rival.browser().await.map(drop);
    rival.stop().await;

    assert_eq!(
        refused,
        Err(BrowserError::ProfileBusy {
            profile: PROFILE.to_owned(),
            holder: Some(process::id()),
        })
    );
    assert_eq!(started, Ok(()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_no_project_opened_closes_and_no_project_lists_it() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let unowned = browser.open_unowned().await.unwrap();

    eventually(|| async {
        for project in [PROJECT, OTHER_PROJECT] {
            assert!(
                browser
                    .summaries(project)
                    .iter()
                    .all(|tab| tab.id != unowned),
                "{project} lists a page it never opened"
            );
        }
        (!browser.holds_page(&unowned).await.unwrap()).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incognito_download_stays_in_its_contexts_directory_and_goes_with_it() {
    let Some(lab) = lab() else { return };
    let files = lab.state.path().join(FILES).join(PROFILE);
    let stale = files.join(INCOGNITO).join(STALE_CONTEXT);
    fs::create_dir_all(&stale).unwrap();
    let tab = open_incognito(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let mut events = lab.supervisor.subscribe();

    browser
        .navigate(&tab, &format!("{}{DOWNLOAD}", lab.site))
        .await
        .ok();
    let (guid, link) = time::timeout(DEADLINE, async {
        loop {
            if let ServerMessage::Download { download, path, .. } = &*events.recv().await.unwrap()
                && download.state == DownloadState::Completed
            {
                return (download.guid.clone(), path.clone().unwrap());
            }
        }
    })
    .await
    .expect("the download never finished");
    let found: DownloadedFile = serde_json::from_value(
        run(&lab, AgentRequest::Download { guid: guid.clone() })
            .await
            .unwrap(),
    )
    .unwrap();
    let status = run(&lab, AgentRequest::Status).await.unwrap();
    let path = found.path;
    let directory = path.parent().unwrap().to_owned();
    let downloaded = fs::read_to_string(&path).unwrap();
    browser.close_tab(&tab).await.unwrap();
    eventually(|| async { (!directory.exists()).then_some(()) }).await;

    assert!(!stale.exists());
    assert!(!link.exists(), "{}", link.display());
    assert_eq!(directory.parent(), Some(files.join(INCOGNITO).as_path()));
    assert_eq!(downloaded, DOWNLOAD_BODY);
    assert_eq!(status["downloads"][0]["guid"], json!(guid));
    let gone = run(&lab, AgentRequest::Download { guid })
        .await
        .unwrap_err();
    assert!(gone.to_string().contains(NO_DOWNLOAD), "{gone}");
    assert_eq!(fs::read_dir(files.join(DOWNLOADS)).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incognito_tab_sees_no_cookies_and_its_context_goes_when_it_closes() {
    let Some(lab) = lab() else { return };
    let first = open(&lab, LAB).await;
    evaluate(&lab, &first, SET_COOKIE).await;

    let incognito = open_incognito(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let listed = browser.summaries(PROJECT);

    assert_eq!(evaluate(&lab, &incognito, COOKIES).await, NO_COOKIES);
    assert_eq!(
        listed
            .iter()
            .map(|tab| (tab.id.as_str(), tab.incognito))
            .collect::<Vec<_>>(),
        [(first.as_str(), false), (incognito.as_str(), true)]
    );
    assert_eq!(browser.browser_contexts().await.unwrap().len(), 1);
    browser.close_tab(&incognito).await.unwrap();
    eventually(|| async {
        browser
            .browser_contexts()
            .await
            .unwrap()
            .is_empty()
            .then_some(())
    })
    .await;
    assert_eq!(evaluate(&lab, &first, COOKIES).await, COOKIE);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_favicon_never_brings_back_an_old_title() {
    let Some(lab) = lab() else { return };
    let opened = run(
        &lab,
        AgentRequest::Open {
            url: format!("data:text/html;base64,{}", STANDARD.encode(HELD_ICON_PAGE)),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let browser = lab.supervisor.current().unwrap();
    let summary = || {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab)
            .unwrap()
    };
    eventually(|| async { (evaluate(&lab, &tab, ICON_REQUESTED).await == true).then_some(()) })
        .await;

    evaluate(&lab, &tab, RENAME).await;
    eventually(|| async { (summary().title == RENAMED).then_some(()) }).await;
    evaluate(&lab, &tab, RELEASE_ICON).await;
    eventually(|| async { summary().favicon.is_some().then_some(()) }).await;
    assert_eq!(summary().title, RENAMED);
}

/// A frame's document, such as the blank one the DOM recorder adds, never renames its tab.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_title_never_renames_its_tab() {
    let Some(lab) = lab() else { return };
    let opened = run(
        &lab,
        AgentRequest::Open {
            url: format!("data:text/html;base64,{}", STANDARD.encode(FRAMED_PAGE)),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let browser = lab.supervisor.current().unwrap();
    title_is(&browser, &tab, OUTER_TITLE).await;

    evaluate(&lab, &tab, ADD_TITLED_FRAME).await;
    let summary = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab && summary.dialog.is_some())
    })
    .await;
    assert_eq!(summary.title, OUTER_TITLE);
}

/// Chromium never answers a capture, clipped ones above all, that a navigation overtakes.
#[tokio::test(flavor = "multi_thread")]
async fn a_capture_a_navigation_overtakes_holds_up_neither_viewer_nor_agent() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (to_viewer, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(
        Arc::clone(&lab.supervisor),
        lab.view(),
        incoming,
        out,
    ));
    to_viewer
        .send(ClientMessage::Attach {
            id: Some(tab.clone()),
        })
        .await
        .unwrap();
    let watcher = browser.attach(&tab).await.unwrap();

    let capture = tokio::spawn(watcher.capture(
        json!({ "format": "png", "clip": { "x": 0, "y": 0, "width": CLIP_SIDE, "height": CLIP_SIDE, "scale": 1 } }),
    ));
    browser
        .navigate(&tab, &format!("{}{SECOND}", lab.site))
        .await
        .unwrap();
    to_viewer
        .send(ClientMessage::Ping { t: PING })
        .await
        .unwrap();
    time::timeout(ANSWER_WITHIN, async {
        while outgoing.recv().await.unwrap() != Outgoing::Text(PONG.to_owned()) {}
    })
    .await
    .expect("the viewer stopped answering");
    let captured = time::timeout(CAPTURE_DEADLINE + SLACK, capture)
        .await
        .expect("the capture outlived its deadline")
        .unwrap();
    assert!(
        matches!(
            captured,
            Ok(_) | Err(BrowserError::Navigated | BrowserError::Cdp(CdpError::Timeout(_)))
        ),
        "{captured:?}"
    );

    let (shot, navigated) = tokio::join!(
        run(
            &lab,
            AgentRequest::Screenshot {
                tab: Some(tab.clone())
            }
        ),
        run(
            &lab,
            AgentRequest::Navigate {
                tab: Some(tab.clone()),
                url: format!("{}{LAB}", lab.site),
                wait_for: None,
            }
        ),
    );
    navigated.unwrap();
    let png = STANDARD
        .decode(shot.unwrap()["png"].as_str().unwrap())
        .unwrap();
    assert!(png.starts_with(PNG_MAGIC));
}

/// Kills the browser process started on `profile`, the way a crash would.
fn kill_browser(profile: &Path) {
    let pid = browser_process(profile).expect("no browser process on this profile");
    assert!(
        Command::new("kill")
            .args(["-KILL", &pid])
            .status()
            .unwrap()
            .success()
    );
}

/// The id of the browser process this test started on `profile`.
fn browser_process(profile: &Path) -> Option<String> {
    let flag = format!("--user-data-dir={}", profile.display());
    let ours = std::process::id().to_string();
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|process| {
            let stat = fs::read_to_string(process.join("stat")).unwrap_or_default();
            let parent = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1));
            let command = fs::read(process.join("cmdline")).unwrap_or_default();
            parent == Some(ours.as_str())
                && command
                    .split(|byte| *byte == 0)
                    .any(|argument| argument == flag.as_bytes())
        })
        .and_then(|process| process.file_name()?.to_str().map(str::to_owned))
}

/// A full snapshot one DOM viewer received.
struct Snapshot {
    doc: String,
    generation: u32,
    node: Value,
}

impl Snapshot {
    /// The node of the element whose `id` attribute is `element`.
    fn node_of(&self, element: &str) -> u32 {
        find_node(&self.node, &|node: &Value| {
            node["attributes"]["id"] == element
        })
        .unwrap_or_else(|| panic!("no #{element} in the copy"))
    }

    fn target(&self, element: &str) -> DomTarget {
        DomTarget {
            doc: self.doc.clone(),
            generation: self.generation,
            node: self.node_of(element),
            fx: 0.5,
            fy: 0.5,
        }
    }

    /// The attribute `name` of element `element`.
    fn attribute(&self, element: &str, name: &str) -> String {
        let id = self.node_of(element);
        let node = find(&self.node, &|node: &Value| node["id"] == id).unwrap();
        node["attributes"][name]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

fn find<'a>(node: &'a Value, test: &impl Fn(&Value) -> bool) -> Option<&'a Value> {
    if test(node) {
        return Some(node);
    }
    node["childNodes"]
        .as_array()?
        .iter()
        .find_map(|child| find(child, test))
}

fn find_node(node: &Value, test: &impl Fn(&Value) -> bool) -> Option<u32> {
    find(node, test)
        .and_then(|found| found["id"].as_u64())
        .and_then(|id| u32::try_from(id).ok())
}

/// One DOM viewer driven the way its socket would, with every message kept until a test asks.
struct DomViewer {
    input: mpsc::Sender<ClientMessage>,
    output: mpsc::UnboundedReceiver<Outgoing>,
    backlog: Vec<ServerMessage>,
    seq: u64,
}

impl DomViewer {
    fn start(lab: &Lab) -> Self {
        let (input, incoming) = mpsc::channel(INPUT_QUEUE);
        let (out, output) = mpsc::unbounded_channel();
        tokio::spawn(dom::run(
            Arc::clone(&lab.supervisor),
            lab.view(),
            incoming,
            out,
            RESOURCES.to_owned(),
        ));
        Self {
            input,
            output,
            backlog: Vec::new(),
            seq: 0,
        }
    }

    async fn open(lab: &Lab, tab: &str) -> Self {
        let viewer = Self::start(lab);
        viewer
            .send(ClientMessage::Attach {
                id: Some(tab.to_owned()),
            })
            .await;
        viewer
    }

    async fn send(&self, message: ClientMessage) {
        self.input.send(message).await.unwrap();
    }

    /// The first message, kept or new, that `pick` takes.
    async fn until<T>(&mut self, pick: impl Fn(&ServerMessage) -> Option<T>) -> T {
        if let Some(at) = self
            .backlog
            .iter()
            .position(|message| pick(message).is_some())
        {
            return pick(&self.backlog.remove(at)).unwrap();
        }
        let found = time::timeout(DEADLINE, async {
            loop {
                let Outgoing::Text(text) = self.output.recv().await.expect(VIEWER_ENDED) else {
                    continue;
                };
                let message: ServerMessage = serde_json::from_str(&text).unwrap();
                match pick(&message) {
                    Some(found) => return found,
                    None => self.backlog.push(message),
                }
            }
        })
        .await;
        found.unwrap_or_else(|_| panic!("{NO_MESSAGE}, only {:?}", self.backlog))
    }

    async fn capability(&mut self) -> String {
        self.until(|message| match message {
            ServerMessage::DomSession { capability } => Some(capability.clone()),
            _ => None,
        })
        .await
    }

    async fn snapshot(&mut self) -> Snapshot {
        self.until(|message| match message {
            ServerMessage::DomBatch {
                doc,
                generation,
                events,
            } => events
                .iter()
                .find(|event| event["type"] == FULL_SNAPSHOT)
                .map(|event| Snapshot {
                    doc: doc.clone(),
                    generation: *generation,
                    node: event["data"]["node"].clone(),
                }),
            _ => None,
        })
        .await
    }

    /// Waits for a batch whose events hold `text`.
    async fn batch_with(&mut self, text: &str) {
        self.until(|message| match message {
            ServerMessage::DomBatch { events, .. } => serde_json::to_string(events)
                .unwrap()
                .contains(text)
                .then_some(()),
            _ => None,
        })
        .await;
    }

    async fn input(&mut self, input: DomInputKind) -> Option<DomInputError> {
        self.seq += 1;
        let seq = self.seq;
        self.send(ClientMessage::DomInput { seq, input }).await;
        self.until(|message| match message {
            ServerMessage::DomInputResult {
                seq: answered,
                error,
            } if *answered == seq => Some(*error),
            _ => None,
        })
        .await
    }

    /// The next region frame of document `doc`.
    async fn region(&mut self, doc: &str) -> (RegionHeader, Vec<u8>) {
        time::timeout(DEADLINE, async {
            loop {
                match self.output.recv().await.expect(VIEWER_ENDED) {
                    Outgoing::Frame(bytes) => {
                        let (header, jpeg) = decode_frame::<RegionHeader>(&bytes).unwrap();
                        if header.doc == doc {
                            return (header, jpeg.to_vec());
                        }
                    }
                    Outgoing::Text(text) => self.backlog.push(serde_json::from_str(&text).unwrap()),
                }
            }
        })
        .await
        .expect(NO_MESSAGE)
    }

    /// The docs of every batch received and not yet taken.
    fn docs(&self) -> Vec<String> {
        self.backlog
            .iter()
            .filter_map(|message| match message {
                ServerMessage::DomBatch { doc, .. } => Some(doc.clone()),
                _ => None,
            })
            .collect()
    }
}

async fn grab(viewer: &mut DomViewer, target: DomTarget) -> Value {
    viewer.send(ClientMessage::DomGrab { target }).await;
    viewer
        .until(|message| match message {
            ServerMessage::Grab { payload, error } => {
                Some(payload.clone().unwrap_or_else(|| panic!("{error:?}")))
            }
            _ => None,
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grab_names_where_an_element_comes_from_through_source_maps() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, ORIGIN).await;
    eventually(|| async {
        (evaluate(&lab, &tab, "!!document.getElementById('inline')").await == json!(true))
            .then_some(())
    })
    .await;
    let mut viewer = DomViewer::open(&lab, &tab).await;
    let copy = viewer.snapshot().await;

    let made = grab(&mut viewer, copy.target("made")).await;
    let origins = &made["origins"];
    let app = |line: u32| json!({ "file": "src/app.ts", "line": line, "column": 1 });
    let styles = |line: u32| json!({ "file": "src/styles.scss", "line": line, "column": 1 });
    let page = |line: u32, column: u32| json!({ "file": "origin", "line": line, "column": column });
    assert_eq!(origins["created"], json!([app(11)]), "{made}");
    assert_eq!(origins["primary"], app(11));
    assert_eq!(
        origins["listeners"],
        json!([{ "event": "click", "at": app(14) }])
    );
    let mut rules = origins["rules"].as_array().unwrap().clone();
    rules.sort_by_key(Value::to_string);
    let mut expected = vec![
        json!({ "selector": "#made", "at": styles(4) }),
        json!({ "selector": "#made", "at": page(5, 8) }),
        json!({ "selector": "button#made", "at": page(5, 31) }),
    ];
    expected.sort_by_key(Value::to_string);
    assert_eq!(rules, expected, "{made}");
    assert_eq!(
        (
            &origins["snippet"]["start"],
            &origins["snippet"]["lines"][3]
        ),
        (&json!(8), &json!(CREATE_LINE))
    );
    assert!(made.get("signature").is_none());

    let parsed = grab(&mut viewer, copy.target("static")).await;
    let origins = &parsed["origins"];
    let document = json!({ "file": "origin", "line": 2, "column": 1 });
    assert_eq!(
        (
            &origins["created"],
            &origins["document"],
            &origins["primary"]
        ),
        (&json!([]), &document, &document),
        "{parsed}"
    );
    assert_eq!(origins["rules"][0]["at"], styles(3));
    assert_eq!(origins["snippet"]["lines"][1], STATIC_LINE);

    let evaled = grab(&mut viewer, copy.target("evaled")).await;
    assert_eq!(
        evaled["origins"]["primary"],
        json!({ "file": "src/evaled.js", "line": 1, "column": 1 }),
        "{evaled}"
    );

    let inline = grab(&mut viewer, copy.target("inline")).await;
    assert_eq!(
        inline["origins"]["primary"],
        json!({ "file": "src/inline.ts", "line": 1, "column": 1 }),
        "{inline}"
    );

    viewer
        .send(ClientMessage::Screenshot {
            area: ShotArea::Visible,
        })
        .await;
    let context = viewer
        .until(|message| match message {
            ServerMessage::Screenshot { context, .. } => Some(context.clone()),
            _ => None,
        })
        .await
        .expect("the screenshot listed no elements");
    let button = context["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["selector"] == "#made")
        .unwrap_or_else(|| panic!("no #made in {context}"));
    assert_eq!(button["source"], app(11));
}

async fn title_is(browser: &Browser, tab: &str, title: &str) {
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .iter()
            .any(|summary| summary.id == tab && summary.title == title)
            .then_some(())
    })
    .await;
}

fn mouse(target: &DomTarget, event: MouseEvent, buttons: u32) -> DomInputKind {
    DomInputKind::Mouse {
        target: target.clone(),
        event,
        button: MouseButton::Left,
        buttons,
        click_count: 1,
        modifiers: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dom_viewer_copies_a_page_without_its_scripts_and_aims_input_at_nodes() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, DOM).await;
    let browser = lab.supervisor.current().unwrap();
    browser.hand_back(&tab, None).unwrap();
    let mut viewer = DomViewer::open(&lab, &tab).await;

    let capability = viewer.capability().await;
    let copy = viewer.snapshot().await;
    let text = copy.node.to_string();
    let served = format!("{RESOURCES}/{capability}/");
    for page_only in PAGE_ONLY.into_iter().chain([lab.site.as_str()]) {
        assert!(
            !text.contains(page_only),
            "{page_only} reached the copy: {text}"
        );
    }
    assert!(text.contains(&served), "{text}");
    let image = copy.attribute("dot", "src");
    let number: u32 = image.strip_prefix(&served).unwrap().parse().unwrap();
    let proxy = lab.supervisor.capabilities().get(&capability).unwrap();
    let resource = proxy.fetch(number).await.unwrap();
    assert_eq!(
        (resource.content_type.as_str(), resource.body.as_slice()),
        (SVG, DOT_SVG.as_bytes())
    );
    assert_eq!(
        proxy.fetch(UNKNOWN_RESOURCE).await.err(),
        Some(ResourceError::Unknown)
    );

    let go = copy.target("go");
    assert_eq!(viewer.input(mouse(&go, MouseEvent::Pressed, 1)).await, None);
    assert_eq!(
        viewer.input(mouse(&go, MouseEvent::Released, 0)).await,
        None
    );
    title_is(&browser, &tab, CLICKED).await;
    viewer.batch_with(DONE).await;
    assert_eq!(browser.owner(&tab), Some(Owner::User));

    let typed = DomInputKind::Value {
        target: copy.target("name"),
        value: TYPED.to_owned(),
    };
    assert_eq!(viewer.input(typed).await, None);
    title_is(&browser, &tab, &format!("typed:{TYPED}")).await;

    viewer
        .send(ClientMessage::Resize {
            width: 800,
            height: 600,
            dpr: 1.0,
            mobile: true,
        })
        .await;
    let pad = copy.target("pad");
    let touch = |event, points| DomInputKind::Touch { event, points };
    let pressed = touch(
        TouchEvent::TouchStart,
        vec![DomTouchPoint { target: pad, id: 0 }],
    );
    assert_eq!(viewer.input(pressed).await, None);
    assert_eq!(
        viewer.input(touch(TouchEvent::TouchEnd, Vec::new())).await,
        None
    );
    title_is(&browser, &tab, TOUCHED).await;

    let focus = |target: DomTarget| DomInputKind::Focus { target };
    let elsewhere = |change: fn(&mut DomTarget)| {
        let mut target = copy.target("name");
        change(&mut target);
        focus(target)
    };
    for (input, error) in [
        (
            elsewhere(|target| target.doc = UNKNOWN_DOC.to_owned()),
            DomInputError::Document,
        ),
        (
            elsewhere(|target| target.generation += 1),
            DomInputError::Generation,
        ),
        (
            elsewhere(|target| target.node = UNKNOWN_NODE),
            DomInputError::Stale,
        ),
    ] {
        assert_eq!(viewer.input(input).await, Some(error));
    }

    viewer
        .send(ClientMessage::Navigate {
            url: format!("{}{SECOND}", lab.site),
        })
        .await;
    let navigated = viewer.snapshot().await;
    assert_ne!(navigated.doc, copy.doc);
    assert!(navigated.node.to_string().contains(SECOND_TEXT));

    drop(viewer);
    eventually(|| async {
        lab.supervisor
            .capabilities()
            .get(&capability)
            .is_none()
            .then_some(())
    })
    .await;
}

fn active_tab(message: &ServerMessage) -> Option<&TabSummary> {
    let ServerMessage::Tabs { tabs, active } = message else {
        return None;
    };
    tabs.iter().find(|tab| Some(&tab.id) == active.as_ref())
}

/// A page that alerts while it loads blocks its main thread until the dialog closes, and the
/// viewer must neither wait for it nor hide the dialog from the user.
#[test_case(ViewerKind::Screencast ; "screencast")]
#[test_case(ViewerKind::Dom ; "dom")]
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_shows_a_dialog_a_loading_page_opens(kind: ViewerKind) {
    let Some(lab) = lab() else { return };
    let (to_viewer, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, mut outgoing) = mpsc::unbounded_channel();
    let supervisor = Arc::clone(&lab.supervisor);
    match kind {
        ViewerKind::Screencast => tokio::spawn(viewer::run(supervisor, lab.view(), incoming, out)),
        ViewerKind::Dom => tokio::spawn(dom::run(
            supervisor,
            lab.view(),
            incoming,
            out,
            RESOURCES.to_owned(),
        )),
    };
    let mut next = async || match outgoing.recv().await.expect(VIEWER_ENDED) {
        Outgoing::Text(text) => Some(serde_json::from_str::<ServerMessage>(&text).unwrap()),
        Outgoing::Frame(_) => None,
    };
    while !matches!(next().await, Some(ServerMessage::Hello { .. })) {}
    to_viewer
        .send(ClientMessage::NewTab {
            url: Some(format!("{}{ALERT}", lab.site)),
            incognito: false,
        })
        .await
        .unwrap();

    let copy = |copied: &mut bool, message: &Option<ServerMessage>| {
        if let Some(ServerMessage::DomBatch { events, .. }) = message {
            *copied |= events.iter().any(|event| event["type"] == FULL_SNAPSHOT);
        }
    };
    let (mut viewport, mut dialog, mut copied) = (false, None, kind == ViewerKind::Screencast);
    let shown = time::timeout(DIALOG_WITHIN, async {
        while !viewport || dialog.is_none() {
            let message = next().await;
            copy(&mut copied, &message);
            match message {
                Some(ServerMessage::Viewport { .. }) => viewport = true,
                Some(message) => {
                    dialog = dialog
                        .take()
                        .or_else(|| active_tab(&message).and_then(|tab| tab.dialog.clone()));
                }
                None => {}
            }
        }
    })
    .await;
    assert!(
        shown.is_ok(),
        "viewport shown: {viewport}, dialog: {dialog:?}"
    );
    let dialog = dialog.unwrap();
    assert_eq!(dialog.message, ALERT_TEXT);

    to_viewer
        .send(ClientMessage::Dialog {
            id: dialog.id,
            accept: true,
            text: String::new(),
        })
        .await
        .unwrap();
    let mut loaded = false;
    let finished = time::timeout(DEADLINE, async {
        while !loaded || !copied {
            let message = next().await;
            copy(&mut copied, &message);
            loaded |= message.as_ref().and_then(active_tab).is_some_and(|tab| {
                tab.url.ends_with(ALERT) && !tab.loading && tab.dialog.is_none()
            });
        }
    })
    .await;
    assert!(finished.is_ok(), "loaded: {loaded}, copied: {copied}");
}

/// Tab lists published while the viewer opened its tab still lack it, and must not end the view.
#[tokio::test(flavor = "multi_thread")]
async fn a_dom_viewer_keeps_showing_the_tab_it_opened() {
    let Some(lab) = lab() else { return };
    let mut viewer = DomViewer::start(&lab);
    viewer
        .send(ClientMessage::NewTab {
            url: Some(format!("{}{DOM}", lab.site)),
            incognito: false,
        })
        .await;

    let copy = viewer.snapshot().await;
    viewer.send(ClientMessage::Ping { t: PING }).await;
    viewer
        .until(|message| matches!(message, ServerMessage::Pong { .. }).then_some(()))
        .await;

    assert!(
        !viewer
            .backlog
            .iter()
            .any(|message| matches!(message, ServerMessage::NeedSwitch { .. })),
        "{:?}",
        viewer.backlog
    );
    let focus = DomInputKind::Focus {
        target: copy.target("name"),
    };
    assert_eq!(viewer.input(focus).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_dom_viewers_of_one_tab_keep_their_own_recorders() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, DOM).await;
    lab.supervisor
        .current()
        .unwrap()
        .hand_back(&tab, None)
        .unwrap();
    let mut first = DomViewer::open(&lab, &tab).await;
    let mut second = DomViewer::open(&lab, &tab).await;
    let (first_capability, second_capability) =
        (first.capability().await, second.capability().await);
    let (first_copy, second_copy) = (first.snapshot().await, second.snapshot().await);

    for viewer in [&first, &second] {
        viewer.send(ClientMessage::DomSnapshot).await;
    }
    let (first_again, second_again) = (first.snapshot().await, second.snapshot().await);

    assert_ne!(first_capability, second_capability);
    assert_ne!(first_copy.doc, second_copy.doc);
    assert_eq!(
        (first_again.doc.as_str(), first_again.generation),
        (first_copy.doc.as_str(), first_copy.generation + 1)
    );
    assert_eq!(second_again.doc, second_copy.doc);
    assert!(first.docs().iter().all(|doc| *doc == first_copy.doc));
    assert!(second.docs().iter().all(|doc| *doc == second_copy.doc));
    let foreign = DomInputKind::Focus {
        target: second_again.target("name"),
    };
    assert_eq!(first.input(foreign).await, Some(DomInputError::Document));
}

/// Regions share the tab's capture queue, which a capture a navigation overtakes must not hold.
#[tokio::test(flavor = "multi_thread")]
async fn dom_regions_outlast_a_capture_a_navigation_overtakes() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, DOM).await;
    let browser = lab.supervisor.current().unwrap();
    let mut viewer = DomViewer::open(&lab, &tab).await;
    let copy = viewer.snapshot().await;
    let canvas = copy.node_of("paint");

    viewer
        .send(ClientMessage::DomRegions {
            nodes: vec![canvas],
        })
        .await;
    let (header, jpeg) = viewer.region(&copy.doc).await;
    assert_eq!(
        (
            header.node,
            header.doc.as_str(),
            (header.width, header.height)
        ),
        (canvas, copy.doc.as_str(), REGION_SIDE)
    );
    assert!(jpeg.starts_with(JPEG_MAGIC));

    let watcher = browser.attach(&tab).await.unwrap();
    let capture = tokio::spawn(watcher.capture(
        json!({ "format": "png", "clip": { "x": 0, "y": 0, "width": CLIP_SIDE, "height": CLIP_SIDE, "scale": 1 } }),
    ));
    browser
        .navigate(&tab, &format!("{}{DOM}", lab.site))
        .await
        .unwrap();
    viewer.send(ClientMessage::Ping { t: PING }).await;
    time::timeout(
        ANSWER_WITHIN,
        viewer.until(|message| matches!(message, ServerMessage::Pong { .. }).then_some(())),
    )
    .await
    .expect(DOM_VIEWER_STUCK);
    let reloaded = viewer.snapshot().await;
    assert_ne!(reloaded.doc, copy.doc);
    let canvas = reloaded.node_of("paint");
    viewer
        .send(ClientMessage::DomRegions {
            nodes: vec![canvas],
        })
        .await;
    let (header, _) = viewer.region(&reloaded.doc).await;
    assert_eq!(header.node, canvas);
    let _ = capture.await;
}

async fn render(lab: &Lab, page: &str, frame: Frame, svg: bool) -> RgbaImage {
    let shot = run(
        lab,
        AgentRequest::Render {
            page: page.to_owned(),
            frame,
            svg,
        },
    )
    .await
    .unwrap();
    let png = STANDARD.decode(shot["png"].as_str().unwrap()).unwrap();
    let image = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(
        (shot["width"].as_u64(), shot["height"].as_u64()),
        (Some(image.width().into()), Some(image.height().into()))
    );
    image
}

fn centre(image: &RgbaImage) -> [u8; 3] {
    let Rgba([red, green, blue, _]) = *image.get_pixel(image.width() / 2, image.height() / 2);
    [red, green, blue]
}

/// The page carries no policy of its own, so only the frame's response policy can block it.
#[tokio::test(flavor = "multi_thread")]
async fn a_render_runs_sandboxed_and_cannot_connect_in_a_tab_nobody_sees() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, SECOND).await;
    let browser = lab.supervisor.current().unwrap();
    let tab_ids = || -> Vec<String> {
        browser
            .summaries(PROJECT)
            .into_iter()
            .map(|tab| tab.id)
            .collect()
    };
    let tabs = tab_ids();
    let frame = Frame::new(
        Some(RENDER_SIDES.0),
        Some(RENDER_SIDES.1),
        false,
        Theme::Light,
    )
    .unwrap();

    let image = render(&lab, CONNECTING_PAGE, frame, false).await;

    assert_eq!(centre(&image), BLOCKED_COLOUR, "{RENDER_ESCAPED}");
    assert_eq!((image.width(), image.height()), RENDER_SIDES);
    assert_eq!(tab_ids(), tabs);
    assert_eq!(browser.active(PROJECT), Some(tab));

    let unframed = run(
        &lab,
        AgentRequest::Open {
            url: format!("data:text/html;base64,{}", STANDARD.encode(CONNECTING_PAGE)),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let unframed = unframed["tab"].as_str().unwrap();
    assert_eq!(evaluate(&lab, unframed, BLOCKED).await, false);
}

fn themed_page(height: u32) -> String {
    format!(
        r#"<!doctype html><body style="margin:0"><div style="height:{height}px"></div><script>addEventListener('message', event => {{ if (event.source === parent && event.data.type === 'caudra:theme') document.body.style.background = event.data.theme === 'dark' ? '#ff0' : '#00f' }})</script>"#
    )
}

#[test_case(Theme::Light, false, (RENDER_SIDES.0, RENDER_SIDES.1), LIGHT_COLOUR ; "light_viewport")]
#[test_case(Theme::Dark, false, (RENDER_SIDES.0, RENDER_SIDES.1), DARK_COLOUR ; "dark_viewport")]
#[test_case(Theme::Dark, true, (RENDER_SIDES.0, TALL_PAGE), DARK_COLOUR ; "dark_full_page")]
#[tokio::test(flavor = "multi_thread")]
async fn a_render_gets_the_theme_and_the_size_it_asked_for(
    theme: Theme,
    full_page: bool,
    sides: (u32, u32),
    colour: [u8; 3],
) {
    let Some(lab) = lab() else { return };
    let frame = Frame::new(Some(RENDER_SIDES.0), Some(RENDER_SIDES.1), full_page, theme).unwrap();

    let image = render(&lab, &themed_page(TALL_PAGE), frame, false).await;

    assert_eq!((image.width(), image.height()), sides);
    assert_eq!(centre(&image), colour);
}

#[test_case(Theme::Light, LIGHT_COLOUR ; "light")]
#[test_case(Theme::Dark, DARK_COLOUR ; "dark")]
#[tokio::test(flavor = "multi_thread")]
async fn a_native_svg_uses_the_colour_scheme_without_scripts_or_network(
    theme: Theme,
    colour: [u8; 3],
) {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let page = THEMED_SVG.replace(OTHER_SITE, &other.site);
    let frame = Frame::new(Some(RENDER_SIDES.0), Some(RENDER_SIDES.1), false, theme).unwrap();

    let image = render(&lab, &page, frame, true).await;

    assert_eq!(image.dimensions(), RENDER_SIDES);
    assert_eq!(centre(&image), colour);
    assert!(other.paths().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_page_render_stops_at_its_height_limit() {
    let Some(lab) = lab() else { return };
    let frame = Frame::new(Some(MIN_SIDE), Some(MIN_SIDE), true, Theme::Light).unwrap();

    let image = render(&lab, &themed_page(MAX_FULL_PAGE_HEIGHT + 1), frame, false).await;

    assert_eq!(image.height(), MAX_FULL_PAGE_HEIGHT);
}

/// The sites take connections and speak no TLS, so neither image ever draws.
#[tokio::test(flavor = "multi_thread")]
async fn a_render_lacks_only_what_the_agents_policy_blocks() {
    let Some(lab) = lab() else { return };
    let (blocked, allowed) = (Recorder::new(Vec::new()), Recorder::new(Vec::new()));
    let page = [(&blocked, PIXEL_PATH), (&allowed, DOT)]
        .map(|(site, path)| {
            let site = site.site.replace("http", "https");
            format!(r#"<img src="{site}{path}">"#)
        })
        .concat();
    let frame = Frame::new(None, None, false, Theme::Light).unwrap();
    lab.block(PIXEL_PATH);

    render(&lab, &page, frame, false).await;

    assert!(allowed.connections() > 0);
    assert_eq!(blocked.connections(), 0);
}

#[test_case(false, CONNECTED_COLOUR ; "without_a_policy")]
#[test_case(true, BLOCKED_COLOUR ; "under_the_agents_policy")]
#[tokio::test(flavor = "multi_thread")]
async fn only_a_render_without_a_policy_opens_webrtc(held: bool, colour: [u8; 3]) {
    let Some(lab) = lab() else { return };
    if held {
        lab.block(PIXEL_PATH);
    }
    let frame = Frame::new(None, None, false, Theme::Light).unwrap();

    let image = render(&lab, CALLING_PAGE, frame, false).await;

    assert_eq!(centre(&image), colour);
}

/// The engine of the lab site's own filter list, downloaded as a profile's would be.
async fn lab_filters(lab: &Lab) -> Arc<FilterEngine> {
    let lists = vec![FilterList::Url(
        Url::parse(&format!("{}{FILTER_LIST_PATH}", lab.site)).unwrap(),
    )];
    let root = lab.state.path().join(FILTERS);
    tokio::task::spawn_blocking(move || FilterLists::new(&root).engine(&lists))
        .await
        .unwrap()
        .expect("the lab's filter list never loaded")
}

/// Waits until `expression` evaluates to `expected` in tab `tab`.
async fn evaluates_to<T: Copy>(lab: &Lab, tab: &str, expression: &str, expected: T)
where
    Value: PartialEq<T>,
{
    eventually(|| async { (evaluate(lab, tab, expression).await == expected).then_some(()) }).await;
}

/// How many requests tab `tab` had blocked, once that is `expected`.
async fn blocked_reaches(lab: &Lab, tab: &str, expected: u64) {
    let browser = lab.supervisor.current().unwrap();
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .iter()
            .any(|summary| summary.id == tab && summary.blocked == expected)
            .then_some(())
    })
    .await;
}

#[test_case(false ; "default_tab")]
#[test_case(true ; "incognito_tab")]
#[tokio::test(flavor = "multi_thread")]
async fn filter_lists_block_ads_and_hide_them_but_never_the_page_itself(incognito: bool) {
    let Some(lab) = lab() else { return };
    lab.supervisor.set_filters(Some(lab_filters(&lab).await));

    let tab = match incognito {
        true => open_incognito(&lab, ADS).await,
        false => open(&lab, ADS).await,
    };

    assert_eq!(evaluate(&lab, &tab, BANNER_RAN).await, NOT_RAN);
    evaluates_to(&lab, &tab, AD_DISPLAY, HIDDEN_DISPLAY).await;
    assert_eq!(evaluate(&lab, &tab, STORY_DISPLAY).await, SHOWN_DISPLAY);
    blocked_reaches(&lab, &tab, BLOCKED_ADS).await;

    let browser = lab.supervisor.current().unwrap();
    let list = format!("{}{FILTER_LIST_PATH}", lab.site);
    let mut blocked: Vec<_> = browser
        .blocked_requests(&tab)
        .into_iter()
        .map(|request| (request.url, request.resource, request.reason))
        .collect();
    blocked.sort();
    assert_eq!(
        blocked,
        [
            (
                format!("{}{BANNER_PATH}", lab.site),
                "Script".to_owned(),
                format!("{list}: {BANNER_PATH}"),
            ),
            (
                format!("{}{PIXEL_PATH}", lab.site),
                "Image".to_owned(),
                format!("{list}: {PIXEL_PATH}"),
            ),
        ]
    );

    browser
        .navigate(&tab, &format!("{}{BANNER_PATH}", lab.site))
        .await
        .unwrap();
    evaluates_to(&lab, &tab, SHOWS_BANNER_SOURCE, true).await;
    blocked_reaches(&lab, &tab, 0).await;
    assert_eq!(browser.blocked_requests(&tab), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_binary_upload_goes_out_from_a_tab_whose_filters_block_ads() {
    let Some(lab) = lab() else { return };
    lab.supervisor.set_filters(Some(lab_filters(&lab).await));
    let tab = open(&lab, ADS).await;

    assert_eq!(evaluate(&lab, &tab, UPLOAD_BINARY).await, FETCHED);
    assert_eq!(evaluate(&lab, &tab, BANNER_RAN).await, NOT_RAN);
    blocked_reaches(&lab, &tab, BLOCKED_ADS).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filters_set_while_the_browser_runs_apply_to_the_next_page_and_go_as_they_are_dropped() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    lab.supervisor.set_filters(Some(lab_filters(&lab).await));
    eventually(|| async {
        browser
            .navigate(&tab, &format!("{}{ADS}", lab.site))
            .await
            .unwrap();
        (evaluate(&lab, &tab, BANNER_RAN).await == NOT_RAN).then_some(())
    })
    .await;

    lab.supervisor.set_filters(None);
    eventually(|| async {
        browser
            .navigate(&tab, &format!("{}{ADS}", lab.site))
            .await
            .unwrap();
        (evaluate(&lab, &tab, BANNER_RAN).await != NOT_RAN).then_some(())
    })
    .await;
    assert_eq!(evaluate(&lab, &tab, AD_DISPLAY).await, SHOWN_DISPLAY);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_holds_a_tab_until_the_agent_uses_it_without_one() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;

    lab.block(SECOND);
    assert_eq!(evaluate(&lab, &tab, FETCH_SECOND).await, FETCH_BLOCKED);
    blocked_reaches(&lab, &tab, 1).await;

    lab.hold_to(None);
    assert_eq!(evaluate(&lab, &tab, FETCH_SECOND).await, FETCHED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_rests_while_the_user_controls_the_tab() {
    let Some(lab) = lab() else { return };
    lab.block(SECOND);
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    take_over(&browser, &tab).await;
    let as_the_user = fetches(&browser, &tab).await;
    browser.hand_back(&tab, None).unwrap();

    assert_eq!(as_the_user, FETCHED);
    assert_eq!(fetches(&browser, &tab).await, FETCH_REFUSED);
}

fn navigating(tab: &str, url: &str) -> AgentRequest {
    AgentRequest::Navigate {
        tab: Some(tab.to_owned()),
        url: url.to_owned(),
        wait_for: None,
    }
}

#[test_case(SECOND ; "to_the_page")]
#[test_case(REDIRECT ; "to_a_redirect_there")]
#[tokio::test(flavor = "multi_thread")]
async fn a_navigation_a_policy_stops_says_why_and_leaves_the_agent_its_tab(path: &str) {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(REDIRECT, moved(SECOND)), (SECOND, html(SECOND_PAGE))]);
    let tab = open(&lab, LAB).await;
    let url = format!("{}{path}", site.site);
    lab.block(SECOND);

    let stopped = run(&lab, navigating(&tab, &url)).await;
    let left = run(&lab, navigating(&tab, &format!("{}{LAB}", lab.site))).await;

    assert_eq!(
        stopped,
        Err(BrowserError::Refused(format!(
            "could not open {url}: {AGENT_POLICY}"
        )))
    );
    assert!(left.is_ok(), "{left:?}");
    assert!(site.heads_for(SECOND).is_empty());
}

/// Interception sees nothing Chromium does ahead of a visit. Chromium loads the next page ahead
/// only while someone watches the one before it.
#[tokio::test(flavor = "multi_thread")]
async fn chromium_never_connects_to_a_site_ahead_of_a_visit_the_policy_blocks() {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let ahead = html(&AHEAD_PAGE.replace(OTHER_SITE, &other.site));
    let site = Recorder::new(vec![(AHEAD, ahead)]);
    lab.block(SECOND);
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let _watcher = browser.attach(&tab).await.unwrap();
    run(&lab, navigating(&tab, &format!("{}{AHEAD}", site.site)))
        .await
        .unwrap();
    site.asked_for(ASKED, 1).await;

    let visited = run(&lab, navigating(&tab, &format!("{}{SECOND}", other.site))).await;

    assert!(visited.is_err(), "{visited:?}");
    assert_eq!(other.connections(), 0, "{:?}", other.paths());
}

/// One the tab opened before the policy held it, or shows again without asking for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_the_policy_blocks_is_refused_until_the_agent_leaves_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, SECOND).await;
    let observing = || AgentRequest::Observe {
        tab: Some(tab.clone()),
        marks: false,
        crops: Vec::new(),
        run: None,
        origins: None,
    };
    let refused = Err(BrowserError::Refused(AGENT_POLICY.to_owned()));
    lab.block(SECOND);

    assert_eq!(run(&lab, observing()).await, refused);
    assert_eq!(run(&lab, evaluating(&tab)).await, refused);
    run(&lab, navigating(&tab, &format!("{}{LAB}", lab.site)))
        .await
        .unwrap();
    assert_eq!(evaluate(&lab, &tab, GO_BACK).await, true);

    eventually(|| async { (run(&lab, observing()).await == refused).then_some(()) }).await;
}

/// A page's service worker sends its requests where interception never sees them.
#[test_case(FETCH_SECOND_UNCACHED ; "in_the_page")]
#[test_case(OPEN_SECOND ; "in_a_popup")]
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_holds_a_page_its_service_worker_controls(asking: &str) {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![
        (LAB, html(LAB_PAGE)),
        (RELAY, javascript(RELAY_BODY)),
        (SECOND, html(SECOND_PAGE)),
    ]);
    let tab = open_url(&lab, format!("{}{LAB}", site.site)).await;
    assert_eq!(evaluate(&lab, &tab, CONTROLLED_BY_RELAY).await, true);
    assert_eq!(evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await, FETCHED);

    lab.block(SECOND);

    assert_eq!(evaluate(&lab, &tab, asking).await, FETCH_REFUSED);
    assert_eq!(site.heads_for(SECOND).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_worker_controls_a_page_the_policy_holds_only_once_the_user_loads_it() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(LAB, html(LAB_PAGE)), (RELAY, javascript(RELAY_BODY))]);
    let url = format!("{}{LAB}", site.site);
    let tab = open_url(&lab, url.clone()).await;
    assert_eq!(evaluate(&lab, &tab, CONTROLLED_BY_RELAY).await, true);
    let browser = lab.supervisor.current().unwrap();
    let controlled = async |expected| {
        (evaluate_attached(&browser, &tab, IS_CONTROLLED).await == expected).then_some(())
    };
    lab.block(SECOND);

    run(&lab, navigating(&tab, &url)).await.unwrap();
    eventually(|| controlled(false)).await;

    take_over(&browser, &tab).await;
    browser.navigate(&tab, &url).await.unwrap();
    eventually(|| controlled(true)).await;

    browser.hand_back(&tab, None).unwrap();
    run(&lab, navigating(&tab, &url)).await.unwrap();
    eventually(|| controlled(false)).await;
}

/// A popup asks for its page before the browser tells of the popup.
#[tokio::test(flavor = "multi_thread")]
async fn a_popup_never_asks_for_a_page_its_openers_policy_blocks() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(LAB, html(LAB_PAGE)), (SECOND, html(SECOND_PAGE))]);
    lab.block(SECOND);
    let opener = open_url(&lab, format!("{}{LAB}", site.site)).await;

    assert_eq!(evaluate(&lab, &opener, OPEN_SECOND).await, FETCH_BLOCKED);
    assert!(site.heads_for(SECOND).is_empty());
}

/// The opener uses the popup before the browser tells of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_opener_gets_no_further_through_a_popup_than_its_policy_lets_it() {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let site = Recorder::new(vec![(LAB, html(LAB_PAGE)), (SECOND, html(SECOND_PAGE))]);
    lab.block(SECOND);
    let opener = open_url(&lab, format!("{}{LAB}", site.site)).await;

    let started = evaluate(
        &lab,
        &opener,
        &THROUGH_A_POPUP.replace(CODE, &starting(&other)),
    )
    .await;

    assert_eq!(started, json!([]));
    assert_eq!(other.connections(), 0);
    assert!(site.heads_for(SECOND).is_empty());
    assert_eq!(site.heads_for(ASKED).len(), 1);
}

#[test_case(format!("'{ASKING}'") ; "loaded_from_the_site")]
#[test_case(format!("'{ASKING}', '', 'noopener'") ; "cut_off_from_its_opener")]
#[test_case(format!("URL.createObjectURL(new Blob([`{ASKING_PAGE}`], {{ type: '{HTML}' }}))") ; "written_by_its_opener")]
#[tokio::test(flavor = "multi_thread")]
async fn the_first_requests_of_a_popups_page_are_held_to_its_openers_policy(url: String) {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![
        (LAB, html(LAB_PAGE)),
        (ASKING, html(ASKING_PAGE)),
        (SECOND, html(SECOND_PAGE)),
    ]);
    lab.block(SECOND);
    let opener = open_url(&lab, format!("{}{LAB}", site.site)).await;

    evaluate(&lab, &opener, &format!("window.open({url}), true")).await;

    site.asked_for(ASKED, 1).await;
    assert!(site.heads_for(SECOND).is_empty());
}

/// Chromium lets a page's paused requests go as the session that paused them ends with the page.
#[test_case(None ; "a_tab_that_closes")]
#[test_case(Some(PARTING_POPUP.to_owned()) ; "a_popup_its_opener_closes")]
#[test_case(Some(PARTING_FRAME.replace(THEN, "frame.remove()")) ; "a_frame_of_another_site_that_goes")]
#[test_case(Some(PARTING_FRAME.replace(THEN, "frame.src = 'about:blank'")) ; "a_frame_of_another_site_sent_elsewhere")]
#[tokio::test(flavor = "multi_thread")]
async fn what_a_page_asks_for_as_it_leaves_is_held_to_the_policy(leaving: Option<String>) {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let site = Recorder::new(vec![
        (LAB, html(LAB_PAGE)),
        (
            PARTING,
            html(&PARTING_PAGE.replace(OTHER_SITE, &other.site)),
        ),
        (REDIRECT, moved(&format!("{}/redirected", other.site))),
    ]);
    let refused = Arc::new(Mutex::new(BTreeSet::new()));
    let (refusing, blocked) = (Arc::clone(&refused), other.site.clone());
    lab.hold_to(Some(Arc::new(move |request: &Paused<'_>| {
        match request.url.strip_prefix(&blocked) {
            Some(path) => {
                refusing.lock().unwrap().insert(path.to_owned());
                Verdict::Block(AGENT_POLICY.into())
            }
            None => Verdict::Allow,
        }
    })));

    match leaving {
        Some(leaving) => {
            let tab = open_url(&lab, format!("{}{LAB}", site.site)).await;
            evaluate(&lab, &tab, &leaving).await;
        }
        None => {
            let tab = open_url(&lab, format!("{}{PARTING}", site.site)).await;
            let browser = lab.supervisor.current().unwrap();
            browser.close_tab(&tab).await.unwrap();
        }
    }

    let paths = BTreeSet::from(PARTING_PATHS.map(str::to_owned));
    eventually(|| async { (*refused.lock().unwrap() == paths).then_some(()) }).await;
    let reached = other.paths();
    assert!(
        PARTING_PATHS
            .iter()
            .all(|path| !reached.iter().any(|asked| asked == path)),
        "{reached:?}"
    );
}

/// Chromium loads a page without an opener whatever holds it. The popup opened after it asks last.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_without_an_opener_asks_for_nothing_once_a_policy_holds_a_tab() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(LAB, html(LAB_PAGE)), (SECOND, html(SECOND_PAGE))]);
    lab.block(SECOND);
    let tab = open_url(&lab, format!("{}{LAB}", site.site)).await;

    evaluate(&lab, &tab, CTRL_CLICK_SECOND).await;
    evaluate(&lab, &tab, &format!("window.open('{ASKED}'), true")).await;

    site.asked_for(ASKED, 1).await;
    assert!(site.heads_for(SECOND).is_empty());
    let browser = lab.supervisor.current().unwrap();
    assert_eq!(browser.summaries(PROJECT).len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_reopened_after_a_crash_is_held_to_its_policy_before_it_loads() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![
        (ASKING, html(ASKING_PAGE)),
        (SECOND, html(SECOND_PAGE)),
    ]);
    lab.block(SECOND);
    open_url(&lab, format!("{}{ASKING}", site.site)).await;
    site.asked_for(ASKED, 1).await;

    kill_browser(&lab.profile);

    site.asked_for(ASKED, 2).await;
    assert!(site.heads_for(SECOND).is_empty());
}

/// A source map loads where interception never sees it.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_map_the_policy_blocks_is_not_loaded() {
    let Some(lab) = lab() else { return };
    lab.block(ORIGIN_SCRIPT_MAP_PATH);
    let tab = open(&lab, ORIGIN).await;
    let mut viewer = DomViewer::open(&lab, &tab).await;
    let copy = viewer.snapshot().await;

    let made = grab(&mut viewer, copy.target("made")).await;

    let created = &made["origins"]["created"][0]["file"];
    assert_eq!(created, &ORIGIN_SCRIPT_PATH[1..], "{made}");
}

/// The page's own load time with nothing intercepted, with every request paused for a policy
/// that lets it go on, and with EasyList and EasyPrivacy, which it downloads, and what one
/// decision of theirs takes. Run it by hand: `cargo nextest run -p caudra-browser --run-ignored
/// only -E 'test(filtering_overhead)' --no-capture`.
#[ignore = "downloads EasyList and EasyPrivacy, and only prints what it measures"]
#[tokio::test(flavor = "multi_thread")]
async fn filtering_overhead_on_a_heavy_page() {
    let Some(lab) = lab() else { return };
    let root = lab.state.path().join(FILTERS);
    let started = Instant::now();
    let engine = tokio::task::spawn_blocking(move || {
        FilterLists::new(&root).engine(&[FilterList::EasyList, FilterList::EasyPrivacy])
    })
    .await
    .unwrap()
    .unwrap();
    eprintln!(
        "EasyList and EasyPrivacy downloaded and compiled in {:?}",
        started.elapsed()
    );
    let page = format!("{}{HEAVY}", lab.site);
    let asset = format!("{}{HEAVY_ASSET_PREFIX}1.js", lab.site);
    let request = Paused {
        url: &asset,
        method: "GET",
        resource: "Script",
        page: &page,
        navigation: false,
    };
    let started = Instant::now();
    for _ in 0..OVERHEAD_DECISIONS {
        assert_eq!(engine.decide(&request), Verdict::Allow);
    }
    eprintln!("one decision: {:?}", started.elapsed() / OVERHEAD_DECISIONS);
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let allow_all: Arc<dyn RequestPolicy> = Arc::new(|_: &Paused<'_>| Verdict::Allow);
    let mut millis: [Vec<f64>; 3] = Default::default();
    for _ in 0..OVERHEAD_RUNS {
        for (setup, took) in millis.iter_mut().enumerate() {
            let (policy, filters) = match setup {
                0 => (None, None),
                1 => (Some(Arc::clone(&allow_all)), None),
                _ => (None, Some(Arc::clone(&engine))),
            };
            lab.hold_to(policy);
            run(&lab, evaluating(&tab)).await.unwrap();
            lab.supervisor.set_filters(filters);
            time::sleep(SLACK).await;
            browser.navigate(&tab, &page).await.unwrap();
            took.push(
                eventually(|| async {
                    evaluate(&lab, &tab, LOAD_MILLIS)
                        .await
                        .as_f64()
                        .filter(|took| *took > 0.0)
                })
                .await,
            );
        }
    }
    let [unfiltered, paused, filtered] = millis.map(|mut took| {
        took.sort_by(f64::total_cmp);
        took[OVERHEAD_RUNS / 2]
    });
    eprintln!(
        "{HEAVY_ASSETS} subresources, median of {OVERHEAD_RUNS} loads: {unfiltered:.1} ms not intercepted, {paused:.1} ms paused and let go on, {filtered:.1} ms filtered"
    );
}

/// A loopback site that keeps the head of every request it gets, and answers each path `routes`
/// names with its raw response and any other with a 404.
struct Recorder {
    site: String,
    heads: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
}

impl Recorder {
    fn new(routes: Vec<(&'static str, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        let heads = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let (kept, routes) = (Arc::clone(&heads), Arc::new(routes));
        let counted = Arc::clone(&connections);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let (kept, routes) = (Arc::clone(&kept), Arc::clone(&routes));
                thread::spawn(move || {
                    let mut head = String::new();
                    let mut reader = BufReader::new(&stream);
                    while reader.read_line(&mut head).is_ok_and(|read| read > 2) {}
                    let Some(path) = head.split_whitespace().nth(1) else {
                        return;
                    };
                    let answer = routes
                        .iter()
                        .find(|(route, _)| *route == path)
                        .map_or(NOT_FOUND, |(_, answer)| answer.as_str())
                        .to_owned();
                    kept.lock().unwrap().push(head);
                    let _ = stream.write_all(answer.as_bytes());
                });
            }
        });
        Self {
            site,
            heads,
            connections,
        }
    }

    /// How many connections reached the site, whether or not they sent a request.
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn paths(&self) -> Vec<String> {
        let heads = self.heads.lock().unwrap();
        heads
            .iter()
            .filter_map(|head| head.split_whitespace().nth(1).map(str::to_owned))
            .collect()
    }

    /// The heads of the requests for `path`.
    fn heads_for(&self, path: &str) -> Vec<String> {
        let heads = self.heads.lock().unwrap();
        heads
            .iter()
            .filter(|head| head.split_whitespace().nth(1) == Some(path))
            .cloned()
            .collect()
    }

    /// Waits until the site got `times` requests for `path`.
    async fn asked_for(&self, path: &str, times: usize) {
        eventually(|| async { (self.heads_for(path).len() == times).then_some(()) }).await;
    }

    /// The rule a `[web]` entry for this site's host and port makes.
    fn listed(&self) -> PrivateHost {
        let url = Url::parse(&self.site).unwrap();
        PrivateHost::new(url.host().unwrap().to_owned(), url.port().unwrap())
    }
}

fn html(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {HTML}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Every file below `root`.
fn files_under(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_under(&entry.path()),
            _ => vec![entry.path()],
        })
        .collect()
}

fn javascript(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {JAVASCRIPT}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn moved(to: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// The public internet and the `sites` a `[web]` table lists.
fn admitting(sites: &[&Recorder]) -> NetworkRules {
    NetworkRules {
        policy: UrlPolicy::PublicInternet,
        allowlist: PrivateAllowlist::new(
            sites.iter().map(|site| site.listed()).collect(),
            Vec::new(),
        ),
    }
}

fn prerender_call(url: String, rules: NetworkRules) -> AgentRequest {
    AgentRequest::Prerender {
        url,
        rules,
        timeout_ms: u64::try_from(MAX_PRERENDER.as_millis()).unwrap(),
    }
}

async fn prerender(lab: &Lab, url: String, rules: NetworkRules) -> Result<PageHtml, BrowserError> {
    let page = run(lab, prerender_call(url, rules)).await?;
    Ok(serde_json::from_value(page).unwrap())
}

/// Renders `webfetch`'s pages in the lab's browser, as the server renders them for a session.
struct LabRenderer(Arc<Supervisor>);

#[async_trait]
impl PageRenderer for LabRenderer {
    async fn render(&self, request: RenderRequest) -> Result<RenderedPage, RenderError> {
        let rules = NetworkRules {
            policy: request.policy,
            allowlist: PrivateAllowlist::clone(&request.allowlist),
        };
        let page = agent::run(
            &self.0,
            PROJECT,
            None,
            prerender_call(request.url.to_string(), rules),
        )
        .await
        .map_err(|error| RenderError(error.to_string()))?;
        let page: PageHtml = serde_json::from_value(page).unwrap();
        Ok(RenderedPage {
            url: Url::parse(&page.url).unwrap(),
            html: page.html,
            truncated: page.truncated,
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn webfetch_reads_what_a_pages_script_writes_in_a_context_nobody_sees() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(SCRIPTED, html(SCRIPTED_PAGE))]);
    let allowlist = SharedAllowlist::default();
    allowlist.replace(admitting(&[&site]).allowlist);
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        WebToolDependencies::production().with_private_allowlist(allowlist),
    );
    let prepared = group
        .prepare_webfetch(WebfetchInput {
            url: format!("{}{SCRIPTED}", site.site),
            format: WebfetchFormat::Markdown,
            pdf_mode: WebfetchPdfMode::Extract,
            timeout: None,
        })
        .unwrap()
        .with_page_renderer(Arc::new(LabRenderer(Arc::clone(&lab.supervisor))));

    let fetched = group
        .execute_webfetch(prepared, CancellationToken::new())
        .await
        .unwrap()
        .output;

    let browser = lab.supervisor.current().unwrap();
    assert_eq!(fetched.rendered, Some(true));
    assert!(fetched.output.contains(SCRIPTED_TEXT), "{}", fetched.output);
    assert!(browser.summaries(PROJECT).is_empty());
    eventually(|| async {
        browser
            .browser_contexts()
            .await
            .unwrap()
            .is_empty()
            .then_some(())
    })
    .await;
}

#[test_case(true ; "to_a_listed_port")]
#[test_case(false ; "to_an_unlisted_port")]
#[tokio::test(flavor = "multi_thread")]
async fn a_prerender_follows_a_redirect_only_where_the_rules_let_it(listed: bool) {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(vec![(SECOND, html(SECOND_PAGE))]);
    let site = Recorder::new(vec![(REDIRECT, moved(&format!("{}{SECOND}", other.site)))]);
    let rules = match listed {
        true => admitting(&[&site, &other]),
        false => admitting(&[&site]),
    };

    let page = prerender(&lab, format!("{}{REDIRECT}", site.site), rules).await;

    let reached = other.paths();
    assert_eq!(page.is_ok(), listed, "{page:?}");
    assert_eq!(
        reached.iter().any(|path| path == SECOND),
        listed,
        "{reached:?}"
    );
    assert_eq!(reached.is_empty(), !listed, "{reached:?}");
}

/// Renders and prerenders answer requests in sessions of their own, which the profile's filters
/// never see: a render's page still draws, and a prerendered page loads what the lists block.
#[tokio::test(flavor = "multi_thread")]
async fn renders_and_prerenders_run_outside_the_profiles_filters() {
    let Some(lab) = lab() else { return };
    lab.supervisor.set_filters(Some(lab_filters(&lab).await));
    let site = Recorder::new(vec![
        (ADS, html(ADS_PAGE)),
        (BANNER_PATH, html(BANNER_SCRIPT)),
    ]);
    let frame = Frame::new(
        Some(RENDER_SIDES.0),
        Some(RENDER_SIDES.1),
        false,
        Theme::Light,
    )
    .unwrap();

    let image = render(&lab, &themed_page(TALL_PAGE), frame, false).await;
    let page = prerender(&lab, format!("{}{ADS}", site.site), admitting(&[&site])).await;

    assert_eq!(centre(&image), LIGHT_COLOUR);
    assert!(page.is_ok(), "{page:?}");
    let reached = site.paths();
    assert!(
        reached.iter().any(|path| path == BANNER_PATH),
        "{reached:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prerendered_page_loads_nothing_the_callers_policy_blocks() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![
        (ASKING, html(ASKING_PAGE)),
        (SECOND, html(SECOND_PAGE)),
        (REDIRECT, moved(SECOND)),
    ]);
    let loading = |path| prerender(&lab, format!("{}{path}", site.site), admitting(&[&site]));
    lab.block(SECOND);

    let page = loading(ASKING).await;
    let redirected = loading(REDIRECT).await;

    assert!(page.is_ok(), "{page:?}");
    assert!(!site.heads_for(ASKED).is_empty());
    assert!(redirected.is_err(), "{redirected:?}");
    assert!(site.heads_for(SECOND).is_empty());
}

#[test_case(true, REACHED ; "a_listed_port")]
#[test_case(false, FETCH_BLOCKED ; "an_unlisted_port")]
#[tokio::test(flavor = "multi_thread")]
async fn a_prerendered_page_reaches_another_port_only_where_the_rules_let_it(
    listed: bool,
    title: &str,
) {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let page = REACHING_PAGE.replace(OTHER_SITE, &other.site);
    let site = Recorder::new(vec![(REACHING, html(&page))]);
    let rules = match listed {
        true => admitting(&[&site, &other]),
        false => admitting(&[&site]),
    };

    let page = prerender(&lab, format!("{}{REACHING}", site.site), rules)
        .await
        .unwrap();

    let reached = other.paths();
    assert_eq!(page.title, title);
    assert_eq!(
        reached.iter().any(|path| path == FETCH_PATH),
        listed,
        "{reached:?}"
    );
    assert_eq!(reached.is_empty(), !listed, "{reached:?}");
    assert!(
        !reached.iter().any(|path| path == SOCKET_PATH),
        "{reached:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prerender_sends_none_of_the_profiles_cookies() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![(LAB, html(LAB_PAGE)), (SCRIPTED, html(SCRIPTED_PAGE))]);
    let open_lab = || {
        run(
            &lab,
            AgentRequest::Open {
                url: format!("{}{LAB}", site.site),
                profile: None,
                incognito: false,
                name: None,
                wait_for: None,
            },
        )
    };
    let tab = open_lab().await.unwrap()["tab"]
        .as_str()
        .unwrap()
        .to_owned();
    evaluate(&lab, &tab, SET_COOKIE).await;
    open_lab().await.unwrap();

    prerender(
        &lab,
        format!("{}{SCRIPTED}", site.site),
        admitting(&[&site]),
    )
    .await
    .unwrap();

    let with_cookie = |head: &String| {
        head.to_ascii_lowercase()
            .lines()
            .any(|line| line.starts_with(COOKIE_HEADER) && line.contains(COOKIE))
    };
    let (profile, prerendered) = (site.heads_for(LAB), site.heads_for(SCRIPTED));
    assert!(profile.iter().any(with_cookie), "{profile:?}");
    assert!(!prerendered.is_empty());
    assert!(!prerendered.iter().any(with_cookie), "{prerendered:?}");
}

/// What request interception never sees still goes through the prerender's proxy, which dials
/// nothing the rules refuse: the other site sees no connection at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_prerendered_pages_workers_and_preconnects_never_reach_an_unlisted_port() {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let site = Recorder::new(vec![
        (
            ESCAPING,
            html(&ESCAPING_PAGE.replace(OTHER_SITE, &other.site)),
        ),
        (
            WORKER_PATH,
            javascript(&WORKER_SOURCE.replace(OTHER_SITE, &other.site)),
        ),
    ]);

    let page = prerender(
        &lab,
        format!("{}{ESCAPING}", site.site),
        admitting(&[&site]),
    )
    .await;

    assert!(page.is_ok(), "{page:?}");
    assert!(
        site.paths().iter().any(|path| path == WORKER_PATH),
        "{:?}",
        site.paths()
    );
    assert_eq!(other.connections(), 0, "{:?}", other.paths());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prerendered_page_downloads_nothing() {
    let Some(lab) = lab() else { return };
    let site = Recorder::new(vec![
        (DOWNLOADING, html(DOWNLOADING_PAGE)),
        (ATTACHMENT_PATH, ATTACHMENT.to_owned()),
    ]);

    let page = prerender(
        &lab,
        format!("{}{DOWNLOADING}", site.site),
        admitting(&[&site]),
    )
    .await;

    assert!(page.is_ok(), "{page:?}");
    assert!(
        site.paths().iter().any(|path| path == ATTACHMENT_PATH),
        "{:?}",
        site.paths()
    );
    let browser = lab.supervisor.current().unwrap();
    assert!(browser.downloads(PROJECT).is_empty());
    let files = files_under(lab.state.path());
    assert!(
        !files.iter().any(|file| file.ends_with(DOWNLOADED_NAME)),
        "{files:?}"
    );
}

/// Extensions that load the fixture extension, and the switch that empties them.
fn fixture_extension(loaded: bool) -> (ProfileCheck, Arc<Mutex<Vec<PathBuf>>>) {
    let extensions = Arc::new(Mutex::new(match loaded {
        true => vec![PathBuf::from(EXTENSION)],
        false => Vec::new(),
    }));
    let read = Arc::clone(&extensions);
    (
        Arc::new(move || Ok(Some(read.lock().unwrap().clone()))),
        extensions,
    )
}

/// Waits for the next message `supervisor` publishes that `wanted` matches.
async fn published(
    events: &mut broadcast::Receiver<Arc<ServerMessage>>,
    wanted: impl Fn(&ServerMessage) -> bool,
) -> Arc<ServerMessage> {
    time::timeout(DEADLINE, async {
        loop {
            let message = events.recv().await.unwrap();
            if wanted(&message) {
                return message;
            }
        }
    })
    .await
    .expect("the message never came")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_extension_marks_default_tabs_never_incognito_ones_and_loads_again_after_a_crash() {
    let (extensions, _) = fixture_extension(true);
    let Some(lab) = lab_loading(extensions, WebUserAgent::Auto) else {
        return;
    };

    let default = open(&lab, LAB).await;
    let incognito = open_incognito(&lab, LAB).await;

    evaluates_to(&lab, &default, EXTENSION_MARK, MARKED).await;
    evaluates_to(&lab, &incognito, LOADED, COMPLETE).await;
    assert_eq!(evaluate(&lab, &incognito, EXTENSION_MARK).await, UNMARKED);

    let mut events = lab.supervisor.subscribe();
    kill_browser(&lab.profile);
    published(&mut events, |message| {
        matches!(message, ServerMessage::Restarted { .. })
    })
    .await;
    let reopened = open(&lab, SECOND).await;
    evaluates_to(&lab, &reopened, EXTENSION_MARK, MARKED).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_loads_the_extensions_as_they_are_now_with_the_tabs_reopened() {
    let (extensions, switch) = fixture_extension(false);
    let Some(lab) = lab_loading(extensions, WebUserAgent::Auto) else {
        return;
    };
    let tab = open(&lab, LAB).await;
    evaluates_to(&lab, &tab, LOADED, COMPLETE).await;
    assert_eq!(evaluate(&lab, &tab, EXTENSION_MARK).await, UNMARKED);
    let before = lab.supervisor.current().unwrap();
    let mut events = lab.supervisor.subscribe();

    *switch.lock().unwrap() = vec![PathBuf::from(EXTENSION)];
    lab.supervisor.restart().await;

    let restarted = published(&mut events, |message| {
        matches!(message, ServerMessage::Restarted { .. })
    })
    .await;
    assert!(
        matches!(&*restarted, ServerMessage::Restarted { reason } if reason == RELOADED),
        "{restarted:?}"
    );
    assert!(before.is_closed());
    let browser = lab.supervisor.current().unwrap();
    let lab_url = format!("{}{LAB}", lab.site);
    let reopened = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.url == lab_url)
            .map(|summary| summary.id)
    })
    .await;
    evaluates_to(&lab, &reopened, EXTENSION_MARK, MARKED).await;
}

/// Playwright's newest headless shell, `None` with the reason printed when there is none.
fn headless_shell() -> Option<Found> {
    let root = env::home_dir()?.join(PLAYWRIGHT_SHELLS);
    let found = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(SHELL_PREFIX)
        })
        .map(|entry| entry.path().join(SHELL_LAYOUT))
        .filter(|path| path.is_file())
        .max();
    if found.is_none() {
        eprintln!("skipped: no chrome-headless-shell in Playwright's cache");
    }
    found.map(|path| Found {
        path,
        source: Source::PlaywrightCache,
        flavor: Flavor::HeadlessShell,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_headless_shell_refuses_to_start_a_profile_with_extensions() {
    let Some(shell) = headless_shell() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let (extensions, _) = fixture_extension(true);
    let supervisor =
        supervisor_loading(shell, state.path(), PROFILE, extensions, WebUserAgent::Auto);

    let refused = supervisor.browser().await.map(drop).unwrap_err();

    assert!(
        matches!(&refused, BrowserError::Refused(reason) if reason.starts_with(HEADLESS_SHELL)),
        "{refused}"
    );
    assert!(supervisor.current().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_with_a_policy_opens_nothing_in_the_headless_shell() {
    let state = TempDir::new().unwrap();
    let shell = Found {
        path: state.path().join(SHELL_LAYOUT),
        source: Source::Config,
        flavor: Flavor::HeadlessShell,
    };
    let supervisor = supervisor(shell, state.path(), PROFILE);
    let opening = |policy: Option<Arc<dyn RequestPolicy>>| {
        let session = Some(SESSION);
        let request = AgentRequest::Open {
            url: BLANK.to_owned(),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        };
        agent::run(&supervisor, PROJECT, Caller { session, policy }, request)
    };

    let limited = opening(Some(Arc::new(|_: &Paused<'_>| Verdict::Allow))).await;
    let free = opening(None).await;

    let refused = Err(BrowserError::Refused(SHELL_PASSES_LIMITS.to_owned()));
    assert_eq!(limited, refused);
    assert_ne!(free, refused);
}

const AGENT_PATH: &str = "/agent";
const AGENT_WORKER_PATH: &str = "/agent-worker.js";
const AGENT_SERVICE_WORKER_PATH: &str = "/agent-service-worker.js";
const AGENT_PAGE: &str = "<!doctype html><title>Agent</title>";
const WORKER_REPORT: &str = "postMessage(navigator.userAgent)";
const SERVICE_WORKER_REPORT: &str =
    "onmessage = message => message.source.postMessage(navigator.userAgent)";
const PAGE_AGENT: &str = "navigator.userAgent";
const PAGE_BRANDS: &str = "navigator.userAgentData.brands.map(brand => brand.brand).join()";
const WORKER_AGENT: &str = "new Promise(done => { new Worker('/agent-worker.js').onmessage = message => done(message.data) })";
const SERVICE_WORKER_AGENT: &str = "navigator.serviceWorker.register('/agent-service-worker.js').then(() => navigator.serviceWorker.ready).then(ready => new Promise(done => { navigator.serviceWorker.onmessage = message => done(message.data); ready.active.postMessage('') }))";
const HEADLESS: &str = "Headless";
const WINDOWED_PRODUCT: &str = "Chrome/";
const CHROMIUM_BRAND: &str = "Chromium";
const CUSTOM_AGENT: &str = "CaudraLab/1.0 (+https://lab.invalid)";
const USER_AGENT_HEADER: &str = "user-agent:";
const CLIENT_HINTS_HEADER: &str = "sec-ch-ua:";

/// What a tab, its workers, and the requests of the tab and of a `webfetch` render told a site
/// the browser is.
struct Introduced {
    page: String,
    brands: String,
    worker: String,
    service_worker: String,
    sent: Vec<String>,
    hints: Vec<String>,
}

fn agent_site() -> Recorder {
    Recorder::new(vec![
        (AGENT_PATH, html(AGENT_PAGE)),
        (AGENT_WORKER_PATH, javascript(WORKER_REPORT)),
        (AGENT_SERVICE_WORKER_PATH, javascript(SERVICE_WORKER_REPORT)),
    ])
}

async fn evaluated(supervisor: &Arc<Supervisor>, tab: &str, expression: &str) -> String {
    let reply = agent::run(
        supervisor,
        PROJECT,
        Some(SESSION),
        AgentRequest::Evaluate {
            tab: Some(tab.to_owned()),
            expression: expression.to_owned(),
            frame: None,
        },
    )
    .await
    .unwrap();
    reply["value"].as_str().unwrap_or_default().to_owned()
}

/// The values of header `name` in the requests for `site`'s agent page.
fn header_values(site: &Recorder, name: &str) -> Vec<String> {
    site.heads_for(AGENT_PATH)
        .iter()
        .flat_map(|head| head.lines())
        .filter(|line| line.to_ascii_lowercase().starts_with(name))
        .map(|line| line[name.len()..].trim().to_owned())
        .collect()
}

/// What `supervisor`'s browser tells `site` it is, in a tab of the agent's and in a render.
async fn introduced(supervisor: &Arc<Supervisor>, site: &Recorder) -> Introduced {
    let url = format!("{}{AGENT_PATH}", site.site);
    let opened = agent::run(
        supervisor,
        PROJECT,
        Some(SESSION),
        AgentRequest::Open {
            url: url.clone(),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let tab = opened["tab"].as_str().unwrap();
    let page = evaluated(supervisor, tab, PAGE_AGENT).await;
    let brands = evaluated(supervisor, tab, PAGE_BRANDS).await;
    let worker = evaluated(supervisor, tab, WORKER_AGENT).await;
    let service_worker = evaluated(supervisor, tab, SERVICE_WORKER_AGENT).await;
    agent::run(
        supervisor,
        PROJECT,
        None,
        prerender_call(url, admitting(&[site])),
    )
    .await
    .unwrap();
    Introduced {
        page,
        brands,
        worker,
        service_worker,
        sent: header_values(site, USER_AGENT_HEADER),
        hints: header_values(site, CLIENT_HINTS_HEADER),
    }
}

fn assert_windowed(introduced: &Introduced) {
    for agent in [
        &introduced.page,
        &introduced.worker,
        &introduced.service_worker,
    ]
    .into_iter()
    .chain(&introduced.sent)
    {
        assert!(
            agent.contains(WINDOWED_PRODUCT) && !agent.contains(HEADLESS),
            "{agent}"
        );
    }
    assert_eq!(introduced.sent.len(), 2, "{:?}", introduced.sent);
    assert!(
        introduced.brands.contains(CHROMIUM_BRAND) && !introduced.brands.contains(HEADLESS),
        "{}",
        introduced.brands
    );
    assert_eq!(introduced.hints.len(), 2, "{:?}", introduced.hints);
    assert!(
        introduced
            .hints
            .iter()
            .all(|hints| !hints.contains(HEADLESS)),
        "{:?}",
        introduced.hints
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_tells_pages_workers_and_renders_the_browser_has_a_window() {
    let Some(lab) = lab() else { return };
    let site = agent_site();

    let introduced = introduced(&lab.supervisor, &site).await;

    assert_windowed(&introduced);
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_hides_the_headless_brand_of_the_headless_shell() {
    let Some(shell) = headless_shell() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let supervisor = supervisor_loading(
        shell,
        state.path(),
        PROFILE,
        no_extensions(),
        WebUserAgent::Auto,
    );
    let site = agent_site();

    let introduced = introduced(&supervisor, &site).await;

    assert_windowed(&introduced);
    supervisor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_user_agent_reaches_pages_workers_and_renders_as_written() {
    let Some(lab) = lab_loading(
        no_extensions(),
        WebUserAgent::Custom(CUSTOM_AGENT.to_owned()),
    ) else {
        return;
    };
    let site = agent_site();

    let introduced = introduced(&lab.supervisor, &site).await;

    assert_eq!(
        [
            &introduced.page,
            &introduced.worker,
            &introduced.service_worker
        ],
        [CUSTOM_AGENT; 3]
    );
    assert_eq!(introduced.sent, [CUSTOM_AGENT; 2]);
}

/// Pages get WebGL exactly when `status` says something renders it, and a screenshot shows what it
/// drew. What `auto` finds depends on this machine's GPU.
#[test_case(BrowserWebgl::Auto, None ; "auto")]
#[cfg_attr(target_os = "linux", test_case(BrowserWebgl::Software, Some(WebglMode::Software) ; "software"))]
#[test_case(BrowserWebgl::Off, Some(WebglMode::Off) ; "off")]
#[tokio::test(flavor = "multi_thread")]
async fn status_says_what_renders_the_webgl_pages_get(
    setting: BrowserWebgl,
    expected: Option<WebglMode>,
) {
    let Some(lab) = lab_rendering(setting) else {
        return;
    };
    let stopped = run(&lab, AgentRequest::Status).await.unwrap();
    let (tab, _shown) = open_painted(&lab, WEBGL).await;

    let drawn = evaluate(&lab, &tab, HAS_WEBGL).await;
    let status = run(&lab, AgentRequest::Status).await.unwrap();
    let shot = run(&lab, AgentRequest::Screenshot { tab: Some(tab) })
        .await
        .unwrap();

    assert_eq!(stopped["webgl"], Value::Null, "{stopped}");
    let webgl: Webgl = serde_json::from_value(status["webgl"].clone()).unwrap();
    assert_eq!(drawn, json!(webgl.mode != WebglMode::Off), "{webgl:?}");
    assert_eq!(webgl.mode, expected.unwrap_or(webgl.mode), "{webgl:?}");
    let png = STANDARD.decode(shot["png"].as_str().unwrap()).unwrap();
    let shown = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(
        *shown.get_pixel(CANVAS_MIDDLE, CANVAS_MIDDLE),
        if drawn == json!(true) {
            DRAWN
        } else {
            NOT_DRAWN
        }
    );
}

/// A print page that draws the `sizes` the drawing it reads lists as its pages, each on a CSS page of its own size, or,
/// when the drawing it reads asks it to, throws or loads a file the build lacks.
const PRINT_PAGE: &str = r#"<!doctype html><html><head><script src="/assets/print.js"></script></head><body></body></html>"#;
const PRINT_SCRIPT: &str = r#"
addEventListener("load", async () => {
  const { text } = await (await fetch("/deck.json")).json()
  const { mode, sizes } = JSON.parse(text)
  if (mode === "throw") throw new Error("the slide would not draw")
  if (mode === "missing") {
    const script = document.createElement("script")
    script.src = "/assets/missing.js"
    document.head.append(script)
    return
  }
  const style = document.createElement("style")
  style.textContent = sizes.map(([width, height], index) => `@page p${index} { size: ${width}px ${height}px; margin: 0 }`).join("\n") + "\nbody { margin: 0 } section { overflow: hidden; break-after: page; background: #1971c2 } section:last-child { break-after: auto }"
  document.head.append(style)
  window.caudraPrint = {
    pages: sizes.map(([width, height], index) => {
      const section = document.createElement("section")
      section.id = `slide-${index + 1}`
      section.style.page = `p${index}`
      section.style.width = `${width}px`
      section.style.height = `${height}px`
      document.body.append(section)
      return { id: section.id, number: index + 1, title: `Slide ${index + 1}`, step: null, width, height, leftOut: index === 1 ? ["1 image"] : [] }
    }),
  }
  document.documentElement.dataset.ready = "true"
})
"#;
const PRINT_SCRIPT_PATH: &str = "assets/print.js";
const THROW_MODE: &str = r#"{"mode":"throw"}"#;
const MISSING_MODE: &str = r#"{"mode":"missing"}"#;
const THROWN: &str = "the slide would not draw";
const MISSING_PATH: &str = "assets/missing.js";
/// The pages the print page draws, in pixels, and as a PDF gives them in points.
const SLIDE_SIZES: [(u32, u32); 2] = [(320, 180), (200, 300)];
const SLIDE_POINTS: [(u32, u32); 2] = [(240, 135), (150, 225)];
const MEDIA_BOX: &str = "/MediaBox [0 0 ";
const PDF_PAGE: &str = "/Type /Page";
const PDF_PAGES: &str = "/Type /Pages";
const LEFT_OUT: &str = "1 image";

/// A drawing that asks the print page for a page of each of [`SLIDE_SIZES`].
fn pages_drawing() -> String {
    json!({ "mode": "pages", "sizes": SLIDE_SIZES }).to_string()
}

fn print_assets() -> PrintAssets {
    Arc::new(|path| {
        let (content_type, body) = match path {
            ENTRY => (HTML, PRINT_PAGE),
            PRINT_SCRIPT_PATH => (JAVASCRIPT, PRINT_SCRIPT),
            _ => return None,
        };
        Some(Asset {
            content_type,
            bytes: body.as_bytes().into(),
        })
    })
}

async fn export_deck(
    lab: &Lab,
    drawing: &str,
    format: ExportFormat,
) -> Result<Exported, BrowserError> {
    let browser = lab.supervisor.browser().await.unwrap();
    let options = ExportOptions {
        format,
        ..ExportOptions::default()
    };
    time::timeout(
        DEADLINE,
        deck_export::export(&browser, print_assets(), drawing, options),
    )
    .await
    .expect("the export ended")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deck_exports_a_png_of_each_slide_at_its_own_size() {
    let Some(lab) = lab() else { return };

    let exported = export_deck(&lab, &pages_drawing(), ExportFormat::Png)
        .await
        .unwrap();

    let sizes: Vec<(u32, u32)> = exported
        .pages
        .iter()
        .map(|page| {
            let png =
                image::load_from_memory(&STANDARD.decode(page.png.as_deref().unwrap()).unwrap())
                    .unwrap();
            assert_eq!((page.width, page.height), (png.width(), png.height()));
            (png.width(), png.height())
        })
        .collect();
    assert_eq!(sizes, SLIDE_SIZES);
    assert_eq!(
        exported
            .pages
            .iter()
            .map(|page| page.left_out.clone())
            .collect::<Vec<_>>(),
        [Vec::new(), vec![LEFT_OUT.to_owned()]]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deck_exports_a_pdf_page_of_each_slides_size_read_from_a_stream() {
    let Some(lab) = lab() else { return };

    let exported = export_deck(&lab, &pages_drawing(), ExportFormat::Pdf)
        .await
        .unwrap();

    let pdf =
        String::from_utf8_lossy(&STANDARD.decode(exported.pdf.unwrap()).unwrap()).into_owned();
    assert!(pdf.starts_with("%PDF-"));
    assert_eq!(
        pdf.matches(PDF_PAGE).count() - pdf.matches(PDF_PAGES).count(),
        SLIDE_SIZES.len()
    );
    let media_boxes: Vec<(u32, u32)> = pdf
        .split(MEDIA_BOX)
        .skip(1)
        .map(|rest| {
            let sides: Vec<u32> = rest[..rest.find(']').unwrap()]
                .split_whitespace()
                .map(|side| side.parse::<f64>().unwrap().round() as u32)
                .collect();
            (sides[0], sides[1])
        })
        .collect();
    assert_eq!(media_boxes, SLIDE_POINTS);
}

#[test_case(THROW_MODE, &format!("{PAGE_FAILED}: Error: {THROWN}") ; "a_script_that_throws")]
#[test_case(MISSING_MODE, &format!("{MISSING_ASSET}: {MISSING_PATH}") ; "a_file_the_build_lacks")]
#[tokio::test(flavor = "multi_thread")]
async fn a_print_page_that_fails_ends_the_export_with_why(drawing: &str, why: &str) {
    let Some(lab) = lab() else { return };

    let refused = export_deck(&lab, drawing, ExportFormat::Pdf).await;

    assert!(
        matches!(&refused, Err(BrowserError::Refused(reason)) if reason == why),
        "{refused:?}"
    );
}

/// The network answer of `tab`, as `filter` takes it.
async fn network(lab: &Lab, tab: &str, filter: Filter) -> Value {
    run(
        lab,
        AgentRequest::Network {
            tab: Some(tab.to_owned()),
            filter,
        },
    )
    .await
    .unwrap()
}

/// The row of `network` whose URL ends in `path`.
fn row<'a>(network: &'a Value, path: &str) -> &'a Value {
    network["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["url"].as_str().is_some_and(|url| url.ends_with(path)))
        .unwrap_or_else(|| panic!("no request to {path} in {network}"))
}

/// What `request` answers of `id` in `tab`, with its body.
async fn request_with_body(lab: &Lab, tab: &str, id: &Value) -> Value {
    run(
        lab,
        AgentRequest::Request {
            tab: Some(tab.to_owned()),
            id: id.as_u64().unwrap(),
            body: true,
            reveal: None,
        },
    )
    .await
    .unwrap()
}

/// What the agent sees in place of `secret`.
fn masked(secret: &str) -> String {
    format!("<redacted, {} chars>", secret.chars().count())
}

/// A tab on the network page once its script made every request.
async fn net_tab(lab: &Lab) -> String {
    let tab = open(lab, NET).await;
    evaluates_to(lab, &tab, NET_TITLE, NET_DONE).await;
    eventually(|| async {
        let log = network(lab, &tab, Filter::default()).await;
        log["requests"]
            .as_array()?
            .iter()
            .all(|row| row.get("ms").is_some() || row.get("failed").is_some())
            .then_some(())
    })
    .await;
    tab
}

#[tokio::test(flavor = "multi_thread")]
async fn the_network_log_keeps_each_hop_with_its_secrets_masked() {
    let Some(lab) = lab() else { return };
    let tab = net_tab(&lab).await;

    let all = network(&lab, &tab, Filter::default()).await;
    let missing = network(
        &lab,
        &tab,
        Filter {
            status: Some(StatusFilter::Class(StatusClass::ClientError)),
            ..Filter::default()
        },
    )
    .await;

    assert!(!all.to_string().contains(NET_CANARY), "{all}");
    let document = row(&all, NET);
    assert_eq!(
        (&document["type"], &document["status"]),
        (&json!("Document"), &json!(200))
    );
    let redirect = row(&all, NET_REDIRECT);
    let followed = row(&all, "?page=2");
    assert_eq!(redirect["status"], 302);
    assert_eq!(followed["redirect_of"], redirect["id"]);
    assert_eq!(row(&all, NET_LOGIN)["method"], "POST");
    assert_eq!(missing["requests"].as_array().unwrap().len(), 1);
    assert_eq!(row(&missing, NET_MISSING)["status"], 404);
    assert_eq!(all["summary"]["status"]["4xx"], 1);
    assert_eq!(all["summary"]["failures"][0]["reason"], "HTTP 404");
    assert_eq!(
        all["summary"]["render_blocking"][0]["url"],
        format!("{}{NET_STYLES}", lab.site)
    );
    assert_eq!(
        (&all["hidden"], &all["dropped"], &all["untrusted"]),
        (&json!(0), &json!(0), &json!(true))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_shows_its_headers_cookies_and_body_masked() {
    let Some(lab) = lab() else { return };
    let tab = net_tab(&lab).await;
    let all = network(&lab, &tab, Filter::default()).await;

    let login = request_with_body(&lab, &tab, &row(&all, NET_LOGIN)["id"]).await;
    let api = request_with_body(&lab, &tab, &row(&all, &masked(NET_CANARY))["id"]).await;

    for answer in [&login, &api] {
        assert!(!answer.to_string().contains(NET_CANARY), "{answer}");
        assert_eq!(answer["redacted"], true);
    }
    let request = &login["request"];
    assert_eq!(
        request["response_headers"]["Set-Cookie"],
        masked(&format!("sid={NET_CANARY}; HttpOnly; Path=/"))
    );
    assert_eq!(
        request["request_headers"]["X-Csrf-Token"],
        masked(NET_CANARY)
    );
    assert_eq!(
        request["post_data"],
        masked(&format!("user=ada&password={NET_CANARY}"))
    );
    assert_eq!(request["initiator"]["type"], "script");
    assert_eq!(
        request["initiator"]["frames"][0]["url"],
        format!("{}{NET}", lab.site)
    );
    assert_eq!(login["body"]["text"], NET_LOGIN_BODY);
    assert_eq!(
        api["body"]["text"],
        format!(
            r#"{{"access_token":"{}","user":"ada"}}"#,
            masked(NET_CANARY)
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_of_a_page_the_tab_left_is_evicted() {
    let Some(lab) = lab() else { return };
    let tab = net_tab(&lab).await;
    let api = row(&network(&lab, &tab, Filter::default()).await, NET_LOGIN)["id"].clone();
    let browser = lab.supervisor.current().unwrap();

    browser
        .navigate(&tab, &format!("{}{NET_SECOND}", lab.site))
        .await
        .unwrap();
    let earlier = network(
        &lab,
        &tab,
        Filter {
            all_pages: true,
            ..Filter::default()
        },
    )
    .await;
    let current = eventually(|| async {
        let current = network(&lab, &tab, Filter::default()).await;
        current["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["url"].as_str().unwrap().ends_with(NET_SECOND))
            .then_some(current)
    })
    .await;
    let left = request_with_body(&lab, &tab, &api).await;

    assert_eq!(current["requests"].as_array().unwrap().len(), 1);
    assert_eq!(row(&earlier, NET_LOGIN)["page"], 1);
    assert_eq!(left["body_state"], "evicted", "{left}");
}

#[tokio::test(flavor = "multi_thread")]
async fn revealing_a_request_waits_for_the_user_and_shows_its_secrets() {
    let Some(lab) = lab() else { return };
    let tab = net_tab(&lab).await;
    let login = row(&network(&lab, &tab, Filter::default()).await, NET_LOGIN)["id"]
        .as_u64()
        .unwrap();
    let browser = lab.supervisor.current().unwrap();
    let supervisor = Arc::clone(&lab.supervisor);
    let request = AgentRequest::Request {
        tab: Some(tab.clone()),
        id: login,
        body: false,
        reveal: Some(REVEAL_REASON.to_owned()),
    };
    let call =
        tokio::spawn(async move { agent::run(&supervisor, PROJECT, Some(SESSION), request).await });

    let approval = eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .find(|summary| summary.id == tab)
            .and_then(|summary| summary.approval)
    })
    .await;
    browser.approve(&tab, &approval.id).unwrap();
    let revealed = answer(call).await.unwrap();

    assert_eq!(approval.op, ApprovalOp::Browser(BrowserOp::Reveal));
    assert_eq!(
        approval.label,
        Some(format!("POST {}{NET_LOGIN}", lab.site))
    );
    assert_eq!(
        (&revealed["approved"], &revealed["revealed"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        revealed["request"]["post_data"],
        format!("user=ada&password={NET_CANARY}")
    );
    assert!(
        revealed["request"]["response_headers"]["Set-Cookie"]
            .as_str()
            .is_some_and(|cookie| cookie.contains(NET_CANARY)),
        "{revealed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_har_capture_holds_every_hop_with_its_secrets_masked() {
    let Some(lab) = lab() else { return };
    let tab = net_tab(&lab).await;
    let browser = lab.supervisor.current().unwrap();

    let written = run(
        &lab,
        AgentRequest::Har {
            tab: Some(tab.clone()),
            filter: Filter::default(),
            bodies: true,
        },
    )
    .await
    .unwrap();
    let file = browser
        .captures()
        .file(written["capture"].as_str().unwrap(), PROJECT)
        .unwrap();
    let text = fs::read_to_string(&file.path).unwrap();
    let har: Value = serde_json::from_str(&text).unwrap();

    assert!(!text.contains(NET_CANARY), "{text}");
    assert_eq!(file.kind, CaptureKind::Har);
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(json!(entries.len()), written["entries"]);
    let login = entries
        .iter()
        .find(|entry| entry["request"]["url"] == format!("{}{NET_LOGIN}", lab.site))
        .unwrap();
    assert_eq!(login["response"]["content"]["text"], NET_LOGIN_BODY);
    assert_eq!(login["request"]["method"], "POST");
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_made_while_the_user_held_the_tab_stay_hidden() {
    let Some(lab) = lab() else { return };
    let (browser, tab, _held) = taken_over(&lab).await;

    browser
        .navigate(&tab, &format!("{}{NET}", lab.site))
        .await
        .unwrap();
    finishes_while_held(&browser, &tab).await;
    browser.hand_back(&tab, None).unwrap();
    let seen = network(&lab, &tab, Filter::default()).await;
    let before = network(
        &lab,
        &tab,
        Filter {
            all_pages: true,
            ..Filter::default()
        },
    )
    .await;
    let last_seen = before["requests"].as_array().unwrap().last().unwrap()["id"]
        .as_u64()
        .unwrap();
    let asked = run(
        &lab,
        AgentRequest::Request {
            tab: Some(tab.clone()),
            id: last_seen + 1,
            body: false,
            reveal: None,
        },
    )
    .await;

    assert_eq!(seen["requests"], json!([]));
    assert!(seen["hidden"].as_u64().unwrap() >= 5, "{seen}");
    assert_eq!(asked, Err(BrowserError::Refused(NO_REQUEST.to_owned())));
}

/// Waits for the network page in `tab`, which the user holds, to finish its requests.
async fn finishes_while_held(browser: &Browser, tab: &str) {
    eventually(|| async {
        browser
            .summaries(PROJECT)
            .into_iter()
            .any(|summary| summary.id == tab && summary.title == NET_DONE)
            .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_the_filters_block_shows_why_in_the_network_log() {
    let Some(lab) = lab() else { return };
    lab.supervisor.set_filters(Some(lab_filters(&lab).await));
    let tab = open(&lab, ADS).await;
    blocked_reaches(&lab, &tab, BLOCKED_ADS).await;

    let blocked = network(
        &lab,
        &tab,
        Filter {
            failed: Some(true),
            ..Filter::default()
        },
    )
    .await;

    let list = format!("{}{FILTER_LIST_PATH}", lab.site);
    assert_eq!(
        row(&blocked, BANNER_PATH)["blocked"],
        format!("{list}: {BANNER_PATH}")
    );
    assert_eq!(blocked["summary"]["blocked"], BLOCKED_ADS);
}

async fn start_cpu(lab: &Lab, tab: &str) -> Result<String, BrowserError> {
    start_capture(lab, tab, CaptureKind::Cpu).await
}

async fn start_capture(lab: &Lab, tab: &str, kind: CaptureKind) -> Result<String, BrowserError> {
    let started = run(
        lab,
        AgentRequest::CaptureStart {
            tab: Some(tab.to_owned()),
            kind,
            options: CaptureOptions::default(),
        },
    )
    .await?;
    Ok(started["capture"].as_str().unwrap().to_owned())
}

async fn captured_file(lab: &Lab, capture: &str) -> CapturedFile {
    let file = run(
        lab,
        AgentRequest::CaptureFile {
            capture: capture.to_owned(),
        },
    )
    .await
    .unwrap();
    serde_json::from_value(file).unwrap()
}

async fn cancel(lab: &Lab, capture: &str) {
    run(
        lab,
        AgentRequest::CaptureCancel {
            capture: capture.to_owned(),
        },
    )
    .await
    .unwrap();
}

async fn stop(lab: &Lab, capture: &str) -> CaptureInfo {
    let stopped = run(
        lab,
        AgentRequest::CaptureStop {
            capture: capture.to_owned(),
        },
    )
    .await
    .unwrap();
    serde_json::from_value(stopped).unwrap()
}

async fn capture_state(lab: &Lab, capture: &str) -> CaptureState {
    let status = run(
        lab,
        AgentRequest::CaptureStatus {
            capture: capture.to_owned(),
        },
    )
    .await
    .unwrap();
    serde_json::from_value::<CaptureInfo>(status).unwrap().state
}

/// The function of a cpu summary's `self` list with the most time in its own code, as `(name,
/// file, line, mapped)`.
fn hottest(summary: Option<&Value>) -> (Value, Value, Value, Value) {
    let hottest = &summary.expect("a ready capture has a summary")["self"][0];
    (
        hottest["function"].clone(),
        hottest["file"].clone(),
        hottest["line"].clone(),
        hottest["mapped"].clone(),
    )
}

fn hot_in_its_source() -> (Value, Value, Value, Value) {
    (
        json!(HOT_FUNCTION),
        json!(HOT_SOURCE),
        json!(HOT_LINE),
        json!(true),
    )
}

/// Whether profile `profile` sampled a frame of function `function`.
fn sampled(profile: &Value, function: &str) -> bool {
    let nodes = profile["nodes"].as_array().cloned().unwrap_or_default();
    let ids: Vec<&Value> = nodes
        .iter()
        .filter(|node| node["callFrame"]["functionName"] == function)
        .map(|node| &node["id"])
        .collect();
    profile["samples"]
        .as_array()
        .is_some_and(|samples| samples.iter().any(|sample| ids.contains(&sample)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_capture_names_the_hot_function_in_its_original_file_and_saves_a_devtools_profile() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    let capture = start_cpu(&lab, &tab).await.unwrap();

    let second = start_cpu(&lab, &tab).await;
    evaluate(&lab, &tab, BURN).await;
    let stopped = stop(&lab, &capture).await;
    let file: CapturedFile = serde_json::from_value(
        run(
            &lab,
            AgentRequest::CaptureFile {
                capture: capture.clone(),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let inspected = run(
        &lab,
        AgentRequest::Inspect {
            capture: capture.clone(),
            query: json!({ "function": HOT_FUNCTION }),
        },
    )
    .await
    .unwrap();

    assert!(
        matches!(&second, Err(BrowserError::Refused(refusal)) if refusal.contains(&capture) && refusal.contains(STOP_IT_FIRST)),
        "{second:?}"
    );
    assert_eq!(stopped.state, CaptureState::Ready);
    assert_eq!(
        hottest(stopped.summary.as_ref()),
        hot_in_its_source(),
        "{:#?}",
        stopped.summary
    );
    let summary = stopped.summary.unwrap();
    assert!(summary["mapped_pct"].as_f64().unwrap() > 0.0, "{summary}");
    let profile: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
    assert!(sampled(&profile, HOT_FUNCTION));
    assert_eq!(
        inspected["matched"][0]["file"],
        json!(HOT_SOURCE),
        "{inspected}"
    );
    assert!(
        inspected["callers"]
            .as_array()
            .is_some_and(|callers| !callers.is_empty()),
        "{inspected}"
    );
    assert!(start_cpu(&lab, &tab).await.is_ok());
}

/// A DevTools session profiling the same page, as the user's open DevTools would, records a
/// profile of its own beside the capture's, and neither stops the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_capture_and_devtools_profile_the_same_page_side_by_side() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    let browser = lab.supervisor.current().unwrap();
    let capture = start_cpu(&lab, &tab).await.unwrap();
    let devtools = CaptureSession::attach(&browser, &tab).await.unwrap();
    devtools.call("Profiler.enable", json!({})).await.unwrap();
    let interval = devtools
        .call(
            "Profiler.setSamplingInterval",
            json!({ "interval": DEVTOOLS_INTERVAL_US }),
        )
        .await;
    devtools.call("Profiler.start", json!({})).await.unwrap();

    evaluate(&lab, &tab, BURN).await;
    let theirs = devtools.call("Profiler.stop", json!({})).await.unwrap();
    evaluate(&lab, &tab, BURN).await;
    let ours = stop(&lab, &capture).await;

    assert!(interval.is_ok(), "{interval:?}");
    assert!(sampled(&theirs["profile"], HOT_FUNCTION));
    assert_eq!(ours.state, CaptureState::Ready);
    assert_eq!(hottest(ours.summary.as_ref()), hot_in_its_source());
}

#[tokio::test(flavor = "multi_thread")]
async fn measuring_a_reload_answers_its_profile_metrics_and_requests() {
    let Some(lab) = lab() else { return };
    let (tab, _shown) = open_painted(&lab, HOT).await;

    let measured = run(
        &lab,
        AgentRequest::Measure {
            tab: Some(tab.clone()),
            kinds: Vec::new(),
            options: CaptureOptions::default(),
            reload: true,
            navigate: None,
            perform: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();

    assert_eq!(measured["action"]["loaded"], json!(true), "{measured}");
    let [captured]: [CaptureInfo; 1] =
        serde_json::from_value(measured["captures"].clone()).unwrap();
    assert_eq!(captured.state, CaptureState::Ready);
    assert_eq!(hottest(captured.summary.as_ref()), hot_in_its_source());
    assert!(
        measured["metrics"]["first_contentful_paint_ms"].is_number(),
        "{}",
        measured["metrics"]
    );
    assert_eq!(measured["metrics"]["navigation"]["type"], json!("reload"));
    assert!(
        measured["activity"]["script_ms"].as_f64().unwrap() > 0.0,
        "{}",
        measured["activity"]
    );
    assert!(
        measured["network"]["summary"]["requests"].as_u64().unwrap() >= 2,
        "{}",
        measured["network"]
    );
}

async fn stop_script(lab: &Lab, tab: &str) -> Value {
    run(
        lab,
        AgentRequest::StopScript {
            tab: Some(tab.to_owned()),
        },
    )
    .await
    .unwrap()
}

/// The longest a call on a stuck page takes to say so.
fn stuck_within() -> Duration {
    BUSY_AFTER + PROBE_DEADLINE + PAUSE_DEADLINE + MAPPING_SLACK
}

async fn get_stuck(lab: &Lab, tab: &str, script: &str) {
    evaluate(lab, tab, script).await;
    eventually(|| async {
        time::timeout(PROBE_DEADLINE, evaluate(lab, tab, LOADED))
            .await
            .is_err()
            .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_on_a_page_stuck_in_script_names_the_function_it_runs() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    get_stuck(&lab, &tab, SPIN).await;
    let started = Instant::now();

    let stuck = run(
        &lab,
        AgentRequest::Evaluate {
            tab: Some(tab.clone()),
            expression: LOADED.to_owned(),
            frame: None,
        },
    )
    .await;

    assert!(
        started.elapsed() < stuck_within(),
        "{:?}",
        started.elapsed()
    );
    let Err(BrowserError::Busy(Busy::InScript(frames))) = stuck else {
        panic!("{stuck:?}");
    };
    assert_eq!(
        (
            frames[0].function.as_str(),
            frames[0].file.as_str(),
            frames[0].mapped
        ),
        (HOT_FUNCTION, HOT_SOURCE, true),
        "{frames:?}"
    );
    assert_eq!(stop_script(&lab, &tab).await["answers"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_capture_records_a_page_that_was_already_stuck() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    get_stuck(&lab, &tab, CHURN).await;

    let capture = start_cpu(&lab, &tab).await.unwrap();
    let stopped = stop(&lab, &capture).await;

    assert_eq!(stopped.state, CaptureState::Ready);
    assert_eq!(hottest(stopped.summary.as_ref()), hot_in_its_source());
    assert_eq!(stop_script(&lab, &tab).await["answers"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn measuring_a_navigation_that_gets_stuck_keeps_its_profile() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;

    let measured = run(
        &lab,
        AgentRequest::Measure {
            tab: Some(tab.clone()),
            kinds: Vec::new(),
            options: CaptureOptions::default(),
            reload: false,
            navigate: Some(format!("{}{STUCK}", lab.site)),
            perform: None,
            wait_for: Some(Until {
                text: Some(NEVER_SHOWN.to_owned()),
                timeout_ms: Some(DEADLINE.as_millis() as u64),
                ..Until::default()
            }),
        },
    )
    .await
    .unwrap();

    assert_eq!(
        measured["busy"]["frames"][0]["function"],
        json!(HOT_FUNCTION),
        "{measured}"
    );
    let [captured]: [CaptureInfo; 1] =
        serde_json::from_value(measured["captures"].clone()).unwrap();
    assert_eq!(captured.state, CaptureState::Ready);
    assert_eq!(hottest(captured.summary.as_ref()), hot_in_its_source());
    assert_eq!(stop_script(&lab, &tab).await["answers"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_script_frees_a_stuck_page() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    get_stuck(&lab, &tab, SPIN).await;

    let stopped = stop_script(&lab, &tab).await;

    assert_eq!(stopped["answers"], json!(true), "{stopped}");
    assert_eq!(evaluate(&lab, &tab, LOADED).await, json!(COMPLETE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_debugger_statement_never_pauses_a_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;

    let evaluated = time::timeout(ANSWER_WITHIN, evaluate(&lab, &tab, DEBUGGER_STATEMENT)).await;

    assert_eq!(evaluated, Ok(json!(COMPLETE)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_wait_on_a_page_that_answers_is_not_busy() {
    let Some(lab) = lab() else { return };
    open(&lab, LAB).await;
    let long = waiting_for_text(NEVER_SHOWN, BUSY_AFTER * 2);

    let missed = run(&lab, long).await.unwrap();

    assert_eq!(missed["met"], false, "{missed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_outlasts_a_page_busy_for_longer_than_other_calls_wait() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    let busy_ms = stuck_within().as_millis() as u64;
    let rest = format!(
        "void setTimeout(() => {{ burnFor({busy_ms}); document.body.append('{RESTED}') }}, 50)"
    );
    evaluate(&lab, &tab, &rest).await;

    let waited = run(&lab, waiting_for_text(RESTED, DEADLINE)).await.unwrap();

    assert_eq!(waited["met"], true, "{waited}");
    assert_eq!(waited["busy"], Value::Null, "{waited}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_runs_out_on_a_stuck_page_names_the_function_it_runs() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    get_stuck(&lab, &tab, SPIN).await;

    let brief = Duration::from_millis(BRIEF_WAIT_MS);
    let missed = run(&lab, waiting_for_text(NEVER_SHOWN, brief))
        .await
        .unwrap();

    assert_eq!(missed["met"], false, "{missed}");
    assert_eq!(
        missed["busy"]["frames"][0]["function"],
        json!(HOT_FUNCTION),
        "{missed}"
    );
    assert_eq!(stop_script(&lab, &tab).await["answers"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_read_the_pages_counters_and_leave_what_it_never_reached_null() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;

    let metrics = run(
        &lab,
        AgentRequest::Metrics {
            tab: Some(tab.clone()),
        },
    )
    .await
    .unwrap();

    assert!(
        metrics["counters"]["nodes"].as_u64().unwrap() > 0,
        "{metrics}"
    );
    assert_eq!(
        metrics["navigation"]["type"],
        json!("navigate"),
        "{metrics}"
    );
    for vital in ["lcp_ms", "cls", "inp_ms", "first_contentful_paint_ms"] {
        assert!(
            metrics[vital].is_null() || metrics[vital].is_number(),
            "{vital}: {metrics}"
        );
    }
    assert_eq!(metrics["inp_ms"], Value::Null, "{metrics}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_capture_cancelled_or_taken_over_while_it_records_leaves_no_file() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    let browser = lab.supervisor.current().unwrap();
    let captures = lab.state.path().join(FILES).join(PROFILE).join(CAPTURES);
    let cancelled = start_cpu(&lab, &tab).await.unwrap();

    run(
        &lab,
        AgentRequest::CaptureCancel {
            capture: cancelled.clone(),
        },
    )
    .await
    .unwrap();
    let taken = start_cpu(&lab, &tab).await.unwrap();
    take_over(&browser, &tab).await;
    let stopped = stop(&lab, &taken).await;

    assert!(matches!(
        capture_state(&lab, &cancelled).await,
        CaptureState::Cancelled { .. }
    ));
    assert_eq!(
        stopped.state,
        CaptureState::Cancelled {
            reason: TAKEN_OVER.to_owned()
        }
    );
    eventually(|| async { files_under(&captures).is_empty().then_some(()) }).await;
}

fn is_hot(function: &Value) -> bool {
    function["file"] == HOT_SOURCE && function["mapped"] == true
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trace_names_its_long_tasks_function_in_its_original_file_and_reads_this_tab_only() {
    let Some(lab) = lab() else { return };
    let other = lab.other_profile();
    let tab = open(&lab, HOT).await;
    let neighbour = open(&lab, NEIGHBOUR_PAGE).await;
    agent::run(
        &other,
        PROJECT,
        Some(SESSION),
        AgentRequest::Open {
            url: format!("{}{OTHER_PROFILE_PAGE}", lab.site),
            profile: None,
            incognito: false,
            name: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let capture = start_capture(&lab, &tab, CaptureKind::Trace).await.unwrap();

    let second = start_capture(&lab, &neighbour, CaptureKind::Trace).await;
    evaluate(&lab, &tab, BURN).await;
    evaluate(&lab, &neighbour, LOADED).await;
    let stopped = stop(&lab, &capture).await;
    let file = captured_file(&lab, &capture).await;
    let summary = stopped.summary.clone().unwrap();
    let hot = summary["long_tasks"]["top"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| is_hot(&task["function"]))
        .cloned()
        .unwrap_or_else(|| panic!("{summary:#}"));
    let inspected = run(
        &lab,
        AgentRequest::Inspect {
            capture: capture.clone(),
            query: json!({ "long_task": hot["index"] }),
        },
    )
    .await
    .unwrap();
    let again = start_capture(&lab, &tab, CaptureKind::Trace).await;

    assert!(
        matches!(&second, Err(BrowserError::Refused(refusal)) if refusal.contains(&capture) && refusal.contains(ONE_TRACE)),
        "{second:?}"
    );
    assert_eq!(stopped.state, CaptureState::Ready);
    assert_eq!(summary["data_loss"], json!(false), "{summary:#}");
    assert!(!summary.to_string().contains(NEIGHBOUR_PAGE), "{summary:#}");
    let trace = fs::read_to_string(&file.path).unwrap();
    assert!(!trace.contains(OTHER_PROFILE_PAGE));
    assert_eq!(inspected["long_task"], hot, "{inspected:#}");
    assert!(
        inspected["main_thread_ms"]["scripting"].as_f64().unwrap() > 0.0,
        "{inspected:#}"
    );
    cancel(&lab, &again.unwrap()).await;
    other.stop().await;
}

/// A trace the user's DevTools records holds the browser's tracing, so a capture waits for it,
/// and a cancelled capture hands tracing back at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_trace_waits_for_the_devtools_one_and_a_cancelled_trace_frees_the_browser() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, HOT).await;
    let browser = lab.supervisor.current().unwrap();
    let devtools = CaptureSession::attach(&browser, &tab).await.unwrap();
    devtools.call("Tracing.start", json!({})).await.unwrap();

    let refused = start_capture(&lab, &tab, CaptureKind::Trace).await;
    devtools.call("Tracing.end", json!({})).await.unwrap();
    drop(devtools);
    let cancelled =
        eventually(|| async { start_capture(&lab, &tab, CaptureKind::Trace).await.ok() }).await;
    cancel(&lab, &cancelled).await;
    let after_cancel = start_capture(&lab, &tab, CaptureKind::Trace).await;

    assert_eq!(
        refused,
        Err(BrowserError::Refused(ALREADY_TRACING.to_owned()))
    );
    assert!(matches!(
        capture_state(&lab, &cancelled).await,
        CaptureState::Cancelled { .. }
    ));
    cancel(&lab, &after_cancel.unwrap()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn measuring_a_reload_with_a_trace_answers_its_vitals() {
    let Some(lab) = lab() else { return };
    let (tab, _shown) = open_painted(&lab, HOT).await;

    let measured = run(
        &lab,
        AgentRequest::Measure {
            tab: Some(tab.clone()),
            kinds: vec![CaptureKind::Trace],
            options: CaptureOptions::default(),
            reload: true,
            navigate: None,
            perform: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();

    let [captured]: [CaptureInfo; 1] =
        serde_json::from_value(measured["captures"].clone()).unwrap();
    assert_eq!(captured.state, CaptureState::Ready);
    let vitals = &captured.summary.as_ref().unwrap()["vitals"];
    assert!(vitals["fcp_ms"].as_f64().is_some(), "{vitals:#}");
    assert_eq!(vitals["lcp"]["element"], json!(LCP_ELEMENT), "{vitals:#}");
}

/// A source map moving each line `n` of `script` to line `n + 10` of `source`, both from 0.
fn shifted_map(script: &str, source: &str) -> String {
    let lines = script.lines().count();
    let mappings = format!("AAUA{}", ";AACA".repeat(lines - 1));
    json!({ "version": 3, "sources": [source], "mappings": mappings }).to_string()
}

async fn memory(lab: &Lab, tab: &str, gc: bool) -> Value {
    run(
        lab,
        AgentRequest::Memory {
            tab: Some(tab.to_owned()),
            gc,
        },
    )
    .await
    .unwrap()
}

fn used_bytes(memory: &Value) -> u64 {
    memory["js_heap"]["used_bytes"].as_u64().unwrap()
}

async fn heap_snapshot(lab: &Lab, tab: &str) -> Value {
    run(
        lab,
        AgentRequest::HeapSnapshot {
            tab: Some(tab.to_owned()),
            gc: true,
        },
    )
    .await
    .unwrap()
}

async fn heap_diff(lab: &Lab, a: &str, b: &str) -> Result<Value, BrowserError> {
    run(
        lab,
        AgentRequest::HeapDiff {
            a: a.to_owned(),
            b: b.to_owned(),
        },
    )
    .await
}

async fn inspect(lab: &Lab, capture: &str, query: Value) -> Value {
    run(
        lab,
        AgentRequest::Inspect {
            capture: capture.to_owned(),
            query,
        },
    )
    .await
    .unwrap()
}

/// Whether the `paths` of retainers answer `retainers` name one through `edge` to `class`.
fn retained_through(retainers: &Value, edge: &str, class: &str) -> bool {
    retainers["paths"].as_array().unwrap().iter().any(|path| {
        let path = path["path"].as_str().unwrap();
        path.contains(edge) && path.ends_with(class)
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_counts_the_heap_and_dom_and_collects_the_garbage_first_when_asked() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAKY).await;

    evaluate(&lab, &tab, KEEP_JUNK).await;
    let holding = memory(&lab, &tab, false).await;
    evaluate(&lab, &tab, DROP_JUNK).await;
    let collected = memory(&lab, &tab, true).await;

    assert_eq!(holding["gc"], json!(false));
    assert!(holding["dom"]["nodes"].as_u64().unwrap() > 0, "{holding}");
    assert!(
        holding["dom"]["documents"].as_u64().unwrap() > 0,
        "{holding}"
    );
    assert!(holding["js_heap"]["total_bytes"].as_u64().unwrap() >= used_bytes(&holding));
    assert_eq!(collected["gc"], json!(true));
    assert!(
        used_bytes(&collected) < used_bytes(&holding) / 2,
        "{holding} {collected}"
    );
    assert_eq!(collected["untrusted"], json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn heap_diff_finds_the_dom_nodes_a_page_leaked_without_quoting_the_page() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAKY).await;

    let before = heap_snapshot(&lab, &tab).await;
    evaluate(&lab, &tab, &format!("leak({LEAKED_DIVS})")).await;
    let after = heap_snapshot(&lab, &tab).await;
    let (a, b) = (
        before["capture"].as_str().unwrap(),
        after["capture"].as_str().unwrap(),
    );
    let diff = heap_diff(&lab, a, b).await.unwrap();
    let detached = inspect(&lab, b, json!({ "detached": true })).await;
    let things = inspect(&lab, b, json!({ "constructor": LEAKY_CLASS })).await;
    let refused = run(
        &lab,
        AgentRequest::Inspect {
            capture: b.to_owned(),
            query: json!({}),
        },
    )
    .await;
    let file = captured_file(&lab, b).await;

    assert_eq!(after["state"], json!("ready"), "{after:#}");
    assert_eq!(after["warning"], json!(FREEZES));
    assert!(
        after["summary"]["detached"]["nodes"].as_u64().unwrap() >= LEAKED_DIVS,
        "{after:#}"
    );
    assert!(
        diff["new_detached"]["top"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["constructor"] == DETACHED_DIV
                && entry["count"].as_u64().unwrap() >= LEAKED_DIVS),
        "{diff:#}"
    );
    assert!(
        diff["grew"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["constructor"] == LEAKY_CLASS
                && change["count_delta"] == LEAKED_DIVS),
        "{diff:#}"
    );
    assert!(
        retained_through(&detached, ".leaked", DETACHED_DIV),
        "{detached:#}"
    );
    assert!(
        retained_through(&things, ".leakedThings", LEAKY_CLASS),
        "{things:#}"
    );
    assert_eq!(things["matched"], json!(LEAKED_DIVS), "{things:#}");
    assert_eq!(
        refused,
        Err(BrowserError::Refused(NO_HEAP_QUERY.to_owned()))
    );
    assert_eq!(file.kind, CaptureKind::HeapSnapshot);
    assert!(
        fs::read_to_string(&file.path)
            .unwrap()
            .contains(HEAP_CANARY)
    );
    for answer in [&before, &after, &diff, &detached, &things] {
        assert!(!answer.to_string().contains(HEAP_CANARY), "{answer:#}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_heap_snapshot_past_the_quota_fails_and_leaves_no_file() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAKY).await;
    let captures = lab.state.path().join(FILES).join(PROFILE).join(CAPTURES);
    lab.supervisor
        .current()
        .unwrap()
        .captures()
        .set_quota(SMALL_QUOTA);

    let answer = heap_snapshot(&lab, &tab).await;

    let captured: CaptureInfo = serde_json::from_value(answer.clone()).unwrap();
    assert!(
        matches!(&captured.state, CaptureState::Failed { reason } if reason.contains(OVER_QUOTA)),
        "{answer:#}"
    );
    eventually(|| async { files_under(&captures).is_empty().then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_heap_sampling_capture_names_the_allocating_function_in_its_original_file() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LEAKY).await;
    let capture = start_capture(&lab, &tab, CaptureKind::HeapSampling)
        .await
        .unwrap();

    evaluate(&lab, &tab, ALLOCATE).await;
    let stopped = stop(&lab, &capture).await;
    let file = captured_file(&lab, &capture).await;
    let not_snapshots = heap_diff(&lab, &capture, &capture).await;
    let foreign = agent::run(
        &lab.supervisor,
        OTHER_PROJECT,
        Some(SESSION),
        AgentRequest::HeapDiff {
            a: capture.clone(),
            b: capture.clone(),
        },
    )
    .await;

    assert_eq!(stopped.state, CaptureState::Ready);
    let summary = stopped.summary.unwrap();
    let allocator = summary["self"]
        .as_array()
        .unwrap()
        .iter()
        .find(|function| function["function"] == LEAKY_FUNCTION)
        .cloned()
        .unwrap_or_else(|| panic!("{summary:#}"));
    assert_eq!(
        (&allocator["file"], &allocator["line"], &allocator["mapped"]),
        (&json!(LEAKY_SOURCE), &json!(LEAKY_LINE), &json!(true)),
        "{summary:#}"
    );
    assert!(summary["mapped_pct"].as_f64().unwrap() > 0.0, "{summary}");
    let profile: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
    assert!(profile["head"].is_object());
    assert_eq!(
        not_snapshots,
        Err(BrowserError::Refused(format!(
            "{NOT_A_SNAPSHOT}: {capture}"
        )))
    );
    assert_eq!(foreign, Err(CaptureError::Missing(capture).into()));
}

/// Capture `capture` once it is ready.
async fn ready(lab: &Lab, capture: &str) -> CaptureInfo {
    eventually(|| async {
        let status = run(
            lab,
            AgentRequest::CaptureStatus {
                capture: capture.to_owned(),
            },
        )
        .await
        .unwrap();
        let info: CaptureInfo = serde_json::from_value(status).unwrap();
        (info.state == CaptureState::Ready).then_some(info)
    })
    .await
}

async fn inspect_coverage(lab: &Lab, capture: &str, file: &str) -> Value {
    run(
        lab,
        AgentRequest::Inspect {
            capture: capture.to_owned(),
            query: json!({ "file": file }),
        },
    )
    .await
    .unwrap()
}

/// The entry of coverage summary `summary`'s `top_unused` for file `file`.
fn unused_entry<'a>(summary: &'a Value, file: &str) -> &'a Value {
    summary["top_unused"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["file"] == file))
        .unwrap_or_else(|| panic!("{file} is not in {summary:#}"))
}

/// Whether coverage entry `entry` counts some of its bytes used and some unused.
fn partly_used(entry: &Value) -> bool {
    entry["used_bytes"].as_u64() > Some(0) && entry["unused_bytes"].as_u64() > Some(0)
}

/// The files `inspected` lists of type `language`.
fn of_type<'a>(inspected: &'a Value, language: &str) -> Vec<&'a Value> {
    inspected["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|file| file["type"] == language)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_coverage_capture_of_a_reload_names_dead_code_in_its_original_file() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, COVERED).await;

    let measured = run(
        &lab,
        AgentRequest::Measure {
            tab: Some(tab.clone()),
            kinds: vec![CaptureKind::Coverage],
            options: CaptureOptions::default(),
            reload: true,
            navigate: None,
            perform: None,
            wait_for: None,
        },
    )
    .await
    .unwrap();
    let capture = measured["captures"][0]["capture"]
        .as_str()
        .unwrap_or_else(|| panic!("{measured:#}"))
        .to_owned();
    let captured = ready(&lab, &capture).await;
    let file = captured_file(&lab, &capture).await;
    let script = inspect_coverage(&lab, &capture, COVERED_SOURCE).await;
    let inline = inspect_coverage(&lab, &capture, COVERED_INLINE).await;

    let summary = captured.summary.unwrap();
    let entry = unused_entry(&summary, COVERED_SOURCE);
    assert!(partly_used(entry) && entry["mapped"] == true, "{summary:#}");
    assert!(
        summary["js"]["mapped_pct"].as_f64() > Some(0.0),
        "{summary:#}"
    );
    assert!(
        partly_used(unused_entry(&summary, COVERED_STYLES_FILE)),
        "{summary:#}"
    );
    assert!(
        partly_used(unused_entry(&summary, COVERED_INLINE)),
        "{summary:#}"
    );
    assert!(
        of_type(&inline, "js")
            .iter()
            .any(|file| file["used_bytes"].as_u64() > Some(0)),
        "{inline:#}"
    );
    assert_eq!(script["files"][0]["file"], COVERED_SOURCE, "{script:#}");
    assert!(
        script["files"][0]["unused_functions"]
            .as_array()
            .is_some_and(|functions| functions
                .contains(&json!({ "function": DEAD_FUNCTION, "line": DEAD_LINE }))),
        "{script:#}"
    );
    for answer in [&summary, &script, &inline] {
        assert!(!answer.to_string().contains(COVERAGE_CANARY), "{answer:#}");
    }
    assert!(
        file.path.to_string_lossy().ends_with(COVERAGE_EXTENSION),
        "{file:?}"
    );
    let recorded: Value = serde_json::from_slice(&fs::read(&file.path).unwrap()).unwrap();
    assert!(
        recorded["scripts"].as_array().is_some_and(|scripts| scripts
            .iter()
            .any(|script| script["url"] == format!("{}{COVERED_SCRIPT_PATH}", lab.site))),
        "{recorded:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_coverage_capture_reads_the_stylesheets_the_page_had_before_it_started() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, COVERED).await;
    eventually(|| async {
        (evaluate(&lab, &tab, "document.title").await == COVERED_TITLE).then_some(())
    })
    .await;
    let capture = start_capture(&lab, &tab, CaptureKind::Coverage)
        .await
        .unwrap();

    evaluate(&lab, &tab, "showCovered()").await;
    let stopped = stop(&lab, &capture).await;
    let styles = inspect_coverage(&lab, &capture, COVERED_STYLES_FILE).await;

    assert_eq!(stopped.state, CaptureState::Ready);
    let summary = stopped.summary.unwrap();
    assert!(
        of_type(&styles, "css").iter().any(|file| partly_used(file)),
        "{styles:#}"
    );
    assert!(
        partly_used(unused_entry(&summary, COVERED_SOURCE)),
        "{summary:#}"
    );
}

async fn emulate(lab: &Lab, tab: &str, network: Option<NetworkSetting>, cpu: Option<f64>) -> Value {
    run(
        lab,
        AgentRequest::Emulate {
            tab: Some(tab.to_owned()),
            network,
            cpu,
            cache: None,
            reset: false,
        },
    )
    .await
    .unwrap()
}

async fn reset_emulation(lab: &Lab, tab: &str) -> Value {
    run(
        lab,
        AgentRequest::Emulate {
            tab: Some(tab.to_owned()),
            network: None,
            cpu: None,
            cache: None,
            reset: true,
        },
    )
    .await
    .unwrap()
}

fn emulating(browser: &Browser, tab: &str) -> Option<Emulation> {
    browser
        .summaries(PROJECT)
        .into_iter()
        .find(|summary| summary.id == tab)
        .unwrap()
        .emulating
}

/// What `fetch` of a page of the site answers in `tab`, as [`evaluate_attached`] reads it.
async fn fetches(browser: &Browser, tab: &str) -> Value {
    evaluate_attached(browser, tab, FETCH_SECOND_UNCACHED).await
}

/// What `expression` evaluates to in `tab`, read through a session of its own, so it reads a tab
/// the user holds too.
async fn evaluate_attached(browser: &Browser, tab: &str, expression: &str) -> Value {
    let session = CaptureSession::attach(browser, tab).await.unwrap();
    let reply = session
        .call(
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
        )
        .await
        .unwrap();
    reply["result"]["value"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_tab_fails_its_pages_fetches_until_the_emulation_is_reset() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let offline = emulate(
        &lab,
        &tab,
        Some(NetworkSetting::Preset(Preset::Offline)),
        None,
    )
    .await;
    let failed = evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await;
    let listed = emulating(&browser, &tab);
    let reset = reset_emulation(&lab, &tab).await;
    let fetched = evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await;

    assert_eq!(
        offline["network"]["preset"],
        json!("offline"),
        "{offline:#}"
    );
    assert_eq!(offline["network"]["offline"], json!(true), "{offline:#}");
    assert_eq!(offline["cpu"], Value::Null);
    assert!(offline.get("note").is_none(), "{offline:#}");
    assert_eq!(failed, json!(FETCH_REFUSED));
    assert!(listed.unwrap().network.unwrap().offline);
    assert_eq!(
        (&reset["network"], &reset["cpu"], &reset["cache"]),
        (&Value::Null, &Value::Null, &json!("enabled"))
    );
    assert_eq!(fetched, json!(FETCHED));
    assert_eq!(emulating(&browser, &tab), None);
}

/// How the agent's tab passes to the user.
enum Leaving {
    TakeOver,
    Handoff,
}

#[test_case(Leaving::TakeOver ; "taken_over")]
#[test_case(Leaving::Handoff ; "handed_off")]
#[tokio::test(flavor = "multi_thread")]
async fn a_tab_the_user_gets_loses_the_agents_emulation(leaving: Leaving) {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    emulate(
        &lab,
        &tab,
        Some(NetworkSetting::Preset(Preset::Offline)),
        Some(THROTTLED_CPU),
    )
    .await;
    assert_eq!(fetches(&browser, &tab).await, json!(FETCH_REFUSED));

    match leaving {
        Leaving::TakeOver => {
            take_over(&browser, &tab).await;
        }
        Leaving::Handoff => {
            run(
                &lab,
                AgentRequest::Handoff {
                    tab: Some(tab.clone()),
                    reason: HANDOFF_REASON.to_owned(),
                },
            )
            .await
            .unwrap();
        }
    }
    let held = emulating(&browser, &tab);
    eventually(|| async { (fetches(&browser, &tab).await == FETCHED).then_some(()) }).await;
    browser.hand_back(&tab, None).unwrap();

    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
    assert_eq!(held, None);
    assert_eq!(emulating(&browser, &tab), None);
    assert_eq!(
        evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await,
        json!(FETCHED)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cpu_throttling_shows_in_the_answer_and_status_and_keeps_the_viewers_viewport() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let (input, incoming) = mpsc::channel(INPUT_QUEUE);
    let (out, mut output) = mpsc::unbounded_channel();
    tokio::spawn(viewer::run(
        Arc::clone(&lab.supervisor),
        lab.view(),
        incoming,
        out,
    ));
    let (width, height) = VIEWER_VIEWPORT;
    for message in [
        ClientMessage::Attach {
            id: Some(tab.clone()),
        },
        ClientMessage::Resize {
            width,
            height,
            dpr: 1.0,
            mobile: false,
        },
    ] {
        input.send(message).await.unwrap();
    }
    time::timeout(DEADLINE, async {
        while let Some(sent) = output.recv().await {
            if let Outgoing::Text(text) = sent
                && let Ok(ServerMessage::Viewport { width: shown, .. }) =
                    serde_json::from_str(&text)
                && shown == width
            {
                return;
            }
        }
    })
    .await
    .expect(SCREENCAST_SENT_NOTHING);
    let shown = evaluate(&lab, &tab, VIEWPORT_WIDTH).await;

    let throttled = run(
        &lab,
        AgentRequest::Emulate {
            tab: Some(tab.clone()),
            network: None,
            cpu: Some(THROTTLED_CPU),
            cache: Some(Cache::Disabled),
            reset: false,
        },
    )
    .await
    .unwrap();
    let status = run(&lab, AgentRequest::Status).await.unwrap();
    let while_throttled = evaluate(&lab, &tab, VIEWPORT_WIDTH).await;
    let unthrottled = emulate(&lab, &tab, None, Some(1.0)).await;
    let reset = reset_emulation(&lab, &tab).await;
    let after = evaluate(&lab, &tab, VIEWPORT_WIDTH).await;

    assert_eq!(shown, json!(width));
    assert_eq!(throttled["cpu"], json!(THROTTLED_CPU), "{throttled:#}");
    assert_eq!(throttled["cache"], json!("disabled"), "{throttled:#}");
    assert_eq!(throttled["note"], json!(PROCESS_WIDE), "{throttled:#}");
    let listed = status["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["id"] == json!(tab))
        .unwrap();
    assert_eq!(
        listed["emulating"]["cpu"],
        json!(THROTTLED_CPU),
        "{listed:#}"
    );
    assert_eq!(
        listed["emulating"]["cache"],
        json!("disabled"),
        "{listed:#}"
    );
    assert_eq!(while_throttled, json!(width));
    assert_eq!(
        (&unthrottled["cpu"], &unthrottled["cache"]),
        (&Value::Null, &json!("disabled"))
    );
    assert!(unthrottled.get("note").is_none(), "{unthrottled:#}");
    assert_eq!(reset["cache"], json!("enabled"));
    assert_eq!(after, json!(width));
    assert_eq!(emulating(&browser, &tab), None);
}

/// What a route the tests add does.
enum Doing {
    Block,
    Fulfill,
    Delay(u64),
}

fn routing(tab: &str, url: &str, doing: Doing, times: Option<u32>) -> AgentRequest {
    let (block, fulfill, delay_ms) = match doing {
        Doing::Block => (true, None, None),
        Doing::Fulfill => {
            let fulfill = Fulfill {
                status: Some(MOCK_STATUS),
                headers: BTreeMap::from([(MOCK_HEADER.to_owned(), MOCK_HEADER_VALUE.to_owned())]),
                body: MOCK_BODY.to_owned(),
            };
            (false, Some(fulfill), None)
        }
        Doing::Delay(delay_ms) => (false, None, Some(delay_ms)),
    };
    AgentRequest::Route {
        tab: Some(tab.to_owned()),
        url: url.to_owned(),
        method: None,
        block,
        fulfill,
        delay_ms,
        times,
    }
}

async fn add_route(lab: &Lab, tab: &str, url: &str, doing: Doing, times: Option<u32>) -> String {
    let added = run(lab, routing(tab, url, doing, times)).await.unwrap();
    added["route"].as_str().unwrap().to_owned()
}

async fn unroute(lab: &Lab, tab: &str, route: Option<&str>) -> Value {
    run(
        lab,
        AgentRequest::Unroute {
            tab: Some(tab.to_owned()),
            route: route.map(str::to_owned),
            all: route.is_none(),
        },
    )
    .await
    .unwrap()
}

fn routes_of(browser: &Browser, tab: &str) -> Vec<RouteSummary> {
    browser
        .summaries(PROJECT)
        .into_iter()
        .find(|summary| summary.id == tab)
        .unwrap()
        .routes
}

/// The `network` row of the first request to `path` once the log holds every one of `fields`.
async fn logged(lab: &Lab, tab: &str, path: &str, fields: &[&str]) -> Value {
    eventually(|| async {
        let log = network(lab, tab, Filter::default()).await;
        log["requests"]
            .as_array()?
            .iter()
            .find(|row| row["url"].as_str().is_some_and(|url| url.ends_with(path)))
            .filter(|row| fields.iter().all(|field| !row[*field].is_null()))
            .cloned()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_block_route_fails_only_the_requests_it_matches_and_the_log_names_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let route = add_route(&lab, &tab, ROUTED_PATTERN, Doing::Block, None).await;
    let routed = evaluate(&lab, &tab, FETCH_ROUTED).await;
    let second = evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await;
    let listed = routes_of(&browser, &tab);
    let blocked = logged(&lab, &tab, ROUTED, &[BLOCKED_FIELD]).await;
    let passed = logged(&lab, &tab, SECOND, &[STATUS_FIELD]).await;

    assert_eq!(routed, json!(FETCH_REFUSED));
    assert_eq!(second, json!(FETCHED));
    assert_eq!(
        listed,
        [RouteSummary {
            id: route.clone(),
            url: ROUTED_PATTERN.to_owned(),
            method: None,
            action: RouteAction::Block,
            remaining: None,
        }]
    );
    assert_eq!(
        blocked[BLOCKED_FIELD],
        json!(format!("{ROUTE_BLOCKED} {route}")),
        "{blocked:#}"
    );
    assert_eq!(blocked[INTERCEPTED_FIELD], json!(true), "{blocked:#}");
    assert!(passed.get(INTERCEPTED_FIELD).is_none(), "{passed:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fulfill_route_answers_its_times_and_then_goes() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let route = add_route(&lab, &tab, ROUTED_PATTERN, Doing::Fulfill, Some(1)).await;
    let listed = routes_of(&browser, &tab);
    let mocked = evaluate(&lab, &tab, FETCH_ROUTED).await;
    let after = evaluate(&lab, &tab, FETCH_ROUTED).await;
    let row = logged(&lab, &tab, ROUTED, &[ROUTED_FIELD, STATUS_FIELD]).await;

    assert_eq!(listed[0].remaining, Some(1));
    assert_eq!(mocked, json!(MOCKED));
    assert!(
        after.as_str().unwrap().starts_with(UNMOCKED_PREFIX),
        "{after}"
    );
    assert_eq!(routes_of(&browser, &tab), []);
    assert_eq!(row[STATUS_FIELD], json!(MOCK_STATUS), "{row:#}");
    assert_eq!(row[INTERCEPTED_FIELD], json!(true), "{row:#}");
    assert_eq!(
        row[ROUTED_FIELD],
        json!(format!("{ROUTE_FULFILLED} {route} with {MOCK_STATUS}")),
        "{row:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delay_route_holds_the_request_back_then_lets_it_go_on() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();

    let route = add_route(
        &lab,
        &tab,
        ROUTED_PATTERN,
        Doing::Delay(ROUTE_DELAY_MS),
        None,
    )
    .await;
    let took = evaluate(&lab, &tab, TIME_ROUTED).await;
    let held = browser.held_back(&tab);
    let row = logged(&lab, &tab, ROUTED, &[ROUTED_FIELD, STATUS_FIELD]).await;
    let left = unroute(&lab, &tab, Some(&route)).await;

    assert!(took.as_f64().unwrap() >= DELAYED_AT_LEAST_MS, "{took}");
    assert_eq!(held, 0);
    assert_eq!(row[STATUS_FIELD], json!(200), "{row:#}");
    assert!(
        row[ROUTED_FIELD]
            .as_str()
            .unwrap()
            .ends_with(route.as_str()),
        "{row:#}"
    );
    assert_eq!(left["routes"], json!([]));
    assert_eq!(routes_of(&browser, &tab), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_a_policy_blocks_stays_blocked_whatever_a_route_says() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    lab.block(SECOND);

    add_route(&lab, &tab, SECOND_PATTERN, Doing::Fulfill, None).await;
    add_route(&lab, &tab, ROUTED_PATTERN, Doing::Fulfill, None).await;
    let second = evaluate(&lab, &tab, FETCH_SECOND).await;
    let routed = evaluate(&lab, &tab, FETCH_ROUTED).await;
    let row = logged(&lab, &tab, SECOND, &[BLOCKED_FIELD]).await;

    assert_eq!(second, json!(FETCH_BLOCKED));
    assert_eq!(routed, json!(MOCKED));
    assert_eq!(row[BLOCKED_FIELD], json!(AGENT_POLICY), "{row:#}");
    assert!(row.get(ROUTED_FIELD).is_none(), "{row:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_delay_route_lets_the_request_it_holds_go_on_at_once() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let route = add_route(&lab, &tab, ROUTED_PATTERN, Doing::Delay(MAX_DELAY_MS), None).await;

    evaluate(&lab, &tab, START_ROUTED).await;
    eventually(|| async { (browser.held_back(&tab) == 1).then_some(()) }).await;
    let started = Instant::now();
    let left = unroute(&lab, &tab, Some(&route)).await;
    let answered = evaluate(&lab, &tab, ROUTED_ANSWER).await;

    assert!(started.elapsed() < DEADLINE);
    assert_eq!(left["routes"], json!([]));
    assert_eq!(answered, json!(200));
    assert_eq!(browser.held_back(&tab), 0);
    assert_eq!(
        evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await,
        json!(FETCHED)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_tab_while_a_delay_route_holds_a_request_answers_it() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    add_route(&lab, &tab, ROUTED_PATTERN, Doing::Delay(MAX_DELAY_MS), None).await;
    evaluate(&lab, &tab, START_ROUTED).await;
    eventually(|| async { (browser.held_back(&tab) == 1).then_some(()) }).await;

    let closed = browser.close_tab(&tab).await;
    eventually(|| async {
        (!browser
            .summaries(PROJECT)
            .iter()
            .any(|summary| summary.id == tab))
        .then_some(())
    })
    .await;
    let other = open(&lab, LAB).await;

    assert_eq!(closed, Ok(()));
    assert_eq!(browser.held_back(&tab), 0);
    assert_eq!(
        evaluate(&lab, &other, FETCH_ROUTED)
            .await
            .as_str()
            .map(|text| text.starts_with(UNMOCKED_PREFIX)),
        Some(true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_stay_through_the_users_takeover_until_the_agent_removes_them() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    let route = add_route(&lab, &tab, SECOND_PATTERN, Doing::Block, None).await;

    take_over(&browser, &tab).await;
    let held = routes_of(&browser, &tab);
    let fetched_while_held = fetches(&browser, &tab).await;
    browser.hand_back(&tab, None).unwrap();
    let left = unroute(&lab, &tab, None).await;

    assert_eq!(
        held.iter()
            .map(|listed| listed.id.as_str())
            .collect::<Vec<_>>(),
        [route.as_str()]
    );
    assert_eq!(fetched_while_held, json!(FETCH_REFUSED));
    assert_eq!(left["routes"], json!([]));
    assert_eq!(routes_of(&browser, &tab), []);
    assert_eq!(
        evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await,
        json!(FETCHED)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_clears_the_agents_emulation_and_routes_and_leaves_it_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = open(&lab, LAB).await;
    let browser = lab.supervisor.current().unwrap();
    emulate(
        &lab,
        &tab,
        Some(NetworkSetting::Preset(Preset::Offline)),
        Some(THROTTLED_CPU),
    )
    .await;
    add_route(&lab, &tab, SECOND_PATTERN, Doing::Block, None).await;
    let refused = evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await;

    let cleared = (
        browser.clear_emulation(&tab).await,
        browser.clear_routes(&tab).await,
    );

    assert_eq!(refused, json!(FETCH_REFUSED));
    assert_eq!(cleared, (Ok(()), Ok(())));
    assert_eq!(emulating(&browser, &tab), None);
    assert_eq!(routes_of(&browser, &tab), []);
    assert_eq!(browser.owner(&tab), Some(Owner::Agent));
    assert_eq!(
        evaluate(&lab, &tab, FETCH_SECOND_UNCACHED).await,
        json!(FETCHED)
    );
    assert_eq!(
        browser.clear_routes(UNKNOWN_TAB).await,
        Err(BrowserError::NoTab(UNKNOWN_TAB.to_owned()))
    );
}

/// What `inWorker` or `inFrame` of [`WORKERS_PAGE`] answers to `message`.
fn handing(asked: &str, message: &str) -> String {
    format!("{asked}('{message}')")
}

/// A tab on [`WORKERS_PAGE`] once its frame's worker answered.
async fn workers_tab(lab: &Lab, incognito: bool) -> String {
    let tab = match incognito {
        true => open_incognito(lab, WORKERS).await,
        false => open(lab, WORKERS).await,
    };
    evaluates_to(lab, &tab, FRAME_READY, WORKERS_DATA_FETCHED).await;
    tab
}

#[tokio::test(flavor = "multi_thread")]
async fn the_requests_of_a_tabs_workers_and_frames_of_other_sites_reach_its_log_with_bodies() {
    let Some(lab) = lab() else { return };
    let tab = workers_tab(&lab, false).await;
    let browser = lab.supervisor.current().unwrap();

    let from_worker = evaluate(&lab, &tab, &handing(IN_WORKER, WORKER_DATA)).await;
    let from_frame = evaluate(&lab, &tab, &handing(IN_FRAME, FRAME_DATA)).await;
    let targets = browser
        .attach(&tab)
        .await
        .unwrap()
        .call("Target.getTargets", json!({}))
        .await
        .unwrap();
    let worker_row = logged(&lab, &tab, WORKER_DATA, &[STATUS_FIELD, MS_FIELD]).await;
    let frame_row = logged(&lab, &tab, FRAME_DATA, &[STATUS_FIELD, MS_FIELD]).await;
    let worker_body = request_with_body(&lab, &tab, &worker_row["id"]).await;
    let frame_body = request_with_body(&lab, &tab, &frame_row["id"]).await;
    let log = network(&lab, &tab, Filter::default()).await;

    assert_eq!(
        (from_worker, from_frame),
        (json!(WORKERS_DATA_FETCHED), json!(WORKERS_DATA_FETCHED))
    );
    assert!(
        targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|info| info["type"] == IFRAME_TARGET
                && info["url"]
                    .as_str()
                    .is_some_and(|url| url.ends_with(WORKERS_FRAME))),
        "{targets:#}"
    );
    assert_eq!(
        (&worker_row[TARGET_FIELD], &frame_row[TARGET_FIELD]),
        (&json!("worker"), &json!("frame"))
    );
    assert_eq!(
        (&worker_body["body"]["text"], &frame_body["body"]["text"]),
        (&json!(WORKERS_DATA_BODY), &json!(WORKERS_DATA_BODY)),
        "{worker_body:#} {frame_body:#}"
    );
    assert_eq!(worker_body["request"][TARGET_FIELD], json!("worker"));
    assert!(row(&log, WORKERS).get(TARGET_FIELD).is_none(), "{log:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn policies_and_routes_hold_the_requests_of_a_tabs_workers_and_frames_of_other_sites() {
    let Some(lab) = lab() else { return };
    let tab = workers_tab(&lab, true).await;
    let browser = lab.supervisor.current().unwrap();
    let asked = [
        handing(IN_WORKER, SECOND),
        handing(IN_FRAME, SECOND),
        handing(IN_WORKER, ROUTED),
        handing(IN_FRAME, ROUTED),
    ];
    let held = json!([FETCH_BLOCKED, FETCH_BLOCKED, MOCKED, MOCKED]);

    lab.block(SECOND);
    add_route(&lab, &tab, ROUTED_PATTERN, Doing::Fulfill, None).await;
    let mut running = Vec::new();
    for expression in &asked {
        running.push(evaluate(&lab, &tab, expression).await);
    }
    let loaded = evaluate(&lab, &tab, "performance.timeOrigin").await;
    browser
        .navigate(&tab, &format!("{}{WORKERS}", lab.site))
        .await
        .unwrap();
    let reloaded = format!("performance.timeOrigin > {loaded} ? {FRAME_READY} : false");
    evaluates_to(&lab, &tab, &reloaded, WORKERS_DATA_FETCHED).await;
    let mut started = Vec::new();
    for expression in &asked {
        started.push(evaluate(&lab, &tab, expression).await);
    }
    let blocked = logged(&lab, &tab, SECOND, &[BLOCKED_FIELD]).await;

    assert_eq!(json!(running), held);
    assert_eq!(json!(started), held);
    assert_eq!(blocked[BLOCKED_FIELD], json!(AGENT_POLICY), "{blocked:#}");
}

/// [`START_UNSEEN`] as a string in a page's code, reaching for `other`.
fn starting(other: &Recorder) -> String {
    json!(START_UNSEEN.replace(OTHER_SITE, &other.site)).to_string()
}

/// What [`START_UNSEEN`] starts everywhere on [`REALMS_PAGE`] while no policy holds the tab.
fn everything() -> Value {
    let (document, worker) = (UNSEEN_IN_A_DOCUMENT, UNSEEN_IN_A_WORKER);
    json!([document, worker, document, worker])
}

/// What it starts there while a policy holds the tab.
fn nothing() -> Value {
    json!([[], [], [], []])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_under_a_policy_starts_nothing_interception_never_sees() {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    lab.block(SECOND);
    let tab = open(&lab, REALMS).await;

    let started = evaluate(&lab, &tab, &format!("everywhere({})", starting(&other))).await;

    assert_eq!(started, nothing());
    assert_eq!(other.connections(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_under_a_policy_asks_no_site_for_a_sign_in() {
    let Some(lab) = lab() else { return };
    let other = Recorder::new(Vec::new());
    let sign_in = SIGN_IN.replace(OTHER_SITE, &other.site);
    lab.block(SECOND);
    let tab = open(&lab, REALMS).await;

    for asking in [&*sign_in, MAKE_A_CREDENTIAL] {
        let answer = evaluate(&lab, &tab, &format!("{asking}.catch(String)")).await;
        assert!(
            answer.as_str().unwrap().starts_with(TAKEN_FROM_THE_PAGE),
            "{answer}"
        );
    }
    assert_eq!(evaluate(&lab, &tab, SIGN_INS_OFFERED).await, json!([]));
    assert_eq!(other.connections(), 0);

    lab.hold_to(None);
    run(&lab, navigating(&tab, &format!("{}{REALMS}", lab.site)))
        .await
        .unwrap();
    evaluate(&lab, &tab, &format!("void {sign_in}")).await;
    eventually(|| async { (other.connections() > 0).then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_tab_starts_nothing_interception_never_sees_once_a_policy_holds_it() {
    let Some(lab) = lab() else { return };
    let start = format!("everywhere({})", starting(&Recorder::new(Vec::new())));
    let starts =
        async |tab, expected| (evaluate(&lab, tab, &start).await == expected).then_some(());
    let tab = open(&lab, REALMS).await;
    eventually(|| starts(&tab, everything())).await;

    lab.block(SECOND);
    eventually(|| starts(&tab, nothing())).await;

    lab.hold_to(None);
    run(&lab, navigating(&tab, &format!("{}{REALMS}", lab.site)))
        .await
        .unwrap();
    eventually(|| starts(&tab, everything())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_the_user_loads_in_a_tab_they_control_starts_what_it_likes() {
    let Some(lab) = lab() else { return };
    let start = format!("everywhere({})", starting(&Recorder::new(Vec::new())));
    lab.block(SECOND);
    let tab = open(&lab, REALMS).await;
    let browser = lab.supervisor.current().unwrap();
    let starts = async |expected| {
        (evaluate_attached(&browser, &tab, &start).await == expected).then_some(())
    };

    take_over(&browser, &tab).await;
    browser
        .navigate(&tab, &format!("{}{REALMS}", lab.site))
        .await
        .unwrap();
    eventually(|| starts(everything())).await;

    browser.hand_back(&tab, None).unwrap();
    eventually(|| starts(nothing())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cpu_capture_names_the_hot_function_of_a_worker_beside_the_pages_profile() {
    let Some(lab) = lab() else { return };
    let tab = workers_tab(&lab, false).await;

    let capture = start_cpu(&lab, &tab).await.unwrap();
    let burnt = evaluate(&lab, &tab, &handing(IN_WORKER, BURN_MESSAGE)).await;
    let stopped = stop(&lab, &capture).await;

    assert_eq!(burnt, json!("true"));
    let summary = stopped.summary.expect("a ready capture has a summary");
    let threads = summary["threads"].as_array().unwrap();
    assert!(
        threads.iter().any(|thread| thread[TARGET_FIELD] == "worker"
            && thread["self"][0]["function"] == WORKER_HOT_FUNCTION),
        "{summary:#}"
    );
    assert!(
        threads.iter().any(|thread| thread[TARGET_FIELD] == "frame"
            && thread["url"]
                .as_str()
                .is_some_and(|url| url.ends_with(WORKERS_FRAME))),
        "{summary:#}"
    );
    assert_eq!(summary["threads_left_out"], json!(0), "{summary:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_worker_a_tabs_page_registers_runs_without_the_tab() {
    let Some(lab) = lab() else { return };
    let tab = workers_tab(&lab, false).await;

    assert_eq!(
        evaluate(&lab, &tab, REGISTER_SERVICE_WORKER).await,
        json!(SERVICE_WORKER_ACTIVE)
    );
}
