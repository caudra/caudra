use bytes::{Buf, BufMut, Bytes, BytesMut};
use caudra_proxy::tls::crypto_provider;
use futures::{
    Sink, Stream, StreamExt,
    future::BoxFuture,
    io::{AsyncRead, AsyncWrite},
};
use rustls::{
    ClientConfig, ConfigBuilder, DigitallySignedStruct, Error as TlsError, RootCertStore,
    SignatureScheme, WantsVerifier,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, LazyLock},
    task::{Context, Poll, ready},
};
use tokio::io::{AsyncRead as TokioRead, AsyncWrite as TokioWrite};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer};
use tokio_tungstenite::{
    Connector, WebSocketStream, client_async_tls_with_config, connect_async_tls_with_config,
    tungstenite::{
        Error as WebSocketError, Message,
        protocol::{Role, WebSocketConfig},
    },
};
use tokio_util::{
    codec::{Decoder, Encoder, Framed},
    compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt},
};
use url::Url;

use crate::{
    AddressKind, CloseCode, LinkError, MAX_PENDING_OUTPUT, MAX_PLAINTEXT, MAX_RECORD,
    PIPE_CAPACITY, Result,
};

const RECORD_BACKPRESSURE: usize = 1;
/// A link carries keystrokes and their echoes, which Nagle would hold back
/// until the frame before them is acknowledged.
const DISABLE_NAGLE: bool = true;

static NATIVE_ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    Arc::new(roots)
});

pub trait Records:
    Stream<Item = Result<Bytes>> + Sink<Bytes, Error = LinkError> + Send + Unpin
{
}
impl<T: Stream<Item = Result<Bytes>> + Sink<Bytes, Error = LinkError> + Send + Unpin> Records
    for T
{
}
pub type Frames = Box<dyn Records>;

pub struct VerifiedLocalFrames(pub(crate) Frames);

pub trait Transport: Send + Sync {
    type Address: Send + Sync;
    type Incoming: Send;
    fn dial<'a>(&'a self, address: &'a Self::Address) -> BoxFuture<'a, Result<Frames>>;
    fn accept(&self, incoming: Self::Incoming) -> BoxFuture<'_, Result<Frames>>;
}

#[derive(Default)]
pub struct RecordCodec;

impl Decoder for RecordCodec {
    type Item = Bytes;
    type Error = LinkError;

    fn decode(&mut self, bytes: &mut BytesMut) -> Result<Option<Bytes>> {
        let Some(prefix) = bytes.first_chunk::<{ size_of::<u32>() }>() else {
            return Ok(None);
        };
        let length = u32::from_be_bytes(*prefix) as usize;
        validate_length(length)?;
        if bytes.len() < size_of::<u32>() + length {
            return Ok(None);
        }
        bytes.advance(size_of::<u32>());
        Ok(Some(bytes.split_to(length).freeze()))
    }
}

impl Encoder<Bytes> for RecordCodec {
    type Error = LinkError;

    fn encode(&mut self, record: Bytes, bytes: &mut BytesMut) -> Result<()> {
        validate_length(record.len())?;
        bytes.put_u32(record.len() as u32);
        bytes.extend_from_slice(&record);
        Ok(())
    }
}

fn validate_length(length: usize) -> Result<()> {
    if length == 0 {
        Err(LinkError::Protocol("empty record"))
    } else if length > MAX_RECORD {
        Err(LinkError::Oversized)
    } else {
        Ok(())
    }
}

