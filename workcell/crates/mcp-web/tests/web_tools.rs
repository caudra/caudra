mod support;

use std::future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderValue, StatusCode};
use test_case::test_case;
use tokio_util::sync::CancellationToken;
use url::Url;
use workcell_mcp_web::{
    NativePdfExtractor, OperatorConfiguredPolicy, PageRenderer, PdfExtraction, PdfExtractionError,
    PdfExtractor, PdfOpenError, PreparedWebOperation, PrivateAllowlist, PrivateHost,
    PrivateNetwork, RenderError, RenderRequest, RenderedPage, STALE_WEBSEARCH_CONFIGURATION_ERROR,
    SharedAllowlist, SharedWebToolUserAgent, UrlPolicy, WebExecution, WebHttpError,
    WebHttpRequestKind, WebOperationError, WebOperationExecution, WebToolGroup, WebToolUserAgent,
    WebfetchError, WebfetchFormat, WebfetchInput, WebfetchOutput, WebfetchPdfMode,
    WebsearchBackend, WebsearchConfigurationSource, WebsearchExecutionConfiguration,
    WebsearchInput,
};

use support::*;

const INVALID_INPUT_CODE: &str = "invalid_input";

const CANCELLED_CODE: &str = "cancelled";

const TIMED_OUT_CODE: &str = "timed_out";

const WEB_REQUEST_DENIED_CODE: &str = "web_request_denied";

const NOT_FOUND_CODE: &str = "not_found";

const OPERATION_FAILED_CODE: &str = "operation_failed";

#[test]
fn http_response_debug_redacts_payload_headers_and_url_secrets() {
    let value = response(
        "https://example.test/path?api_key=canary#secret",
        StatusCode::OK,
        Some("secret/canary"),
        Bytes::from_static(b"body-canary"),
    );
    let debug = format!("{value:?}");
    assert!(debug.contains("example.test") && debug.contains("path"));
    assert!(
        !debug.contains("canary") && !debug.contains("secret") && !debug.contains("body-canary")
    );
}

#[tokio::test]
async fn native_preparation_normalizes_permissions_without_network_io() {
    let http = Arc::new(FakeHttp::default());
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::searxng("https://search.example.test/search"),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf()),
    );
    let search = group
        .prepare_websearch(WebsearchInput {
            query: "  native query  ".into(),
            country: None,
            categories: None,
            language: None,
            pageno: None,
            time_range: None,
            safesearch: None,
            limit: None,
            timeout_sec: None,
            backend: None,
        })
        .expect("prepared search");
    let fetch = group
        .prepare_webfetch(WebfetchInput {
            url: "http://example.test/page".into(),
            format: WebfetchFormat::Markdown,
            pdf_mode: WebfetchPdfMode::Extract,
            timeout: Some(120),
        })
        .expect("prepared fetch");

    assert_eq!(search.permission_query, "native query");
    assert_eq!(fetch.permission_url, "https://example.test/page");
    assert_eq!(fetch.timeout_seconds, 60);
    assert!(search.retained_bytes() >= search.permission_query.len());
    assert!(fetch.retained_bytes() >= fetch.permission_url.len());
    assert!(http.requests().is_empty());
}

#[tokio::test]
async fn exact_webfetch_preparation_binds_url_options_and_request_policy() {
    const EXPECTED_MAX_BODY_BYTES: usize = 6 * 1024 * 1024;
    const EXPECTED_MAX_REDIRECTS: usize = 5;
    const EXPECTED_TIMEOUT_SECONDS: u64 = 60;

    let http = Arc::new(FakeHttp::with_responses(vec![Ok(response(
        "https://example.test/exact?value=1",
        StatusCode::OK,
        Some("text/plain"),
        Bytes::from_static(b"exact"),
    ))]));
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf()),
    );
    let prepared = group
        .prepare_webfetch_operation(WebfetchInput {
            url: " http://example.test/exact?value=1 ".into(),
            format: WebfetchFormat::Text,
            pdf_mode: WebfetchPdfMode::Attachment,
            timeout: Some(120),
        })
        .unwrap();
    let PreparedWebOperation::Webfetch(operation) = &prepared else {
        panic!("expected prepared webfetch")
    };
    assert!(prepared.retained_bytes() >= operation.url().as_str().len());
    assert_eq!(
        operation.url().as_str(),
        "https://example.test/exact?value=1"
    );
    assert_eq!(operation.format(), WebfetchFormat::Text);
    assert_eq!(operation.pdf_mode(), WebfetchPdfMode::Attachment);
    assert_eq!(operation.timeout_seconds(), EXPECTED_TIMEOUT_SECONDS);
    assert_eq!(
        operation.url_policy(),
        UrlPolicy::OperatorConfigured(OperatorConfiguredPolicy {
            allow_non_public_ips: false,
            allow_special_use_names: true,
            allow_url_credentials: false,
        })
    );
    assert_eq!(operation.request_kind(), WebHttpRequestKind::PublicGet);
    assert_eq!(operation.method(), http::Method::GET);
    assert_eq!(operation.max_redirects(), EXPECTED_MAX_REDIRECTS);
    assert_eq!(operation.max_body_bytes(), EXPECTED_MAX_BODY_BYTES);
    assert!(http.requests().is_empty());

    let execution = group
        .execute_prepared(prepared, CancellationToken::new())
        .await
        .unwrap();
    let WebOperationExecution::Webfetch(execution) = execution else {
        panic!("expected webfetch execution")
    };
    assert_eq!(execution.output.url, "https://example.test/exact?value=1");
    assert_eq!(execution.output.output, "exact");
    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.as_str(),
        "https://example.test/exact?value=1"
    );
    assert_eq!(
        requests[0].timeout,
        Duration::from_secs(EXPECTED_TIMEOUT_SECONDS)
    );
    assert_eq!(requests[0].max_redirects, EXPECTED_MAX_REDIRECTS);
    assert_eq!(requests[0].max_body_bytes, EXPECTED_MAX_BODY_BYTES);
}

