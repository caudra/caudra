//! `caudra message` as a client of the hub that holds this machine's mail:
//! the server of this machine while it runs and `[link] mail_hub` names no
//! other, else the paired hub `mail_hub` names, or the only one, over a link
//! of its own that carries one command and closes.

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::peers::NO_HUB;
use caudra_agent::peers::mail::{
    CommandAnswer, HUB_LOST, MailCommand, MailError, MailFrame, read_frame, write_frame,
};
use caudra_config::{LinkConfig, LinkService};
use caudra_link::control::{Counter, Hello, Policy, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, LinkOptions, OpenHeader};
use caudra_storage::id::MailTokenId;
use caudra_storage::{StateDir, try_serve_lock};
use http::StatusCode;
use tokio::runtime::Builder;
use tokio::time;

use super::dial::{Hub, HubEnd, LinkStore, Tried, dial_paired};
use super::headless::{NodeError, chosen};
use super::hello;
use super::mail::{NO_WELCOME, mail_hub};
use crate::ServeError;
use crate::client::Client;
use crate::instance::{ServeRecord, read_record, record_path};
use crate::mail_tokens::{ChangeToken, CreateToken, CreatedToken, TokenView};

/// Longer than the hub's own forward deadline, so a send it forwards answers first.
const MAIL_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_ID: u64 = 1;
const FIRST_EPOCH: u64 = 1;
pub const NOT_THE_HUB: &str = "Ingress tokens live on the hub that takes the webhooks, and no Caudra server runs on this machine. Start caudra serve here, or run the command on the hub's machine";
pub const MAIL_OFF: &str = "The Caudra server of this machine routes no mail. Set `cross_session_messaging = true` under [experimental], then restart it with caudra serve --replace";
pub const NO_SUCH_TOKEN: &str =
    "The hub has no ingress token with that id. caudra message tokens list shows its tokens";

/// Why a command reached no hub, or what failed on the way.
#[derive(Debug, thiserror::Error)]
pub enum MailHubError {
    #[error("{NO_HUB}")]
    NoHub,
    /// `[link] mail_hub` names no hub, or several hubs leave the choice open.
    #[error("{0}")]
    Unchosen(&'static str),
    #[error("could not reach hub {hub}: {source}")]
    Unreachable { hub: String, source: LinkError },
    #[error("the mail channel to hub {hub} failed: {source}")]
    Channel { hub: String, source: MailError },
    #[error("hub {0} did not answer within {MAIL_COMMAND_TIMEOUT:?}")]
    Silent(String),
    #[error("{NOT_THE_HUB}")]
    NotTheHub,
    #[error("{MAIL_OFF}")]
    MailOff,
    #[error("{NO_SUCH_TOKEN}")]
    NoSuchToken,
    #[error(transparent)]
    Node(#[from] NodeError),
    #[error(transparent)]
    Serve(ServeError),
}

impl From<ServeError> for MailHubError {
    fn from(error: ServeError) -> Self {
        match error {
            ServeError::Refused { status, .. } if status == StatusCode::SERVICE_UNAVAILABLE => {
                Self::MailOff
            }
            ServeError::Refused { status, .. } if status == StatusCode::NOT_FOUND => {
                Self::NoSuchToken
            }
            error => Self::Serve(error),
        }
    }
}

/// The server of `state_dir` while it runs and has published where.
fn local_hub(state_dir: &StateDir) -> Result<Option<ServeRecord>, ServeError> {
    if try_serve_lock(state_dir)?.is_some() {
        return Ok(None);
    }
    read_record(&record_path(state_dir))
}

/// The server of `state_dir`, which keeps the ingress tokens of its own
/// hub, while it runs.
fn token_hub(state_dir: &StateDir) -> Result<ServeRecord, MailHubError> {
    local_hub(state_dir)?.ok_or(MailHubError::NotTheHub)
}

/// The ingress tokens of the hub this machine's server runs, without their secrets.
pub fn mail_tokens(state_dir: &StateDir) -> Result<Vec<TokenView>, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.mail_tokens(&record, MAIL_COMMAND_TIMEOUT)?)
}

/// Creates an ingress token on this machine's hub, answering its secret once.
pub fn create_mail_token(
    state_dir: &StateDir,
    request: &CreateToken,
) -> Result<CreatedToken, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.create_mail_token(&record, request, MAIL_COMMAND_TIMEOUT)?)
}

pub fn change_mail_token(
    state_dir: &StateDir,
    id: &MailTokenId,
    change: &ChangeToken,
) -> Result<TokenView, MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.change_mail_token(&record, id, change, MAIL_COMMAND_TIMEOUT)?)
}

pub fn revoke_mail_token(state_dir: &StateDir, id: &MailTokenId) -> Result<(), MailHubError> {
    let record = token_hub(state_dir)?;
    Ok(Client::new()?.revoke_mail_token(&record, id, MAIL_COMMAND_TIMEOUT)?)
}

/// Sends `command` to the hub that holds this machine's mail, as `link`
/// chooses it, and answers what the hub said.
pub fn mail_command(
    state_dir: &StateDir,
    link: &LinkConfig,
    command: MailCommand,
) -> Result<CommandAnswer, MailHubError> {
    if link.mail_hub.is_none()
        && link.auto_local
        && let Some(record) = local_hub(state_dir)?
    {
        return Ok(Client::new()?.mail_command(&record, &command, MAIL_COMMAND_TIMEOUT)?);
    }
    let store = Arc::new(LinkStore::open(state_dir.persistent_path()).map_err(NodeError::from)?);
    let hubs = chosen(&store, &link.hubs, false, state_dir)?;
    let (id, label) = match mail_hub(&hubs, link.mail_hub.as_deref()) {
        Ok(Some(Hub::Paired { id, label })) => (id.clone(), label.clone()),
        Ok(_) => return Err(MailHubError::NoHub),
        Err(reason) => return Err(MailHubError::Unchosen(reason)),
    };
    Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(ServeError::from)?
        .block_on(paired_command(store, &id, label, command))
}

