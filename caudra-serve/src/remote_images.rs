#[cfg(debug_assertions)]
use std::env;
#[cfg(debug_assertions)]
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::response::{IntoResponse, Response};
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use http::{HeaderValue, StatusCode};
use serde::Deserialize;
use tokio::sync::Semaphore;
use workcell_net::{FetchOptions, HttpClient, NetError, RetryPolicy};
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
const ICO_KIND: &str = "image/x-icon";
const IMAGE_PREFIX: &str = "image/";
static FETCHES: Semaphore = Semaphore::const_new(MAX_FETCHES);
/// Connects directly, never through a proxy, so every hop's address is
/// resolved and checked here and the connection pinned to it.
static CLIENT: LazyLock<HttpClient> = LazyLock::new(client);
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
    image(&CLIENT, &request.url).await
}

fn client() -> HttpClient {
    let client = HttpClient::public_internet()
        .with_user_agent(HeaderValue::from_static(caudra_proxy::user_agent()));
    #[cfg(debug_assertions)]
    if env::var("CAUDRA_REMOTE_IMAGES_ALLOW_LOOPBACK").as_deref() == Ok("1") {
        return client.with_private_allowlist(Arc::new(PrivateAllowlist::new(
            Vec::new(),
            vec![PrivateNetwork::Loopback],
        )));
    }
    client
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

/// The raster image type `bytes` sniff as. SVG is never one: it can carry
/// scripts and pull more from the network.
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes
        .strip_prefix(ICO_HEADER)
        .and_then(|b| b.get(..2))
        .is_some_and(|count| count != [0, 0])
    {
        return Some(ICO_KIND);
    }
    let (kind, _) = content_type(bytes);
    (kind.starts_with(IMAGE_PREFIX) && kind != SVG_KIND.0).then_some(kind)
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
        BAD_URL, ICO_KIND, MAX_BYTES, NOT_IMAGE, PRIVATE, Refusal, TOO_LARGE, image, image_type,
    };

    const HOST: &str = "images.example.com";
    const IMAGE: &str = "https://images.example.com/picture";
    const PRIVATE_HOST: &str = "private.example.com";
    struct Dns;
    struct Upstream(usize);

    #[test_case(b"<?xml version='1.0'?><!-- icon --><svg/>", None; "svg_document")]
    #[test_case(b"<svg xmlns='http://www.w3.org/2000/svg'/>", None; "bare_svg")]
    #[test_case(b"\x89PNG\r\n\x1a\n", Some("image/png"); "png")]
    #[test_case(b"\0\0\x01\0\x01\0", Some(ICO_KIND); "icon")]
    fn page_image_accepts_only_raster(bytes: &[u8], expected: Option<&str>) {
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