#[tokio::test]
async fn prepared_websearch_rejects_configuration_revision_drift_without_network_io() {
    let http = Arc::new(FakeHttp::default());
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::searxng("https://search.example.test/search"),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf()),
    );
    let prepared = group
        .prepare_websearch_operation(WebsearchInput {
            query: "  exact query  ".into(),
            country: None,
            categories: None,
            language: None,
            pageno: None,
            time_range: None,
            safesearch: None,
            limit: None,
            timeout_sec: None,
            backend: None,
        })
        .unwrap();
    let PreparedWebOperation::Websearch(operation) = &prepared else {
        panic!("expected prepared websearch")
    };
    assert_eq!(operation.query(), "exact query");
    assert_eq!(operation.input().query, "exact query");
    assert_eq!(operation.backend(), Some(WebsearchBackend::Searxng));
    assert_eq!(
        operation.configuration_source(),
        WebsearchConfigurationSource::Environment
    );
    assert_eq!(operation.configuration_revision(), 0);
    assert!(http.requests().is_empty());
    group.replace_configuration(WebsearchExecutionConfiguration::exa("replacement-key"));

    let error = group
        .execute_prepared(prepared, CancellationToken::new())
        .await
        .unwrap_err();

    assert!(matches!(&error, WebOperationError::Websearch(_)));
    assert_eq!(error.to_string(), STALE_WEBSEARCH_CONFIGURATION_ERROR);
    assert!(http.requests().is_empty());
}

#[tokio::test]
async fn exact_prepared_webfetch_preserves_cancellation_without_network_io() {
    let http = Arc::new(FakeHttp::default());
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf()),
    );
    let prepared = group
        .prepare_webfetch_operation(WebfetchInput {
            url: "https://example.test/cancel".into(),
            format: WebfetchFormat::Markdown,
            pdf_mode: WebfetchPdfMode::Extract,
            timeout: None,
        })
        .unwrap();
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let error = group
        .execute_prepared(prepared, cancellation)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        WebOperationError::Webfetch(WebfetchError::Aborted)
    ));
    assert_eq!(error.code(), CANCELLED_CODE);
    assert!(http.requests().is_empty());
}

#[tokio::test]
async fn native_webfetch_returns_exact_model_text_with_typed_output() {
    let http = Arc::new(FakeHttp::with_responses(vec![Ok(response(
        "https://example.test/native.txt",
        StatusCode::OK,
        Some("text/plain"),
        Bytes::from_static(b"native body"),
    ))]));
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http, Arc::new(FakeIcons::default()), default_pdf()),
    );
    let execution = group
        .webfetch(
            WebfetchInput {
                url: "https://example.test/native.txt".into(),
                format: WebfetchFormat::Text,
                pdf_mode: WebfetchPdfMode::Extract,
                timeout: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("native fetch");

    assert_eq!(execution.model_text, "native body");
    assert_eq!(execution.output.output, execution.model_text);
}

async fn webfetch_error(group: &WebToolGroup, url: &str) -> WebfetchError {
    group
        .webfetch(
            WebfetchInput {
                url: url.into(),
                format: WebfetchFormat::Text,
                pdf_mode: WebfetchPdfMode::Extract,
                timeout: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("webfetch must fail")
}

#[tokio::test]
async fn webfetch_failures_carry_the_code_of_their_cause() {
    let http = Arc::new(FakeHttp::with_responses(vec![
        Ok(response(
            "https://example.test/missing",
            StatusCode::NOT_FOUND,
            Some("text/plain"),
            Bytes::new(),
        )),
        Ok(response(
            "https://example.test/removed",
            StatusCode::GONE,
            Some("text/plain"),
            Bytes::new(),
        )),
        Ok(response(
            "https://example.test/broken",
            StatusCode::INTERNAL_SERVER_ERROR,
            Some("text/plain"),
            Bytes::new(),
        )),
        Ok(response(
            "http://169.254.169.254/latest/meta-data",
            StatusCode::OK,
            Some("text/plain"),
            Bytes::new(),
        )),
        Err(WebHttpError::Timeout),
        Err(WebHttpError::ProxyRejected),
    ]));
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf()),
    );

    for (url, code) in [
        ("https://example.test/missing", NOT_FOUND_CODE),
        ("https://example.test/removed", NOT_FOUND_CODE),
        ("https://example.test/broken", OPERATION_FAILED_CODE),
        ("https://example.test/redirected", WEB_REQUEST_DENIED_CODE),
        ("https://example.test/slow", TIMED_OUT_CODE),
        ("https://example.test/proxied", WEB_REQUEST_DENIED_CODE),
        ("https://127.0.0.1/private", WEB_REQUEST_DENIED_CODE),
        ("ftp://example.test/file", INVALID_INPUT_CODE),
    ] {
        assert_eq!(webfetch_error(&group, url).await.code(), code, "{url}");
    }
    assert_eq!(http.requests().len(), 6);
}

const LISTED_URL: &str = "http://100.64.0.2:8787/flag";

const UNLISTED_URL: &str = "http://100.64.0.3:8787/flag";

const CGNAT_URL: &str = "http://100.64.0.9:8080/page";

const FIXTURE_HTTP_URL: &str = "http://example.test/page";

const FIXTURE_HTTPS_URL: &str = "https://example.test/page";

const LISTED_BODY: &[u8] = b"tailnet page";

fn tailnet_allowlist(networks: Vec<PrivateNetwork>) -> SharedAllowlist {
    let shared = SharedAllowlist::default();
    shared.replace(PrivateAllowlist::new(
        vec![PrivateHost::new(
            url::Host::parse("100.64.0.2").unwrap(),
            8787,
        )],
        networks,
    ));
    shared
}

fn allowlisted_group(http: Arc<FakeHttp>, allowlist: SharedAllowlist) -> WebToolGroup {
    WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http, Arc::new(FakeIcons::default()), default_pdf())
            .with_private_allowlist(allowlist),
    )
}

