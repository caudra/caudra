//! What the agent does to a page: one [`Op`] on an element an observation listed, or on the page.
//! The element must still be what the agent saw and nothing may cover it, or be the one element an
//! observation inside the call lists with the label the agent named. Input goes through Chromium
//! as a user's would, then the call waits briefly for the page to react and reports what
//! followed: a navigation, a dialog, new tabs, downloads, a challenge, and the elements it added,
//! removed or changed.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{self, Instant};

use crate::BrowserError;
use crate::agent::DIALOG_OPEN;
use crate::frames::{self, Locus};
use crate::observe::{
    self, Challenge, Element, Lens, Membership, Observed, Op, STALE_ELEMENT, Scans,
};
use crate::tabs::{Browser, Rendered, Settled};
use crate::viewer::{INSERT_TEXT, KEY_EVENT, MOUSE_EVENT};
use crate::wire::{Dialog, Download, ServerMessage};

pub const OCCLUDED: &str = "another element covers it";
pub const OUT_OF_VIEW: &str = "it stays out of view; scroll to it first";
pub const FRAME_UNREACHED: &str =
    "a pointer there does not reach the frame, so the op sent nothing; observe again";
pub const POINT_OR_ELEMENT: &str =
    "name either a point with at or an element with its id or label, not both";
pub const NO_POINT: &str = "only click, scroll_up, scroll_down and drag work at a point";
pub const DRAG_POINTS: &str =
    "drag needs at, the point it starts from, and to, the point it ends at";
pub const ONLY_DRAG_ENDS: &str = "only drag takes to, the point it ends at";
pub const VIEW_GUARD_NEEDED: &str = "an op at a point needs guard set to the view_guard of the observe or screenshot the point was read from";
pub const VIEW_CHANGED: &str = "the page navigated, scrolled or changed its size since; take the point from a new observe or screenshot";
pub const OUTSIDE_VIEW: &str = "the point lies outside the viewport of";
pub const CAPTCHA_POINT: &str = "a captcha is there, which the user has to answer; use handoff";
pub const NOT_EDITABLE: &str = "the element takes no typing";
pub const NOT_FOCUSED: &str =
    "the element did not take the focus, so the op sent nothing; observe again";
pub const NO_OPTION: &str = "no option matches";
pub const GUARD_NEEDED: &str = "an op on an element needs the guard its observation gave";
pub const ELEMENT_NEEDED: &str = "this op needs an element";
pub const LABEL_OR_ELEMENT: &str =
    "name the element by its id and guard, or by its label, not both";
pub const NO_SUCH_LABEL: &str = "no element this op works on has the label";
pub const AMBIGUOUS_LABEL: &str = "more than one element this op works on has the label; pass its role, or its element and guard from observe";
pub const LABEL_UNSURE: &str = "the page is too large to tell whether one element alone has the label; pass its element and guard from observe";
const NO_ELEMENTS: &str = "no element of the page";
/// Most elements a refusal of a label lists.
const MAX_CANDIDATES: usize = 20;
/// Most added, removed or changed elements an outcome lists.
const MAX_CHANGES: usize = 20;
/// How long input may take to show: two animation frames, or this.
const INPUT_SETTLE: Duration = Duration::from_millis(50);
/// How long typing in a field that suggests may take to show its suggestions.
const SUGGESTION_SETTLE: Duration = Duration::from_millis(200);
const DEFAULT_WAIT: Duration = Duration::from_secs(1);
const MAX_WAIT: Duration = Duration::from_secs(10);
/// How long scrolling an element in a frame into view may take to move the page around it.
const REVEAL_WAIT: Duration = Duration::from_millis(500);
const REVEAL_POLL: Duration = Duration::from_millis(25);
/// How long a window that starts to render may take until a pointer reaches a frame in it.
const POINTER_WAIT: Duration = Duration::from_secs(2);
const POINTER_POLL: Duration = Duration::from_millis(25);
/// How long the page must be still for a `wait` to end early.
const QUIET: Duration = Duration::from_millis(500);
/// How much longer than its own limit a settle may take to answer.
const SETTLE_SLACK: Duration = Duration::from_millis(500);
const NAVIGATION_WAIT: Duration = Duration::from_secs(10);
/// The longest the user's input taking a tab over waits for the agent's action under way: as
/// long as that action's page may take to settle.
pub(crate) const FENCE_WAIT: Duration = MAX_WAIT.saturating_add(SETTLE_SLACK);
/// What a viewer's user hears when their input waited for the agent's action longer than
/// [`FENCE_WAIT`], which drops it.
pub const ACTION_STILL_RUNNING: &str =
    "The agent's action is still running. Try again in a moment.";
pub const UNKNOWN_KEY: &str = "press takes a key such as Enter, Tab, ArrowDown or one character, after any of the modifiers Control, Shift, Alt, Meta and ControlOrMeta joined by +, as in Control+A or Shift+Tab";
/// How far a scroll at a point turns the wheel, in CSS pixels.
const DEFAULT_WHEEL: f64 = 100.0;
/// The moves of the pointer between the ends of a drag, enough for a page that waits for a few.
const DRAG_MOVES: u32 = 10;
/// CSS pixels around a point that an approval outlines.
const POINT_MARGIN: f64 = 12.0;
/// The bit of the left button among those a mouse event says are down.
const LEFT_HELD: i64 = 1;
const DEFAULT_KEY: &str = "Enter";
const CLEAR_KEY: &str = "Backspace";
/// What starts a new line in a rich text editor: a line break wherever Enter alone would send a
/// message.
const LINE_BREAK: &str = "Shift+Enter";
/// What Enter types.
const RETURN: &str = "\r";
const ALT: i64 = 1;
const CONTROL: i64 = 2;
const META: i64 = 4;
const SHIFT: i64 = 8;
/// The modifier of shortcuts on the machine the browser runs on.
const PRIMARY: i64 = if cfg!(target_os = "macos") {
    META
} else {
    CONTROL
};
const MODIFIERS: &[(&str, i64)] = &[
    ("Alt", ALT),
    ("Control", CONTROL),
    ("Meta", META),
    ("Shift", SHIFT),
    ("ControlOrMeta", PRIMARY),
];
/// Whether a shortcut's key names its editing command: Chromium on macOS leaves shortcuts to the
/// system, which never sees a synthetic key, while elsewhere it runs them itself.
const NAMES_COMMANDS: bool = cfg!(target_os = "macos");
/// The editing commands of shortcuts: a key, its modifiers, and the command.
const SHORTCUTS: &[(char, i64, &str)] = &[
    ('a', PRIMARY, "selectAll"),
    ('c', PRIMARY, "copy"),
    ('x', PRIMARY, "cut"),
    ('v', PRIMARY, "paste"),
    ('z', PRIMARY, "undo"),
    ('z', PRIMARY | SHIFT, "redo"),
];
/// Named keys `press` knows: `key`, `code`, and Windows virtual key code.
const NAMED_KEYS: &[(&str, &str, i64)] = &[
    ("Enter", "Enter", 13),
    ("Tab", "Tab", 9),
    ("Backspace", "Backspace", 8),
    ("Escape", "Escape", 27),
    ("Delete", "Delete", 46),
    ("ArrowLeft", "ArrowLeft", 37),
    ("ArrowUp", "ArrowUp", 38),
    ("ArrowRight", "ArrowRight", 39),
    ("ArrowDown", "ArrowDown", 40),
    ("Home", "Home", 36),
    ("End", "End", 35),
    ("PageUp", "PageUp", 33),
    ("PageDown", "PageDown", 34),
    (" ", "Space", 32),
];

