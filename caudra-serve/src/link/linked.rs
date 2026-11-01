//! The hub's side of a node across a link: each ACP client and each HTTP
//! request on a channel of its own, a request that upgrades relayed byte for
//! byte once both ends switched.

use std::io;
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader};
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, copy, split};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use http::{HeaderValue, StatusCode};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use tokio::io::copy_bidirectional;
use tokio::sync::oneshot;
use tokio_util::compat::FuturesAsyncReadCompatExt;
use url::form_urlencoded;

use crate::auth::Auth;
use crate::lifetime::Lifetime;
use crate::node::{AcpClient, Caller, Node};

/// What starts every header only the hub sets on a request for a node, and
/// so strips from what a browser sent.
pub(crate) const HUB_HEADER_PREFIX: &str = "caudra-";
/// Who the hub admitted a request from, form-urlencoded, present only when
/// the request carried a credential.
pub(crate) const CONTROLLER_HEADER: &str = "caudra-controller";
/// Present when the request came from a page the hub served.
pub(crate) const SAME_ORIGIN_HEADER: &str = "caudra-same-origin";
pub(crate) const SAME_ORIGIN: &str = "true";
/// Who an open channel names when the request came without a credential.
pub(crate) const ANONYMOUS: &str = "anonymous";
const LINK_LOST: &str = "The link to this node was lost; try again once it is back\n";
const NODE_REFUSED: &str = "The node refused this request\n";
const NODE_FAILED: &str = "The node did not answer this request\n";

/// A link as the hub holds it, with the code the hub closed it with. The
/// node's end of a closed link just drops, so a channel that was opening as
/// it closed fails as lost; this answers why the hub closed it instead.
#[derive(Clone)]
pub(crate) struct HubLink {
    pub(crate) link: Link,
    closed_with: Arc<OnceLock<CloseCode>>,
}

impl HubLink {
    pub(crate) fn new(link: Link) -> Self {
        Self {
            link,
            closed_with: Arc::default(),
        }
    }

    pub(crate) fn close(&self, code: CloseCode) {
        let _ = self.closed_with.set(code.clone());
        self.link.close(code);
    }

    /// Why a channel that failed with `seen` ended: the code the hub closed
    /// the link with, once it did.
    fn ended(&self, seen: CloseCode) -> CloseCode {
        self.closed_with.get().cloned().unwrap_or(seen)
    }
}

/// A node that serves the hub over `link`, naming each caller by what
/// `auth` knows of them.
pub(crate) struct LinkedNode {
    link: HubLink,
    auth: Arc<Auth>,
}

impl LinkedNode {
    pub(crate) fn new(link: HubLink, auth: Arc<Auth>) -> Self {
        Self { link, auth }
    }
}

impl Node for LinkedNode {
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        let (ended, end) = oneshot::channel();
        let link = self.link.clone();
        tokio::spawn(async move {
            let AcpClient {
                input,
                mut output,
                controller,
                ..
            } = client;
            let code = match relay_acp(&link.link, controller, input, &mut output).await {
                CloseCode::Normal => CloseCode::Normal,
                seen => link.ended(seen),
            };
            let _ = ended.send(code);
            drop(output);
        });
        Some(end)
    }

    fn http(&self, mut request: Request) -> BoxFuture<'static, Response> {
        let caller = request.extensions_mut().remove::<Caller>();
        let controller = caller
            .as_ref()
            .and_then(|caller| caller.principal.as_ref())
            .map(|principal| self.auth.attribution(principal));
        attribute(&mut request, controller.as_deref(), caller.as_ref());
        let lifetime = request.extensions_mut().remove::<Lifetime>();
        let link = self.link.clone();
        async move {
            let _held = lifetime.as_ref().map(Lifetime::hold_open);
            let controller = controller.unwrap_or_else(|| ANONYMOUS.to_owned());
            match open(&link.link, ChannelKind::Http, controller).await {
                Ok(channel) => exchange(channel, request).await,
                Err(error) => refused(&link.ended(error.close_code())),
            }
        }
        .boxed()
    }
}

