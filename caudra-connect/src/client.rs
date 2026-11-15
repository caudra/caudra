//! The device's side: the signed API client and the tunnel.

use std::sync::Arc;

use http::{
    HeaderMap, HeaderValue, Method,
    header::{CONTENT_TYPE, SEC_WEBSOCKET_PROTOCOL},
};
use serde::de::DeserializeOwned;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, connect_async_with_config,
    tungstenite::{Error as WebSocketError, client::IntoClientRequest, handshake::client::Request},
};
use url::Url;

use crate::{
    ConnectError, Result,
    api::{
        CertificateOrder, CertificateStatus, Device, PATH_DEVICES, PATH_TUNNEL, RegisterRequest,
        certificate_path, device_path,
    },
    key::{DeviceKey, decode},
    mux::{self, Driver, Opened},
    signing::RequestParts,
    wire::{
        Auth, CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, HANDSHAKE_DEADLINE, Handshake,
        MAX_STREAMS, Ready, SUBPROTOCOL, StreamOpen, receive, send, tunnel_message,
        websocket_config,
    },
};

pub use crate::mux::TunnelStream;

const JSON: HeaderValue = HeaderValue::from_static("application/json");
/// Tunnel streams carry interactive TLS traffic, which Nagle would hold back.
const DISABLE_NAGLE: bool = true;

/// Calls the relay's signed API. The caller builds `http` with its proxy settings.
pub struct RelayClient {
    http: reqwest::Client,
    relay: Url,
    key: Arc<DeviceKey>,
}

impl RelayClient {
    pub fn new(http: reqwest::Client, relay: Url, key: Arc<DeviceKey>) -> Self {
        Self { http, relay, key }
    }

    pub async fn register(&self) -> Result<Device> {
        let body = RegisterRequest {
            public_key: self.key.public_key(),
        };
        self.json(Method::POST, PATH_DEVICES, serde_json::to_vec(&body)?)
            .await
    }

    pub async fn device(&self) -> Result<Device> {
        self.json(Method::GET, &device_path(&self.key.device_id()), Vec::new())
            .await
    }

    /// Revokes the device: the relay closes its tunnel and revokes its certificate.
    pub async fn forget(&self) -> Result<()> {
        self.send(
            Method::DELETE,
            &device_path(&self.key.device_id()),
            Vec::new(),
        )
        .await?;
        Ok(())
    }

    pub async fn order_certificate(&self, order: &CertificateOrder) -> Result<CertificateStatus> {
        let path = certificate_path(&self.key.device_id());
        self.json(Method::POST, &path, serde_json::to_vec(order)?)
            .await
    }

    pub async fn certificate(&self) -> Result<CertificateStatus> {
        let path = certificate_path(&self.key.device_id());
        self.json(Method::GET, &path, Vec::new()).await
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Vec<u8>,
    ) -> Result<T> {
        Ok(self.send(method, path, body).await?.json().await?)
    }

    async fn send(&self, method: Method, path: &str, body: Vec<u8>) -> Result<reqwest::Response> {
        let url = self
            .relay
            .join(path)
            .map_err(|_| ConnectError::RelayUrl("cannot carry an API path"))?;
        let path_and_query = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let parts = RequestParts {
            method: method.as_str(),
            path_and_query: &path_and_query,
            body: &body,
        };
        let mut headers = HeaderMap::new();
        parts.sign(&self.key)?.apply(&mut headers)?;
        if !body.is_empty() {
            headers.insert(CONTENT_TYPE, JSON);
        }
        let response = self
            .http
            .request(method, url)
            .headers(headers)
            .body(body)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ConnectError::Api {
                status: status.as_u16(),
                message: response.text().await.unwrap_or_default().trim().to_owned(),
            });
        }
        Ok(response)
    }
}

