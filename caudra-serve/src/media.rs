use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_storage::media::{MediaHash, MediaStore};
use caudra_storage::sessions::SessionDatabase;
use http::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ETAG, IF_NONE_MATCH, IF_RANGE, RANGE,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::auth::Principal;
use crate::routes::AppState;

pub(crate) const PREFIX: &str = "/api/media/";
pub(crate) const PATH: &str = "/api/media/{sha256}";
pub(crate) const FRAME_PATH: &str = "/api/media/{sha256}/frame";
pub(crate) const FRAME_TICKET_PATH: &str = "/api/media/{sha256}/frame-ticket";
pub(crate) const CSP: &str = "sandbox; default-src 'none'; base-uri 'none'; form-action 'none'";
const FRAME_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src https: 'unsafe-inline'; style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";
const SNIFF_BYTES: usize = 4096;

enum Delivery {
    Download,
    Frame,
}

struct MediaFile {
    file: File,
    size: u64,
    kind: (&'static str, &'static str),
}

#[derive(Serialize)]
pub(crate) struct FrameTicketReply {
    url: String,
}

#[derive(Deserialize)]
pub(crate) struct FrameQuery {
    ticket: Option<String>,
}

pub(crate) async fn frame_ticket(
    State(state): State<Arc<AppState>>,
    Path(hash): Path<String>,
    Extension(holder): Extension<Principal>,
) -> Result<Json<FrameTicketReply>, StatusCode> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    open(Arc::clone(&state), hash.clone(), Delivery::Frame).await?;
    let scope = frame_path(&hash);
    let ticket = state
        .auth
        .mint_workbench_ticket(scope.clone(), holder, Instant::now())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(FrameTicketReply {
        url: format!("{scope}?ticket={}", ticket.expose()),
    }))
}

pub(crate) async fn frame(
    State(state): State<Arc<AppState>>,
    Path(hash): Path<String>,
    Query(query): Query<FrameQuery>,
) -> Result<Response, StatusCode> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    state
        .auth
        .redeem_workbench_ticket(
            query.ticket.as_deref().unwrap_or_default(),
            &frame_path(&hash),
            Instant::now(),
        )
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let MediaFile { file, size, .. } = open(state, hash, Delivery::Frame).await?;
    let mut response = Body::from_stream(ReaderStream::new(
        tokio::fs::File::from_std(file).take(size),
    ))
    .into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(CONTENT_LENGTH, header(&size.to_string())?);
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(FRAME_CSP));
    Ok(response)
}

fn frame_path(hash: &MediaHash) -> String {
    format!("{PREFIX}{hash}/frame")
}

pub(crate) async fn get(
    State(state): State<Arc<AppState>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let etag = format!("\"{hash}\"");
    let MediaFile { file, size, kind } = open(state, hash, Delivery::Download).await?;

    let not_modified = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|tag| tag.trim().trim_start_matches("W/") == etag || tag.trim() == "*")
        });
    let mut response = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let selected = headers
            .get(RANGE)
            .filter(|_| {
                headers
                    .get(IF_RANGE)
                    .is_none_or(|value| value == etag.as_str())
            })
            .map(|value| {
                value
                    .to_str()
                    .ok()
                    .and_then(|value| byte_range(value, size))
            });
        match selected {
            Some(None) => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response(),
            range => {
                let partial = range.is_some();
                let range = range.flatten().unwrap_or(0..size);
                let length = range.end - range.start;
                let mut file = tokio::fs::File::from_std(file);
                file.seek(SeekFrom::Start(range.start))
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                let mut response =
                    Body::from_stream(ReaderStream::new(file.take(length))).into_response();
                if partial {
                    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
                    response.headers_mut().insert(
                        CONTENT_RANGE,
                        header(&format!("bytes {}-{}/{size}", range.start, range.end - 1))?,
                    );
                }
                response
                    .headers_mut()
                    .insert(CONTENT_LENGTH, header(&length.to_string())?);
                response
            }
        }
    };
    let headers = response.headers_mut();
    headers.insert(ETAG, header(&etag)?);
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind.0));
    headers.insert(
        CONTENT_DISPOSITION,
        header(&format!("inline; filename=\"media.{}\"", kind.1))?,
    );
    Ok(response)
}

