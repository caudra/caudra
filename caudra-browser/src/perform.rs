//! What the agent does to a page: one [`Op`] on an element an observation listed, or on the page.
//! The element must still be what the agent saw and nothing may cover it. Input goes through
//! Chromium as a user's would, then the call waits briefly for the page to react and reports what
//! followed: a navigation, a dialog, new tabs, downloads, a challenge.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;

use crate::BrowserError;
use crate::agent::DIALOG_OPEN;
use crate::observe::{self, Challenge, Element, Op, STALE_ELEMENT};
use crate::tabs::{Browser, Settled};
use crate::wire::{Dialog, Download, ServerMessage};

pub const OCCLUDED: &str = "another element covers it";
pub const NOT_EDITABLE: &str = "the element takes no typing";
pub const NO_OPTION: &str = "no option matches";
pub const GUARD_NEEDED: &str = "an op on an element needs the guard its observation gave";
pub const ELEMENT_NEEDED: &str = "this op needs an element";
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
const DEFAULT_KEY: &str = "Enter";
const CLEAR_KEY: &str = "Backspace";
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
pub(crate) struct Action {
    pub op: Op,
    pub element: Option<String>,
    pub guard: Option<String>,
    pub value: Option<String>,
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
    pub untrusted: bool,
}

/// An element as the agent script resolves it now.
#[derive(Deserialize)]
struct Resolved {
    #[serde(flatten)]
    element: Element,
    url: String,
    center: [f64; 2],
    covered: Option<String>,
    editable: bool,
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
}

/// Runs `action` on tab `tab` of project `project`.
pub(crate) async fn perform(
    browser: &Browser,
    tab: &str,
    project: &str,
    action: Action,
) -> Result<Outcome, BrowserError> {
    if browser.dialog_open(tab) {
        return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
    }
    let (navigations, url) = browser
        .with_tab(tab, |state| (state.navigations, state.url.clone()))
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
    let before = Before {
        navigations,
        url,
        tabs: tab_ids(browser, project),
        downloads: download_ids(browser, project),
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
                agent_step(browser, tab, "focusForTyping", json!([element, suggests])).await?;
                inputs = match text.is_empty() {
                    true => key_events(CLEAR_KEY).to_vec(),
                    false => vec![("Input.insertText", json!({ "text": text }))],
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
            if element.is_some() {
                agent_step(browser, tab, "focus", json!([element])).await?;
            }
            inputs = key_events(value.unwrap_or(DEFAULT_KEY)).to_vec();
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
    let guard = guard.ok_or_else(|| BrowserError::Refused(GUARD_NEEDED.to_owned()))?;
    let resolve = async |reveal: bool| -> Result<Resolved, BrowserError> {
        let found = agent_step(browser, tab, "resolve", json!([id, reveal])).await?;
        match found.is_null() {
            true => Err(refused(id, STALE_ELEMENT)),
            false => serde_json::from_value(found).map_err(page_answer),
        }
    };
    let resolved = resolve(false).await?;
    if observe::guard(&resolved.url, &resolved.element) != guard {
        return Err(refused(id, STALE_ELEMENT));
    }
    let shown = matches!(op, Op::Click | Op::Type | Op::Select);
    let resolved = match shown && !resolved.element.in_viewport {
        true => resolve(true).await?,
        false => resolved,
    };
    if op == Op::Click
        && let Some(cover) = &resolved.covered
    {
        return Err(refused(id, &format!("{OCCLUDED}: {cover}")));
    }
    Ok(resolved)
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
        outcome.guard = Some(observe::guard(&resolved.url, &resolved.element));
    }
    outcome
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

/// The key down and up a press of `key` sends: a named key, or one character.
fn key_events(key: &str) -> [(&'static str, Value); 2] {
    let (code, virtual_key, text) = match NAMED_KEYS.iter().find(|(name, _, _)| *name == key) {
        Some((_, code, virtual_key)) => {
            let text = match key {
                "Enter" => "\r",
                " " => " ",
                _ => "",
            };
            ((*code).to_owned(), *virtual_key, text.to_owned())
        }
        None => {
            let character = key.chars().next().unwrap_or(' ');
            let code = match character {
                c if c.is_ascii_alphabetic() => format!("Key{}", c.to_ascii_uppercase()),
                c if c.is_ascii_digit() => format!("Digit{c}"),
                _ => String::new(),
            };
            (
                code,
                i64::from(u32::from(character.to_ascii_uppercase())),
                key.to_owned(),
            )
        }
    };
    let down = match text.is_empty() {
        true => "rawKeyDown",
        false => "keyDown",
    };
    [
        (
            "Input.dispatchKeyEvent",
            json!({ "type": down, "key": key, "code": code, "windowsVirtualKeyCode": virtual_key, "text": text }),
        ),
        (
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": virtual_key }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("Enter", "keyDown", "Enter", 13 ; "enter_types_a_return")]
    #[test_case("Escape", "rawKeyDown", "Escape", 27 ; "escape_types_nothing")]
    #[test_case("a", "keyDown", "KeyA", 65 ; "letter")]
    fn a_press_sends_down_then_up(key: &str, down: &str, code: &str, virtual_key: i64) {
        let [(_, pressed), (_, released)] = key_events(key);
        assert_eq!(pressed["type"], down);
        assert_eq!(pressed["code"], code);
        assert_eq!(pressed["windowsVirtualKeyCode"], virtual_key);
        assert_eq!(released["type"], "keyUp");
    }
}
