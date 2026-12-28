//! Attaches files to a page's file input as a user's pick does: Chromium reads them from disk, and
//! the page gets its `input` and `change` events.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::BrowserError;
use crate::agent::{DIALOG_OPEN, NO_MATCH, page_exception};
use crate::frames::{self, Locus};
use crate::observe::{self, Op};
use crate::perform::{self, Action};
use crate::tabs::{Browser, Settled};
use crate::wire::{Dialog, UploadFile};

/// The most bytes one upload attaches, all its files together.
pub const MAX_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
/// [`MAX_UPLOAD_BYTES`] in the base64 an agent call carries them in.
pub const MAX_ENCODED_UPLOAD_BYTES: usize = MAX_UPLOAD_BYTES.div_ceil(3) * 4;
pub const NO_FILES: &str = "upload needs at least one file";
pub const ONE_TARGET: &str = "upload takes one of element, label and selector";
pub const NOT_A_FILE_INPUT: &str = "not a file input, the label of one, or an element holding exactly one. Click it to open its file chooser, then upload without an element";
pub const SELECTOR_NOT_A_FILE_INPUT: &str =
    "the selector matches an element that is not a file input";
pub const ONE_FILE_ONLY: &str =
    "the file input takes one file, since it has no `multiple` attribute";
pub const NO_FILE_CHOOSER: &str = "no file chooser is open: name the file input with element and guard, label or selector, or click what opens its chooser first";
const FILE_INPUT: &str = "fileInput";
const MISSING: &str = "missing";
const UNMATCHED: &str = "unmatched";
const NODE: &str = "node";
const FILES_OF: &str = "function() { return { multiple: this.multiple, files: Array.from(this.files ?? [], (file) => ({ name: file.name, size: file.size })) }; }";

/// The file input an upload attaches to: an element of the latest observation, the one an
/// observation inside the call finds by its label, the first a CSS selector matches, shown or
/// not, or else the one whose file chooser is open.
#[derive(Debug, Clone, Default)]
pub(crate) struct Target {
    pub element: Option<String>,
    pub guard: Option<String>,
    pub label: Option<String>,
    pub role: Option<String>,
    pub selector: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attached {
    pub name: String,
    pub size: u64,
}

/// What an upload attached, as the page's file input holds it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Uploaded {
    pub tab: String,
    pub files: Vec<Attached>,
    /// The JavaScript dialog the page opened as the files arrived, which hides what the input
    /// holds until it is answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<Dialog>,
}

#[derive(Deserialize)]
struct Input {
    multiple: bool,
    files: Vec<Attached>,
}

/// Attaches `files` to `target`'s file input in tab `tab`.
pub(crate) async fn upload(
    browser: &Browser,
    tab: &str,
    target: Target,
    files: &[UploadFile],
) -> Result<Uploaded, BrowserError> {
    if files.is_empty() {
        return Err(BrowserError::Refused(NO_FILES.to_owned()));
    }
    if browser.dialog_open(tab) {
        return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
    }
    let chooser = target.element.is_none() && target.label.is_none() && target.selector.is_none();
    let (session, input) = match chooser {
        true => chooser_input(browser, tab).await?,
        false => named_input(browser, tab, target).await?,
    };
    if files.len() > 1 && !described(browser, &session, &input).await?.multiple {
        return Err(BrowserError::Refused(ONE_FILE_ONLY.to_owned()));
    }
    let paths = browser.staged(files)?;
    let attached = browser
        .settle(
            tab,
            browser.cdp.call(
                "DOM.setFileInputFiles",
                json!({ "files": paths, "objectId": input }),
                Some(&session),
            ),
        )
        .await?;
    if chooser
        && browser
            .with_tab(tab, |tab| tab.file_chooser.take())
            .flatten()
            .is_some()
    {
        browser.publish_tabs();
    }
    let (files, dialog) = match attached {
        Settled::Done(_) => (described(browser, &session, &input).await?.files, None),
        Settled::Dialog(dialog) => (Vec::new(), Some(dialog)),
    };
    Ok(Uploaded {
        tab: tab.to_owned(),
        files,
        dialog,
    })
}

/// The session of the file input whose chooser is open on tab `tab`, and its remote object there.
async fn chooser_input(browser: &Browser, tab: &str) -> Result<(String, Value), BrowserError> {
    let chooser = browser
        .with_tab(tab, |tab| tab.file_chooser.clone())
        .flatten()
        .ok_or_else(|| BrowserError::Refused(NO_FILE_CHOOSER.to_owned()))?;
    let mut resolved = browser
        .cdp
        .call(
            "DOM.resolveNode",
            json!({ "backendNodeId": chooser.backend_node_id }),
            Some(&chooser.session),
        )
        .await?;
    Ok((chooser.session, resolved["object"]["objectId"].take()))
}

/// The session of the file input `target` names on tab `tab`, and its remote object there.
async fn named_input(
    browser: &Browser,
    tab: &str,
    target: Target,
) -> Result<(String, Value), BrowserError> {
    let named = [&target.element, &target.label, &target.selector]
        .into_iter()
        .filter(|named| named.is_some())
        .count();
    if named > 1 {
        return Err(BrowserError::Refused(ONE_TARGET.to_owned()));
    }
    let (element, locus) = match target.selector.is_some() {
        true => (None, Locus::page(browser, tab)?),
        false => {
            let (id, locus) = element_of(browser, tab, target.clone()).await?;
            (Some(id), locus)
        }
    };
    let own = element.as_deref().map(|id| frames::parted(id).1);
    let args = json!([own, target.selector]);
    let mut found = observe::call_for_object(browser, &locus, FILE_INPUT, args).await?;
    if found["subtype"] == NODE {
        return Ok((locus.session, found["objectId"].take()));
    }
    let why = match found["value"].as_str() {
        Some(MISSING) => observe::STALE_ELEMENT,
        Some(UNMATCHED) => NO_MATCH,
        _ if element.is_none() => SELECTOR_NOT_A_FILE_INPUT,
        _ => NOT_A_FILE_INPUT,
    };
    Err(BrowserError::Refused(match element {
        Some(id) => format!("{id}: {why}"),
        None => why.to_owned(),
    }))
}

/// The id of the element `target` names by id and guard, checked against the page, or by label,
/// and the document that holds it.
async fn element_of(
    browser: &Browser,
    tab: &str,
    target: Target,
) -> Result<(String, Locus), BrowserError> {
    let action = Action {
        op: Op::Click,
        element: target.element,
        guard: target.guard,
        value: None,
        label: target.label,
        role: target.role,
        at: None,
        to: None,
    };
    let (action, _) = perform::named(browser, tab, action).await?;
    let id = action.element.unwrap_or_default();
    let locus = perform::check_guard(browser, tab, &id, action.guard.as_deref()).await?;
    Ok((id, locus))
}

/// Whether file input `input` takes more than one file, and the files it holds.
async fn described(browser: &Browser, session: &str, input: &Value) -> Result<Input, BrowserError> {
    let reply = browser
        .cdp
        .call(
            "Runtime.callFunctionOn",
            json!({ "objectId": input, "functionDeclaration": FILES_OF, "returnByValue": true }),
            Some(session),
        )
        .await?;
    page_exception(&reply)?;
    serde_json::from_value(reply["result"]["value"].clone())
        .map_err(|error| BrowserError::Page(error.to_string()))
}
