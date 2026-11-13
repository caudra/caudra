//! The images and video GitHub markdown links to: attachments on the
//! connection's own host, which take its token, and repository files on
//! GitHub's raw hosts, which take none. An organization that enforces SAML
//! answers an attachment with its sign-in page instead, so the attachment is
//! fetched again from the signed URL GitHub renders for it. Either side of a
//! file a pull request changes is read raw through the REST API, with the
//! token.

use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lru::LruCache;
use serde::Serialize;
use url::Url;

use super::api::{Api, api_roots};
use super::pulls::{changed_file_at, contents_url, pull, revision};
use super::{GitHub, TOKEN_FIELD};
use crate::IntegrationError;
use crate::connection::{Connection, Host, Secret};
use crate::media::{Media, MediaCredential, MediaRequest, fetch, is_plain_segment};
use crate::model::{ChangeRequestRef, RepoRef, Side};
use crate::transport::{AUTHORIZATION_HEADER, Method, StreamResponse};

const PUBLIC_HOST: &str = "github.com";
const RAW_HOST: &str = "raw.githubusercontent.com";
const LFS_HOST: &str = "media.githubusercontent.com";
const SIGNED_HOST: &str = "private-user-images.githubusercontent.com";
const SIGNED_PREFIX: &str = "https://private-user-images.githubusercontent.com/";
const HTTPS: &str = "https";
const PORT_SEPARATOR: char = ':';
const PATH_SEPARATOR: &str = "/";
const ATTACHMENTS: [&str; 2] = ["user-attachments", "assets"];
const ASSETS: &str = "assets";
const RAW: &str = "raw";
const BLOB: &str = "blob";
const API_PATH: &str = "api";
const REPO_PUNCTUATION: [char; 3] = ['-', '_', '.'];
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const ID_PUNCTUATION: char = '-';
const BEARER: &str = "Bearer";
const CONTENT_TYPE: &str = "content-type";
const HTML: &str = "text/html";
const FORBIDDEN: u16 = 403;
const SIGN_IN_STATUSES: [u16; 2] = [200, FORBIDDEN];
const MARKDOWN: &str = "markdown";
const GFM: &str = "gfm";
const JWT: &str = "jwt";
const ENCODED_AMPERSAND: &str = "&amp;";
const AMPERSAND: &str = "&";
const URL_ENDS: [char; 5] = ['"', '\'', '<', '>', ')'];
const KEY_SEPARATOR: &str = "\n";
/// GitHub signs an attachment URL for five minutes. A kept one is used for
/// four, so it never expires in flight.
const SIGNED_LIFETIME: Duration = Duration::from_secs(4 * 60);
const MAX_SIGNED: NonZeroUsize = NonZeroUsize::new(64).unwrap();
const NO_TOKEN: &str = "The connection holds no token";
const UNSIGNED: &str = "GitHub did not sign this attachment";

/// Signed attachment URLs by connection, repository and attachment URL.
static SIGNED: LazyLock<Mutex<LruCache<String, (Instant, Url)>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(MAX_SIGNED)));

#[derive(Serialize)]
struct Render<'a> {
    text: String,
    mode: &'static str,
    context: &'a str,
}

impl Media for GitHub {
    /// An attachment on the connection's own host, with its token. A
    /// repository file linked as `raw` or `blob` is read from GitHub's raw
    /// host without it, or from an Enterprise Server's own `raw` path with
    /// it. Links GitHub already signed are not fetched.
    fn media_request(
        &self,
        connection: &Connection,
        _repo: &RepoRef,
        url: &Url,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        Ok(resolve(connection.host(), url))
    }

    /// The file's contents at the commit through the REST API, with the
    /// token, so a private repository's files show too.
    fn revision_media(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
        side: Side,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        let file = changed_file_at(connection, change, path)?;
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        revision(&api, connection, change, &pull, &file, side)?
            .map(|revision| {
                Ok(MediaRequest {
                    url: contents_url(&api, change, &revision)?,
                    credentialed: true,
                })
            })
            .transpose()
    }

