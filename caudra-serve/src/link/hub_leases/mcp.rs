//! The node's end of the remote MCP servers its managing hub lends: their
//! definitions, in memory only and bound to the tenure the hub told them
//! in, screened against the names the node's own global `mcp.toml` takes,
//! and what each signs in with, leased of the hub for the definition the
//! node takes and held in memory only, never past the lend. Each change to
//! what the node takes wakes [`HubLeases::mcp_changes`], so running
//! sessions read their MCP servers again.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::time::Duration;

use caudra_agent::mcp::file::McpFile;
use caudra_config::global_config_dir;
use caudra_config::mcp::MCP_FILE;
use caudra_link::control::{
    HubMcpAuth, HubMcpServer, LeaseGrant, LeaseOutcome, LeaseResource, LeasedSecret,
    MAX_HUB_MCP_SERVERS, Message, REFUSED_NAME_TAKEN, REFUSED_TOO_MANY, RefusedMcpServer,
    header_value_takes,
};
use caudra_link::identity::{Locator, random_id};
use caudra_providers::provider_accounts::hub::{
    LentMcp, LentMcpAuth, LentMcpCredential, LentMcpRefusal, LentMcpServer, RefusedMcp,
};
use caudra_storage::auth::now_millis;
use tokio::sync::watch;

use super::{FileStamp, HubLeases, LEASE_TERM, LEASE_TIMEOUT, Leasing, millis};
use crate::link::hub_credentials::LEASE_SIGNED_OUT;

/// Parts [`LentMcpServer::definition`]: the tenure, then the digest.
const LEND_SEPARATOR: char = '/';
const NOT_LENT: &str = "the hub no longer lends this server as the node holds it";
const HUB_UNREACHABLE: &str = "the hub that lends this server is unreachable";
const HUB_REFUSED: &str = "the hub refused to lend what this server signs in with";
const MISMATCHED: &str = "the hub lent something this server does not sign in with";
const EXPIRED: &str = "the hub lent a token that expires before the node could use it";
/// How long before a lent token expires the node stops sending it, as its
/// clock and the server's may differ.
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);

/// The servers a hub lends, screened against `mcp.toml` as `stamp` found
/// it: all it told, those the node took, and those it refused.
#[derive(Default)]
pub(super) struct McpScreen {
    all: Vec<HubMcpServer>,
    stamp: Option<FileStamp>,
    servers: Vec<LentMcpServer>,
    pub(super) refused: Vec<RefusedMcpServer>,
}

