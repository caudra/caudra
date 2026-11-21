//! Reads the server name from a TLS ClientHello handshake message, for routing by SNI without
//! terminating TLS. The relay feeds it handshake bytes from TLS records over TCP and from
//! CRYPTO frames of QUIC Initial packets.

use crate::wire::MAX_CLIENT_HELLO;

const HANDSHAKE_HEADER: usize = 4;
const HANDSHAKE_CLIENT_HELLO: u8 = 1;
const RANDOM_BYTES: usize = 32;
const EXTENSION_SERVER_NAME: u16 = 0;
const NAME_TYPE_HOST: u8 = 0;
const MAX_HOSTNAME: usize = 253;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientHello {
    /// More bytes are needed.
    Incomplete,
    /// The lowercased host name the client asked for.
    ServerName(String),
    NoServerName,
    Invalid,
}

/// Parses the ClientHello at the start of `handshake`, the handshake-layer bytes received so
/// far. Answers [`ClientHello::Incomplete`] until the whole message has arrived.
pub fn parse_handshake(handshake: &[u8]) -> ClientHello {
    let Some(end) = message_end(handshake) else {
        return ClientHello::Incomplete;
    };
    if handshake[0] != HANDSHAKE_CLIENT_HELLO || end > MAX_CLIENT_HELLO {
        return ClientHello::Invalid;
    }
    match handshake.get(HANDSHAKE_HEADER..end) {
        Some(body) => client_hello(body).unwrap_or(ClientHello::Invalid),
        None => ClientHello::Incomplete,
    }
}

/// Where the handshake message at the start of `handshake` ends, as its header declares, once
/// the header has arrived.
pub(crate) fn message_end(handshake: &[u8]) -> Option<usize> {
    let header = handshake.get(..HANDSHAKE_HEADER)?;
    let length =
        usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
    Some(HANDSHAKE_HEADER + length)
}

fn client_hello(body: &[u8]) -> Option<ClientHello> {
    let mut hello = Reader(body);
    hello.take(2)?;
    hello.take(RANDOM_BYTES)?;
    hello.vec8()?;
    hello.vec16()?;
    hello.vec8()?;
    if hello.is_empty() {
        return Some(ClientHello::NoServerName);
    }
    let mut extensions = Reader(hello.vec16()?);
    if !hello.is_empty() {
        return None;
    }
    while !extensions.is_empty() {
        let kind = extensions.u16()?;
        let data = extensions.vec16()?;
        if kind == EXTENSION_SERVER_NAME {
            return host_name(data).map(ClientHello::ServerName);
        }
    }
    Some(ClientHello::NoServerName)
}

fn host_name(extension: &[u8]) -> Option<String> {
    let mut extension = Reader(extension);
    let mut names = Reader(extension.vec16()?);
    if !extension.is_empty() {
        return None;
    }
    while !names.is_empty() {
        let kind = names.u8()?;
        let name = names.vec16()?;
        if kind == NAME_TYPE_HOST {
            return valid_host(name);
        }
    }
    None
}

/// The lowercased host name, if `name` is one a router may act on.
pub fn valid_host(name: &[u8]) -> Option<String> {
    let valid = !name.is_empty()
        && name.len() <= MAX_HOSTNAME
        && name
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.');
    valid.then(|| String::from_utf8_lossy(name).to_ascii_lowercase())
}

/// A cursor over big-endian wire bytes that answers `None` past the end.
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(*self.take(2)?.first_chunk()?))
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(*self.take(4)?.first_chunk()?))
    }

    fn vec8(&mut self) -> Option<&'a [u8]> {
        let length = self.u8()?;
        self.take(usize::from(length))
    }

    fn vec16(&mut self) -> Option<&'a [u8]> {
        let length = self.u16()?;
        self.take(usize::from(length))
    }
}
