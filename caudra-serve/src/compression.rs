//! Gzip for the API reads worth it: large JSON of user content.

use axum::Router;
#[cfg(test)]
use axum::middleware::map_response;
#[cfg(test)]
use axum::response::Response;
#[cfg(test)]
use http::HeaderValue;
use http::header::CONTENT_TYPE;
use http::{Extensions, HeaderMap, StatusCode, Version};
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, Predicate, SizeAbove};

/// Below this, gzip saves too little to pay for itself.
const MIN_COMPRESSED_BYTES: u64 = 1024;
/// Names a route [`compressed`] wraps, so a test tells it apart from one it
/// does not by any answer, however small.
#[cfg(test)]
pub(crate) const COMPRESSIBLE_ROUTE: &str = "x-caudra-test-compressible";
#[cfg(test)]
const MARK: &str = "1";
/// Media and archives are compressed already, and a client may read
/// `application/octet-stream` in ranges.
const INCOMPRESSIBLE_TYPES: [&str; 12] = [
    "image/",
    "audio/",
    "video/",
    "application/octet-stream",
    "application/zip",
    "application/gzip",
    "application/x-gzip",
    "application/zstd",
    "application/x-tar",
    "application/x-bzip2",
    "application/x-xz",
    "application/x-7z-compressed",
];

/// `routes`, each answer gzipped when the client accepts gzip, the body
/// holds at least [`MIN_COMPRESSED_BYTES`] of a compressible type, and it
/// has no `Content-Encoding` or `Content-Range` yet.
///
/// Callers pass only reads, and never one whose answer carries a secret the
/// server issues: a token, ticket, invitation or sign-in code, or a
/// credential. Compressed beside text an attacker chose, such a secret
/// leaks through the size of repeated answers (BREACH). User content, such
/// as files, diffs and transcripts, may be compressed: only the signed-in
/// client can send these requests, with its bearer token and past the
/// origin checks, so neither another site nor the relay can drive the
/// repeated requests BREACH needs.
pub(crate) fn compressed<S>(routes: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let compressible = DefaultPredicate::new()
        .and(SizeAbove::new(MIN_COMPRESSED_BYTES))
        .and(
            |_: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions| {
                let content_type = headers
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default();
                !INCOMPRESSIBLE_TYPES
                    .iter()
                    .any(|incompressible| content_type.starts_with(incompressible))
            },
        );
    let routes = routes.layer(CompressionLayer::new().compress_when(compressible));
    #[cfg(test)]
    let routes = routes.layer(map_response(marked));
    routes
}