fn text_input(url: &str) -> WebfetchInput {
    WebfetchInput {
        url: url.into(),
        format: WebfetchFormat::Text,
        pdf_mode: WebfetchPdfMode::Extract,
        timeout: None,
    }
}

#[test_case(LISTED_URL, LISTED_URL ; "a listed host keeps http")]
#[test_case(CGNAT_URL, CGNAT_URL ; "an address in a listed network keeps http")]
#[test_case(FIXTURE_HTTP_URL, FIXTURE_HTTPS_URL ; "any other target is upgraded")]
#[tokio::test]
async fn webfetch_reaches_listed_private_targets_over_plain_http(url: &str, requested: &str) {
    let http = Arc::new(FakeHttp::with_responses(vec![Ok(response(
        requested,
        StatusCode::OK,
        Some("text/plain"),
        Bytes::from_static(LISTED_BODY),
    ))]));
    let group = allowlisted_group(http.clone(), tailnet_allowlist(vec![PrivateNetwork::Cgnat]));
    let result = group
        .webfetch(text_input(url), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.output.output.as_bytes(), LISTED_BODY);
    let request = &http.requests()[0];
    assert_eq!(request.url.as_str(), requested);
    assert_eq!(request.kind, WebHttpRequestKind::PublicGet);
    assert!(!request.private.is_empty());
}

#[tokio::test]
async fn webfetch_refuses_an_unlisted_private_host_as_it_does_without_a_list() {
    let listed = allowlisted_group(Arc::default(), tailnet_allowlist(Vec::new()));
    let unlisted = allowlisted_group(Arc::default(), SharedAllowlist::default());
    assert_eq!(
        webfetch_error(&listed, UNLISTED_URL).await.to_string(),
        webfetch_error(&unlisted, UNLISTED_URL).await.to_string()
    );
    assert_eq!(
        webfetch_error(&listed, UNLISTED_URL).await.code(),
        WEB_REQUEST_DENIED_CODE
    );
}

#[tokio::test]
async fn webfetch_names_a_refused_private_target_as_requested() {
    let group = allowlisted_group(Arc::default(), SharedAllowlist::default());
    let error = webfetch_error(&group, UNLISTED_URL).await;
    assert!(
        matches!(
            &error,
            WebfetchError::PrivateTarget { url, redirected: false, .. } if url.as_str() == UNLISTED_URL
        ),
        "{error:?}"
    );
}

