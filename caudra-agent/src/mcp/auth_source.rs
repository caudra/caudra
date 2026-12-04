use std::sync::{Arc, Mutex, PoisonError};

use caudra_providers::accounts::hub::{LentMcpCredential, LentMcpRefusal, lent_mcp_credential};
use caudra_storage::StateDir;

const NO_SIGN_IN: &str = "the hub lends this server without a sign-in";

/// Credentials someone else signs in for and renews, such as a hub lending
/// its sign-in or its headers to a node. The transport keeps what it got
/// until the server answers 401, then asks for one renewal per message or
/// GET stream.
pub trait TokenLender: Send + Sync {
    /// What to start with, asked for before the first request. It may
    /// block, so the transport calls it off the async runtime.
    fn current(&self) -> Option<LentMcpCredential>;

    /// What to send in place of `rejected`, which the server just answered
    /// 401 to. It may block, so the transport calls it off the async
    /// runtime. An error leaves the server refused.
    fn renew(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal>;
}

/// Where an HTTP server's credentials come from.
#[derive(Clone)]
pub enum AuthSource {
    /// The tokens `caudra mcp auth` stored in this state directory, renewed
    /// with their refresh token. A configured `Authorization` header wins.
    Stored(StateDir),
    /// Only what the lender gives: no token file is read, and a configured
    /// `Authorization` header refuses the server.
    Lent(Arc<dyn TokenLender>),
}

/// The lender of a server the hub lends without a sign-in: it sends no
/// credential, and a 401 leaves the server refused.
pub struct NoSignIn;

impl TokenLender for NoSignIn {
    fn current(&self) -> Option<LentMcpCredential> {
        None
    }

    fn renew(&self, _: Option<&LentMcpCredential>) -> Result<LentMcpCredential, LentMcpRefusal> {
        Err(LentMcpRefusal::Refused(NO_SIGN_IN.into()))
    }
}

/// The lender of a server the hub lends with its headers or its OAuth
/// sign-in: what the node leases of the hub for the lend `lend` names. Once
/// the hub answers it is signed out, the lender asks nothing more for the
/// rest of the transport's life, which ends when the hub lends the server
/// again.
pub struct HubLender {
    server: String,
    lend: String,
    signed_out: Mutex<bool>,
}

impl HubLender {
    pub fn new(server: &str, lend: &str) -> Self {
        Self {
            server: server.to_owned(),
            lend: lend.to_owned(),
            signed_out: Mutex::default(),
        }
    }

    fn lease(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal> {
        let mut signed_out = self
            .signed_out
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *signed_out {
            return Err(LentMcpRefusal::SignedOut);
        }
        lent_mcp_credential(&self.server, &self.lend, rejected).inspect_err(|refusal| {
            *signed_out = *refusal == LentMcpRefusal::SignedOut;
        })
    }
}

impl TokenLender for HubLender {
    fn current(&self) -> Option<LentMcpCredential> {
        self.lease(None).ok()
    }

    fn renew(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal> {
        self.lease(rejected)
    }
}