/// A CDP input method and its parameters.
type Input = (&'static str, Value);

/// One op as the agent asks for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub op: Op,
    #[serde(default)]
    pub element: Option<String>,
    #[serde(default)]
    pub guard: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    /// The label of the element, in place of `element` and `guard`.
    #[serde(default)]
    pub label: Option<String>,
    /// The role of the element `label` names.
    #[serde(default)]
    pub role: Option<String>,
    /// The point the op works at, in CSS pixels of the viewport, in place of an element. `guard`
    /// is then the view guard of what the point was read from.
    #[serde(default)]
    pub at: Option<[f64; 2]>,
    /// The point a drag ends at.
    #[serde(default)]
    pub to: Option<[f64; 2]>,
}

/// What an op works on, as an approval shows the user.
#[derive(Debug, Clone)]
pub(crate) struct Subject {
    pub label: Option<String>,
    pub role: Option<String>,
    pub sensitive: bool,
    pub rect: [i64; 4],
}

/// How the page settled after the op.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settle {
    /// Two animation frames ran.
    Frames,
    /// The page changed, as when suggestions appeared.
    Changed,
    /// The page was still for a while.
    Quiet,
    /// The wait ran out; the page may still be working.
    Timeout,
    Navigated,
    /// A JavaScript dialog opened and pauses the page.
    Dialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scrolled {
    pub before: i64,
    pub after: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigated {
    pub url: String,
    pub title: String,
    pub loaded: bool,
}

/// What an op did and what followed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub tab: String,
    pub op: Op,
    pub settled: Settle,
    /// Where the pointer went, in CSS pixels of the viewport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f64; 2]>,
    /// The element's guard now, while it is still on the page, for the next op on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
    /// The option a `select` chose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrolled: Option<Scrolled>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigated: Option<Navigated>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<Dialog>,
    /// Tabs the op opened, such as popups.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_tabs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub downloads: Vec<Download>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<Challenge>,
    /// The elements the op changed, added or removed, at most [`MAX_CHANGES`], unless it
    /// navigated or opened a dialog.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// How many more changes there were.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub changes_left_out: usize,
    pub untrusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Changed,
    Added,
    Removed,
}

/// An element the op changed or added, as the page holds it now, or one it removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub change: ChangeKind,
    pub id: String,
    pub role: String,
    pub label: String,
    /// The guard of an element still on the page, for the next op on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl Change {
    fn of(change: ChangeKind, element: &Element) -> Self {
        let present = change != ChangeKind::Removed;
        let kept = |state: Option<bool>| state.filter(|_| present);
        Self {
            change,
            id: element.id.clone(),
            role: element.role.clone(),
            label: element.label.clone(),
            guard: present.then(|| element.guard.clone()),
            value: element.value.clone().filter(|_| present),
            checked: kept(element.checked),
            expanded: kept(element.expanded),
            selected: kept(element.selected),
            disabled: present && element.disabled,
        }
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

pub(crate) fn is_false(flag: &bool) -> bool {
    !flag
}

/// An element as the agent script resolves it now.
#[derive(Deserialize)]
struct Resolved {
    #[serde(flatten)]
    element: Element,
    doc: String,
    url: String,
    center: [f64; 2],
    /// Whether the centre lies in view.
    shows: bool,
    covered: Option<Cover>,
    editable: bool,
    /// Whether typing edits a rich text editor rather than an input or a textarea.
    rich: bool,
    date: bool,
    suggests: bool,
}

/// What lies over a point: `None` when nothing of the document does.
#[derive(Deserialize)]
struct Cover {
    what: Option<String>,
    id: Option<String>,
}

/// An element where it is now, in the document that holds it.
struct Found {
    resolved: Resolved,
    locus: Locus,
}

impl Found {
    fn id(&self) -> &str {
        &self.resolved.element.id
    }

    fn guard(&self) -> String {
        observe::guard(
            &self.resolved.doc,
            &self.resolved.url,
            &self.resolved.element,
        )
    }

    /// The element's id as its document's script knows it.
    fn own_id(&self) -> &str {
        frames::parted(self.id()).1
    }
}

/// What a pointer meets at a point of a document.
#[derive(Deserialize)]
struct Met {
    /// The id of the frame of another origin there.
    frame: Option<String>,
    captcha: bool,
    role: Option<String>,
    label: Option<String>,
}

/// What a choice among options found.
#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    missing: bool,
    chosen: Option<String>,
    click: Option<[f64; 2]>,
    #[serde(default)]
    options: Vec<String>,
}

/// The tab as it was before the op, to tell what the op changed.
struct Before {
    navigations: u64,
    url: String,
    tabs: BTreeSet<String>,
    downloads: BTreeSet<String>,
    /// The scans and the elements of an observation just before the op, when it could observe
    /// the page.
    observed: Option<(Scans, Vec<Element>)>,
}

