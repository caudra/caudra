use std::time::Duration;
#[cfg(debug_assertions)]
use std::{env, sync::Arc};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::response::{IntoResponse, Response};
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use http::{HeaderValue, StatusCode};
use serde::Deserialize;
use tokio::sync::Semaphore;
use workcell_net::{FetchOptions, HttpClient, NetError, ProxyConfiguration, RetryPolicy};
#[cfg(debug_assertions)]
use workcell_net::{PrivateAllowlist, PrivateNetwork};

use crate::browser::RESOURCE_CSP;
use crate::media::{SVG_KIND, content_type};
use crate::routes::NO_SNIFF;

pub(crate) const PATH: &str = "/api/remote-images";
const MAX_BYTES: usize = 10 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(10);
const MAX_FETCHES: usize = 8;
const CACHE: &str = "private, max-age=3600";
const ICO_HEADER: &[u8] = b"\0\0\x01\0";
static FETCHES: Semaphore = Semaphore::const_new(MAX_FETCHES);
type Refusal = (StatusCode, &'static str);
const BAD_URL: Refusal = (StatusCode::BAD_REQUEST, "Invalid image URL");
const PRIVATE: Refusal = (StatusCode::FORBIDDEN, "Private image address");
const TIMEOUT: Refusal = (StatusCode::GATEWAY_TIMEOUT, "Image request timed out");
const UPSTREAM: Refusal = (StatusCode::BAD_GATEWAY, "Could not fetch the image");
const TOO_LARGE: Refusal = (StatusCode::PAYLOAD_TOO_LARGE, "Image exceeds 10 MiB");
const BUSY: Refusal = (StatusCode::SERVICE_UNAVAILABLE, "Too many image requests");
const NOT_IMAGE: Refusal = (StatusCode::UNSUPPORTED_MEDIA_TYPE, "Not an image");

#[derive(Deserialize)]
pub(crate) struct Request {
    url: String,
}

pub(crate) async fn fetch(body: Result<Json<Request>, JsonRejection>) -> Result<Response, Refusal> {
    let Json(request) = body.map_err(|_| BAD_URL)?;
    let _permit = FETCHES.try_acquire().map_err(|_| BUSY)?;
    let proxy =
        ProxyConfiguration::from_lookup(|key| caudra_config::global_env_value(key).ok().flatten())
            .map_err(|_| UPSTREAM)?;
    let client = HttpClient::public_internet()
        .with_proxy(proxy)
        .with_user_agent(HeaderValue::from_static(caudra_proxy::user_agent()));
    #[cfg(debug_assertions)]
    let client = if env::var("CAUDRA_REMOTE_IMAGES_ALLOW_LOOPBACK").as_deref() == Ok("1") {
        client.with_private_allowlist(Arc::new(PrivateAllowlist::new(
            Vec::new(),
            vec![PrivateNetwork::Loopback],
        )))
    } else {
        client
    };
    image(&client, &request.url).await
}

async fn image(client: &HttpClient, url: &str) -> Result<Response, Refusal> {
    let options = FetchOptions {
        timeout: WAIT,
        max_body_bytes: MAX_BYTES,
        retry: RetryPolicy::disabled(),
        ..FetchOptions::default()
    };
    let reply = client
        .get(url, options)
        .await
        .map_err(|error| match error {
            NetError::Timeout => TIMEOUT,
            NetError::Policy(source) | NetError::RedirectRefused { source, .. }
                if source.is_non_public_target() =>
            {
                PRIVATE
            }
            NetError::Policy(_) | NetError::RedirectRefused { .. } => BAD_URL,
            _ => UPSTREAM,
        })?;
    if !reply.status.is_success() {
        return Err(UPSTREAM);
    }
    if reply.truncated {
        return Err(TOO_LARGE);
    }
    let kind = image_type(&reply.body).ok_or(NOT_IMAGE)?;
    Ok((
        [
            (CONTENT_TYPE, kind),
            (CONTENT_SECURITY_POLICY, RESOURCE_CSP),
            (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
            (CACHE_CONTROL, CACHE),
        ],
        reply.body,
    )
        .into_response())
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes
        .strip_prefix(ICO_HEADER)
        .and_then(|b| b.get(..2))
        .is_some_and(|count| count != [0, 0])
    {
        return Some("image/x-icon");
    }
    let (kind, _) = content_type(bytes);
    if kind.starts_with("image/") && kind != SVG_KIND.0 {
        return Some(kind);
    }
    // XML is an image only if its root is SVG, not merely because it contains an SVG element.
    let mut xml = bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(bytes)
        .trim_ascii_start();
    loop {
        let (body, end) = if let Some(body) = xml.strip_prefix(b"<?") {
            (body, b"?>".as_slice())
        } else if let Some(body) = xml.strip_prefix(b"<!--") {
            (body, b"-->".as_slice())
        } else {
            break;
        };
        xml = body[memchr::memmem::find(body, end)? + end.len()..].trim_ascii_start();
    }
    let next = xml.strip_prefix(b"<svg")?.first()?;
    (next.is_ascii_whitespace() || matches!(next, b'/' | b'>')).then_some(SVG_KIND.0)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;

    use futures_util::{future::BoxFuture, stream};
    use http::{HeaderMap, Method, StatusCode};
    use test_case::test_case;
    use workcell_net::bytes::Bytes;
    use workcell_net::{
        DnsError, DnsResolver, HttpClient, HttpTransport, TransportError, TransportRequest,
        TransportResponse, UrlPolicy,
    };

    use super::{
        BAD_URL, MAX_BYTES, NOT_IMAGE, PRIVATE, Refusal, SVG_KIND, TOO_LARGE, image, image_type,
    };

    const HOST: &str = "images.example.com";
    const IMAGE: &str = "https://images.example.com/picture";
    const PRIVATE_HOST: &str = "private.example.com";
    struct Dns;
    struct Upstream(usize);

    #[test_case(b"<?xml version='1.0'?><!-- icon --><svg/>", Some(SVG_KIND.0); "svg")]
    #[test_case(b"<?xml version='1.0'?><html><svg/></html>", None; "not_an_svg_document")]
    #[test_case(b"<svgdata/>", None; "not_an_svg_element")]
    fn page_image_sniffs_xml(bytes: &[u8], expected: Option<&str>) {
        assert_eq!(image_type(bytes), expected);
    }

    impl DnsResolver for Dns {
        fn resolve<'a, 'b, 'f>(
            &'a self,
            host: &'b str,
        ) -> BoxFuture<'f, Result<Vec<IpAddr>, DnsError>>
        where
            'a: 'f,
            'b: 'f,
        {
            let ip = match host {
                HOST => Ipv4Addr::new(93, 184, 216, 34),
                PRIVATE_HOST => Ipv4Addr::LOCALHOST,
                other => panic!("unexpected DNS lookup: {other}"),
            };
            Box::pin(async move { Ok(vec![ip.into()]) })
        }
    }

    impl HttpTransport for Upstream {
        fn execute<'a, 'f>(
            &'a self,
            request: TransportRequest,
        ) -> BoxFuture<'f, Result<TransportResponse, TransportError>>
        where
            'a: 'f,
        {
            Box::pin(async move {
                assert_eq!(request.url.host_str(), Some(HOST));
                assert_eq!(request.method, Method::GET);
                let mut bytes = vec![0; self.0];
                if let Some(prefix) = bytes.get_mut(..8) {
                    prefix.copy_from_slice(b"\x89PNG\r\n\x1a\n");
                }
                Ok(TransportResponse {
                    status: StatusCode::OK,
                    headers: HeaderMap::new(),
                    body: Box::pin(stream::iter([Ok(Bytes::from(bytes))])),
                })
            })
        }
    }

    #[test_case("file:///photo",0,Some(BAD_URL); "non_http_scheme")]
    #[test_case("http://user:pass@images.example.com/image",0,Some(BAD_URL); "credentials")]
    #[test_case("http://10.0.0.1/image",0,Some(PRIVATE); "private_address")]
    #[test_case("http://127.0.0.1/image",0,Some(PRIVATE); "loopback_address")]
    #[test_case("https://private.example.com/image",0,Some(PRIVATE); "private_dns_answer")]
    #[test_case(IMAGE,1,Some(NOT_IMAGE); "non_image_body")]
    #[test_case(IMAGE,MAX_BYTES+1,Some(TOO_LARGE); "oversize")]
    #[test_case(IMAGE,MAX_BYTES,None; "at_limit")]
    #[tokio::test]
    async fn page_image_proxy(url: &str, size: usize, refusal: Option<Refusal>) {
        let client = HttpClient::new(
            UrlPolicy::PublicInternet,
            Arc::new(Dns),
            Arc::new(Upstream(size)),
        );
        assert_eq!(image(&client, url).await.err(), refusal);
    }
}
