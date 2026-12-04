//! Drawing exports: a deck of slides printed to PDF or drawn as PNGs in a throwaway tab of the
//! project's browser. The tab loads the web UI's print page from a synthetic origin, whose every
//! request this module answers: the page and the built files it loads from the server's assets,
//! and the deck as data from `/deck.json`. Anything else the page asks for is refused.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpSocket;
use tokio::sync::{Semaphore, SemaphorePermit, mpsc, oneshot};
use tokio::time::{self, Instant};
use url::Url;

use crate::BrowserError;
use crate::cdp::{Cdp, Event};
use crate::render::{Theme, Throwaway};
use crate::tabs::Browser;

/// The print page's origin, which never resolves: the tab's Fetch handler answers each request.
pub const PRINT_ORIGIN: &str = "https://print.caudra.invalid";
/// The print page in the web UI's build, and where the tab loads it.
pub const ENTRY: &str = "drawing-print.html";
/// Where the built files the print page loads live in the web UI's build.
pub const ASSETS: &str = "assets/";
const DECK_PATH: &str = "/deck.json";
/// The print page runs only the web UI's own scripts, in a sandbox that opens no popup, dialog or
/// form and starts no worker. It may style itself and its slides, loads nothing but its own files
/// and the images it makes, and fetches the deck from its own origin.
pub const PRINT_CSP: &str = "sandbox allow-scripts allow-same-origin; default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; img-src 'self' data: blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-src 'none'; object-src 'none'";
const MIB: usize = 1024 * 1024;
/// The largest drawing a deck is exported from, as the `drawing` module and the workbench bound it.
pub const MAX_DECK_BYTES: usize = 16 * MIB;
/// The largest drawing a deck is exported from, in the base64 a terminal sends it in.
pub const MAX_ENCODED_DECK_BYTES: usize = MAX_DECK_BYTES.div_ceil(3) * 4;
/// The most pages one export holds, as the print page bounds them (`MAX_PAGES` in its
/// `drawing-print.ts`).
pub const MAX_PAGES: usize = 200;
/// The highest step a slide waits for.
pub const MAX_STEP: u32 = 99;
/// The most bytes one export answers with: a PDF, or every PNG together. In base64 it stays within
/// what a terminal reads of the server's answer.
pub const MAX_EXPORT_BYTES: usize = 40 * MIB;
/// The most pixels one PNG holds: a larger slide is drawn smaller, keeping its shape.
pub const MAX_PNG_PIXELS: u32 = 4096 * 4096;
/// The widest viewport PNGs are captured in: a wider slide is captured beyond it.
const MAX_VIEWPORT_WIDTH: u32 = 8192;
/// How long one export may take from when [`admit`] let it in: starting the browser, the print
/// page's drawing and the capture. A terminal's browser call waits longer.
pub const EXPORT_DEADLINE: Duration = Duration::from_secs(90);
/// The exports that run at once across the server. A project runs one at a time, and an export past
/// either bound is refused rather than queued.
pub const MAX_RUNNING: usize = 2;
const READY_POLL: Duration = Duration::from_millis(100);
const CALL_DEADLINE: Duration = Duration::from_secs(60);
const READY: &str = "true";
const FAILED: &str = "error";
const READY_STATE: &str = "document.documentElement.dataset.ready || ''";
const PRINTED: &str = "JSON.stringify(window.caudraPrint ?? null)";
const DEFAULT_VIEWPORT: (u32, u32) = (1920, 1080);
const HTTP_OK: u16 = 200;
const BLOCKED: &str = "BlockedByClient";
const JSON_TYPE: &str = "application/json";
const OUTLINE_PARAMS: [&str; 2] = ["generateTaggedPDF", "generateDocumentOutline"];
const RETURN_AS_STREAM: &str = "ReturnAsStream";
/// How much of the printed PDF one read of its stream takes.
const STREAM_CHUNK: usize = MIB;
const MAX_SLUG: usize = 40;
const UNTITLED: &str = "slide";
pub const EXPORT_NEEDS_SERVER: &str =
    "drawing exports run in `caudra serve`, which holds the print page";
pub const EXPORT_BUSY: &str = "another drawing export is running; try again once it finishes";
pub const NO_SLIDES: &str = "slides must name at least one slide";
pub const SLIDE_NUMBERS: &str = "slides are numbered from 1, in the order Present shows them";
pub const REPEATED_SLIDE: &str = "slides names a slide more than once";
pub const STEPS_OR_STEP: &str = "give `steps` for every step or `step` for one, not both";
pub const HANDOUT_IS_PDF: &str = "a handout with notes exports only as PDF";
pub const NOT_TEXT: &str = "the drawing is not UTF-8 text";
/// What an export of a deck that shows no slide answers, as the print page says it.
pub const NO_PAGES: &str = "the drawing has no slides to export";
pub static STEP_RANGE: LazyLock<String> =
    LazyLock::new(|| format!("step must be a whole number from 0 to {MAX_STEP}"));
