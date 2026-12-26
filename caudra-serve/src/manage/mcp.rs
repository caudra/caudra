//! `manage/mcp`: the MCP servers of the node's global `mcp.toml`, which `/mcp`
//! in its TUI and `caudra mcp` edit, and the servers of the projects it lists,
//! which only the node changes. `GET manage/mcp` lists them as written, `PUT`
//! and `DELETE manage/mcp/{name}` save and remove one, `PATCH` turns one on or
//! off, and `POST manage/mcp/{name}/reconnect` restarts it in every running
//! session. `POST manage/mcp/{name}/auth` begins an OAuth sign-in whose
//! redirect a person pastes into `POST manage/mcp/{name}/auth/{flow}/finish`,
//! and `DELETE manage/mcp/{name}/auth` signs out. Each write names the revision
//! it read in `If-Match`, and the sessions this process runs read the file
//! again once it is saved. What a server is sent goes one way: a write takes
//! it, and no answer or log carries it back.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as Segments, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::mcp::McpCommand;
use caudra_agent::mcp::config::{
    McpConfigSource, McpServerStatus, OauthClientConfig, RawHttpFields, RawServerConfig,
    RawStdioFields, RawTransport, Reviewed, parse_server, read_config, requires_project_trust,
    resolve_url_addresses, safe_review_url, transport_kind,
};
use caudra_agent::mcp::file::{
    McpFile, McpFileError, OauthEdit, Secret, ServerEdit, TransportEdit,
};
use caudra_agent::mcp::oauth::{
    AuthTarget, FinishError, PendingAuth, RedirectError, begin, paste_redirect_uri, shown_issuer,
};
use caudra_config::atomic_file::AtomicFileError;
use caudra_config::files::ENV;
use caudra_config::interpolation::{holds_reference, is_whole_reference};
use caudra_config::mcp::{DEFAULT_TIMEOUT_MS, MCP_FILE};
use caudra_config::migration::MigrationError;
use caudra_config::settings::Applies;
use caudra_config::{PROJECT_DIR, env_file_vars};
use caudra_link::identity::random_id;
use caudra_providers::provider_accounts::hub::{LentMcp, lent_mcp};
use caudra_storage::auth::{McpServerName, delete_mcp_auth, load_mcp_auth};
use caudra_storage::{StateDir, StorageError};
use futures_lite::future;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::runtime::Handle;
use tokio::task;
use tokio::time;
use url::{Host, Url};

use super::logins::Owner;
use super::settings::{INVALID_BODY_KIND, INVALID_KIND, KEYS_HEADER, KEYS_SEPARATOR, etag};
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::auth::Principal;
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};
use crate::projects::Projects;

pub(crate) const MCP_PATH: &str = "/manage/mcp";
pub(crate) const SERVER_PATH: &str = "/manage/mcp/{name}";
pub(crate) const RECONNECT_PATH: &str = "/manage/mcp/{name}/reconnect";
pub(crate) const AUTH_PATH: &str = "/manage/mcp/{name}/auth";
pub(crate) const FINISH_PATH: &str = "/manage/mcp/{name}/auth/{flow}/finish";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "mcp.read";
pub(super) const WRITE_OPERATION: &str = "mcp.write";
pub(super) const AUTH_OPERATION: &str = "mcp.auth";
const ENABLED_FIELD: &str = "enabled";
const TIMEOUT_FIELD: &str = "timeout";
const COMMAND_FIELD: &str = "command";
const ENVIRONMENT_FIELD: &str = "environment";
const URL_FIELD: &str = "url";
const HEADERS_FIELD: &str = "headers";
const OAUTH_FIELD: &str = "oauth";
const CLIENT_SECRET_FIELD: &str = "client_secret";
/// The fields a save names to the hub's audit, never with their values.
pub(super) const WRITE_FIELDS: [&str; 7] = [
    ENABLED_FIELD,
    TIMEOUT_FIELD,
    COMMAND_FIELD,
    ENVIRONMENT_FIELD,
    URL_FIELD,
    HEADERS_FIELD,
    OAUTH_FIELD,
];
const AUTHORIZATION_HEADER: &str = "authorization";
/// Stands in for a URL written as a reference when a save is checked, since
/// only the node knows where it leads.
const REFERENCED_URL: &str = "https://reference.invalid/";
const MAX_ENTRIES: usize = 64;
const MAX_COMMAND_PARTS: usize = 64;
const MAX_VALUE_BYTES: usize = 8 * 1024;
const MAX_URL_BYTES: usize = 2 * 1024;
/// The projects whose servers one read lists, so a node with many stays quick.
const MAX_PROJECTS: usize = 64;
/// The sign-ins one node holds or begins at once.
const MAX_SIGN_INS: usize = 8;
/// The longest command argument a read shows.
const MAX_SHOWN_ARGUMENT_BYTES: usize = 256;
/// Stands in for a command argument a read does not show.
const OMITTED: &str = "…";
/// What a shown program or path holds besides ASCII letters and digits.
const PLAIN_PUNCTUATION: &[u8] = b"/._-@~+";
const HTTP_SCHEME: &str = "http";
const HTTPS_SCHEME: &str = "https";
/// How often held sign-ins are swept, with or without requests.
const SWEEP_EVERY: Duration = Duration::from_secs(30);
const CONNECTED: &str = "connected";
const CONNECTING: &str = "connecting";
const AWAITING_TRUST: &str = "awaiting_trust";
const DISABLED: &str = "disabled";
const FAILED: &str = "failed";
const NEEDS_AUTH: &str = "needs_auth";
const REFUSED: &str = "refused";
const UNREADABLE_PROBLEM: &str = "unreadable";
const OUTSIDE_ROOTS_PROBLEM: &str = "outside_roots";
const REVISION_REQUIRED: &str = "Send the revision the MCP servers were read at in If-Match";
const STALE: &str =
    "The MCP servers changed since they were read. Read them again and make the change again";
const NO_CONFIG_DIRECTORY: &str =
    "This node cannot resolve its configuration directory, so it has no global mcp.toml";
const NO_CONFIG_DIRECTORY_KIND: &str = "no_config_directory";
const UNKNOWN_SERVER: &str = "This node's global mcp.toml has no server of that name";
const UNKNOWN_SERVER_KIND: &str = "unknown_server";
const INVALID_SERVER: &str = "Send the server's command, or its url";
const INVALID_TOGGLE: &str = "Send {\"enabled\": true} or {\"enabled\": false}";
const INVALID_FINISH: &str = "Send {\"redirect_url\": ...}";
const COMMAND_OR_URL: &str = "Send a command or a url, not both";
const ENVIRONMENT_FOR_STDIO: &str = "Only a server with a command takes environment variables";
const HEADERS_FOR_HTTP: &str = "Only a server with a url takes headers and an OAuth client";
const INVALID_NAME: &str =
    "Environment variable and header names must be plain names, and header values one line";
const TOO_LARGE: &str = "This server is larger than a node takes from the web: at most 64 variables, headers or command parts, 8 KiB per value and 2 KiB per URL";
const TOO_LARGE_KIND: &str = "too_large";
const INVALID_URL: &str = "Send an http or https address with a host, and without a user name, password, query or fragment. A secret the address must carry goes in a reference the node writes";
const COMMAND_REQUIRED: &str =
    "Enter the command again. Only a server that runs one keeps its saved command";
const URL_REQUIRED: &str =
    "Enter the address again. Only a server with a url keeps its saved address";
const REFERENCE_REFUSED: &str = "An {env:} or {file:} reference reads the node's environment or files, so only the node writes a new one. Enter the value itself, or edit mcp.toml on the node";
const REFERENCE_REFUSED_KIND: &str = "reference_refused";
const SECRET_REQUIRED_KIND: &str = "secret_required";
const PLAIN_HTTP: &str = "This address sends requests and their headers without encryption. Allow plain HTTP to save it, and only over a network you trust";
const PLAIN_HTTP_KIND: &str = "plain_http";
const PENDING: &str =
    "This node's mcp.toml waits for a format upgrade. Run caudra once on the node, then try again";
const PENDING_KIND: &str = "migration_pending";
const UNREADABLE: &str = "This node's global mcp.toml does not load, so its servers cannot be changed here. Fix it on the node";
const UNREADABLE_KIND: &str = "mcp_unreadable";
const LOCK_UNAVAILABLE: &str =
    "This node could not lock its mcp.toml against other editors, so nothing was saved. Try again";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "MCP change not saved";
const NOT_HTTP: &str = "Only a server with a url signs in";
const NOT_HTTP_KIND: &str = "not_http";
const STATIC_AUTHORIZATION: &str = "This server sends an Authorization header of its own, which takes the place of a sign-in. Remove the header to sign in";
const STATIC_AUTHORIZATION_KIND: &str = "static_authorization";
const REFERENCE: &str = "An {env:} or {file:} reference in this node's mcp.toml does not expand there. Fix it on the node";
const REFERENCE_KIND: &str = "reference";
const BEGIN_FAILED: &str = "The server's sign-in could not begin. Check its address, or sign in on the node with caudra mcp auth";
const FINISH_FAILED: &str = "The authorization server did not accept the sign-in. Begin it again";
const SIGN_IN_FAILED_KIND: &str = "sign_in_failed";
const URL_HAS_CREDENTIALS: &str = "This server's address carries a user name, password or query, which a sign-in sends on to the authorization server. Sign in on the node with caudra mcp auth";
const URL_HAS_CREDENTIALS_KIND: &str = "url_has_credentials";
const URL_REFERENCE: &str = "This server's address reads an {env:} or {file:} reference, which a sign-in in the browser would show. Sign in on the node with caudra mcp auth";
const URL_REFERENCE_KIND: &str = "url_reference";
const BEGINNING: &str = "A sign-in to this server is beginning. Wait for it, then try again";
const BEGINNING_KIND: &str = "sign_in_beginning";
const SIGN_IN_BUSY: &str = "This server's sign-in is being renewed or saved. Try again";
const REMOVED_SIGN_IN_BUSY: &str =
    "The server was removed, but its sign-in is in use. Remove it again to sign it out";
const RETRY_KIND: &str = "retry";
const REMOVED_SIGN_IN_STAYS: &str =
    "The server was removed, but its sign-in was not. Remove it again to sign it out";
const PARTLY_REMOVED_KIND: &str = "partly_removed";
const TOO_MANY: &str = "Too many MCP sign-ins are open on this node. Finish one first";
const TOO_MANY_KIND: &str = "too_many_sign_ins";
const UNKNOWN_SIGN_IN: &str = "No sign-in with this id is waiting here";
const UNKNOWN_SIGN_IN_KIND: &str = "unknown_sign_in";
const SERVER_CHANGED: &str =
    "The server or its sign-in changed since this sign-in began. Begin it again";
const SERVER_CHANGED_KIND: &str = "server_changed";
const EXPIRED: &str = "The sign-in expired. Begin it again";
const EXPIRED_KIND: &str = "expired";
const SPENT: &str = "The sign-in already used its code. Begin it again";
const SPENT_KIND: &str = "spent";
const DENIED: &str = "The authorization server refused the sign-in. Begin it again";
const DENIED_KIND: &str = "denied";
const REDIRECT_KIND: &str = "redirect";
const PANICKED: &str = "an MCP request did not finish";

/// Where each running session stands with one server, by how many are there.
type Live = BTreeMap<&'static str, usize>;

#[derive(Serialize)]
struct McpReply {
    revision: String,
    /// When a change reaches running sessions.
    applies: Applies,
    servers: Vec<Listed>,
    projects: Vec<ProjectListed>,
    /// Projects past [`MAX_PROJECTS`], whose servers are not listed.
    projects_omitted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    lent: Option<LentListed>,
    #[serde(flatten)]
    running: Reached,
}

/// The servers the hub that manages this node lends it, which no write here
/// changes, and those it lends that this node refused.
#[derive(Serialize)]
struct LentListed {
    hub: String,
    servers: Vec<LentServer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    refused: Vec<RefusedLent>,
}

#[derive(Serialize)]
struct LentServer {
    name: String,
    /// Absent while the hub hides it, as it reads it from a variable or a
    /// file.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    url_hidden: bool,
    timeout: u64,
    live: Live,
}

#[derive(Serialize)]
struct RefusedLent {
    name: String,
    code: String,
}

/// The running sessions, and the sets of servers they hold, that a command
/// reached or a read found.
#[derive(Serialize, Default)]
struct Reached {
    sessions: usize,
    server_sets: usize,
}

/// A server of the global file as written. A value it sends is shown only
/// as the reference that reads it, and otherwise only as set.
#[derive(Serialize)]
struct Listed {
    name: String,
    enabled: bool,
    timeout: u64,
    transport: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    environment: Vec<Entry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    headers: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    oauth: Option<OauthListed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sign_in: Option<SignInState>,
    /// Whether the URL reads a reference. A sign-in from a browser would
    /// show what it reads, so only the node's own `caudra mcp auth` signs in.
    #[serde(skip_serializing_if = "is_false")]
    url_reference: bool,
    live: Live,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    #[serde(flatten)]
    value: Hidden,
}

/// A value that is set, with the reference that reads it when it is one.
#[derive(Serialize)]
struct Hidden {
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
}

#[derive(Serialize)]
struct OauthListed {
    client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_secret: Option<Hidden>,
    #[serde(skip_serializing_if = "Option::is_none")]
    callback_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    callback_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    callback_hostname: Option<String>,
}

/// Whether the node holds tokens for the server, never the tokens.
#[derive(Serialize)]
struct SignInState {
    signed_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
}

#[derive(Serialize)]
struct ProjectListed {
    root: String,
    servers: Vec<ProjectServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<&'static str>,
}

