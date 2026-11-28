use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{self, IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use test_case::test_case;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use crate::{
    DnsError, DnsResolver, PolicyProxy, PolicyProxyRules, PrivateAllowlist, PrivateNetwork,
    ProxyConfiguration, UrlPolicy,
};

const NAME: &str = "pinned.test";
const PUBLIC: IpAddr = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
const PRIVATE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
const SUCCEEDED: u8 = 0;
const NOT_ALLOWED: u8 = 2;
const COMMAND_NOT_SUPPORTED: u8 = 7;
const CONNECT: u8 = 1;
const BIND: u8 = 2;
const PING: &[u8] = b"ping";
const UPSTREAM_USER: &str = "user";
const UPSTREAM_AUTHORIZATION: &str = "Proxy-Authorization: Basic dXNlcjpwdw==";

struct Answers(HashMap<String, Vec<IpAddr>>);

#[async_trait]
impl DnsResolver for Answers {
    async fn resolve(&self, hostname: &str) -> Result<Vec<IpAddr>, DnsError> {
        self.0
            .get(hostname)
            .cloned()
            .ok_or_else(|| DnsError::new("no such name"))
    }
}

fn rules(answers: Vec<IpAddr>, upstream: ProxyConfiguration) -> PolicyProxyRules {
    PolicyProxyRules {
        policy: UrlPolicy::PublicInternet,
        allowlist: PrivateAllowlist::new(Vec::new(), vec![PrivateNetwork::Loopback]),
        upstream,
        resolver: Arc::new(Answers(HashMap::from([(NAME.to_owned(), answers)]))),
    }
}

async fn proxy(answers: Vec<IpAddr>) -> PolicyProxy {
    PolicyProxy::bind(rules(answers, ProxyConfiguration::direct()))
        .await
        .unwrap()
}

/// A loopback server that echoes what it reads, and its address.
async fn echo() -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut reader, mut writer) = stream.split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            });
        }
    });
    address
}

/// Asks `proxy` to connect to `name:port` with `command`; the stream and the reply code.
async fn socks(proxy: &PolicyProxy, command: u8, name: &str, port: u16) -> (TcpStream, u8) {
    let mut stream = TcpStream::connect(proxy.address()).await.unwrap();
    stream.write_all(&[5, 1, 0]).await.unwrap();
    let mut chosen = [0; 2];
    stream.read_exact(&mut chosen).await.unwrap();
    assert_eq!(chosen, [5, 0]);
    let mut request = vec![5, command, 0, 3, u8::try_from(name.len()).unwrap()];
    request.extend(name.as_bytes());
    request.extend(port.to_be_bytes());
    stream.write_all(&request).await.unwrap();
    let mut reply = [0; 10];
    stream.read_exact(&mut reply).await.unwrap();
    (stream, reply[1])
}

async fn echoes(stream: &mut TcpStream) -> bool {
    stream.write_all(PING).await.unwrap();
    let mut back = [0; PING.len()];
    stream.read_exact(&mut back).await.is_ok() && back == PING
}

#[tokio::test]
async fn an_allowlisted_address_is_relayed() {
    let server = echo().await;
    let proxy = proxy(Vec::new()).await;

    let (mut stream, code) = socks(&proxy, CONNECT, "127.0.0.1", server.port()).await;

    assert_eq!(code, SUCCEEDED);
    assert!(echoes(&mut stream).await);
}

#[tokio::test]
async fn a_name_is_dialled_at_the_address_it_was_checked_at() {
    let server = echo().await;
    let proxy = proxy(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]).await;

    let (mut stream, code) = socks(&proxy, CONNECT, NAME, server.port()).await;

    assert_eq!(code, SUCCEEDED);
    assert!(echoes(&mut stream).await);
}

#[test_case(vec![PRIVATE] ; "a_private_answer")]
#[test_case(vec![PUBLIC, PRIVATE] ; "one_private_answer_among_public_ones")]
#[test_case(Vec::new() ; "no_answer")]
#[tokio::test]
async fn a_name_with_an_answer_the_rules_refuse_is_never_dialled(answers: Vec<IpAddr>) {
    let proxy = proxy(answers).await;

    let (_, code) = socks(&proxy, CONNECT, NAME, 80).await;

    assert_eq!(code, NOT_ALLOWED);
}

#[tokio::test]
async fn a_refused_address_sees_no_connection() {
    let listener = net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let proxy = PolicyProxy::bind(PolicyProxyRules {
        allowlist: PrivateAllowlist::default(),
        ..rules(Vec::new(), ProxyConfiguration::direct())
    })
    .await
    .unwrap();

    let (_, code) = socks(
        &proxy,
        CONNECT,
        "127.0.0.1",
        listener.local_addr().unwrap().port(),
    )
    .await;

    assert_eq!(code, NOT_ALLOWED);
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[tokio::test]
async fn a_closed_allowlist_refuses_what_it_lists() {
    let server = echo().await;
    let proxy = proxy(Vec::new()).await;
    proxy.admit_private(false);

    let (_, code) = socks(&proxy, CONNECT, "127.0.0.1", server.port()).await;

    assert_eq!(code, NOT_ALLOWED);
}

#[tokio::test]
async fn only_connect_is_served() {
    let proxy = proxy(Vec::new()).await;

    let (_, code) = socks(&proxy, BIND, "127.0.0.1", 80).await;

    assert_eq!(code, COMMAND_NOT_SUPPORTED);
}

/// An upstream HTTP proxy that answers one `CONNECT` and then echoes; its address and the head
/// it read.
async fn upstream() -> (SocketAddr, oneshot::Receiver<String>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, head) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !read.ends_with(b"\r\n\r\n") {
            let mut byte = [0; 1];
            stream.read_exact(&mut byte).await.unwrap();
            read.push(byte[0]);
        }
        let _ = sender.send(String::from_utf8(read).unwrap());
        stream
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .unwrap();
        let (mut reader, mut writer) = stream.split();
        let _ = tokio::io::copy(&mut reader, &mut writer).await;
    });
    (address, head)
}

#[tokio::test]
async fn through_an_upstream_the_name_goes_to_it_with_its_credentials() {
    let (address, head) = upstream().await;
    let upstream = ProxyConfiguration::from_values(
        None,
        None,
        Some(&format!("http://{UPSTREAM_USER}:pw@{address}")),
        None,
    )
    .unwrap();
    let proxy = PolicyProxy::bind(rules(Vec::new(), upstream))
        .await
        .unwrap();

    let (mut stream, code) = socks(&proxy, CONNECT, "example.com", 443).await;

    assert_eq!(code, SUCCEEDED);
    assert!(echoes(&mut stream).await);
    let head = head.await.unwrap();
    assert!(
        head.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(head.contains(UPSTREAM_AUTHORIZATION), "{head}");
}

#[tokio::test]
async fn through_an_upstream_a_private_literal_is_still_refused() {
    let (address, _head) = upstream().await;
    let upstream =
        ProxyConfiguration::from_values(None, None, Some(&format!("http://{address}")), None)
            .unwrap();
    let proxy = PolicyProxy::bind(rules(Vec::new(), upstream))
        .await
        .unwrap();

    let (_, code) = socks(&proxy, CONNECT, &PRIVATE.to_string(), 80).await;

    assert_eq!(code, NOT_ALLOWED);
}