async fn open(
    state: Arc<AppState>,
    hash: MediaHash,
    delivery: Delivery,
) -> Result<MediaFile, StatusCode> {
    tokio::task::spawn_blocking(move || {
        let database =
            SessionDatabase::open_read_only(&state.state_dir).map_err(|_| StatusCode::NOT_FOUND)?;
        let referenced = match delivery {
            Delivery::Download => database.references_media(&hash),
            Delivery::Frame => database.references_html_render(&hash),
        };
        if !referenced.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)? {
            return Err(StatusCode::NOT_FOUND);
        }
        let mut file =
            File::open(MediaStore::new(&state.state_dir).path(&hash)).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            })?;
        let size = file
            .metadata()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .len();
        let mut prefix = [0; SNIFF_BYTES];
        let count = file
            .read(&mut prefix)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        file.seek(SeekFrom::Start(0))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let kind = content_type(&prefix[..count]);
        if matches!(delivery, Delivery::Frame) && kind.1 != "html" {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(MediaFile { file, size, kind })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn header(value: &str) -> Result<HeaderValue, StatusCode> {
    HeaderValue::from_str(value).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn byte_range(value: &str, size: u64) -> Option<Range<u64>> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if size == 0
        || !start
            .bytes()
            .chain(end.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then_some(size.saturating_sub(count)..size);
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        size
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(size)
    };
    (start < end && start < size).then_some(start..end)
}

fn content_type(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("image/png", "png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return ("image/jpeg", "jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return ("image/gif", "gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return ("image/webp", "webp");
    }
    if bytes.starts_with(b"%PDF-") {
        return ("application/pdf", "pdf");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return ("audio/wav", "wav");
    }
    if bytes.starts_with(b"OggS") {
        return ("audio/ogg", "ogg");
    }
    if bytes.starts_with(b"ID3") || bytes.starts_with(b"\xff\xfb") {
        return ("audio/mpeg", "mp3");
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return ("video/mp4", "mp4");
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    if text.starts_with("<svg") || text.starts_with("<?xml") && text.contains("<svg") {
        return ("image/svg+xml", "svg");
    }
    if text.starts_with("<!doctype html") || text.starts_with("<html") {
        return ("text/html; charset=utf-8", "html");
    }
    if !bytes.contains(&0) && str::from_utf8(bytes).is_ok() {
        return ("text/plain; charset=utf-8", "txt");
    }
    ("application/octet-stream", "bin")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use caudra_agent::code::output::{CodeCall, CodeOutput, HostedResult};
    use caudra_agent::{StoredSession, ToolOutput};
    use caudra_storage::media::{MediaHash, MediaStore};
    use caudra_storage::sessions::SessionDatabase;
    use http::header::{
        ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
        ETAG, IF_NONE_MATCH, RANGE, X_CONTENT_TYPE_OPTIONS,
    };
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{CSP, FRAME_CSP, FrameTicketReply, PREFIX};
    use crate::auth::{Principal, TICKET_LIFETIME};
    use crate::test_server::TestServer;

    const HTML: &str = "<!doctype html><h1>Preview</h1>";
    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    const MODEL: &str = "test/model";
    const CALL: &str = "media-call";
    const FRAME_TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const FIXTURE_PATH: &str = "web/src/media/frame-ticket.json";

    fn seeded(server: &TestServer, bytes: &[u8]) -> String {
        seeded_with(server, bytes, |output| output)
    }

    fn seeded_with(
        server: &TestServer,
        bytes: &[u8],
        wrap: impl FnOnce(ToolOutput) -> ToolOutput,
    ) -> String {
        let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
        let path = format!("{PREFIX}{}", media.sha256);
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        session.insert_tool_output(
            CALL.into(),
            wrap(ToolOutput::HtmlRender {
                bytes: media.bytes,
                media,
                title: None,
            }),
        );
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        path
    }

    #[test_case(false, StatusCode::UNAUTHORIZED; "no_token")]
    #[test_case(true, StatusCode::OK; "device_token")]
    fn media_requires_authentication(authenticated: bool, status: StatusCode) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let token = server.device_token();
        let reply = server.send(Method::GET, &path, |request| {
            if authenticated {
                request.bearer_auth(token)
            } else {
                request
            }
        });
        assert_eq!(reply.status, status);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test_case("invalid"; "invalid_hash")]
    #[test_case("missing"; "unknown_hash")]
    #[test_case("unreferenced"; "unreferenced_hash")]
    fn media_rejects_unavailable_hashes(kind: &str) {
        let server = TestServer::start();
        seeded(&server, HTML.as_bytes());
        let hash = match kind {
            "invalid" => "invalid".into(),
            "unreferenced" => MediaStore::new(&server.state_dir)
                .put(SVG.as_bytes())
                .unwrap()
                .sha256
                .to_string(),
            _ => MediaHash::of(SVG.as_bytes()).to_string(),
        };
        let reply = server.send(Method::GET, &format!("{PREFIX}{hash}"), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test_case(HTML, "text/html; charset=utf-8"; "html")]
    #[test_case(SVG, "image/svg+xml"; "svg")]
    fn media_is_sniffed_and_sandboxed(body: &str, mime: &str) {
        let server = TestServer::start();
        let path = seeded(&server, body.as_bytes());
        let token = server.device_token();
        let reply = server.send(Method::GET, &path, |request| request.bearer_auth(&token));
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, body);
        assert_eq!(reply.headers[CONTENT_TYPE], mime);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
        assert!(
            reply.headers[CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("inline; filename=\"media.")
        );
        let cached = server.send(Method::GET, &path, |request| {
            request
                .bearer_auth(&token)
                .header(IF_NONE_MATCH, &reply.headers[ETAG])
        });
        assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
        assert!(cached.body.is_empty());
        assert_eq!(cached.headers[CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(cached.headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test_case("bytes=0-3", StatusCode::PARTIAL_CONTENT, "<!do"; "closed")]
    #[test_case("bytes=-5", StatusCode::PARTIAL_CONTENT, "</h1>"; "suffix")]
    #[test_case("bytes=999-", StatusCode::RANGE_NOT_SATISFIABLE, ""; "past_end")]
    #[test_case("bytes=0-1,3-4", StatusCode::RANGE_NOT_SATISFIABLE, ""; "multipart_refused")]
    fn media_byte_ranges(range: &str, status: StatusCode, body: &str) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let reply = server.send(Method::GET, &path, |request| {
            request
                .bearer_auth(server.device_token())
                .header(RANGE, range)
        });
        assert_eq!(reply.status, status);
        assert_eq!(reply.body, body);
        assert!(reply.headers.contains_key(CONTENT_RANGE));
        assert_eq!(reply.headers[ACCEPT_RANGES], "bytes");
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
    }

    fn ticket(server: &TestServer, path: &str, token: &str) -> String {
        let reply = server.send(Method::POST, &format!("{path}/frame-ticket"), |request| {
            request.bearer_auth(token)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<Value>(&reply.body).unwrap()["url"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test_case(false; "direct_output")]
    #[test_case(true; "hosted_code_output")]
    fn frame_ticket_opens_one_sandboxed_document(hosted: bool) {
        let server = TestServer::start();
        let path = seeded_with(&server, HTML.as_bytes(), |output| {
            if hosted {
                ToolOutput::Code(CodeOutput {
                    calls: vec![CodeCall {
                        hosted: Some(Box::new(HostedResult {
                            output: Some(output),
                            ..HostedResult::default()
                        })),
                        ..CodeCall::default()
                    }],
                    ..CodeOutput::default()
                })
            } else {
                output
            }
        });
        let refused = server.send(Method::POST, &format!("{path}/frame-ticket"), |request| {
            request
        });
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        let url = ticket(&server, &path, &server.device_token());
        let reply = server.send_without_origin(Method::GET, &url, |request| request);
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, HTML);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], FRAME_CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(reply.headers[CONTENT_TYPE], "text/html; charset=utf-8");
        let reused = server.send(Method::GET, &url, |request| request);
        assert_eq!(reused.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reused.headers[CONTENT_SECURITY_POLICY], CSP);
    }

    #[test_case(Duration::ZERO, StatusCode::OK; "fresh")]
    #[test_case(TICKET_LIFETIME, StatusCode::UNAUTHORIZED; "expired")]
    fn frame_ticket_lifetime_is_thirty_seconds(age: Duration, expected: StatusCode) {
        let server = TestServer::start();
        let path = format!("{}/frame", seeded(&server, HTML.as_bytes()));
        let ticket = server
            .server
            .auth
            .mint_workbench_ticket(path.clone(), Principal::Cli, Instant::now() - age)
            .unwrap();
        let reply = server.send(
            Method::GET,
            &format!("{path}?ticket={}", ticket.expose()),
            |request| request,
        );
        assert_eq!(reply.status, expected);
    }

    #[test_case(""; "missing")]
    #[test_case("?ticket=invalid"; "invalid")]
    fn frame_rejects_bad_tickets(query: &str) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let reply = server.send(Method::GET, &format!("{path}/frame{query}"), |request| {
            request
        });
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test_case(false; "another_page")]
    #[test_case(true; "signed_out")]
    fn frame_tickets_are_scoped_and_revocable(revoke: bool) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let token = server.device_token();
        let mut url = ticket(&server, &path, &token);
        if revoke {
            server.sign_out(&server.device_id(&token));
        } else {
            let other = MediaHash::of(SVG.as_bytes());
            url = url.replacen(&path, &format!("{PREFIX}{other}"), 1);
        }
        assert_eq!(
            server.send(Method::GET, &url, |request| request).status,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test_case(false; "unreferenced")]
    #[test_case(true; "saved_image_is_not_a_render")]
    fn frame_tickets_only_publish_html_render_outputs(referenced: bool) {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir)
            .put(HTML.as_bytes())
            .unwrap();
        let path = format!("{PREFIX}{}/frame-ticket", media.sha256);
        if referenced {
            let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
            session.insert_tool_output(
                CALL.into(),
                ToolOutput::SavedImage {
                    path: "image.html".into(),
                    text: String::new(),
                    media: Some(media),
                    generated: None,
                },
            );
            SessionDatabase::open_state(&server.state_dir)
                .unwrap()
                .save(&session, None)
                .unwrap();
        }
        let reply = server.send(Method::POST, &path, |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    #[test_case((); "golden_frame_ticket")]
    fn frame_ticket_wire_fixture(_: ()) {
        let hash = MediaHash::of(b"hello");
        let reply = FrameTicketReply {
            url: format!("{}?ticket={FRAME_TICKET}", super::frame_path(&hash)),
        };
        let value = json!(reply);
        let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
        if std::env::var_os("UPDATE_MEDIA_FIXTURES").is_some() {
            fs::write(&path, &rendered).unwrap();
        }
        assert_eq!(fs::read_to_string(path).unwrap(), rendered);
    }
}