/// The WebSocket upgrade request for the relay's tunnel endpoint, for callers that dial the
/// connection themselves (through a proxy, say) and then call [`Tunnel::handshake`].
pub fn tunnel_request(relay: &Url) -> Result<Request> {
    let mut url = relay.clone();
    let scheme = match relay.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return Err(ConnectError::RelayUrl("must use https or http")),
    };
    url.set_scheme(scheme)
        .map_err(|()| ConnectError::RelayUrl("cannot switch to a WebSocket scheme"))?;
    url.set_path(PATH_TUNNEL);
    url.set_query(None);
    url.set_fragment(None);
    let mut request = url.as_str().into_client_request()?;
    request.headers_mut().insert(
        SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static(SUBPROTOCOL),
    );
    Ok(request)
}

/// An authenticated tunnel. Reconnecting after it closes is up to the caller.
pub struct Tunnel {
    ready: Ready,
    opened: mpsc::Receiver<Opened>,
    driver: Option<Driver>,
}

impl Tunnel {
    /// Dials the relay directly, without a proxy.
    pub async fn open(relay: &Url, key: &DeviceKey) -> Result<Self> {
        let host = relay
            .host_str()
            .ok_or(ConnectError::RelayUrl("has no host"))?
            .to_owned();
        let request = tunnel_request(relay)?;
        let (socket, _) = timeout(
            HANDSHAKE_DEADLINE,
            connect_async_with_config(request, Some(websocket_config()), DISABLE_NAGLE),
        )
        .await
        .map_err(|_| ConnectError::Timeout)?
        .map_err(|error| match error {
            WebSocketError::Http(response) => ConnectError::Api {
                status: response.status().as_u16(),
                message: String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                    .trim()
                    .to_owned(),
            },
            error => error.into(),
        })?;
        Self::handshake(socket, key, &host).await
    }

    /// Authenticates over an upgraded WebSocket to the relay named `relay_host`.
    pub async fn handshake<S>(
        mut socket: WebSocketStream<S>,
        key: &DeviceKey,
        relay_host: &str,
    ) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let ready = timeout(
            HANDSHAKE_DEADLINE,
            authenticate(&mut socket, key, relay_host),
        )
        .await
        .map_err(|_| ConnectError::Timeout)??;
        let (sender, opened) = mpsc::channel(MAX_STREAMS);
        Ok(Self {
            ready,
            opened,
            driver: Some(mux::accept_streams(socket, sender)),
        })
    }

    pub fn ready(&self) -> &Ready {
        &self.ready
    }

    /// The next client connection the relay routed here, or why the tunnel ended.
    pub async fn accept(&mut self) -> Result<(StreamOpen, TunnelStream)> {
        if let Some(opened) = self.opened.recv().await {
            return Ok(opened);
        }
        match self.driver.take() {
            Some(driver) => driver.finish().await.and(Err(ConnectError::Closed)),
            None => Err(ConnectError::Closed),
        }
    }
}

