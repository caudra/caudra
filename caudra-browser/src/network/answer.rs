//! What `network`, `request` and `har` answer of a tab: its log, and the response bodies Chromium
//! still holds.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde_json::{Value, json};

use super::har::{CLOSING, Content, entry, opening};
use super::inspect::{Row, Secrets, detail, shown_url};
use super::redact;
use super::summary::Summary;
use super::{DEFAULT_LIMIT, Filter, MAX_LIMIT, MAX_RESOURCE_BUFFER, NO_REQUEST, NetworkRecord};
use crate::BrowserError;
use crate::capture::CaptureKind;
use crate::origin;
use crate::tabs::Browser;

/// The largest body `request` answers inline; a larger one goes into a capture.
const MAX_INLINE_BODY: usize = 256 * 1024;
const GET_RESPONSE_BODY: &str = "Network.getResponseBody";

/// Why `request` answers without a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BodyState {
    /// The response is still arriving.
    Pending,
    /// A redirect, a failed request, or one without a response has no body.
    Unavailable,
    /// Chromium no longer holds it, as after its buffer for the tab filled.
    Evicted,
    /// Larger than Chromium keeps of one response.
    TooLarge,
}

/// A response body as Chromium held it.
enum Body {
    Text(String),
    Binary(Vec<u8>),
}