impl McpScreen {
    pub(super) fn of(all: Vec<HubMcpServer>) -> Self {
        let stamp = mcp_stamp();
        let (servers, refused) = screen_mcp(&all);
        Self {
            all,
            stamp,
            servers,
            refused,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// What a hub lends of MCP and the tenure it told it in, with what each
/// server it lends signs in with and the requests for that still out, all
/// of which go with it.
pub(super) struct McpFrom {
    pub(super) hub: String,
    pub(super) tenure: Locator,
    pub(super) screen: McpScreen,
    credentials: HashMap<String, HeldCredential>,
    asked: HashMap<String, AskedCredential>,
}

/// What a lent server signs in with, for the definition `definition`
/// names by its digest, until `until_ms`, in Unix milliseconds.
struct HeldCredential {
    definition: String,
    credential: LentMcpCredential,
    until_ms: u64,
}

/// A request for what a lent server signs in with, asked over the link
/// `link` for the definition `definition` names.
struct AskedCredential {
    server: String,
    definition: String,
    link: u64,
    waiter: SyncSender<Result<LentMcpCredential, LentMcpRefusal>>,
}

impl McpFrom {
    /// The digest of the definition of server `name` the node takes now
    /// when `lend` names it, as [`LentMcpServer::definition`] does, and it
    /// signs in.
    fn signing_in(&self, name: &str, lend: &str) -> Option<String> {
        let (tenure, digest) = lend.rsplit_once(LEND_SEPARATOR)?;
        (tenure == self.tenure.to_string())
            .then(|| self.taken(name, digest))
            .flatten()
            .filter(|server| server.auth != LentMcpAuth::None)
            .map(|server| server.definition.clone())
    }

    fn taken(&self, name: &str, digest: &str) -> Option<&LentMcpServer> {
        self.screen
            .servers
            .iter()
            .find(|server| server.name == name && server.definition == digest)
    }

    /// Drops what is held or asked for a definition the node no longer
    /// takes, as after the hub changed it or the node refused it.
    fn retain_taken(&mut self) {
        let screen = &self.screen;
        let takes = |name: &str, digest: &str| {
            screen
                .servers
                .iter()
                .any(|server| server.name == name && server.definition == digest)
        };
        self.credentials
            .retain(|name, held| takes(name, &held.definition));
        self.asked
            .retain(|_, asked| takes(&asked.server, &asked.definition));
    }

    /// What the grant `grant` lends for server `name`, by its definition
    /// `definition`, and until when, `None` when it is not what that
    /// server signs in with: an access token for OAuth, or a value for
    /// each of its headers and no other.
    fn credential(
        &self,
        name: &str,
        definition: &str,
        grant: LeaseGrant,
        now_ms: u64,
    ) -> Option<(LentMcpCredential, u64)> {
        let server = self
            .screen
            .all
            .iter()
            .find(|server| server.name == name && server.digest() == definition)?;
        match (server.auth, grant) {
            (
                HubMcpAuth::Oauth,
                LeaseGrant::Access {
                    access, expires_ms, ..
                },
            ) => Some((
                LentMcpCredential::Bearer(access.expose().to_owned()),
                expires_ms,
            )),
            (HubMcpAuth::Headers, LeaseGrant::Headers { headers })
                if headers.keys().eq(sorted(&server.headers))
                    && headers
                        .values()
                        .all(|value| header_value_takes(value.expose())) =>
            {
                let values = headers
                    .into_iter()
                    .map(|(header, value)| (header, value.expose().to_owned()))
                    .collect();
                Some((
                    LentMcpCredential::Headers(values),
                    now_ms.saturating_add(millis(LEASE_TERM)),
                ))
            }
            _ => None,
        }
    }
}

/// Whether what is held until `until_ms` may still be sent at `now_ms`,
/// short of [`EXPIRY_MARGIN`] before it expires.
fn usable(until_ms: u64, now_ms: u64) -> bool {
    until_ms > now_ms.saturating_add(millis(EXPIRY_MARGIN))
}

/// `headers` in the order a map of them iterates.
fn sorted(headers: &[String]) -> BTreeSet<&String> {
    headers.iter().collect()
}

impl Leasing {
    pub(super) fn mcp_by(&self, hub: &str) -> Option<&McpFrom> {
        self.mcp.as_ref().filter(|mcp| mcp.hub == hub)
    }

    /// The servers the node takes now, whichever hub lends them.
    pub(super) fn mcp_servers(&self) -> &[LentMcpServer] {
        self.mcp
            .as_ref()
            .map_or(&[], |mcp| mcp.screen.servers.as_slice())
    }

    /// The servers of `hub`'s the node refuses now.
    pub(super) fn refused_mcp(&self, hub: &str) -> Vec<RefusedMcpServer> {
        self.mcp_by(hub)
            .map(|mcp| mcp.screen.refused.clone())
            .unwrap_or_default()
    }

    /// Takes `screen` as what `hub` lends in `tenure`, keeping what is held
    /// or asked for each definition it lends still, or drops what it lent
    /// without one or once it lends nothing.
    pub(super) fn keep_mcp(&mut self, hub: &str, tenure: Option<&Locator>, screen: McpScreen) {
        match tenure {
            Some(tenure) if !screen.is_empty() => {
                let (credentials, asked) = self
                    .mcp
                    .take()
                    .filter(|kept| kept.hub == hub && kept.tenure == *tenure)
                    .map(|kept| (kept.credentials, kept.asked))
                    .unwrap_or_default();
                let mut kept = McpFrom {
                    hub: hub.to_owned(),
                    tenure: tenure.clone(),
                    screen,
                    credentials,
                    asked,
                };
                kept.retain_taken();
                self.mcp = Some(kept);
            }
            _ if self.mcp_by(hub).is_some() => {
                tracing::info!(%hub, "dropped the MCP servers a hub no longer lends");
                self.mcp = None;
            }
            _ => {}
        }
    }
}

impl HubLeases {
    /// Wakes each time the MCP servers the node takes from its hub change.
    pub(crate) fn mcp_changes(&self) -> watch::Receiver<()> {
        self.mcp_changed.subscribe()
    }

    /// Wakes [`Self::mcp_changes`] when the servers `leasing` takes differ
    /// from `before`.
    pub(super) fn note_mcp(&self, before: &[LentMcpServer], leasing: &Leasing) {
        if leasing.mcp_servers() != before {
            self.mcp_changed.send_modify(|_| {});
        }
    }

    /// Screens the servers the hub lends again once `mcp.toml` changed
    /// since they were screened: one whose name a server of the node's own
    /// took since is dropped, one whose name was freed is taken, and the hub
    /// hears what the node refuses now.
    pub(super) fn rescreen_mcp(&self) {
        let stamp = mcp_stamp();
        let all = match &self.leasing().mcp {
            Some(mcp) if mcp.screen.stamp != stamp => mcp.screen.all.clone(),
            _ => return,
        };
        let screen = McpScreen::of(all);
        let (hub, control, message) = {
            let mut leasing = self.leasing();
            let before = leasing.mcp_servers().to_vec();
            let Some(mcp) = leasing
                .mcp
                .as_mut()
                .filter(|mcp| mcp.screen.all == screen.all)
            else {
                return;
            };
            let refused_moved = mcp.screen.refused != screen.refused;
            mcp.screen = screen;
            mcp.retain_taken();
            let hub = mcp.hub.clone();
            self.note_mcp(&before, &leasing);
            if !refused_moved {
                return;
            }
            tracing::info!(%hub, refused = leasing.refused_mcp(&hub).len(), "screened the hub's MCP servers again as mcp.toml changed");
            let message = Message::HubProvidersRefused {
                refused: leasing.refused_providers.clone(),
                endpoints: leasing
                    .lent_by(&hub)
                    .map(|lent| lent.refused.clone())
                    .unwrap_or_default(),
                mcp: leasing.refused_mcp(&hub),
                variables: leasing.refused_variables(&hub),
            };
            let control = leasing.links.get(&hub).map(|(_, control)| control.clone());
            (hub, control, message)
        };
        if let Some(control) = control
            && let Err(error) = control.send(message)
        {
            tracing::debug!(%hub, %error, "could not tell a hub which MCP servers this node refuses now");
        }
    }

    /// What the lent server `server` signs in with for the lend `lend`
    /// names: the one held while its term lasts, unless it is `rejected`,
    /// else what the hub that lends the server leases now. Refused once the
    /// hub no longer lends that definition in the tenure it told it in.
    /// Blocks until the hub answers, for at most [`LEASE_TIMEOUT`].
    pub(super) fn lent_mcp_credential_now(
        &self,
        server: &str,
        lend: &str,
        rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal> {
        let not_lent = || LentMcpRefusal::Refused(NOT_LENT.into());
        let unreachable = || LentMcpRefusal::Refused(HUB_UNREACHABLE.into());
        let hub = self
            .leasing()
            .mcp
            .as_ref()
            .map(|mcp| mcp.hub.clone())
            .ok_or_else(not_lent)?;
        let tenure = self.tenure(&hub);
        let request = random_id().map_err(|_| unreachable())?;
        let key = request.to_string();
        let (waiter, answer) = mpsc::sync_channel(1);
        let (control, definition) = {
            let mut leasing = self.leasing();
            let link = leasing
                .links
                .get(&hub)
                .map(|(token, control)| (*token, control.clone()));
            let mcp = leasing
                .mcp
                .as_mut()
                .filter(|mcp| mcp.hub == hub && Some(&mcp.tenure) == tenure.as_ref())
                .ok_or_else(not_lent)?;
            let definition = mcp.signing_in(server, lend).ok_or_else(not_lent)?;
            if let Some(held) = mcp.credentials.get(server).filter(|held| {
                held.definition == definition
                    && usable(held.until_ms, now_millis())
                    && Some(&held.credential) != rejected
            }) {
                return Ok(held.credential.clone());
            }
            let (link, control) = link.ok_or_else(unreachable)?;
            mcp.asked.insert(
                key.clone(),
                AskedCredential {
                    server: server.to_owned(),
                    definition: definition.clone(),
                    link,
                    waiter,
                },
            );
            (control, definition)
        };
        let rejected = match rejected {
            Some(LentMcpCredential::Bearer(token)) => Some(LeasedSecret::new(token.as_str())),
            _ => None,
        };
        let sent = control.send(Message::LeaseRequest {
            request,
            resource: LeaseResource::McpServer,
            provider: String::new(),
            credential: server.to_owned(),
            rejected,
            definition: Some(definition),
        });
        let forget = || {
            if let Some(mcp) = self.leasing().mcp.as_mut() {
                mcp.asked.remove(&key);
            }
        };
        if sent.is_err() {
            forget();
            return Err(unreachable());
        }
        answer.recv_timeout(LEASE_TIMEOUT).unwrap_or_else(|waited| {
            forget();
            Err(match waited {
                RecvTimeoutError::Timeout => unreachable(),
                RecvTimeoutError::Disconnected => not_lent(),
            })
        })
    }

    /// Takes `hub`'s answer, over the link `link`, to request `request`
    /// when it asked what a lent server signs in with, and gives `outcome`
    /// back otherwise. What it lends is kept, and reaches whoever waits,
    /// only while the request went over that link, the node takes the
    /// definition it asked for, and the hub lent it in the tenure it
    /// manages the node in now and told the server in.
    pub(super) fn mcp_answered(
        &self,
        hub: &str,
        link: u64,
        request: &str,
        outcome: LeaseOutcome,
        now_ms: u64,
    ) -> Option<LeaseOutcome> {
        let tenure = self.tenure(hub);
        let mut leasing = self.leasing();
        let Some(mcp) = leasing.mcp.as_mut().filter(|mcp| mcp.hub == hub) else {
            return Some(outcome);
        };
        let Some(asked) = mcp.asked.remove(request) else {
            return Some(outcome);
        };
        let current = asked.link == link
            && tenure.as_ref() == Some(&mcp.tenure)
            && mcp.taken(&asked.server, &asked.definition).is_some();
        let answer = match outcome {
            LeaseOutcome::Granted {
                grant,
                tenure: lent_in,
            } if current && lent_in == mcp.tenure => {
                match mcp.credential(&asked.server, &asked.definition, grant, now_ms) {
                    Some((_, until_ms)) if !usable(until_ms, now_ms) => {
                        tracing::warn!(%hub, server = %asked.server, "refused a lent MCP token that expires too soon");
                        Err(LentMcpRefusal::Refused(EXPIRED.into()))
                    }
                    Some((credential, until_ms)) => {
                        mcp.credentials.insert(
                            asked.server.clone(),
                            HeldCredential {
                                definition: asked.definition.clone(),
                                credential: credential.clone(),
                                until_ms,
                            },
                        );
                        Ok(credential)
                    }
                    None => {
                        tracing::warn!(%hub, server = %asked.server, "refused a lease of what a lent MCP server does not sign in with");
                        Err(LentMcpRefusal::Refused(MISMATCHED.into()))
                    }
                }
            }
            LeaseOutcome::Granted { .. } => {
                tracing::info!(%hub, server = %asked.server, "dropped a lease that came after its MCP server was withdrawn");
                Err(LentMcpRefusal::Refused(NOT_LENT.into()))
            }
            LeaseOutcome::Refused { code } => {
                mcp.credentials.remove(&asked.server);
                tracing::info!(%hub, server = %asked.server, %code, "the hub refused to lend what an MCP server signs in with");
                Err(if code == LEASE_SIGNED_OUT {
                    LentMcpRefusal::SignedOut
                } else {
                    LentMcpRefusal::Refused(format!("{HUB_REFUSED}: {code}"))
                })
            }
        };
        let _ = asked.waiter.try_send(answer);
        None
    }

    /// What the hub that manages the node now lends of MCP, while it does
    /// so in the tenure it told it in.
    pub(super) fn lent_mcp_now(&self) -> LentMcp {
        self.rescreen_mcp();
        let Some(hub) = self.leasing().mcp.as_ref().map(|mcp| mcp.hub.clone()) else {
            return LentMcp::default();
        };
        let tenure = self.tenure(&hub);
        let leasing = self.leasing();
        leasing
            .mcp_by(&hub)
            .filter(|mcp| tenure.as_ref() == Some(&mcp.tenure))
            .map(|mcp| LentMcp {
                hub: hub.clone(),
                servers: mcp
                    .screen
                    .servers
                    .iter()
                    .map(|server| LentMcpServer {
                        definition: format!("{}{LEND_SEPARATOR}{}", mcp.tenure, server.definition),
                        ..server.clone()
                    })
                    .collect(),
                refused: mcp
                    .screen
                    .refused
                    .iter()
                    .map(|refused| RefusedMcp {
                        name: refused.name.clone(),
                        code: refused.code.clone(),
                    })
                    .collect(),
            })
            .unwrap_or_default()
    }
}

/// The servers among `told` this node takes from its managing hub, and why
/// it refuses each other: over the bounds, out of shape, or under a name a
/// server of its own global `mcp.toml` already answers to.
fn screen_mcp(told: &[HubMcpServer]) -> (Vec<LentMcpServer>, Vec<RefusedMcpServer>) {
    let own = if told.is_empty() {
        Some(HashSet::new())
    } else {
        own_mcp_names()
    };
    let mut taken: Vec<LentMcpServer> = Vec::new();
    let mut refused = Vec::new();
    for (position, server) in told.iter().enumerate() {
        let code = if position >= MAX_HUB_MCP_SERVERS {
            Some(REFUSED_TOO_MANY)
        } else if let Some(code) = server.problem() {
            Some(code)
        } else if own.as_ref().is_none_or(|own| own.contains(&server.name))
            || taken.iter().any(|kept| kept.name == server.name)
        {
            Some(REFUSED_NAME_TAKEN)
        } else {
            None
        };
        match code {
            None => taken.push(lent(server)),
            Some(code) => {
                tracing::warn!(server = %server.name, code, "refused an MCP server the hub lends");
                refused.push(RefusedMcpServer {
                    name: server.name.clone(),
                    code: code.to_owned(),
                });
            }
        }
    }
    (taken, refused)
}

fn lent(server: &HubMcpServer) -> LentMcpServer {
    LentMcpServer {
        name: server.name.clone(),
        url: server.url.clone(),
        url_mark: server.url_mark.clone(),
        timeout_ms: server.timeout,
        allow_private: server.allow_private,
        auth: match server.auth {
            HubMcpAuth::None => LentMcpAuth::None,
            HubMcpAuth::Headers => LentMcpAuth::Headers,
            HubMcpAuth::Oauth => LentMcpAuth::OAuth,
        },
        definition: server.digest(),
    }
}

/// The names of the servers of this node's own global `mcp.toml`, as it
/// writes them. `None` when it cannot be read, so no lent server is taken
/// under a name the node might use.
fn own_mcp_names() -> Option<HashSet<String>> {
    let Some(directory) = global_config_dir() else {
        return Some(HashSet::new());
    };
    match McpFile::load(&directory.join(MCP_FILE)).and_then(|file| file.servers()) {
        Ok(servers) => Some(servers.into_keys().collect()),
        Err(error) => {
            tracing::warn!(%error, "refused the hub's MCP servers as mcp.toml could not be read");
            None
        }
    }
}

/// When the global `mcp.toml` last changed and its length, `None` while it
/// cannot be read.
fn mcp_stamp() -> Option<FileStamp> {
    let metadata = fs::metadata(global_config_dir()?.join(MCP_FILE)).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use caudra_link::control::{
        HUB_MCP_VERSION, HubMcpAuth, HubMcpServer, LeaseGrant, LeasedSecret,
    };
    use caudra_link::identity::random_id;
    use caudra_providers::provider_accounts::hub::LentMcpCredential;
    use test_case::test_case;

    use super::super::millis;
    use super::{EXPIRY_MARGIN, LEND_SEPARATOR, McpFrom, McpScreen, lent, usable};

    const NAME: &str = "manuals";
    const URL: &str = "https://manuals.example.com/mcp";
    const TIMEOUT_MS: u64 = 1_000;
    const AUTHORIZATION: &str = "Authorization";
    const OTHER_HEADER: &str = "X-Tenant";
    const SECRET: &str = "sk-canary-lent";
    const NOW_MS: u64 = 1_000;
    const EXPIRES_MS: u64 = 9_000;
    const STALE_DIGEST: &str = "stale";

    fn server(auth: HubMcpAuth) -> HubMcpServer {
        HubMcpServer {
            version: HUB_MCP_VERSION,
            name: NAME.to_owned(),
            url: URL.to_owned(),
            timeout: TIMEOUT_MS,
            auth,
            allow_private: false,
            headers: match auth {
                HubMcpAuth::Headers => vec![AUTHORIZATION.to_owned()],
                HubMcpAuth::None | HubMcpAuth::Oauth => Vec::new(),
            },
            sign_in: None,
            url_hidden: false,
            url_mark: None,
            unknown: BTreeMap::new(),
        }
    }

    fn lending(server: HubMcpServer) -> McpFrom {
        McpFrom {
            hub: NAME.to_owned(),
            tenure: random_id().unwrap(),
            screen: McpScreen {
                servers: vec![lent(&server)],
                all: vec![server],
                stamp: None,
                refused: Vec::new(),
            },
            credentials: HashMap::new(),
            asked: HashMap::new(),
        }
    }

    fn headers(names: &[&str]) -> LeaseGrant {
        LeaseGrant::Headers {
            headers: names
                .iter()
                .map(|name| ((*name).to_owned(), LeasedSecret::new(SECRET)))
                .collect(),
        }
    }

    fn header_valued(value: &str) -> LeaseGrant {
        LeaseGrant::Headers {
            headers: [(AUTHORIZATION.to_owned(), LeasedSecret::new(value))].into(),
        }
    }

    fn access() -> LeaseGrant {
        LeaseGrant::Access {
            access: LeasedSecret::new(SECRET),
            expires_ms: EXPIRES_MS,
            account_id: None,
        }
    }

    fn key() -> LeaseGrant {
        LeaseGrant::ApiKey {
            key: LeasedSecret::new(SECRET),
            host: None,
        }
    }

    #[test]
    fn an_access_token_is_held_until_it_expires() {
        let from = lending(server(HubMcpAuth::Oauth));
        let digest = told_digest(&from);

        let lent = from.credential(NAME, &digest, access(), NOW_MS);

        assert_eq!(
            lent,
            Some((LentMcpCredential::Bearer(SECRET.to_owned()), EXPIRES_MS))
        );
    }

    #[test]
    fn a_value_for_each_header_is_taken() {
        let from = lending(server(HubMcpAuth::Headers));
        let digest = told_digest(&from);

        let lent = from.credential(NAME, &digest, headers(&[AUTHORIZATION]), NOW_MS);

        let values = BTreeMap::from([(AUTHORIZATION.to_owned(), SECRET.to_owned())]);
        assert!(matches!(lent, Some((LentMcpCredential::Headers(taken), _)) if taken == values));
    }

    /// A grant a server does not sign in with is refused: headers it does
    /// not send, too few of them, a token for a server that sends headers,
    /// headers for one that signs in with OAuth, or a key.
    #[test_case(HubMcpAuth::Headers, headers(&[AUTHORIZATION, OTHER_HEADER]) ; "another_header")]
    #[test_case(HubMcpAuth::Headers, headers(&[]) ; "no_header")]
    #[test_case(HubMcpAuth::Headers, access() ; "a_token_for_headers")]
    #[test_case(HubMcpAuth::Oauth, headers(&[AUTHORIZATION]) ; "headers_for_oauth")]
    #[test_case(HubMcpAuth::Oauth, key() ; "a_key")]
    #[test_case(HubMcpAuth::Headers, header_valued("sk\r\nHost: elsewhere") ; "a_value_with_a_line_break")]
    fn a_grant_the_server_does_not_sign_in_with_is_refused(auth: HubMcpAuth, grant: LeaseGrant) {
        let from = lending(server(auth));
        let digest = told_digest(&from);

        assert_eq!(from.credential(NAME, &digest, grant, NOW_MS), None);
    }

    #[test]
    fn a_lend_of_the_definition_and_tenure_held_now_signs_in() {
        let from = lending(server(HubMcpAuth::Headers));
        let digest = told_digest(&from);

        let lend = format!("{}{LEND_SEPARATOR}{digest}", from.tenure);

        assert_eq!(from.signing_in(NAME, &lend), Some(digest));
    }

    /// A lend of another tenure, of a definition the node no longer holds,
    /// or of a server lent without a sign-in leases nothing.
    #[test_case(HubMcpAuth::Headers, true, false ; "another_tenure")]
    #[test_case(HubMcpAuth::Headers, false, true ; "a_stale_definition")]
    #[test_case(HubMcpAuth::None, false, false ; "keyless")]
    fn a_lend_the_node_no_longer_holds_signs_in_with_nothing(
        auth: HubMcpAuth,
        other_tenure: bool,
        stale: bool,
    ) {
        let from = lending(server(auth));
        let tenure = if other_tenure {
            random_id().unwrap()
        } else {
            from.tenure.clone()
        };
        let digest = if stale {
            STALE_DIGEST.to_owned()
        } else {
            told_digest(&from)
        };

        let lend = format!("{tenure}{LEND_SEPARATOR}{digest}");

        assert_eq!(from.signing_in(NAME, &lend), None);
    }

    /// A token is sent only while it is good for longer than the margin
    /// the clocks of the node and the server may differ by.
    #[test_case(NOW_MS + 1, false ; "about_to_expire")]
    #[test_case(NOW_MS + millis(EXPIRY_MARGIN), false ; "within_the_margin")]
    #[test_case(NOW_MS + millis(EXPIRY_MARGIN) + 1, true ; "past_the_margin")]
    fn a_lent_token_is_sent_only_short_of_its_expiry(until_ms: u64, sent: bool) {
        assert_eq!(usable(until_ms, NOW_MS), sent);
    }

    fn told_digest(from: &McpFrom) -> String {
        from.screen.all[0].digest()
    }
}