pub fn records(io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Frames {
    let mut framed = Framed::new(io.compat(), RecordCodec);
    framed.set_backpressure_boundary(RECORD_BACKPRESSURE);
    Box::new(framed)
}

pub fn memory_pair() -> (Frames, Frames) {
    let (left, right) = tokio::io::duplex(PIPE_CAPACITY);
    (records(left.compat()), records(right.compat()))
}

#[cfg(unix)]
pub struct UnixTransport<V> {
    pub verify_uid: V,
}

#[cfg(unix)]
impl<V: Fn(u32) -> Result<()> + Send + Sync> UnixTransport<V> {
    pub async fn local(&self, stream: UnixStream) -> Result<VerifiedLocalFrames> {
        Ok(VerifiedLocalFrames(self.accept(stream).await?))
    }
}

#[cfg(unix)]
impl<V: Fn(u32) -> Result<()> + Send + Sync> Transport for UnixTransport<V> {
    type Address = PathBuf;
    type Incoming = UnixStream;

    fn dial<'a>(&'a self, address: &'a Self::Address) -> BoxFuture<'a, Result<Frames>> {
        Box::pin(async move { self.accept(UnixStream::connect(address).await?).await })
    }

    fn accept(&self, incoming: Self::Incoming) -> BoxFuture<'_, Result<Frames>> {
        Box::pin(async move {
            (self.verify_uid)(incoming.peer_cred()?.uid())?;
            Ok(records(incoming.compat()))
        })
    }
}

#[cfg(windows)]
pub struct PipeTransport<V> {
    pub verify: V,
}

#[cfg(windows)]
impl<V: Fn(PipePeer<'_>) -> Result<()> + Send + Sync> PipeTransport<V> {
    pub async fn local(&self, stream: NamedPipeServer) -> Result<VerifiedLocalFrames> {
        Ok(VerifiedLocalFrames(self.accept(stream).await?))
    }

    pub async fn dial_local(&self, address: &PathBuf) -> Result<VerifiedLocalFrames> {
        Ok(VerifiedLocalFrames(self.dial(address).await?))
    }
}

#[cfg(windows)]
pub enum PipePeer<'a> {
    Client(&'a NamedPipeClient),
    Server(&'a NamedPipeServer),
}

#[cfg(windows)]
impl<V: Fn(PipePeer<'_>) -> Result<()> + Send + Sync> Transport for PipeTransport<V> {
    type Address = PathBuf;
    type Incoming = NamedPipeServer;

    fn dial<'a>(&'a self, address: &'a Self::Address) -> BoxFuture<'a, Result<Frames>> {
        Box::pin(async move {
            let pipe = ClientOptions::new().open(address)?;
            (self.verify)(PipePeer::Client(&pipe))?;
            Ok(records(pipe.compat()))
        })
    }

    fn accept(&self, incoming: Self::Incoming) -> BoxFuture<'_, Result<Frames>> {
        Box::pin(async move {
            (self.verify)(PipePeer::Server(&incoming))?;
            Ok(records(incoming.compat()))
        })
    }
}

pub struct WebSocketTransport;

pub trait UpgradedIo: TokioRead + TokioWrite + Unpin + Send {}
impl<T: TokioRead + TokioWrite + Unpin + Send> UpgradedIo for T {}

impl Transport for WebSocketTransport {
    type Address = Url;
    type Incoming = Box<dyn UpgradedIo>;

    fn dial<'a>(&'a self, address: &'a Url) -> BoxFuture<'a, Result<Frames>> {
        Box::pin(self.dial(address))
    }

    fn accept(&self, incoming: Self::Incoming) -> BoxFuture<'_, Result<Frames>> {
        Box::pin(self.accept(incoming))
    }
}

fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_RECORD))
        .max_frame_size(Some(MAX_RECORD))
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_PENDING_OUTPUT)
}

impl WebSocketTransport {
    pub async fn dial(&self, address: &Url) -> Result<Frames> {
        self.dial_address(address, &AddressKind::Direct).await
    }

