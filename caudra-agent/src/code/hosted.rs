//! Tools a `code` snippet reaches through a module instead of the model calling them: they stay
//! registered, so permissions, records, the ledger and their cards work as they always did, but
//! dispatch runs one only for the module call that names it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::media::MediaHash;
use serde::Serialize;
use serde_json::Value;

use super::names::{
    AUTOMATION_MODULE, BROWSER_MODULE, HOST_MODULE, IMAGE_MODULE, MESSAGING_MODULE, RENDER_MODULE,
    SHEET_MODULE,
};
use crate::tools::native::peers::{
    COMMISSION_NAME, LIST_NAME, PUBLISH_NAME, READ_NAME, SEND_NAME, WORK_NAME,
};
use crate::types::ToolOutput;

const DETAIL_FIELD: &str = "detail";
const JSON_QUOTE: char = '"';

/// Each of [`caudra_config::CODE_HOSTED_TOOLS`] with the module that reaches it and the module
/// call that replaced calling it directly.
const HOSTED_CALLS: &[(&str, &str, &str)] = &[
    (
        "html_render",
        RENDER_MODULE,
        "await render.html(html, { title })",
    ),
    ("sheet", SHEET_MODULE, "await sheet.<action>(...)"),
    (
        "image_generate",
        IMAGE_MODULE,
        "await image.generate(prompt, out)",
    ),
    (
        "execution_environment",
        HOST_MODULE,
        "await host.environment()",
    ),
    (
        "automation",
        AUTOMATION_MODULE,
        "await automation.<action>(...)",
    ),
    ("browser", BROWSER_MODULE, "await browser.<action>(...)"),
    (LIST_NAME, MESSAGING_MODULE, "await messaging.sessions()"),
    (
        SEND_NAME,
        MESSAGING_MODULE,
        "await messaging.send(target, text, { reply_to })",
    ),
    (
        PUBLISH_NAME,
        MESSAGING_MODULE,
        "await messaging.publish(text, { topic })",
    ),
    (
        READ_NAME,
        MESSAGING_MODULE,
        "await messaging.read({ topic })",
    ),
    (
        COMMISSION_NAME,
        MESSAGING_MODULE,
        "await messaging.commission(target, text) or messaging.<action>_commission(commission, ...)",
    ),
    (
        WORK_NAME,
        MESSAGING_MODULE,
        "await messaging.work() or messaging.<action>_work(work, ...)",
    ),
];

/// One module call of a hosted tool, carried on the call's context: dispatch accepts the tool for
/// it alone, shows `called_as` in the permission prompt, and the tool leaves what the snippet
/// receives in `value` when it has more than its text. `run` is what the earlier calls of its
/// `code` run left.
#[derive(Clone, Debug)]
pub struct HostedCall {
    tool: &'static str,
    pub called_as: String,
    value: Arc<Mutex<Option<Value>>>,
    run: HostedRun,
}

impl HostedCall {
    pub fn new(tool: &'static str, called_as: String) -> Self {
        Self {
            tool,
            called_as,
            value: Arc::default(),
            run: HostedRun::default(),
        }
    }

    /// The same call, made by the `code` run whose calls share `run`.
    pub fn in_run(self, run: HostedRun) -> Self {
        Self { run, ..self }
    }

    pub fn run(&self) -> &HostedRun {
        &self.run
    }

    pub fn is_for(&self, tool: &str) -> bool {
        self.tool == tool
    }

    pub fn offer(&self, value: Value) {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
    }

    /// Offers a runtime's answer, tagged as `{"kind", "detail"}`, as its `detail`: the record
    /// itself, or `None` for an answer that carries none.
    pub fn offer_detail(&self, answer: &impl Serialize) {
        if let Ok(mut value) = serde_json::to_value(answer) {
            self.offer(value[DETAIL_FIELD].take());
        }
    }

