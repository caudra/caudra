//! What the agent does to a page: one [`Op`] on an element an observation listed, or on the page.
//! The element must still be what the agent saw and nothing may cover it, or be the one element
//! an observation inside the call lists with the label the agent named. Input goes through
//! Chromium as a user's would, then the call waits briefly for the page to react and reports what
//! followed: a navigation, a dialog, new tabs, downloads, a challenge, and the elements it added,
//! removed or changed.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;

use crate::BrowserError;
use crate::agent::DIALOG_OPEN;
use crate::observe::{self, Challenge, Element, Lens, Membership, Observation, Op, STALE_ELEMENT};
use crate::tabs::{Browser, Settled};
use crate::viewer::INSERT_TEXT;
use crate::wire::{Dialog, Download, ServerMessage};

pub const OCCLUDED: &str = "another element covers it";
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
    covered: Option<String>,
    editable: bool,
    /// Whether typing edits a rich text editor rather than an input or a textarea.
    rich: bool,
    date: bool,
    suggests: bool,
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
    /// The scan and the elements of an observation just before the op, when it could observe
    /// the page.
    observed: Option<(u64, Vec<Element>)>,
}

/// Runs `action` on tab `tab` of project `project`.
pub(crate) async fn perform(
    browser: &Browser,
    tab: &str,
    project: &str,
    action: Action,
) -> Result<Outcome, BrowserError> {
    let (navigations, url) = browser
        .with_tab(tab, |state| (state.navigations, state.url.clone()))
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
    let (action, observed) = named(browser, tab, action).await?;
    let before = Before {
        navigations,
        url,
        tabs: tab_ids(browser, project),
        downloads: download_ids(browser, project),
        observed: observed.map(|(observation, membership)| (membership.scan, observation.elements)),
    };
    let target = match &action.element {
        Some(id) => Some(target(browser, tab, id, action.guard.as_deref(), action.op).await?),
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
    let element = target.as_ref().map(|target| target.element.id.as_str());
    let mut settle_within = INPUT_SETTLE;
    let mut suggests = false;
    let mut inputs = Vec::new();
    match (action.op, &target) {
        (Op::Wait, _) => {
            let within = value
                .and_then(|value| value.parse().ok())
                .map_or(DEFAULT_WAIT, Duration::from_millis)
                .min(MAX_WAIT);
            outcome.settled = settle(browser, tab, within, false, Some(QUIET)).await;
            return Ok(aftermath(browser, tab, project, before, None, outcome).await);
        }
        (Op::Click, Some(target)) => {
            outcome.at = Some(target.center);
            inputs = click(browser, tab, target.center, action.op);
        }
        (Op::Type, Some(target)) => {
            if !target.editable {
                return Err(refused(&target.element.id, NOT_EDITABLE));
            }
            let text = value.unwrap_or_default();
            outcome.at = Some(target.center);
            cursor(browser, tab, target.center, action.op);
            if target.date {
                agent_step(browser, tab, "setValue", json!([element, text])).await?;
            } else {
                suggests = target.suggests;
                let focused =
                    agent_step(browser, tab, "focusForTyping", json!([element, suggests])).await?;
                if focused != json!(true) {
                    return Err(refused(&target.element.id, NOT_FOCUSED));
                }
                inputs = match (text.is_empty(), target.rich) {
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
        (Op::Select, Some(target)) => {
            let wanted = value.unwrap_or_default();
            let choice = agent_step(browser, tab, "choose", json!([element, wanted])).await?;
            let choice: Choice = serde_json::from_value(choice).map_err(page_answer)?;
            if choice.missing {
                return Err(refused(&target.element.id, STALE_ELEMENT));
            }
            let Some(chosen) = choice.chosen else {
                return Err(refused(
                    &target.element.id,
                    &format!("{NO_OPTION} {wanted:?}; options: {:?}", choice.options),
                ));
            };
            outcome.chosen = Some(chosen);
            if let Some(at) = choice.click {
                outcome.at = Some(at);
                inputs = click(browser, tab, at, action.op);
            }
        }
        (Op::Press, _) => {
            if let Some(id) = element
                && agent_step(browser, tab, "focus", json!([id])).await? != json!(true)
            {
                return Err(refused(id, NOT_FOCUSED));
            }
            inputs = key_events(value.unwrap_or(DEFAULT_KEY))?.to_vec();
        }
        (Op::ScrollUp | Op::ScrollDown, _) => {
            let down = action.op == Op::ScrollDown;
            let scrolled = agent_step(browser, tab, "scroll", json!([element, down])).await?;
            if scrolled.is_null() {
                return Err(refused(element.unwrap_or_default(), STALE_ELEMENT));
            }
            outcome.scrolled = Some(serde_json::from_value(scrolled).map_err(page_answer)?);
        }
        (Op::Click | Op::Type | Op::Select, None) => {
            return Err(BrowserError::Refused(ELEMENT_NEEDED.to_owned()));
        }
    }
    let session = browser.session_of(tab)?;
    for (method, params) in inputs {
        let sent = browser
            .settle(tab, browser.cdp.call(method, params, Some(&session)))
            .await?;
        match sent {
            Settled::Done(reply) => crate::agent::page_exception(&reply)?,
            Settled::Dialog(_) => break,
        }
    }
    outcome.settled = settle(browser, tab, settle_within, suggests, None).await;
    let element = target.map(|target| target.element.id);
    Ok(aftermath(browser, tab, project, before, element, outcome).await)
}

/// `action` with its element named by id and guard, found by its label in an observation of tab
/// `tab` when it names one, and that observation: `None` when the page could not be observed.
pub(crate) async fn named(
    browser: &Browser,
    tab: &str,
    action: Action,
) -> Result<(Action, Option<(Observation, Membership)>), BrowserError> {
    if browser.dialog_open(tab) {
        return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
    }
    let lens = Lens {
        label: action.label.as_deref(),
        since: None,
    };
    let observing = observe::observe_through(browser, tab, &lens);
    let observed = match (&action.element, &action.label) {
        (Some(_), Some(_)) => return Err(BrowserError::Refused(LABEL_OR_ELEMENT.to_owned())),
        (None, Some(_)) => match observing.await? {
            (paused, _) if paused.dialog.is_some() => {
                return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
            }
            observed => Some(observed),
        },
        (_, None) => observing
            .await
            .ok()
            .filter(|(observation, _)| observation.dialog.is_none()),
    };
    let (element, guard) = match (&action.label, &observed) {
        (Some(label), Some((observation, _))) => {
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
/// action with its element named by id and guard, and that element as the page shows it now,
/// brought into view when the op works on it in view.
pub(crate) async fn prepare(
    browser: &Browser,
    tab: &str,
    action: Action,
) -> Result<(Action, Option<Element>), BrowserError> {
    let (action, _) = named(browser, tab, action).await?;
    let element = match (&action.element, action.op) {
        (Some(id), op) => {
            let resolved = target(browser, tab, id, action.guard.as_deref(), op).await?;
            if op == Op::Type && !resolved.editable {
                return Err(refused(id, NOT_EDITABLE));
            }
            Some(resolved.element)
        }
        (None, Op::Click | Op::Type | Op::Select) => {
            return Err(BrowserError::Refused(ELEMENT_NEEDED.to_owned()));
        }
        (None, _) => None,
    };
    Ok((action, element))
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
) -> Result<Resolved, BrowserError> {
    let resolved = guarded(browser, tab, id, guard).await?;
    let shown = matches!(op, Op::Click | Op::Type | Op::Select);
    let resolved = match shown && !resolved.element.in_viewport {
        true => resolve(browser, tab, id, true).await?,
        false => resolved,
    };
    if op == Op::Click
        && let Some(cover) = &resolved.covered
    {
        return Err(refused(id, &format!("{OCCLUDED}: {cover}")));
    }
    Ok(resolved)
}

/// Element `id` of tab `tab` where it is now, refused unless `guard` is its guard now.
async fn guarded(
    browser: &Browser,
    tab: &str,
    id: &str,
    guard: Option<&str>,
) -> Result<Resolved, BrowserError> {
    let guard = guard.ok_or_else(|| BrowserError::Refused(GUARD_NEEDED.to_owned()))?;
    let resolved = resolve(browser, tab, id, false).await?;
    match observe::guard(&resolved.doc, &resolved.url, &resolved.element) == guard {
        true => Ok(resolved),
        false => Err(refused(id, STALE_ELEMENT)),
    }
}

/// Refuses element `id` of tab `tab` unless `guard` is its guard now.
pub(crate) async fn check_guard(
    browser: &Browser,
    tab: &str,
    id: &str,
    guard: Option<&str>,
) -> Result<(), BrowserError> {
    guarded(browser, tab, id, guard).await.map(drop)
}

/// Element `id` of tab `tab` as the agent script finds it, scrolled into view first with
/// `reveal` when it is out of view.
async fn resolve(
    browser: &Browser,
    tab: &str,
    id: &str,
    reveal: bool,
) -> Result<Resolved, BrowserError> {
    let found = agent_step(browser, tab, "resolve", json!([id, reveal])).await?;
    match found.is_null() {
        true => Err(refused(id, STALE_ELEMENT)),
        false => serde_json::from_value(found).map_err(page_answer),
    }
}

/// Calls the agent script, refused while a dialog pauses the page.
async fn agent_step(
    browser: &Browser,
    tab: &str,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    browser
        .unless_dialog(tab, observe::call(browser, tab, method, args))
        .await
        .unwrap_or_else(|| Err(BrowserError::Refused(DIALOG_OPEN.to_owned())))
}

/// Waits up to `within` for the page to react: for two animation frames, for a change when
/// `change`, or for `quiet` without one.
async fn settle(
    browser: &Browser,
    tab: &str,
    within: Duration,
    change: bool,
    quiet: Option<Duration>,
) -> Settle {
    let millis = |duration: Duration| duration.as_millis() as u64;
    let args = json!([millis(within), change, quiet.map(millis)]);
    let waited = browser.unless_dialog(tab, observe::call(browser, tab, "settle", args));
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
    outcome.challenge = agent_step(browser, tab, "challenge", json!([]))
        .await
        .ok()
        .and_then(|challenge| serde_json::from_value(challenge).ok());
    if let Some(id) = element.filter(|_| !moved)
        && let Ok(found) = agent_step(browser, tab, "resolve", json!([id, false])).await
        && let Ok(resolved) = serde_json::from_value::<Resolved>(found)
    {
        outcome.guard = Some(observe::guard(
            &resolved.doc,
            &resolved.url,
            &resolved.element,
        ));
    }
    if let Some((scan, earlier)) = before.observed.filter(|_| !moved) {
        let lens = Lens {
            label: None,
            since: Some((scan, &earlier)),
        };
        if let Ok((now, membership)) = observe::observe_through(browser, tab, &lens).await
            && now.dialog.is_none()
        {
            (outcome.changes, outcome.changes_left_out) =
                changes(&earlier, &now.elements, &membership);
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

/// A left click at `at`, once viewers were shown where.
fn click(browser: &Browser, tab: &str, at: [f64; 2], op: Op) -> Vec<(&'static str, Value)> {
    cursor(browser, tab, at, op);
    let [x, y] = at;
    let mouse = |kind: &str, button: &str| json!({ "type": kind, "x": x, "y": y, "button": button, "clickCount": 1 });
    vec![
        ("Input.dispatchMouseEvent", mouse("mouseMoved", "none")),
        ("Input.dispatchMouseEvent", mouse("mousePressed", "left")),
        ("Input.dispatchMouseEvent", mouse("mouseReleased", "left")),
    ]
}

/// `text` as a user types it into a rich text editor: each line inserted, with [`LINE_BREAK`]
/// between them, a break that ends the text included.
fn typed_lines(text: &str) -> Result<Vec<(&'static str, Value)>, BrowserError> {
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

fn insert_text(text: &str) -> (&'static str, Value) {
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
fn key_events(press: &str) -> Result<[(&'static str, Value); 2], BrowserError> {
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
        ("Input.dispatchKeyEvent", params)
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
            scan: 2,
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
