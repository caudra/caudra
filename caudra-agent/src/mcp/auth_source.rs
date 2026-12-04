use std::fmt;
use std::sync::Arc;

use caudra_storage::StateDir;

/// An OAuth access token, which `Debug` never shows.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(String);

impl AccessToken {
    pub fn new(token: String) -> Self {
        Self(token)
    }

    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AccessToken(<redacted>)")
    }
}

/// Why a lender gave no token in place of a rejected one.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LentRefusal(pub String);

/// Tokens someone else signs in for and renews, such as a hub lending its
/// sign-in to a node. The transport keeps the token it got until the server
/// answers 401, then asks for one renewal per message or GET stream.
pub trait TokenLender: Send + Sync {
    /// The token to start with, asked for before the first request. It may
    /// block, so the transport calls it off the async runtime.
    fn current(&self) -> Option<AccessToken>;

    /// A token in place of `rejected`, the one the server just answered 401
    /// to. It may block, so the transport calls it off the async runtime. An
    /// error leaves the server refused.
    fn renew(&self, rejected: Option<&AccessToken>) -> Result<AccessToken, LentRefusal>;
}

/// Where an HTTP server's bearer token comes from.
#[derive(Clone)]
pub enum AuthSource {
    /// The tokens `caudra mcp auth` stored in this state directory, renewed
    /// with their refresh token. A configured `Authorization` header wins.
    Stored(StateDir),
    /// Only what the lender gives: no token file is read, and a configured
    /// `Authorization` header refuses the server.
    Lent(Arc<dyn TokenLender>),
}

const NO_SIGN_IN: &str = "the hub lends this server without a sign-in";

/// The lender of a server the hub lends without a sign-in: it sends no
/// token, and a 401 leaves the server refused.
pub struct NoSignIn;

impl TokenLender for NoSignIn {
    fn current(&self) -> Option<AccessToken> {
        None
    }

    fn renew(&self, _rejected: Option<&AccessToken>) -> Result<AccessToken, LentRefusal> {
        Err(LentRefusal(NO_SIGN_IN.into()))
    }
}
