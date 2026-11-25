//! Tools a `code` snippet reaches through a module instead of the model calling them: they stay
//! registered, so permissions, records, the ledger and their cards work as they always did, but
//! dispatch runs one only for the module call that names it.

use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::Value;

use super::names::{
    AUTOMATION_MODULE, BROWSER_MODULE, DRAWING_MODULE, HOST_MODULE, IMAGE_MODULE, MESSAGING_MODULE,
    RENDER_MODULE, SHEET_MODULE,
};
use crate::tools::native::peers::{
    COMMISSION_NAME, LIST_NAME, PUBLISH_NAME, READ_NAME, SEND_NAME, WORK_NAME,
};

const DETAIL_FIELD: &str = "detail";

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
/// receives in `value` when it has more than its text.
#[derive(Clone, Debug)]
pub struct HostedCall {
    tool: &'static str,
    pub called_as: String,
    value: Arc<Mutex<Option<Value>>>,
}

impl HostedCall {
    pub fn new(tool: &'static str, called_as: String) -> Self {
        Self {
            tool,
            called_as,
            value: Arc::default(),
        }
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