#[test_case(LISTED_URL, Some(UNLISTED_URL), UNLISTED_URL, true ; "a_redirect_target")]
#[test_case(FIXTURE_HTTP_URL, None, FIXTURE_HTTP_URL, false ; "a_name_resolving_private_keeps_its_requested_port")]
#[tokio::test]
async fn webfetch_names_the_private_target_the_transport_refused(
    requested: &str,
    redirect: Option<&str>,
    refused: &str,
    redirected_to: bool,
) {
    let http = Arc::new(FakeHttp::with_responses(vec![Err(
        WebHttpError::NonPublicTarget {
            message: UNLISTED_URL.to_owned(),
            redirect: redirect.map(|url| url::Url::parse(url).unwrap()),
        },
    )]));
    let group = allowlisted_group(http, tailnet_allowlist(Vec::new()));
    let error = webfetch_error(&group, requested).await;
    assert_eq!(error.code(), WEB_REQUEST_DENIED_CODE);
    assert!(
        matches!(
            &error,
            WebfetchError::PrivateTarget { url, redirected, .. }
                if url.as_str() == refused && *redirected == redirected_to
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn webfetch_refuses_a_target_removed_from_the_list_after_it_was_prepared() {
    let http = Arc::new(FakeHttp::default());
    let allowlist = tailnet_allowlist(Vec::new());
    let group = allowlisted_group(http.clone(), allowlist.clone());
    let prepared = group.prepare_webfetch(text_input(LISTED_URL)).unwrap();
    allowlist.replace(PrivateAllowlist::default());
    let error = group
        .execute_webfetch(prepared, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code(), WEB_REQUEST_DENIED_CODE);
    assert!(http.requests().is_empty());
}

#[test]
fn native_pdf_extractor_safely_rejects_the_synthetic_conformance_asset() {
    // Exact PDF dispatch is covered above with the fixture's injected extractor.
    // Native parser output is library/platform dependent, so this native case is
    // deliberately invariant-only: malformed synthetic input must fail safely.
    let bytes = include_bytes!("../../../fixtures/mcp-conformance/assets/network/study.pdf");
    assert!(NativePdfExtractor.extract(bytes).is_err());
}

const FIRST_PAGE_WORDS: &str = "Workcell fixture first page marigold";

const SECOND_PAGE_WORDS: &str = "Workcell fixture second page juniper";

const PAGED_PDF_TEXT: &str = "Text from every page.";

const PAGED_PDF_URL: &str = "https://example.test/paper.pdf";

/// One page, encrypted with RC4 and an empty user password.
const ENCRYPTED_EMPTY_PASSWORD_PDF: &[u8] =
    include_bytes!("fixtures/pdf/encrypted-empty-password.pdf");

const SEALED_WORDS: &str = "Sealed report";

/// Characters each line of [`crowded_pdf`] holds: as many as fit across its page.
const CROWDED_LINE_CHARS: usize = 1_000;

/// Lines of [`crowded_pdf`]: more characters than one page's text keeps.
const CROWDED_LINES: usize = 501;

/// How much of a PDF a truncated copy keeps.
const TRUNCATED_PERCENT: usize = 55;

const TRUNCATED_PDF_MESSAGE: &str =
    "Failed to parse PDF content: the PDF is cut off before its end, so it cannot be read.";

/// A real two-page PDF with one line of text on each page, built here so the
/// native extractor is exercised on a valid document instead of a stub.
fn two_page_pdf() -> Vec<u8> {
    let text = |words: &str| format!("BT /F1 18 Tf 72 720 Td ({words}) Tj ET");
    pdf_drawing(&[text(FIRST_PAGE_WORDS), text(SECOND_PAGE_WORDS)])
}

/// A PDF of a page drawing each of `contents`, in Helvetica as `F1`.
fn pdf_drawing(contents: &[String]) -> Vec<u8> {
    let first_content = 3 + contents.len();
    let kids = (0..contents.len())
        .map(|index| format!("{} 0 R", 3 + index))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{kids}] /Count {} >>",
            contents.len()
        ),
    ];
    for index in 0..contents.len() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {} 0 R >> >> /Contents {} 0 R >>",
            first_content + contents.len(),
            first_content + index
        ));
    }
    for stream in contents {
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    pdf
}

/// A page drawing more characters than one page's text keeps, in lines that fit across it.
fn crowded_pdf() -> Vec<u8> {
    let line = format!("({}) '", "a".repeat(CROWDED_LINE_CHARS));
    let lines = vec![line; CROWDED_LINES].join(" ");
    pdf_drawing(&[format!("BT /F1 0.6 Tf 0.6 TL 0 790 Td {lines} ET")])
}

#[tokio::test]
async fn fetching_a_pdf_with_a_page_past_its_character_limit_says_text_was_left_out() {
    let execution = fetch_pdf(crowded_pdf(), Arc::new(NativePdfExtractor), None)
        .await
        .expect("webfetch");
    let cut = PdfExtraction {
        truncated: true,
        ..PdfExtraction::default()
    }
    .cut()
    .expect("a cut extraction says what was read");
    assert!(execution.output.truncated);
    assert!(
        execution.model_text.contains(&cut),
        "{}",
        &execution.model_text[execution.model_text.len().saturating_sub(300)..]
    );
}

#[test]
fn the_native_extractor_reads_every_page_of_a_real_pdf_in_order() {
    let pdf = two_page_pdf();
    let extraction = NativePdfExtractor.extract(&pdf).expect("valid PDF");
    assert_eq!(extraction.page_count, 2);
    assert_eq!(NativePdfExtractor.page_count(&pdf).expect("valid PDF"), 2);
    assert!(!extraction.truncated);
    let first = extraction.text.find("marigold").expect("first page text");
    let second = extraction.text.find("juniper").expect("second page text");
    assert!(
        first < second,
        "pages out of order in {:?}",
        extraction.text
    );
}

#[test]
fn the_native_extractor_reads_a_pdf_encrypted_with_an_empty_password() {
    let extraction = NativePdfExtractor
        .extract(ENCRYPTED_EMPTY_PASSWORD_PDF)
        .expect("encrypted PDF");
    assert_eq!(extraction.page_count, 1);
    assert!(
        extraction.text.contains(SEALED_WORDS),
        "{:?}",
        extraction.text
    );
}

fn truncated_pdf() -> Vec<u8> {
    let mut pdf = two_page_pdf();
    pdf.truncate(pdf.len() * TRUNCATED_PERCENT / 100);
    pdf
}

#[test]
fn the_native_extractor_says_a_truncated_pdf_is_cut_off() {
    let pdf = truncated_pdf();
    let cut_off = PdfExtractionError::Unreadable(PdfOpenError::Truncated);
    assert_eq!(NativePdfExtractor.extract(&pdf), Err(cut_off.clone()));
    assert_eq!(NativePdfExtractor.page_count(&pdf), Err(cut_off));
}

#[tokio::test]
async fn fetching_a_truncated_pdf_fails_saying_it_is_cut_off() {
    let error = fetch_pdf(truncated_pdf(), Arc::new(NativePdfExtractor), None)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), TRUNCATED_PDF_MESSAGE);
}

struct PagedPdf(usize);

impl PdfExtractor for PagedPdf {
    fn extract(&self, _bytes: &[u8]) -> Result<PdfExtraction, PdfExtractionError> {
        Ok(PdfExtraction {
            text: PAGED_PDF_TEXT.to_owned(),
            title: None,
            page_count: self.0,
            truncated: false,
        })
    }
}

