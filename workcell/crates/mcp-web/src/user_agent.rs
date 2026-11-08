//! The `User-Agent` `webfetch` and `websearch` send, which a host may replace while
//! they run.

use std::sync::{Arc, PoisonError, RwLock};

use http::header::InvalidHeaderValue;
use http::{HeaderMap, HeaderValue, StatusCode};

/// A stable desktop Chrome in the reduced form Chrome itself sends.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Safari/537.36";
const CF_MITIGATED: &str = "cf-mitigated";
const CF_CHALLENGE: &str = "challenge";

#[derive(Debug, thiserror::Error)]
#[error("a User-Agent may hold only visible ASCII, spaces, and tabs")]
pub struct InvalidUserAgent(#[from] InvalidHeaderValue);

/// What the web tools say they are. `webfetch`'s site rules keep the agent their
/// site requires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebToolUserAgent {
    /// Sent on every fetch as it is.
    Fixed(HeaderValue),
    /// A desktop browser's, then `identity` once when a bot challenge refuses it.
    Auto { identity: HeaderValue },
}

impl Default for WebToolUserAgent {
    fn default() -> Self {
        Self::Fixed(HeaderValue::from_static(workcell_net::user_agent()))
    }
}

impl WebToolUserAgent {
    pub fn fixed(value: &str) -> Result<Self, InvalidUserAgent> {
        Ok(Self::Fixed(HeaderValue::from_str(value)?))
    }

    pub fn auto(identity: &str) -> Result<Self, InvalidUserAgent> {
        Ok(Self::Auto {
            identity: HeaderValue::from_str(identity)?,
        })
    }

    pub(crate) fn primary(&self) -> HeaderValue {
        match self {
            Self::Fixed(value) => value.clone(),
            Self::Auto { .. } => HeaderValue::from_static(BROWSER_USER_AGENT),
        }
    }

    /// The agent a bot challenge to [`Self::primary`] is retried with.
    pub(crate) fn challenge_retry(&self) -> Option<HeaderValue> {
        match self {
            Self::Fixed(_) => None,
            Self::Auto { identity } => Some(identity.clone()),
        }
    }
}

/// A user agent that can be replaced while the calls that read it keep running.
/// Each call reads it once, when it starts.
#[derive(Clone, Debug, Default)]
pub struct SharedWebToolUserAgent(Arc<RwLock<Arc<WebToolUserAgent>>>);

impl SharedWebToolUserAgent {
    #[must_use]
    pub fn new(user_agent: WebToolUserAgent) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(user_agent))))
    }

    #[must_use]
    pub fn current(&self) -> Arc<WebToolUserAgent> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Put `user_agent` in force for every call that starts after this.
    pub fn replace(&self, user_agent: WebToolUserAgent) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(user_agent);
    }
}

/// A Cloudflare bot challenge: `403` with `cf-mitigated: challenge`.
pub(crate) fn is_challenge(status: StatusCode, headers: &HeaderMap) -> bool {
    status == StatusCode::FORBIDDEN
        && headers
            .get(CF_MITIGATED)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains(CF_CHALLENGE))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const IDENTITY: &str = "caudra/0.2.0 (linux; x86_64)";
    const CUSTOM: &str = "my-agent/1.0";

    #[test_case(WebToolUserAgent::auto(IDENTITY).unwrap(), BROWSER_USER_AGENT, Some(IDENTITY); "auto")]
    #[test_case(WebToolUserAgent::fixed(CUSTOM).unwrap(), CUSTOM, None; "fixed")]
    #[test_case(WebToolUserAgent::default(), workcell_net::user_agent(), None; "default")]
    fn agents_by_kind(agent: WebToolUserAgent, primary: &str, retry: Option<&str>) {
        assert_eq!(agent.primary(), primary);
        assert_eq!(
            agent
                .challenge_retry()
                .as_ref()
                .map(|v| v.to_str().unwrap()),
            retry
        );
    }

    const MANAGED: &str = "managed";

    fn mitigated(value: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(CF_MITIGATED, HeaderValue::from_static(value));
        }
        headers
    }

    #[test_case(StatusCode::FORBIDDEN, Some(CF_CHALLENGE), true; "a_challenge")]
    #[test_case(StatusCode::FORBIDDEN, None, false; "a_plain_refusal")]
    #[test_case(StatusCode::FORBIDDEN, Some(MANAGED), false; "another_mitigation")]
    #[test_case(StatusCode::TOO_MANY_REQUESTS, Some(CF_CHALLENGE), false; "another_status")]
    fn only_cloudflares_challenge_counts(
        status: StatusCode,
        header: Option<&'static str>,
        expected: bool,
    ) {
        assert_eq!(is_challenge(status, &mitigated(header)), expected);
    }

    #[test]
    fn a_control_character_is_refused() {
        assert!(WebToolUserAgent::fixed("agent\n").is_err());
    }

    #[test]
    fn a_replacement_reaches_every_clone() {
        let shared = SharedWebToolUserAgent::default();
        let clone = shared.clone();
        shared.replace(WebToolUserAgent::fixed(CUSTOM).unwrap());
        assert_eq!(clone.current().primary(), CUSTOM);
    }
}