#[derive(Serialize)]
struct ProjectServer {
    name: String,
    enabled: bool,
    transport: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    environment: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    headers: Vec<String>,
    trust: Trust,
    /// The managing hub lends a server by its name, which runs in its
    /// place.
    #[serde(skip_serializing_if = "is_false")]
    replaced_by_hub: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Trust {
    NotRequired,
    Trusted,
    Untrusted,
    /// Whether it is needed turns on where the server's host name resolves
    /// when a session starts.
    Unknown,
}

/// A server as a form sends it. Never printed: it may hold secrets. A value
/// sent as `null` or blank keeps the one saved, only while the command or
/// URL it goes to stays, and a command or URL sent as `null` keeps the saved
/// one as written. `enabled` and `timeout` left out keep what is saved.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    command: Option<Option<Vec<String>>>,
    #[serde(default)]
    environment: BTreeMap<String, Option<String>>,
    #[serde(default, deserialize_with = "present")]
    url: Option<Option<String>>,
    #[serde(default)]
    headers: BTreeMap<String, Option<String>>,
    #[serde(default)]
    oauth: Option<OauthDraft>,
    /// Consent to plain HTTP to a host that is not loopback.
    #[serde(default)]
    allow_http: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OauthDraft {
    client_id: String,
    /// Absent for none, `null` or blank to keep the saved one.
    #[serde(default, deserialize_with = "present")]
    client_secret: Option<Option<String>>,
    #[serde(default)]
    callback_port: Option<u16>,
    #[serde(default)]
    callback_path: Option<String>,
    #[serde(default)]
    callback_hostname: Option<String>,
}

/// A field that was sent, as `null` when it is `None`.
pub(crate) fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    redirect_url: String,
}

#[derive(Serialize)]
struct Saved {
    revision: String,
    added: bool,
    applies: Applies,
    /// The running sessions told to read the file again.
    #[serde(flatten)]
    told: Reached,
}

#[derive(Serialize)]
struct Toggled {
    revision: String,
    enabled: bool,
    applies: Applies,
    #[serde(flatten)]
    told: Reached,
}

#[derive(Serialize)]
struct Removed {
    revision: String,
    signed_out: bool,
    applies: Applies,
    #[serde(flatten)]
    told: Reached,
}

#[derive(Serialize)]
struct Begun {
    flow: String,
    authorize_url: String,
    redirect_uri: String,
}

#[derive(Serialize)]
struct SignedIn {
    sign_in: SignInState,
    #[serde(flatten)]
    told: Reached,
}

#[derive(Serialize)]
struct SignedOut {
    signed_out: bool,
    #[serde(flatten)]
    told: Reached,
}

/// Why a request changed nothing.
enum Refusal {
    Stale,
    Unknown,
    NoConfigDirectory,
    Invalid(String),
    CommandRequired,
    UrlRequired,
    TooLarge,
    ReferenceRefused,
    SecretRequired {
        field: &'static str,
        name: String,
    },
    PlainHttp,
    NotHttp,
    StaticAuthorization,
    Reference,
    BeginFailed,
    UrlHasCredentials,
    UrlReference,
    Beginning,
    TooMany,
    UnknownSignIn,
    ServerChanged,
    SignInBusy,
    /// The server left the file, but its tokens stayed: `busy` while
    /// another holder had them.
    RemovedSignedIn {
        busy: bool,
    },
    Finish(FinishError),
    File(Box<McpFileError>),
    Managing(Box<ManageRefusal>),
    Failed(String),
}

impl From<McpFileError> for Refusal {
    fn from(error: McpFileError) -> Self {
        match error {
            McpFileError::Stale | McpFileError::File(AtomicFileError::Conflict { .. }) => {
                Self::Stale
            }
            McpFileError::Unknown(_) => Self::Unknown,
            McpFileError::NothingToKeep { field, name, .. } => Self::SecretRequired { field, name },
            error => Self::File(Box::new(error)),
        }
    }
}

/// One sign-in begun from a browser, waiting for its redirect. It answers
/// only whoever began it, and only for the server, URL and client it began
/// for.
struct SignIn {
    owner: Owner,
    server: String,
    url: String,
    client: Option<OauthClientConfig>,
    storage: StateDir,
    pending: PendingAuth,
}

#[derive(Default)]
struct Held {
    sign_ins: HashMap<String, Arc<SignIn>>,
    /// The servers whose sign-in is beginning, each holding a place.
    beginning: HashSet<String>,
    /// Whether a timer sweeps them, as it does while any is held.
    sweeping: bool,
}

impl Held {
    /// Drops every expired sign-in, and with it the verifier it waits with.
    fn sweep(&mut self) {
        self.sign_ins
            .retain(|_, sign_in| !sign_in.pending.expired());
    }
}

/// The MCP sign-ins a node holds, by an id only their owner learns, one per
/// server at most. The one held last for a server is its current one.
#[derive(Default)]
pub(crate) struct McpSignIns {
    held: Arc<Mutex<Held>>,
}

/// A place held for a sign-in while it begins, given back when dropped.
struct Beginning {
    held: Arc<Mutex<Held>>,
    server: String,
}

impl Drop for Beginning {
    fn drop(&mut self) {
        locked(&self.held).beginning.remove(&self.server);
    }
}

fn locked(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl McpSignIns {
    /// Holds a place for a sign-in to `server` before it does any work: one
    /// per server, and [`MAX_SIGN_INS`] on the node, counting those held.
    fn begin(&self, server: &str) -> Result<Beginning, Refusal> {
        let mut held = locked(&self.held);
        held.sweep();
        if held.beginning.contains(server) {
            return Err(Refusal::Beginning);
        }
        let others = held
            .sign_ins
            .values()
            .filter(|sign_in| sign_in.server != server)
            .count();
        if others + held.beginning.len() >= MAX_SIGN_INS {
            return Err(Refusal::TooMany);
        }
        held.beginning.insert(server.to_owned());
        Ok(Beginning {
            held: Arc::clone(&self.held),
            server: server.to_owned(),
        })
    }

    /// Holds `sign_in` in the place `_beginning` kept, in place of any other
    /// for its server, and sweeps on a timer from then on while any is held.
    fn hold(&self, _beginning: Beginning, sign_in: SignIn) -> Result<String, Refusal> {
        let id = random_id()
            .map_err(|error| Refusal::Failed(error.to_string()))?
            .to_string();
        let mut held = locked(&self.held);
        held.sign_ins
            .retain(|_, other| other.server != sign_in.server);
        held.sign_ins.insert(id.clone(), Arc::new(sign_in));
        if !held.sweeping
            && let Ok(runtime) = Handle::try_current()
        {
            held.sweeping = true;
            runtime.spawn(sweep_on_timer(Arc::downgrade(&self.held)));
        }
        Ok(id)
    }

    /// The sign-in `id` when `owner` began it for `server`. One that expired
    /// since the last sweep is still answered, once, so it reports so.
    fn owned(&self, id: &str, owner: &Owner, server: &str) -> Option<Arc<SignIn>> {
        let mut held = locked(&self.held);
        let owned = held
            .sign_ins
            .get(id)
            .filter(|sign_in| sign_in.owner == *owner && sign_in.server == server)
            .cloned();
        held.sweep();
        owned
    }

    /// Whether `id` is still the sign-in `server` waits for.
    fn current(&self, id: &str, server: &str) -> bool {
        locked(&self.held)
            .sign_ins
            .get(id)
            .is_some_and(|sign_in| sign_in.server == server)
    }

    fn end(&self, id: &str) {
        locked(&self.held).sign_ins.remove(id);
    }

    fn end_server(&self, server: &str) {
        locked(&self.held)
            .sign_ins
            .retain(|_, sign_in| sign_in.server != server);
    }
}

async fn sweep_on_timer(held: Weak<Mutex<Held>>) {
    loop {
        time::sleep(SWEEP_EVERY).await;
        let Some(held) = held.upgrade() else {
            return;
        };
        let mut held = locked(&held);
        held.sweep();
        if held.sign_ins.is_empty() {
            held.sweeping = false;
            return;
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(MCP_PATH, get(read))
        .route(SERVER_PATH, put(save).patch(toggle).delete(remove))
        .route(RECONNECT_PATH, post(reconnect))
        .route(AUTH_PATH, post(begin_sign_in).delete(sign_out))
        .route(FINISH_PATH, post(finish_sign_in))
}

/// The global `mcp.toml` beside the node's global `caudra.toml`.
fn global_file(state: &NodeState) -> Result<PathBuf, Refusal> {
    state
        .config_path
        .as_deref()
        .and_then(Path::parent)
        .map(|directory| directory.join(MCP_FILE))
        .ok_or(Refusal::NoConfigDirectory)
}

/// Tells every set of servers the running sessions hold `command`, and
/// answers how many sessions and sets took it.
async fn tell(state: &NodeState, command: impl Fn() -> McpCommand) -> Reached {
    let mut told = Reached::default();
    for set in state.host.mcp_servers().await {
        if set.handle.send(command()) {
            told.sessions += set.sessions;
            told.server_sets += 1;
        }
    }
    told
}

/// Has the running sessions read the global file again after a change,
/// and a hub that lends from it tell each node what it may use now.
async fn reread(state: &NodeState) -> Reached {
    if let Some(lending) = &state.hub_lending {
        lending.lending_changed();
    }
    tell(state, || McpCommand::Reread).await
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let (live, lent_live, running) = live(&state).await;
    let (storage, projects) = (state.state_dir.clone(), Arc::clone(&state.projects));
    blocking(move || {
        let lent = lent_mcp();
        let file = McpFile::load(&path)?;
        let written = file.servers()?;
        let expanded = read_config(&path, McpConfigSource::Global).ok().flatten();
        let servers = written
            .iter()
            .map(|(name, server)| {
                let expanded_url = expanded
                    .as_ref()
                    .and_then(|config| config.mcp.get(name))
                    .and_then(|server| match &server.transport {
                        RawTransport::Http(http) => Some(http.url.as_str()),
                        RawTransport::Stdio(_) => None,
                    });
                listed(name, server, expanded_url, &storage, &live)
            })
            .collect();
        let (mut projects, projects_omitted) = project_servers(&projects, &storage);
        for server in projects.iter_mut().flat_map(|project| &mut project.servers) {
            server.replaced_by_hub = lent.servers.iter().any(|lent| lent.name == server.name);
        }
        let revision = etag(file.revision());
        Ok(with_etag(
            &revision.clone(),
            Json(McpReply {
                revision,
                applies: Applies::Now,
                servers,
                projects,
                projects_omitted,
                lent: lent_listed(lent, &lent_live),
                running,
            }),
        ))
    })
    .await
}

/// Where the running sessions stand with each server of the global file,
/// and with each the managing hub lends, and how many run.
async fn live(state: &NodeState) -> (HashMap<String, Live>, HashMap<String, Live>, Reached) {
    let (mut global, mut lent): (HashMap<String, Live>, HashMap<String, Live>) = Default::default();
    let mut running = Reached::default();
    for set in state.host.mcp_servers().await {
        running.sessions += set.sessions;
        running.server_sets += 1;
        for info in &set.handle.reader().load().infos {
            let live = match info.review.config_source {
                McpConfigSource::Global => &mut global,
                McpConfigSource::Hub => &mut lent,
                McpConfigSource::Project | McpConfigSource::Runtime => continue,
            };
            *live
                .entry(info.name.clone())
                .or_default()
                .entry(live_state(&info.status))
                .or_default() += set.sessions;
        }
    }
    (global, lent, running)
}

/// What `lent` lists, `None` while no hub lends this node a server.
fn lent_listed(lent: LentMcp, live: &HashMap<String, Live>) -> Option<LentListed> {
    (!lent.servers.is_empty() || !lent.refused.is_empty()).then(|| LentListed {
        hub: lent.hub,
        servers: lent
            .servers
            .into_iter()
            .map(|server| LentServer {
                live: live.get(&server.name).cloned().unwrap_or_default(),
                url: server.url_mark.is_none().then(|| shown_url(&server.url)),
                url_hidden: server.url_mark.is_some(),
                timeout: server.timeout_ms,
                name: server.name,
            })
            .collect(),
        refused: lent
            .refused
            .into_iter()
            .map(|refused| RefusedLent {
                name: refused.name,
                code: refused.code,
            })
            .collect(),
    })
}

const fn live_state(status: &McpServerStatus) -> &'static str {
    match status {
        McpServerStatus::Running => CONNECTED,
        McpServerStatus::Connecting => CONNECTING,
        McpServerStatus::AwaitingTrust => AWAITING_TRUST,
        McpServerStatus::Disabled => DISABLED,
        McpServerStatus::Failed(_) => FAILED,
        McpServerStatus::NeedsAuth { .. } => NEEDS_AUTH,
        McpServerStatus::Refused => REFUSED,
    }
}

fn listed(
    name: &str,
    server: &RawServerConfig,
    expanded_url: Option<&str>,
    storage: &StateDir,
    live: &HashMap<String, Live>,
) -> Listed {
    let mut listed = Listed {
        name: name.to_owned(),
        enabled: server.enabled,
        timeout: server.timeout,
        transport: transport_kind(&server.transport),
        command: None,
        url: None,
        environment: Vec::new(),
        headers: Vec::new(),
        oauth: None,
        sign_in: None,
        url_reference: false,
        live: live.get(name).cloned().unwrap_or_default(),
    };
    match &server.transport {
        RawTransport::Stdio(stdio) => {
            listed.command = Some(command_summary(&stdio.command));
            listed.environment = entries(&stdio.environment);
        }
        RawTransport::Http(http) => {
            listed.url = Some(shown_url(&http.url));
            listed.headers = entries(&http.headers);
            listed.oauth = http.oauth.as_ref().map(|oauth| OauthListed {
                client_id: oauth.client_id.clone(),
                client_secret: oauth.client_secret.as_deref().map(hidden),
                callback_port: oauth.callback_port,
                callback_path: oauth.callback_path.clone(),
                callback_hostname: oauth.callback_hostname.clone(),
            });
            listed.url_reference = holds_reference(&http.url);
            let mut sign_in = sign_in_state(storage, name, expanded_url.unwrap_or(&http.url));
            if listed.url_reference {
                sign_in.issuer = None;
            }
            listed.sign_in = Some(sign_in);
        }
    }
    listed
}

/// `command` as a page shows it: the program's file name, then each argument
/// that is plainly a flag or a path, and [`OMITTED`] for any other, which
/// could carry a secret. Only for display: a save never takes it back.
fn command_summary(command: &[String]) -> Vec<String> {
    let Some((program, arguments)) = command.split_first() else {
        return Vec::new();
    };
    let program = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| plain(name));
    iter::once(program)
        .chain(arguments.iter().map(|argument| {
            Some(argument.as_str()).filter(|argument| flag(argument) || path(argument))
        }))
        .map(|shown| shown.unwrap_or(OMITTED).to_owned())
        .collect()
}

fn plain(text: &str) -> bool {
    text.len() <= MAX_SHOWN_ARGUMENT_BYTES
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || PLAIN_PUNCTUATION.contains(&byte))
}

