use std::sync::{Arc, Mutex, PoisonError};

use caudra_providers::provider_accounts::hub::{
    LentMcpAuth, LentMcpCredential, LentMcpRefusal, lent_mcp_credential,
};
use caudra_storage::StateDir;

use super::revocation::Revocation;

const NO_SIGN_IN: &str = "the hub lends this server without a sign-in";

/// Credentials someone else signs in for and renews, such as a hub lending
/// its sign-in or its headers to a node. The transport asks before every
/// request it sends, so it never sends what the lend no longer holds.
pub trait TokenLender: Send + Sync {
    /// What to sign in with now, `None` for a server lent without a
    /// sign-in, or why nothing may be sent. `rejected` is what the server
    /// just answered 401 to, which is not lent again. It may block, so the
    /// transport calls it off the async runtime.
    fn lend(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<Option<LentMcpCredential>, LentMcpRefusal>;
}

/// Where an HTTP server's credentials come from.
#[derive(Clone)]
pub enum AuthSource {
    /// The tokens `caudra mcp auth` stored in this state directory, renewed
    /// with their refresh token. A configured `Authorization` header wins.
    Stored(StateDir),
    /// Only what the lender gives, for as long as `revocation` holds: no
    /// token file is read, a configured `Authorization` header refuses the
    /// server, and nothing is sent once the lend is taken back.
    Lent(Arc<dyn TokenLender>, Revocation),
}

impl AuthSource {
    /// The lender of the server the hub lends under `revocation`.
    pub fn lent(server: &str, revocation: &Revocation) -> Self {
        let lender: Arc<dyn TokenLender> = match revocation.auth() {
            LentMcpAuth::None => Arc::new(NoSignIn),
            LentMcpAuth::Headers | LentMcpAuth::OAuth => {
                Arc::new(HubLender::new(server, revocation.binding()))
            }
        };
        Self::Lent(lender, revocation.clone())
    }
}

/// The lender of a server the hub lends without a sign-in: it sends no
/// credential, and a 401 leaves the server refused.
pub struct NoSignIn;

impl TokenLender for NoSignIn {
    fn lend(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<Option<LentMcpCredential>, LentMcpRefusal> {
        match rejected {
            Some(_) => Err(LentMcpRefusal::Refused(NO_SIGN_IN.into())),
            None => Ok(None),
        }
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
}

impl TokenLender for HubLender {
    fn lend(
        &self,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<Option<LentMcpCredential>, LentMcpRefusal> {
        let mut signed_out = self
            .signed_out
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *signed_out {
            return Err(LentMcpRefusal::SignedOut);
        }
        lent_mcp_credential(&self.server, &self.lend, rejected)
            .map(Some)
            .inspect_err(|refusal| {
                *signed_out = *refusal == LentMcpRefusal::SignedOut;
            })
    }
}
