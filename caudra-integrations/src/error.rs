use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const UNAUTHORIZED: u16 = 401;
const FORBIDDEN: u16 = 403;
const NOT_FOUND: u16 = 404;
const GONE: u16 = 410;
const CONFLICT: u16 = 409;
const SERVER_ERRORS: u16 = 500;

/// Why a call to a service did not give an answer. No variant ever carries a
/// credential: details are the service's own words or a sentence of ours.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IntegrationError {
    #[error("{0}")]
    NotConnected(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("The service is limiting requests, so try again after {retry_at}")]
    RateLimited { retry_at: Timestamp },
    #[error("{0}")]
    Unreachable(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Failed(String),
    /// An answer past the size its request allowed.
    #[error("{0}")]
    TooLarge(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NotConnected,
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Unreachable,
    Unsupported,
    Invalid,
    Conflict,
    Failed,
}

impl IntegrationError {
    pub fn reason(&self) -> Reason {
        match self {
            Self::NotConnected(_) => Reason::NotConnected,
            Self::Unauthorized(_) => Reason::Unauthorized,
            Self::Forbidden(_) => Reason::Forbidden,
            Self::NotFound(_) => Reason::NotFound,
            Self::RateLimited { .. } => Reason::RateLimited,
            Self::Unreachable(_) => Reason::Unreachable,
            Self::Unsupported(_) => Reason::Unsupported,
            Self::Invalid(_) => Reason::Invalid,
            Self::Conflict(_) => Reason::Conflict,
            Self::Failed(_) | Self::TooLarge(_) => Reason::Failed,
        }
    }

    pub fn retry_at(&self) -> Option<Timestamp> {
        match self {
            Self::RateLimited { retry_at } => Some(*retry_at),
            _ => None,
        }
    }

    /// The refusal an HTTP status other than success stands for, in the
    /// service's own `message`. Rate limits are told apart before this, by
    /// [`crate::limits::Limits::observe`].
    pub fn from_status(status: u16, message: String) -> Self {
        match status {
            UNAUTHORIZED => Self::Unauthorized(message),
            FORBIDDEN => Self::Forbidden(message),
            NOT_FOUND | GONE => Self::NotFound(message),
            CONFLICT => Self::Conflict(message),
            status if status >= SERVER_ERRORS => Self::Unreachable(message),
            _ => Self::Failed(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const MESSAGE: &str = "Bad credentials";

    #[test_case(401, Reason::Unauthorized; "unauthorized")]
    #[test_case(403, Reason::Forbidden; "forbidden")]
    #[test_case(404, Reason::NotFound; "not_found")]
    #[test_case(410, Reason::NotFound; "gone")]
    #[test_case(409, Reason::Conflict; "conflict")]
    #[test_case(422, Reason::Failed; "unprocessable")]
    #[test_case(502, Reason::Unreachable; "bad_gateway")]
    fn a_status_maps_to_its_reason(status: u16, reason: Reason) {
        let error = IntegrationError::from_status(status, MESSAGE.to_owned());

        assert_eq!(error.reason(), reason);
        assert_eq!(error.to_string(), MESSAGE);
    }
}