    /// Connect addresses authenticate the hub with Noise rather than WebPKI.
    pub async fn dial_address(&self, address: &Url, kind: &AddressKind) -> Result<Frames> {
        if !matches!(address.scheme(), "ws" | "wss") || address.fragment().is_some() {
            return Err(LinkError::Protocol(
                "WebSocket address must omit the invitation fragment",
            ));
        }
        if *kind == AddressKind::Connect && address.scheme() != "wss" {
            return Err(LinkError::Invitation);
        }
        let connector = if address.scheme() == "wss" {
            let config = if *kind == AddressKind::Connect {
                connect_tls()?
            } else {
                if NATIVE_ROOTS.is_empty() {
                    return Err(LinkError::Closed(CloseCode::LinkLost));
                }
                tls_builder()?
                    .with_root_certificates(Arc::clone(&NATIVE_ROOTS))
                    .with_no_client_auth()
            };
            Some(Connector::Rustls(Arc::new(config)))
        } else {
            None
        };
        let connected = match resolved(address) {
            Some(at) => {
                let stream = TcpStream::connect(at)
                    .await
                    .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
                stream
                    .set_nodelay(DISABLE_NAGLE)
                    .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
                client_async_tls_with_config(
                    address.as_str(),
                    stream,
                    Some(websocket_config()),
                    connector,
                )
                .await
            }
            None => {
                connect_async_tls_with_config(
                    address.as_str(),
                    Some(websocket_config()),
                    DISABLE_NAGLE,
                    connector,
                )
                .await
            }
        };
        let (socket, _) = connected.map_err(|error| match error {
            WebSocketError::Http(response) => LinkError::Refused {
                status: response.status().as_u16(),
                said: String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                    .trim()
                    .to_owned(),
            },
            _ => LinkError::Closed(CloseCode::LinkLost),
        })?;
        Ok(records(WebSocketIo {
            socket,
            read: Bytes::new(),
        }))
    }

    pub async fn accept<S>(&self, upgraded: S) -> Result<Frames>
    where
        S: TokioRead + TokioWrite + Unpin + Send + 'static,
    {
        Ok(over(upgraded, Role::Server).await)
    }

    /// The dialing side of a WebSocket whose opening another protocol made,
    /// such as an HTTP/3 extended `CONNECT` (RFC 9220).
    pub async fn opened<S>(&self, opened: S) -> Frames
    where
        S: TokioRead + TokioWrite + Unpin + Send + 'static,
    {
        over(opened, Role::Client).await
    }

    pub fn from_socket<S>(&self, socket: WebSocketStream<S>) -> Result<Frames>
    where
        S: TokioRead + TokioWrite + Unpin + Send + 'static,
    {
        let config = socket.get_config();
        if config.max_message_size.is_none_or(|size| size > MAX_RECORD)
            || config.max_frame_size.is_none_or(|size| size > MAX_RECORD)
            || config.max_write_buffer_size > MAX_PENDING_OUTPUT
            || config.write_buffer_size != 0
        {
            return Err(LinkError::Protocol(
                "WebSocket limits must be configured before upgrade",
            ));
        }
        Ok(records(WebSocketIo {
            socket,
            read: Bytes::new(),
        }))
    }

    pub fn config() -> WebSocketConfig {
        websocket_config()
    }
}

async fn over<S>(io: S, role: Role) -> Frames
where
    S: TokioRead + TokioWrite + Unpin + Send + 'static,
{
    let socket = WebSocketStream::from_raw_socket(io, role, Some(websocket_config())).await;
    records(WebSocketIo {
        socket,
        read: Bytes::new(),
    })
}

fn tls_builder() -> Result<ConfigBuilder<ClientConfig, WantsVerifier>> {
    ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| LinkError::Authentication)
}

/// The TLS a connect address is dialed with, over TCP or QUIC: it takes any
/// certificate, since the Noise handshake inside authenticates the hub, and
/// its ML-KEM exchange keys the link whatever key exchange this TLS agreed.
pub fn connect_tls() -> Result<ClientConfig> {
    Ok(tls_builder()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoiseAuthenticated))
        .with_no_client_auth())
}

/// Where a test made `address`'s host reach, in place of resolving it.
#[cfg(debug_assertions)]
fn resolved(address: &Url) -> Option<SocketAddr> {
    crate::testing::resolved(address.host_str()?)
}

#[cfg(not(debug_assertions))]
fn resolved(_address: &Url) -> Option<SocketAddr> {
    None
}

#[derive(Debug)]
struct NoiseAuthenticated;

