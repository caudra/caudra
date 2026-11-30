use std::{fmt, io};

use caudra_config::client::TransportError;
use serde::Serialize;
use thiserror::Error;

use crate::AgentError;

/// Why a login failed. It names a [`LoginErrorKind`] and, for a provider's
/// refusal, the HTTP status, and nothing else: no provider answer and nothing
/// the user pasted, so it can go to a remote caller or a log as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginError {
    kind: LoginErrorKind,
    status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginErrorKind {
    #[error("this login needs its notice shown to the user and accepted first")]
    NoticeNotAccepted,
    #[error("this login does not take that kind of input")]
    WrongInput,
    #[error("this login has no callback listener; paste the redirect URL instead")]
    NoCallbackListener,
    #[error("the pasted text is not the complete redirect URL")]
    MalformedPaste,
    #[error(
        "a bare authorization code is not enough; paste the complete redirect URL with its code and state"
    )]
    RawCode,
    #[error("authorization failed: state mismatch")]
    StateMismatch,
    #[error("the API key is empty")]
    EmptyApiKey,
    #[error("the API key is too long")]
    ApiKeyTooLong,
    #[error("the API key contains a control character")]
    ApiKeyControlCharacter,
    #[error("the provider denied the authorization")]
    Denied,
    #[error("the authorization returned no code")]
    NoCode,
    #[error("the provider refused the login")]
    Rejected,
    #[error("the provider's answer could not be read")]
    InvalidResponse,
    #[error("device code login is not available; choose browser login")]
    DeviceLoginUnavailable,
    #[error("could not reach the provider")]
    Network,
    #[error("could not listen for the browser's redirect")]
    CallbackServer,
    #[error("this login is already being finished")]
    Busy,
    #[error("this login already ended; start it again")]
    AlreadyFinished,
    #[error("this login was cancelled")]
    Cancelled,
    #[error("this login expired; start it again")]
    Expired,
    #[error("the login could not run on this machine")]
    Internal,
}

impl LoginErrorKind {
    /// Whether the same login can take another answer after this one.
    fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::WrongInput
                | Self::NoCallbackListener
                | Self::MalformedPaste
                | Self::RawCode
                | Self::StateMismatch
                | Self::EmptyApiKey
                | Self::ApiKeyTooLong
                | Self::ApiKeyControlCharacter
        )
    }
}

impl LoginError {
    pub(crate) fn rejected(status: u16) -> Self {
        Self {
            kind: LoginErrorKind::Rejected,
            status: Some(status),
        }
    }

    pub fn kind(&self) -> &LoginErrorKind {
        &self.kind
    }

    /// The HTTP status a provider refused the login with.
    pub fn status(&self) -> Option<u16> {
        self.status
    }

    /// Whether the login stays pending, so the user can answer again.
    pub fn is_retryable(&self) -> bool {
        self.kind.is_retryable()
    }
}

impl fmt::Display for LoginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(formatter, "{} (HTTP {status})", self.kind),
            None => write!(formatter, "{}", self.kind),
        }
    }
}

impl std::error::Error for LoginError {}

impl From<LoginErrorKind> for LoginError {
    fn from(kind: LoginErrorKind) -> Self {
        Self { kind, status: None }
    }
}

/// Keeps only what kind of failure `error` was and its status, never its text.
impl From<AgentError> for LoginError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::Api { status, .. } => Self::rejected(status),
            AgentError::Http(_) | AgentError::Io(_) | AgentError::Timeout { .. } => {
                LoginErrorKind::Network.into()
            }
            AgentError::Json(_) => LoginErrorKind::InvalidResponse.into(),
            AgentError::Cancelled => LoginErrorKind::Cancelled.into(),
            _ => LoginErrorKind::Internal.into(),
        }
    }
}

impl From<TransportError> for LoginError {
    fn from(error: TransportError) -> Self {
        AgentError::from(error).into()
    }
}

impl From<io::Error> for LoginError {
    fn from(error: io::Error) -> Self {
        AgentError::from(error).into()
    }
}

impl From<serde_json::Error> for LoginError {
    fn from(error: serde_json::Error) -> Self {
        AgentError::from(error).into()
    }
}

impl From<http::Error> for LoginError {
    fn from(error: http::Error) -> Self {
        AgentError::from(error).into()
    }
}

impl From<LoginError> for AgentError {
    fn from(error: LoginError) -> Self {
        match error.kind {
            LoginErrorKind::Cancelled => Self::Cancelled,
            _ => Self::Config {
                message: error.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CANARY: &str = "canary-c1e2";
    const STATUS: u16 = 400;

    #[test_case(AgentError::api(STATUS, CANARY), LoginErrorKind::Rejected ; "refusal")]
    #[test_case(AgentError::Config { message: CANARY.into() }, LoginErrorKind::Internal ; "local_failure")]
    #[test_case(AgentError::from(io::Error::other(CANARY)), LoginErrorKind::Network ; "transport")]
    fn upstream_text_never_reaches_a_login_error(upstream: AgentError, expected: LoginErrorKind) {
        let error = LoginError::from(upstream);

        assert_eq!(error.kind(), &expected);
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    #[test]
    fn a_refusal_shows_its_status() {
        let error = LoginError::from(AgentError::api(STATUS, CANARY));

        assert_eq!(error.status(), Some(STATUS));
        assert!(error.to_string().ends_with(&format!("(HTTP {STATUS})")));
    }
}