/// Runs `action` on tab `tab` of project `project`.
pub(crate) async fn perform(
    browser: &Arc<Browser>,
    tab: &str,
    project: &str,
    action: Action,
) -> Result<Outcome, BrowserError> {
    let (navigations, url) = browser
        .with_tab(tab, |state| (state.navigations, state.url.clone()))
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
    let (action, observed) = named(browser, tab, action).await?;
    let mut loci = Vec::new();
    let observed = observed.map(|observed| {
        loci = observed.loci;
        (observed.membership.scans, observed.observation.elements)
    });
    let before = Before {
        navigations,
        url,
        tabs: tab_ids(browser, project),
        downloads: download_ids(browser, project),
        observed,
    };
    let target = match &action.element {
        Some(id) => Some(target(browser, tab, id, action.guard.as_deref(), action.op).await?),
        None => None,
    };
    let aim = match action.at {
        Some(at) => Some(aimed(browser, tab, &action, at).await?),
        None => None,
    };
    let mut outcome = Outcome {
        tab: tab.to_owned(),
        op: action.op,
        settled: Settle::Timeout,
        at: None,
        guard: None,
        chosen: None,
        scrolled: None,
        navigated: None,
        dialog: None,
        new_tabs: Vec::new(),
        downloads: Vec::new(),
        challenge: None,
        changes: Vec::new(),
        changes_left_out: 0,
        untrusted: true,
    };
    let value = action.value.as_deref();
    let locus = match (&target, aim) {
        (Some(target), _) => target.locus.clone(),
        (None, Some((_, locus))) => locus,
        (None, None) => Locus::page(browser, tab)?,
    };
    let own = target.as_ref().map(Found::own_id);
    let mut settle_within = INPUT_SETTLE;
    let mut suggests = false;
    let mut inputs = Vec::new();
    match (action.op, &target, action.at) {
        (Op::Wait, ..) => {
            let within = value
                .and_then(|value| value.parse().ok())
                .map_or(DEFAULT_WAIT, Duration::from_millis)
                .min(MAX_WAIT);
            if loci.is_empty() {
                loci.push(locus);
            }
            outcome.settled = settle_all(browser, tab, &loci, within).await;
            return Ok(aftermath(browser, tab, project, before, None, outcome).await);
        }
        (Op::Click, None, Some(at)) => {
            outcome.at = Some(at);
            inputs = click(at);
        }
        (Op::ScrollUp | Op::ScrollDown, None, Some(at)) => {
            let turned = value
                .and_then(|value| value.parse().ok())
                .map_or(DEFAULT_WHEEL, f64::abs);
            outcome.at = Some(at);
            inputs = vec![wheel(
                at,
                match action.op {
                    Op::ScrollUp => -turned,
                    _ => turned,
                },
            )];
        }
        (Op::Drag, _, Some(at)) => {
            outcome.at = Some(at);
            inputs = drag(at, action.to.unwrap_or(at));
        }
        (Op::Click, Some(target), _) => {
            outcome.at = Some(target.resolved.center);
            inputs = click(target.resolved.center);
        }
        (Op::Type, Some(target), _) => {
            let resolved = &target.resolved;
            if !resolved.editable {
                return Err(refused(target.id(), NOT_EDITABLE));
            }
            let text = value.unwrap_or_default();
            outcome.at = Some(resolved.center);
            cursor(browser, tab, resolved.center, action.op);
            if resolved.date {
                agent_step(browser, tab, &locus, "setValue", json!([own, text])).await?;
            } else {
                suggests = resolved.suggests;
                let args = json!([own, suggests]);
                let focused = agent_step(browser, tab, &locus, "focusForTyping", args).await?;
                if focused != json!(true) {
                    return Err(refused(target.id(), NOT_FOCUSED));
                }
                inputs = match (text.is_empty(), resolved.rich) {
                    (true, _) => key_events(CLEAR_KEY)?.to_vec(),
                    (false, false) => vec![insert_text(text)],
                    (false, true) => typed_lines(text)?,
                };
                settle_within = match suggests {
                    true => SUGGESTION_SETTLE,
                    false => INPUT_SETTLE,
                };
            }
        }
        (Op::Select, Some(target), _) => {
            let wanted = value.unwrap_or_default();
            let choice = agent_step(browser, tab, &locus, "choose", json!([own, wanted])).await?;
            let choice: Choice = serde_json::from_value(choice).map_err(page_answer)?;
            if choice.missing {
                return Err(refused(target.id(), STALE_ELEMENT));
            }
            let Some(chosen) = choice.chosen else {
                return Err(refused(
                    target.id(),
                    &format!("{NO_OPTION} {wanted:?}; options: {:?}", choice.options),
                ));
            };
            outcome.chosen = Some(chosen);
            if let Some(option) = choice.click {
                let at = locus.place.point(option);
                outcome.at = Some(at);
                inputs = click(at);
            }
        }
        (Op::Press, target, _) => {
            if let Some(target) = target
                && agent_step(browser, tab, &locus, "focus", json!([own])).await? != json!(true)
            {
                return Err(refused(target.id(), NOT_FOCUSED));
            }
            inputs = key_events(value.unwrap_or(DEFAULT_KEY))?.to_vec();
        }
        (Op::ScrollUp | Op::ScrollDown, target, _) => {
            let down = action.op == Op::ScrollDown;
            let scrolled = agent_step(browser, tab, &locus, "scroll", json!([own, down])).await?;
            if scrolled.is_null() {
                return Err(refused(
                    target.as_ref().map(Found::id).unwrap_or_default(),
                    STALE_ELEMENT,
                ));
            }
            outcome.scrolled = Some(serde_json::from_value(scrolled).map_err(page_answer)?);
        }
        (Op::Click | Op::Type | Op::Select, None, _) => {
            return Err(BrowserError::Refused(ELEMENT_NEEDED.to_owned()));
        }
        (Op::Drag, _, None) => return Err(BrowserError::Refused(DRAG_POINTS.to_owned())),
    }
    let points = inputs.iter().any(|(method, _)| *method == MOUSE_EVENT);
    let _rendered = match outcome.at.filter(|_| points) {
        Some(at) => {
            let rendered = Box::pin(drawn(browser, tab, &locus, at)).await?;
            cursor(browser, tab, at, action.op);
            Some(rendered)
        }
        None => None,
    };
    // Chromium finds the frame under a pointer itself, from the page's session. Keys go to the
    // frame's own, since its focus reaches the page's session only later.
    let session = match points {
        true => browser.session_of(tab)?,
        false => locus.session.clone(),
    };
    let mut button = Button {
        browser,
        session: &session,
        down: None,
    };
    if let Some(to) = action.to {
        cursor(browser, tab, to, action.op);
    }
    for (method, params) in inputs {
        if action.op == Op::Drag {
            button.follow(&params);
        }
        let sent = browser
            .settle(tab, browser.cdp.call(method, params, Some(&session)))
            .await?;
        match sent {
            Settled::Done(reply) => crate::agent::page_exception(&reply)?,
            Settled::Dialog(_) => break,
        }
    }
    outcome.settled = settle(browser, tab, &locus, settle_within, suggests, None).await;
    let element = target.map(|target| target.id().to_owned());
    Ok(aftermath(browser, tab, project, before, element, outcome).await)
}

/// The left button of a drag, let go where it is once dropped while down, so a drag that ends
/// early leaves the page none.
struct Button<'a> {
    browser: &'a Browser,
    session: &'a str,
    down: Option<[f64; 2]>,
}

impl Button<'_> {
    /// Notes what mouse event `params`, about to be sent, does to the button.
    fn follow(&mut self, params: &Value) {
        let at = [&params["x"], &params["y"]].map(|side| side.as_f64().unwrap_or_default());
        self.down = (params["buttons"] == LEFT_HELD).then_some(at);
    }
}

impl Drop for Button<'_> {
    fn drop(&mut self) {
        if let Some(at) = self.down {
            let (method, params) = mouse("mouseReleased", "left", 0, at);
            self.browser.cdp.notify(method, params, Some(self.session));
        }
    }
}

/// What a pointer at point `at` of tab `tab` meets, and the innermost document there. Refused
/// unless `action`'s guard is the page's view guard now and its points lie in the viewport, and
/// where a captcha is.
async fn aimed(
    browser: &Browser,
    tab: &str,
    action: &Action,
    at: [f64; 2],
) -> Result<(Met, Locus), BrowserError> {
    let refused = |why: &str| Err(BrowserError::Refused(why.to_owned()));
    let Some(guard) = &action.guard else {
        return refused(VIEW_GUARD_NEEDED);
    };
    let mut locus = Locus::page(browser, tab)?;
    let page = unpaused(browser, tab, frames::page(browser, &locus)).await?;
    if observe::view_guard(&page) != *guard {
        return refused(VIEW_CHANGED);
    }
    let size = [page.width, page.height];
    let inside = |point: [f64; 2]| {
        let mut sides = point.iter().zip(size);
        sides.all(|(at, size)| (0.0..size as f64).contains(at))
    };
    if let Some([x, y]) = [Some(at), action.to]
        .into_iter()
        .flatten()
        .find(|at| !inside(*at))
    {
        let [width, height] = size;
        return refused(&format!("[{x}, {y}]: {OUTSIDE_VIEW} {width}x{height}"));
    }
    loop {
        let [x, y] = locus.place.inside(at);
        let met = agent_step(browser, tab, &locus, "pointed", json!([x, y])).await?;
        let met: Met = serde_json::from_value(met).map_err(page_answer)?;
        if met.captcha {
            return refused(CAPTCHA_POINT);
        }
        let Some(frame) = &met.frame else {
            return Ok((met, locus));
        };
        let entering = frames::answering(async {
            let inner = frames::enter(browser, tab, &locus, frame).await?;
            frames::admitted(browser, tab, &inner).await?;
            Ok(inner)
        });
        locus = unpaused(browser, tab, Box::pin(entering)).await?;
    }
}