async fn fetch_pdf_as_attachment(
    pdf: Vec<u8>,
    extractor: Arc<dyn PdfExtractor>,
    page_limit: usize,
) -> WebExecution<WebfetchOutput> {
    fetch_pdf(pdf, extractor, Some(page_limit))
        .await
        .expect("webfetch")
}

/// Fetches `pdf` as an attachment within `page_limit` pages when there is one, else as text.
async fn fetch_pdf(
    pdf: Vec<u8>,
    extractor: Arc<dyn PdfExtractor>,
    page_limit: Option<usize>,
) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(
            Arc::new(FakeHttp::with_responses(vec![Ok(response(
                PAGED_PDF_URL,
                StatusCode::OK,
                Some("application/pdf"),
                Bytes::from(pdf),
            ))])),
            Arc::new(FakeIcons::default()),
            extractor,
        ),
    );
    let prepared = group
        .prepare_webfetch(WebfetchInput {
            url: PAGED_PDF_URL.to_owned(),
            format: WebfetchFormat::default(),
            pdf_mode: match page_limit {
                Some(_) => WebfetchPdfMode::Attachment,
                None => WebfetchPdfMode::Extract,
            },
            timeout: None,
        })
        .expect("prepared webfetch");
    let prepared = match page_limit {
        Some(limit) => prepared.with_pdf_attachment_page_limit(limit),
        None => prepared,
    };
    group
        .execute_webfetch(prepared, CancellationToken::new())
        .await
}

#[tokio::test]
async fn a_pdf_within_the_attachment_page_limit_is_attached_with_its_page_count() {
    let execution =
        fetch_pdf_as_attachment(b"%PDF-1.7\npaper".to_vec(), Arc::new(PagedPdf(3)), 3).await;
    assert_eq!(execution.output.pdf_mode, Some(WebfetchPdfMode::Attachment));
    assert!(execution.output.pdf_attachment.is_some());
    assert_eq!(execution.output.page_count, Some(3));
    assert_eq!(execution.output.pdf_fallback_reason, None);
    assert_eq!(
        execution.model_text,
        "PDF fetched successfully. The PDF has 3 pages and is available as an application/pdf attachment."
    );
}

#[test_case(3, 2, "the PDF has 3 pages, above the 2-page attachment limit" ; "a PDF over the limit")]
#[test_case(1, 0, "PDF attachments are disabled" ; "a limit of zero")]
#[tokio::test]
async fn a_pdf_that_cannot_be_attached_arrives_as_text_that_says_why(
    pages: usize,
    page_limit: usize,
    reason: &str,
) {
    let execution = fetch_pdf_as_attachment(
        b"%PDF-1.7\npaper".to_vec(),
        Arc::new(PagedPdf(pages)),
        page_limit,
    )
    .await;
    assert_eq!(execution.output.pdf_mode, Some(WebfetchPdfMode::Extract));
    assert!(execution.output.pdf_attachment.is_none());
    assert_eq!(execution.output.page_count, Some(pages));
    assert_eq!(
        execution.output.pdf_fallback_reason.as_deref(),
        Some(reason)
    );
    assert_eq!(
        execution.model_text,
        format!("[Not attached because {reason}. The extracted text follows.]\n\n{PAGED_PDF_TEXT}")
    );
}

#[test_case(1, false ; "a limit below the page count")]
#[test_case(2, true ; "a limit equal to the page count")]
#[tokio::test]
async fn the_native_page_count_decides_whether_a_real_pdf_is_attached(
    page_limit: usize,
    attached: bool,
) {
    let execution =
        fetch_pdf_as_attachment(two_page_pdf(), Arc::new(NativePdfExtractor), page_limit).await;
    assert_eq!(execution.output.page_count, Some(2));
    assert_eq!(execution.output.pdf_attachment.is_some(), attached);
    assert_eq!(
        execution.model_text.contains("marigold") && execution.model_text.contains("juniper"),
        !attached
    );
}

const REDDIT_THREAD_URL: &str =
    "https://www.reddit.com/r/rustexample/comments/abc123/which_allocator/";

const REDDIT_THREAD_RSS_URL: &str =
    "https://www.reddit.com/r/rustexample/comments/abc123/.rss?limit=100";

const REDDIT_THREAD_JSON_URL: &str =
    "https://www.reddit.com/r/rustexample/comments/abc123/.json?raw_json=1&limit=100";

const REDDIT_THREAD_RSS: &str = include_str!("fixtures/reddit/thread.rss");

const REDDIT_THREAD_JSON: &str = include_str!("fixtures/reddit/thread.json");

const REDDIT_RSS_METHOD: &str = "reddit-rss";

const REDDIT_JSON_METHOD: &str = "reddit-json";

const REDDIT_RSS_ACCEPT: &str = "application/atom+xml";

const REDDIT_USER_AGENT_PREFIX: &str = "workcell:webfetch:";

const RATE_LIMITED_MESSAGE: &str = "webfetch returned 429 Too Many Requests; retry after 35s";

const FORBIDDEN_MESSAGE: &str = "webfetch returned 403 Forbidden";

fn reddit_group(
    responses: Vec<Result<workcell_mcp_web::WebHttpResponse, WebHttpError>>,
) -> (WebToolGroup, Arc<FakeHttp>, Arc<FakeIcons>) {
    let http = Arc::new(FakeHttp::with_responses(responses));
    let icons = Arc::new(FakeIcons::default());
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http.clone(), icons.clone(), default_pdf()),
    );
    (group, http, icons)
}