pub static TOO_MANY_SLIDES: LazyLock<String> =
    LazyLock::new(|| format!("an export holds at most {MAX_PAGES} pages"));
pub static DECK_TOO_LARGE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "the drawing is over the {} MiB an export reads",
        MAX_DECK_BYTES / MIB
    )
});
pub static EXPORT_TOO_LARGE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "the export would be over {} MiB; export fewer slides or steps",
        MAX_EXPORT_BYTES / MIB
    )
});
pub static EXPORT_TIMED_OUT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "the export took over {} seconds; export fewer slides or steps",
        EXPORT_DEADLINE.as_secs()
    )
});
const NOT_PRINTED: &str = "the print page did not get ready";
pub const PAGE_FAILED: &str = "the print page failed";
pub const MISSING_ASSET: &str = "the print page asked for a file this build of the web UI lacks";
const NO_PROXY: &str = "the export could not close its tab off from the network";
const NO_PDF: &str = "the browser answered without a PDF";
const NO_IMAGE: &str = "the browser answered without an image";

static ADMISSION: Admission = Admission::new(MAX_RUNNING);

/// Who exports now: at most `running` exports at once, one per project.
struct Admission {
    running: Semaphore,
    projects: Mutex<BTreeSet<String>>,
}

impl Admission {
    const fn new(running: usize) -> Self {
        Self {
            running: Semaphore::const_new(running),
            projects: Mutex::new(BTreeSet::new()),
        }
    }

    fn admit(&self, project: &str) -> Result<Slot<'_>, BrowserError> {
        let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        if projects.contains(project) {
            return Err(BrowserError::ExportBusy);
        }
        let turn = self
            .running
            .try_acquire()
            .map_err(|_| BrowserError::ExportBusy)?;
        projects.insert(project.to_owned());
        Ok(Slot {
            admission: self,
            _turn: turn,
            project: project.to_owned(),
            deadline: Instant::now() + EXPORT_DEADLINE,
        })
    }
}

/// An export's place among those running, held until it drops, and the deadline that started when
/// it was taken.
pub struct Slot<'a> {
    admission: &'a Admission,
    _turn: SemaphorePermit<'a>,
    project: String,
    deadline: Instant,
}

impl Slot<'_> {
    /// What `work` answers, or [`EXPORT_TIMED_OUT`] once the slot's deadline passed.
    pub async fn within<T, E: From<BrowserError>>(
        &self,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        time::timeout_at(self.deadline, work)
            .await
            .unwrap_or_else(|_| Err(BrowserError::Refused(EXPORT_TIMED_OUT.clone()).into()))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.admission
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.project);
    }
}

/// A place for an export of project `project`, taken before the export reads or starts anything,
/// or [`BrowserError::ExportBusy`] at once while the project exports already or [`MAX_RUNNING`]
/// exports run.
pub fn admit(project: &str) -> Result<Slot<'static>, BrowserError> {
    ADMISSION.admit(project)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    #[default]
    Pdf,
    Png,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notes {
    #[default]
    None,
    /// Each slide's speaker notes below it.
    Handout,
}

/// What an export holds, as the print page takes it: the slides by their number in Present,
/// every one when left out; every step of each slide, or only `step`, else each slide whole; the
/// theme; the notes; and the format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slides: Option<Vec<u32>>,
    #[serde(default)]
    pub steps: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub notes: Notes,
    #[serde(default)]
    pub format: ExportFormat,
}

impl ExportOptions {
    pub fn checked(self) -> Result<Self, String> {
        let refusal = match &self.slides {
            Some(slides) if slides.is_empty() => Some(NO_SLIDES),
            Some(slides) if slides.contains(&0) => Some(SLIDE_NUMBERS),
            Some(slides) if slides.len() > MAX_PAGES => Some(TOO_MANY_SLIDES.as_str()),
            Some(slides) if !all_different(slides) => Some(REPEATED_SLIDE),
            _ if self.steps && self.step.is_some() => Some(STEPS_OR_STEP),
            _ if self.step.is_some_and(|step| step > MAX_STEP) => Some(STEP_RANGE.as_str()),
            _ if self.notes == Notes::Handout && self.format == ExportFormat::Png => {
                Some(HANDOUT_IS_PDF)
            }
            _ => None,
        };
        match refusal {
            Some(refusal) => Err(refusal.to_owned()),
            None => Ok(self),
        }
    }
}

