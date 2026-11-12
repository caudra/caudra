//! Images and video that a service's markdown links to, and either side of a
//! file a change request changes, fetched by the server so the browser never
//! calls the service.

use url::Url;

use crate::IntegrationError;
use crate::connection::{Connection, Secret};
use crate::model::{ChangeRequestRef, RepoRef, Side};
use crate::transport::{Request, StreamResponse};

/// What a media request accepts: whatever the service has, which the server
/// then checks is an image, video or audio.
const ANY: &str = "*/*";
/// What a path segment may not hide behind percent-encoding: a separator,
/// or a dot that a URL parser joins into `..`.
const ENCODED_SEPARATORS: [&str; 3] = ["%2f", "%5c", "%2e"];

/// Where to fetch one media link from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRequest {
    pub url: Url,
    /// Whether the connection's credential goes with the request. Only ever
    /// toward the connection's own host, never to a redirect target.
    pub credentialed: bool,
}

/// The header a service takes its credential in, and the header's whole
/// value.
pub struct MediaCredential {
    pub header: &'static str,
    pub value: Secret,
}

pub trait Media: Send + Sync {
    /// How to fetch `url`, found in markdown of `repo`, rewritten where the
    /// service serves the bytes elsewhere. `None` when `url` is not media
    /// the service hosts.
    fn media_request(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        url: &Url,
    ) -> Result<Option<MediaRequest>, IntegrationError>;

    /// How to fetch the `side` of `path`, a file `change` changes: the old
    /// at the base of its diff, under its earlier path when it was renamed,
    /// and the new at its head. `None` when the file is absent on that side.
    /// Refused unless `change` changes `path`.
    fn revision_media(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
        side: Side,
    ) -> Result<Option<MediaRequest>, IntegrationError>;

    /// Streams what [`Media::media_request`] or [`Media::revision_media`]
    /// resolved in `repo`, passing on `forwarded` range and revalidation
    /// headers.
    fn fetch_media(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        media: MediaRequest,
        forwarded: &[(&'static str, String)],
    ) -> Result<StreamResponse, IntegrationError>;
}

/// Whether `segment`, as a URL holds it, encodes no separator or dot, so a
/// rewrite that copies it into another URL stays where it points.
pub fn is_plain_segment(segment: &str) -> bool {
    let segment = segment.to_ascii_lowercase();
    !ENCODED_SEPARATORS
        .iter()
        .any(|encoded| segment.contains(encoded))
}

/// Streams `media`, carrying `credential` only when `media` asks for it.
/// [`Connection::stream`] keeps it to the connection's own host and the
/// first hop.
pub fn fetch(
    connection: &Connection,
    media: MediaRequest,
    credential: impl FnOnce() -> Result<MediaCredential, IntegrationError>,
    forwarded: &[(&'static str, String)],
) -> Result<StreamResponse, IntegrationError> {
    let mut request = Request::get(media.url, ANY);
    request.max_body = usize::MAX;
    request.cacheable = false;
    request.forwarded = forwarded.to_vec();
    if media.credentialed {
        let credential = credential()?;
        request.credential_header = credential.header;
        request.authorization = Some(credential.value);
    }
    connection.stream(request)
}