async fn authenticate<S>(
    socket: &mut WebSocketStream<S>,
    key: &DeviceKey,
    relay_host: &str,
) -> Result<Ready>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Handshake::Challenge(challenge) = receive(socket).await? else {
        return Err(ConnectError::Protocol("expected the relay's challenge"));
    };
    if challenge.relay != relay_host {
        return Err(ConnectError::Protocol("challenge names another relay"));
    }
    if decode::<CHALLENGE_NONCE_BYTES>(&challenge.nonce).is_none() {
        return Err(ConnectError::Protocol("challenge nonce is malformed"));
    }
    let message = tunnel_message(&challenge.relay, &challenge.nonce);
    let auth = Auth {
        v: CONNECT_WIRE_VERSION,
        device: key.device_id(),
        signature: key.sign(message.as_bytes()),
    };
    send(socket, &Handshake::Auth(auth)).await?;
    match receive(socket).await? {
        Handshake::Ready(ready) => Ok(ready),
        Handshake::Refused(refused) => Err(ConnectError::Refused {
            code: refused.code,
            reason: refused.reason,
        }),
        _ => Err(ConnectError::Protocol("expected ready or refused")),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    use super::*;
    use crate::{
        key::{random_token, tests::golden_key},
        relay_side::{self, RelayTunnel},
        signing::{SignedHeaders, Verifier},
        testing::{TEST_RELAY_HOST, memory_sockets, memory_tunnel},
        wire::{Challenge, RefuseCode, SILENCE_TIMEOUT},
    };

    const NAME: &str = "quiet-otter-7f3k";
    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const CLIENT_BYTES: &[u8] = b"\x16\x03\x01 client hello";
    const SERVER_BYTES: &[u8] = b"\x16\x03\x03 server hello";
    const REVOKED_REASON: &str = "device was revoked";
    const CONFLICT: &str = "device already registered";

    fn ready() -> Ready {
        Ready::new(NAME.into(), HOST.into())
    }

    fn header() -> StreamOpen {
        StreamOpen::new(
            SocketAddr::from((Ipv4Addr::new(198, 51, 100, 4), 40_000)),
            HOST.into(),
        )
    }

    async fn round_trip(tunnel: &mut Tunnel, relay: &RelayTunnel) {
        let mut outbound = relay.open(&header()).await.unwrap();
        outbound.write_all(CLIENT_BYTES).await.unwrap();
        let (open, mut inbound) = tunnel.accept().await.unwrap();
        assert_eq!(open, header());
        let mut received = vec![0; CLIENT_BYTES.len()];
        inbound.read_exact(&mut received).await.unwrap();
        assert_eq!(received, CLIENT_BYTES);
        inbound.write_all(SERVER_BYTES).await.unwrap();
        let mut answer = vec![0; SERVER_BYTES.len()];
        outbound.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer, SERVER_BYTES);
    }

    #[tokio::test]
    async fn tunnel_carries_stream_header_and_bytes_both_ways() {
        let key = DeviceKey::generate().unwrap();
        let (mut tunnel, relay) = memory_tunnel(&key, ready()).await.unwrap();
        assert_eq!(tunnel.ready(), &ready());
        round_trip(&mut tunnel, &relay).await;
        round_trip(&mut tunnel, &relay).await;
    }

    #[tokio::test]
    async fn relay_refuses_device_signing_with_another_key() {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let registered = DeviceKey::generate().unwrap().public_key();
        let relay = async move {
            relay_side::accept(relay, TEST_RELAY_HOST)
                .await?
                .admit(&registered, ready())
                .await
        };
        let (device, relay) = tokio::join!(Tunnel::handshake(device, &key, TEST_RELAY_HOST), relay);
        assert!(matches!(
            device,
            Err(ConnectError::Refused {
                code: RefuseCode::Unauthorized,
                ..
            })
        ));
        assert!(matches!(relay, Err(ConnectError::Signature)));
    }

    #[tokio::test]
    async fn relay_refusal_reaches_the_device() {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let device_id = key.device_id();
        let relay = async move {
            let pending = relay_side::accept(relay, TEST_RELAY_HOST).await?;
            assert_eq!(pending.device(), device_id);
            pending.refuse(RefuseCode::Revoked, REVOKED_REASON).await
        };
        let (device, _) = tokio::join!(Tunnel::handshake(device, &key, TEST_RELAY_HOST), relay);
        match device {
            Err(ConnectError::Refused { code, reason }) => {
                assert_eq!(code, RefuseCode::Revoked);
                assert_eq!(reason, REVOKED_REASON);
            }
            _ => panic!("expected a refusal"),
        }
    }

    #[tokio::test]
    async fn device_refuses_challenge_for_another_relay() {
        let (device, relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let relay = relay_side::accept(relay, "relay.elsewhere.example");
        let (device, relay) = tokio::join!(Tunnel::handshake(device, &key, TEST_RELAY_HOST), relay);
        assert!(matches!(device, Err(ConnectError::Protocol(_))));
        assert!(relay.is_err());
    }

    #[tokio::test]
    async fn relay_caps_concurrent_streams_per_device() {
        let key = DeviceKey::generate().unwrap();
        let (mut tunnel, relay) = memory_tunnel(&key, ready()).await.unwrap();
        let mut streams = Vec::with_capacity(MAX_STREAMS);
        for _ in 0..MAX_STREAMS {
            streams.push(relay.open(&header()).await.unwrap());
        }
        assert!(matches!(
            relay.open(&header()).await,
            Err(ConnectError::Overloaded)
        ));
        streams.clear();
        for _ in 0..MAX_STREAMS {
            tunnel.accept().await.unwrap();
        }
        round_trip(&mut tunnel, &relay).await;
    }

    #[tokio::test(start_paused = true)]
    async fn keepalive_holds_an_idle_tunnel_open() {
        let key = DeviceKey::generate().unwrap();
        let (mut tunnel, relay) = memory_tunnel(&key, ready()).await.unwrap();
        tokio::time::sleep(SILENCE_TIMEOUT * 3).await;
        round_trip(&mut tunnel, &relay).await;
    }

    #[tokio::test(start_paused = true)]
    async fn tunnel_ends_when_the_relay_goes_silent() {
        let (device, mut relay) = memory_sockets().await;
        let key = DeviceKey::generate().unwrap();
        let silent_relay = async {
            let challenge = Challenge {
                v: CONNECT_WIRE_VERSION,
                nonce: random_token::<CHALLENGE_NONCE_BYTES>()?,
                relay: TEST_RELAY_HOST.into(),
            };
            send(&mut relay, &Handshake::Challenge(challenge)).await?;
            receive(&mut relay).await?;
            send(&mut relay, &Handshake::Ready(ready())).await
        };
        let (tunnel, admitted) = tokio::join!(
            Tunnel::handshake(device, &key, TEST_RELAY_HOST),
            silent_relay
        );
        admitted.unwrap();
        let started = tokio::time::Instant::now();
        assert!(matches!(
            tunnel.unwrap().accept().await,
            Err(ConnectError::Mux(_))
        ));
        assert!(started.elapsed() >= SILENCE_TIMEOUT);
        drop(relay);
    }

    #[tokio::test]
    async fn relay_client_signs_requests_the_verifier_accepts() {
        let server = MockServer::start().await;
        let device = Device {
            id: golden_key().device_id(),
            name: NAME.into(),
            host: HOST.into(),
        };
        Mock::given(method("POST"))
            .and(path(PATH_DEVICES))
            .respond_with(ResponseTemplate::new(200).set_body_json(&device))
            .mount(&server)
            .await;
        let key = Arc::new(golden_key());
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            key.clone(),
        );
        assert_eq!(client.register().await.unwrap(), device);
        let requests = server.received_requests().await.unwrap();
        let request = &requests[0];
        let body: RegisterRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.public_key, key.public_key());
        let parts = RequestParts {
            method: request.method.as_str(),
            path_and_query: request.url.path(),
            body: &request.body,
        };
        let headers = SignedHeaders::from_headers(&request.headers).unwrap();
        assert_eq!(
            Verifier::new().verify(&key.public_key(), &parts, &headers),
            Ok(())
        );
    }

    #[test_case(409, CONFLICT ; "conflict")]
    #[test_case(429, "" ; "empty_body")]
    #[tokio::test]
    async fn relay_client_reports_api_errors(status: u16, message: &str) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status).set_body_string(message))
            .mount(&server)
            .await;
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            Arc::new(golden_key()),
        );
        match client.certificate().await {
            Err(ConnectError::Api {
                status: answered,
                message: said,
            }) => {
                assert_eq!(answered, status);
                assert_eq!(said, message);
            }
            other => panic!("expected an API error, got {other:?}"),
        }
    }

    #[test_case("https://relay.caudra.net", "wss://relay.caudra.net/v1/tunnel" ; "https")]
    #[test_case("http://127.0.0.1:8080/ignored?q=1", "ws://127.0.0.1:8080/v1/tunnel" ; "http_with_path")]
    fn tunnel_request_targets_the_tunnel_endpoint(relay: &str, expected: &str) {
        let request = tunnel_request(&Url::parse(relay).unwrap()).unwrap();
        assert_eq!(request.uri().to_string(), expected);
        assert_eq!(
            request.headers().get(SEC_WEBSOCKET_PROTOCOL).unwrap(),
            SUBPROTOCOL
        );
    }

    #[test]
    fn tunnel_request_rejects_other_schemes() {
        assert!(matches!(
            tunnel_request(&Url::parse("ftp://relay.caudra.net").unwrap()),
            Err(ConnectError::RelayUrl(_))
        ));
    }
}