fn all_different(slides: &[u32]) -> bool {
    let mut seen = HashSet::with_capacity(slides.len());
    slides.iter().all(|slide| seen.insert(slide))
}

/// One page of an export: the slide by its number in Present, its title, the step it shows, null
/// for a slide without steps, and its size in pixels; for a PNG export, the PNG in base64. A
/// slide that draws placeholders for what it cannot draw, such as an image the file does not
/// hold, says so in `left_out`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedPage {
    pub number: u32,
    pub title: String,
    pub step: Option<u32>,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}

/// What an export made: its pages, and for a PDF export the PDF in base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exported {
    pub pages: Vec<ExportedPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<String>,
}

impl ExportedPage {
    /// The page's PNG file name: its slide's number two digits wide, its title as a slug, and
    /// the step it shows, if any, such as `03-results-2.png`.
    pub fn png_name(&self) -> String {
        let mut slug = String::new();
        for character in self.title.chars().flat_map(char::to_lowercase) {
            match character.is_ascii_alphanumeric() {
                true => slug.push(character),
                false if !slug.is_empty() && !slug.ends_with('-') => slug.push('-'),
                false => {}
            }
            if slug.len() == MAX_SLUG {
                break;
            }
        }
        let slug = match slug.trim_end_matches('-') {
            "" => UNTITLED,
            slug => slug,
        };
        match self.step {
            Some(step) => format!("{:02}-{slug}-{step}.png", self.number),
            None => format!("{:02}-{slug}.png", self.number),
        }
    }
}

/// A file of the web UI's build: its content type and bytes.
pub struct Asset {
    pub content_type: &'static str,
    pub bytes: Cow<'static, [u8]>,
}

/// The web UI's built files by their path in the build, such as `assets/print-1a2b.js`.
pub type PrintAssets = Arc<dyn Fn(&str) -> Option<Asset> + Send + Sync>;

/// A page the print page reports once ready.
#[derive(Debug, Deserialize)]
struct Printed {
    id: String,
    number: u32,
    title: String,
    step: Option<u32>,
    width: u32,
    height: u32,
    #[serde(default, rename = "leftOut")]
    left_out: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Report {
    Pages { pages: Vec<Printed> },
    Failed { error: String },
}

/// What the tab asks the Fetch handler for.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    Entry,
    Deck,
    Asset(String),
    Denied,
}

/// What a request for `url` gets: the print page, the deck, a built file, or a refusal for
/// anything off the print origin or outside the build's assets.
fn route(url: &str) -> Route {
    let Ok(url) = Url::parse(url) else {
        return Route::Denied;
    };
    if url.origin().ascii_serialization() != PRINT_ORIGIN || url.query().is_some() {
        return Route::Denied;
    }
    match url.path() {
        "/" => Route::Entry,
        DECK_PATH => Route::Deck,
        path => match path.strip_prefix('/') {
            Some(ENTRY) => Route::Entry,
            Some(asset) if asset.starts_with(ASSETS) => Route::Asset(asset.to_owned()),
            _ => Route::Denied,
        },
    }
}

/// The drawing file a terminal sends in base64, as text, refused past [`MAX_DECK_BYTES`] before it
/// is decoded.
pub fn drawing_text(encoded: &str) -> Result<String, BrowserError> {
    let too_large = || BrowserError::Refused(DECK_TOO_LARGE.clone());
    if encoded.len() > MAX_ENCODED_DECK_BYTES {
        return Err(too_large());
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| BrowserError::Refused(error.to_string()))?;
    if bytes.len() > MAX_DECK_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|_| BrowserError::Refused(NOT_TEXT.to_owned()))
}

/// Exports the deck the drawing file `drawing` holds under `options`, with the print page and its
/// files from `assets`, in a throwaway tab of `browser`. Callers run it within the [`Slot`] that
/// [`admit`] gave them.
pub async fn export(
    browser: &Browser,
    assets: PrintAssets,
    drawing: &str,
    options: ExportOptions,
) -> Result<Exported, BrowserError> {
    let options = options.checked().map_err(BrowserError::Refused)?;
    if drawing.len() > MAX_DECK_BYTES {
        return Err(BrowserError::Refused(DECK_TOO_LARGE.clone()));
    }
    let deck = json!({ "text": drawing, "options": options }).to_string();
    exported(browser, assets, deck, options.format).await
}