impl Browser {
    /// What `network` answers of tab `tab`: the hops `filter` takes, a page at a time, and a
    /// summary of every hop it takes.
    pub(crate) fn network_answer(&self, tab: &str, filter: &Filter) -> Result<Value, BrowserError> {
        let limit = filter.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
        self.with_tab(tab, |entry| {
            let log = &entry.network;
            let selection = log.select(filter, Some(limit));
            let rows: Vec<Row> = selection
                .hops
                .iter()
                .map(|record| Row::of(record))
                .collect();
            let next = selection
                .hops
                .last()
                .map(|record| record.seq)
                .filter(|_| selection.more);
            json!({
                "tab": tab,
                "requests": rows,
                "next": next,
                "summary": Summary::of(&selection.matched),
                "hidden": selection.hidden,
                "dropped": log.dropped(),
                "untrusted": true,
            })
        })
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))
    }

    /// The id of tab `tab`'s newest hop, which [`Self::network_since`] counts from.
    pub(crate) fn network_cursor(&self, tab: &str) -> Result<u64, BrowserError> {
        self.with_tab(tab, |entry| entry.network.last_seq())
            .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))
    }

    /// The summary of tab `tab`'s hops after hop `since`, on whichever page, as `measure` reports
    /// what an action loaded.
    pub(crate) fn network_since(&self, tab: &str, since: u64) -> Result<Value, BrowserError> {
        let filter = Filter {
            since: Some(since),
            all_pages: true,
            ..Filter::default()
        };
        self.with_tab(tab, |entry| {
            let selection = entry.network.select(&filter, None);
            json!({
                "since": since,
                "summary": Summary::of(&selection.hops),
            })
        })
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))
    }

    /// Hop `id` of tab `tab`, unless the user held the tab when it started or the log forgot it.
    pub(crate) fn visible_request(
        &self,
        tab: &str,
        id: u64,
    ) -> Result<NetworkRecord, BrowserError> {
        self.with_tab(tab, |entry| entry.network.visible(id).cloned())
            .flatten()
            .ok_or_else(|| BrowserError::Refused(NO_REQUEST.to_owned()))
    }

    /// How the approval of revealing hop `id` of tab `tab` names it to the user.
    pub(crate) fn shown_request(&self, tab: &str, id: u64) -> Result<String, BrowserError> {
        let record = self.visible_request(tab, id)?;
        Ok(format!("{} {}", record.method, shown_url(&record.url)))
    }

    /// What `request` answers of hop `id` of tab `tab`, with its response body when `body`: inline
    /// up to [`MAX_INLINE_BODY`], else in a capture for the agent of `session`.
    pub(crate) async fn request_answer(
        &self,
        tab: &str,
        session: Option<&str>,
        id: u64,
        body: bool,
        secrets: Secrets,
    ) -> Result<Value, BrowserError> {
        let record = self.visible_request(tab, id)?;
        let (mut request, mut redacted) = detail(&record, secrets);
        // A worker or frame of another site numbers its scripts apart from the page's sources.
        if record.target.is_none() && !record.initiator.frames.is_empty() {
            let sources = origin::original_frames(self, tab, &record.initiator.frames).await;
            let frames = request["initiator"]["frames"].as_array_mut();
            for (frame, source) in frames.into_iter().flatten().zip(sources) {
                if let Some(source) = source {
                    frame["source"] = json!(source);
                }
            }
        }
        let mut answer = json!({ "tab": tab, "request": request });
        if body {
            match self.response_body(tab, &record).await {
                Ok(Body::Text(text)) => {
                    let (text, masked) = secrets.response_body(record.mime(), text);
                    redacted |= masked;
                    answer["body"] = match text.len() > MAX_INLINE_BODY {
                        true => self.captured(tab, session, &record, text.into_bytes(), false)?,
                        false => json!({ "text": text, "bytes": text.len() }),
                    };
                }
                Ok(Body::Binary(bytes))
                    if secrets == Secrets::Masked && redact::auth_endpoint(&record.url) =>
                {
                    redacted = true;
                    answer["body"] =
                        json!({ "bytes": bytes.len(), "binary": true, "redacted": true });
                }
                Ok(Body::Binary(bytes)) => {
                    answer["body"] = self.captured(tab, session, &record, bytes, true)?;
                }
                Err(state) => answer["body_state"] = json!(state),
            }
        }
        match secrets {
            Secrets::Masked => answer["redacted"] = json!(redacted),
            Secrets::Revealed => answer["revealed"] = json!(true),
        }
        answer["untrusted"] = json!(true);
        Ok(answer)
    }

    /// Writes the HAR file of the hops of tab `tab` that `filter` takes into a capture for the
    /// agent of `session`, with their response bodies when `bodies`, every secret masked.
    pub(crate) async fn har_answer(
        &self,
        tab: &str,
        session: Option<&str>,
        filter: &Filter,
        bodies: bool,
    ) -> Result<Value, BrowserError> {
        let (hops, hidden, dropped) = self
            .with_tab(tab, |entry| {
                let selection = entry.network.select(filter, filter.limit);
                let hops: Vec<NetworkRecord> = selection.hops.into_iter().cloned().collect();
                (hops, selection.hidden, entry.network.dropped())
            })
            .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
        let mut spool = self.begin_capture(tab, session, CaptureKind::Har)?;
        let capture = spool.id().to_owned();
        spool.write(opening().as_bytes())?;
        let mut with_bodies = 0;
        for (index, hop) in hops.iter().enumerate() {
            let content = match bodies {
                true => self
                    .response_body(tab, hop)
                    .await
                    .ok()
                    .and_then(|body| match body {
                        Body::Text(text) => Some(Content::Text(
                            Secrets::Masked.response_body(hop.mime(), text).0,
                        )),
                        Body::Binary(_) if redact::auth_endpoint(&hop.url) => None,
                        Body::Binary(bytes) => Some(Content::Base64(STANDARD.encode(bytes))),
                    }),
                false => None,
            };
            with_bodies += usize::from(content.is_some());
            if index > 0 {
                spool.write(b",")?;
            }
            spool.write(entry(hop, content).to_string().as_bytes())?;
        }
        spool.write(CLOSING.as_bytes())?;
        let summary = json!({ "entries": hops.len(), "bodies": with_bodies });
        spool.publish(Some(summary))?;
        Ok(json!({
            "tab": tab,
            "capture": capture,
            "entries": hops.len(),
            "bodies": with_bodies,
            "hidden": hidden,
            "dropped": dropped,
        }))
    }

    /// The body Chromium holds of `record`, the last hop of its request, or why there is none.
    async fn response_body(&self, tab: &str, record: &NetworkRecord) -> Result<Body, BodyState> {
        if record.redirected_to.is_some() || record.failed.is_some() || record.response.is_none() {
            return Err(BodyState::Unavailable);
        }
        if !record.finished {
            return Err(BodyState::Pending);
        }
        if record.decoded > MAX_RESOURCE_BUFFER {
            return Err(BodyState::TooLarge);
        }
        let session = match &record.session {
            Some(child) => child.clone(),
            None => self.session_of(tab).map_err(|_| BodyState::Unavailable)?,
        };
        let reply = self
            .cdp
            .call(
                GET_RESPONSE_BODY,
                json!({ "requestId": record.request_id }),
                Some(&session),
            )
            .await
            .map_err(|error| {
                tracing::debug!(%error, tab, request = record.seq, "Chromium no longer holds a response body");
                BodyState::Evicted
            })?;
        let text = reply["body"].as_str().unwrap_or_default();
        if !reply["base64Encoded"].as_bool().unwrap_or_default() {
            return Ok(Body::Text(text.to_owned()));
        }
        let bytes = STANDARD.decode(text).map_err(|_| BodyState::Unavailable)?;
        Ok(match String::from_utf8(bytes) {
            Ok(text) => Body::Text(text),
            Err(error) => Body::Binary(error.into_bytes()),
        })
    }

    /// `bytes`, the body of `record`, written to a capture of tab `tab` for the agent of
    /// `session`, as `request` names it.
    fn captured(
        &self,
        tab: &str,
        session: Option<&str>,
        record: &NetworkRecord,
        bytes: Vec<u8>,
        binary: bool,
    ) -> Result<Value, BrowserError> {
        let mut spool = self.begin_capture(tab, session, CaptureKind::Body)?;
        let capture = spool.id().to_owned();
        spool.write(&bytes)?;
        let summary = json!({ "request": record.seq, "mime": record.mime(), "bytes": bytes.len() });
        spool.publish(Some(summary))?;
        Ok(json!({ "capture": capture, "bytes": bytes.len(), "binary": binary }))
    }
}