async fn fetch_reddit(
    group: &WebToolGroup,
    format: WebfetchFormat,
) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
    group
        .webfetch(
            WebfetchInput {
                url: REDDIT_THREAD_URL.into(),
                format,
                pdf_mode: WebfetchPdfMode::Extract,
                timeout: None,
            },
            CancellationToken::new(),
        )
        .await
}

fn forbidden() -> Result<workcell_mcp_web::WebHttpResponse, WebHttpError> {
    Ok(response(
        REDDIT_THREAD_RSS_URL,
        StatusCode::FORBIDDEN,
        Some("text/html"),
        Bytes::from_static(b"<p>blocked</p>"),
    ))
}

#[tokio::test]
async fn a_reddit_thread_is_read_from_its_feed() {
    let (group, http, icons) = reddit_group(vec![Ok(response(
        REDDIT_THREAD_RSS_URL,
        StatusCode::OK,
        Some("application/atom+xml; charset=UTF-8"),
        REDDIT_THREAD_RSS,
    ))]);
    let execution = fetch_reddit(&group, WebfetchFormat::Markdown)
        .await
        .expect("reddit thread");

    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.as_str(), REDDIT_THREAD_RSS_URL);
    assert_eq!(requests[0].headers[http::header::ACCEPT], REDDIT_RSS_ACCEPT);
    assert!(
        requests[0].headers[http::header::USER_AGENT]
            .to_str()
            .unwrap()
            .starts_with(REDDIT_USER_AGENT_PREFIX)
    );
    let output = &execution.output;
    assert_eq!(output.url, REDDIT_THREAD_URL);
    assert_eq!(output.final_url.as_deref(), Some(REDDIT_THREAD_RSS_URL));
    assert_eq!(output.extraction_method, Some(REDDIT_RSS_METHOD));
    assert!(
        execution
            .model_text
            .starts_with("# Which allocator do you ship with?\n\nr/rustexample · u/example_author")
    );
    assert!(execution.model_text.contains("- **u/first_reply**"));
    let icon_requests = icons.requests.lock().expect("icon requests");
    assert_eq!(icon_requests[0].page_url, REDDIT_THREAD_URL);
    assert!(
        icon_requests[0]
            .html
            .as_deref()
            .is_some_and(|html| html.contains("redditstatic.com"))
    );
}

#[tokio::test]
async fn a_refused_reddit_feed_falls_back_to_the_api() {
    let (group, http, _) = reddit_group(vec![
        forbidden(),
        Ok(response(
            REDDIT_THREAD_JSON_URL,
            StatusCode::OK,
            Some("application/json"),
            REDDIT_THREAD_JSON,
        )),
    ]);
    let execution = fetch_reddit(&group, WebfetchFormat::Markdown)
        .await
        .expect("reddit API fallback");

    let urls = http
        .requests()
        .iter()
        .map(|request| request.url.to_string())
        .collect::<Vec<_>>();
    assert_eq!(urls, [REDDIT_THREAD_RSS_URL, REDDIT_THREAD_JSON_URL]);
    assert_eq!(execution.output.extraction_method, Some(REDDIT_JSON_METHOD));
    assert!(execution.model_text.contains("42 points"));
    assert!(
        execution
            .model_text
            .contains("  - **u/nested_reply** · 4 points")
    );
}

#[tokio::test]
async fn a_rate_limited_reddit_feed_says_when_to_retry_without_trying_the_api() {
    let mut limited = response(
        REDDIT_THREAD_RSS_URL,
        StatusCode::TOO_MANY_REQUESTS,
        None,
        Bytes::new(),
    );
    limited
        .headers
        .insert("x-ratelimit-reset", http::HeaderValue::from_static("35"));
    let (group, http, _) = reddit_group(vec![Ok(limited)]);
    let error = fetch_reddit(&group, WebfetchFormat::Markdown)
        .await
        .expect_err("rate limited");

    assert_eq!(http.requests().len(), 1);
    assert_eq!(error.code(), OPERATION_FAILED_CODE);
    assert_eq!(error.to_string(), RATE_LIMITED_MESSAGE);
}

#[tokio::test]
async fn a_reddit_refusal_on_both_attempts_reports_the_last_one() {
    let (group, http, _) = reddit_group(vec![forbidden(), forbidden()]);
    let error = fetch_reddit(&group, WebfetchFormat::Markdown)
        .await
        .expect_err("refused twice");

    assert_eq!(http.requests().len(), 2);
    assert_eq!(error.code(), OPERATION_FAILED_CODE);
    assert_eq!(error.to_string(), FORBIDDEN_MESSAGE);
}

#[tokio::test]
async fn raw_reddit_html_is_fetched_unchanged() {
    let (group, http, _) = reddit_group(vec![Ok(response(
        REDDIT_THREAD_URL,
        StatusCode::OK,
        Some("text/html"),
        Bytes::from_static(b"<html><body><p>page</p></body></html>"),
    ))]);
    fetch_reddit(&group, WebfetchFormat::Html)
        .await
        .expect("raw html");

    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.as_str(), REDDIT_THREAD_URL);
}

const AGENT_PAGE_URL: &str = "https://example.com/agent";

const AGENT_PAGE_TEXT: &str = "fetched as asked";