async fn exported(
    browser: &Browser,
    assets: PrintAssets,
    deck: String,
    format: ExportFormat,
) -> Result<Exported, BrowserError> {
    let cdp = &browser.cdp;
    let (_refuser, proxy) =
        refusing_port().map_err(|error| BrowserError::Refused(format!("{NO_PROXY}: {error}")))?;
    let (sender, events) = mpsc::unbounded_channel();
    let (throwaway, _) = Throwaway::open(browser, sender, Some(proxy)).await?;
    let session = throwaway.session().to_owned();
    let (loaded, load) = oneshot::channel();
    let (failed, mut failures) = mpsc::unbounded_channel();
    tokio::spawn(serve_print(
        Arc::clone(cdp),
        session.clone(),
        assets,
        STANDARD.encode(deck),
        events,
        Signals { loaded, failed },
    ));
    let session = Some(session.as_str());
    let (width, height) = DEFAULT_VIEWPORT;
    for (method, params) in [
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        (
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
        ),
        (
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false }),
        ),
    ] {
        cdp.call(method, params, session).await?;
    }
    let navigated = cdp
        .call_within(
            "Page.navigate",
            json!({ "url": format!("{PRINT_ORIGIN}/{ENTRY}") }),
            session,
            CALL_DEADLINE,
        )
        .await?;
    if let Some(error) = navigated["errorText"]
        .as_str()
        .filter(|error| !error.is_empty())
    {
        return Err(BrowserError::Refused(format!(
            "the print page did not load: {error}"
        )));
    }
    let printed = tokio::select! {
        printed = async {
            let _ = load.await;
            ready(cdp, session).await
        } => printed?,
        Some(failure) = failures.recv() => return Err(BrowserError::Refused(failure)),
    };
    if printed.is_empty() {
        return Err(BrowserError::Refused(NO_PAGES.to_owned()));
    }
    let mut pages: Vec<ExportedPage> = printed
        .iter()
        .map(|page| ExportedPage {
            number: page.number,
            title: page.title.clone(),
            step: page.step,
            width: page.width,
            height: page.height,
            png: None,
            left_out: page.left_out.clone(),
        })
        .collect();
    let pdf = match format {
        ExportFormat::Pdf => Some(pdf(cdp, session).await?),
        ExportFormat::Png => {
            pngs(cdp, session, &printed, &mut pages).await?;
            None
        }
    };
    drop(throwaway);
    Ok(Exported { pages, pdf })
}

/// A loopback port nothing listens on while the socket lives, so a connection to it is refused:
/// the print tab's proxy, which keeps whatever the Fetch handler does not answer off the network.
fn refusing_port() -> io::Result<(TcpSocket, SocketAddr)> {
    let socket = TcpSocket::new_v4()?;
    socket.bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let address = socket.local_addr()?;
    Ok((socket, address))
}

/// The pages the print page printed, once it says it is ready, or why it failed.
async fn ready(cdp: &Cdp, session: Option<&str>) -> Result<Vec<Printed>, BrowserError> {
    loop {
        let state = evaluate(cdp, session, READY_STATE).await?;
        match state.as_str() {
            Some(READY | FAILED) => break,
            _ => time::sleep(READY_POLL).await,
        }
    }
    let report = evaluate(cdp, session, PRINTED).await?;
    let report: Option<Report> = report
        .as_str()
        .and_then(|report| serde_json::from_str(report).ok());
    match report {
        Some(Report::Pages { pages }) => Ok(pages),
        Some(Report::Failed { error }) => Err(BrowserError::Refused(error)),
        None => Err(BrowserError::Refused(NOT_PRINTED.to_owned())),
    }
}

async fn evaluate(
    cdp: &Cdp,
    session: Option<&str>,
    expression: &str,
) -> Result<Value, BrowserError> {
    let evaluated = cdp
        .call_within(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
            session,
            CALL_DEADLINE,
        )
        .await?;
    Ok(evaluated["result"]["value"].clone())
}

/// The page printed to PDF at the sizes its CSS pages name, with an outline of its headings where
/// the browser makes one: a Chromium that refuses the outline's parameters prints without them.
/// The PDF comes as a stream, read until it ends or passes [`MAX_EXPORT_BYTES`].
async fn pdf(cdp: &Cdp, session: Option<&str>) -> Result<String, BrowserError> {
    let mut params = json!({
        "preferCSSPageSize": true,
        "printBackground": true,
        "transferMode": RETURN_AS_STREAM,
    });
    for name in OUTLINE_PARAMS {
        params[name] = json!(true);
    }
    let printed = match cdp
        .call_within("Page.printToPDF", params.clone(), session, CALL_DEADLINE)
        .await
    {
        Err(error) if names_outline(&error.to_string()) => {
            tracing::debug!(%error, "printing with an outline was refused");
            for name in OUTLINE_PARAMS {
                params.as_object_mut().map(|params| params.remove(name));
            }
            cdp.call_within("Page.printToPDF", params, session, CALL_DEADLINE)
                .await?
        }
        printed => printed?,
    };
    let stream = printed["stream"]
        .as_str()
        .ok_or(BrowserError::Refused(NO_PDF.to_owned()))?;
    let read = read_stream(cdp, session, stream, MAX_EXPORT_BYTES).await;
    cdp.notify("IO.close", json!({ "handle": stream }), session);
    Ok(STANDARD.encode(read?))
}