    pub fn take(&self) -> Option<Value> {
        self.value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// What the hosted calls of one `code` run leave for the calls after them, until the run's result
/// is committed: the version each file was left at, and the files whose other side's changes a
/// call told.
#[derive(Clone, Debug, Default)]
pub struct HostedRun(Arc<Mutex<Left>>);

#[derive(Debug, Default)]
struct Left {
    versions: BTreeMap<String, MediaHash>,
    told: BTreeSet<String>,
}

impl HostedRun {
    /// The version of the file at `path` that the run's last call on it left or read.
    pub fn left(&self, path: &Path) -> Option<MediaHash> {
        self.lock()
            .versions
            .get(path.to_string_lossy().as_ref())
            .cloned()
    }

    /// Whether a call of the run told what the other side changed in the file at `path`.
    pub fn told(&self, path: &Path) -> bool {
        self.lock().told.contains(path.to_string_lossy().as_ref())
    }

    /// A call of the run left or read `version` of the file at `path`, and told what the other
    /// side changed when `told`.
    pub fn leave(&self, path: &Path, version: MediaHash, told: bool) {
        let path = path.to_string_lossy().into_owned();
        let mut left = self.lock();
        if told {
            left.told.insert(path.clone());
        }
        left.versions.insert(path, version);
    }

    fn lock(&self) -> MutexGuard<'_, Left> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A version of a file that a hosted call left or read, what the call told of the other side's
/// changes, and `after`, the version an earlier call of its `code` run left that the call
/// compared the file with, rather than with the version last seen. It counts as seen only once
/// a result whose model text holds `told` is committed to the conversation, and, with `after`,
/// only if a call of the run that left `after` counts too.
#[derive(Clone, Copy, Debug)]
pub struct Observed<'a> {
    pub path: &'a str,
    pub version: &'a MediaHash,
    pub told: Option<&'a str>,
    pub after: Option<&'a MediaHash>,
}

/// Each version a hosted call in `output` left or read that counts as seen once the result is
/// committed, in the order seeing them must take. A call counts when `delivered` says the model
/// text holds what it told and, with `after`, a counted call of its run on the file left
/// `after`. Calls run at once, so the order they began need not be the order they left the file
/// in: each run gives first its calls with no `after`, then, layer by layer, each call whose
/// `after` a call of an earlier layer left, in the order the calls began within a layer.
pub fn seen_once_committed<'o>(
    output: &'o ToolOutput,
    delivered: &dyn Fn(&str) -> bool,
) -> Vec<Observed<'o>> {
    let mut seen = Vec::new();
    collect(output, delivered, &mut seen);
    seen
}

fn collect<'o>(
    output: &'o ToolOutput,
    delivered: &dyn Fn(&str) -> bool,
    seen: &mut Vec<Observed<'o>>,
) {
    match output {
        ToolOutput::Code(run) => seen.extend(credited(
            run.calls.iter().filter_map(|call| call.observed()),
            delivered,
        )),
        ToolOutput::Batch { entries, .. } => entries
            .iter()
            .filter_map(|entry| entry.output.as_ref())
            .for_each(|output| collect(output, delivered, seen)),
        output => seen.extend(credited(output.observed().into_iter(), delivered)),
    }
}

/// The observations of one run that count, in the layers [`seen_once_committed`] gives.
fn credited<'o>(
    observations: impl Iterator<Item = Observed<'o>>,
    delivered: &dyn Fn(&str) -> bool,
) -> Vec<Observed<'o>> {
    let mut pending: Vec<Observed<'o>> = observations
        .filter(|observed| observed.told.is_none_or(delivered))
        .collect();
    let mut credited: Vec<Observed<'o>> = Vec::new();
    loop {
        let (layer, rest): (Vec<_>, Vec<_>) = pending.into_iter().partition(|observed| {
            observed.after.is_none_or(|after| {
                credited
                    .iter()
                    .any(|counted| counted.path == observed.path && counted.version == after)
            })
        });
        if layer.is_empty() {
            return credited;
        }
        credited.extend(layer);
        pending = rest;
    }
}

/// Whether `text` holds `told` as written, or as a JSON string shows it, the way a snippet's
/// printed or returned answer carries it.
pub fn holds(text: &str, told: &str) -> bool {
    text.contains(told)
        || serde_json::to_string(told).is_ok_and(|json| {
            text.contains(
                json.strip_prefix(JSON_QUOTE)
                    .and_then(|json| json.strip_suffix(JSON_QUOTE))
                    .unwrap_or(json.as_str()),
            )
        })
}

/// The module call a snippet makes in place of calling hosted `tool` directly.
pub fn module_call(tool: &str) -> Option<&'static str> {
    hosted(tool).map(|(_, _, call)| *call)
}

/// The module a snippet reaches hosted `tool` through.
pub fn hosted_module(tool: &str) -> Option<&'static str> {
    hosted(tool).map(|(_, module, _)| *module)
}

fn hosted(tool: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    HOSTED_CALLS.iter().find(|(hosted, _, _)| *hosted == tool)
}

/// Why a direct call of `tool` does not run, when only a module call may run it.
pub fn direct_call_refusal(tool: &str) -> Option<String> {
    module_call(tool).map(|call| {
        format!("`{tool}` is called from the `code` tool: `{call}`. See `help()` in a snippet.")
    })
}

#[cfg(test)]
mod tests {
    use caudra_config::CODE_HOSTED_TOOLS;

    use super::*;

    #[test]
    fn every_hosted_tool_names_its_module_call() {
        for tool in CODE_HOSTED_TOOLS {
            assert!(direct_call_refusal(tool).is_some(), "{tool}");
            assert!(hosted_module(tool).is_some(), "{tool}");
        }
        assert_eq!(HOSTED_CALLS.len(), CODE_HOSTED_TOOLS.len());
    }
}
