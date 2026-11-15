//! An in-memory relay for tests of the tunnel and of the code that serves its streams.

use tokio::io::{DuplexStream, duplex};
use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};

use crate::{
    Result,
    client::Tunnel,
    key::DeviceKey,
    relay_side::{self, RelayTunnel},
    wire::{MAX_MESSAGE, Ready, websocket_config},
};

pub const TEST_RELAY_HOST: &str = "relay.test";
const PIPE_CAPACITY: usize = 4 * MAX_MESSAGE;

/// A connected pair of WebSockets: the device's end, then the relay's.
pub async fn memory_sockets() -> (WebSocketStream<DuplexStream>, WebSocketStream<DuplexStream>) {
    let (device, relay) = duplex(PIPE_CAPACITY);
    tokio::join!(
        WebSocketStream::from_raw_socket(device, Role::Client, Some(websocket_config())),
        WebSocketStream::from_raw_socket(relay, Role::Server, Some(websocket_config())),
    )
}

/// A device tunnel admitted by an in-memory relay at [`TEST_RELAY_HOST`].
pub async fn memory_tunnel(key: &DeviceKey, ready: Ready) -> Result<(Tunnel, RelayTunnel)> {
    let (device, relay) = memory_sockets().await;
    let public_key = key.public_key();
    let relay = async move {
        relay_side::accept(relay, TEST_RELAY_HOST)
            .await?
            .admit(&public_key, ready)
            .await
    };
    tokio::try_join!(Tunnel::handshake(device, key, TEST_RELAY_HOST), relay)
}