/// A flag with no value, such as `-y` or `--stdio`.
fn flag(argument: &str) -> bool {
    argument
        .strip_prefix("--")
        .or_else(|| argument.strip_prefix('-'))
        .is_some_and(|name| {
            name.starts_with(|first: char| first.is_ascii_alphabetic())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// A path or package name, such as `./server.js` or `@scope/server`.
fn path(argument: &str) -> bool {
    argument.contains('/') && plain(argument)
}

/// A URL as written when it is one reference, else with what could carry a
/// secret redacted.
fn shown_url(written: &str) -> String {
    if is_whole_reference(written) {
        written.to_owned()
    } else {
        safe_review_url(written)
    }
}

fn hidden(value: &str) -> Hidden {
    Hidden {
        reference: is_whole_reference(value).then(|| value.to_owned()),
    }
}

fn entries(values: &HashMap<String, String>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = values
        .iter()
        .map(|(name, value)| Entry {
            name: name.clone(),
            value: hidden(value),
        })
        .collect();
    entries.sort_unstable_by(|first, second| first.name.cmp(&second.name));
    entries
}

fn sign_in_state(storage: &StateDir, name: &str, url: &str) -> SignInState {
    let stored = McpServerName::new(name)
        .ok()
        .and_then(|name| load_mcp_auth(storage, &name, url));
    let tokens = stored.as_ref().and_then(|data| data.tokens.as_ref());
    SignInState {
        signed_in: tokens.is_some(),
        issuer: stored
            .as_ref()
            .and_then(|data| data.issuer.as_deref())
            .and_then(shown_issuer),
        expires_at_ms: tokens.map(|tokens| tokens.expires),
    }
}

/// The servers of each listed project's `.caudra/mcp.toml`, as written, with
/// whether the node trusts them, and how many projects were left out.
fn project_servers(projects: &Projects, storage: &StateDir) -> (Vec<ProjectListed>, usize) {
    let listed = projects.list().unwrap_or_else(|error| {
        tracing::warn!(%error, "projects unreadable for the MCP servers");
        Vec::new()
    });
    let omitted = listed.len().saturating_sub(MAX_PROJECTS);
    let read = listed
        .iter()
        .take(MAX_PROJECTS)
        .filter_map(|project| project_listed(projects, storage, &project.root))
        .collect();
    (read, omitted)
}

fn project_listed(projects: &Projects, storage: &StateDir, root: &Path) -> Option<ProjectListed> {
    let directory = root.join(PROJECT_DIR);
    let path = directory.join(MCP_FILE);
    if let Err(error) = fs::symlink_metadata(&path)
        && error.kind() == ErrorKind::NotFound
    {
        return None;
    }
    let mut listed = ProjectListed {
        root: root.to_string_lossy().into_owned(),
        servers: Vec::new(),
        problem: None,
    };
    let resolved = match projects.roots() {
        Some(roots) => roots.resolve(&path),
        None => Some(path),
    };
    let Some(path) = resolved else {
        listed.problem = Some(OUTSIDE_ROOTS_PROBLEM);
        return Some(listed);
    };
    let Ok(mut servers) = McpFile::load(&path).and_then(|file| file.servers()) else {
        listed.problem = Some(UNREADABLE_PROBLEM);
        return Some(listed);
    };
    let reads_env = projects
        .roots()
        .is_none_or(|roots| roots.holds(&directory.join(ENV.name)));
    if reads_env {
        let env = env_file_vars(&directory);
        servers
            .values_mut()
            .for_each(|server| server.set_project_env(&env));
    }
    let canonical = root.canonicalize().ok();
    listed.servers = servers
        .iter()
        .map(|(name, server)| project_server(name, server, storage, canonical.as_deref()))
        .collect();
    Some(listed)
}

fn project_server(
    name: &str,
    server: &RawServerConfig,
    storage: &StateDir,
    root: Option<&Path>,
) -> ProjectServer {
    let trusted = || {
        root.is_some_and(|root| {
            Reviewed::of(server)
                .is_trusted(storage, root, name)
                .unwrap_or(false)
        })
    };
    let trust = if requires_project_trust(&server.transport) {
        if trusted() {
            Trust::Trusted
        } else {
            Trust::Untrusted
        }
    } else if names_an_address(&server.transport) {
        Trust::NotRequired
    } else if trusted() {
        Trust::Trusted
    } else {
        Trust::Unknown
    };
    let (command, url, environment, headers) = match &server.transport {
        RawTransport::Stdio(stdio) => (
            Some(command_summary(&stdio.command)),
            None,
            stdio.environment_names(),
            Vec::new(),
        ),
        RawTransport::Http(http) => (
            None,
            Some(safe_review_url(&http.url)),
            Vec::new(),
            sorted_names(&http.headers),
        ),
    };
    ProjectServer {
        name: name.to_owned(),
        enabled: server.enabled,
        transport: transport_kind(&server.transport),
        command,
        url,
        environment,
        headers,
        trust,
        replaced_by_hub: false,
    }
}

/// Whether `transport` reaches a server at an IP address it names, so a
/// session finds the trust it needs without resolving a host name.
fn names_an_address(transport: &RawTransport) -> bool {
    let RawTransport::Http(http) = transport else {
        return false;
    };
    Url::parse(&http.url).is_ok_and(|url| matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_))))
}

fn sorted_names(values: &HashMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = values.keys().cloned().collect();
    names.sort_unstable();
    names
}

async fn save(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Segments(name): Segments<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(draft) = serde_json::from_slice::<Draft>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_SERVER, INVALID_BODY_KIND);
    };
    let named = draft.fields();
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let saving = name.clone();
    let saved = task::spawn_blocking(move || {
        let file = McpFile::load(&path)?;
        if etag(file.revision()) != expected {
            return Err(Refusal::Stale);
        }
        let saved_url = || expanded_url(&path, &saving);
        let edit = resolve(&saving, draft, file.servers()?.get(&saving), saved_url)?;
        guarded(&guard, || {
            Ok(McpFile::put(&path, file.revision(), &saving, &edit)?)
        })
    })
    .await;
    let response = match settled(saved) {
        Ok((added, revision)) => {
            tracing::info!(server = %name, added, fields = %named.join(KEYS_SEPARATOR), "saved an MCP server for the hub");
            let revision = etag(&revision);
            let told = reread(&state).await;
            let status = if added {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            with_etag(
                &revision.clone(),
                (
                    status,
                    Json(Saved {
                        revision,
                        added,
                        applies: Applies::Now,
                        told,
                    }),
                ),
            )
        }
        Err(refusal) => refusal.into(),
    };
    with_keys(response, &named)
}

impl Draft {
    /// The fields the draft names, for the audit.
    fn fields(&self) -> Vec<&'static str> {
        let named = [
            (ENABLED_FIELD, self.enabled.is_some()),
            (TIMEOUT_FIELD, self.timeout.is_some()),
            (COMMAND_FIELD, self.command.is_some()),
            (ENVIRONMENT_FIELD, !self.environment.is_empty()),
            (URL_FIELD, self.url.is_some()),
            (HEADERS_FIELD, !self.headers.is_empty()),
            (OAUTH_FIELD, self.oauth.is_some()),
        ];
        named
            .into_iter()
            .filter_map(|(field, sent)| sent.then_some(field))
            .collect()
    }

    fn too_large(&self) -> bool {
        let long = |value: &str| value.len() > MAX_VALUE_BYTES;
        let long_map = |values: &BTreeMap<String, Option<String>>| {
            values.len() > MAX_ENTRIES
                || values
                    .iter()
                    .any(|(name, value)| long(name) || value.as_deref().is_some_and(long))
        };
        self.command.iter().flatten().any(|command| {
            command.len() > MAX_COMMAND_PARTS || command.iter().any(|part| long(part))
        }) || self
            .url
            .iter()
            .flatten()
            .any(|url| url.len() > MAX_URL_BYTES)
            || long_map(&self.environment)
            || long_map(&self.headers)
            || self.oauth.as_ref().is_some_and(|oauth| {
                long(&oauth.client_id)
                    || oauth
                        .client_secret
                        .iter()
                        .flatten()
                        .any(|secret| long(secret))
                    || oauth.callback_path.as_deref().is_some_and(long)
                    || oauth.callback_hostname.as_deref().is_some_and(long)
            })
    }
}

/// The edit `draft` asks of `name`, whose saved definition is `existing`
/// and whose saved URL expands as `saved_url` answers: a value kept goes
/// only where it went before, and only the node writes a new reference.
fn resolve(
    name: &str,
    draft: Draft,
    existing: Option<&RawServerConfig>,
    saved_url: impl FnOnce() -> Option<String>,
) -> Result<ServerEdit, Refusal> {
    if draft.too_large() {
        return Err(Refusal::TooLarge);
    }
    let Draft {
        enabled,
        timeout,
        command,
        environment,
        url,
        headers,
        oauth,
        allow_http,
    } = draft;
    let transport = match (command, url) {
        (Some(command), None) => {
            if !headers.is_empty() || oauth.is_some() {
                return Err(Refusal::Invalid(HEADERS_FOR_HTTP.to_owned()));
            }
            let saved_stdio = existing.and_then(|server| match &server.transport {
                RawTransport::Stdio(stdio) => Some(stdio),
                RawTransport::Http(_) => None,
            });
            let command = match command {
                Some(command) => command,
                None => saved_stdio.ok_or(Refusal::CommandRequired)?.command.clone(),
            };
            let saved = saved_stdio.filter(|stdio| stdio.command == command);
            if saved.is_none() && command.iter().any(|part| holds_reference(part)) {
                return Err(Refusal::ReferenceRefused);
            }
            if environment
                .keys()
                .any(|name| name.is_empty() || name.contains(['=', '\0']))
            {
                return Err(Refusal::Invalid(INVALID_NAME.to_owned()));
            }
            TransportEdit::Stdio {
                command,
                environment: secrets(
                    ENVIRONMENT_FIELD,
                    environment,
                    saved.map(|stdio| &stdio.environment),
                )?,
            }
        }
        (None, Some(url)) => {
            if !environment.is_empty() {
                return Err(Refusal::Invalid(ENVIRONMENT_FOR_STDIO.to_owned()));
            }
            let saved_http = existing.and_then(|server| match &server.transport {
                RawTransport::Http(http) => Some(http),
                RawTransport::Stdio(_) => None,
            });
            let kept = url.is_none();
            let url = match url {
                Some(url) => url.trim().to_owned(),
                None => saved_http.ok_or(Refusal::UrlRequired)?.url.clone(),
            };
            let saved = saved_http.filter(|http| http.url == url);
            match (kept || holds_reference(&url), saved) {
                (true, None) => return Err(Refusal::ReferenceRefused),
                (true, Some(_)) => {
                    destination(&saved_url().ok_or(Refusal::Reference)?, allow_http, false)?;
                }
                (false, _) => destination(&url, allow_http, true)?,
            }
            if headers.iter().any(|(name, value)| {
                HeaderName::from_bytes(name.as_bytes()).is_err()
                    || value
                        .as_deref()
                        .is_some_and(|value| HeaderValue::from_str(value).is_err())
            }) {
                return Err(Refusal::Invalid(INVALID_NAME.to_owned()));
            }
            TransportEdit::Http {
                headers: secrets(HEADERS_FIELD, headers, saved.map(|http| &http.headers))?,
                oauth: oauth
                    .map(|oauth| oauth_edit(oauth, saved.and_then(|http| http.oauth.as_ref())))
                    .transpose()?,
                url,
            }
        }
        _ => return Err(Refusal::Invalid(COMMAND_OR_URL.to_owned())),
    };
    let edit = ServerEdit {
        enabled: enabled
            .or(existing.map(|server| server.enabled))
            .unwrap_or(true),
        timeout: timeout.or_else(|| {
            existing
                .map(|server| server.timeout)
                .filter(|&timeout| timeout != DEFAULT_TIMEOUT_MS)
        }),
        transport,
    };
    parse_server(name.to_owned(), checked(&edit))
        .map_err(|error| Refusal::Invalid(error.to_string()))?;
    Ok(edit)
}

/// Checks where a server's requests go before a save names it: an http or
/// https URL with a host, and plain HTTP to a host past loopback only with
/// `allow_http`. One `from_web` also carries no user info, query or
/// fragment, which would put a secret in the file unseen.
fn destination(url: &str, allow_http: bool, from_web: bool) -> Result<(), Refusal> {
    let invalid = || Refusal::Invalid(INVALID_URL.to_owned());
    let parsed = Url::parse(url).map_err(|_| invalid())?;
    let carries = !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some();
    if !matches!(parsed.scheme(), HTTP_SCHEME | HTTPS_SCHEME)
        || parsed.host().is_none()
        || (from_web && carries)
    {
        return Err(invalid());
    }
    let loopback = match parsed.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    if parsed.scheme() == HTTP_SCHEME && !loopback && !allow_http {
        return Err(Refusal::PlainHttp);
    }
    Ok(())
}

