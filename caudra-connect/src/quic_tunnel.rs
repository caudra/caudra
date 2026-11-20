//! QUIC tunnels: the transport both ends configure, and the tasks that drive an admitted one.
//! The device opens the first bidirectional stream as the control stream; the relay opens one
//! bidirectional stream per routed client connection.

use futures::{StreamExt, future::pending, stream::FuturesUnordered};
use quinn::{Connection, IdleTimeout, TransportConfig, VarInt};
use tokio::sync::mpsc::{self, error::TrySendError};
use tracing::debug;
use yamux::DEFAULT_CREDIT;

use crate::{
    ConnectError, Result,
    control::{CLOSE_DONE, CLOSE_PROTOCOL, QuicControl},
    datagram::{DATAGRAM_BUFFER, Inbound, Outbound, run_quic},
    mux::{DEVICE_STREAM_CEILING, Driver, RELAY_STREAM_CEILING},
    stream::{Opened, TunnelStream, read_header},
    wire::{KEEPALIVE_INTERVAL, SILENCE_TIMEOUT},
};

/// The device opens one bidirectional stream toward the relay: the control stream.
const CONTROL_STREAMS: u32 = 1;
const PROTOCOL_REASON: &[u8] = b"tunnel protocol violation";
const _: () = assert!(SILENCE_TIMEOUT.as_millis() <= u32::MAX as u128);
const IDLE_TIMEOUT_MS: VarInt = VarInt::from_u32(SILENCE_TIMEOUT.as_millis() as u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelSide {
    Device,
    Relay,
}

/// The transport of a QUIC tunnel, keyed like the yamux tunnel: every stream gets a 256 KiB
/// receive window, and the connection's window covers that for each stream the peer may open,
/// 16 MiB on the relay as on its WebSocket tunnels. The relay caps the streams it opens at
/// [`crate::relay_side::MAX_RELAY_STREAMS`]; the device allows twice [`crate::wire::MAX_STREAMS`]
/// as headroom for streams still closing. Keep-alives and the idle timeout match the
/// WebSocket tunnel's pings and silence timeout. quinn buffers DATAGRAM frames for
/// [`crate::datagram::PACKET_QUEUE`] packets each way.
pub fn transport_config(side: TunnelSide) -> TransportConfig {
    let (peer_streams, window_streams) = match side {
        TunnelSide::Device => (to_varint(DEVICE_STREAM_CEILING), DEVICE_STREAM_CEILING),
        TunnelSide::Relay => (VarInt::from_u32(CONTROL_STREAMS), RELAY_STREAM_CEILING),
    };
    let stream_window = DEFAULT_CREDIT as usize;
    let mut config = TransportConfig::default();
    config
        .max_concurrent_bidi_streams(peer_streams)
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .stream_receive_window(VarInt::from_u32(DEFAULT_CREDIT))
        .receive_window(to_varint(window_streams * stream_window))
        .keep_alive_interval(Some(KEEPALIVE_INTERVAL))
        .max_idle_timeout(Some(IdleTimeout::from(IDLE_TIMEOUT_MS)))
        .datagram_receive_buffer_size(Some(DATAGRAM_BUFFER))
        .datagram_send_buffer_size(DATAGRAM_BUFFER);
    config
}

fn to_varint(value: usize) -> VarInt {
    VarInt::try_from(value).unwrap_or(VarInt::MAX)
}

/// Device side: accepts the relay's streams and runs the datagram path.
pub(crate) fn device_driver(
    control: QuicControl,
    opened: mpsc::Sender<Opened>,
    inbound: Inbound,
    outbound: Outbound,
) -> Driver {
    let connection = control.connection.clone();
    drive(
        control,
        inbound,
        outbound,
        accept_streams(connection, opened),
    )
}

/// Relay side: runs the datagram path; the relay opens streams itself.
pub(crate) fn relay_driver(control: QuicControl, inbound: Inbound, outbound: Outbound) -> Driver {
    drive(control, inbound, outbound, pending())
}

/// Runs the tunnel until its streams or its datagram path end, the control stream finishing
/// among them, then closes the connection.
fn drive(
    control: QuicControl,
    inbound: Inbound,
    outbound: Outbound,
    streams: impl Future<Output = Result<()>> + Send + 'static,
) -> Driver {
    let QuicControl {
        connection,
        send,
        recv,
    } = control;
    Driver::spawn(async move {
        let ended = tokio::select! {
            ended = streams => ended,
            ended = run_quic(&connection, recv, send, inbound, outbound) => ended,
        };
        match &ended {
            Ok(()) | Err(ConnectError::Closed) => connection.close(CLOSE_DONE, &[]),
            Err(error) => {
                debug!(%error, "a QUIC tunnel ended");
                connection.close(CLOSE_PROTOCOL, PROTOCOL_REASON);
            }
        }
        ended
    })
}

async fn accept_streams(connection: Connection, opened: mpsc::Sender<Opened>) -> Result<()> {
    let mut opening = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = connection.accept_bi() => {
                let (send, recv) = accepted?;
                opening.push(read_header(TunnelStream::quic(send, recv)));
            }
            Some(result) = opening.next() => {
                let stream = match result {
                    Ok(stream) => stream,
                    Err(error) => {
                        debug!(%error, "dropped a tunnel stream without a valid header");
                        continue;
                    }
                };
                match opened.try_send(stream) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        debug!("dropped a tunnel stream the device is too busy to accept");
                    }
                    Err(TrySendError::Closed(_)) => return Ok(()),
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::Arc,
    };

    use quinn::{
        ClientConfig, Connection, ConnectionError, Endpoint, ServerConfig, TransportConfig, VarInt,
        crypto::rustls::{QuicClientConfig, QuicServerConfig},
    };
    use rustls::{
        RootCertStore,
        crypto::{CryptoProvider, ring::default_provider},
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        version::TLS13,
    };

    use test_case::test_case;

    use super::{TunnelSide, transport_config};
    use crate::{
        ConnectError,
        client::{Tunnel, authenticate},
        control::{CLOSE_DONE, CLOSE_PROTOCOL, Control, QuicControl},
        key::{DeviceKey, random_token},
        relay_side::{self, RelayTunnel},
        testing::{TEST_RELAY_HOST, within},
        wire::{
            CHALLENGE_NONCE_BYTES, CONNECT_WIRE_VERSION, Challenge, Handshake, QUIC_ALPN, Ready,
            read_preamble, write_preamble,
        },
    };

    const NAME: &str = "quiet-otter-7f3k";
    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const CLEAN_END: &[u8] = &[];
    const CUT_RECORD: &[u8] = &[0];

    /// Both endpoints of a loopback QUIC tunnel connection, kept alive for the test.
    pub(crate) struct Endpoints {
        _relay: Endpoint,
        _device: Endpoint,
    }

    pub(crate) fn provider() -> Arc<CryptoProvider> {
        Arc::new(default_provider())
    }

    /// The tunnel transport without path MTU discovery, so which packets fit a DATAGRAM frame
    /// stays fixed.
    fn test_transport(side: TunnelSide) -> Arc<TransportConfig> {
        let mut config = transport_config(side);
        config.mtu_discovery_config(None);
        Arc::new(config)
    }

    fn loopback() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    /// A connected pair: the device's connection, the relay's, and their endpoints.
    pub(crate) async fn quic_connections() -> (Connection, Connection, Endpoints) {
        let certified = rcgen::generate_simple_self_signed(vec![TEST_RELAY_HOST.into()]).unwrap();
        let certificate = CertificateDer::from(certified.cert);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let mut server = rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        server.alpn_protocols = vec![QUIC_ALPN.to_vec()];
        let mut server =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(server).unwrap()));
        server.transport_config(test_transport(TunnelSide::Relay));
        let relay = Endpoint::server(server, loopback()).unwrap();

        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let mut client = rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.alpn_protocols = vec![QUIC_ALPN.to_vec()];
        let mut client = ClientConfig::new(Arc::new(QuicClientConfig::try_from(client).unwrap()));
        client.transport_config(test_transport(TunnelSide::Device));
        let device = Endpoint::client(loopback()).unwrap();
        let connecting = device
            .connect_with(client, relay.local_addr().unwrap(), TEST_RELAY_HOST)
            .unwrap();
        let (device_connection, relay_connection) =
            tokio::join!(connecting, async { relay.accept().await.unwrap().await });
        (
            device_connection.unwrap(),
            relay_connection.unwrap(),
            Endpoints {
                _relay: relay,
                _device: device,
            },
        )
    }

    /// A device tunnel over loopback QUIC, admitted by a relay at [`TEST_RELAY_HOST`].
    pub(crate) async fn quic_tunnel(
        key: &DeviceKey,
        ready: Ready,
    ) -> (Tunnel, RelayTunnel, Endpoints) {
        let (device, relay, endpoints) = quic_connections().await;
        let public_key = key.public_key();
        let relay = async move {
            relay_side::accept_quic(relay, TEST_RELAY_HOST)
                .await?
                .admit(&public_key, ready)
                .await
        };
        let (tunnel, relay) =
            tokio::try_join!(Tunnel::handshake_quic(device, key, TEST_RELAY_HOST), relay).unwrap();
        (tunnel, relay, endpoints)
    }

    pub(crate) fn ready() -> Ready {
        Ready::new(NAME.into(), HOST.into())
    }

    /// Plays the relay's half of a handshake on `control` and admits whoever answers.
    pub(crate) async fn admit_anyone(control: &mut Control) {
        let challenge = Challenge {
            v: CONNECT_WIRE_VERSION,
            nonce: random_token::<CHALLENGE_NONCE_BYTES>().unwrap(),
            relay: TEST_RELAY_HOST.into(),
        };
        control
            .send(&Handshake::Challenge(challenge))
            .await
            .unwrap();
        control.receive().await.unwrap();
        control.send(&Handshake::Ready(ready())).await.unwrap();
    }

    fn close_code(error: ConnectionError) -> VarInt {
        match error {
            ConnectionError::ApplicationClosed(close) => close.error_code,
            other => panic!("expected an application close, got {other:?}"),
        }
    }

    #[test_case(CLEAN_END, CLOSE_DONE ; "clean")]
    #[test_case(CUT_RECORD, CLOSE_PROTOCOL ; "inside_a_record")]
    #[tokio::test]
    async fn the_relay_finishing_the_control_stream_ends_the_device_tunnel(
        tail: &[u8],
        close: VarInt,
    ) {
        let (device, relay, _endpoints) = within(quic_connections()).await;
        let key = DeviceKey::generate().unwrap();
        let raw_relay = async {
            let (send, mut recv) = relay.accept_bi().await.unwrap();
            read_preamble(&mut recv).await.unwrap();
            let mut control = Control::Quic(QuicControl {
                connection: relay.clone(),
                send,
                recv,
            });
            admit_anyone(&mut control).await;
            control
        };
        let (tunnel, control) = within(async {
            tokio::join!(
                Tunnel::handshake_quic(device, &key, TEST_RELAY_HOST),
                raw_relay
            )
        })
        .await;
        let mut tunnel = tunnel.unwrap();
        let Control::Quic(QuicControl {
            mut send,
            recv: _recv,
            ..
        }) = control
        else {
            unreachable!("the raw relay runs on QUIC");
        };
        send.write_all(tail).await.unwrap();
        send.finish().unwrap();
        let ended = within(tunnel.accept()).await;
        if tail.is_empty() {
            assert!(matches!(ended, Err(ConnectError::Closed)));
        } else {
            assert!(matches!(ended, Err(ConnectError::Io(_))));
        }
        assert_eq!(close_code(within(relay.closed()).await), close);
    }

    #[test_case(CLEAN_END, CLOSE_DONE ; "clean")]
    #[test_case(CUT_RECORD, CLOSE_PROTOCOL ; "inside_a_record")]
    #[tokio::test]
    async fn the_device_finishing_the_control_stream_ends_the_relay_tunnel(
        tail: &[u8],
        close: VarInt,
    ) {
        let (device, relay, _endpoints) = within(quic_connections()).await;
        let key = DeviceKey::generate().unwrap();
        let public_key = key.public_key();
        let raw_device = async {
            let (mut send, recv) = device.open_bi().await.unwrap();
            write_preamble(&mut send).await.unwrap();
            let mut control = Control::Quic(QuicControl {
                connection: device.clone(),
                send,
                recv,
            });
            authenticate(&mut control, &key, TEST_RELAY_HOST)
                .await
                .unwrap();
            control
        };
        let admitting = async {
            relay_side::accept_quic(relay, TEST_RELAY_HOST)
                .await?
                .admit(&public_key, ready())
                .await
        };
        let (control, relay) = within(async { tokio::join!(raw_device, admitting) }).await;
        let mut relay = relay.unwrap();
        let mut packets = relay.take_packets().unwrap();
        let Control::Quic(QuicControl {
            mut send,
            recv: _recv,
            ..
        }) = control
        else {
            unreachable!("the raw device runs on QUIC");
        };
        send.write_all(tail).await.unwrap();
        send.finish().unwrap();
        within(relay.closed()).await;
        assert_eq!(within(packets.recv()).await, None);
        assert_eq!(close_code(within(device.closed()).await), close);
    }
}