fn names_outline(error: &str) -> bool {
    OUTLINE_PARAMS.iter().any(|name| error.contains(name))
}

/// The bytes of the stream `handle`, refused with [`EXPORT_TOO_LARGE`] once they pass `limit`.
async fn read_stream(
    cdp: &Cdp,
    session: Option<&str>,
    handle: &str,
    limit: usize,
) -> Result<Vec<u8>, BrowserError> {
    let mut bytes = Vec::new();
    loop {
        let chunk = cdp
            .call_within(
                "IO.read",
                json!({ "handle": handle, "size": STREAM_CHUNK }),
                session,
                CALL_DEADLINE,
            )
            .await?;
        let data = chunk["data"].as_str().unwrap_or_default();
        match chunk["base64Encoded"].as_bool() {
            Some(true) => bytes.extend(
                STANDARD
                    .decode(data)
                    .map_err(|error| BrowserError::Refused(format!("{NO_PDF}: {error}")))?,
            ),
            _ => bytes.extend_from_slice(data.as_bytes()),
        }
        if bytes.len() > limit {
            return Err(BrowserError::Refused(EXPORT_TOO_LARGE.clone()));
        }
        if chunk["eof"].as_bool().unwrap_or(true) {
            return Ok(bytes);
        }
    }
}

/// Captures each printed page as a PNG of its slide's size, drawn smaller when it holds over
/// [`MAX_PNG_PIXELS`].
async fn pngs(
    cdp: &Cdp,
    session: Option<&str>,
    printed: &[Printed],
    pages: &mut [ExportedPage],
) -> Result<(), BrowserError> {
    let widest = printed
        .iter()
        .map(|page| page.width)
        .max()
        .unwrap_or(1)
        .min(MAX_VIEWPORT_WIDTH);
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": widest, "height": DEFAULT_VIEWPORT.1, "deviceScaleFactor": 1, "mobile": false }),
        session,
    )
    .await?;
    let mut encoded = 0;
    for (page, exported) in printed.iter().zip(pages) {
        let place = evaluate(
            cdp,
            session,
            &format!(
                "(() => {{ const box = document.getElementById({}).getBoundingClientRect(); return [box.left + scrollX, box.top + scrollY] }})()",
                json!(page.id)
            ),
        )
        .await?;
        let scale = png_scale(page.width, page.height);
        let shot = cdp
            .call_within(
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "clip": { "x": place[0], "y": place[1], "width": page.width, "height": page.height, "scale": scale },
                    "captureBeyondViewport": true,
                }),
                session,
                CALL_DEADLINE,
            )
            .await?;
        let png = shot["data"]
            .as_str()
            .ok_or(BrowserError::Refused(NO_IMAGE.to_owned()))?;
        encoded += png.len();
        within_limit(encoded)?;
        exported.width = scaled(page.width, scale);
        exported.height = scaled(page.height, scale);
        exported.png = Some(png.to_owned());
    }
    Ok(())
}

/// How much a slide of `width` by `height` pixels shrinks to hold at most [`MAX_PNG_PIXELS`].
fn png_scale(width: u32, height: u32) -> f64 {
    let pixels = f64::from(width) * f64::from(height);
    (f64::from(MAX_PNG_PIXELS) / pixels).sqrt().min(1.0)
}

fn scaled(side: u32, scale: f64) -> u32 {
    ((f64::from(side) * scale).round() as u32).max(1)
}

/// Refuses base64 of `encoded` bytes that decodes to over [`MAX_EXPORT_BYTES`].
fn within_limit(encoded: usize) -> Result<(), BrowserError> {
    match encoded / 4 * 3 > MAX_EXPORT_BYTES {
        true => Err(BrowserError::Refused(EXPORT_TOO_LARGE.clone())),
        false => Ok(()),
    }
}

/// What the print tab's handler tells the export: that the page loaded, and why it failed when a
/// script threw or the page asked for a built file the web UI lacks.
struct Signals {
    loaded: oneshot::Sender<()>,
    failed: mpsc::UnboundedSender<String>,
}

