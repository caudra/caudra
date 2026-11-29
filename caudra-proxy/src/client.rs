//! Caudra's own reqwest clients: TLS on rustls with AWS-LC, which negotiates the post-quantum
//! X25519MLKEM768 key exchange that ring lacks, the proxy route set explicitly, no
//! redirects, and Caudra's User-Agent. reqwest needs a Tokio runtime while the agent runs on smol,
//! so every reqwest future and stream is polled through [`on_runtime`], which enters a runtime of
//! its own for each poll and for the drop. A response must be read inside the same wrapped future
//! or stream: polling or dropping its body outside one can panic.

use std::error::Error as StdError;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use futures_lite::Stream;
use futures_lite::io::AsyncRead;
use futures_util::{StreamExt, TryStreamExt};
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, NoProxy, Proxy, Response as ReqwestResponse};
use thiserror::Error;
use tokio::runtime::{Builder, Runtime};
use url::{Host, Url};

use crate::{ProxyRoute, user_agent};

mod exchange;

pub use exchange::{
    Body, HttpClient, RequestTimeoutExt, Response, TransportError, TransportErrorKind,
};

const RUNTIME_THREAD_NAME: &str = "caudra-http";
/// Requests spend their time waiting on the network, so two workers serve the whole process.
const RUNTIME_WORKERS: usize = 2;
/// reqwest reads an override's port 0 as "the URL's port, else the scheme's".
const URL_PORT: u16 = 0;
const SOURCE_SEPARATOR: &str = ": ";

static RUNTIME: LazyLock<io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name(RUNTIME_THREAD_NAME)
        .enable_all()
        .build()
});

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("the HTTP runtime did not start: {0}")]
    Runtime(String),
    #[error("the proxy URL is not usable")]
    Proxy,
    #[error("{0} resolved to no address to connect to")]
    NoAddress(String),
}

/// A reqwest future or stream polled inside Caudra's HTTP runtime.
pub struct OnRuntime<T> {
    inner: Option<Pin<Box<T>>>,
}

/// A client builder that dials through `route` only, follows no redirect, and sends Caudra's
/// User-Agent unless a request sets its own.
pub fn builder(route: &ProxyRoute) -> Result<ClientBuilder, ClientError> {
    route.configure(
        Client::builder()
            .redirect(Policy::none())
            .user_agent(user_agent()),
    )
}

/// Connects `url`'s host name only to `addresses`, which the caller already vetted, so a second
/// lookup cannot rebind it. An IP literal needs no pin. An empty list is refused: reqwest would
/// hand the name back to the system resolver.
pub fn pin(
    builder: ClientBuilder,
    url: &Url,
    addresses: &[IpAddr],
) -> Result<ClientBuilder, ClientError> {
    let Some(Host::Domain(host)) = url.host() else {
        return Ok(builder);
    };
    if addresses.is_empty() {
        return Err(ClientError::NoAddress(host.to_owned()));
    }
    let sockets: Vec<SocketAddr> = addresses
        .iter()
        .map(|address| SocketAddr::new(*address, URL_PORT))
        .collect();
    Ok(builder.resolve_to_addrs(host, &sockets))
}

pub fn on_runtime<T>(inner: T) -> OnRuntime<T> {
    OnRuntime {
        inner: Some(Box::pin(inner)),
    }
}

/// A streaming response reader usable on smol or through `futures_lite::io::BlockOn`.
pub fn response_reader(response: ReqwestResponse) -> impl AsyncRead + Unpin + Send {
    on_runtime(response.bytes_stream())
        .map(|item| {
            item.map_err(io::Error::other)?
                .map_err(|error| io::Error::other(describe(error)))
        })
        .into_async_read()
}

/// Runs `future` to completion on the calling thread, for callers outside any async runtime.
pub fn block_on<F: Future>(future: F) -> Result<F::Output, ClientError> {
    futures_lite::future::block_on(on_runtime(future))
}

/// The error and its causes without the request URL, whose path or query can carry a credential.
pub fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(SOURCE_SEPARATOR);
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

fn runtime() -> Result<&'static Runtime, ClientError> {
    RUNTIME
        .as_ref()
        .map_err(|error| ClientError::Runtime(error.to_string()))
}

impl ProxyRoute {
    /// `no_proxy` first: it also turns off reqwest's own reading of the environment, so the
    /// route is the only proxy the client can reach.
    pub fn configure(&self, builder: ClientBuilder) -> Result<ClientBuilder, ClientError> {
        let builder = builder.no_proxy();
        let Some(proxy) = &self.proxy else {
            return Ok(builder);
        };
        let proxy = Proxy::all(proxy.to_string())
            .map_err(|_| ClientError::Proxy)?
            .no_proxy(NoProxy::from_string(&self.bypass.join(",")));
        Ok(builder.proxy(proxy))
    }
}

impl<F: Future> Future for OnRuntime<F> {
    type Output = Result<F::Output, ClientError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let runtime = match runtime() {
            Ok(runtime) => runtime,
            Err(error) => return Poll::Ready(Err(error)),
        };
        let _entered = runtime.enter();
        match self.inner.as_mut() {
            Some(inner) => inner.as_mut().poll(context).map(Ok),
            None => Poll::Pending,
        }
    }
}

impl<S: Stream> Stream for OnRuntime<S> {
    type Item = Result<S::Item, ClientError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let runtime = match runtime() {
            Ok(runtime) => runtime,
            Err(error) => return Poll::Ready(Some(Err(error))),
        };
        let _entered = runtime.enter();
        match self.inner.as_mut() {
            Some(inner) => inner.as_mut().poll_next(context).map(|item| item.map(Ok)),
            None => Poll::Ready(None),
        }
    }
}

/// Dropping a response can hand its connection back to the pool, which spawns on Tokio.
impl<T> Drop for OnRuntime<T> {
    fn drop(&mut self) {
        let inner = self.inner.take();
        if let Ok(runtime) = runtime() {
            let _entered = runtime.enter();
            drop(inner);
        }
    }
}
