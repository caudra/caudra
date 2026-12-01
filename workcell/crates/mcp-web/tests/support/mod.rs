// Two test binaries share this module, and each uses only part of it.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use http::{HeaderMap, HeaderValue, StatusCode};
use url::Url;
use workcell_mcp_web::{
    Clock, IconProvider, IconRequest, PdfExtraction, PdfExtractionError, PdfExtractor,
    SharedWebToolUserAgent, WebHttpError, WebHttpRequest, WebHttpResponse, WebHttpTransport,
    WebToolDependencies, WebToolUserAgent,
};
use workcell_source_icons::{
    ResolvedSourceIcon, SourceIconCacheInfo, SourceIconError, SourceIconSource,
};

/// The agent conformance fixtures expect, so they do not change with each release.
pub(crate) const FIXTURE_USER_AGENT: &str = "workcell-conformance/1";

pub(crate) const IDENTITY_AGENT: &str = "caudra/0.2.0 (linux; x86_64)";
pub(crate) const CUSTOM_AGENT: &str = "my-agent/1.0";
pub(crate) const BROWSER_AGENT_PREFIX: &str = "Mozilla/5.0 ";
pub(crate) const CF_MITIGATED: &str = "cf-mitigated";
pub(crate) const CF_CHALLENGE: &str = "challenge";

pub(crate) const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[derive(Default)]
pub(crate) struct FakeHttp {
    responses: Mutex<VecDeque<Result<WebHttpResponse, WebHttpError>>>,
    requests: Mutex<Vec<WebHttpRequest>>,
}

impl FakeHttp {
    pub(crate) fn with_responses(responses: Vec<Result<WebHttpResponse, WebHttpError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::default(),
        }
    }

    pub(crate) fn requests(&self) -> Vec<WebHttpRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

#[async_trait]
impl WebHttpTransport for FakeHttp {
    async fn execute(&self, request: WebHttpRequest) -> Result<WebHttpResponse, WebHttpError> {
        if request.cancellation.is_cancelled() {
            return Err(WebHttpError::Cancelled);
        }
        self.requests.lock().expect("requests").push(request);
        self.responses
            .lock()
            .expect("responses")
            .pop_front()
            .unwrap_or(Err(WebHttpError::RequestFailed))
    }
}

#[derive(Default)]
pub(crate) struct FakeIcons {
    pub fail: bool,
    pub cancel: bool,
    pub delay: bool,
    pub requests: Mutex<Vec<IconRequest>>,
    pub active: AtomicUsize,
    pub maximum_active: AtomicUsize,
}

#[async_trait]
impl IconProvider for FakeIcons {
    async fn resolve(
        &self,
        request: IconRequest,
    ) -> Result<Option<ResolvedSourceIcon>, SourceIconError> {
        self.requests
            .lock()
            .expect("icon requests")
            .push(request.clone());
        if self.cancel {
            return Err(SourceIconError::Cancelled);
        }
        if self.fail {
            return Ok(None);
        }
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum_active.fetch_max(active, Ordering::SeqCst);
        if self.delay {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(Some(ResolvedSourceIcon {
            icon_url: format!("{}/favicon.png", request.page_url.trim_end_matches('/')),
            icon_data_url: PNG_DATA_URL.to_owned(),
            icon_source: SourceIconSource::PathFallback,
            cache: SourceIconCacheInfo::default(),
        }))
    }
}

struct FixedClock(SystemTime);

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        self.0
    }
}

pub(crate) struct FakePdf {
    pub called: Arc<AtomicBool>,
    pub outcome: PdfOutcome,
}

pub(crate) enum PdfOutcome {
    Success,
    Failure,
    Panic,
}

impl PdfExtractor for FakePdf {
    fn extract(&self, bytes: &[u8]) -> Result<PdfExtraction, PdfExtractionError> {
        self.called.store(true, Ordering::SeqCst);
        assert!(bytes.starts_with(b"%PDF-"));
        match self.outcome {
            PdfOutcome::Success => Ok(PdfExtraction {
                text: "PDF body text with useful research evidence.".to_owned(),
                title: Some("PDF Study".to_owned()),
                page_count: 1,
                truncated: false,
            }),
            PdfOutcome::Failure => Err(PdfExtractionError::Failed),
            PdfOutcome::Panic => panic!("malformed parser input"),
        }
    }
}

pub(crate) fn response(
    url: &str,
    status: StatusCode,
    content_type: Option<&str>,
    body: impl Into<Bytes>,
) -> WebHttpResponse {
    let mut headers = HeaderMap::new();
    if let Some(content_type) = content_type {
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_str(content_type).expect("content type"),
        );
    }
    WebHttpResponse {
        status,
        headers,
        final_url: Url::parse(url).expect("response URL"),
        body: body.into(),
        truncated: false,
    }
}

pub(crate) fn dependencies(
    http: Arc<FakeHttp>,
    icons: Arc<FakeIcons>,
    pdf: Arc<dyn PdfExtractor>,
) -> WebToolDependencies {
    let now = DateTime::parse_from_rfc3339("2026-07-02T00:00:00.000Z")
        .expect("date")
        .with_timezone(&Utc);
    WebToolDependencies::new(http, icons, Arc::new(FixedClock(now.into())), pdf)
        .with_fixture_hostnames()
        .with_user_agent(SharedWebToolUserAgent::new(
            WebToolUserAgent::fixed(FIXTURE_USER_AGENT).expect("fixture user agent"),
        ))
}

pub(crate) fn default_pdf() -> Arc<dyn PdfExtractor> {
    Arc::new(FakePdf {
        called: Arc::new(AtomicBool::new(false)),
        outcome: PdfOutcome::Success,
    })
}

pub(crate) fn sent_agents(http: &FakeHttp) -> Vec<String> {
    http.requests()
        .iter()
        .map(|request| {
            request.headers[http::header::USER_AGENT]
                .to_str()
                .expect("user agent")
                .to_owned()
        })
        .collect()
}
