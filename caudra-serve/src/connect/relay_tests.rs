//! Connect end to end: a server's tunnel to an in-process relay on
//! loopback, with a fake DNS and a local CA, and browsers that reach the
//! server through it under the device's own name.

use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::ConnectConfig;
use caudra_relay::Limits;
use caudra_relay::testing::{TEST_DEVICE_ZONE, TestRelay, Topology};
use http::header::{HOST, ORIGIN};
use http::{Method, StatusCode};
use reqwest::{Client, RequestBuilder};
use rustls::ClientConfig;
use serde_json::{Value, json};
use test_case::test_case;
use tokio::runtime::{Builder, Runtime};

use super::limits::PER_NETWORK;
use super::{CONNECT_PATH, ConnectState, ConnectStatus, HTTPS_SCHEME, RelayNetwork};
use crate::Access;
use crate::auth::{FOREIGN_ORIGIN, TOO_MANY_SIGN_INS, UNKNOWN_HOST};
use crate::routes::{LOGIN_CODE_FIELD, LOGIN_PATH};
use crate::test_server::{PAGE_PATH, Reply, TestServer};

/// Long enough for the tunnel to come up and a certificate to be issued,
/// so a connect that never gets there fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RELAY_THREADS: usize = 2;
const HOST_PLACEHOLDER: &str = "{host}";
const OWN_ORIGIN: &str = "https://{host}";
const PLAIN_ORIGIN: &str = "http://{host}";
const FOREIGN_SITE: &str = "https://elsewhere.example";
const LAN_HOST: &str = "192.168.1.2:8080";
const LOOPBACK_HOST: &str = "127.0.0.1";
const LOCALHOST: &str = "localhost";
const WRONG_CODE: &str = "not-a-login-code";
const TOKEN_FIELD: &str = "token";
const NEVER_ONLINE: &str = "connect never came online";
const NEVER_CERTIFIED: &str = "connect never got its certificate";

/// A relay on loopback, on a runtime of its own, that servers reach and
/// browsers trust through [`LocalRelay::access`] and [`LocalRelay::browser`].
pub(crate) struct LocalRelay {
    relay: TestRelay,
    runtime: Runtime,
}

impl LocalRelay {
    pub(crate) fn start() -> Self {
        Self::start_in(Topology::Local)
    }

    fn start_in(topology: Topology) -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(RELAY_THREADS)
            .enable_all()
            .build()
            .unwrap();
        let relay = runtime
            .block_on(TestRelay::start_in(topology, Limits::default()))
            .unwrap();
        Self { relay, runtime }
    }

    /// A relay whose CA keeps every certificate order pending.
    pub(crate) fn holding_orders() -> Self {
        let relay = Self::start();
        relay.relay.issuer().hold_orders();
        relay
    }

    /// Where every name the relay serves is reached.
    pub(crate) fn addr(&self) -> SocketAddr {
        self.relay.addr()
    }

    /// Connect on, against this relay.
    pub(crate) fn access(&self) -> Access {
        Access {
            connect: Some(ConnectConfig {
                enabled: true,
                relay: self.relay.relay_url().clone(),
                device_zone: TEST_DEVICE_ZONE.to_owned(),
            }),
            connect_network: Some(RelayNetwork {
                roots_pem: Some(self.relay.root_pem().to_owned()),
                relay_address: Some(self.relay.addr()),
            }),
            ..Access::default()
        }
    }

    /// `hub`'s connect status, as the command line reads it.
    pub(crate) fn status(&self, hub: &TestServer) -> ConnectStatus {
        let secret = hub.server.secret().expose().to_owned();
        let reply = hub.send_without_origin(Method::GET, CONNECT_PATH, |request| {
            request.bearer_auth(secret)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    /// `hub`'s connect status once `wanted` holds, failing the test with
    /// `what` once [`WAIT`] has passed.
    fn until(
        &self,
        hub: &TestServer,
        what: &str,
        wanted: impl Fn(&ConnectStatus) -> bool,
    ) -> ConnectStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            let status = self.status(hub);
            if wanted(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "{what}: {status:?}");
            thread::sleep(POLL);
        }
    }

    /// The host `hub` is reached at once its tunnel is online.
    pub(crate) fn online(&self, hub: &TestServer) -> String {
        let status = self.until(hub, NEVER_ONLINE, |status| {
            status.state == ConnectState::Online
        });
        status.host.unwrap()
    }

    /// [`Self::online`], once a browser also trusts the certificate.
    fn certified(&self, hub: &TestServer) -> String {
        let status = self.until(hub, NEVER_CERTIFIED, |status| {
            status.state == ConnectState::Online && status.certificate_valid_until.is_some()
        });
        status.host.unwrap()
    }

    /// A browser that trusts the relay's CA alone, and finds `host` at the
    /// relay, as DNS would send it there.
    pub(crate) fn browser(&self, host: &str) -> Client {
        Client::builder()
            .tls_backend_preconfigured(ClientConfig::clone(&self.relay.client_config()))
            .resolve(host, self.relay.addr())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap()
    }

    pub(crate) fn browse(&self, request: RequestBuilder) -> reqwest::Result<Reply> {
        self.runtime.block_on(async {
            let response = request.send().await?;
            Ok(Reply {
                status: response.status(),
                headers: response.headers().clone(),
                body: response.text().await?,
            })
        })
    }
}

