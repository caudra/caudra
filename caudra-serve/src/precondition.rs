//! Conditional writes and the refusals of the routes that take them. A read
//! answers its revision as a strong `ETag`, and a write names it back in
//! `If-Match` exactly as read. A write without one gets `428`, and one whose
//! tag is weak, written another way, or stale gets `412`.

use axum::Json;
use axum::response::{IntoResponse, Response};
use http::header::{ETAG, IF_MATCH};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde_json::json;

pub(crate) const REVISION_REQUIRED_KIND: &str = "revision_required";
pub(crate) const STALE_KIND: &str = "stale_revision";
const QUOTE: char = '"';

/// Why a write's `If-Match` names no revision it may write at.
#[derive(Debug, PartialEq)]
pub(crate) enum Unmet {
    Missing,
    Unusable,
}

impl Unmet {
    /// The refusal, `required` telling what to send and `stale` that the
    /// revision named no longer holds.
    pub(crate) fn refusal(self, required: &str, stale: &str) -> Response {
        match self {
            Self::Missing => refused(
                StatusCode::PRECONDITION_REQUIRED,
                required,
                REVISION_REQUIRED_KIND,
            ),
            Self::Unusable => refused(StatusCode::PRECONDITION_FAILED, stale, STALE_KIND),
        }
    }
}

/// The revision a strong `If-Match` names: one tag, in quotes, never weak.
pub(crate) fn if_match(headers: &HeaderMap) -> Result<&str, Unmet> {
    let value = headers.get(IF_MATCH).ok_or(Unmet::Missing)?;
    value
        .to_str()
        .ok()
        .and_then(|value| value.strip_prefix(QUOTE)?.strip_suffix(QUOTE))
        .filter(|revision| !revision.is_empty() && !revision.contains(QUOTE))
        .ok_or(Unmet::Unusable)
}

/// The counter a strong `If-Match` names, written as a read writes it.
pub(crate) fn if_match_counter(headers: &HeaderMap) -> Result<u64, Unmet> {
    let named = if_match(headers)?;
    named
        .parse::<u64>()
        .ok()
        .filter(|revision| revision.to_string() == named)
        .ok_or(Unmet::Unusable)
}

/// `answer` with `revision` as its strong `ETag`.
pub(crate) fn with_etag(revision: &str, answer: impl IntoResponse) -> Response {
    let mut response = answer.into_response();
    if let Ok(etag) = HeaderValue::from_str(&format!("{QUOTE}{revision}{QUOTE}")) {
        response.headers_mut().insert(ETAG, etag);
    }
    response
}

/// A refusal: `error` for a person, `kind` for code.
pub(crate) fn refused(status: StatusCode, error: &str, kind: &str) -> Response {
    (status, Json(json!({ "error": error, "kind": kind }))).into_response()
}

#[cfg(test)]
mod tests {
    use http::header::IF_MATCH;
    use http::{HeaderMap, HeaderValue};
    use test_case::test_case;

    use super::{Unmet, if_match, if_match_counter};

    fn headers(value: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(IF_MATCH, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test_case(Some("\"7\""), Ok(7) ; "strong")]
    #[test_case(None, Err(Unmet::Missing) ; "missing")]
    #[test_case(Some("W/\"7\""), Err(Unmet::Unusable) ; "weak")]
    #[test_case(Some("7"), Err(Unmet::Unusable) ; "unquoted")]
    #[test_case(Some("\"07\""), Err(Unmet::Unusable) ; "written_another_way")]
    #[test_case(Some("\"7\", \"8\""), Err(Unmet::Unusable) ; "a_list")]
    #[test_case(Some("\"\""), Err(Unmet::Unusable) ; "empty")]
    fn only_a_strong_tag_as_read_names_a_revision(value: Option<&str>, named: Result<u64, Unmet>) {
        assert_eq!(if_match_counter(&headers(value)), named);
    }

    #[test]
    fn a_tag_that_is_not_a_counter_names_text() {
        assert_eq!(if_match(&headers(Some("\"none\""))), Ok("none"));
    }
}
