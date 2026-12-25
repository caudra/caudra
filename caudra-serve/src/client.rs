//! Calls the command line makes on the server a [`ServeRecord`] names: one
//! HTTP/1 request over the server's socket on Unix, or over its port on
//! Windows. No proxy applies and no redirect is followed. Agent browser
//! calls, restarts, and stops also reach the `caudra node` a `NodeRecord`
//! names.

use std::error::Error;
use std::io;
#[cfg(any(windows, test))]
use std::net::IpAddr;
#[cfg(unix)]
use std::path::Path;
use std::time::Duration;

use axum::body::{self, Body, Bytes};
use caudra_agent::peers::mail::{CommandAnswer, MailCommand};
use caudra_storage::id::{MailTokenId, SessionId, SessionRef};
#[cfg(caudra_computers)]
use http::header::IF_MATCH;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use http::{Method, Request};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
#[cfg(unix)]
use rustix::process::geteuid;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(windows)]
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::runtime::{Builder, Runtime};
use tokio::time;

use crate::auth::{LOCALHOST, PairingId, PairingState, Secret};
use crate::connect::ConnectStatus;
use crate::connect::api::{CONNECT_PATH, ConnectChange};
#[cfg(windows)]
use crate::instance::ServerUrl;
use crate::link::{
    INVITATIONS_PATH, NODES_PATH, NodeChange, NodeInvitation, NodeView, SESSION_HEADER, node_path,
    node_remove_path,
};
use crate::mail_tokens::{
    COMMAND_PATH, ChangeToken, CreateToken, CreatedToken, TOKEN_PATH, TOKENS_PATH, TokenView,
};
use crate::node::{NODES_PREFIX, SELF_PREFIX};
use crate::pairing::{PAIRING_WAIT, pairing_path};
use crate::restart::RESTART_PATH;
use crate::routes::{INFO_PATH, LOGIN_CODE_PATH, LoginCodeReply, SHUTDOWN_PATH};
use crate::session_hosts::{HostRequest, SESSION_HOSTS_PATH};
use crate::take_over::{TAKE_OVER_PATH, TakeOverRequest};
use crate::{ServeError, ServeRecord};

const MAX_REPLY_BYTES: usize = 4096;
/// A list of nodes, within the registry's own limit and what each node's
/// processes add to it.
const MAX_NODES_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// A screenshot comes back whole, in base64.
pub(crate) const MAX_AGENT_REPLY_BYTES: usize = 64 * 1024 * 1024;
const APPLICATION_JSON: &str = "application/json";
const MAX_MAIL_REPLY_BYTES: usize = 16 * 1024 * 1024;
/// How long past the server's own wait a watch may take to answer.
const PAIRING_SLACK: Duration = Duration::from_secs(5);

pub struct Client {
    runtime: Runtime,
}

/// A Caudra process of this machine and this user that a record names, and
/// how a client reaches it with the record's secret.
pub(crate) trait Endpoint {
    fn pid(&self) -> u32;
    fn secret(&self) -> &Secret;
    #[cfg(unix)]
    fn socket(&self) -> &Path;
    #[cfg(windows)]
    fn url(&self) -> &ServerUrl;
}

#[derive(Deserialize)]
struct ServerPid {
    pid: u32,
}

impl Client {
    pub fn new() -> Result<Self, ServeError> {
        Ok(Self {
            runtime: Builder::new_current_thread().enable_all().build()?,
        })
    }

    pub(crate) fn ping(&self, record: &ServeRecord, timeout: Duration) -> Result<(), ServeError> {
        let reply = self.send(
            record,
            Method::GET,
            INFO_PATH,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )?;
        let ServerPid { pid } = parse(record, &reply)?;
        if pid != record.pid {
            return Err(ServeError::Impostor {
                recorded: record.pid,
                answered: pid,
            });
        }
        Ok(())
    }

