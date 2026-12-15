//! The dedicated workers and frames of other sites a cpu capture profiles beside the tab's page,
//! each in a profile of its own. Chromium attaches each to the capture's session, those running
//! as it starts and those started while it records, without pausing them: the tab's own session
//! already holds each new one until it is ready.

use serde_json::{Value, json};

use super::cpu::{ProfileError, Tree};
use super::{COLLECT_GARBAGE, STOP_DEADLINE};
use crate::CdpError;
use crate::capture::CaptureSession;
use crate::child::{self, ATTACHED, AUTO_ATTACH, ChildKind};
use crate::network::redact;

/// The most workers and frames one capture profiles.
const MAX_THREADS: usize = 8;
const PROFILER_STOP: &str = "Profiler.stop";
const TARGET_INFO: &str = "Target.getTargetInfo";

/// A worker or frame a capture profiles.
struct Thread {
    session: String,
    target: String,
    kind: ChildKind,
    url: String,
}

/// The workers and frames a cpu capture profiles, and how many it left out past
/// [`MAX_THREADS`].
#[derive(Default)]
pub(super) struct Threads {
    profiled: Vec<Thread>,
    left_out: usize,
}

/// A worker's or frame's profile as Chromium handed it over, to read off the async runtime.
pub(super) struct Stopped {
    kind: ChildKind,
    url: String,
    profile: Value,
}

impl Threads {
    /// Has Chromium attach the workers and frames of the tab `session` records to it. It tells of
    /// those already running before it answers.
    pub(super) async fn watch(session: &CaptureSession) -> Result<Self, CdpError> {
        session.call(AUTO_ATTACH, child::auto_attach(false)).await?;
        Ok(Self::default())
    }

    /// Profiles every `interval_us` the worker or frame Chromium attached to `session`, when
    /// `event` tells of one and fewer than [`MAX_THREADS`] are profiled. Any other target, such
    /// as a service worker, is detached.
    pub(super) async fn heard(
        &mut self,
        session: &CaptureSession,
        event: &Value,
        interval_us: u32,
    ) {
        if event["method"] != ATTACHED {
            return;
        }
        let params = &event["params"];
        let Some(child) = params["sessionId"].as_str() else {
            return;
        };
        let info = &params["targetInfo"];
        let Some(kind) = ChildKind::of(info) else {
            return session.detach_child(child);
        };
        if self.profiled.len() == MAX_THREADS {
            self.left_out += 1;
            return session.detach_child(child);
        }
        let started = async {
            for (method, params) in [
                ("Profiler.enable", json!({})),
                (
                    "Profiler.setSamplingInterval",
                    json!({ "interval": interval_us }),
                ),
                (COLLECT_GARBAGE, json!({})),
                ("Profiler.start", json!({})),
            ] {
                session
                    .call_child(child, method, params, STOP_DEADLINE)
                    .await?;
            }
            Ok::<_, CdpError>(())
        };
        match started.await {
            Ok(()) => self.profiled.push(Thread {
                session: child.to_owned(),
                target: info["targetId"].as_str().unwrap_or_default().to_owned(),
                kind,
                url: info["url"].as_str().unwrap_or_default().to_owned(),
            }),
            Err(error) => {
                tracing::debug!(%error, ?kind, "a cpu capture could not profile a worker or frame");
                self.left_out += 1;
                session.detach_child(child);
            }
        }
    }

    /// Stops each profile, named by its target's URL now. A worker or frame that ended first took
    /// its profile with it, and counts as left out, as the second value says.
    pub(super) async fn stop(self, session: &CaptureSession) -> (Vec<Stopped>, usize) {
        let mut stopped = Vec::with_capacity(self.profiled.len());
        let mut left_out = self.left_out;
        for thread in self.profiled {
            let answer = session
                .call_child(&thread.session, PROFILER_STOP, json!({}), STOP_DEADLINE)
                .await;
            session.detach_child(&thread.session);
            let Ok(mut answer) = answer else {
                left_out += 1;
                continue;
            };
            let url = session
                .call(TARGET_INFO, json!({ "targetId": thread.target }))
                .await
                .ok()
                .and_then(|info| info["targetInfo"]["url"].as_str().map(str::to_owned))
                .filter(|url| !url.is_empty())
                .unwrap_or(thread.url);
            stopped.push(Stopped {
                kind: thread.kind,
                url,
                profile: answer["profile"].take(),
            });
        }
        (stopped, left_out)
    }
}

impl Stopped {
    /// The profile in brief, as the capture's summary lists it.
    pub(super) fn brief(self) -> Result<Value, ProfileError> {
        let profile = serde_json::from_value(self.profile)
            .map_err(|error| ProfileError::Unreadable(error.to_string()))?;
        let mut brief = Tree::of(profile)?.brief();
        brief["target"] = json!(self.kind);
        brief["url"] = json!(redact::url(&self.url).0);
        Ok(brief)
    }
}