/// The URL of the server `name` of the global file at `path`, its
/// references expanded.
fn expanded_url(path: &Path, name: &str) -> Option<String> {
    let mut config = read_config(path, McpConfigSource::Global).ok().flatten()?;
    match config.mcp.remove(name)?.transport {
        RawTransport::Http(http) => Some(http.url),
        RawTransport::Stdio(_) => None,
    }
}

/// `drafted` as the file writes it: a value sent replaces the saved one, and
/// one left blank keeps it only where `saved` still holds it.
fn secrets(
    field: &'static str,
    drafted: BTreeMap<String, Option<String>>,
    saved: Option<&HashMap<String, String>>,
) -> Result<BTreeMap<String, Secret>, Refusal> {
    drafted
        .into_iter()
        .map(|(name, value)| {
            let secret = secret(value, saved.is_some_and(|saved| saved.contains_key(&name)))
                .ok_or_else(|| Refusal::SecretRequired {
                    field,
                    name: name.clone(),
                })??;
            Ok((name, secret))
        })
        .collect()
}

/// A value sent, or `None` when a blank one has nothing it may keep.
fn secret(value: Option<String>, keepable: bool) -> Option<Result<Secret, Refusal>> {
    match value.filter(|value| !value.is_empty()) {
        Some(value) if holds_reference(&value) => Some(Err(Refusal::ReferenceRefused)),
        Some(value) => Some(Ok(Secret::Set(value))),
        None => keepable.then_some(Ok(Secret::Keep)),
    }
}

fn oauth_edit(oauth: OauthDraft, saved: Option<&OauthClientConfig>) -> Result<OauthEdit, Refusal> {
    let unchanged = |value: Option<&str>, saved_value: Option<&str>| {
        value.is_none_or(|value| !holds_reference(value) || Some(value) == saved_value)
    };
    if !unchanged(
        Some(&oauth.client_id),
        saved.map(|saved| saved.client_id.as_str()),
    ) || !unchanged(
        oauth.callback_path.as_deref(),
        saved.and_then(|saved| saved.callback_path.as_deref()),
    ) || !unchanged(
        oauth.callback_hostname.as_deref(),
        saved.and_then(|saved| saved.callback_hostname.as_deref()),
    ) {
        return Err(Refusal::ReferenceRefused);
    }
    let client_secret = oauth
        .client_secret
        .map(|value| {
            secret(
                value,
                saved.is_some_and(|saved| saved.client_secret.is_some()),
            )
            .ok_or_else(|| Refusal::SecretRequired {
                field: OAUTH_FIELD,
                name: CLIENT_SECRET_FIELD.to_owned(),
            })?
        })
        .transpose()?;
    Ok(OauthEdit {
        client_id: oauth.client_id,
        client_secret,
        callback_port: oauth.callback_port,
        callback_path: oauth.callback_path,
        callback_hostname: oauth.callback_hostname,
    })
}

/// `edit` as the loader would read it, for its checks: kept values stand in
/// blank, and a URL written as a reference as one that parses.
fn checked(edit: &ServerEdit) -> RawServerConfig {
    let value = |secret: &Secret| match secret {
        Secret::Keep => String::new(),
        Secret::Set(value) => value.clone(),
    };
    let values = |secrets: &BTreeMap<String, Secret>| {
        secrets
            .iter()
            .map(|(name, secret)| (name.clone(), value(secret)))
            .collect()
    };
    let transport = match &edit.transport {
        TransportEdit::Stdio {
            command,
            environment,
        } => RawTransport::Stdio(RawStdioFields {
            command: command.clone(),
            environment: values(environment),
            ..RawStdioFields::default()
        }),
        TransportEdit::Http {
            url,
            headers,
            oauth,
        } => RawTransport::Http(RawHttpFields {
            url: if holds_reference(url) {
                REFERENCED_URL.to_owned()
            } else {
                url.clone()
            },
            headers: values(headers),
            oauth: oauth.as_ref().map(|oauth| OauthClientConfig {
                client_id: oauth.client_id.clone(),
                client_secret: oauth.client_secret.as_ref().map(value),
                callback_port: oauth.callback_port,
                callback_path: oauth.callback_path.clone(),
                callback_hostname: oauth.callback_hostname.clone(),
            }),
            allow_private: false,
        }),
    };
    RawServerConfig {
        enabled: edit.enabled,
        timeout: edit.timeout.unwrap_or(DEFAULT_TIMEOUT_MS),
        transport,
    }
}

async fn toggle(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Segments(name): Segments<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Toggle { enabled }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_TOGGLE, INVALID_BODY_KIND);
    };
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let toggling = name.clone();
    let toggled = task::spawn_blocking(move || {
        let file = McpFile::load(&path)?;
        if etag(file.revision()) != expected {
            return Err(Refusal::Stale);
        }
        guarded(&guard, || {
            Ok(McpFile::set_enabled(
                &path,
                file.revision(),
                &toggling,
                enabled,
            )?)
        })
    })
    .await;
    let response = match settled(toggled) {
        Ok(revision) => {
            tracing::info!(server = %name, enabled, "turned an MCP server on or off for the hub");
            let revision = etag(&revision);
            let told = reread(&state).await;
            with_etag(
                &revision.clone(),
                Json(Toggled {
                    revision,
                    enabled,
                    applies: Applies::Now,
                    told,
                }),
            )
        }
        Err(refusal) => refusal.into(),
    };
    with_keys(response, &[ENABLED_FIELD])
}

/// Removes the server, and the tokens it signed in with. Once the server
/// is gone, removing it again removes tokens that stayed.
async fn remove(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Segments(name): Segments<String>,
    headers: HeaderMap,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let (removing, removing_state) = (name.clone(), Arc::clone(&state));
    let removed = task::spawn_blocking(move || {
        let file = McpFile::load(&path)?;
        if etag(file.revision()) != expected {
            return Err(Refusal::Stale);
        }
        let stored = McpServerName::new(&removing).map_err(|_| Refusal::Unknown)?;
        let configured = file.servers()?.contains_key(&removing);
        guarded(&guard, || {
            let revision = if configured {
                etag(&McpFile::remove(&path, file.revision(), &removing)?)
            } else {
                etag(file.revision())
            };
            removing_state.mcp_sign_ins.end_server(&removing);
            let signed_out = delete_mcp_auth(&removing_state.state_dir, &stored);
            Ok((configured, revision, signed_out))
        })
    })
    .await;
    let (configured, revision, signed_out) = match settled(removed) {
        Ok(removed) => removed,
        Err(refusal) => return refusal.into(),
    };
    let told = if configured {
        reread(&state).await
    } else {
        Reached::default()
    };
    let signed_out = match signed_out {
        Ok(signed_out) => signed_out,
        Err(error) if configured => {
            tracing::warn!(server = %name, %error, "a removed MCP server's tokens stay");
            let busy = matches!(error, StorageError::McpAuthBusy);
            return with_etag(&revision, Response::from(Refusal::RemovedSignedIn { busy }));
        }
        Err(error) => return token_refusal(error).into(),
    };
    if !configured && !signed_out {
        return Refusal::Unknown.into();
    }
    tracing::info!(server = %name, configured, signed_out, "removed an MCP server for the hub");
    with_etag(
        &revision.clone(),
        Json(Removed {
            revision,
            signed_out,
            applies: Applies::Now,
            told,
        }),
    )
}

/// Why tokens stayed: another holder had them, or they did not go.
fn token_refusal(error: StorageError) -> Refusal {
    match error {
        StorageError::McpAuthBusy => Refusal::SignInBusy,
        error => Refusal::Failed(error.to_string()),
    }
}

/// Restarts the server in every running session that holds it.
async fn reconnect(
    State(state): State<Arc<NodeState>>,
    Segments(name): Segments<String>,
) -> Response {
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let looking = name.clone();
    let known = task::spawn_blocking(move || {
        let servers = McpFile::load(&path)?.servers()?;
        if servers.contains_key(&looking) {
            Ok(())
        } else {
            Err(Refusal::Unknown)
        }
    })
    .await;
    if let Err(refusal) = settled(known) {
        return refusal.into();
    }
    let told = tell(&state, || McpCommand::Reconnect {
        server: name.clone(),
    })
    .await;
    tracing::info!(server = %name, sessions = told.sessions, "reconnected an MCP server for the hub");
    Json(told).into_response()
}

/// The server `name` of the global file at `path` with its references
/// expanded: the URL it signs in at, and the client it signs in with.
fn sign_in_target(path: &Path, name: &str) -> Result<(String, Option<OauthClientConfig>), Refusal> {
    let written = McpFile::load(path)?.servers()?;
    let server = written.get(name).ok_or(Refusal::Unknown)?;
    let RawTransport::Http(http) = &server.transport else {
        return Err(Refusal::NotHttp);
    };
    if http
        .headers
        .keys()
        .any(|header| header.eq_ignore_ascii_case(AUTHORIZATION_HEADER))
    {
        return Err(Refusal::StaticAuthorization);
    }
    if holds_reference(&http.url) {
        return Err(Refusal::UrlReference);
    }
    let expanded = read_config(path, McpConfigSource::Global)
        .ok()
        .flatten()
        .and_then(|mut config| config.mcp.remove(name))
        .ok_or(Refusal::Reference)?;
    match expanded.transport {
        RawTransport::Http(http) => Ok((http.url, http.oauth)),
        RawTransport::Stdio(_) => Err(Refusal::NotHttp),
    }
}

/// Begins a sign-in to the server, answering where the person signs in and
/// the id they finish it under.
async fn begin_sign_in(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Segments(name): Segments<String>,
) -> Response {
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let beginning = match state.mcp_sign_ins.begin(&name) {
        Ok(beginning) => beginning,
        Err(refusal) => return refusal.into(),
    };
    let storage = state.state_dir.clone();
    let server = name.clone();
    let begun = task::spawn_blocking(move || {
        let (url, client) = sign_in_target(&path, &server)?;
        if Url::parse(&url).is_ok_and(|url| {
            !url.username().is_empty() || url.password().is_some() || url.query().is_some()
        }) {
            return Err(Refusal::UrlHasCredentials);
        }
        let target = AuthTarget {
            name: server.clone(),
            addresses: resolve_url_addresses(&url).ok(),
            url: url.clone(),
            static_client: client.clone(),
        };
        let redirect_uri = paste_redirect_uri(client.as_ref());
        let pending = future::block_on(begin(target, None, redirect_uri, &storage))
            .map_err(|_| Refusal::BeginFailed)?;
        Ok(SignIn {
            owner: Owner::of(&principal),
            server,
            url,
            client,
            storage,
            pending,
        })
    })
    .await;
    let sign_in = match settled(begun) {
        Ok(sign_in) => sign_in,
        Err(refusal) => {
            if matches!(refusal, Refusal::BeginFailed) {
                tracing::warn!(server = %name, "an MCP sign-in did not begin");
            }
            return refusal.into();
        }
    };
    let authorize_url = sign_in.pending.authorize_url().to_owned();
    let redirect_uri = sign_in.pending.redirect_uri().to_owned();
    match state.mcp_sign_ins.hold(beginning, sign_in) {
        Ok(flow) => {
            tracing::info!(server = %name, "an MCP sign-in began");
            let begun = Begun {
                flow,
                authorize_url,
                redirect_uri,
            };
            (StatusCode::CREATED, Json(begun)).into_response()
        }
        Err(refusal) => refusal.into(),
    }
}

/// Finishes the sign-in with the redirect the person pasted, and has the
/// running sessions connect with the tokens. They are stored only while
/// the sign-in is still the server's current one and the server keeps the
/// URL and client it began for, checked under the server's token lock.
async fn finish_sign_in(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Extension(guard): Extension<ManageGuard>,
    Segments((name, flow)): Segments<(String, String)>,
    body: Bytes,
) -> Response {
    let Ok(Finish { redirect_url }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_FINISH, INVALID_BODY_KIND);
    };
    let Some(sign_in) = state
        .mcp_sign_ins
        .owned(&flow, &Owner::of(&principal), &name)
    else {
        return Refusal::UnknownSignIn.into();
    };
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let (finishing, finishing_state, finishing_flow) =
        (Arc::clone(&sign_in), Arc::clone(&state), flow.clone());
    let finished = task::spawn_blocking(move || {
        let current = || {
            finishing_state
                .mcp_sign_ins
                .current(&finishing_flow, &finishing.server)
                && sign_in_target(&path, &finishing.server)
                    .is_ok_and(|(url, client)| url == finishing.url && client == finishing.client)
        };
        if !current() {
            return Err(Refusal::ServerChanged);
        }
        guarded(&guard, || {
            future::block_on(
                finishing
                    .pending
                    .finish(&redirect_url, &finishing.storage, &current),
            )
            .map(drop)
            .map_err(Refusal::Finish)
        })?;
        Ok(sign_in_state(
            &finishing.storage,
            &finishing.server,
            &finishing.url,
        ))
    })
    .await;
    match settled(finished) {
        Ok(signed_in) => {
            state.mcp_sign_ins.end(&flow);
            tracing::info!(server = %name, "an MCP sign-in finished");
            let told = tell(&state, || McpCommand::Reconnect {
                server: name.clone(),
            })
            .await;
            Json(SignedIn {
                sign_in: signed_in,
                told,
            })
            .into_response()
        }
        Err(refusal) => {
            if matches!(
                refusal,
                Refusal::Finish(FinishError::Expired | FinishError::Superseded)
            ) {
                state.mcp_sign_ins.end(&flow);
            }
            tracing::info!(server = %name, kind = refusal.kind(), "an MCP sign-in did not finish");
            refusal.into()
        }
    }
}

