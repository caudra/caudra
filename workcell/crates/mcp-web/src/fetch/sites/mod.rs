//! Site rules: per-site knowledge of where a page's content can actually be
//! read. A rule turns a URL into ordered attempts, each with its own target,
//! headers, and optionally a renderer for a feed or API response. Adding a site
//! is one module here and one entry in [`RULES`].

mod reddit;

use http::{HeaderMap, HeaderValue, StatusCode};
use url::Url;

use super::content;
use crate::types::WebfetchFormat;

const RULES: &[&dyn SiteRule] = &[&reddit::Reddit];
const CF_MITIGATED: &str = "cf-mitigated";
const CF_CHALLENGE: &str = "challenge";

pub(crate) trait SiteRule: Sync {
    /// The attempts that read `url`, or `None` to fetch it unchanged.
    fn plan(&self, url: &Url, format: WebfetchFormat) -> Option<SitePlan>;
}

pub(crate) struct SitePlan {
    pub attempts: Vec<SiteAttempt>,
    /// An icon URL off the rate-limited host, declared so the icon resolver
    /// never fetches the page itself.
    pub icon: Option<&'static str>,
}

pub(crate) struct SiteAttempt {
    pub url: Url,
    pub headers: HeaderMap,
    /// The failures that move on to the next attempt instead of failing the fetch.
    pub fallback: Fallback,
    /// `None` hands the response to the ordinary HTML, text, and PDF pipeline.
    pub render: Option<Render>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Fallback {
    Never,
    Statuses(&'static [StatusCode]),
    /// A Cloudflare bot challenge: `403` with `cf-mitigated: challenge`.
    Challenge,
}

impl Fallback {
    pub(crate) fn applies(self, status: StatusCode, headers: &HeaderMap) -> bool {
        match self {
            Self::Never => false,
            Self::Statuses(statuses) => statuses.contains(&status),
            Self::Challenge => {
                status == StatusCode::FORBIDDEN
                    && headers
                        .get(CF_MITIGATED)
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|value| value.contains(CF_CHALLENGE))
            }
        }
    }
}

pub(crate) type Render = fn(&str, &RenderContext) -> Result<SitePage, SiteRenderError>;

pub(crate) struct RenderContext {
    pub final_url: Url,
    pub markdown: bool,
}

pub(crate) struct SitePage {
    pub title: Option<String>,
    pub body: String,
    pub method: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SiteRenderError {
    #[error("the {0} response could not be parsed: {1}")]
    Malformed(&'static str, String),
    #[error("the {0} response held nothing to show")]
    Empty(&'static str),
}

impl SiteAttempt {
    pub(crate) fn direct(url: Url, headers: HeaderMap) -> Self {
        Self {
            url,
            headers,
            fallback: Fallback::Never,
            render: None,
        }
    }
}

pub(crate) fn plan(url: &Url, format: WebfetchFormat) -> Option<SitePlan> {
    RULES
        .iter()
        .find_map(|rule| rule.plan(url, format))
        .filter(|plan| !plan.attempts.is_empty())
}

/// The default request headers for `format` with a site's own User-Agent and Accept.
fn site_headers(
    format: WebfetchFormat,
    user_agent: &'static str,
    accept: &'static str,
) -> HeaderMap {
    let mut headers = content::headers(format, HeaderValue::from_static(user_agent));
    headers.insert(http::header::ACCEPT, HeaderValue::from_static(accept));
    headers
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CHALLENGED: &str = "challenge";
    const MANAGED: &str = "managed";

    fn mitigated(value: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(CF_MITIGATED, HeaderValue::from_static(value));
        }
        headers
    }

    #[test_case(StatusCode::FORBIDDEN, Some(CHALLENGED), true; "a_challenge")]
    #[test_case(StatusCode::FORBIDDEN, None, false; "a_plain_refusal")]
    #[test_case(StatusCode::FORBIDDEN, Some(MANAGED), false; "another_mitigation")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(CHALLENGED), false; "another_status")]
    fn a_challenge_falls_back_only_on_cloudflares_answer(
        status: StatusCode,
        header: Option<&'static str>,
        expected: bool,
    ) {
        assert_eq!(
            Fallback::Challenge.applies(status, &mitigated(header)),
            expected
        );
    }
}