fn agent_group(
    user_agent: WebToolUserAgent,
    responses: Vec<Result<workcell_mcp_web::WebHttpResponse, WebHttpError>>,
) -> (WebToolGroup, Arc<FakeHttp>) {
    let http = Arc::new(FakeHttp::with_responses(responses));
    let group = WebToolGroup::with_dependencies(
        WebsearchExecutionConfiguration::unconfigured(),
        dependencies(http.clone(), Arc::new(FakeIcons::default()), default_pdf())
            .with_user_agent(SharedWebToolUserAgent::new(user_agent)),
    );
    (group, http)
}

fn refused_page(challenged: bool) -> Result<workcell_mcp_web::WebHttpResponse, WebHttpError> {
    let mut refusal = response(
        AGENT_PAGE_URL,
        StatusCode::FORBIDDEN,
        Some("text/html"),
        Bytes::from_static(b"<p>blocked</p>"),
    );
    if challenged {
        refusal
            .headers
            .insert(CF_MITIGATED, HeaderValue::from_static(CF_CHALLENGE));
    }
    Ok(refusal)
}

fn agent_page() -> Result<workcell_mcp_web::WebHttpResponse, WebHttpError> {
    Ok(response(
        AGENT_PAGE_URL,
        StatusCode::OK,
        Some("text/plain"),
        AGENT_PAGE_TEXT,
    ))
}