/// Removes the tokens the node holds for a server of its global file, and
/// has the running sessions connect without them. A sign-in still waiting
/// for the server ends first, so none stores tokens after.
async fn sign_out(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Segments(name): Segments<String>,
) -> Response {
    let path = match global_file(&state) {
        Ok(path) => path,
        Err(refusal) => return refusal.into(),
    };
    let (server, signing_out) = (name.clone(), Arc::clone(&state));
    let signed_out = task::spawn_blocking(move || {
        let stored = McpServerName::new(&server).map_err(|_| Refusal::Unknown)?;
        if !McpFile::load(&path)?.servers()?.contains_key(&server) {
            return Err(Refusal::Unknown);
        }
        guarded(&guard, || {
            signing_out.mcp_sign_ins.end_server(&server);
            delete_mcp_auth(&signing_out.state_dir, &stored).map_err(token_refusal)
        })
    })
    .await;
    match settled(signed_out) {
        Ok(signed_out) => {
            tracing::info!(server = %name, signed_out, "signed an MCP server out for the hub");
            let told = tell(&state, || McpCommand::Reconnect {
                server: name.clone(),
            })
            .await;
            Json(SignedOut { signed_out, told }).into_response()
        }
        Err(refusal) => refusal.into(),
    }
}

fn guarded<T>(
    guard: &ManageGuard,
    commit: impl FnOnce() -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    guard
        .commit(commit)
        .unwrap_or_else(|refusal| Err(Refusal::Managing(Box::new(refusal))))
}

/// What a blocking task answered, or why it did not.
fn settled<T>(answered: Result<Result<T, Refusal>, task::JoinError>) -> Result<T, Refusal> {
    answered.unwrap_or_else(|error| Err(Refusal::Failed(format!("{PANICKED}: {error}"))))
}

/// Runs `answer` off the runtime's workers: it reads files and the state
/// directory.
async fn blocking(answer: impl FnOnce() -> Result<Response, Refusal> + Send + 'static) -> Response {
    match settled(task::spawn_blocking(answer).await) {
        Ok(response) => response,
        Err(refusal) => refusal.into(),
    }
}

/// `response`, naming in [`KEYS_HEADER`] the fields a write sent.
fn with_keys(mut response: Response, fields: &[&str]) -> Response {
    if let Ok(keys) = HeaderValue::from_str(&fields.join(KEYS_SEPARATOR)) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

impl Refusal {
    fn kind(&self) -> &'static str {
        self.answer().1
    }

    /// The status, the kind and the message. Nothing a server was sent or
    /// answered is repeated: a parse error or an authorization server's
    /// words can quote a secret.
    fn answer(&self) -> (StatusCode, &'static str, String) {
        let fixed = |status, kind, message: &str| (status, kind, message.to_owned());
        match self {
            Self::Stale => fixed(StatusCode::PRECONDITION_FAILED, STALE_KIND, STALE),
            Self::Unknown => fixed(StatusCode::NOT_FOUND, UNKNOWN_SERVER_KIND, UNKNOWN_SERVER),
            Self::NoConfigDirectory => fixed(
                StatusCode::SERVICE_UNAVAILABLE,
                NO_CONFIG_DIRECTORY_KIND,
                NO_CONFIG_DIRECTORY,
            ),
            Self::Invalid(message) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                INVALID_KIND,
                message.clone(),
            ),
            Self::CommandRequired => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                SECRET_REQUIRED_KIND,
                COMMAND_REQUIRED,
            ),
            Self::UrlRequired => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                SECRET_REQUIRED_KIND,
                URL_REQUIRED,
            ),
            Self::TooLarge => fixed(StatusCode::UNPROCESSABLE_ENTITY, TOO_LARGE_KIND, TOO_LARGE),
            Self::ReferenceRefused => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                REFERENCE_REFUSED_KIND,
                REFERENCE_REFUSED,
            ),
            Self::SecretRequired { field, name } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                SECRET_REQUIRED_KIND,
                format!(
                    "Enter {field} {name} again. A saved value only goes to the command or address it was saved for"
                ),
            ),
            Self::PlainHttp => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                PLAIN_HTTP_KIND,
                PLAIN_HTTP,
            ),
            Self::NotHttp => fixed(StatusCode::UNPROCESSABLE_ENTITY, NOT_HTTP_KIND, NOT_HTTP),
            Self::StaticAuthorization => fixed(
                StatusCode::CONFLICT,
                STATIC_AUTHORIZATION_KIND,
                STATIC_AUTHORIZATION,
            ),
            Self::Reference => fixed(StatusCode::UNPROCESSABLE_ENTITY, REFERENCE_KIND, REFERENCE),
            Self::BeginFailed => fixed(StatusCode::BAD_GATEWAY, SIGN_IN_FAILED_KIND, BEGIN_FAILED),
            Self::UrlHasCredentials => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                URL_HAS_CREDENTIALS_KIND,
                URL_HAS_CREDENTIALS,
            ),
            Self::UrlReference => fixed(
                StatusCode::UNPROCESSABLE_ENTITY,
                URL_REFERENCE_KIND,
                URL_REFERENCE,
            ),
            Self::Beginning => fixed(StatusCode::CONFLICT, BEGINNING_KIND, BEGINNING),
            Self::TooMany => fixed(StatusCode::TOO_MANY_REQUESTS, TOO_MANY_KIND, TOO_MANY),
            Self::UnknownSignIn => {
                fixed(StatusCode::NOT_FOUND, UNKNOWN_SIGN_IN_KIND, UNKNOWN_SIGN_IN)
            }
            Self::ServerChanged => fixed(StatusCode::CONFLICT, SERVER_CHANGED_KIND, SERVER_CHANGED),
            Self::SignInBusy => fixed(StatusCode::SERVICE_UNAVAILABLE, RETRY_KIND, SIGN_IN_BUSY),
            Self::RemovedSignedIn { busy: true } => fixed(
                StatusCode::SERVICE_UNAVAILABLE,
                RETRY_KIND,
                REMOVED_SIGN_IN_BUSY,
            ),
            Self::RemovedSignedIn { busy: false } => fixed(
                StatusCode::INTERNAL_SERVER_ERROR,
                PARTLY_REMOVED_KIND,
                REMOVED_SIGN_IN_STAYS,
            ),
            Self::Finish(error) => finish_answer(error),
            Self::File(error) => file_answer(error),
            Self::Managing(refusal) => (StatusCode::FORBIDDEN, refusal.kind(), refusal.to_string()),
            Self::Failed(_) => fixed(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED_KIND,
                WRITE_FAILED,
            ),
        }
    }
}

fn finish_answer(error: &FinishError) -> (StatusCode, &'static str, String) {
    match error {
        FinishError::Redirect(RedirectError::Denied(_)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            DENIED_KIND,
            DENIED.to_owned(),
        ),
        FinishError::Redirect(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            REDIRECT_KIND,
            error.to_string(),
        ),
        FinishError::Expired => (StatusCode::GONE, EXPIRED_KIND, EXPIRED.to_owned()),
        FinishError::Spent => (StatusCode::CONFLICT, SPENT_KIND, SPENT.to_owned()),
        FinishError::Superseded => (
            StatusCode::CONFLICT,
            SERVER_CHANGED_KIND,
            SERVER_CHANGED.to_owned(),
        ),
        FinishError::Failed(_) => (
            StatusCode::BAD_GATEWAY,
            SIGN_IN_FAILED_KIND,
            FINISH_FAILED.to_owned(),
        ),
    }
}

fn file_answer(error: &McpFileError) -> (StatusCode, &'static str, String) {
    match error {
        McpFileError::File(AtomicFileError::LockUnavailable { .. }) => (
            StatusCode::SERVICE_UNAVAILABLE,
            LOCK_UNAVAILABLE_KIND,
            LOCK_UNAVAILABLE.to_owned(),
        ),
        McpFileError::Format(MigrationError::Pending { .. }) => {
            (StatusCode::CONFLICT, PENDING_KIND, PENDING.to_owned())
        }
        McpFileError::Format(_) | McpFileError::Invalid { .. } | McpFileError::NotUnicode(_) => {
            (StatusCode::CONFLICT, UNREADABLE_KIND, UNREADABLE.to_owned())
        }
        McpFileError::File(_)
        | McpFileError::Stale
        | McpFileError::Unknown(_)
        | McpFileError::NothingToKeep { .. } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            WRITE_FAILED_KIND,
            WRITE_FAILED.to_owned(),
        ),
    }
}

impl From<Refusal> for Response {
    fn from(refusal: Refusal) -> Self {
        let refusal = match refusal {
            Refusal::Managing(refusal) => return refusal.into_response(),
            refusal => refusal,
        };
        match &refusal {
            Refusal::Failed(error) => tracing::error!(%error, "{NOT_SAVED}"),
            Refusal::File(error) => {
                tracing::warn!(kind = file_answer(error).1, "{NOT_SAVED}: mcp.toml");
            }
            _ => {}
        }
        let (status, kind, message) = refusal.answer();
        refused(status, &message, kind)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::thread;

    use caudra_agent::mcp::config::{
        RawHttpFields, RawServerConfig, RawStdioFields, RawTransport, Reviewed,
    };
    use caudra_agent::mcp::oauth::FinishError;
    use caudra_agent::mcp::{McpCommand, McpServerSet, listening_handle};
    use caudra_config::PROJECT_DIR;
    use caudra_config::config_file::CONFIG_FILE;
    use caudra_config::files::ENV;
    use caudra_config::mcp::{DEFAULT_TIMEOUT_MS, MCP_FILE, MCP_VERSION};
    use caudra_providers::provider_accounts::hub::{LentMcp, LentMcpAuth, LentMcpServer};
    use caudra_storage::StateDir;
    use caudra_storage::auth::{
        McpAuthData, McpServerName, OAuthTokens, load_mcp_auth, save_mcp_auth,
    };
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::{OpenSession, SESSIONS_DB_FILE};
    use flume::{Receiver, Sender};
    use futures_util::future::BoxFuture;
    use http::header::{ETAG, IF_MATCH};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::{
        AUTH_PATH, BEGINNING_KIND, Beginning, DENIED_KIND, FINISH_PATH, MAX_SIGN_INS, MCP_PATH,
        McpSignIns, OMITTED, PARTLY_REMOVED_KIND, PLAIN_HTTP_KIND, RECONNECT_PATH, REDIRECT_KIND,
        REFERENCE_REFUSED_KIND, RETRY_KIND, Refusal, SECRET_REQUIRED_KIND, SERVER_CHANGED_KIND,
        SERVER_PATH, SIGN_IN_FAILED_KIND, SPENT_KIND, STATIC_AUTHORIZATION_KIND, TOO_MANY_KIND,
        UNKNOWN_SERVER_KIND, UNKNOWN_SIGN_IN_KIND, URL_HAS_CREDENTIALS_KIND, URL_REFERENCE_KIND,
        URL_REQUIRED, WRITE_OPERATION, command_summary, lent_listed, project_server,
    };
    use crate::manage::settings::INVALID_KIND;
    use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND};
    use crate::projects::PROJECTS_PATH;
    use crate::test_logs::capture_logs;
    use crate::test_server::{Reply, TestServer, self_path};
    use crate::{
        Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose,
    };

    const CANARY: &str = "sk-canary-71c3";
    const ACCESS_CANARY: &str = "access-canary-5e02";
    const CODE: &str = "the-code";
    /// A reference to a variable every test process has, as a reference
    /// must name one that is set.
    const REFERENCE: &str = "{env:HOME}";
    const COMMENT: &str = "# the node's own note";
    const STDIO: &str = "notes";
    const HTTP: &str = "remote";
    const COMMAND: &str = "docs-server";
    const OTHER_COMMAND: &str = "other-server";
    const ENV_KEY: &str = "ENV_TOKEN";
    const REMOTE_URL: &str = "https://mcp.example.com/mcp";
    const URL_MARK: &str = "hub-mark";
    const URL_FILE: &str = "url";
    const ISSUER_URL: &str = "https://issuer-canary.example.com";
    const PLAIN_URL: &str = "http://mcp.example.com/mcp";
    const KEPT_URL: &str = "https://mcp.example.com#part";
    const CLIENT_ID: &str = "static-client";
    const TOKEN_PATH: &str = "/token";
    const OK: &str = "200 OK";
    const BAD_REQUEST: &str = "400 Bad Request";
    const MANAGED_A_NODE: &str = "a request managed a node";
    const KIND_FIELD: &str = "kind";
    const REVISION_FIELD: &str = "revision";
    const SESSIONS_FIELD: &str = "sessions";
    const STALE_REVISION: &str = "\"stale\"";
    const SERVER_SETS: usize = 2;
    const SESSIONS_PER_SET: usize = 3;
    const SERVER_SETS_FIELD: &str = "server_sets";
    const TOKEN_FILE: &str = "mcp-remote.json";
    const LOOPBACK_URL: &str = "http://127.0.0.1:9/mcp";
    const PUBLIC_ADDRESS_URL: &str = "https://1.1.1.1/mcp";
    const OTHER_CLIENT_ID: &str = "other-client";
    const SHOWN_ISSUER: &str = "https://issuer.example.com/tenant";
    const NAME_SEGMENT: &str = "{name}";
    const FLOW_SEGMENT: &str = "{flow}";

    /// An ACP host whose running sessions hold `0`.
    struct Live(Vec<McpServerSet>);

    impl HostSessions for Live {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }

