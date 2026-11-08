//! The `User-Agent` a fetch sends, which a host may replace while fetches run.

use std::sync::{Arc, PoisonError, RwLock};

use http::HeaderValue;
use http::header::InvalidHeaderValue;

const WORKCELL_USER_AGENT: &str = "Workcell-ToolRuntime/0.1";
/// A stable desktop Chrome in the reduced form Chrome itself sends.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Safari/537.36";

#[derive(Debug, thiserror::Error)]
#[error("a User-Agent may hold only visible ASCII, spaces, and tabs")]
pub struct InvalidUserAgent(#[from] InvalidHeaderValue);

/// What `webfetch` says it is. Site rules keep the agent their site requires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WebfetchUserAgent {
    /// Sent on every fetch as it is.
    Fixed(HeaderValue),
    /// A desktop browser's, then `identity` once when a bot challenge refuses it.
    Auto { identity: HeaderValue },
}

impl Default for WebfetchUserAgent {
    fn default() -> Self {
        Self::Fixed(HeaderValue::from_static(WORKCELL_USER_AGENT))
    }
}

impl WebfetchUserAgent {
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

/// A user agent that can be replaced while fetches that read it keep running.
/// Each fetch reads it once, when it is prepared.
#[derive(Clone, Debug, Default)]
pub struct SharedWebfetchUserAgent(Arc<RwLock<Arc<WebfetchUserAgent>>>);

impl SharedWebfetchUserAgent {
    #[must_use]
    pub fn new(user_agent: WebfetchUserAgent) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(user_agent))))
    }

    #[must_use]
    pub fn current(&self) -> Arc<WebfetchUserAgent> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Put `user_agent` in force for every fetch prepared after this.
    pub fn replace(&self, user_agent: WebfetchUserAgent) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(user_agent);
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const IDENTITY: &str = "caudra/0.2.0 (linux; x86_64)";
    const CUSTOM: &str = "my-agent/1.0";

    #[test_case(WebfetchUserAgent::auto(IDENTITY).unwrap(), BROWSER_USER_AGENT, Some(IDENTITY); "auto")]
    #[test_case(WebfetchUserAgent::fixed(CUSTOM).unwrap(), CUSTOM, None; "fixed")]
    #[test_case(WebfetchUserAgent::default(), WORKCELL_USER_AGENT, None; "default")]
    fn agents_by_kind(agent: WebfetchUserAgent, primary: &str, retry: Option<&str>) {
        assert_eq!(agent.primary(), primary);
        assert_eq!(
            agent
                .challenge_retry()
                .as_ref()
                .map(|v| v.to_str().unwrap()),
            retry
        );
    }

    #[test]
    fn a_control_character_is_refused() {
        assert!(WebfetchUserAgent::fixed("agent\n").is_err());
    }

    #[test]
    fn a_replacement_reaches_every_clone() {
        let shared = SharedWebfetchUserAgent::default();
        let clone = shared.clone();
        shared.replace(WebfetchUserAgent::fixed(CUSTOM).unwrap());
        assert_eq!(clone.current().primary(), CUSTOM);
    }
}
