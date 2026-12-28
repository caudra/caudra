//! A CDP session of a capture's own on a tab, apart from the registry's and the viewers'.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{CaptureError, Spool};
use crate::cdp::{Cdp, Event};
use crate::child::DETACH;
use crate::tabs::Browser;
use crate::{BrowserError, CdpError};

const READ_CHUNK: usize = 1 << 20;
const NO_SESSION: &str = "Chromium attached to the tab without naming a session";

/// A session attached to a tab for one capture, as a DevTools frontend attaches: it neither brings
/// the tab forward nor counts as one of its viewers. It detaches once dropped.
pub struct CaptureSession {
    cdp: Arc<Cdp>,
    id: String,
    /// What Chromium tells the session, such as the chunks of a heap snapshot.
    pub events: mpsc::UnboundedReceiver<Event>,
}

impl CaptureSession {
    /// Attaches a session of its own to tab `tab` of `browser`.
    pub async fn attach(browser: &Browser, tab: &str) -> Result<Self, BrowserError> {
        Self::attach_to(browser, &browser.target_of(tab)?).await
    }

    /// Attaches a session of its own to `target`, a page of `browser` or a frame of another site.
    pub(crate) async fn attach_to(browser: &Browser, target: &str) -> Result<Self, BrowserError> {
        let cdp = Arc::clone(&browser.cdp);
        let attached = cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
                None,
            )
            .await?;
        let id = attached["sessionId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol(NO_SESSION.to_owned()))?
            .to_owned();
        let (sender, events) = mpsc::unbounded_channel();
        cdp.subscribe_with(&id, sender);
        Ok(Self { cdp, id, events })
    }

    /// Fired once the browser's connection closes, as when it crashed.
    pub fn closed(&self) -> &CancellationToken {
        self.cdp.closed()
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.cdp.call(method, params, Some(&self.id)).await
    }

    /// [`Self::call`] that Chromium may take up to `deadline` to answer, such as one that stops
    /// a profile.
    pub async fn call_within(
        &self,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, CdpError> {
        self.cdp
            .call_within(method, params, Some(&self.id), deadline)
            .await
    }

    /// [`Self::call_within`] on `child`, a target Chromium attached to this session.
    pub(crate) async fn call_child(
        &self,
        child: &str,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, CdpError> {
        self.cdp
            .call_within(method, params, Some(child), deadline)
            .await
    }

    /// Detaches `child`, a target Chromium attached to this session.
    pub(crate) fn detach_child(&self, child: &str) {
        self.cdp
            .notify(DETACH, json!({ "sessionId": child }), Some(&self.id));
    }

    /// [`Self::call_within`] that hands each event the session hears until Chromium answers to
    /// `heard`, such as the chunks of a heap snapshot, and ends the call once `heard` fails.
    pub async fn call_hearing(
        &mut self,
        method: &str,
        params: Value,
        deadline: Duration,
        mut heard: impl FnMut(Event) -> Result<(), CaptureError>,
    ) -> Result<Value, CaptureError> {
        let call = self
            .cdp
            .call_within(method, params, Some(&self.id), deadline);
        tokio::pin!(call);
        let answer = loop {
            tokio::select! {
                biased;
                Some(event) = self.events.recv() => heard(event)?,
                answer = &mut call => break answer?,
            }
        };
        while let Ok(event) = self.events.try_recv() {
            heard(event)?;
        }
        Ok(answer)
    }

    /// Reads stream `handle` of the session, such as a trace's, to its end into `spool`, then
    /// closes it.
    pub async fn stream_to(&self, handle: &str, spool: &mut Spool) -> Result<(), CaptureError> {
        let read = async {
            loop {
                let chunk = self
                    .call("IO.read", json!({ "handle": handle, "size": READ_CHUNK }))
                    .await?;
                let data = chunk["data"].as_str().unwrap_or_default();
                if chunk["base64Encoded"].as_bool().unwrap_or(false) {
                    let decoded = STANDARD
                        .decode(data)
                        .map_err(|error| CdpError::Protocol(error.to_string()))?;
                    spool.write(&decoded)?;
                } else {
                    spool.write(data.as_bytes())?;
                }
                if chunk["eof"].as_bool().unwrap_or(true) {
                    return Ok(());
                }
            }
        };
        let read = read.await;
        self.cdp
            .notify("IO.close", json!({ "handle": handle }), Some(&self.id));
        read
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.cdp.unsubscribe(&self.id);
        self.cdp.notify(
            "Target.detachFromTarget",
            json!({ "sessionId": self.id }),
            None,
        );
    }
}