async fn fetch_as(
    group: &WebToolGroup,
    url: &str,
) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
    group
        .webfetch(
            WebfetchInput {
                url: url.into(),
                format: WebfetchFormat::Text,
                pdf_mode: WebfetchPdfMode::Extract,
                timeout: None,
            },
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn auto_retries_a_bot_challenge_as_its_identity() {
    let (group, http) = agent_group(
        WebToolUserAgent::auto(IDENTITY_AGENT).unwrap(),
        vec![refused_page(true), agent_page()],
    );
    let execution = fetch_as(&group, AGENT_PAGE_URL)
        .await
        .expect("retried page");
    assert!(execution.model_text.contains(AGENT_PAGE_TEXT));
    let agents = sent_agents(&http);
    assert_eq!(agents.len(), 2);
    assert!(agents[0].starts_with(BROWSER_AGENT_PREFIX));
    assert_eq!(agents[1], IDENTITY_AGENT);
}

#[tokio::test]
async fn auto_fails_a_plain_refusal_without_retrying() {
    let (group, http) = agent_group(
        WebToolUserAgent::auto(IDENTITY_AGENT).unwrap(),
        vec![refused_page(false)],
    );
    let error = fetch_as(&group, AGENT_PAGE_URL).await.unwrap_err();
    assert_eq!(error.to_string(), FORBIDDEN_MESSAGE);
    assert_eq!(http.requests().len(), 1);
}

#[tokio::test]
async fn a_fixed_agent_is_sent_once_even_when_challenged() {
    let (group, http) = agent_group(
        WebToolUserAgent::fixed(CUSTOM_AGENT).unwrap(),
        vec![refused_page(true)],
    );
    let error = fetch_as(&group, AGENT_PAGE_URL).await.unwrap_err();
    assert_eq!(error.to_string(), FORBIDDEN_MESSAGE);
    assert_eq!(sent_agents(&http), [CUSTOM_AGENT]);
}

#[tokio::test]
async fn a_site_rule_keeps_its_own_agent() {
    let (group, http) = agent_group(
        WebToolUserAgent::fixed(CUSTOM_AGENT).unwrap(),
        vec![Ok(response(
            REDDIT_THREAD_RSS_URL,
            StatusCode::OK,
            Some("application/atom+xml; charset=UTF-8"),
            REDDIT_THREAD_RSS,
        ))],
    );
    fetch_as(&group, REDDIT_THREAD_URL)
        .await
        .expect("reddit thread");
    let agents = sent_agents(&http);
    assert_eq!(agents.len(), 1);
    assert!(agents[0].starts_with(REDDIT_USER_AGENT_PREFIX));
}

const SHELL_URL: &str = "https://example.test/app";

const RENDERED_URL: &str = "https://example.test/app#/story";

/// What a script-rendered page serves before its scripts run.
const SHELL_PAGE: &str = "<html><head><title>App</title></head><body><nav><a href=\"/\">Home</a> <a href=\"/docs\">Docs</a> <a href=\"/blog\">Blog</a> <a href=\"/about\">About</a> <a href=\"/jobs\">Jobs</a> <a href=\"/press\">Press</a> <a href=\"/help\">Help</a></nav><div id=\"root\"></div></body></html>";

/// The same page once its scripts wrote the story.
const RENDERED_PAGE: &str = "<html><head><title>App</title></head><body><main><article><h1>Rendered story</h1><p>The script wrote this story once the page loaded, long after the server sent an empty root element to every reader.</p><p>Readers who fetch the raw page see nothing, while the browser sees every paragraph the script added to the article.</p><p>That is why webfetch asks a browser for the page when the fetched HTML holds so little.</p></article></main></body></html>";

const STORY: &str = "Rendered story";

const SHELL_TEXT: &str = "Home";

const RENDER_FAILED: &str = "no browser runs";

const MAX_RENDER: Duration = Duration::from_secs(20);

const SOURCE_CUT: &str = "the first 5 MiB of the response";

/// A browser that answers each render with `page`, or keeps a cancelled one waiting.
struct FakeRenderer {
    page: Result<RenderedPage, RenderError>,
    cancels: bool,
    requests: Mutex<Vec<RenderRequest>>,
}

impl FakeRenderer {
    fn answering(html: String) -> Arc<Self> {
        Arc::new(Self {
            page: Ok(RenderedPage {
                url: Url::parse(RENDERED_URL).unwrap(),
                html,
                truncated: false,
            }),
            cancels: false,
            requests: Mutex::default(),
        })
    }

    fn failing(cancels: bool) -> Arc<Self> {
        Arc::new(Self {
            page: Err(RenderError(RENDER_FAILED.to_owned())),
            cancels,
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<RenderRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl PageRenderer for FakeRenderer {
    async fn render(&self, request: RenderRequest) -> Result<RenderedPage, RenderError> {
        self.requests.lock().unwrap().push(request.clone());
        if self.cancels {
            request.cancellation.cancel();
            future::pending::<()>().await;
        }
        self.page.clone()
    }
}

async fn fetch_rendered(
    fetched: &str,
    format: WebfetchFormat,
    renderer: &Arc<FakeRenderer>,
) -> Result<WebExecution<WebfetchOutput>, WebfetchError> {
    let http = Arc::new(FakeHttp::with_responses(vec![Ok(response(
        SHELL_URL,
        StatusCode::OK,
        Some("text/html"),
        fetched.to_owned(),
    ))]));
    let group = allowlisted_group(http, tailnet_allowlist(vec![PrivateNetwork::Loopback]));
    let prepared = group
        .prepare_webfetch(WebfetchInput {
            url: SHELL_URL.into(),
            format,
            pdf_mode: WebfetchPdfMode::Extract,
            timeout: None,
        })
        .expect("prepared fetch")
        .with_page_renderer(Arc::clone(renderer) as Arc<dyn PageRenderer>);
    group
        .execute_webfetch(prepared, CancellationToken::new())
        .await
}

#[test_case(WebfetchFormat::Markdown ; "markdown")]
#[test_case(WebfetchFormat::Text ; "text")]
#[tokio::test]
async fn a_low_signal_page_is_read_as_the_browser_rendered_it(format: WebfetchFormat) {
    let renderer = FakeRenderer::answering(RENDERED_PAGE.to_owned());

    let execution = fetch_rendered(SHELL_PAGE, format, &renderer)
        .await
        .expect("rendered fetch");

    assert!(
        execution.model_text.contains(STORY),
        "{}",
        execution.model_text
    );
    let output = &execution.output;
    assert_eq!(
        (
            output.rendered,
            output.extraction_low_signal,
            output.final_url.as_deref()
        ),
        (Some(true), Some(false), Some(RENDERED_URL))
    );
    let requests = renderer.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.as_str(), SHELL_URL);
    assert!(requests[0].timeout <= MAX_RENDER);
    assert_eq!(
        *requests[0].allowlist,
        *tailnet_allowlist(vec![PrivateNetwork::Loopback]).current()
    );
}

#[test_case(RENDERED_PAGE, WebfetchFormat::Markdown ; "readable_page")]
#[test_case(SHELL_PAGE, WebfetchFormat::Html ; "raw_html")]
#[tokio::test]
async fn only_low_signal_markdown_or_text_is_rendered(fetched: &str, format: WebfetchFormat) {
    let renderer = FakeRenderer::answering(RENDERED_PAGE.to_owned());

    let execution = fetch_rendered(fetched, format, &renderer)
        .await
        .expect("fetch");

    assert!(renderer.requests().is_empty());
    assert_eq!(execution.output.rendered, None);
}

#[tokio::test]
async fn a_failed_render_keeps_what_the_fetch_found() {
    let renderer = FakeRenderer::failing(false);

    let execution = fetch_rendered(SHELL_PAGE, WebfetchFormat::Text, &renderer)
        .await
        .expect("fetched page despite the render");

    assert_eq!(renderer.requests().len(), 1);
    assert!(execution.model_text.contains(SHELL_TEXT));
    assert_eq!(
        (
            execution.output.rendered,
            execution.output.extraction_low_signal
        ),
        (None, Some(true))
    );
}

#[tokio::test]
async fn a_rendered_page_that_says_even_less_is_dropped() {
    let renderer = FakeRenderer::answering("<html><body><p>Hi</p></body></html>".to_owned());

    let execution = fetch_rendered(SHELL_PAGE, WebfetchFormat::Text, &renderer)
        .await
        .expect("fetch");

    assert!(execution.model_text.contains(SHELL_TEXT));
    assert_eq!(execution.output.rendered, None);
}

#[tokio::test]
async fn a_rendered_page_is_bounded_like_a_fetched_one() {
    let oversized = format!("{RENDERED_PAGE}<!--{}-->", "x".repeat(6 * 1024 * 1024));
    let renderer = FakeRenderer::answering(oversized);

    let execution = fetch_rendered(SHELL_PAGE, WebfetchFormat::Text, &renderer)
        .await
        .expect("rendered fetch");

    assert!(execution.model_text.contains(STORY));
    assert!(
        execution.model_text.contains(SOURCE_CUT),
        "{}",
        execution.model_text
    );
    assert_eq!(
        (execution.output.rendered, execution.output.truncated),
        (Some(true), true)
    );
}

#[tokio::test]
async fn cancelling_during_the_render_cancels_the_fetch() {
    let renderer = FakeRenderer::failing(true);

    let error = fetch_rendered(SHELL_PAGE, WebfetchFormat::Text, &renderer)
        .await
        .expect_err("cancelled fetch");

    assert_eq!(error.code(), CANCELLED_CODE);
}
