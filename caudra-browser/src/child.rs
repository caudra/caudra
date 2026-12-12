//! The dedicated workers and frames of other sites a tab's page runs, each a CDP target of its
//! own. Chromium attaches each to the session that asked for them as it starts, paused until that
//! session lets it run, so the tab records its requests and holds them to its policies first.
//! Service workers, shared workers and worklets are no tab's: the browser shares them across tabs.

use serde::Serialize;
use serde_json::{Value, json};

pub(crate) const AUTO_ATTACH: &str = "Target.setAutoAttach";
pub(crate) const ATTACHED: &str = "Target.attachedToTarget";
pub(crate) const DETACHED: &str = "Target.detachedFromTarget";
pub(crate) const DETACH: &str = "Target.detachFromTarget";
pub(crate) const RESUME: &str = "Runtime.runIfWaitingForDebugger";
const WORKER: &str = "worker";
const IFRAME: &str = "iframe";

/// What a target a tab's page started is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChildKind {
    /// A dedicated worker of the page or of one of its frames.
    Worker,
    /// A frame of another site, which runs in a renderer of its own.
    Frame,
}

impl ChildKind {
    /// The kind of the target `info` describes, `None` for one no tab keeps.
    pub(crate) fn of(info: &Value) -> Option<Self> {
        match info["type"].as_str()? {
            WORKER => Some(Self::Worker),
            IFRAME => Some(Self::Frame),
            _ => None,
        }
    }
}

/// What `Target.setAutoAttach` takes to attach every target a session's target starts, paused
/// until the session lets it run when `paused`.
pub(crate) fn auto_attach(paused: bool) -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": paused, "flatten": true })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("worker", Some(ChildKind::Worker) ; "dedicated_worker")]
    #[test_case("iframe", Some(ChildKind::Frame) ; "frame_of_another_site")]
    #[test_case("service_worker", None ; "service_worker")]
    #[test_case("shared_worker", None ; "shared_worker")]
    #[test_case("auction_worklet", None ; "worklet")]
    fn a_tab_keeps_only_its_dedicated_workers_and_frames(kind: &str, expected: Option<ChildKind>) {
        assert_eq!(ChildKind::of(&json!({ "type": kind })), expected);
    }
}