/// Answers the tab's requests as [`route`] sends them: the print page under [`PRINT_CSP`], the
/// deck, and the built files `assets` holds; everything else is refused. Dismisses dialogs and
/// tells `signals` of the load and of failures. Ends when the tab's events stop.
async fn serve_print(
    cdp: Arc<Cdp>,
    session: String,
    assets: PrintAssets,
    deck: String,
    mut events: mpsc::UnboundedReceiver<Event>,
    Signals { loaded, failed }: Signals,
) {
    let session = Some(session.as_str());
    let mut loaded = Some(loaded);
    while let Some(event) = events.recv().await {
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Fetch.requestPaused" => {
                let request = params["requestId"].clone();
                let answer = match route(params["request"]["url"].as_str().unwrap_or_default()) {
                    Route::Entry => assets(ENTRY).map(|page| fulfilled(&page, true)),
                    Route::Deck => Some(json!({
                        "responseCode": HTTP_OK,
                        "responseHeaders": [{ "name": "Content-Type", "value": JSON_TYPE }],
                        "body": deck,
                    })),
                    Route::Asset(path) => {
                        let asset = assets(&path).map(|asset| fulfilled(&asset, false));
                        if asset.is_none() {
                            let _ = failed.send(format!("{MISSING_ASSET}: {path}"));
                        }
                        asset
                    }
                    Route::Denied => None,
                };
                match answer {
                    Some(mut answer) => {
                        answer["requestId"] = request;
                        cdp.notify("Fetch.fulfillRequest", answer, session);
                    }
                    None => cdp.notify(
                        "Fetch.failRequest",
                        json!({ "requestId": request, "errorReason": BLOCKED }),
                        session,
                    ),
                }
            }
            "Runtime.exceptionThrown" => {
                let _ = failed.send(format!("{PAGE_FAILED}: {}", thrown(params)));
            }
            "Page.javascriptDialogOpening" => cdp.notify(
                "Page.handleJavaScriptDialog",
                json!({ "accept": false }),
                session,
            ),
            "Page.loadEventFired" => {
                if let Some(loaded) = loaded.take() {
                    let _ = loaded.send(());
                }
            }
            _ => {}
        }
    }
}

/// The first line of what the page threw, as `Runtime.exceptionThrown` describes it.
fn thrown(params: &Value) -> &str {
    let details = &params["exceptionDetails"];
    details["exception"]["description"]
        .as_str()
        .or_else(|| details["text"].as_str())
        .and_then(|thrown| thrown.lines().next())
        .unwrap_or_default()
}

/// The fulfilment of a request with `asset`, under [`PRINT_CSP`] for the page itself.
fn fulfilled(asset: &Asset, page: bool) -> Value {
    let mut headers = vec![json!({ "name": "Content-Type", "value": asset.content_type })];
    if page {
        headers.push(json!({ "name": "Content-Security-Policy", "value": PRINT_CSP }));
    }
    json!({
        "responseCode": HTTP_OK,
        "responseHeaders": headers,
        "body": STANDARD.encode(&asset.bytes),
    })
}

#[cfg(test)]
mod tests {
    use std::future;

    use test_case::test_case;

    use super::*;

    const PROJECT: &str = "deck";
    const OTHER_PROJECT: &str = "site";
    const THIRD_PROJECT: &str = "notes";
    const STREAM: &str = "stream-1";
    /// The PNG names the web UI's Present gives a slide, which an export's PNGs must match.
    const PNG_NAMES: &str =
        include_str!("../../caudra-serve/web/src/media/fixtures/slide-png-names.json");

    #[test_case("https://print.caudra.invalid/", Route::Entry ; "root")]
    #[test_case("https://print.caudra.invalid/drawing-print.html", Route::Entry ; "entry")]
    #[test_case("https://print.caudra.invalid/deck.json", Route::Deck ; "deck")]
    #[test_case("https://print.caudra.invalid/assets/print-1a2b.js", Route::Asset("assets/print-1a2b.js".to_owned()) ; "asset")]
    #[test_case("https://print.caudra.invalid/assets/excalidraw-ab/fonts/Virgil/Virgil-Regular.woff2", Route::Asset("assets/excalidraw-ab/fonts/Virgil/Virgil-Regular.woff2".to_owned()) ; "font")]
    #[test_case("https://print.caudra.invalid/assets/../index.html", Route::Denied ; "climbing_out_of_assets")]
    #[test_case("https://print.caudra.invalid/index.html", Route::Denied ; "the_chat_page")]
    #[test_case("https://print.caudra.invalid/api/n/self/info", Route::Denied ; "the_api")]
    #[test_case("https://print.caudra.invalid/deck.json?again", Route::Denied ; "a_query")]
    #[test_case("http://print.caudra.invalid/deck.json", Route::Denied ; "plain_http")]
    #[test_case("https://example.com/assets/x.js", Route::Denied ; "another_origin")]
    #[test_case("https://print.caudra.invalid:8443/deck.json", Route::Denied ; "another_port")]
    #[test_case("data:text/html,hi", Route::Denied ; "a_data_url")]
    fn the_print_tab_reaches_only_its_page_files_and_deck(url: &str, expected: Route) {
        assert_eq!(route(url), expected);
    }