    pub(crate) fn login_code(
        &self,
        record: &ServeRecord,
        timeout: Duration,
    ) -> Result<LoginCodeReply, ServeError> {
        let reply = self.post(
            record,
            LOGIN_CODE_PATH,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    /// What became of the login code `pairing` names, once it settles or
    /// the server's wait runs out.
    pub(crate) fn pairing(
        &self,
        record: &ServeRecord,
        pairing: &PairingId,
    ) -> Result<PairingState, ServeError> {
        let reply = self.send(
            record,
            Method::GET,
            &pairing_path(pairing),
            Body::empty(),
            MAX_REPLY_BYTES,
            PAIRING_WAIT + PAIRING_SLACK,
        )?;
        parse(record, &reply)
    }

    /// A fresh invitation that pairs one node with the server.
    pub(crate) fn invite_node(
        &self,
        record: &ServeRecord,
        timeout: Duration,
    ) -> Result<NodeInvitation, ServeError> {
        let reply = self.post(
            record,
            INVITATIONS_PATH,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub(crate) fn nodes(
        &self,
        record: &ServeRecord,
        timeout: Duration,
    ) -> Result<Vec<NodeView>, ServeError> {
        let reply = self.send(
            record,
            Method::GET,
            NODES_PATH,
            Body::empty(),
            MAX_NODES_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub(crate) fn revoke_node(
        &self,
        record: &ServeRecord,
        id: &str,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        self.send(
            record,
            Method::DELETE,
            &node_path(id),
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )
        .map(drop)
    }

    pub(crate) fn remove_node(
        &self,
        record: &ServeRecord,
        id: &str,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        self.send(
            record,
            Method::POST,
            &node_remove_path(id),
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )
        .map(drop)
    }

    pub(crate) fn change_node(
        &self,
        record: &ServeRecord,
        id: &str,
        change: &NodeChange,
        timeout: Duration,
    ) -> Result<NodeView, ServeError> {
        let body = serde_json::to_vec(change).map_err(failed(record))?;
        let reply = self.send(
            record,
            Method::PATCH,
            &node_path(id),
            Body::from(body),
            MAX_NODES_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    /// Reads or changes the server's `caudra connect` with `method` on `path`.
    pub(crate) fn connect(
        &self,
        record: &ServeRecord,
        method: Method,
        path: &str,
        timeout: Duration,
    ) -> Result<ConnectStatus, ServeError> {
        let reply = self.send(
            record,
            method,
            path,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub(crate) fn connect_change(
        &self,
        record: &ServeRecord,
        change: &ConnectChange,
        timeout: Duration,
    ) -> Result<ConnectStatus, ServeError> {
        let body = serde_json::to_vec(change).map_err(failed(record))?;
        let reply = self.post(
            record,
            CONNECT_PATH,
            Body::from(body),
            MAX_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    /// Asks the server or node to stop. It answers before it winds down, so
    /// wait for its lock to learn when it is gone.
    pub(crate) fn shutdown(
        &self,
        record: &impl Endpoint,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        self.post(
            record,
            SHUTDOWN_PATH,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )
        .map(drop)
    }

    /// Asks the server or node to restart in place. It answers before it
    /// winds down, or refuses when the binary it would start does not run.
    pub(crate) fn restart(
        &self,
        record: &impl Endpoint,
        migrate: bool,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        let consent = migrate.then(|| format!("{RESTART_PATH}?migrate=true"));
        let path = consent.as_deref().unwrap_or(RESTART_PATH);
        self.post(record, path, Body::empty(), MAX_REPLY_BYTES, timeout)
            .map(drop)
    }

    /// Runs one agent call, posted to `path` below `node` of the process `record` names, for
    /// `session` when it names the one whose lease this process holds, dropping the request once
    /// `cancelled` resolves, which ends that process's work on it.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn agent_call<R: DeserializeOwned>(
        &self,
        record: &impl Endpoint,
        node: &str,
        path: &str,
        call: &impl Serialize,
        session: Option<&str>,
        timeout: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> Result<R, ServeError> {
        let body = serde_json::to_vec(call).map_err(failed(record))?;
        let path = format!("{NODES_PREFIX}{node}{path}");
        let body = Body::from(body);
        let exchanged = exchange(
            record,
            Method::POST,
            &path,
            body,
            session.map(|session| (SESSION_HEADER, session.to_owned())),
            MAX_AGENT_REPLY_BYTES,
        );
        let reply = self.runtime.block_on(async {
            tokio::select! {
                exchanged = time::timeout(timeout, exchanged) => {
                    exchanged.unwrap_or_else(|elapsed| Err(unreachable(record, elapsed.into())))
                }
                () = cancelled => Err(unreachable(record, io::ErrorKind::Interrupted.into())),
            }
        })?;
        parse(record, &reply)
    }

    /// Asks the server to take over `session` from the terminal holding it, as `request` says.
    pub(crate) fn take_over(
        &self,
        record: &ServeRecord,
        session: SessionId,
        request: &TakeOverRequest,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        let body = serde_json::to_vec(request).map_err(failed(record))?;
        let path = TAKE_OVER_PATH.replace("{id}", &SessionRef::from(session).to_string());
        self.post(
            record,
            &format!("{SELF_PREFIX}{path}"),
            Body::from(body),
            MAX_REPLY_BYTES,
            timeout,
        )
        .map(drop)
    }

    /// Lists the session hosts with no `request`, else acts on them as it
    /// says.
    pub fn session_hosts(
        &self,
        record: &ServeRecord,
        request: Option<&HostRequest>,
        timeout: Duration,
    ) -> Result<Value, ServeError> {
        let method = if request.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        self.json(record, method, SESSION_HOSTS_PATH, request, timeout)
    }

    pub fn mail_command(
        &self,
        record: &ServeRecord,
        command: &MailCommand,
        timeout: Duration,
    ) -> Result<CommandAnswer, ServeError> {
        let body = serde_json::to_vec(command).map_err(failed(record))?;
        let reply = self.post(
            record,
            COMMAND_PATH,
            Body::from(body),
            MAX_MAIL_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub fn mail_tokens(
        &self,
        record: &ServeRecord,
        timeout: Duration,
    ) -> Result<Vec<TokenView>, ServeError> {
        let reply = self.send(
            record,
            Method::GET,
            TOKENS_PATH,
            Body::empty(),
            MAX_MAIL_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub fn create_mail_token(
        &self,
        record: &ServeRecord,
        request: &CreateToken,
        timeout: Duration,
    ) -> Result<CreatedToken, ServeError> {
        let body = serde_json::to_vec(request).map_err(failed(record))?;
        let reply = self.post(
            record,
            TOKENS_PATH,
            Body::from(body),
            MAX_MAIL_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub fn change_mail_token(
        &self,
        record: &ServeRecord,
        id: &MailTokenId,
        change: &ChangeToken,
        timeout: Duration,
    ) -> Result<TokenView, ServeError> {
        let body = serde_json::to_vec(change).map_err(failed(record))?;
        let path = TOKEN_PATH.replace("{id}", &id.to_string());
        let reply = self.send(
            record,
            Method::PATCH,
            &path,
            Body::from(body),
            MAX_MAIL_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    pub fn revoke_mail_token(
        &self,
        record: &ServeRecord,
        id: &MailTokenId,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        let path = TOKEN_PATH.replace("{id}", &id.to_string());
        self.send_empty(record, Method::DELETE, &path, timeout)
    }

    /// Sends `method` to `path` with no body, ignoring the reply's.
    pub(crate) fn send_empty(
        &self,
        record: &ServeRecord,
        method: Method,
        path: &str,
        timeout: Duration,
    ) -> Result<(), ServeError> {
        self.send(
            record,
            method,
            path,
            Body::empty(),
            MAX_REPLY_BYTES,
            timeout,
        )
        .map(drop)
    }

    /// Sends `body` as JSON with `method` to `path`, and reads the JSON reply.
    pub(crate) fn json<T: DeserializeOwned, B: Serialize>(
        &self,
        record: &ServeRecord,
        method: Method,
        path: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<T, ServeError> {
        self.json_with(record, method, path, None, body, timeout)
    }

    /// Sends `body` as JSON with `method` to `path`, which the server refuses unless what it
    /// changes is still at `revision`, and reads the JSON reply.
    #[cfg(caudra_computers)]
    pub(crate) fn json_at<T: DeserializeOwned, B: Serialize>(
        &self,
        record: &ServeRecord,
        method: Method,
        path: &str,
        revision: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<T, ServeError> {
        let tag = (IF_MATCH.as_str(), format!("\"{revision}\""));
        self.json_with(record, method, path, Some(tag), body, timeout)
    }

    fn json_with<T: DeserializeOwned, B: Serialize>(
        &self,
        record: &ServeRecord,
        method: Method,
        path: &str,
        header: Option<(&str, String)>,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<T, ServeError> {
        let body = match body {
            Some(body) => Body::from(serde_json::to_vec(body).map_err(failed(record))?),
            None => Body::empty(),
        };
        let reply = self.exchange_within(
            record,
            method,
            path,
            body,
            header,
            MAX_MAIL_REPLY_BYTES,
            timeout,
        )?;
        parse(record, &reply)
    }

    fn post(
        &self,
        record: &impl Endpoint,
        path: &str,
        body: Body,
        max_reply: usize,
        timeout: Duration,
    ) -> Result<Bytes, ServeError> {
        self.send(record, Method::POST, path, body, max_reply, timeout)
    }

    fn send(
        &self,
        record: &impl Endpoint,
        method: Method,
        path: &str,
        body: Body,
        max_reply: usize,
        timeout: Duration,
    ) -> Result<Bytes, ServeError> {
        self.exchange_within(record, method, path, body, None, max_reply, timeout)
    }

    #[expect(clippy::too_many_arguments)]
    fn exchange_within(
        &self,
        record: &impl Endpoint,
        method: Method,
        path: &str,
        body: Body,
        header: Option<(&str, String)>,
        max_reply: usize,
        timeout: Duration,
    ) -> Result<Bytes, ServeError> {
        self.runtime.block_on(async {
            time::timeout(
                timeout,
                exchange(record, method, path, body, header, max_reply),
            )
            .await
            .unwrap_or_else(|elapsed| Err(unreachable(record, elapsed.into())))
        })
    }
}

fn parse<T: DeserializeOwned>(record: &impl Endpoint, reply: &[u8]) -> Result<T, ServeError> {
    serde_json::from_slice(reply).map_err(|source| ServeError::Reply {
        pid: record.pid(),
        source,
    })
}

async fn exchange(
    record: &impl Endpoint,
    method: Method,
    path: &str,
    body: Body,
    header: Option<(&str, String)>,
    max_reply: usize,
) -> Result<Bytes, ServeError> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, LOCALHOST)
        .header(AUTHORIZATION, record.secret().bearer())
        .header(CONTENT_TYPE, APPLICATION_JSON);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    let request = request.body(body).map_err(failed(record))?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(connect(record).await?))
        .await
        .map_err(failed(record))?;
    tokio::spawn(connection);
    let response = sender.send_request(request).await.map_err(failed(record))?;
    let status = response.status();
    let reply = body::to_bytes(Body::new(response.into_body()), max_reply).await;
    if !status.is_success() {
        return Err(ServeError::Refused {
            pid: record.pid(),
            status,
            said: reply
                .map(|said| String::from_utf8_lossy(&said).trim_end().to_owned())
                .unwrap_or_default(),
        });
    }
    reply.map_err(failed(record))
}

/// Sends nothing to a socket another user serves, whatever its path's owner.
#[cfg(unix)]
async fn connect(record: &impl Endpoint) -> Result<UnixStream, ServeError> {
    let stream = UnixStream::connect(record.socket())
        .await
        .map_err(|source| unreachable(record, source))?;
    let uid = stream
        .peer_cred()
        .map_err(|source| unreachable(record, source))?
        .uid();
    if uid != geteuid().as_raw() {
        return Err(ServeError::NotYours {
            path: record.socket().to_owned(),
            uid,
        });
    }
    Ok(stream)
}

/// Sends the secret only to an address of this machine as it is now: one
/// it had when the server started may since belong to another machine.
#[cfg(windows)]
async fn connect(record: &impl Endpoint) -> Result<TcpStream, ServeError> {
    let addr = record.url().addr();
    let interfaces = || {
        Ok(if_addrs::get_if_addrs()?
            .into_iter()
            .map(|interface| interface.ip()))
    };
    if !is_this_machine(addr.ip(), interfaces).map_err(|source| unreachable(record, source))? {
        return Err(ServeError::NotThisMachine {
            pid: record.pid(),
            addr,
        });
    }
    TcpStream::connect(addr)
        .await
        .map_err(|source| unreachable(record, source))
}

/// Whether `ip` is a loopback address or one of the addresses `interfaces`
/// lists, which it asks for only when `ip` is not loopback, so a loopback
/// server is reached however the listing fares.
#[cfg(any(windows, test))]
fn is_this_machine<I: IntoIterator<Item = IpAddr>>(
    ip: IpAddr,
    interfaces: impl FnOnce() -> io::Result<I>,
) -> io::Result<bool> {
    if ip.is_loopback() {
        return Ok(true);
    }
    Ok(interfaces()?.into_iter().any(|interface| interface == ip))
}

fn unreachable(record: &impl Endpoint, source: io::Error) -> ServeError {
    ServeError::Unreachable {
        pid: record.pid(),
        source,
    }
}

fn failed<E: Into<Box<dyn Error + Send + Sync>>>(
    record: &impl Endpoint,
) -> impl Fn(E) -> ServeError + '_ {
    move |error| unreachable(record, io::Error::other(error))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use test_case::test_case;

    use super::*;

    const CURRENT_ADDRESS: &str = "10.0.58.22";
    const FORMER_ADDRESS: &str = "10.0.58.23";
    const NO_LISTING: &str = "the interfaces could not be listed";

    #[test_case(Ipv4Addr::LOCALHOST.into(), true ; "ipv4_loopback")]
    #[test_case(Ipv6Addr::LOCALHOST.into(), true ; "ipv6_loopback")]
    #[test_case(CURRENT_ADDRESS.parse().unwrap(), true ; "current_address")]
    #[test_case(FORMER_ADDRESS.parse().unwrap(), false ; "address_this_machine_no_longer_has")]
    fn secret_goes_only_to_this_machine(ip: IpAddr, sent: bool) {
        let interfaces = || Ok([CURRENT_ADDRESS.parse().unwrap()]);

        assert_eq!(is_this_machine(ip, interfaces).unwrap(), sent);
    }

    #[test_case(Ipv4Addr::LOCALHOST.into(), Some(true) ; "loopback_lists_nothing")]
    #[test_case(CURRENT_ADDRESS.parse().unwrap(), None ; "another_address_needs_the_list")]
    fn only_an_address_besides_loopback_lists_the_interfaces(ip: IpAddr, known: Option<bool>) {
        let unlisted = || Err::<[IpAddr; 0], _>(io::Error::other(NO_LISTING));

        assert_eq!(is_this_machine(ip, unlisted).ok(), known);
    }
}

#[cfg(all(test, caudra_computers))]
mod session_tests {
    use caudra_storage::sessions::{SessionDatabase, SessionLease};
    use caudra_storage::spaces::{GENERAL, NewSpace};
    use http::StatusCode;

    use super::*;
    use crate::agents::MESSAGING_STATUS_PATH;
    use crate::link::local_hub;
    use crate::test_server::TestServer;

    const SPACE: &str = "Release";
    const TESTER: &str = "tester";
    const REPLY_WITHIN: Duration = Duration::from_secs(20);

    #[test]
    fn a_session_manages_messaging_only_while_general_is_the_only_space() {
        let server = TestServer::start_claimed();
        let session = SessionId::generate();
        let _lease = SessionLease::acquire(&server.state_dir, session).unwrap();
        let record = local_hub(&server.state_dir).unwrap().unwrap();
        let client = Client::new().unwrap();
        let status = || {
            client.json_with::<Value, ()>(
                &record,
                Method::GET,
                MESSAGING_STATUS_PATH,
                Some((SESSION_HEADER, session.to_string())),
                None,
                REPLY_WITHIN,
            )
        };
        assert!(status().is_ok());

        let space = NewSpace {
            name: SPACE.into(),
            parent: GENERAL,
            limits: Default::default(),
            default_mode: None,
        };
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .spaces()
            .create(space, TESTER)
            .unwrap();

        assert!(matches!(
            status(),
            Err(ServeError::Refused {
                status: StatusCode::FORBIDDEN,
                ..
            })
        ));
    }
}
