//! Tools a `code` snippet reaches through a module instead of the model calling them: they stay
//! registered, so permissions, records, the ledger and their cards work as they always did, but
//! dispatch runs one only for the module call that names it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::media::MediaHash;
use serde::Serialize;
use serde_json::Value;

use super::names::{
    BROWSER_MODULE, COMPUTER_MODULE, DOCS_MODULE, DRAWING_MODULE, GRAPH_MODULE, HOST_MODULE,
    IMAGE_MODULE, MESSAGING_MODULE, PDF_MODULE, RENDER_MODULE, SHEET_MODULE, TYPST_MODULE,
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
    ("drawing", DRAWING_MODULE, "await drawing.<action>(...)"),
    ("graph", GRAPH_MODULE, "await graph.<action>(...)"),
    ("typst", TYPST_MODULE, "await typst.<action>(...)"),
    ("pdf", PDF_MODULE, "await pdf.<action>(...)"),
    ("docs", DOCS_MODULE, "await docs.<action>(...)"),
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
    ("browser", BROWSER_MODULE, "await browser.<action>(...)"),
    ("computer", COMPUTER_MODULE, "await computer.<action>(...)"),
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
/// receives in `value` when it has more than its text, and marks it `lost` when the service it
/// reads was out of reach. `run` is what the earlier calls of its `code` run left.
#[derive(Clone, Debug)]
pub struct HostedCall {
    tool: &'static str,
    pub called_as: String,
    guarded: String,
    answer: Arc<HostedAnswer>,
    run: HostedRun,
    covered: bool,
}

/// What the tool leaves its module call. Kept behind one pointer, so every context that carries
/// the call, and every nested dispatch future holding one, stays as small as it can.
#[derive(Debug, Default)]
struct HostedAnswer {
    value: Mutex<Option<Value>>,
    lost: AtomicBool,
}

impl HostedCall {
    pub fn new(tool: &'static str, called_as: String) -> Self {
        Self {
            tool,
            called_as,
            guarded: tool.to_owned(),
            answer: Arc::default(),
            run: HostedRun::default(),
            covered: false,
        }
    }

    /// The same call, which limits and tool guards know as `guarded`.
    pub fn guarded_as(self, guarded: String) -> Self {
        Self { guarded, ..self }
    }

    /// The same call, made by the `code` run whose calls share `run`.
    pub fn in_run(self, run: HostedRun) -> Self {
        Self { run, ..self }
    }

    /// The same call as the read that ends a durable call's wait. The start it follows was let
    /// through, so dispatch asks nothing for it as long as it only reads.
    pub fn covered(self) -> Self {
        Self {
            covered: true,
            ..self
        }
    }

    pub fn is_covered(&self) -> bool {
        self.covered
    }

    pub fn run(&self) -> &HostedRun {
        &self.run
    }

    pub fn is_for(&self, tool: &str) -> bool {
        self.tool == tool
    }

    pub fn guarded(&self) -> &str {
        &self.guarded
    }

    pub fn offer(&self, value: Value) {
        *self
            .answer
            .value
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(value);
    }

    /// Offers a runtime's answer, tagged as `{"kind", "detail"}`, as its `detail`: the record
    /// itself, or `None` for an answer that carries none.
    pub fn offer_detail(&self, answer: &impl Serialize) {
        if let Ok(mut value) = serde_json::to_value(answer) {
            self.offer(value[DETAIL_FIELD].take());
        }
    }

    pub fn take(&self) -> Option<Value> {
        self.answer
            .value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Marks the call failed because the service it reads could not answer, or did not know
    /// this session yet: a later try may get through, unlike a refusal.
    pub fn mark_lost(&self) {
        self.answer.lost.store(true, Ordering::Release);
    }

    pub fn is_lost(&self) -> bool {
        self.answer.lost.load(Ordering::Acquire)
    }
}

/// What the hosted calls of one `code` run leave for the calls after them, until the run's result
/// is committed: the version each file was left at and the step that left it, the files whose
/// other side's changes a call told, and the next step.
#[derive(Clone, Debug, Default)]
pub struct HostedRun(Arc<Mutex<Left>>);

#[derive(Debug, Default)]
struct Left {
    versions: BTreeMap<String, LeftVersion>,
    told: BTreeSet<String>,
    steps: u64,
}

/// The version of a file a call of a `code` run left or read, and the step it took doing so.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftVersion {
    pub version: MediaHash,
    pub step: u64,
}

impl HostedRun {
    /// The version of the file at `path` that the run's last call on it left or read, with that
    /// call's step.
    pub fn left(&self, path: &Path) -> Option<LeftVersion> {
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
    /// side changed when `told`: the step it takes, the run's next.
    pub fn leave(&self, path: &Path, version: MediaHash, told: bool) -> u64 {
        let path = path.to_string_lossy().into_owned();
        let mut left = self.lock();
        if told {
            left.told.insert(path.clone());
        }
        let step = left.steps;
        left.steps += 1;
        left.versions.insert(path, LeftVersion { version, step });
        step
    }

    fn lock(&self) -> MutexGuard<'_, Left> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A version of a file that a hosted call left or read, what the call told of the other side's
/// changes, `step`, the call's place in the order the calls of its `code` run left their files,
/// and `follows`, the step of the call of the run whose version this call compared the file with,
/// rather than with the version last seen. It counts as seen only once a result whose model text
/// holds `told` is committed to the conversation, and, with `follows`, only if that call counts.
#[derive(Clone, Copy, Debug)]
pub struct Observed<'a> {
    pub path: &'a str,
    pub version: &'a MediaHash,
    pub told: Option<&'a str>,
    pub step: Option<u64>,
    pub follows: Option<u64>,
}

/// Each version a hosted call in `output` left or read that counts as seen once the result is
/// committed, in the order seeing them must take. A call counts when `delivered` says the model
/// text holds what it told and, with `follows`, the call of its run it follows on the file
/// counts. Calls run at once, so the order they began need not be the order they left their
/// files in: each run gives its calls by step, so the version it left last is seen last.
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

/// The observations of one run that count, by step. A call only follows one that took an earlier
/// step, so by the time one pass reaches a call, whether the call it follows counted is settled.
/// Outputs without a step come first, in the order their calls began.
fn credited<'o>(
    observations: impl Iterator<Item = Observed<'o>>,
    delivered: &dyn Fn(&str) -> bool,
) -> Vec<Observed<'o>> {
    let mut observations: Vec<Observed<'o>> = observations.collect();
    observations.sort_by_key(|observed| observed.step);
    let mut credited: Vec<Observed<'o>> = Vec::new();
    for observed in observations {
        let follows_counted = observed.follows.is_none_or(|follows| {
            credited
                .iter()
                .any(|counted| counted.step == Some(follows) && counted.path == observed.path)
        });
        if follows_counted && observed.told.is_none_or(delivered) {
            credited.push(observed);
        }
    }
    credited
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
