//! One DOM viewer's recorder on its own session of a tab: rrweb in an isolated world under random
//! names, a helper in the page's own world, and the calls that reach the recorder.

use std::sync::Arc;

use serde_json::{Value, json};

use super::random_name;
use crate::BrowserError;
use crate::tabs::{Browser, ViewerSession};
use crate::wire::{DomInputError, DomTarget};

const RRWEB: &str = include_str!("../../assets/rrweb-record.js");
const RECORDER: &str = include_str!("../../assets/dom-recorder.js");
const SHIM: &str = include_str!("../../assets/dom-shim.js");
const RRWEB_PLACEHOLDER: &str = "__RRWEB_RECORD__";
const RECORDER_CONFIG: &str = "__DOM_RECORDER_CONFIG__";
const SHIM_CONFIG: &str = "__DOM_SHIM_CONFIG__";
const CALL: &str = "function (key, method, args) { return globalThis[key][method](...args); }";
const CALL_ELEMENT: &str = "function (key, args) { const found = globalThis[key].element(...args); return found.error ?? found; }";
const NODE_SUBTYPE: &str = "node";
const STOP: &str = "stop";
const ADD_SCRIPT: &str = "Page.addScriptToEvaluateOnNewDocument";
pub(super) const CALL_FUNCTION_ON: &str = "Runtime.callFunctionOn";

/// The recorder's names in the page, fresh for each viewer so a page cannot guess them.
struct Names {
    key: String,
    binding: String,
    world: String,
    value_event: String,
}

impl Names {
    fn new() -> Result<Self, BrowserError> {
        Ok(Self {
            key: random_name()?,
            binding: random_name()?,
            world: random_name()?,
            value_event: random_name()?,
        })
    }
}

/// What the recorder's world on the main frame answers to while it lives.
#[derive(Clone)]
pub(crate) struct Caller {
    browser: Arc<Browser>,
    session: String,
    key: String,
    context: i64,
}

impl Caller {
    /// Calls the recorder's `method`, whose `{ error }` reply names a [`DomInputError`].
    pub(crate) async fn call(&self, method: &str, args: Value) -> Result<Value, DomInputError> {
        let reply = self
            .browser
            .cdp
            .call(
                CALL_FUNCTION_ON,
                json!({ "functionDeclaration": CALL, "executionContextId": self.context, "arguments": [{ "value": self.key }, { "value": method }, { "value": args }], "returnByValue": true }),
                Some(&self.session),
            )
            .await
            .map_err(|_| DomInputError::Failed)?;
        if reply.get("exceptionDetails").is_some() {
            return Err(DomInputError::Failed);
        }
        let value = reply["result"]["value"].clone();
        match value.get("error") {
            Some(error) => {
                Err(serde_json::from_value(error.clone()).unwrap_or(DomInputError::Failed))
            }
            None => Ok(value),
        }
    }

    /// The remote object id of `target`'s element in the recorder's world, for the caller to
    /// release.
    pub(crate) async fn element(&self, target: &DomTarget) -> Result<String, DomInputError> {
        let args = json!([target.doc, target.generation, target.node]);
        let reply = self
            .browser
            .cdp
            .call(
                CALL_FUNCTION_ON,
                json!({ "functionDeclaration": CALL_ELEMENT, "executionContextId": self.context, "arguments": [{ "value": self.key }, { "value": args }] }),
                Some(&self.session),
            )
            .await
            .map_err(|_| DomInputError::Failed)?;
        if reply.get("exceptionDetails").is_some() {
            return Err(DomInputError::Failed);
        }
        let result = &reply["result"];
        if result["subtype"] == NODE_SUBTYPE
            && let Some(object) = result["objectId"].as_str()
        {
            return Ok(object.to_owned());
        }
        Err(serde_json::from_value(result["value"].clone()).unwrap_or(DomInputError::Failed))
    }
}

pub(crate) struct Recorder {
    browser: Arc<Browser>,
    session: String,
    /// The tab's main frame, whose world alone may send batches.
    frame: String,
    names: Names,
    scripts: Vec<String>,
    context: Option<i64>,
}