/// Tells the node who sent `request` and from where, in the headers only the
/// hub sets.
fn attribute(request: &mut Request, controller: Option<&str>, caller: Option<&Caller>) {
    let headers = request.headers_mut();
    if let Some(controller) = controller
        && let Ok(value) = HeaderValue::from_str(
            &form_urlencoded::byte_serialize(controller.as_bytes()).collect::<String>(),
        )
    {
        headers.insert(CONTROLLER_HEADER, value);
    }
    if caller.is_some_and(|caller| caller.same_origin) {
        headers.insert(SAME_ORIGIN_HEADER, HeaderValue::from_static(SAME_ORIGIN));
    }
}

async fn open(link: &Link, kind: ChannelKind, controller: String) -> Result<Channel, LinkError> {
    let request_id = random_id()?.to_string();
    link.open(OpenHeader::new(kind, request_id, controller))
        .await
}

/// Sends `request` over `channel` as the one request of its HTTP connection,
/// and relays the upgraded socket once the node switched protocols.
async fn exchange(channel: Channel, mut request: Request) -> Response {
    let browser = request.extensions_mut().remove::<OnUpgrade>();
    let response = match send(channel, request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, "a node did not answer a request");
            return (StatusCode::BAD_GATEWAY, NODE_FAILED).into_response();
        }
    };
    let mut response = response.map(Body::new);
    if response.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(browser) = browser
    {
        let node = hyper::upgrade::on(&mut response);
        tokio::spawn(relay_upgraded(browser, node));
    }
    response
}

async fn send(channel: Channel, request: Request) -> hyper::Result<http::Response<Incoming>> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(channel.compat())).await?;
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            tracing::debug!(%error, "a request's connection to a node ended with an error");
        }
    });
    sender.ready().await?;
    sender.send_request(request).await
}

async fn relay_upgraded(browser: OnUpgrade, node: OnUpgrade) {
    let (browser, node) = match tokio::try_join!(browser, node) {
        Ok(upgraded) => upgraded,
        Err(error) => {
            tracing::debug!(%error, "a socket to a node did not finish upgrading");
            return;
        }
    };
    if let Err(error) =
        copy_bidirectional(&mut TokioIo::new(browser), &mut TokioIo::new(node)).await
    {
        tracing::debug!(%error, "a socket to a node ended with an error");
    }
}

/// Relays one ACP client over a channel of its own until the node's side
/// ends, and answers why: [`CloseCode::Normal`] when the node ended it.
async fn relay_acp(
    link: &Link,
    controller: String,
    input: impl futures_lite::AsyncRead + Unpin,
    output: &mut (impl futures_lite::AsyncWrite + Unpin),
) -> CloseCode {
    let channel = match open(link, ChannelKind::Acp, controller).await {
        Ok(channel) => channel,
        Err(error) => return error.close_code(),
    };
    let (from_node, mut to_node) = split(channel);
    let upstream = async {
        if copy(input, &mut to_node).await.is_ok() {
            let _ = to_node.close().await;
        }
        future::pending().await
    };
    match future::or(copy(from_node, output), upstream).await {
        Ok(_) => CloseCode::Normal,
        Err(error) => close_code(&error),
    }
}

/// Why a channel's read or write failed: the link's own code when the link
/// ended, and a lost link for any other failure of the transport.
pub(crate) fn close_code(error: &io::Error) -> CloseCode {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<LinkError>())
        .map_or(CloseCode::LinkLost, LinkError::close_code)
}

/// What a request hears when no channel to its node opened, for `code`.
fn refused(code: &CloseCode) -> Response {
    match code {
        CloseCode::PolicyDenied | CloseCode::Revoked => {
            (StatusCode::FORBIDDEN, NODE_REFUSED).into_response()
        }
        _ => (StatusCode::SERVICE_UNAVAILABLE, LINK_LOST).into_response(),
    }
}
