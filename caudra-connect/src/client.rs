//! The device's side: the signed API client and the tunnel.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use http::{
    HeaderMap, HeaderValue, Method, StatusCode,
    header::{CONTENT_TYPE, SEC_WEBSOCKET_PROTOCOL},
};
use serde::de::DeserializeOwned;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    task::spawn_blocking,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{client::IntoClientRequest, handshake::client::Request},
};
use url::Url;

use crate::{
    ConnectError, Result,
    api::{
        CertificateOrder, CertificateStatus, Device, ErrorCode, LabelRequest, PATH_DEVICES,
        PATH_REGISTER_CHALLENGE, PATH_TUNNEL, RegisterRequest, RegistrationChallenge,
        RegistrationWork, certificate_path, device_path, label_path,
    },
    key::{DeviceKey, decode},
    label::LabelHash,
    mux::{self, Driver, Opened},
    signing::RequestParts,
    wire::{
        Auth, CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, HANDSHAKE_DEADLINE, Handshake,
        MAX_STREAMS, Ready, SUBPROTOCOL, StreamOpen, receive, send, tunnel_message,
    },
    work::{self, MAX_NONCE_CHARS, MAX_WORK_BITS},
};

pub use crate::mux::TunnelStream;

const JSON: HeaderValue = HeaderValue::from_static("application/json");
/// Challenges a registration solves at most: the first, and one more for a nonce that expired
/// or was refused while solving.
const WORK_ATTEMPTS: usize = 2;
/// What a relay without the label route answers its path, with no error body of its own.
const NO_ROUTE: [u16; 2] = [
    StatusCode::NOT_FOUND.as_u16(),
    StatusCode::METHOD_NOT_ALLOWED.as_u16(),
];

#[derive(Default)]
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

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

    /// Registers the key with `label_hash`, or answers the device a known key already has,
    /// which then takes `label_hash`. A new key needs proof of work: the relay asks for it, and
    /// this solves a challenge off the runtime and sends again, once more if the nonce expired
    /// meanwhile. Dropping the future stops the solver.
    pub async fn register(&self, label_hash: &LabelHash) -> Result<Device> {
        let mut work = None;
        for _ in 0..WORK_ATTEMPTS {
            match self
                .register_with(work.take(), Some(label_hash.clone()))
                .await
            {
                Err(ConnectError::Api {
                    code: ErrorCode::WorkRequired | ErrorCode::InvalidWork,
                    ..
                }) => work = Some(self.solve(self.challenge().await?).await?),
                answer => return answer,
            }
        }
        self.register_with(work, Some(label_hash.clone())).await
    }

    /// Answers the device a known key already has without solving proof of work. A relay that
    /// asks for work or a label knows the key in no location. Bans, closed locations and quotas
    /// also answer keys of another location, so they prove nothing.
    pub async fn known_device(&self) -> Result<Device> {
        self.register_with(None, None).await
    }

    pub async fn challenge(&self) -> Result<RegistrationChallenge> {
        self.json(Method::POST, PATH_REGISTER_CHALLENGE, Vec::new())
            .await
    }

    async fn register_with(
        &self,
        work: Option<RegistrationWork>,
        label_hash: Option<LabelHash>,
    ) -> Result<Device> {
        let body = RegisterRequest {
            public_key: self.key.public_key(),
            work,
            label_hash,
        };
        self.json(Method::POST, PATH_DEVICES, serde_json::to_vec(&body)?)
            .await
    }

    async fn solve(&self, challenge: RegistrationChallenge) -> Result<RegistrationWork> {
        if challenge.bits > MAX_WORK_BITS {
            return Err(ConnectError::TooMuchWork(challenge.bits));
        }
        if challenge.nonce.len() > MAX_NONCE_CHARS {
            return Err(ConnectError::Protocol("challenge nonce is too long"));
        }
        let cancel = CancelOnDrop::default();
        let flag = Arc::clone(&cancel.0);
        let public_key = self.key.public_key();
        let nonce = challenge.nonce.clone();
        let counter =
            spawn_blocking(move || work::solve(&nonce, &public_key, challenge.bits, &flag))
                .await
                .map_err(|_| ConnectError::Protocol("proof of work solver stopped"))?
                .ok_or(ConnectError::Protocol("proof of work found no counter"))?;
        Ok(RegistrationWork {
            nonce: challenge.nonce,
            counter,
        })
    }

    pub async fn device(&self) -> Result<Device> {
        self.json(Method::GET, &device_path(&self.key.device_id()), Vec::new())
            .await
    }

    /// Sets or replaces the hash of the label the device answers at. A relay that has no such
    /// route predates labels and answers [`ConnectError::RelayTooOld`].
    pub async fn set_label(&self, label_hash: &LabelHash) -> Result<()> {
        let body = LabelRequest {
            label_hash: label_hash.clone(),
        };
        match self
            .send(
                Method::PUT,
                &label_path(&self.key.device_id()),
                serde_json::to_vec(&body)?,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(ConnectError::Api {
                status,
                code: ErrorCode::Other,
                ..
            }) if NO_ROUTE.contains(&status) => Err(ConnectError::RelayTooOld),
            Err(error) => Err(error),
        }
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
            let body = response.bytes().await.unwrap_or_default();
            return Err(ConnectError::api(status.as_u16(), &body));
        }
        Ok(response)
    }
}