impl Recorder {
    /// Starts recording on `session`, whose events the viewer already receives, so the first
    /// snapshot cannot come before anyone listens. The current document's recorder starts without
    /// waiting for its snapshot, which a large page takes long to build, so the viewer's snapshot
    /// deadline still counts.
    pub(crate) async fn start(session: &ViewerSession) -> Result<Self, BrowserError> {
        let names = Names::new()?;
        session.call("Runtime.enable", json!({})).await?;
        session
            .call(
                "Runtime.addBinding",
                json!({ "name": names.binding, "executionContextName": names.world }),
            )
            .await?;
        let shim = SHIM.replace(SHIM_CONFIG, &json!(names.value_event).to_string());
        let config =
            json!({ "key": names.key, "binding": names.binding, "valueEvent": names.value_event });
        let recorder = RECORDER
            .replace(RECORDER_CONFIG, &config.to_string())
            .replace(RRWEB_PLACEHOLDER, RRWEB);
        let mut scripts = Vec::new();
        for params in [
            json!({ "source": shim, "runImmediately": true }),
            json!({ "source": recorder, "worldName": names.world }),
        ] {
            let added = session.call(ADD_SCRIPT, params).await?;
            scripts.push(added["identifier"].as_str().unwrap_or_default().to_owned());
        }
        let world = session
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": session.target(), "worldName": names.world }),
            )
            .await?;
        session.notify(
            "Runtime.evaluate",
            json!({ "expression": recorder, "contextId": world["executionContextId"] }),
        );
        Ok(Self {
            browser: Arc::clone(session.browser()),
            session: session.id().to_owned(),
            frame: session.target().to_owned(),
            names,
            scripts,
            context: None,
        })
    }

    pub(crate) fn context(&self) -> Option<i64> {
        self.context
    }

    pub(crate) fn caller(&self) -> Option<Caller> {
        Some(Caller {
            browser: Arc::clone(&self.browser),
            session: self.session.clone(),
            key: self.names.key.clone(),
            context: self.context?,
        })
    }

    /// Follows the recorder's world through `event`, and returns a batch it sent: only one from
    /// the main frame's world counts, and the page's own scripts cannot reach that binding.
    pub(crate) fn on_event(&mut self, event: &Value) -> Option<String> {
        let params = &event["params"];
        match event["method"].as_str()? {
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                if context["name"] == self.names.world.as_str()
                    && context["auxData"]["frameId"] == self.frame.as_str()
                {
                    self.context = context["id"].as_i64();
                }
            }
            "Runtime.executionContextDestroyed" => {
                if params["executionContextId"].as_i64() == self.context {
                    self.context = None;
                }
            }
            "Runtime.executionContextsCleared" => self.context = None,
            "Runtime.bindingCalled"
                if params["name"] == self.names.binding.as_str()
                    && params["executionContextId"].as_i64().is_some()
                    && params["executionContextId"].as_i64() == self.context =>
            {
                return params["payload"].as_str().map(str::to_owned);
            }
            _ => {}
        }
        None
    }
}

/// Stops rrweb in the page and takes the scripts and the binding back. Sent without waiting, ahead
/// of the session's own detach.
impl Drop for Recorder {
    fn drop(&mut self) {
        let cdp = &self.browser.cdp;
        let session = Some(self.session.as_str());
        if let Some(context) = self.context {
            cdp.notify(
                CALL_FUNCTION_ON,
                json!({ "functionDeclaration": CALL, "executionContextId": context, "arguments": [{ "value": self.names.key }, { "value": STOP }, { "value": [] }] }),
                session,
            );
        }
        for identifier in &self.scripts {
            cdp.notify(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": identifier }),
                session,
            );
        }
        cdp.notify(
            "Runtime.removeBinding",
            json!({ "name": self.names.binding }),
            session,
        );
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    /// `@rrweb/record` 2.2.0's published `dist/record.umd.min.cjs`, which the asset holds unchanged
    /// behind its MIT notice. Updating the copy means updating this, and the notice, on purpose.
    const RRWEB_SHA256: &str = "2367677ce53cda568394c3a60260b1c0ce7c1e14dc0224ecf1d2e080e725448e";
    const NOTICE_END: &str = " */\n";

    #[test]
    fn the_vendored_recorder_is_the_pinned_upstream_file() {
        let (notice, copied) = RRWEB.split_once(NOTICE_END).unwrap();
        let digest = Sha256::digest(copied.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(hex, RRWEB_SHA256);
        assert!(notice.contains(RRWEB_SHA256));
    }

    #[test]
    fn the_recorder_templates_hold_their_placeholders() {
        assert!(RECORDER.contains(RRWEB_PLACEHOLDER));
        assert!(RECORDER.contains(RECORDER_CONFIG));
        assert!(SHIM.contains(SHIM_CONFIG));
    }
}