/// Keeps tab `tab`'s window rendering while the guard lasts, once a pointer at `at` reaches
/// document `locus`. A window nobody watches draws nothing, so the moves of a pointer wait for a
/// frame that never comes, and Chromium, which finds a frame of another site from what it drew,
/// sends them past it.
async fn drawn(
    browser: &Arc<Browser>,
    tab: &str,
    locus: &Locus,
    at: [f64; 2],
) -> Result<Rendered, BrowserError> {
    let rendered = browser.rendered(tab).await?;
    if !locus.framed() {
        return Ok(rendered);
    }
    let page = browser.session_of(tab)?;
    let [x, y] = locus.place.inside(at);
    let limit = POINTER_WAIT.as_millis() as u64;
    let arrival = agent_step(browser, tab, locus, "reached", json!([x, y, limit]));
    let moving = async {
        loop {
            let (method, params) = mouse("mouseMoved", "none", 0, at);
            if let Err(error) = browser.cdp.call(method, params, Some(&page)).await {
                return BrowserError::from(error);
            }
            time::sleep(POINTER_POLL).await;
        }
    };
    let arrived = tokio::select! {
        arrived = arrival => arrived?,
        error = moving => return Err(error),
    };
    match arrived == json!(true) {
        true => Ok(rendered),
        false => Err(BrowserError::Refused(FRAME_UNREACHED.to_owned())),
    }
}

/// Refuses `action` when it names a point its op does not work at, or lacks one it needs.
fn pointing(action: &Action) -> Result<(), BrowserError> {
    let named = action.element.is_some() || action.label.is_some();
    let why = match (action.op, action.at, action.to) {
        (Op::Drag, Some(_), Some(_))
        | (Op::Click | Op::ScrollUp | Op::ScrollDown, Some(_), None) => match named {
            true => POINT_OR_ELEMENT,
            false => return Ok(()),
        },
        (Op::Drag, ..) => DRAG_POINTS,
        (_, _, Some(_)) => ONLY_DRAG_ENDS,
        (_, Some(_), None) => NO_POINT,
        (_, None, None) => return Ok(()),
    };
    Err(BrowserError::Refused(why.to_owned()))
}

/// `action` with its element named by id and guard, found by its label in an observation of tab
/// `tab` when it names one, and that observation: `None` when the page could not be observed.
pub(crate) async fn named(
    browser: &Browser,
    tab: &str,
    action: Action,
) -> Result<(Action, Option<Observed>), BrowserError> {
    pointing(&action)?;
    if browser.dialog_open(tab) {
        return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
    }
    let lens = Lens {
        label: action.label.as_deref(),
        ..Lens::default()
    };
    let observing = observe::observe_through(browser, tab, &lens);
    let observed = match (&action.element, &action.label) {
        (Some(_), Some(_)) => return Err(BrowserError::Refused(LABEL_OR_ELEMENT.to_owned())),
        (None, Some(_)) => match observing.await? {
            paused if paused.observation.dialog.is_some() => {
                return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
            }
            observed => Some(observed),
        },
        (_, None) => observing
            .await
            .ok()
            .filter(|observed| observed.observation.dialog.is_none()),
    };
    let (element, guard) = match (&action.label, &observed) {
        (Some(label), Some(Observed { observation, .. })) => {
            let named = by_label(
                &observation.elements,
                label,
                action.role.as_deref(),
                action.op,
            )?;
            if observation.left_out.scan_cut {
                return Err(BrowserError::Refused(LABEL_UNSURE.to_owned()));
            }
            (Some(named.id.clone()), Some(named.guard.clone()))
        }
        _ => (action.element, action.guard),
    };
    let action = Action {
        element,
        guard,
        label: None,
        role: None,
        ..action
    };
    Ok((action, observed))
}

/// `action` on tab `tab` checked as [`perform`] checks it before it acts, without acting: the
/// action with its element named by id and guard, and what it works on as the page shows it now,
/// an element brought into view when the op works on it in view.
pub(crate) async fn prepare(
    browser: &Browser,
    tab: &str,
    action: Action,
) -> Result<(Action, Option<Subject>), BrowserError> {
    let (action, _) = named(browser, tab, action).await?;
    let subject = match (&action.element, action.at, action.op) {
        (None, Some(at), _) => {
            let (met, _) = aimed(browser, tab, &action, at).await?;
            Some(Subject {
                label: met.label,
                role: met.role,
                sensitive: false,
                rect: around(at, action.to.unwrap_or(at)),
            })
        }
        (Some(id), _, op) => {
            let found = target(browser, tab, id, action.guard.as_deref(), op).await?;
            if op == Op::Type && !found.resolved.editable {
                return Err(refused(id, NOT_EDITABLE));
            }
            let element = found.resolved.element;
            Some(Subject {
                label: Some(element.label),
                role: Some(element.role),
                sensitive: element.sensitive,
                rect: element.bbox,
            })
        }
        (None, None, Op::Click | Op::Type | Op::Select) => {
            return Err(BrowserError::Refused(ELEMENT_NEEDED.to_owned()));
        }
        (None, None, _) => None,
    };
    Ok((action, subject))
}

/// `x`, `y`, width and height of the box around points `from` and `to` and [`POINT_MARGIN`].
fn around(from: [f64; 2], to: [f64; 2]) -> [i64; 4] {
    let start = [0, 1].map(|axis| from[axis].min(to[axis]) - POINT_MARGIN);
    let size = [0, 1].map(|axis| (from[axis] - to[axis]).abs() + 2.0 * POINT_MARGIN);
    [start[0], start[1], size[0], size[1]].map(|side| side.round() as i64)
}

/// Element `id` of tab `tab`, refused unless `guard` is its guard now, brought into view when
/// `op` works on it in view and it is out of view, and refused for a click when another element
/// covers its centre.
async fn target(
    browser: &Browser,
    tab: &str,
    id: &str,
    guard: Option<&str>,
    op: Op,
) -> Result<Found, BrowserError> {
    let found = guarded(browser, tab, id, guard).await?;
    let shown = matches!(op, Op::Click | Op::Type | Op::Select);
    let found = match shown && !found.resolved.shows {
        true => revealed(browser, tab, id).await?,
        false => found,
    };
    if op == Op::Click
        && let Some((cover, locus)) = cover(browser, tab, &found).await?
    {
        return Err(refused(
            id,
            &match (cover.what, cover.id) {
                (Some(what), Some(id)) => {
                    format!("{OCCLUDED}: {what} ({})", locus.qualified(&id))
                }
                (Some(what), None) => format!("{OCCLUDED}: {what}"),
                (None, _) => OUT_OF_VIEW.to_owned(),
            },
        ));
    }
    Ok(found)
}