impl ServerCertVerifier for NoiseAuthenticated {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &crypto_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &crypto_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

struct WebSocketIo<S> {
    socket: WebSocketStream<S>,
    read: Bytes,
}

impl<S: TokioRead + TokioWrite + Unpin> AsyncRead for WebSocketIo<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if output.is_empty() {
            return Poll::Ready(Ok(0));
        }
        while self.read.is_empty() {
            match ready!(self.socket.poll_next_unpin(cx)) {
                Some(Ok(Message::Binary(bytes))) => self.read = bytes,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                    ready!(Pin::new(&mut self.socket).poll_flush(cx)).map_err(io::Error::other)?;
                }
                Some(Ok(Message::Close(_))) | None => return Poll::Ready(Ok(0)),
                Some(Ok(_)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "link WebSocket requires binary messages",
                    )));
                }
                Some(Err(error)) => return Poll::Ready(Err(io::Error::other(error))),
            }
        }
        let count = output.len().min(self.read.len());
        output[..count].copy_from_slice(&self.read.split_to(count));
        Poll::Ready(Ok(count))
    }
}

impl<S: TokioRead + TokioWrite + Unpin> AsyncWrite for WebSocketIo<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        ready!(Pin::new(&mut self.socket).poll_ready(cx)).map_err(io::Error::other)?;
        let count = data.len().min(MAX_PLAINTEXT);
        Pin::new(&mut self.socket)
            .start_send(Message::Binary(Bytes::copy_from_slice(&data[..count])))
            .map_err(io::Error::other)?;
        Poll::Ready(Ok(count))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket)
            .poll_flush(cx)
            .map_err(io::Error::other)
    }

    /// Sends the close frame, then ends the stream beneath, which a stream
    /// over QUIC needs to deliver what it holds rather than reset.
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.socket).poll_close(cx)).map_err(io::Error::other)?;
        Pin::new(self.socket.get_mut()).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_proxy::tls::{crypto_provider, testing::classical};
    use rcgen::generate_simple_self_signed;
    use rustls::{NamedGroup, ServerConfig, crypto::CryptoProvider, pki_types::PrivatePkcs8KeyDer};
    use test_case::test_case;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_tungstenite::accept_async_with_config;
    use url::Url;

    use super::WebSocketTransport;
    use crate::AddressKind;

    const LOOPBACK: &str = "127.0.0.1:0";
    const CERTIFICATE_NAME: &str = "untrusted.example";

    async fn listen() -> (TcpListener, Url) {
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let address =
            Url::parse(&format!("wss://{}/link", listener.local_addr().unwrap())).unwrap();
        (listener, address)
    }

    /// Serves one link over TLS on `provider` with a self-signed certificate. Answers the key
    /// exchange agreed, once the WebSocket opened.
    async fn serve_one(listener: TcpListener, provider: Arc<CryptoProvider>) -> Option<NamedGroup> {
        let certificate = generate_simple_self_signed(vec![CERTIFICATE_NAME.into()]).unwrap();
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let stream = TlsAcceptor::from(Arc::new(config))
            .accept(stream)
            .await
            .ok()?;
        let group = stream.get_ref().1.negotiated_key_exchange_group()?.name();
        accept_async_with_config(stream, Some(WebSocketTransport::config()))
            .await
            .ok()?;
        Some(group)
    }

    #[test_case(AddressKind::Direct, false; "direct_requires_webpki")]
    #[test_case(AddressKind::Tailnet, false; "tailnet_requires_webpki")]
    #[test_case(AddressKind::Connect, true; "connect_uses_noise_identity")]
    #[tokio::test]
    async fn only_connect_accepts_a_self_signed_certificate(kind: AddressKind, accepted: bool) {
        let (listener, address) = listen().await;
        let (dialed, served) = tokio::join!(
            WebSocketTransport.dial_address(&address, &kind),
            serve_one(listener, crypto_provider())
        );
        assert_eq!(dialed.is_ok(), accepted);
        assert_eq!(served.is_some(), accepted);
    }

    #[test_case(crypto_provider(), NamedGroup::X25519MLKEM768 ; "upgraded_hub")]
    #[test_case(classical(), NamedGroup::secp384r1 ; "classical_hub")]
    #[tokio::test]
    async fn a_connect_dial_agrees_on(hub: Arc<CryptoProvider>, group: NamedGroup) {
        let (listener, address) = listen().await;
        let (dialed, served) = tokio::join!(
            WebSocketTransport.dial_address(&address, &AddressKind::Connect),
            serve_one(listener, hub)
        );
        assert!(dialed.is_ok());
        assert_eq!(served, Some(group));
    }
}