    #[test_case(ExportOptions::default(), None ; "defaults")]
    #[test_case(ExportOptions { slides: Some(vec![]), ..ExportOptions::default() }, Some(NO_SLIDES) ; "no_slides")]
    #[test_case(ExportOptions { slides: Some(vec![0]), ..ExportOptions::default() }, Some(SLIDE_NUMBERS) ; "slide_zero")]
    #[test_case(ExportOptions { slides: Some((1..=MAX_PAGES as u32 + 1).collect()), ..ExportOptions::default() }, Some(TOO_MANY_SLIDES.as_str()) ; "too_many_slides")]
    #[test_case(ExportOptions { slides: Some(vec![2, 1, 2]), ..ExportOptions::default() }, Some(REPEATED_SLIDE) ; "a_slide_twice")]
    #[test_case(ExportOptions { steps: true, step: Some(1), ..ExportOptions::default() }, Some(STEPS_OR_STEP) ; "steps_and_step")]
    #[test_case(ExportOptions { step: Some(MAX_STEP + 1), ..ExportOptions::default() }, Some(STEP_RANGE.as_str()) ; "step_past_the_last")]
    #[test_case(ExportOptions { step: Some(0), ..ExportOptions::default() }, None ; "the_first_step")]
    #[test_case(ExportOptions { notes: Notes::Handout, format: ExportFormat::Png, ..ExportOptions::default() }, Some(HANDOUT_IS_PDF) ; "png_handout")]
    #[test_case(ExportOptions { notes: Notes::Handout, steps: true, slides: Some(vec![2, 1]), ..ExportOptions::default() }, None ; "pdf_handout_with_steps")]
    fn options_are_checked(options: ExportOptions, refusal: Option<&str>) {
        assert_eq!(
            options.clone().checked(),
            match refusal {
                Some(refusal) => Err(refusal.to_owned()),
                None => Ok(options),
            }
        );
    }

    #[test]
    fn options_read_as_the_print_page_writes_them() {
        let options: ExportOptions = serde_json::from_value(
            json!({ "slides": [1, 3], "steps": true, "theme": "dark", "notes": "handout", "format": "pdf" }),
        )
        .unwrap();
        assert_eq!(
            options,
            ExportOptions {
                slides: Some(vec![1, 3]),
                steps: true,
                step: None,
                theme: Theme::Dark,
                notes: Notes::Handout,
                format: ExportFormat::Pdf,
            }
        );
        assert!(serde_json::from_value::<ExportOptions>(json!({ "pages": 3 })).is_err());
    }

    #[test_case(1920, 1080, 1920, 1080 ; "a_slide_keeps_its_size")]
    #[test_case(8192, 8192, 4096, 4096 ; "a_huge_slide_shrinks")]
    fn a_png_holds_at_most_the_pixel_cap(
        width: u32,
        height: u32,
        drawn_width: u32,
        drawn_height: u32,
    ) {
        let scale = png_scale(width, height);
        assert_eq!(
            (scaled(width, scale), scaled(height, scale)),
            (drawn_width, drawn_height)
        );
    }

    #[test_case(MAX_EXPORT_BYTES / 3 * 4, true ; "at_the_cap")]
    #[test_case(MAX_EXPORT_BYTES / 3 * 4 + 4, false ; "past_the_cap")]
    fn exports_stay_within_the_byte_cap(encoded: usize, accepted: bool) {
        assert_eq!(within_limit(encoded).is_ok(), accepted);
    }

    #[test]
    fn png_pages_are_named_as_the_web_ui_names_a_slide() {
        #[derive(Deserialize)]
        struct Named {
            number: u32,
            title: String,
            step: Option<u32>,
            name: String,
        }
        let cases: Vec<Named> = serde_json::from_str(PNG_NAMES).unwrap();
        for Named {
            number,
            title,
            step,
            name,
        } in cases
        {
            let page = ExportedPage {
                number,
                title,
                step,
                width: 1,
                height: 1,
                png: None,
                left_out: Vec::new(),
            };
            assert_eq!(page.png_name(), name);
        }
    }