/// Element `id` of tab `tab` once it is scrolled into view, which for one in a frame waits up to
/// [`REVEAL_WAIT`] for the page around the frame to scroll too.
async fn revealed(browser: &Browser, tab: &str, id: &str) -> Result<Found, BrowserError> {
    let deadline = Instant::now() + REVEAL_WAIT;
    let mut found = resolve(browser, tab, id, true).await?;
    while found.locus.framed() && !found.resolved.shows && Instant::now() < deadline {
        time::sleep(REVEAL_POLL).await;
        found = resolve(browser, tab, id, false).await?;
    }
    Ok(found)
}

/// What a pointer at the centre of `found` meets instead of it, and the document that is in: the
/// element's own, or one around the frame it is in.
async fn cover<'a>(
    browser: &Browser,
    tab: &str,
    found: &'a Found,
) -> Result<Option<(Cover, &'a Locus)>, BrowserError> {
    if let Some(Cover { what, id }) = &found.resolved.covered {
        let cover = Cover {
            what: what.clone(),
            id: id.clone(),
        };
        return Ok(Some((cover, &found.locus)));
    }
    let mut locus = &found.locus;
    while let Some(holder) = &locus.holder {
        let (outer, element) = holder.as_ref();
        let [x, y] = outer.place.inside(found.resolved.center);
        let over = agent_step(browser, tab, outer, "covering", json!([element, x, y])).await?;
        let over: Option<Cover> = serde_json::from_value(over).map_err(page_answer)?;
        if let Some(over) = over {
            return Ok(Some((over, outer)));
        }
        locus = outer;
    }
    Ok(None)
}

/// Element `id` of tab `tab` where it is now, refused unless `guard` is its guard now.
async fn guarded(
    browser: &Browser,
    tab: &str,
    id: &str,
    guard: Option<&str>,
) -> Result<Found, BrowserError> {
    let guard = guard.ok_or_else(|| BrowserError::Refused(GUARD_NEEDED.to_owned()))?;
    let found = resolve(browser, tab, id, false).await?;
    match found.guard() == guard {
        true => Ok(found),
        false => Err(refused(id, STALE_ELEMENT)),
    }
}

/// The document that holds element `id` of tab `tab`, refused unless `guard` is its guard now.
pub(crate) async fn check_guard(
    browser: &Browser,
    tab: &str,
    id: &str,
    guard: Option<&str>,
) -> Result<Locus, BrowserError> {
    guarded(browser, tab, id, guard)
        .await
        .map(|found| found.locus)
}

/// Element `id` of tab `tab` as the agent script of its document finds it, scrolled into view
/// first with `reveal`, with its boxes in the top viewport.
async fn resolve(
    browser: &Browser,
    tab: &str,
    id: &str,
    reveal: bool,
) -> Result<Found, BrowserError> {
    let (number, own) = frames::parted(id);
    let locus = match number {
        Some(number) => {
            let locating = frames::answering(frames::locate(browser, tab, number));
            unpaused(browser, tab, Box::pin(locating))
                .await
                .map_err(|error| match error {
                    BrowserError::Refused(why) if why != DIALOG_OPEN => refused(id, &why),
                    error => error,
                })?
        }
        None => Locus::page(browser, tab)?,
    };
    let args = json!([own, reveal, locus.view()]);
    let found = agent_step(browser, tab, &locus, "resolve", args).await?;
    if found.is_null() {
        return Err(refused(id, STALE_ELEMENT));
    }
    let mut resolved: Resolved = serde_json::from_value(found).map_err(page_answer)?;
    id.clone_into(&mut resolved.element.id);
    resolved.element.bbox = locus.place.boxed(resolved.element.bbox);
    resolved.center = locus.place.point(resolved.center);
    Ok(Found { resolved, locus })
}

/// Calls the agent script in document `locus`, refused while a dialog pauses the page.
async fn agent_step(
    browser: &Browser,
    tab: &str,
    locus: &Locus,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    let call = observe::call(browser, locus, method, args);
    match locus.framed() {
        true => unpaused(browser, tab, Box::pin(frames::answering(call))).await,
        false => unpaused(browser, tab, Box::pin(call)).await,
    }
}

/// `work`, refused while a dialog pauses tab `tab`.
async fn unpaused<T>(
    browser: &Browser,
    tab: &str,
    work: impl Future<Output = Result<T, BrowserError>>,
) -> Result<T, BrowserError> {
    browser
        .unless_dialog(tab, work)
        .await
        .unwrap_or_else(|| Err(BrowserError::Refused(DIALOG_OPEN.to_owned())))
}

/// Waits up to `within` for every document of `loci` to be still.
async fn settle_all(browser: &Browser, tab: &str, loci: &[Locus], within: Duration) -> Settle {
    let settling = loci
        .iter()
        .map(|locus| settle(browser, tab, locus, within, false, Some(QUIET)));
    let settled = future::join_all(settling).await;
    [Settle::Dialog, Settle::Timeout]
        .into_iter()
        .find(|how| settled.contains(how))
        .unwrap_or(Settle::Quiet)
}

/// Waits up to `within` for document `locus` to react: for two animation frames, for a change when
/// `change`, or for `quiet` without one.
async fn settle(
    browser: &Browser,
    tab: &str,
    locus: &Locus,
    within: Duration,
    change: bool,
    quiet: Option<Duration>,
) -> Settle {
    let millis = |duration: Duration| duration.as_millis() as u64;
    let args = json!([millis(within), change, quiet.map(millis)]);
    let waited = browser.unless_dialog(tab, observe::call(browser, locus, "settle", args));
    match time::timeout(within + SETTLE_SLACK, waited).await {
        Ok(Some(Ok(how))) => serde_json::from_value(how).unwrap_or(Settle::Timeout),
        Ok(None) => Settle::Dialog,
        Ok(Some(Err(_))) | Err(_) => Settle::Timeout,
    }
}