#[cfg(test)]
async fn marked(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(COMPRESSIBLE_ROUTE, HeaderValue::from_static(MARK));
    response
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use caudra_integrations::model::Side;
    use futures_lite::future;
    use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, VARY};
    use http::{HeaderValue, Method, Request, StatusCode};
    use hyper::service::Service;
    use hyper_util::service::TowerToHyperService;
    use reqwest::RequestBuilder;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{COMPRESSIBLE_ROUTE, MIN_COMPRESSED_BYTES, compressed};
    use crate::acp_socket::TICKET_PATH;
    use crate::connect::CONNECT_PATH;
    use crate::devices::DEVICES_PATH;
    use crate::integrations::{
        CHANGE_REQUEST_PATH, CHANGE_REQUEST_SEARCH_PATH, CHANGE_REQUEST_STATS_PATH,
        CHANGE_REQUESTS_PATH, CONNECTIONS_PATH, INTEGRATIONS_PATH, REPOSITORIES_PATH, VIEWED_PATH,
    };
    use crate::link::{INVITATIONS_PATH, NODES_PATH};
    use crate::pairing::DEVICE_INVITATIONS_PATH;
    use crate::projects::{FRESH_WORKTREES_PATH, PROJECT_WORKTREES_PATH, PROJECTS_PATH};
    use crate::remote_media::{MediaSource, TICKETS_PATH};
    use crate::routes::{INFO_PATH, LOGIN_CODE_FIELD, LOGIN_CODE_PATH, LOGIN_PATH};
    use crate::test_server::{RawReply, TestServer, gunzip, self_path};

    const THRESHOLD: usize = MIN_COMPRESSED_BYTES as usize;
    const PATH: &str = "/body";
    const FILL: u8 = b'a';
    const GZIP: &str = "gzip";
    const GZIP_REFUSED: &str = "gzip;q=0";
    const IDENTITY: &str = "identity";
    const BROTLI: &str = "br";
    const JSON: &str = "application/json";
    const SVG: &str = "image/svg+xml";
    const PNG: &str = "image/png";
    const AUDIO: &str = "audio/ogg";
    const VIDEO: &str = "video/mp4";
    const OCTET_STREAM: &str = "application/octet-stream";
    const ZIP: &str = "application/zip";
    const SERVICE: &str = "github";
    const SERVICE_HOST: &str = "github.com";
    const REPO: &str = "octo/hello";
    const TOKEN_FIELD: &str = "token";
    const TICKET_FIELD: &str = "ticket";
    /// Enough devices that their list outgrows [`THRESHOLD`].
    const MANY_DEVICES: usize = 16;
    const COMMIT_PATH: &str = "/worktrees/{id}/git/commit";
    /// What fills each parameter of a route's path.
    const ANY_SEGMENT: &str = "1";

    /// A route of `bytes` of `content_type`, already in `encoding` if it
    /// names one, as a client accepting `accept` receives it.
    fn served(
        content_type: &'static str,
        encoding: Option<&'static str>,
        bytes: usize,
        accept: Option<&str>,
    ) -> Response {
        let routes = compressed(Router::new().route(
            PATH,
            get(move || async move {
                let mut response =
                    ([(CONTENT_TYPE, content_type)], vec![FILL; bytes]).into_response();
                if let Some(encoding) = encoding {
                    response
                        .headers_mut()
                        .insert(CONTENT_ENCODING, HeaderValue::from_static(encoding));
                }
                response
            }),
        ));
        let mut request = Request::builder().uri(PATH);
        if let Some(accept) = accept {
            request = request.header(ACCEPT_ENCODING, accept);
        }
        future::block_on(
            TowerToHyperService::new(routes).call(request.body(Body::empty()).unwrap()),
        )
        .unwrap()
    }

    #[test_case(JSON, None, THRESHOLD, Some(GZIP), Some(GZIP) ; "json_at_the_threshold")]
    #[test_case(SVG, None, THRESHOLD, Some(GZIP), None ; "svg")]
    #[test_case(JSON, None, THRESHOLD - 1, Some(GZIP), None ; "json_below_the_threshold")]
    #[test_case(JSON, None, THRESHOLD, None, None ; "gzip_not_accepted")]
    #[test_case(JSON, None, THRESHOLD, Some(IDENTITY), None ; "identity_only")]
    #[test_case(JSON, None, THRESHOLD, Some(GZIP_REFUSED), None ; "gzip_refused")]
    #[test_case(PNG, None, THRESHOLD, Some(GZIP), None ; "image")]
    #[test_case(AUDIO, None, THRESHOLD, Some(GZIP), None ; "audio")]
    #[test_case(VIDEO, None, THRESHOLD, Some(GZIP), None ; "video")]
    #[test_case(OCTET_STREAM, None, THRESHOLD, Some(GZIP), None ; "octet_stream")]
    #[test_case(ZIP, None, THRESHOLD, Some(GZIP), None ; "archive")]
    #[test_case(JSON, Some(BROTLI), THRESHOLD, Some(GZIP), Some(BROTLI) ; "encoded_already")]
    fn only_large_compressible_bodies_not_encoded_yet_are_gzipped(
        content_type: &'static str,
        encoding: Option<&'static str>,
        bytes: usize,
        accept: Option<&str>,
        sent_as: Option<&str>,
    ) {
        let (parts, body) = served(content_type, encoding, bytes, accept).into_parts();

        let headers = parts.headers;
        assert_eq!(
            headers
                .get(CONTENT_ENCODING)
                .map(|value| value.to_str().unwrap()),
            sent_as
        );
        let body = future::block_on(to_bytes(body, usize::MAX)).unwrap();
        if sent_as == Some(GZIP) {
            assert_eq!(headers[VARY], ACCEPT_ENCODING.as_str());
            assert_eq!(gunzip(&body), vec![FILL; bytes]);
        } else {
            assert_eq!(body.len(), bytes);
        }
    }

    /// A route whose answers carry a secret, or name what may be one, gives
    /// them as is, even to a client that asks for gzip.
    #[test_case(sign_in, StatusCode::OK, false ; "sign_in")]
    #[test_case(login_code, StatusCode::OK, false ; "login_code")]
    #[test_case(device_invitation, StatusCode::OK, false ; "device_invitation")]
    #[test_case(node_invitation, StatusCode::OK, false ; "node_invitation")]
    #[test_case(devices, StatusCode::OK, true ; "devices")]
    #[test_case(socket_ticket, StatusCode::OK, false ; "socket_ticket")]
    #[test_case(media_ticket, StatusCode::OK, true ; "remote_media_ticket")]
    #[test_case(connect_status, StatusCode::OK, false ; "connect")]
    #[test_case(integrations, StatusCode::OK, true ; "integration_connections")]
    #[test_case(info, StatusCode::OK, false ; "info")]
    #[test_case(nodes, StatusCode::OK, false ; "nodes")]
    #[test_case(remote_media, StatusCode::NOT_FOUND, false ; "remote_media")]
    fn routes_with_secrets_are_never_compressed(
        send: fn(&TestServer, &str) -> RawReply,
        status: StatusCode,
        large: bool,
    ) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = send(&server, &token);

        assert_eq!(reply.status, status);
        assert_eq!(reply.headers.get(CONTENT_ENCODING), None);
        assert!(!reply.headers.contains_key(COMPRESSIBLE_ROUTE));
        assert!(
            !large || reply.body.len() >= THRESHOLD,
            "{}",
            reply.body.len()
        );
    }

    /// Every change, and every search a page posts, runs outside
    /// [`compressed`], even where a read of the same path runs inside.
    #[test_case(Method::POST, CHANGE_REQUESTS_PATH, true ; "change_request_create")]
    #[test_case(Method::PATCH, CHANGE_REQUEST_PATH, true ; "change_request_edit")]
    #[test_case(Method::PUT, VIEWED_PATH, true ; "viewed")]
    #[test_case(Method::POST, REPOSITORIES_PATH, true ; "repository_create")]
    #[test_case(Method::POST, CHANGE_REQUEST_SEARCH_PATH, false ; "change_request_search")]
    #[test_case(Method::POST, CHANGE_REQUEST_STATS_PATH, false ; "change_request_stats")]
    #[test_case(Method::POST, &self_path(PROJECTS_PATH), true ; "project_add")]
    #[test_case(Method::POST, &self_path(PROJECT_WORKTREES_PATH), true ; "worktree_create")]
    #[test_case(Method::POST, &self_path(FRESH_WORKTREES_PATH), false ; "fresh_worktree_create")]
    #[test_case(Method::POST, &self_path(COMMIT_PATH), true ; "commit")]
    fn changes_are_never_compressed(method: Method, template: &str, read_compressed: bool) {
        let server = TestServer::start();
        let token = server.device_token();
        let path = template
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') {
                    ANY_SEGMENT
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        let compressed = |method: Method| {
            gzip_asked(&server, method, &path, |request| {
                request.bearer_auth(&token)
            })
            .headers
            .contains_key(COMPRESSIBLE_ROUTE)
        };

        assert_eq!(compressed(Method::GET), read_compressed);
        assert!(!compressed(method));
    }

    /// As a page sends it, asking for gzip.
    fn gzip_asked(
        server: &TestServer,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> RawReply {
        server.send_raw(Some(server.origin()), method, path, |request| {
            build(request.header(ACCEPT_ENCODING, GZIP))
        })
    }

    fn sign_in(server: &TestServer, _: &str) -> RawReply {
        let code = server.login_code();
        gzip_asked(server, Method::POST, LOGIN_PATH, |request| {
            request.json(&json!({ LOGIN_CODE_FIELD: code }))
        })
    }

    fn login_code(server: &TestServer, _: &str) -> RawReply {
        server.send_raw(None, Method::POST, LOGIN_CODE_PATH, |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .header(ACCEPT_ENCODING, GZIP)
        })
    }

    fn device_invitation(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::POST, DEVICE_INVITATIONS_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn node_invitation(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::POST, INVITATIONS_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn devices(server: &TestServer, token: &str) -> RawReply {
        for _ in 0..MANY_DEVICES {
            server.device_token();
        }
        gzip_asked(server, Method::GET, DEVICES_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn socket_ticket(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::POST, TICKET_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    /// The ticket seals the path, which is long enough to outgrow
    /// [`THRESHOLD`].
    fn media_ticket(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::POST, TICKETS_PATH, |request| {
            request
                .bearer_auth(token)
                .json(&json!({ "source": revision(THRESHOLD) }))
        })
    }

    fn remote_media(server: &TestServer, token: &str) -> RawReply {
        let minted = gzip_asked(server, Method::POST, TICKETS_PATH, |request| {
            request
                .bearer_auth(token)
                .json(&json!({ "source": revision(1) }))
        });
        let minted: Value = serde_json::from_slice(&minted.body).unwrap();
        let ticket = minted[TICKET_FIELD].as_str().unwrap();
        gzip_asked(server, Method::GET, ticket, |request| request)
    }

    /// A file of a change request whose path is `length` bytes long.
    fn revision(length: usize) -> MediaSource {
        MediaSource::Revision {
            host: SERVICE_HOST.to_owned(),
            repo: REPO.to_owned(),
            number: 1,
            path: char::from(FILL).to_string().repeat(length),
            side: Side::New,
        }
    }

    fn connect_status(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::GET, CONNECT_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn integrations(server: &TestServer, token: &str) -> RawReply {
        let refused = gzip_asked(server, Method::POST, CONNECTIONS_PATH, |request| {
            request.bearer_auth(token).json(&json!({
                "integration": SERVICE, "host": SERVICE_HOST, "source": TOKEN_FIELD,
                "fields": { TOKEN_FIELD: TOKEN_FIELD },
            }))
        });
        assert_eq!(refused.headers.get(CONTENT_ENCODING), None);
        assert_eq!(refused.status, StatusCode::BAD_GATEWAY);
        gzip_asked(server, Method::GET, INTEGRATIONS_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn info(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::GET, INFO_PATH, |request| {
            request.bearer_auth(token)
        })
    }

    fn nodes(server: &TestServer, token: &str) -> RawReply {
        gzip_asked(server, Method::GET, NODES_PATH, |request| {
            request.bearer_auth(token)
        })
    }
}