    #[test_case("sandbox", "allow-scripts allow-same-origin" ; "a_sandbox_without_popups_dialogs_or_forms")]
    #[test_case("worker-src", "'none'" ; "no_workers")]
    #[test_case("default-src", "'none'" ; "nothing_by_default")]
    #[test_case("frame-src", "'none'" ; "no_frames")]
    #[test_case("connect-src", "'self'" ; "fetches_from_its_own_origin")]
    #[test_case("script-src", "'self' 'wasm-unsafe-eval'" ; "its_own_scripts")]
    fn the_policy_holds_the_page_to_its_own_files(directive: &str, value: &str) {
        let directives: Vec<(&str, &str)> = PRINT_CSP
            .split("; ")
            .map(|directive| directive.split_once(' ').unwrap())
            .collect();
        assert!(directives.contains(&(directive, value)), "{PRINT_CSP}");
        assert!(!PRINT_CSP.contains("https:"));
    }

    #[test]
    fn a_project_exports_once_at_a_time_and_the_server_at_most_its_bound() {
        let admission = Admission::new(MAX_RUNNING);
        let first = admission.admit(PROJECT).unwrap();
        assert_eq!(
            admission.admit(PROJECT).err(),
            Some(BrowserError::ExportBusy)
        );
        let _second = admission.admit(OTHER_PROJECT).unwrap();
        assert_eq!(
            admission.admit(THIRD_PROJECT).err(),
            Some(BrowserError::ExportBusy)
        );
        drop(first);
        assert!(admission.admit(PROJECT).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn an_export_ends_at_the_deadline_its_slot_started() {
        let admission = Admission::new(MAX_RUNNING);
        let slot = admission.admit(PROJECT).unwrap();
        let started = Instant::now();
        let never = slot
            .within(future::pending::<Result<(), BrowserError>>())
            .await;
        assert_eq!(never, Err(BrowserError::Refused(EXPORT_TIMED_OUT.clone())));
        assert_eq!(started.elapsed(), EXPORT_DEADLINE);
    }

    /// What reading a PDF stream of `chunks` up to `limit` bytes answers.
    async fn streamed(chunks: &[&[u8]], limit: usize) -> Result<Vec<u8>, BrowserError> {
        let (cdp, mut sent) = Cdp::fake();
        let reader = Arc::clone(&cdp);
        let mut read = tokio::spawn(async move { read_stream(&reader, None, STREAM, limit).await });
        let mut chunks = chunks.iter().peekable();
        loop {
            tokio::select! {
                read = &mut read => return read.unwrap(),
                Some(request) = sent.recv() => {
                    let request: Value = serde_json::from_str(&request).unwrap();
                    assert_eq!(request["params"]["handle"], STREAM);
                    let chunk = chunks.next().unwrap();
                    cdp.receive(&json!({
                        "id": request["id"],
                        "result": { "base64Encoded": true, "data": STANDARD.encode(chunk), "eof": chunks.peek().is_none() },
                    }));
                }
            }
        }
    }

    #[tokio::test]
    async fn a_pdf_stream_is_read_to_its_end() {
        assert_eq!(
            streamed(&[b"%PDF-", b"1.7"], MAX_EXPORT_BYTES).await,
            Ok(b"%PDF-1.7".to_vec())
        );
    }

    #[tokio::test]
    async fn a_pdf_stream_past_the_limit_stops_at_the_chunk_that_passes_it() {
        assert_eq!(
            streamed(&[b"%PDF-", b"1.7"], 4).await,
            Err(BrowserError::Refused(EXPORT_TOO_LARGE.clone()))
        );
    }

    #[test_case(json!({ "exceptionDetails": { "text": "Uncaught", "exception": { "description": "TypeError: x is undefined\n    at print (main.js:1)" } } }), "TypeError: x is undefined" ; "the_first_line_of_the_exception")]
    #[test_case(json!({ "exceptionDetails": { "text": "Uncaught (in promise)" } }), "Uncaught (in promise)" ; "the_text_without_an_exception")]
    fn a_page_failure_names_what_it_threw(params: Value, said: &str) {
        assert_eq!(thrown(&params), said);
    }

    #[test_case("Invalid parameters: Failed to deserialize params.generateDocumentOutline - BINDINGS: bool value expected", true ; "a_refused_outline")]
    #[test_case("Printing failed", false ; "a_failed_print")]
    fn a_print_is_retried_without_the_outline_only_when_it_was_refused(error: &str, retried: bool) {
        assert_eq!(names_outline(error), retried);
    }

    #[test]
    fn a_deck_past_the_cap_is_refused_before_it_is_decoded() {
        let encoded = "A".repeat(MAX_ENCODED_DECK_BYTES + 4);
        assert_eq!(
            drawing_text(&encoded),
            Err(BrowserError::Refused(DECK_TOO_LARGE.clone()))
        );
    }
}
