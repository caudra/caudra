//! Reads the server name from a TLS ClientHello without terminating TLS.

use std::io;

use caudra_connect::wire::MAX_CLIENT_HELLO;
use tokio::io::{AsyncRead, AsyncReadExt};

const RECORD_HEADER: usize = 5;
const CONTENT_HANDSHAKE: u8 = 22;
const TLS_MAJOR_VERSION: u8 = 3;
const MAX_RECORD: usize = 1 << 14;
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

/// Reads a ClientHello record by record, exactly as far as it goes and at most
/// [`MAX_CLIENT_HELLO`] bytes. Returns the bytes read, for the router to replay, and what they
/// hold. The buffer grows only as records arrive, and the hello is parsed once it is whole, so
/// a client that sends a byte at a time costs no more than one that sends it at once.
pub async fn read_client_hello(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<(Vec<u8>, ClientHello)> {
    let mut hello = Vec::new();
    let mut handshake = Handshake::default();
    loop {
        let mut header = [0; RECORD_HEADER];
        stream.read_exact(&mut header).await?;
        hello.extend_from_slice(&header);
        let body_start = hello.len();
        let Some(length) = record_length(&header) else {
            return Ok((hello, ClientHello::Invalid));
        };
        if body_start + length > MAX_CLIENT_HELLO {
            return Ok((hello, ClientHello::Invalid));
        }
        hello.resize(body_start + length, 0);
        stream.read_exact(&mut hello[body_start..]).await?;
        let parsed = handshake.push(&hello[body_start..]);
        if parsed != ClientHello::Incomplete {
            return Ok((hello, parsed));
        }
    }
}

/// The body length a TLS record header announces, or `None` if no ClientHello starts so.
fn record_length(header: &[u8; RECORD_HEADER]) -> Option<usize> {
    let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
    let handshake = header[0] == CONTENT_HANDSHAKE && header[1] == TLS_MAJOR_VERSION;
    (handshake && length > 0 && length <= MAX_RECORD).then_some(length)
}

/// The handshake bytes of the records read so far.
#[derive(Default)]
struct Handshake(Vec<u8>);

impl Handshake {
    /// Adds a record's body and parses the hello once its handshake message is whole.
    fn push(&mut self, body: &[u8]) -> ClientHello {
        self.0.extend_from_slice(body);
        parse_handshake(&self.0).unwrap_or(ClientHello::Incomplete)
    }
}

fn parse_handshake(handshake: &[u8]) -> Option<ClientHello> {
    let header = handshake.get(..HANDSHAKE_HEADER)?;
    if header[0] != HANDSHAKE_CLIENT_HELLO {
        return Some(ClientHello::Invalid);
    }
    let length =
        usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
    if HANDSHAKE_HEADER + length > MAX_CLIENT_HELLO {
        return Some(ClientHello::Invalid);
    }
    let body = handshake.get(HANDSHAKE_HEADER..HANDSHAKE_HEADER + length)?;
    Some(client_hello(body).unwrap_or(ClientHello::Invalid))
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

fn valid_host(name: &[u8]) -> Option<String> {
    let valid = !name.is_empty()
        && name.len() <= MAX_HOSTNAME
        && name
            .iter()
            .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.');
    valid.then(|| String::from_utf8_lossy(name).to_ascii_lowercase())
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let bytes = self.take(2)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::{
        ClientConfig, ClientConnection, RootCertStore, crypto::ring::default_provider,
        pki_types::ServerName,
    };
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::{
        CONTENT_HANDSHAKE, ClientHello, Handshake, MAX_RECORD, RECORD_HEADER, TLS_MAJOR_VERSION,
        read_client_hello, record_length, valid_host,
    };

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const AFTER_HELLO: &[u8] = b"next record";
    const PIPE: usize = 64 * 1024;
    const FUZZ_ROUNDS: usize = 2_000;
    const FUZZ_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

    fn client_hello_for(server_name: ServerName<'static>) -> Vec<u8> {
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        let mut connection = ClientConnection::new(Arc::new(config), server_name).unwrap();
        let mut bytes = Vec::new();
        connection.write_tls(&mut bytes).unwrap();
        bytes
    }

    /// Parses the ClientHello at the start of `bytes`, which may end inside a record.
    fn server_name(bytes: &[u8]) -> ClientHello {
        let mut handshake = Handshake::default();
        let mut rest = bytes;
        while let Some((header, after)) = rest.split_first_chunk::<RECORD_HEADER>() {
            let Some(length) = record_length(header) else {
                return ClientHello::Invalid;
            };
            let (body, next) = after.split_at(length.min(after.len()));
            let parsed = handshake.push(body);
            if parsed != ClientHello::Incomplete {
                return parsed;
            }
            rest = next;
        }
        ClientHello::Incomplete
    }

    fn hello() -> Vec<u8> {
        client_hello_for(ServerName::try_from(HOST).unwrap())
    }

    /// The same handshake bytes, re-framed into records of at most `chunk` bytes.
    fn reframe(single_record: &[u8], chunk: usize) -> Vec<u8> {
        let handshake = &single_record[RECORD_HEADER..];
        handshake
            .chunks(chunk)
            .flat_map(|fragment| {
                let length = u16::try_from(fragment.len()).unwrap().to_be_bytes();
                [&single_record[..3], &length, fragment].concat()
            })
            .collect()
    }

    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn reads_the_server_name_of_a_real_client_hello() {
        assert_eq!(server_name(&hello()), ClientHello::ServerName(HOST.into()));
    }

    #[test]
    fn lowercases_the_server_name() {
        let hello =
            client_hello_for(ServerName::try_from("Quiet-Otter-7F3K.D.Caudra.Net").unwrap());
        assert_eq!(server_name(&hello), ClientHello::ServerName(HOST.into()));
    }

    #[test_case(1 ; "one_byte_records")]
    #[test_case(7 ; "seven_byte_records")]
    #[test_case(100 ; "hundred_byte_records")]
    #[test_case(MAX_RECORD ; "one_record")]
    fn reads_a_client_hello_split_across_records(chunk: usize) {
        let bytes = reframe(&hello(), chunk);
        assert_eq!(server_name(&bytes), ClientHello::ServerName(HOST.into()));
        for end in 0..bytes.len() {
            assert_eq!(server_name(&bytes[..end]), ClientHello::Incomplete, "{end}");
        }
    }

    #[test_case(1 ; "one_byte_records")]
    #[test_case(MAX_RECORD ; "one_record")]
    #[tokio::test]
    async fn reads_exactly_the_client_hello_however_slowly_it_arrives(chunk: usize) {
        let bytes = reframe(&hello(), chunk);
        let (mut client, mut relay) = duplex(PIPE);
        let sent = bytes.clone();
        let sending = tokio::spawn(async move {
            for byte in sent.iter().chain(AFTER_HELLO) {
                client.write_all(&[*byte]).await.unwrap();
            }
            client
        });
        let (read, parsed) = read_client_hello(&mut relay).await.unwrap();
        assert_eq!(parsed, ClientHello::ServerName(HOST.into()));
        assert_eq!(read, bytes);
        drop(sending.await.unwrap());
        let mut rest = Vec::new();
        relay.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, AFTER_HELLO);
    }

    #[test]
    fn every_truncation_is_incomplete() {
        let bytes = hello();
        for end in 0..bytes.len() {
            assert_eq!(server_name(&bytes[..end]), ClientHello::Incomplete, "{end}");
        }
    }

    #[test]
    fn client_hello_without_sni_has_no_server_name() {
        let hello = client_hello_for(ServerName::try_from("192.0.2.1").unwrap());
        assert_eq!(server_name(&hello), ClientHello::NoServerName);
    }

    #[test_case(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n" ; "plain_http")]
    #[test_case(b"\x15\x03\x01\x00\x02\x02\x28" ; "alert_record")]
    #[test_case(b"\x16\x02\x00\x00\x04\x01\x00\x00\x00" ; "ssl2_version")]
    #[test_case(b"\x16\x03\x01\x00\x00" ; "empty_record")]
    #[test_case(b"\x16\x03\x01\x40\x01" ; "oversized_record")]
    #[test_case(b"\x16\x03\x01\x00\x04\x02\x00\x00\x00" ; "server_hello")]
    #[test_case(b"\x16\x03\x01\x00\x04\x01\x00\x40\x00" ; "oversized_client_hello")]
    #[test_case(b"\x16\x03\x01\x00\x06\x01\x00\x00\x02\x03\x03" ; "truncated_body")]
    fn garbage_is_invalid(bytes: &[u8]) {
        assert_eq!(server_name(bytes), ClientHello::Invalid);
    }

    #[test]
    fn rejects_a_host_name_with_forbidden_bytes() {
        let mut bytes = hello();
        let at = bytes
            .windows(HOST.len())
            .position(|window| window == HOST.as_bytes())
            .unwrap();
        bytes[at] = b'/';
        assert_eq!(server_name(&bytes), ClientHello::Invalid);
    }

    #[test]
    fn mutated_client_hellos_never_panic_or_yield_unsafe_names() {
        let original = reframe(&hello(), 64);
        let mut state = FUZZ_SEED;
        for _ in 0..FUZZ_ROUNDS {
            let mut bytes = original.clone();
            let at = usize::try_from(next_random(&mut state)).unwrap() % bytes.len();
            bytes[at] = next_random(&mut state).to_le_bytes()[0];
            let cut = usize::try_from(next_random(&mut state)).unwrap() % (bytes.len() + 1);
            if let ClientHello::ServerName(name) = server_name(&bytes[..cut]) {
                assert!(valid_host(name.as_bytes()).is_some(), "{name}");
            }
        }
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut state = FUZZ_SEED;
        for _ in 0..FUZZ_ROUNDS {
            let length = usize::try_from(next_random(&mut state) % 512).unwrap();
            let mut bytes: Vec<u8> = (0..length)
                .map(|_| next_random(&mut state).to_le_bytes()[0])
                .collect();
            if let Some(first) = bytes.first_mut() {
                *first = CONTENT_HANDSHAKE;
            }
            if let Some(second) = bytes.get_mut(1) {
                *second = TLS_MAJOR_VERSION;
            }
            server_name(&bytes);
        }
    }
}