/// What followed the op: a navigation, waited for until it loads, a dialog, new tabs, downloads,
/// a challenge, and the element's guard now.
async fn aftermath(
    browser: &Browser,
    tab: &str,
    project: &str,
    before: Before,
    element: Option<String>,
    mut outcome: Outcome,
) -> Outcome {
    let moved = browser
        .with_tab(tab, |state| {
            state.navigations != before.navigations || state.url != before.url
        })
        .unwrap_or(false);
    if moved {
        let _ = time::timeout(NAVIGATION_WAIT, browser.stopped_loading(tab)).await;
        outcome.navigated = browser.with_tab(tab, |state| Navigated {
            url: state.url.clone(),
            title: state.title.clone(),
            loaded: !state.loading,
        });
        outcome.settled = Settle::Navigated;
    }
    outcome.dialog = browser
        .with_tab(tab, |state| state.dialog.clone())
        .flatten();
    if outcome.dialog.is_some() {
        outcome.settled = Settle::Dialog;
    }
    outcome.new_tabs = tab_ids(browser, project)
        .difference(&before.tabs)
        .cloned()
        .collect();
    outcome.downloads = browser
        .downloads(project)
        .into_iter()
        .filter(|download| !before.downloads.contains(&download.guid))
        .collect();
    if outcome.dialog.is_some() {
        return outcome;
    }
    if let Ok(page) = Locus::page(browser, tab) {
        outcome.challenge = agent_step(browser, tab, &page, "challenge", json!([]))
            .await
            .ok()
            .and_then(|challenge| serde_json::from_value(challenge).ok());
    }
    if let Some(id) = element.filter(|_| !moved)
        && let Ok(found) = resolve(browser, tab, &id, false).await
    {
        outcome.guard = Some(found.guard());
    }
    if let Some((scans, earlier)) = before.observed.filter(|_| !moved) {
        let lens = Lens {
            since: Some((&scans, &earlier)),
            ..Lens::default()
        };
        if let Ok(Observed {
            observation: now,
            membership,
            ..
        }) = observe::observe_through(browser, tab, &lens).await
            && now.dialog.is_none()
        {
            (outcome.changes, outcome.changes_left_out) =
                changes(&earlier, &now.elements, &membership);
            outcome.challenge = outcome.challenge.or(now.challenge);
        }
    }
    outcome
}

/// What tells the elements `before` listed from the ones listed `after`: those whose state
/// changed, then those added, then those removed, at most [`MAX_CHANGES`], and how many more.
/// One the page had before or still has, as `membership` tells, was not added or removed, only
/// listed or left out.
fn changes(before: &[Element], after: &[Element], membership: &Membership) -> (Vec<Change>, usize) {
    let earlier: HashMap<&str, &Element> = before
        .iter()
        .map(|element| (element.id.as_str(), element))
        .collect();
    let later: HashSet<&str> = after.iter().map(|element| element.id.as_str()).collect();
    let changed = after.iter().filter(|element| {
        earlier
            .get(element.id.as_str())
            .is_some_and(|was| state(was) != state(element))
    });
    let added = after.iter().filter(|element| {
        !earlier.contains_key(element.id.as_str()) && !membership.seen.contains(&element.id)
    });
    let removed = before.iter().filter(|element| {
        !later.contains(element.id.as_str()) && !membership.unlisted.contains(&element.id)
    });
    let mut listed: Vec<_> = changed
        .map(|element| Change::of(ChangeKind::Changed, element))
        .chain(added.map(|element| Change::of(ChangeKind::Added, element)))
        .chain(removed.map(|element| Change::of(ChangeKind::Removed, element)))
        .collect();
    let left_out = listed.len().saturating_sub(MAX_CHANGES);
    listed.truncate(MAX_CHANGES);
    (listed, left_out)
}

/// What of `element` an op may change and the agent reads.
fn state(element: &Element) -> impl PartialEq + '_ {
    (
        &element.label,
        &element.value,
        element.filled,
        element.checked,
        element.expanded,
        element.selected,
        element.disabled,
    )
}

/// The one element of `elements` that `op` works on, of role `role` when given, whose label is
/// `label`, or failing that starts with it, ignoring case. Refused with the candidates when none
/// or more than one is.
fn by_label<'a>(
    elements: &'a [Element],
    label: &str,
    role: Option<&str>,
    op: Op,
) -> Result<&'a Element, BrowserError> {
    let able: Vec<_> = elements
        .iter()
        .filter(|element| element.ops.contains(&op) && role.is_none_or(|role| element.role == role))
        .collect();
    let wanted = label.trim();
    let lowered = wanted.to_lowercase();
    let named = |matches: &dyn Fn(&Element) -> bool| -> Vec<&Element> {
        able.iter()
            .copied()
            .filter(|element| !wanted.is_empty() && matches(element))
            .collect()
    };
    let exact = named(&|element| element.label == wanted);
    let matched = match exact.is_empty() {
        true => named(&|element| element.label.to_lowercase().starts_with(&lowered)),
        false => exact,
    };
    match matched.as_slice() {
        [one] => Ok(one),
        [] => Err(BrowserError::Refused(format!(
            "{NO_SUCH_LABEL} {label:?}; it works on {}",
            listing(&able)
        ))),
        many => Err(BrowserError::Refused(format!(
            "{AMBIGUOUS_LABEL} {label:?}: {}",
            listing(many)
        ))),
    }
}

/// `elements` as a refusal names them, at most [`MAX_CANDIDATES`].
fn listing(elements: &[&Element]) -> String {
    let mut listed: Vec<_> = elements
        .iter()
        .take(MAX_CANDIDATES)
        .map(|element| format!("{} {} {:?}", element.id, element.role, element.label))
        .collect();
    if elements.len() > MAX_CANDIDATES {
        listed.push(format!("{} more", elements.len() - MAX_CANDIDATES));
    }
    match listed.is_empty() {
        true => NO_ELEMENTS.to_owned(),
        false => listed.join(", "),
    }
}

fn tab_ids(browser: &Browser, project: &str) -> BTreeSet<String> {
    browser
        .summaries(project)
        .into_iter()
        .map(|summary| summary.id)
        .collect()
}

fn download_ids(browser: &Browser, project: &str) -> BTreeSet<String> {
    browser
        .downloads(project)
        .into_iter()
        .map(|download| download.guid)
        .collect()
}

fn refused(id: &str, why: &str) -> BrowserError {
    BrowserError::Refused(format!("{id}: {why}"))
}

fn page_answer(error: serde_json::Error) -> BrowserError {
    BrowserError::Page(error.to_string())
}

/// Shows viewers where the agent is about to act.
fn cursor(browser: &Browser, tab: &str, [x, y]: [f64; 2], op: Op) {
    browser.publish(ServerMessage::AgentCursor {
        tab: tab.to_owned(),
        x,
        y,
        action: json!(op).as_str().unwrap_or_default().to_owned(),
    });
}

/// A left click at `at`.
fn click(at: [f64; 2]) -> Vec<Input> {
    vec![
        mouse("mouseMoved", "none", 0, at),
        mouse("mousePressed", "left", LEFT_HELD, at),
        mouse("mouseReleased", "left", 0, at),
    ]
}

/// The left button held down from `from` to `to`, by way of [`DRAG_MOVES`] moves.
fn drag(from: [f64; 2], to: [f64; 2]) -> Vec<Input> {
    let along = |step: u32| {
        let share = f64::from(step) / f64::from(DRAG_MOVES);
        [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * share)
    };
    let mut inputs = vec![
        mouse("mouseMoved", "none", 0, from),
        mouse("mousePressed", "left", LEFT_HELD, from),
    ];
    inputs.extend((1..=DRAG_MOVES).map(|step| mouse("mouseMoved", "left", LEFT_HELD, along(step))));
    inputs.push(mouse("mouseReleased", "left", 0, to));
    inputs
}

/// A turn of the wheel at `at` by `down` CSS pixels.
fn wheel(at: [f64; 2], down: f64) -> Input {
    let (method, mut params) = mouse("mouseWheel", "none", 0, at);
    params["deltaX"] = json!(0);
    params["deltaY"] = json!(down);
    (method, params)
}

