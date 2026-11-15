//! The issuer's listener: mutual TLS that admits only the relay its pin names, in front of the
//! device authority.

use std::{future::Future, net::SocketAddr, pin::pin, sync::Arc, time::Duration};

use axum::{Router, middleware, routing::get};
use caudra_connect::api::PATH_HEALTH;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, info, warn};

use crate::{
    api::log_request,
    authority::Authority,
    identity::{CertPin, Identity, IdentityError},
};

const TLS_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
const HEADER_READ_DEADLINE: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const PATH_METRICS: &str = "/metrics";
const HEALTHY: &str = "ok";

pub struct IssuerServer {
    authority: Arc<Authority>,
    acceptor: TlsAcceptor,
    router: Router,
    drain: Duration,
}

impl IssuerServer {
    /// Serves `authority` as `identity` to the one relay `relay` pins. A shutdown waits up to
    /// `drain` for requests and orders in flight.
    pub fn new(
        authority: Arc<Authority>,
        identity: &Identity,
        relay: CertPin,
        drain: Duration,
    ) -> Result<Self, IdentityError> {
        if relay.is_unset() {
            warn!(
                "the relay pin is all zeros, so the issuer refuses every connection until it is set"
            );
        }
        let acceptor = TlsAcceptor::from(Arc::new(identity.server_config(relay)?));
        let router = authority
            .router()
            .route_layer(middleware::from_fn(log_request));
        Ok(Self {
            authority,
            acceptor,
            router,
            drain,
        })
    }

    /// `/metrics`, and `/healthz`, which answer as soon as they listen.
    pub fn metrics_router(&self) -> Router {
        let authority = Arc::clone(&self.authority);
        Router::new()
            .route(
                PATH_METRICS,
                get(move || async move { authority.render_metrics() }),
            )
            .route(PATH_HEALTH, get(|| async { HEALTHY }))
    }

    /// Serves until `shutdown` resolves, then stops accepting and waits for open requests and
    /// orders in flight, up to the drain.
    pub async fn serve(self, listener: TcpListener, shutdown: impl Future<Output = ()>) {
        let mut shutdown = pin!(shutdown);
        let draining = CancellationToken::new();
        let connections = TaskTracker::new();
        loop {
            let accepted = tokio::select! {
                () = shutdown.as_mut() => break,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    connections.spawn(connection(
                        self.acceptor.clone(),
                        self.router.clone(),
                        stream,
                        peer,
                        draining.clone(),
                    ));
                }
                Err(error) => {
                    warn!(%error, "accepting a connection failed");
                    sleep(ACCEPT_BACKOFF).await;
                }
            }
        }
        drop(listener);
        info!(drain_secs = self.drain.as_secs(), "draining");
        draining.cancel();
        connections.close();
        let drained = async {
            connections.wait().await;
            self.authority.drain().await;
        };
        if timeout(self.drain, drained).await.is_err() {
            warn!("drain deadline passed, stopping with requests still open");
        }
        info!("stopped");
    }
}

async fn connection(
    acceptor: TlsAcceptor,
    router: Router,
    stream: TcpStream,
    peer: SocketAddr,
    draining: CancellationToken,
) {
    let tls = match timeout(TLS_HANDSHAKE_DEADLINE, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(error)) => {
            warn!(peer = %peer.ip(), %error, "refused a connection that did not prove the pinned relay");
            return;
        }
        Err(_) => {
            warn!(peer = %peer.ip(), "a connection did not finish its TLS handshake in time");
            return;
        }
    };
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_DEADLINE)
            .serve_connection(TokioIo::new(tls), TowerToHyperService::new(router))
    );
    let served = tokio::select! {
        served = connection.as_mut() => served,
        () = draining.cancelled() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = served {
        debug!(peer = %peer.ip(), %error, "relay connection ended");
    }
}