        fn stopping(&self, _: &[SessionId]) -> Vec<SessionId> {
            Vec::new()
        }
    }

    impl AcpConnector for Live {
        fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            Ok(())
        }

        fn mcp_servers(&self) -> BoxFuture<'static, Vec<McpServerSet>> {
            let sets = self
                .0
                .iter()
                .map(|set| McpServerSet {
                    handle: set.handle.clone(),
                    sessions: set.sessions,
                })
                .collect();
            Box::pin(async move { sets })
        }
    }

    /// A node whose global `mcp.toml` is `path`, running sessions that hear
    /// on `commands` what they are told.
    struct Node {
        server: TestServer,
        directory: TempDir,
        path: PathBuf,
        token: String,
        commands: Vec<Receiver<McpCommand>>,
    }

    impl Node {
        fn serving(contents: &str) -> Self {
            let directory = TempDir::new().unwrap();
            let path = directory.path().join(MCP_FILE);
            fs::write(&path, format!("version = {MCP_VERSION}\n{contents}")).unwrap();
            let (sets, commands) = (0..SERVER_SETS)
                .map(|_| {
                    let (handle, commands) = listening_handle();
                    let set = McpServerSet {
                        handle,
                        sessions: SESSIONS_PER_SET,
                    };
                    (set, commands)
                })
                .unzip();
            let server = TestServer::start_hosting_with_access(
                Arc::new(Live(sets)),
                Access {
                    config_path: Some(directory.path().join(CONFIG_FILE)),
                    ..Access::default()
                },
            );
            let token = server.device_token();
            Self {
                server,
                directory,
                path,
                token,
                commands,
            }
        }

        fn read(&self) -> Reply {
            self.server
                .send(Method::GET, &self_path(MCP_PATH), |request| {
                    request.bearer_auth(&self.token)
                })
        }

        fn listed(&self) -> Value {
            serde_json::from_str(&self.read().body).unwrap()
        }

        fn revision(&self) -> String {
            format!("\"{}\"", self.listed()[REVISION_FIELD].as_str().unwrap())
        }

        fn send(&self, method: Method, path: &str, revision: Option<&str>, body: Value) -> Reply {
            self.send_as(&self.token, method, path, revision, body)
        }

        fn send_as(
            &self,
            token: &str,
            method: Method,
            path: &str,
            revision: Option<&str>,
            body: Value,
        ) -> Reply {
            self.server.send(method, &self_path(path), |request| {
                let request = request.bearer_auth(token).json(&body);
                match revision {
                    Some(revision) => request.header(IF_MATCH, revision),
                    None => request,
                }
            })
        }

        fn put(&self, name: &str, body: Value) -> Reply {
            let revision = self.revision();
            self.send(Method::PUT, &server_path(name), Some(&revision), body)
        }

        fn file(&self) -> String {
            fs::read_to_string(&self.path).unwrap()
        }

        fn storage(&self) -> &StateDir {
            &self.server.state_dir
        }

        fn token_file(&self) -> PathBuf {
            self.storage()
                .persistent_path()
                .join("auth")
                .join(TOKEN_FILE)
        }

        /// Every file under the node's state and config directories but its
        /// session database, which each request writes, with what it holds.
        fn on_disk(&self) -> Vec<(PathBuf, Vec<u8>)> {
            let mut files = Vec::new();
            for root in [self.storage().persistent_path(), self.directory.path()] {
                let mut pending = vec![root.to_path_buf()];
                while let Some(directory) = pending.pop() {
                    for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            pending.push(path);
                        } else if !entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(SESSIONS_DB_FILE)
                        {
                            files.push((path.clone(), fs::read(&path).unwrap_or_default()));
                        }
                    }
                }
            }
            files.sort();
            files
        }

        /// Whether every running session was told exactly what `told` matches.
        fn told(&self, told: impl Fn(&McpCommand) -> bool) -> bool {
            self.commands.iter().all(|commands| {
                let heard: Vec<McpCommand> = commands.drain().collect();
                matches!(heard.as_slice(), [command] if told(command))
            })
        }
    }

    fn server_path(name: &str) -> String {
        SERVER_PATH.replace(NAME_SEGMENT, name)
    }

    fn kind(reply: &Reply) -> Value {
        serde_json::from_str::<Value>(&reply.body).unwrap()[KIND_FIELD].clone()
    }

    fn stdio_server() -> String {
        format!(
            "{COMMENT}\n[mcp.{STDIO}]\ncommand = [\"{COMMAND}\", \"--stdio\"]\nenvironment = {{ TOKEN = \"{CANARY}\", HOME_DIR = \"{REFERENCE}\" }}\n"
        )
    }

    fn http_server() -> String {
        format!(
            "[mcp.{HTTP}]\nurl = \"{REMOTE_URL}?key={CANARY}\"\nheaders = {{ X-Key = \"{CANARY}\", X-Ref = \"{REFERENCE}\" }}\n"
        )
    }

    #[test]
    fn a_read_lists_each_server_as_written_without_a_value() {
        let node = Node::serving(&format!("{}\n{}", stdio_server(), http_server()));

        let reply = node.read();

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            reply.headers[ETAG],
            format!("\"{}\"", listed[REVISION_FIELD].as_str().unwrap())
        );
        let [docs, remote] = listed["servers"].as_array().unwrap().as_slice() else {
            panic!("expected two servers: {listed}");
        };
        assert_eq!(docs["name"], STDIO);
        assert_eq!(docs["transport"], "stdio");
        assert_eq!(
            docs["environment"],
            json!([{ "name": "HOME_DIR", "reference": REFERENCE }, { "name": "TOKEN" }])
        );
        assert_eq!(remote["transport"], "http");
        assert_eq!(
            remote["headers"],
            json!([{ "name": "X-Key" }, { "name": "X-Ref", "reference": REFERENCE }])
        );
        assert_eq!(remote["sign_in"], json!({ "signed_in": false }));
        assert!(!reply.body.contains(CANARY), "{}", reply.body);
    }

    #[test_case(Method::PUT, None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "save_without_a_revision")]
    #[test_case(Method::PUT, Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "save_at_a_stale_revision")]
    #[test_case(Method::PATCH, None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "toggle_without_a_revision")]
    #[test_case(Method::PATCH, Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "toggle_at_a_stale_revision")]
    #[test_case(Method::DELETE, None, StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND ; "remove_without_a_revision")]
    #[test_case(Method::DELETE, Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, STALE_KIND ; "remove_at_a_stale_revision")]
    fn a_write_needs_the_revision_it_read(
        method: Method,
        revision: Option<&str>,
        status: StatusCode,
        expected: &str,
    ) {
        let node = Node::serving(&stdio_server());
        let before = node.file();
        let body = match method {
            Method::PATCH => json!({ "enabled": false }),
            _ => json!({ "command": [OTHER_COMMAND] }),
        };

        let reply = node.send(method, &server_path(STDIO), revision, body);

        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(kind(&reply), expected);
        assert_eq!(node.file(), before);
        assert!(node.commands.iter().all(Receiver::is_empty));
    }

    #[test]
    fn a_blank_value_keeps_the_saved_one_with_its_comment_and_reference() {
        let node = Node::serving(&stdio_server());

        let reply = node.put(
            STDIO,
            json!({
                "command": [COMMAND, "--stdio"],
                "environment": { "TOKEN": null, "HOME_DIR": "" },
                "timeout": 5000,
            }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let written = node.file();
        for kept in [CANARY, REFERENCE, COMMENT, "timeout = 5000"] {
            assert!(written.contains(kept), "{written}");
        }
        assert!(!reply.body.contains(CANARY), "{}", reply.body);
        let saved: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(saved[SESSIONS_FIELD], SERVER_SETS * SESSIONS_PER_SET);
        assert_eq!(saved[SERVER_SETS_FIELD], SERVER_SETS);
        assert!(node.told(|command| matches!(command, McpCommand::Reread)));
    }

    /// A saved value goes only to the command or address it was saved for.
    #[test_case(STDIO, json!({ "command": [OTHER_COMMAND], "environment": { "TOKEN": null } }) ; "a_new_command")]
    #[test_case(HTTP, json!({ "url": "https://elsewhere.example.com/mcp", "headers": { "X-Key": "" } }) ; "a_new_address")]
    #[test_case(STDIO, json!({ "command": [COMMAND, "--stdio"], "environment": { "UNSAVED": null } }) ; "a_value_never_saved")]
    fn a_blank_value_at_a_new_destination_needs_the_value(name: &str, body: Value) {
        let node = Node::serving(&format!("{}\n{}", stdio_server(), http_server()));
        let before = node.file();

        let reply = node.put(name, body);

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), SECRET_REQUIRED_KIND);
        assert_eq!(node.file(), before);
    }

    #[test_case(json!({ "command": [COMMAND, REFERENCE] }) ; "in_a_command")]
    #[test_case(json!({ "command": [COMMAND], "environment": { "TOKEN": "{file:/etc/shadow}" } }) ; "in_a_variable")]
    #[test_case(json!({ "url": "https://{env:HOST}/mcp" }) ; "in_a_url")]
    #[test_case(json!({ "url": REMOTE_URL, "headers": { "Authorization": "Bearer {env:TOKEN}" } }) ; "in_a_header")]
    #[test_case(json!({ "url": REMOTE_URL, "oauth": { "client_id": REFERENCE } }) ; "in_an_oauth_client")]
    fn only_the_node_writes_a_new_reference(body: Value) {
        let node = Node::serving("");

        let reply = node.put(STDIO, body);

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), REFERENCE_REFUSED_KIND);
        assert!(!node.file().contains("mcp."), "{}", node.file());
    }

    #[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "without_consent")]
    #[test_case(true, StatusCode::CREATED ; "with_consent")]
    fn plain_http_needs_consent(allow_http: bool, status: StatusCode) {
        let node = Node::serving("");

        let reply = node.put(HTTP, json!({ "url": PLAIN_URL, "allow_http": allow_http }));

        assert_eq!(reply.status, status, "{}", reply.body);
        if !allow_http {
            assert_eq!(kind(&reply), PLAIN_HTTP_KIND);
        }
    }

    #[test_case(KEPT_URL ; "with_a_fragment_and_no_trailing_slash")]
    #[test_case(&format!("{REMOTE_URL}?key={CANARY}") ; "with_a_query_the_page_never_sees")]
    fn a_null_url_keeps_the_saved_one_as_written_with_its_headers(url: &str) {
        let node = Node::serving(&format!(
            "[mcp.{HTTP}]\nurl = \"{url}\"\nheaders = {{ X-Key = \"{CANARY}\" }}\n"
        ));

        let reply = node.put(
            HTTP,
            json!({ "url": null, "headers": { "X-Key": null }, "timeout": 5000 }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let written = node.file();
        for kept in [&format!("url = \"{url}\""), CANARY, "timeout = 5000"] {
            assert!(written.contains(kept), "{written}");
        }
    }

    #[test_case("" ; "no_server")]
    #[test_case(&stdio_server() ; "a_command_server")]
    fn a_null_url_needs_a_saved_one(file: &str) {
        let node = Node::serving(file);
        let before = node.file();

        let reply = node.put(STDIO, json!({ "url": null }));

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert!(reply.body.contains(URL_REQUIRED), "{}", reply.body);
        assert_eq!(node.file(), before);
    }

    #[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "without_consent")]
    #[test_case(true, StatusCode::OK ; "with_consent")]
    fn a_kept_plain_http_url_needs_consent(allow_http: bool, status: StatusCode) {
        let node = Node::serving(&format!("[mcp.{HTTP}]\nurl = \"{PLAIN_URL}\"\n"));

        let reply = node.put(
            HTTP,
            json!({ "url": null, "timeout": 5000, "allow_http": allow_http }),
        );

        assert_eq!(reply.status, status, "{}", reply.body);
        if !allow_http {
            assert_eq!(kind(&reply), PLAIN_HTTP_KIND);
        }
    }

    /// A change reaches the running sessions, and the links of the hub,
    /// which tell its nodes at once what they may use of its servers now.
    #[test]
    fn toggling_reconnecting_and_removing_reach_every_running_session() {
        let node = Node::serving(&stdio_server());
        let mut lending = node
            .server
            .server
            .links()
            .unwrap()
            .hub_provider_accounts()
            .changes();
        lending.borrow_and_update();

        let toggled = node.send(
            Method::PATCH,
            &server_path(STDIO),
            Some(&node.revision()),
            json!({ "enabled": false }),
        );
        assert_eq!(toggled.status, StatusCode::OK, "{}", toggled.body);
        assert!(node.file().contains("enabled = false"), "{}", node.file());
        assert!(node.told(|command| matches!(command, McpCommand::Reread)));
        assert!(lending.has_changed().unwrap());

        let reconnected = node.send(
            Method::POST,
            &RECONNECT_PATH.replace(NAME_SEGMENT, STDIO),
            None,
            Value::Null,
        );
        assert_eq!(reconnected.status, StatusCode::OK, "{}", reconnected.body);
        assert!(node.told(
            |command| matches!(command, McpCommand::Reconnect { server } if server == STDIO)
        ));

        let removed = node.send(
            Method::DELETE,
            &server_path(STDIO),
            Some(&node.revision()),
            Value::Null,
        );
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        assert!(!node.file().contains(STDIO), "{}", node.file());
        assert!(node.told(|command| matches!(command, McpCommand::Reread)));

        let unknown = node.send(
            Method::POST,
            &RECONNECT_PATH.replace(NAME_SEGMENT, STDIO),
            None,
            Value::Null,
        );
        assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
        assert_eq!(kind(&unknown), UNKNOWN_SERVER_KIND);
    }

    #[test]
    fn a_project_server_is_listed_with_its_trust_and_never_written() {
        let node = Node::serving("");
        let root = node.directory.path().join("project");
        let project_file = root.join(PROJECT_DIR).join(MCP_FILE);
        fs::create_dir_all(project_file.parent().unwrap()).unwrap();
        let project = format!("version = {MCP_VERSION}\n{}", stdio_server());
        fs::write(&project_file, &project).unwrap();
        fs::write(
            project_file.with_file_name(ENV.name),
            format!("{ENV_KEY}={CANARY}\n"),
        )
        .unwrap();
        let added = node.send(Method::POST, PROJECTS_PATH, None, json!({ "path": root }));
        assert!(added.status.is_success(), "{}", added.body);

        let listed = node.listed();
        let saved = node.put(STDIO, json!({ "command": [OTHER_COMMAND] }));

        let project_servers = &listed["projects"][0]["servers"];
        assert_eq!(project_servers[0]["name"], STDIO, "{listed}");
        assert_eq!(project_servers[0]["trust"], "untrusted");
        assert_eq!(
            project_servers[0]["environment"],
            json!([ENV_KEY, "HOME_DIR", "TOKEN"])
        );
        assert!(!listed.to_string().contains(CANARY), "{listed}");
        assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.body);
        assert_eq!(fs::read_to_string(&project_file).unwrap(), project);
        assert!(node.file().contains(OTHER_COMMAND));
    }

    /// What the fake authorization server answers its token endpoint with.
    fn minted() -> (&'static str, String) {
        (
            OK,
            format!(r#"{{"access_token":"{ACCESS_CANARY}","refresh_token":"r1","expires_in":60}}"#),
        )
    }

    /// Where a paused token endpoint says a request arrived, and waits to be
    /// let go.
    struct Paused {
        arrived: Sender<()>,
        release: Receiver<()>,
    }

    /// An MCP origin that is its own authorization server, answering
    /// discovery and its token endpoint with `token`, once `paused` lets it.
    fn auth_server(token: (&'static str, String), paused: Option<Paused>) -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let serving = origin.clone();
        let paused = Arc::new(paused);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let (token, serving, paused) =
                    (token.clone(), serving.clone(), Arc::clone(&paused));
                thread::spawn(move || {
                    answer_auth(&stream, &token, &serving, paused.as_ref().as_ref())
                });
            }
        });
        format!("{origin}/mcp")
    }

    fn answer_auth(
        stream: &TcpStream,
        token: &(&'static str, String),
        serving: &str,
        paused: Option<&Paused>,
    ) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let path = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        reader.read_exact(&mut vec![0; length]).unwrap();
        let (status, answer) = if path.contains("oauth-protected-resource") {
            (
                OK,
                format!(r#"{{"authorization_servers":["{serving}"],"resource":"{serving}/mcp"}}"#),
            )
        } else if path.contains("oauth-authorization-server") {
            (
                OK,
                format!(
                    r#"{{"issuer":"{serving}","authorization_endpoint":"{serving}/authorize","token_endpoint":"{serving}{TOKEN_PATH}","code_challenge_methods_supported":["S256"]}}"#
                ),
            )
        } else if path == TOKEN_PATH {
            if let Some(paused) = paused {
                paused.arrived.send(()).unwrap();
                paused.release.recv().unwrap();
            }
            (token.0, token.1.clone())
        } else {
            ("404 Not Found", String::new())
        };
        let _ = write!(
            &*stream,
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
    }

    fn serving_sign_in(url: &str) -> Node {
        Node::serving(&format!(
            "[mcp.{HTTP}]\nurl = \"{url}\"\n[mcp.{HTTP}.oauth]\nclient_id = \"{CLIENT_ID}\"\n"
        ))
    }

    fn signing_in(token: (&'static str, String)) -> (Node, String) {
        let url = auth_server(token, None);
        (serving_sign_in(&url), url)
    }

    fn stored(node: &Node, url: &str) -> Option<McpAuthData> {
        load_mcp_auth(node.storage(), &McpServerName::new(HTTP).unwrap(), url)
    }

    /// The flow a sign-in began under, and the redirect that finishes it.
    fn begin(node: &Node) -> (String, Url) {
        let begun = node.send(
            Method::POST,
            &AUTH_PATH.replace(NAME_SEGMENT, HTTP),
            None,
            Value::Null,
        );
        assert_eq!(begun.status, StatusCode::CREATED, "{}", begun.body);
        let begun: Value = serde_json::from_str(&begun.body).unwrap();
        let authorize = Url::parse(begun["authorize_url"].as_str().unwrap()).unwrap();
        let state = authorize
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let mut redirect = Url::parse(begun["redirect_uri"].as_str().unwrap()).unwrap();
        redirect
            .query_pairs_mut()
            .append_pair("code", CODE)
            .append_pair("state", &state);
        (begun["flow"].as_str().unwrap().to_owned(), redirect)
    }

    fn finish_path(flow: &str) -> String {
        FINISH_PATH
            .replace(NAME_SEGMENT, HTTP)
            .replace(FLOW_SEGMENT, flow)
    }

    fn finish(node: &Node, flow: &str, redirect: &str) -> Reply {
        node.send(
            Method::POST,
            &finish_path(flow),
            None,
            json!({ "redirect_url": redirect }),
        )
    }

    #[test]
    fn a_pasted_redirect_signs_in_and_reconnects_without_showing_a_token() {
        let logs = capture_logs();
        let (node, url) = signing_in(minted());
        let (flow, redirect) = begin(&node);
        let mut stray = redirect.clone();
        stray.set_query(Some(&format!("code={CODE}&state=another")));

        let strayed = finish(&node, &flow, stray.as_str());
        let finished = finish(&node, &flow, redirect.as_str());

        assert_eq!(
            strayed.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            strayed.body
        );
        assert_eq!(kind(&strayed), REDIRECT_KIND);
        assert_eq!(finished.status, StatusCode::OK, "{}", finished.body);
        let saved = stored(&node, &url).unwrap();
        assert_eq!(saved.tokens.unwrap().access, ACCESS_CANARY);
        assert!(
            node.told(
                |command| matches!(command, McpCommand::Reconnect { server } if server == HTTP)
            )
        );
        let listed = node.listed();
        assert_eq!(
            listed["servers"][0]["sign_in"]["signed_in"], true,
            "{listed}"
        );

        let signed_out = node.send(
            Method::DELETE,
            &AUTH_PATH.replace(NAME_SEGMENT, HTTP),
            None,
            Value::Null,
        );

        assert_eq!(signed_out.status, StatusCode::OK, "{}", signed_out.body);
        assert!(stored(&node, &url).is_none());
        assert!(
            node.told(
                |command| matches!(command, McpCommand::Reconnect { server } if server == HTTP)
            )
        );
        for shown in [
            finished.body,
            listed.to_string(),
            signed_out.body,
            logs.text(),
        ] {
            assert!(!shown.contains(ACCESS_CANARY), "{shown}");
            assert!(!shown.contains(CODE), "{shown}");
        }
    }

    /// A server turned off for this machine's own sessions still signs in,
    /// as a hub lends it with that sign-in to the nodes it is assigned to.
    #[test]
    fn a_server_turned_off_still_signs_in() {
        let url = auth_server(minted(), None);
        let node = Node::serving(&format!(
            "[mcp.{HTTP}]\nurl = \"{url}\"\nenabled = false\n[mcp.{HTTP}.oauth]\nclient_id = \"{CLIENT_ID}\"\n"
        ));
        let (flow, redirect) = begin(&node);

        let finished = finish(&node, &flow, redirect.as_str());

        assert_eq!(finished.status, StatusCode::OK, "{}", finished.body);
        assert_eq!(
            stored(&node, &url).unwrap().tokens.unwrap().access,
            ACCESS_CANARY
        );
    }

    #[test]
    fn a_sign_in_whose_code_was_used_answers_spent() {
        let (node, _url) = signing_in((BAD_REQUEST, r#"{"error":"invalid_grant"}"#.to_owned()));
        let (flow, redirect) = begin(&node);

        let failed = finish(&node, &flow, redirect.as_str());
        let again = finish(&node, &flow, redirect.as_str());

        assert_eq!(failed.status, StatusCode::BAD_GATEWAY, "{}", failed.body);
        assert_eq!(kind(&failed), SIGN_IN_FAILED_KIND);
        assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
        assert_eq!(kind(&again), SPENT_KIND);
    }

    #[test]
    fn a_sign_in_answers_only_whoever_began_it() {
        let (node, _url) = signing_in(minted());
        let (flow, redirect) = begin(&node);
        let other = node.server.device_token();

        let reply = node.send_as(
            &other,
            Method::POST,
            &finish_path(&flow),
            None,
            json!({ "redirect_url": redirect.as_str() }),
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert_eq!(kind(&reply), UNKNOWN_SIGN_IN_KIND);
    }

    #[test]
    fn a_server_with_its_own_authorization_header_never_signs_in() {
        let node = Node::serving(&http_server().replace("X-Key", "Authorization"));

        let reply = node.send(
            Method::POST,
            &AUTH_PATH.replace(NAME_SEGMENT, HTTP),
            None,
            Value::Null,
        );

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(kind(&reply), STATIC_AUTHORIZATION_KIND);
    }

    #[test_case(FinishError::Expired, StatusCode::GONE ; "expired")]
    #[test_case(FinishError::Spent, StatusCode::CONFLICT ; "spent")]
    fn a_sign_in_that_cannot_finish_says_why(error: FinishError, status: StatusCode) {
        assert_eq!(Refusal::Finish(error).answer().0, status);
    }

    #[test]
    fn a_denied_sign_in_never_repeats_the_servers_words() {
        let (node, _url) = signing_in(minted());
        let (flow, mut redirect) = begin(&node);
        redirect.set_query(Some(&format!(
            "error=access_denied&error_description={CANARY}&{}",
            redirect.query().unwrap()
        )));

        let reply = finish(&node, &flow, redirect.as_str());

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), DENIED_KIND);
        assert!(!reply.body.contains(CANARY), "{}", reply.body);
    }

    /// A value sent, saved, or refused shows in no answer and no audit line,
    /// which names only the fields a write sent.
    #[test]
    fn no_answer_or_audit_shows_a_value() {
        let logs = capture_logs();
        let node = Node::serving(&http_server());

        let saved = node.put(
            HTTP,
            json!({ "url": REMOTE_URL, "headers": { "X-Key": CANARY, "Bad\nName": CANARY } }),
        );
        let replaced = node.put(
            HTTP,
            json!({ "url": REMOTE_URL, "headers": { "X-Key": CANARY } }),
        );

        assert_eq!(
            saved.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            saved.body
        );
        assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
        let logs = logs.text();
        let audited = logs
            .lines()
            .find(|line| line.contains(MANAGED_A_NODE) && line.contains(WRITE_OPERATION))
            .unwrap_or_default();
        assert!(audited.contains("keys=\"url,headers\""), "{logs}");
        for shown in [saved.body, replaced.body, node.read().body, logs] {
            assert!(!shown.contains(CANARY), "{shown}");
        }
    }

    /// Tokens the node holds for `name` at `url`, from `issuer`.
    fn store_tokens(node: &Node, name: &str, url: &str, issuer: &str) {
        let data = McpAuthData {
            server_url: url.to_owned(),
            tokens: Some(OAuthTokens {
                access: ACCESS_CANARY.to_owned(),
                refresh: CANARY.to_owned(),
                expires: u64::MAX,
                refresh_expires: None,
                account_id: None,
            }),
            client_id: CLIENT_ID.to_owned(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: None,
            token_endpoint: None,
            issuer: Some(issuer.to_owned()),
            sign_in: None,
        };
        save_mcp_auth(node.storage(), &McpServerName::new(name).unwrap(), &data).unwrap();
    }

    fn sign_out(node: &Node) -> Reply {
        node.send(
            Method::DELETE,
            &AUTH_PATH.replace(NAME_SEGMENT, HTTP),
            None,
            Value::Null,
        )
    }

    fn remove(node: &Node, name: &str) -> Reply {
        node.send(
            Method::DELETE,
            &server_path(name),
            Some(&node.revision()),
            Value::Null,
        )
    }

    /// A name no server could have reaches no file, so it cannot name one
    /// outside the node's token directory.
    #[test_case("..%2F..%2Fescape" ; "parent")]
    #[test_case("a%2Fb" ; "slash")]
    #[test_case("a%5Cb" ; "backslash")]
    #[test_case("a%00b" ; "nul")]
    fn a_name_no_server_could_have_changes_nothing_on_disk(name: &str) {
        let node = Node::serving(&http_server());
        store_tokens(&node, HTTP, REMOTE_URL, REMOTE_URL);
        let before = node.on_disk();

        let signed_out = node.send(
            Method::DELETE,
            &AUTH_PATH.replace(NAME_SEGMENT, name),
            None,
            Value::Null,
        );
        let removed = remove(&node, name);

        for reply in [&signed_out, &removed] {
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
            assert_eq!(kind(reply), UNKNOWN_SERVER_KIND);
        }
        assert!(node.on_disk() == before);
        assert!(node.commands.iter().all(Receiver::is_empty));
    }

    /// Tokens that stayed when their server was removed are removed by
    /// removing it again, and never by signing a server out that is gone.
    #[test]
    fn removing_again_removes_the_tokens_that_stayed() {
        let node = Node::serving(&http_server());
        let token_file = node.token_file();
        fs::create_dir_all(&token_file).unwrap();

        let partly = remove(&node, HTTP);

        assert_eq!(
            partly.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            partly.body
        );
        assert_eq!(kind(&partly), PARTLY_REMOVED_KIND);
        assert_eq!(partly.headers[ETAG], node.revision());
        assert!(!node.file().contains(HTTP), "{}", node.file());
        assert!(node.told(|command| matches!(command, McpCommand::Reread)));
        fs::remove_dir(&token_file).unwrap();
        store_tokens(&node, HTTP, REMOTE_URL, REMOTE_URL);

        let signed_out = sign_out(&node);
        let removed = remove(&node, HTTP);
        let gone = remove(&node, HTTP);

        assert_eq!(
            signed_out.status,
            StatusCode::NOT_FOUND,
            "{}",
            signed_out.body
        );
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.body);
        let removed: Value = serde_json::from_str(&removed.body).unwrap();
        assert_eq!(removed["signed_out"], true);
        assert_eq!(removed[SERVER_SETS_FIELD], 0);
        assert!(!token_file.exists());
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
        assert!(node.commands.iter().all(Receiver::is_empty));
    }

    #[test]
    fn a_removal_whose_tokens_are_held_asks_for_a_retry() {
        let (status, kind, _) = Refusal::RemovedSignedIn { busy: true }.answer();

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(kind, RETRY_KIND);
    }

    fn begun_again(node: &Node, _url: &str) -> Reply {
        node.send(
            Method::POST,
            &AUTH_PATH.replace(NAME_SEGMENT, HTTP),
            None,
            Value::Null,
        )
    }

    fn signed_out(node: &Node, _url: &str) -> Reply {
        sign_out(node)
    }

    fn removed(node: &Node, _url: &str) -> Reply {
        remove(node, HTTP)
    }

    fn given_another_client(node: &Node, url: &str) -> Reply {
        node.put(
            HTTP,
            json!({ "url": url, "oauth": { "client_id": OTHER_CLIENT_ID } }),
        )
    }

    /// A sign-in whose code was being traded when the server's sign-in
    /// moved on stores nothing once the trade returns.
    #[test_case(begun_again ; "begun_again")]
    #[test_case(signed_out ; "signed_out")]
    #[test_case(removed ; "removed")]
    #[test_case(given_another_client ; "given_another_client")]
    fn a_sign_in_the_server_moved_past_stores_nothing(change: fn(&Node, &str) -> Reply) {
        let (arrived, arriving) = flume::unbounded();
        let (release, releasing) = flume::unbounded();
        let paused = Paused {
            arrived,
            release: releasing,
        };
        let url = auth_server(minted(), Some(paused));
        let node = serving_sign_in(&url);
        let (flow, redirect) = begin(&node);

        let (changed, finished) = thread::scope(|scope| {
            let finishing = scope.spawn(|| finish(&node, &flow, redirect.as_str()));
            arriving.recv().unwrap();
            let changed = change(&node, &url);
            release.send(()).unwrap();
            (changed, finishing.join().unwrap())
        });

        assert!(changed.status.is_success(), "{}", changed.body);
        assert_eq!(finished.status, StatusCode::CONFLICT, "{}", finished.body);
        assert_eq!(kind(&finished), SERVER_CHANGED_KIND);
        assert!(stored(&node, &url).is_none());
        assert!(!node.token_file().exists());
    }

    fn with_query(url: &str) -> String {
        format!("{url}?key={CANARY}")
    }

    fn with_user_info(url: &str) -> String {
        url.replacen("http://", &format!("http://user:{CANARY}@"), 1)
    }

    /// A sign-in would send the server's URL to the authorization server,
    /// so one that could carry a secret never begins.
    #[test_case(with_query ; "in_a_query")]
    #[test_case(with_user_info ; "in_user_info")]
    fn a_sign_in_never_begins_at_a_url_that_could_carry_a_secret(carrying: fn(&str) -> String) {
        let logs = capture_logs();
        let node = serving_sign_in(&carrying(&auth_server(minted(), None)));

        let reply = begun_again(&node, "");

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), URL_HAS_CREDENTIALS_KIND);
        for shown in [reply.body, logs.text()] {
            assert!(!shown.contains(CANARY), "{shown}");
        }
    }

    /// A sign-in from a browser would show what a reference in the URL
    /// reads, in the resource it asks for, so it never begins, and a read
    /// says the node signs in on its own and leaves its issuer out.
    #[test]
    fn a_url_that_reads_a_reference_signs_in_only_on_the_node() {
        let logs = capture_logs();
        let url = auth_server(minted(), None);
        let references = TempDir::new().unwrap();
        let reference = references.path().join(URL_FILE);
        fs::write(&reference, &url).unwrap();
        let node = serving_sign_in(&format!("{{file:{}}}", reference.display()));
        store_tokens(&node, HTTP, &url, ISSUER_URL);

        let reply = begun_again(&node, "");
        let listed = node.listed();

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), URL_REFERENCE_KIND);
        assert_eq!(listed["servers"][0]["url_reference"], true, "{listed}");
        assert_eq!(
            listed["servers"][0]["sign_in"]["signed_in"], true,
            "{listed}"
        );
        for shown in [reply.body, listed.to_string(), logs.text()] {
            assert!(!shown.contains(&url), "{shown}");
            assert!(!shown.contains(ISSUER_URL), "{shown}");
        }
    }

    #[test]
    fn a_read_shows_the_issuer_without_what_could_be_secret() {
        let node = Node::serving(&format!("[mcp.{HTTP}]\nurl = \"{REMOTE_URL}\"\n"));
        store_tokens(
            &node,
            HTTP,
            REMOTE_URL,
            &format!("https://user:{CANARY}@issuer.example.com/tenant?key={CANARY}#{CANARY}"),
        );

        let listed = node.listed();

        assert_eq!(
            listed["servers"][0]["sign_in"]["issuer"], SHOWN_ISSUER,
            "{listed}"
        );
        assert!(!listed.to_string().contains(CANARY), "{listed}");
    }

    #[test_case(&format!("https://user:{CANARY}@mcp.example.com/mcp"), false, Some(INVALID_KIND) ; "with_user_info")]
    #[test_case(&format!("{REMOTE_URL}?key={CANARY}"), false, Some(INVALID_KIND) ; "with_a_query")]
    #[test_case(&format!("{REMOTE_URL}#{CANARY}"), false, Some(INVALID_KIND) ; "with_a_fragment")]
    #[test_case("ftp://mcp.example.com/mcp", false, Some(INVALID_KIND) ; "another_scheme")]
    #[test_case("mcp.example.com/mcp", false, Some(INVALID_KIND) ; "no_scheme")]
    #[test_case("http://localhost:9/mcp", false, Some(PLAIN_HTTP_KIND) ; "plain_to_a_named_host")]
    #[test_case("http://10.0.0.1/mcp", false, Some(PLAIN_HTTP_KIND) ; "plain_to_a_private_address")]
    #[test_case(LOOPBACK_URL, false, None ; "plain_to_loopback")]
    #[test_case("http://[::1]:9/mcp", false, None ; "plain_to_ipv6_loopback")]
    fn a_url_is_saved_only_where_it_plainly_goes(
        url: &str,
        allow_http: bool,
        refused: Option<&str>,
    ) {
        let node = Node::serving("");

        let reply = node.put(HTTP, json!({ "url": url, "allow_http": allow_http }));

        match refused {
            Some(expected) => {
                assert_eq!(
                    reply.status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{}",
                    reply.body
                );
                assert_eq!(kind(&reply), expected);
                assert!(!node.file().contains("mcp."), "{}", node.file());
            }
            None => assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body),
        }
        assert!(!reply.body.contains(CANARY), "{}", reply.body);
    }

    /// A saved URL kept as a reference is checked where it expands to.
    #[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "without_consent")]
    #[test_case(true, StatusCode::OK ; "with_consent")]
    fn a_kept_reference_url_needs_consent_for_plain_http(allow_http: bool, status: StatusCode) {
        let referenced = format!("http://{REFERENCE}/mcp");
        let node = Node::serving(&format!("[mcp.{HTTP}]\nurl = \"{referenced}\"\n"));

        let reply = node.put(HTTP, json!({ "url": referenced, "allow_http": allow_http }));

        assert_eq!(reply.status, status, "{}", reply.body);
        if !allow_http {
            assert_eq!(kind(&reply), PLAIN_HTTP_KIND);
        }
    }

    #[test]
    fn a_command_shows_only_its_flags_and_paths() {
        let command = [
            "/usr/local/bin/npx".to_owned(),
            "-y".to_owned(),
            "@scope/server".to_owned(),
            "./server.js".to_owned(),
            "--stdio".to_owned(),
            format!("--token={CANARY}"),
            "--key".to_owned(),
            CANARY.to_owned(),
            format!("./config={CANARY}"),
        ];

        let shown = command_summary(&command);

        assert_eq!(
            shown,
            [
                "npx",
                "-y",
                "@scope/server",
                "./server.js",
                "--stdio",
                OMITTED,
                "--key",
                OMITTED,
                OMITTED
            ]
        );
    }

    #[test]
    fn a_command_sent_as_null_keeps_the_saved_one() {
        let node = Node::serving(
            &stdio_server().replace("\"--stdio\"]", &format!("\"--stdio\", \"{CANARY}\"]")),
        );

        let listed = node.listed();
        let kept = node.put(
            STDIO,
            json!({ "command": null, "environment": { "TOKEN": null, "HOME_DIR": null } }),
        );
        let fresh = node.put(HTTP, json!({ "command": null }));

        assert_eq!(
            listed["servers"][0]["command"],
            json!([COMMAND, "--stdio", OMITTED])
        );
        assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
        assert!(
            node.file()
                .contains(&format!("[\"{COMMAND}\", \"--stdio\", \"{CANARY}\"]")),
            "{}",
            node.file()
        );
        assert_eq!(
            fresh.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            fresh.body
        );
        assert_eq!(kind(&fresh), SECRET_REQUIRED_KIND);
    }

    #[test]
    fn an_edit_that_leaves_out_enabled_and_timeout_keeps_them() {
        let node = Node::serving(
            &stdio_server().replace("command =", "enabled = false\ntimeout = 5000\ncommand ="),
        );

        let reply = node.put(
            STDIO,
            json!({ "command": [COMMAND, "--stdio"], "environment": { "TOKEN": null, "HOME_DIR": null } }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed = node.listed();
        assert_eq!(listed["servers"][0]["enabled"], false, "{listed}");
        assert_eq!(listed["servers"][0]["timeout"], 5000, "{listed}");
    }

    #[test]
    fn only_the_sessions_a_command_reached_are_counted() {
        let mut node = Node::serving(&stdio_server());
        drop(node.commands.pop());

        let toggled = node.send(
            Method::PATCH,
            &server_path(STDIO),
            Some(&node.revision()),
            json!({ "enabled": false }),
        );

        assert_eq!(toggled.status, StatusCode::OK, "{}", toggled.body);
        let toggled: Value = serde_json::from_str(&toggled.body).unwrap();
        assert_eq!(toggled[SERVER_SETS_FIELD], SERVER_SETS - 1);
        assert_eq!(
            toggled[SESSIONS_FIELD],
            (SERVER_SETS - 1) * SESSIONS_PER_SET
        );
        let listed = node.listed();
        assert_eq!(listed[SERVER_SETS_FIELD], SERVER_SETS);
        assert_eq!(listed[SESSIONS_FIELD], SERVER_SETS * SESSIONS_PER_SET);
    }

    #[test_case(REMOTE_URL, "unknown" ; "named_host")]
    #[test_case(PUBLIC_ADDRESS_URL, "not_required" ; "public_address")]
    #[test_case(LOOPBACK_URL, "untrusted" ; "loopback")]
    fn a_project_server_shows_the_trust_a_session_would_need(url: &str, trust: &str) {
        let directory = TempDir::new().unwrap();
        let storage = StateDir::from_path(directory.path().to_path_buf());
        let server = RawServerConfig {
            enabled: true,
            timeout: DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Http(RawHttpFields {
                url: url.to_owned(),
                headers: HashMap::new(),
                oauth: None,
                allow_private: false,
            }),
        };

        let listed = project_server(HTTP, &server, &storage, None);

        assert_eq!(serde_json::to_value(listed.trust).unwrap(), trust);
    }

    #[test]
    fn a_project_server_shows_whether_the_names_in_its_env_are_trusted() {
        let directory = TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let storage = StateDir::from_path(root.join("state"));
        let mut server = RawServerConfig {
            enabled: true,
            timeout: DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Stdio(RawStdioFields {
                command: vec![OTHER_COMMAND.to_owned()],
                ..RawStdioFields::default()
            }),
        };
        let trust = |server: &RawServerConfig| {
            serde_json::to_value(project_server(STDIO, server, &storage, Some(&root)).trust)
                .unwrap()
        };
        let grant = |server: &RawServerConfig| {
            Reviewed::of(server).trust(&storage, &root, STDIO).unwrap();
        };

        grant(&server);
        assert_eq!(trust(&server), "trusted");
        server.set_project_env(&HashMap::from([(ENV_KEY.to_owned(), CANARY.to_owned())]));
        assert_eq!(trust(&server), "untrusted");
        grant(&server);
        assert_eq!(trust(&server), "trusted");
    }

    fn refused_kind(begun: Result<Beginning, Refusal>) -> Option<&'static str> {
        begun.err().map(|refusal| refusal.kind())
    }

    #[test]
    fn a_sign_in_holds_its_place_before_it_begins() {
        let sign_ins = McpSignIns::default();

        let first = sign_ins.begin(HTTP).ok();
        assert_eq!(refused_kind(sign_ins.begin(HTTP)), Some(BEGINNING_KIND));
        drop(first);
        let others: Vec<Beginning> = (0..MAX_SIGN_INS)
            .filter_map(|index| sign_ins.begin(&format!("server-{index}")).ok())
            .collect();
        assert_eq!(others.len(), MAX_SIGN_INS);
        assert_eq!(refused_kind(sign_ins.begin(HTTP)), Some(TOO_MANY_KIND));
        drop(others);
        assert!(sign_ins.begin(HTTP).is_ok());
    }

    /// A lent server whose URL the hub hides is listed without it, marked
    /// hidden, and one the hub shows is listed with it.
    #[test_case(true ; "hidden")]
    #[test_case(false ; "shown")]
    fn a_lent_url_the_hub_hides_is_never_listed(hidden: bool) {
        let lent = LentMcp {
            hub: HTTP.to_owned(),
            servers: vec![LentMcpServer {
                name: HTTP.to_owned(),
                url: REMOTE_URL.to_owned(),
                url_mark: hidden.then(|| URL_MARK.to_owned()),
                timeout_ms: DEFAULT_TIMEOUT_MS,
                allow_private: false,
                auth: LentMcpAuth::None,
                definition: String::new(),
            }],
            refused: Vec::new(),
        };

        let listed = serde_json::to_value(lent_listed(lent, &HashMap::new())).unwrap();

        let server = &listed["servers"][0];
        assert_eq!(server.get("url_hidden").is_some(), hidden, "{server}");
        assert_eq!(server.get("url").is_none(), hidden, "{server}");
        assert_eq!(listed.to_string().contains(REMOTE_URL), !hidden, "{listed}");
    }
}