/// The mouse event `kind` of `button` at `x`, `y`, with the buttons `held` down.
fn mouse(kind: &str, button: &str, held: i64, [x, y]: [f64; 2]) -> Input {
    let params =
        json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": held, "clickCount": 1 });
    (MOUSE_EVENT, params)
}

/// `text` as a user types it into a rich text editor: each line inserted, with [`LINE_BREAK`]
/// between them, a break that ends the text included.
fn typed_lines(text: &str) -> Result<Vec<Input>, BrowserError> {
    let mut inputs = Vec::new();
    let lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    for (index, line) in lines.enumerate() {
        if index > 0 {
            inputs.extend(key_events(LINE_BREAK)?);
        }
        if !line.is_empty() {
            inputs.push(insert_text(line));
        }
    }
    Ok(inputs)
}

fn insert_text(text: &str) -> Input {
    (INSERT_TEXT, json!({ "text": text }))
}

/// The modifiers and the key of `press`, such as `Control+A`, `Shift+Tab` or `Control++`.
fn split_press(press: &str) -> (&str, &str) {
    match press.strip_suffix("++") {
        Some(held) => (held, "+"),
        None => press
            .rsplit_once('+')
            .filter(|(_, key)| !key.is_empty())
            .unwrap_or(("", press)),
    }
}