pub(crate) fn https_url(host: &str, path: &str) -> String {
    format!("{HTTPS_SCHEME}{host}{path}")
}

fn sign_in(relay: &LocalRelay, host: &str, origin: &str, code: &str) -> Reply {
    let request = relay
        .browser(host)
        .post(https_url(host, LOGIN_PATH))
        .header(ORIGIN, origin)
        .json(&json!({ LOGIN_CODE_FIELD: code }));
    relay.browse(request).unwrap()
}

#[test_case(Topology::Local ; "local_issuer")]
#[test_case(Topology::Split ; "split_issuer")]
fn a_browser_reaches_the_server_through_the_relay_under_a_ca_certificate(topology: Topology) {
    let relay = LocalRelay::start_in(topology);
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let reply = relay.browse(relay.browser(&host).get(https_url(&host, PAGE_PATH)));

    assert!(host.ends_with(&format!(".{TEST_DEVICE_ZONE}")), "{host}");
    let reply = reply.unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

#[test_case(OWN_ORIGIN, StatusCode::OK ; "its_own_https_origin")]
#[test_case(PLAIN_ORIGIN, StatusCode::FORBIDDEN ; "its_host_over_plain_http")]
#[test_case(FOREIGN_SITE, StatusCode::FORBIDDEN ; "another_site")]
fn signing_in_through_the_relay_needs_the_https_origin_of_its_host(
    origin: &str,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let origin = origin.replace(HOST_PLACEHOLDER, &host);

    let reply = sign_in(&relay, &host, &origin, &hub.login_code());

    assert_eq!(reply.status, expected, "{}", reply.body);
    if expected != StatusCode::OK {
        assert_eq!(reply.body, FOREIGN_ORIGIN);
        return;
    }
    let token: Value = serde_json::from_str(&reply.body).unwrap();
    let status = relay
        .browse(
            relay
                .browser(&host)
                .get(https_url(&host, CONNECT_PATH))
                .bearer_auth(token[TOKEN_FIELD].as_str().unwrap()),
        )
        .unwrap();
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
}

#[test_case(LAN_HOST ; "a_lan_address")]
#[test_case(LOOPBACK_HOST ; "loopback")]
#[test_case(LOCALHOST ; "localhost")]
fn the_tunnel_answers_no_host_but_its_own(field: &str) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let reply = relay
        .browse(
            relay
                .browser(&host)
                .get(https_url(&host, PAGE_PATH))
                .header(HOST, field),
        )
        .unwrap();

    assert_eq!(reply.status, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(reply.body, UNKNOWN_HOST);
}

/// Past the limit even a good code is refused through the tunnel, and stays
/// unspent for a sign-in that reaches the server directly.
#[test]
fn sign_ins_through_the_relay_stop_at_the_limit_for_one_network() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let origin = OWN_ORIGIN.replace(HOST_PLACEHOLDER, &host);
    for _ in 0..PER_NETWORK {
        let reply = sign_in(&relay, &host, &origin, WRONG_CODE);
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
    }
    let code = hub.login_code();

    let refused = sign_in(&relay, &host, &origin, &code);

    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.body, TOO_MANY_SIGN_INS);
    assert_eq!(hub.redeem(&code).status, StatusCode::OK);
}
