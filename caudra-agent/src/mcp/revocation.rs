//! A server the managing hub lends runs only while the hub lends it, as the
//! same definition in the same tenure. [`Revocation`] ends every request
//! through its transport once the hub takes it back: one not yet sent is
//! refused, and one in flight, with its retries, is dropped.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use caudra_providers::provider_accounts::hub::LentMcpAuth;
use event_listener::Event;
use futures_lite::future;
use serde_json::Value;

use super::call::CallScope;
use super::era::ProtocolEra;
use super::error::McpError;
use super::inbound::Inbound;
use super::protocol::ServerCapabilities;
use super::transport::{BoxFuture, McpTransport};

#[derive(Default)]
struct Revoked {
    revoked: AtomicBool,
    event: Event,
}

/// The lend of one server: its definition and the tenure the hub lent it
/// in, as `binding` names them, how it signs in, the hub's mark of a URL
/// it hides, and whether the hub took it back.
#[derive(Clone)]
pub struct Revocation {
    binding: Arc<str>,
    auth: LentMcpAuth,
    url_mark: Option<Arc<str>>,
    state: Arc<Revoked>,
}

impl Revocation {
    pub fn new(binding: &str, auth: LentMcpAuth, url_mark: Option<&str>) -> Self {
        Self {
            binding: Arc::from(binding),
            auth,
            url_mark: url_mark.map(Arc::from),
            state: Arc::default(),
        }
    }

    pub fn binding(&self) -> &str {
        &self.binding
    }

    pub fn auth(&self) -> LentMcpAuth {
        self.auth
    }

    /// Whether the hub read the server's URL from a variable or a file, so
    /// this process never shows or logs it.
    pub fn hides_url(&self) -> bool {
        self.url_mark.is_some()
    }

    /// The hub's mark of the URL it hides, which stands in for it wherever
    /// this process would bind to it.
    pub fn url_mark(&self) -> Option<&str> {
        self.url_mark.as_deref()
    }

    /// Takes the lend back: every request through a transport it guards
    /// fails from now on.
    pub fn revoke(&self) {
        self.state.revoked.store(true, Ordering::SeqCst);
        self.state.event.notify(usize::MAX);
    }

    pub fn is_revoked(&self) -> bool {
        self.state.revoked.load(Ordering::SeqCst)
    }

    async fn revoked(&self) {
        loop {
            if self.is_revoked() {
                return;
            }
            let listener = self.state.event.listen();
            if self.is_revoked() {
                return;
            }
            listener.await;
        }
    }

    /// Runs `request` until it ends or the lend is taken back, whichever
    /// comes first, and refuses it when that already happened.
    pub(super) async fn guard<T>(
        &self,
        server: &str,
        request: impl Future<Output = Result<T, McpError>>,
    ) -> Result<T, McpError> {
        let withdrawn = || McpError::Withdrawn {
            server: server.into(),
        };
        if self.is_revoked() {
            return Err(withdrawn());
        }
        future::or(request, async {
            self.revoked().await;
            Err(withdrawn())
        })
        .await
    }
}

impl fmt::Debug for Revocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Revocation")
            .field("revoked", &self.is_revoked())
            .finish_non_exhaustive()
    }
}

/// A lent server's transport, which sends nothing once its lend is taken
/// back.
pub(super) struct Revocable {
    inner: Arc<dyn McpTransport>,
    revocation: Revocation,
}

impl Revocable {
    pub(super) fn new(inner: Arc<dyn McpTransport>, revocation: Revocation) -> Self {
        Self { inner, revocation }
    }
}

impl McpTransport for Revocable {
    fn send_request<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
        scope: &'a CallScope,
    ) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(self.revocation.guard(
            self.inner.server_name(),
            self.inner.send_request(method, params, scope),
        ))
    }

    fn send_notification<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<(), McpError>> {
        Box::pin(self.revocation.guard(
            self.inner.server_name(),
            self.inner.send_notification(method, params),
        ))
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        self.inner.shutdown()
    }

    fn server_name(&self) -> &Arc<str> {
        self.inner.server_name()
    }

    fn transport_kind(&self) -> &'static str {
        self.inner.transport_kind()
    }

    fn child_pids(&self) -> Vec<u32> {
        self.inner.child_pids()
    }

    fn inbound(&self) -> Option<&Inbound> {
        self.inner.inbound()
    }

    fn era(&self) -> ProtocolEra {
        self.inner.era()
    }

    fn listen(&self, capabilities: &ServerCapabilities) {
        if !self.revocation.is_revoked() {
            self.inner.listen(capabilities);
        }
    }
}