/// Whether a press of `press` types a character into the field it goes to.
pub(crate) fn types_text(press: &str) -> bool {
    key_events(press).is_ok_and(|[(_, down), _]| {
        down["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty() && text != RETURN)
    })
}

fn unknown_key(press: &str) -> BrowserError {
    BrowserError::Refused(format!("{UNKNOWN_KEY}; got {press:?}"))
}

/// The key down and up a press of `press` sends: a named key or one character, after any
/// modifiers. A key held with Control, Alt or Meta types nothing, and a shortcut names its
/// editing command.
fn key_events(press: &str) -> Result<[Input; 2], BrowserError> {
    let (held, key) = split_press(press);
    let modifiers = match held.is_empty() {
        true => 0,
        false => held.split('+').try_fold(0, |modifiers, name| {
            MODIFIERS
                .iter()
                .find(|(modifier, _)| *modifier == name)
                .map(|(_, bit)| modifiers | bit)
                .ok_or_else(|| unknown_key(press))
        })?,
    };
    let (key, code, virtual_key, text, commands) =
        match NAMED_KEYS.iter().find(|(name, _, _)| *name == key) {
            Some((_, code, virtual_key)) => {
                let text = match key {
                    "Enter" => RETURN,
                    " " => " ",
                    _ => "",
                };
                let key = key.to_owned();
                (
                    key,
                    (*code).to_owned(),
                    *virtual_key,
                    text.to_owned(),
                    Vec::new(),
                )
            }
            None => {
                let mut characters = key.chars();
                let (Some(character), None) = (characters.next(), characters.next()) else {
                    return Err(unknown_key(press));
                };
                let (lower, upper) = (
                    character.to_ascii_lowercase(),
                    character.to_ascii_uppercase(),
                );
                let code = match character {
                    c if c.is_ascii_alphabetic() => format!("Key{upper}"),
                    c if c.is_ascii_digit() => format!("Digit{c}"),
                    _ => String::new(),
                };
                let key = match (modifiers & SHIFT, modifiers) {
                    (0, 0) => character,
                    (0, _) => lower,
                    _ => upper,
                }
                .to_string();
                let commands = SHORTCUTS
                    .iter()
                    .filter(|(shortcut, held, _)| *shortcut == lower && *held == modifiers)
                    .map(|(_, _, command)| *command)
                    .collect();
                (
                    key.clone(),
                    code,
                    i64::from(u32::from(upper)),
                    key,
                    commands,
                )
            }
        };
    let text = match modifiers & !SHIFT {
        0 => text,
        _ => String::new(),
    };
    let down = match text.is_empty() {
        true => json!({ "type": "rawKeyDown" }),
        false => json!({ "type": "keyDown", "text": text }),
    };
    let event = |mut params: Value| {
        params["key"] = json!(key);
        params["code"] = json!(code);
        params["windowsVirtualKeyCode"] = json!(virtual_key);
        params["modifiers"] = json!(modifiers);
        (KEY_EVENT, params)
    };
    let mut pressed = event(down);
    if NAMES_COMMANDS && !commands.is_empty() {
        pressed.1["commands"] = json!(commands);
    }
    Ok([pressed, event(json!({ "type": "keyUp" }))])
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const KEY_UP: &str = "keyUp";

    #[test_case("Enter", "keyDown", "Enter", 13 ; "enter_types_a_return")]
    #[test_case("Escape", "rawKeyDown", "Escape", 27 ; "escape_types_nothing")]
    #[test_case("a", "keyDown", "KeyA", 65 ; "letter")]
    fn a_press_sends_down_then_up(key: &str, down: &str, code: &str, virtual_key: i64) {
        let [(_, pressed), (_, released)] = key_events(key).unwrap();
        assert_eq!(pressed["type"], down);
        assert_eq!(pressed["code"], code);
        assert_eq!(pressed["windowsVirtualKeyCode"], virtual_key);
        assert_eq!(released["type"], "keyUp");
    }

    #[test_case("Control+A", "a", CONTROL, None, (CONTROL == PRIMARY).then_some("selectAll") ; "control_selects_all_where_it_is_the_shortcut_modifier")]
    #[test_case("ControlOrMeta+a", "a", PRIMARY, None, Some("selectAll") ; "the_hosts_shortcut_modifier")]
    #[test_case("ControlOrMeta+Shift+z", "Z", PRIMARY | SHIFT, None, Some("redo") ; "redo")]
    #[test_case("Alt+x", "x", ALT, None, None ; "alt_types_nothing")]
    #[test_case("Shift+a", "A", SHIFT, Some("A"), None ; "shift_types_the_capital")]
    #[test_case("Shift+Enter", "Enter", SHIFT, Some("\r"), None ; "shift_enter_types_a_return")]
    #[test_case("Shift+Tab", "Tab", SHIFT, None, None ; "shift_tab")]
    #[test_case("Control++", "+", CONTROL, None, None ; "plus_key")]
    #[test_case("+", "+", 0, Some("+"), None ; "plus_alone")]
    fn a_combination_holds_its_modifiers(
        press: &str,
        key: &str,
        modifiers: i64,
        text: Option<&str>,
        command: Option<&str>,
    ) {
        let [(_, pressed), (_, released)] = key_events(press).unwrap();

        assert_eq!(
            (
                &pressed["key"],
                &pressed["modifiers"],
                &released["modifiers"]
            ),
            (&json!(key), &json!(modifiers), &json!(modifiers))
        );
        assert_eq!(pressed["text"].as_str(), text);
        assert_eq!(
            pressed["commands"][0].as_str(),
            command.filter(|_| NAMES_COMMANDS)
        );
    }

    #[test_case("Ctrl+A" ; "unknown_modifier")]
    #[test_case("Control+Enterr" ; "unknown_key")]
    #[test_case("Control+" ; "no_key")]
    #[test_case("PageEnd" ; "unknown_named_key")]
    fn an_unknown_key_is_refused_with_the_forms_it_takes(press: &str) {
        let refused = key_events(press).unwrap_err();

        assert!(refused.to_string().contains(UNKNOWN_KEY), "{refused}");
    }

    #[test_case("one\n\nthree", &["one", LINE_BREAK, LINE_BREAK, "three"] ; "a_blank_line_between")]
    #[test_case("draft\r\n", &["draft", LINE_BREAK] ; "a_break_that_ends_the_text")]
    fn lines_typed_into_a_rich_editor_break_between_them(text: &str, typed: &[&str]) {
        let inputs = typed_lines(text).unwrap();

        let sent: Vec<_> = inputs
            .iter()
            .filter(|(_, params)| params["type"] != KEY_UP)
            .map(|(method, params)| match *method {
                INSERT_TEXT => params["text"].as_str().unwrap(),
                _ => LINE_BREAK,
            })
            .collect();
        assert_eq!(sent, typed);
    }

    const AT: Option<[f64; 2]> = Some([10.0, 20.0]);

    #[test_case(Op::Click, None, AT, None, None ; "a_click_at_a_point")]
    #[test_case(Op::Drag, None, AT, AT, None ; "a_drag_between_points")]
    #[test_case(Op::Click, Some("e1"), None, None, None ; "an_element")]
    #[test_case(Op::Click, Some("e1"), AT, None, Some(POINT_OR_ELEMENT) ; "a_point_and_an_element")]
    #[test_case(Op::Type, None, AT, None, Some(NO_POINT) ; "an_op_that_takes_no_point")]
    #[test_case(Op::Click, None, AT, AT, Some(ONLY_DRAG_ENDS) ; "a_click_with_an_end")]
    #[test_case(Op::Drag, None, AT, None, Some(DRAG_POINTS) ; "a_drag_without_an_end")]
    #[test_case(Op::Drag, Some("e1"), None, None, Some(DRAG_POINTS) ; "a_drag_of_an_element")]
    fn a_point_goes_with_the_ops_that_work_at_one(
        op: Op,
        element: Option<&str>,
        at: Option<[f64; 2]>,
        to: Option<[f64; 2]>,
        why: Option<&str>,
    ) {
        let action = Action {
            op,
            element: element.map(str::to_owned),
            guard: None,
            value: None,
            label: None,
            role: None,
            at,
            to,
        };

        let refused = why.map(|why| BrowserError::Refused(why.to_owned()));
        assert_eq!(pointing(&action).err(), refused);
    }

    #[test]
    fn a_drag_goes_there_in_steps_with_the_button_down() {
        let inputs = drag([0.0, 100.0], [50.0, 0.0]);

        let held: Vec<_> = inputs
            .iter()
            .filter(|(_, params)| params["buttons"] == LEFT_HELD)
            .map(|(_, params)| (params["x"].as_f64().unwrap(), params["y"].as_f64().unwrap()))
            .collect();
        assert_eq!(held.len() as u32, DRAG_MOVES + 1);
        assert_eq!((held[0], held[1]), ((0.0, 100.0), (5.0, 90.0)));
        assert_eq!(held.last(), Some(&(50.0, 0.0)));
        assert_eq!(inputs.last().unwrap().1["type"], "mouseReleased");
    }

    fn element(id: &str, role: &str, label: &str) -> Element {
        Element {
            id: id.to_owned(),
            guard: format!("g{id}"),
            role: role.to_owned(),
            label: label.to_owned(),
            value: None,
            sensitive: false,
            filled: None,
            checked: None,
            expanded: None,
            selected: None,
            disabled: false,
            ops: vec![Op::Click],
            bbox: [0, 0, 10, 10],
            in_viewport: true,
            nearby: String::new(),
            options: Vec::new(),
            options_total: None,
        }
    }

    fn page() -> Vec<Element> {
        vec![
            element("e1", "button", "Save draft"),
            element("e2", "button", "Save"),
            element("e3", "link", "Settings"),
            element("e4", "button", "Settings"),
            Element {
                ops: vec![Op::Type],
                ..element("e5", "textbox", "Search")
            },
        ]
    }

    #[test_case("Save", None, "e2" ; "the_exact_label_wins_over_a_prefix")]
    #[test_case("  save dr ", None, "e1" ; "a_prefix_ignoring_case_and_spaces")]
    #[test_case("Settings", Some("link"), "e3" ; "the_role_tells_two_apart")]
    fn a_label_names_the_element_the_op_works_on(label: &str, role: Option<&str>, id: &str) {
        let elements = page();

        let named = by_label(&elements, label, role, Op::Click).unwrap();

        assert_eq!(named.id, id);
    }

    #[test_case("Settings", None, AMBIGUOUS_LABEL, "e4" ; "two_with_the_label")]
    #[test_case("sav", None, AMBIGUOUS_LABEL, "e2" ; "two_with_the_prefix")]
    #[test_case("Search", None, NO_SUCH_LABEL, "e4" ; "one_the_op_does_not_work_on")]
    #[test_case("Publish", Some("button"), NO_SUCH_LABEL, "e2" ; "none_with_the_label")]
    #[test_case("", None, NO_SUCH_LABEL, "e1" ; "a_blank_label")]
    fn a_label_naming_none_or_several_is_refused_with_the_candidates(
        label: &str,
        role: Option<&str>,
        reason: &str,
        candidate: &str,
    ) {
        let elements = page();

        let refused = by_label(&elements, label, role, Op::Click)
            .unwrap_err()
            .to_string();

        assert!(refused.contains(reason), "{refused}");
        assert!(refused.contains(candidate), "{refused}");
    }

    #[test]
    fn changes_list_changed_then_added_then_removed() {
        let before = page();
        let mut after = page();
        after.remove(0);
        after[0].expanded = Some(true);
        after.push(element("e6", "menuitem", "Delete"));
        after[3].ops = vec![Op::Type, Op::Click];

        let (listed, left_out) = changes(&before, &after, &Membership::default());

        let summary: Vec<_> = listed
            .iter()
            .map(|change| (change.change, change.id.as_str(), change.guard.is_some()))
            .collect();
        assert_eq!(
            summary,
            [
                (ChangeKind::Changed, "e2", true),
                (ChangeKind::Added, "e6", true),
                (ChangeKind::Removed, "e1", false),
            ]
        );
        assert_eq!(listed[0].expanded, Some(true));
        assert_eq!(left_out, 0);
    }

    /// The page scrolled: one element left the bounded listing and another came into it, though
    /// the page has both all along.
    #[test]
    fn elements_only_listed_or_left_out_are_not_changes() {
        let before = page();
        let mut after = page();
        after.remove(0);
        after.push(element("e6", "button", "Older"));
        let membership = Membership {
            scans: HashMap::new(),
            unlisted: vec!["e1".to_owned()],
            seen: vec!["e6".to_owned()],
        };

        let (listed, left_out) = changes(&before, &after, &membership);

        assert!(listed.is_empty());
        assert_eq!(left_out, 0);
    }

    #[test]
    fn changes_beyond_the_most_are_counted() {
        let after: Vec<_> = (0..MAX_CHANGES + 3)
            .map(|index| element(&format!("e{index}"), "button", "Add"))
            .collect();

        let (listed, left_out) = changes(&[], &after, &Membership::default());

        assert_eq!((listed.len(), left_out), (MAX_CHANGES, 3));
    }
}