    /// A file under the REST API is read raw from there. Anything else is
    /// media that markdown links to.
    fn fetch_media(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        media: MediaRequest,
        forwarded: &[(&'static str, String)],
    ) -> Result<StreamResponse, IntegrationError> {
        let (rest, _) = api_roots(connection.host())?;
        if rest.admits(&media.url) {
            return Api::new(connection)?.stream_raw(media.url, forwarded);
        }
        let signable = media.credentialed && connection.host().as_str() == PUBLIC_HOST;
        if !signable {
            return fetch(connection, media, || credential(connection), forwarded);
        }
        let key = signed_key(connection, repo, &media.url);
        if let Some(signed) = kept(&key) {
            let response = fetch(connection, unsigned(signed), no_credential, forwarded)?;
            if response.status != FORBIDDEN {
                return Ok(response);
            }
            signed_cache().pop(&key);
            return fetch_signed(connection, repo, &media.url, key, forwarded);
        }
        let attachment = media.url.clone();
        let response = fetch(connection, media, || credential(connection), forwarded)?;
        if is_sign_in_page(&response) {
            return fetch_signed(connection, repo, &attachment, key, forwarded);
        }
        Ok(response)
    }
}

/// Whether an attachment answered the page SAML sends to sign in, rather
/// than the bytes or a refusal of a missing attachment.
fn is_sign_in_page(response: &StreamResponse) -> bool {
    SIGN_IN_STATUSES.contains(&response.status)
        && response
            .header(CONTENT_TYPE)
            .is_some_and(|kind| kind.to_ascii_lowercase().starts_with(HTML))
}

/// How to fetch `url` for a connection to `host`, or `None` when GitHub does
/// not host it as media.
fn resolve(host: &Host, url: &Url) -> Option<MediaRequest> {
    if url.scheme() != HTTPS || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let authority = match url.port() {
        Some(port) => format!("{}{PORT_SEPARATOR}{port}", url.host_str()?),
        None => url.host_str()?.to_owned(),
    };
    let public = host.as_str() == PUBLIC_HOST;
    if public && [RAW_HOST, LFS_HOST].contains(&authority.as_str()) {
        let mut url = url.clone();
        url.set_fragment(None);
        return Some(MediaRequest {
            url,
            credentialed: false,
        });
    }
    if authority != host.as_str() {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    if !segments.iter().all(|segment| is_plain_segment(segment)) {
        return None;
    }
    match segments.as_slice() {
        [attachments, assets, id] if [*attachments, *assets] == ATTACHMENTS && is_id(id) => {
            Some(attachment(url))
        }
        [owner, name, assets, number, id]
            if *assets == ASSETS
                && is_owner(owner)
                && is_name(name)
                && !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && is_id(id) =>
        {
            Some(attachment(url))
        }
        [owner, name, kind, file @ ..]
            if [RAW, BLOB].contains(kind)
                && is_owner(owner)
                && is_name(name)
                && file.len() >= 2
                && file.iter().all(|segment| !segment.is_empty()) =>
        {
            let file = file.join(PATH_SEPARATOR);
            let raw = if public {
                format!("{HTTPS}://{RAW_HOST}/{owner}/{name}/{file}")
            } else {
                format!("{HTTPS}://{host}/{owner}/{name}/{RAW}/{file}")
            };
            Some(MediaRequest {
                url: Url::parse(&raw).ok()?,
                credentialed: !public,
            })
        }
        _ => None,
    }
}

fn attachment(url: &Url) -> MediaRequest {
    let mut url = url.clone();
    url.set_query(None);
    url.set_fragment(None);
    MediaRequest {
        url,
        credentialed: true,
    }
}

/// A repository owner, which is never the `api` an Enterprise Server serves
/// its REST API under.
fn is_owner(segment: &str) -> bool {
    is_name(segment) && !segment.eq_ignore_ascii_case(API_PATH)
}

fn is_name(segment: &str) -> bool {
    segment != CURRENT_DIRECTORY
        && segment != PARENT_DIRECTORY
        && !segment.is_empty()
        && segment
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || REPO_PUNCTUATION.contains(&char))
}

fn is_id(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == ID_PUNCTUATION)
}

fn credential(connection: &Connection) -> Result<MediaCredential, IntegrationError> {
    let token = connection
        .credential()
        .field(TOKEN_FIELD)
        .ok_or_else(|| IntegrationError::Unauthorized(NO_TOKEN.to_owned()))?;
    Ok(MediaCredential {
        header: AUTHORIZATION_HEADER,
        value: Secret::new(format!("{BEARER} {}", token.expose())),
    })
}

fn no_credential() -> Result<MediaCredential, IntegrationError> {
    Err(IntegrationError::Invalid(UNSIGNED.to_owned()))
}

fn unsigned(url: Url) -> MediaRequest {
    MediaRequest {
        url,
        credentialed: false,
    }
}

/// Asks GitHub to render `attachment` in `repo`, keeps the signed URL it
/// renders, and fetches that without the token.
fn fetch_signed(
    connection: &Connection,
    repo: &RepoRef,
    attachment: &Url,
    key: String,
    forwarded: &[(&'static str, String)],
) -> Result<StreamResponse, IntegrationError> {
    let rendered = Api::new(connection)?.write(
        Method::Post,
        &[MARKDOWN],
        &Render {
            text: format!("![]({attachment})"),
            mode: GFM,
            context: repo.as_str(),
        },
    )?;
    let signed = rendered
        .is_success()
        .then(|| signed_url(&String::from_utf8_lossy(&rendered.body)))
        .flatten()
        .ok_or_else(|| IntegrationError::NotFound(UNSIGNED.to_owned()))?;
    signed_cache().put(key, (Instant::now(), signed.clone()));
    fetch(connection, unsigned(signed), no_credential, forwarded)
}

/// The first signed attachment URL in rendered `html`.
fn signed_url(html: &str) -> Option<Url> {
    let start = html.find(SIGNED_PREFIX)?;
    let rest = &html[start..];
    let end = rest
        .find(|char: char| char.is_whitespace() || URL_ENDS.contains(&char))
        .unwrap_or(rest.len());
    let url = Url::parse(&rest[..end].replace(ENCODED_AMPERSAND, AMPERSAND)).ok()?;
    (url.host_str() == Some(SIGNED_HOST) && url.query_pairs().any(|(name, _)| name == JWT))
        .then_some(url)
}

/// The signed URL kept for `key` while it is fresh.
fn kept(key: &str) -> Option<Url> {
    let mut cache = signed_cache();
    match cache.get(key) {
        Some((signed_at, url)) if signed_at.elapsed() < SIGNED_LIFETIME => Some(url.clone()),
        Some(_) => {
            cache.pop(key);
            None
        }
        None => None,
    }
}

fn signed_key(connection: &Connection, repo: &RepoRef, attachment: &Url) -> String {
    [connection.id(), repo.as_str(), attachment.as_str()].join(KEY_SEPARATOR)
}

fn signed_cache() -> MutexGuard<'static, LruCache<String, (Instant, Url)>> {
    SIGNED.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::Arc;

    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::testing::{CONNECTION_ID, Fake, connection, fresh_for, http};

    const REPO: &str = "octo/hello";
    const ENTERPRISE: &str = "ghe.example.com";
    const ATTACHMENT: &str =
        "https://github.com/user-attachments/assets/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11";
    const S3: &str = "https://github-production-user-asset-6210df.s3.amazonaws.com/1/png?X-Amz=sig";
    const SIGNED: &str =
        "https://private-user-images.githubusercontent.com/1/0b5c.png?jwt=eyJ.abc.def&x=1";
    const MARKDOWN_URL: &str = "https://api.github.com/markdown";
    const PNG: &[u8] = b"\x89PNG bytes";
    const LOCATION: &str = "location";
    const PNG_TYPE: &str = "image/png";
    const HTML_TYPE: &str = "text/html; charset=utf-8";
    const RANGE: &str = "range";
    const FIRST_BYTES: &str = "bytes=0-99";
    const BEARER_TOKEN: &str = "Bearer ghp_canary4711";
    const OK: u16 = 200;
    const FOUND: u16 = 302;
    const NOT_FOUND: u16 = 404;

    fn repo() -> RepoRef {
        RepoRef::parse(REPO).unwrap()
    }

    fn rendered(signed: &str) -> Vec<u8> {
        format!(
            "<p><a href=\"{}\"><img src=\"{}\" alt=\"\"></a></p>",
            signed.replace('&', ENCODED_AMPERSAND),
            signed.replace('&', ENCODED_AMPERSAND)
        )
        .into_bytes()
    }

    fn body(response: StreamResponse) -> Vec<u8> {
        let mut bytes = Vec::new();
        response
            .body
            .take(u64::MAX)
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    /// A fresh connection id per test, since signed URLs are kept across
    /// connections by id.
    fn fresh(fake: &Arc<Fake>, host: &str, id: &str) -> Connection {
        let made = connection(fake, host);
        Connection::new(
            format!("{CONNECTION_ID}-{id}"),
            made.host().clone(),
            made.credential().clone(),
            http(fake),
            fresh_for(Duration::ZERO),
        )
    }

    fn fetched(connection: &Connection, url: &str) -> StreamResponse {
        let url = Url::parse(url).unwrap();
        let media = GitHub
            .media_request(connection, &repo(), &url)
            .unwrap()
            .unwrap();
        GitHub
            .fetch_media(
                connection,
                &repo(),
                media,
                &[(RANGE, FIRST_BYTES.to_owned())],
            )
            .unwrap()
    }

    #[test_case(PUBLIC_HOST, ATTACHMENT, Some((ATTACHMENT, true)); "attachment")]
    #[test_case(PUBLIC_HOST, "https://github.com/user-attachments/assets/0b5c?x=1#y", Some(("https://github.com/user-attachments/assets/0b5c", true)); "attachment_without_query")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/assets/42/0b5c-11", Some(("https://github.com/octo/hello/assets/42/0b5c-11", true)); "legacy_asset")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/blob/main/docs/shot.png?raw=true", Some(("https://raw.githubusercontent.com/octo/hello/main/docs/shot.png", false)); "blob_to_raw_host")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/raw/main/shot.png", Some(("https://raw.githubusercontent.com/octo/hello/main/shot.png", false)); "raw_to_raw_host")]
    #[test_case(PUBLIC_HOST, "https://raw.githubusercontent.com/octo/hello/main/shot.png", Some(("https://raw.githubusercontent.com/octo/hello/main/shot.png", false)); "raw_host")]
    #[test_case(PUBLIC_HOST, "https://media.githubusercontent.com/media/octo/hello/main/clip.mp4", Some(("https://media.githubusercontent.com/media/octo/hello/main/clip.mp4", false)); "lfs_host")]
    #[test_case(PUBLIC_HOST, "https://objects.githubusercontent.com/github-production/1/2", None; "objects_host")]
    #[test_case(PUBLIC_HOST, SIGNED, None; "already_signed")]
    #[test_case(PUBLIC_HOST, "http://github.com/user-attachments/assets/0b5c", None; "plain_http")]
    #[test_case(PUBLIC_HOST, "https://me:pw@github.com/user-attachments/assets/0b5c", None; "userinfo")]
    #[test_case(PUBLIC_HOST, "https://github.com:8443/user-attachments/assets/0b5c", None; "another_port")]
    #[test_case(PUBLIC_HOST, "https://evil.example/user-attachments/assets/0b5c", None; "another_host")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/issues/3", None; "a_page")]
    #[test_case(PUBLIC_HOST, "https://github.com/user-attachments/assets/a%2Fb", None; "encoded_id")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/blob/main", None; "blob_without_a_file")]
    #[test_case(PUBLIC_HOST, "https://ghe.example.com/user-attachments/assets/0b5c", None; "enterprise_link_on_github")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/user-attachments/assets/0b5c", Some(("https://ghe.example.com/user-attachments/assets/0b5c", true)); "enterprise_attachment")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/octo/hello/blob/main/shot.png", Some(("https://ghe.example.com/octo/hello/raw/main/shot.png", true)); "enterprise_blob")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/octo/hello/raw/main/x/%2E%2E%2f%2e%2e%2Fapi/v3/user", None; "enterprise_encoded_dots")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/octo/hello/raw/main/a%2Fb.png", None; "enterprise_encoded_slash")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/octo/hello/raw/main/a%5cb.png", None; "enterprise_encoded_backslash")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/api/v3/raw/user/x", None; "enterprise_api_as_owner")]
    #[test_case(ENTERPRISE, "https://ghe.example.com/API/v3/assets/1/0b5c", None; "enterprise_api_as_asset_owner")]
    #[test_case(PUBLIC_HOST, "https://github.com/octo/hello/blob/main/x%2e%2e/shot.png", None; "encoded_dots_on_github")]
    #[test_case(ENTERPRISE, ATTACHMENT, None; "github_link_on_enterprise")]
    #[test_case(ENTERPRISE, "https://raw.githubusercontent.com/octo/hello/main/shot.png", None; "raw_host_on_enterprise")]
    fn only_media_github_hosts_resolves(host: &str, url: &str, resolved: Option<(&str, bool)>) {
        let found = resolve(&Host::parse(host).unwrap(), &Url::parse(url).unwrap());

        assert_eq!(
            found
                .as_ref()
                .map(|media| (media.url.as_str(), media.credentialed)),
            resolved
        );
    }

    #[test]
    fn the_token_never_follows_a_redirect() {
        let fake = Arc::new(Fake::default());
        fake.reply(ATTACHMENT, FOUND, &[(LOCATION, S3)], Vec::new());
        fake.reply(S3, OK, &[(CONTENT_TYPE, PNG_TYPE)], PNG.to_vec());
        let connection = fresh(&fake, PUBLIC_HOST, "redirect");

        let response = fetched(&connection, ATTACHMENT);

        assert_eq!(body(response), PNG);
        let sent = fake.sent();
        let hops: Vec<(&str, Option<&str>)> = sent
            .iter()
            .map(|sent| (sent.url.as_str(), sent.authorization.as_deref()))
            .collect();
        assert_eq!(hops, [(ATTACHMENT, Some(BEARER_TOKEN)), (S3, None)]);
        let range = [(RANGE, FIRST_BYTES.to_owned())];
        assert!(sent.iter().all(|sent| sent.forwarded == range), "{sent:?}");
    }

    #[test_case("http://github-production-user-asset.s3.amazonaws.com/1"; "to_plain_http")]
    #[test_case("https://me@github-production-user-asset.s3.amazonaws.com/1"; "to_userinfo")]
    fn an_insecure_redirect_is_never_followed(location: &str) {
        let fake = Arc::new(Fake::default());
        fake.reply(ATTACHMENT, FOUND, &[(LOCATION, location)], Vec::new());
        let connection = fresh(&fake, PUBLIC_HOST, "insecure");
        let url = Url::parse(ATTACHMENT).unwrap();
        let media = GitHub
            .media_request(&connection, &repo(), &url)
            .unwrap()
            .unwrap();

        let refused = GitHub.fetch_media(&connection, &repo(), media, &[]);

        assert!(
            matches!(refused, Err(IntegrationError::Invalid(_))),
            "{refused:?}"
        );
        assert_eq!(fake.sent().len(), 1);
    }

    #[test]
    fn a_credential_for_another_host_is_refused_before_sending() {
        let fake = Arc::new(Fake::default());
        let connection = fresh(&fake, PUBLIC_HOST, "elsewhere");
        let media = MediaRequest {
            url: Url::parse(S3).unwrap(),
            credentialed: true,
        };

        let refused = fetch(&connection, media, || credential(&connection), &[]);

        assert!(
            matches!(refused, Err(IntegrationError::Invalid(_))),
            "{refused:?}"
        );
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn a_raw_file_goes_without_the_token() {
        let fake = Arc::new(Fake::default());
        let raw = "https://raw.githubusercontent.com/octo/hello/main/shot.png";
        fake.reply(raw, OK, &[(CONTENT_TYPE, PNG_TYPE)], PNG.to_vec());
        let connection = fresh(&fake, PUBLIC_HOST, "raw");

        fetched(
            &connection,
            "https://github.com/octo/hello/blob/main/shot.png",
        );

        assert_eq!(fake.sent()[0].url, raw);
        assert_eq!(fake.sent()[0].authorization, None);
    }

    #[test]
    fn a_saml_sign_in_page_is_answered_from_the_signed_url() {
        let fake = Arc::new(Fake::default());
        fake.reply(
            ATTACHMENT,
            OK,
            &[(CONTENT_TYPE, HTML_TYPE)],
            b"<html>".to_vec(),
        );
        fake.reply(
            MARKDOWN_URL,
            OK,
            &[(CONTENT_TYPE, HTML_TYPE)],
            rendered(SIGNED),
        );
        fake.reply(SIGNED, OK, &[(CONTENT_TYPE, PNG_TYPE)], PNG.to_vec());
        let connection = fresh(&fake, PUBLIC_HOST, "saml");

        let first = body(fetched(&connection, ATTACHMENT));
        let second = body(fetched(&connection, ATTACHMENT));

        assert_eq!((first.as_slice(), second.as_slice()), (PNG, PNG));
        let sent = fake.sent();
        let urls: Vec<&str> = sent.iter().map(|sent| sent.url.as_str()).collect();
        assert_eq!(urls, [ATTACHMENT, MARKDOWN_URL, SIGNED, SIGNED]);
        assert_eq!(sent[1].method, Method::Post);
        assert_eq!(
            sent[1].body,
            Some(json!({ "text": format!("![]({ATTACHMENT})"), "mode": GFM, "context": REPO }))
        );
        assert_eq!(sent[2].authorization, None);
        assert_eq!(sent[1].authorization.as_deref(), Some(BEARER_TOKEN));
    }

    #[test]
    fn a_missing_attachment_is_never_rendered() {
        let fake = Arc::new(Fake::default());
        fake.reply(
            ATTACHMENT,
            NOT_FOUND,
            &[(CONTENT_TYPE, HTML_TYPE)],
            b"<html>".to_vec(),
        );
        let connection = fresh(&fake, PUBLIC_HOST, "missing");

        let response = fetched(&connection, ATTACHMENT);

        assert_eq!(response.status, NOT_FOUND);
        let urls: Vec<String> = fake.sent().into_iter().map(|sent| sent.url).collect();
        assert_eq!(urls, [ATTACHMENT]);
    }

    #[test]
    fn a_refused_signed_url_is_rendered_again() {
        let fake = Arc::new(Fake::default());
        let renewed = "https://private-user-images.githubusercontent.com/1/0b5c.png?jwt=renewed";
        fake.reply(SIGNED, FORBIDDEN, &[], Vec::new());
        fake.reply(MARKDOWN_URL, OK, &[], rendered(renewed));
        fake.reply(renewed, OK, &[(CONTENT_TYPE, PNG_TYPE)], PNG.to_vec());
        let connection = fresh(&fake, PUBLIC_HOST, "expired");
        let attachment = Url::parse(ATTACHMENT).unwrap();
        signed_cache().put(
            signed_key(&connection, &repo(), &attachment),
            (Instant::now(), Url::parse(SIGNED).unwrap()),
        );

        let response = fetched(&connection, ATTACHMENT);

        assert_eq!(body(response), PNG);
        let urls: Vec<String> = fake.sent().into_iter().map(|sent| sent.url).collect();
        assert_eq!(urls, [SIGNED, MARKDOWN_URL, renewed]);
    }

    #[test]
    fn an_enterprise_attachment_never_asks_for_a_signed_url() {
        let fake = Arc::new(Fake::default());
        let attachment = "https://ghe.example.com/user-attachments/assets/0b5c";
        fake.reply(
            attachment,
            OK,
            &[(CONTENT_TYPE, HTML_TYPE)],
            b"<html>".to_vec(),
        );
        let connection = fresh(&fake, ENTERPRISE, "enterprise");

        let response = fetched(&connection, attachment);

        assert_eq!(response.status, OK);
        assert_eq!(fake.sent().len(), 1);
        assert_eq!(fake.sent()[0].authorization.as_deref(), Some(BEARER_TOKEN));
    }

    #[test_case(&rendered(SIGNED), Some(SIGNED); "html_escaped")]
    #[test_case(b"<img src=\"https://private-user-images.githubusercontent.com/1/a.png\">", None; "without_a_jwt")]
    #[test_case(b"<img src=\"https://evil.example/?jwt=1\">", None; "elsewhere")]
    fn the_signed_url_is_read_from_rendered_markdown(html: &[u8], signed: Option<&str>) {
        assert_eq!(
            signed_url(&String::from_utf8_lossy(html))
                .as_ref()
                .map(Url::as_str),
            signed
        );
    }
}