/// The WebSocket upgrade request for the relay's tunnel endpoint. Callers dial the connection
/// themselves, with TLS that names its crypto provider, and then call [`Tunnel::handshake`].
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
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::Arc,
    };

    use http::{StatusCode, header::SEC_WEBSOCKET_PROTOCOL};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };

    use super::{RelayClient, Tunnel, tunnel_request};
    use crate::{
        ConnectError,
        api::{
            Device, ErrorBody, ErrorCode, LabelRequest, PATH_DEVICES, PATH_REGISTER_CHALLENGE,
            RegisterRequest, RegistrationChallenge, label_path,
        },
        key::{DeviceKey, random_token, tests::golden_key},
        label::Label,
        relay_side::{self, MAX_RELAY_STREAMS, RelayTunnel},
        signing::{RequestParts, SignedHeaders, Verifier},
        testing::{TEST_RELAY_HOST, memory_sockets, memory_tunnel},
        wire::{
            CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, Challenge, Handshake, Ready, RefuseCode,
            SILENCE_TIMEOUT, SUBPROTOCOL, StreamOpen, receive, send,
        },
        work,
    };

    const NAME: &str = "quiet-otter-7f3k";
    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const WORK_BITS: u8 = 8;
    const NO_CONTENT: u16 = 204;
    const WORK_NONCE: &str = "c2VhbGVkLW5vbmNl";
    const WORK_REQUIRED_BODY: &str = r#"{"code":"work_required","message":"solve a challenge"}"#;
    const CLIENT_BYTES: &[u8] = b"\x16\x03\x01 client hello";
    const SERVER_BYTES: &[u8] = b"\x16\x03\x03 server hello";
    const REVOKED_REASON: &str = "device was revoked";
    const ORDER_PENDING: &str = "a certificate order is already pending";
    const ORDER_PENDING_BODY: &str =
        r#"{"code":"order_pending","message":"a certificate order is already pending"}"#;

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
        let mut streams = Vec::with_capacity(MAX_RELAY_STREAMS);
        for _ in 0..MAX_RELAY_STREAMS {
            streams.push(relay.open(&header()).await.unwrap());
        }
        assert!(matches!(
            relay.open(&header()).await,
            Err(ConnectError::Overloaded)
        ));
        streams.clear();
        for _ in 0..MAX_RELAY_STREAMS {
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
            label_set: true,
            client_networks_capped_until: None,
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
        let label = Label::generate().unwrap();
        assert_eq!(client.register(&label.hash()).await.unwrap(), device);
        let requests = server.received_requests().await.unwrap();
        let request = &requests[0];
        let body: RegisterRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.public_key, key.public_key());
        assert_eq!(body.label_hash, Some(label.hash()));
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

    #[tokio::test]
    async fn set_label_puts_the_hash_in_a_signed_request() {
        let server = MockServer::start().await;
        let key = Arc::new(golden_key());
        Mock::given(method("PUT"))
            .and(path(label_path(&key.device_id())))
            .respond_with(ResponseTemplate::new(NO_CONTENT))
            .mount(&server)
            .await;
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            key.clone(),
        );
        let label = Label::generate().unwrap();
        client.set_label(&label.hash()).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let request = &requests[0];
        let body: LabelRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.label_hash, label.hash());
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

    #[test_case(ResponseTemplate::new(StatusCode::NOT_FOUND.as_u16()), true ; "no_route")]
    #[test_case(ResponseTemplate::new(StatusCode::METHOD_NOT_ALLOWED.as_u16()), true ; "no_method")]
    #[test_case(
        ResponseTemplate::new(StatusCode::NOT_FOUND.as_u16()).set_body_json(ErrorBody {
            code: ErrorCode::UnknownDevice,
            message: String::new(),
            reason: None,
            contact: None,
        }),
        false ;
        "unknown_device"
    )]
    #[tokio::test]
    async fn a_relay_without_the_label_route_is_too_old(answer: ResponseTemplate, too_old: bool) {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .respond_with(answer)
            .mount(&server)
            .await;
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            Arc::new(golden_key()),
        );

        let answered = client.set_label(&Label::generate().unwrap().hash()).await;

        assert_eq!(
            matches!(answered, Err(ConnectError::RelayTooOld)),
            too_old,
            "{answered:?}"
        );
        assert!(answered.is_err());
    }

    #[tokio::test]
    async fn new_key_registers_with_solved_work() {
        let server = MockServer::start().await;
        let key = Arc::new(DeviceKey::generate().unwrap());
        let device = Device {
            id: key.device_id(),
            name: NAME.into(),
            host: HOST.into(),
            label_set: true,
            client_networks_capped_until: None,
        };
        Mock::given(method("POST"))
            .and(path(PATH_DEVICES))
            .and(body_string_contains(WORK_NONCE))
            .respond_with(ResponseTemplate::new(200).set_body_json(&device))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(PATH_DEVICES))
            .respond_with(ResponseTemplate::new(400).set_body_string(WORK_REQUIRED_BODY))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(PATH_REGISTER_CHALLENGE))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(RegistrationChallenge {
                    nonce: WORK_NONCE.into(),
                    bits: WORK_BITS,
                    expires: u64::MAX,
                }),
            )
            .mount(&server)
            .await;
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            key.clone(),
        );
        let label = Label::generate().unwrap();
        assert_eq!(client.register(&label.hash()).await.unwrap(), device);
        let requests = server.received_requests().await.unwrap();
        let sent: RegisterRequest = serde_json::from_slice(&requests.last().unwrap().body).unwrap();
        let work = sent.work.unwrap();
        assert!(work::verify(
            &work.nonce,
            &key.public_key(),
            work.counter,
            WORK_BITS
        ));
    }

    #[tokio::test]
    async fn excessive_work_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(PATH_DEVICES))
            .respond_with(ResponseTemplate::new(400).set_body_string(WORK_REQUIRED_BODY))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(PATH_REGISTER_CHALLENGE))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(RegistrationChallenge {
                    nonce: WORK_NONCE.into(),
                    bits: work::MAX_WORK_BITS + 1,
                    expires: u64::MAX,
                }),
            )
            .mount(&server)
            .await;
        let client = RelayClient::new(
            reqwest::Client::new(),
            Url::parse(&server.uri()).unwrap(),
            Arc::new(DeviceKey::generate().unwrap()),
        );
        assert!(matches!(
            client.register(&Label::generate().unwrap().hash()).await,
            Err(ConnectError::TooMuchWork(bits)) if bits == work::MAX_WORK_BITS + 1
        ));
    }

    #[test_case(409, ORDER_PENDING_BODY, ErrorCode::OrderPending, ORDER_PENDING ; "error_body")]
    #[test_case(429, "", ErrorCode::Other, "" ; "empty_body")]
    #[tokio::test]
    async fn relay_client_reports_api_errors(
        status: u16,
        body: &str,
        code: ErrorCode,
        message: &str,
    ) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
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
                code: read,
                message: said,
            }) => assert_eq!((answered, read, said.as_str()), (status, code, message)),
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