async fn paired_command(
    store: Arc<LinkStore>,
    id: &str,
    label: String,
    command: MailCommand,
) -> Result<CommandAnswer, MailHubError> {
    let session = match dial_paired(&store, id).await.map_err(NodeError::from)? {
        Tried::Linked(session) => *session,
        Tried::Ended(HubEnd::Revoked) => return Err(NodeError::RevokedHub(label).into()),
        Tried::Ended(_) => return Err(NodeError::NoSuchHub(label).into()),
        Tried::Unreachable(source) => {
            return Err(MailHubError::Unreachable { hub: label, source });
        }
    };
    let unreachable = |source| MailHubError::Unreachable {
        hub: label.clone(),
        source,
    };
    let instance = random_id().map_err(unreachable)?;
    let options = LinkOptions {
        addresses: Vec::new(),
        hello: Hello {
            policy: Policy {
                services: BTreeSet::from([LinkService::Mail.name().to_owned()]),
                ..Policy::default()
            },
            ..hello(
                store.identity().public(),
                instance.clone(),
                ProcessKind::Headless,
            )
        },
        link_epoch: Counter(FIRST_EPOCH),
        authorize: Arc::new(|_| Ok(())),
    };
    let (link, driver) = Link::start(session, options).map_err(unreachable)?;
    let driven = tokio::spawn(driver);
    let answered = time::timeout(MAIL_COMMAND_TIMEOUT, async {
        let header = OpenHeader::new(
            ChannelKind::Mail,
            random_id().map_err(unreachable)?.to_string(),
            instance.to_string(),
        );
        let mut channel = link.open(header).await.map_err(unreachable)?;
        ask(&mut channel, command)
            .await
            .map_err(|source| MailHubError::Channel {
                hub: label.clone(),
                source,
            })
    })
    .await;
    link.close(CloseCode::Normal);
    let _ = driven.await;
    answered.unwrap_or_else(|_| Err(MailHubError::Silent(label.clone())))
}

/// Says a client's hello on `channel`, sends `command` once welcomed, and
/// answers the hub's answer to it.
async fn ask(channel: &mut Channel, command: MailCommand) -> Result<CommandAnswer, MailError> {
    let hello =
        MailFrame::client_hello().map_err(|reason| MailError::Io(io::Error::other(reason)))?;
    write_frame(channel, &hello).await?;
    let Some(MailFrame::Welcome { .. }) = read_frame(channel).await? else {
        return Err(MailError::Protocol(NO_WELCOME));
    };
    write_frame(
        channel,
        &MailFrame::Command {
            id: COMMAND_ID,
            command: Box::new(command),
        },
    )
    .await?;
    loop {
        match read_frame(channel).await? {
            Some(MailFrame::Answer { id, answer }) if id == COMMAND_ID => return Ok(*answer),
            Some(_) => {}
            None => return Err(MailError::Protocol(HUB_LOST)),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::peers::NO_HUB;
    use caudra_agent::peers::mail::{LogChannel, MailCommand};
    use caudra_config::LinkConfig;
    use caudra_link::{HubPin, HubTrust, NodeIdentity, TrustState};
    use caudra_storage::StateDir;
    use test_case::test_case;

    use super::{MailHubError, mail_command};
    use crate::link::mail::{MAIL_HUB_AMBIGUOUS, MAIL_HUB_UNKNOWN};
    use crate::test_server::private_dir;

    const FIRST_HUB: &str = "first";
    const SECOND_HUB: &str = "second";
    const UNKNOWN_HUB: &str = "unknown";
    const HUB_URL: &str = "ws://127.0.0.1:9/link";

    fn pin(label: &str) -> HubPin {
        let identity = NodeIdentity::generate().unwrap();
        HubPin {
            id: identity.public().fingerprint().to_string(),
            identity: identity.public().clone(),
            label: label.to_owned(),
            url: HUB_URL.to_owned(),
            url_kind: Default::default(),
            addresses: Vec::new(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
        }
    }

    #[test_case(&[], None, NO_HUB; "no_hub")]
    #[test_case(&[FIRST_HUB, SECOND_HUB], None, MAIL_HUB_AMBIGUOUS; "several_hubs")]
    #[test_case(&[FIRST_HUB], Some(UNKNOWN_HUB), MAIL_HUB_UNKNOWN; "an_unknown_name")]
    fn a_command_without_one_hub_to_hold_the_mail_is_refused(
        hubs: &[&str],
        named: Option<&str>,
        expected: &str,
    ) {
        let temp = private_dir();
        let trust = HubTrust::open(temp.path()).unwrap();
        for label in hubs {
            trust.save(&pin(label)).unwrap();
        }
        let link = LinkConfig {
            mail_hub: named.map(str::to_owned),
            ..LinkConfig::default()
        };
        let command = MailCommand::Log {
            channel: LogChannel::All,
            limit: 1,
        };

        let refused = mail_command(&StateDir::from_path(temp.path().to_owned()), &link, command);

        assert!(
            matches!(
                &refused,
                Err(MailHubError::NoHub | MailHubError::Unchosen(_))
            ),
            "{refused:?}"
        );
        assert_eq!(refused.unwrap_err().to_string(), expected);
    }
}
