//! The connections the server holds: made by probing a credential, kept in the
//! state directory, and resolved by exact host for each call.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_storage::integrations::{
    ConnectionRecord, StoredAccount, StoredCredential, StoredSource, delete_credential,
    load_connections, load_credential, new_connection_id, save_connections, save_credential,
};
use caudra_storage::{StateDir, StorageError};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests, ViewedFiles,
};
use crate::connection::{Connection, Credential, CredentialSource, Host, Http, Secret};
use crate::integration::{Descriptor, Integration, ViewedFilesMode};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{Account, ChangeRequestRef, RepoRef, Side};
use crate::references::References;
use crate::repositories::Repositories;
use crate::transport::StreamResponse;
use crate::viewed_store::{KeptViewedFiles, ViewedStore};
use crate::{IntegrationError, registry};

const UNKNOWN_INTEGRATION: &str = "There is no integration";
const UNKNOWN_CONNECTION: &str = "There is no connection";
pub const NOT_CONNECTED: &str = "No account is connected for";
const NO_ISSUES: &str = "does not track issues";
const NO_REPOSITORIES: &str = "does not offer repositories to clone or create";
pub const NOT_OFFERED: &str = "does not offer this";
const UNKNOWN_FIELD: &str = "This service asks for no field";
const MISSING_FIELD: &str = "is required";
const MISSING_SECRET: &str = "The saved credential is missing, so connect again";
const UNSAVED: &str = "The connection could not be saved";
const UNREADABLE: &str = "The saved connection could not be read";
const CONNECTS_ONLY_TO: &str = "connects only to";
const ALREADY_CONNECTED_AS: &str = "is already connected as";
const DISCONNECT_THERE_FIRST: &str = "Disconnect it there first";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Connected,
    Unauthorized,
    Unreachable,
    /// Not probed since the server started.
    Unchecked,
}

/// A connection as the web UI sees it. It never holds the credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionView {
    pub id: String,
    pub integration: String,
    pub host: String,
    pub source: CredentialSource,
    pub account: Option<Account>,
    pub status: ConnectionStatus,
    /// Why, when the status is not `connected`.
    pub detail: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Overview {
    pub integrations: Vec<&'static Descriptor>,
    pub connections: Vec<ConnectionView>,
}

/// What the settings form sends: the credential once, never shown again.
#[derive(Debug, Deserialize)]
pub struct NewConnection {
    pub integration: String,
    pub host: String,
    pub source: CredentialSource,
    #[serde(default)]
    pub fields: BTreeMap<String, Secret>,
}

struct Saved {
    record: ConnectionRecord,
    status: ConnectionStatus,
    detail: Option<String>,
}

impl Saved {
    fn view(&self) -> ConnectionView {
        ConnectionView {
            id: self.record.id.clone(),
            integration: self.record.integration.clone(),
            host: self.record.host.clone(),
            source: match self.record.source {
                StoredSource::Token => CredentialSource::Token,
                StoredSource::Cli => CredentialSource::Cli,
            },
            account: self.record.account.clone().map(|account| Account {
                login: account.login,
                name: account.name,
                url: account.url,
            }),
            status: self.status,
            detail: self.detail.clone(),
        }
    }
}

pub struct Hub {
    state_dir: StateDir,
    http: Http,
    integrations: &'static [&'static dyn Integration],
    saved: Mutex<Vec<Saved>>,
    /// Command-line logins read since the last probe, in memory only.
    cli_credentials: Mutex<HashMap<String, Credential>>,
    viewed: ViewedStore,
}

impl Hub {
    /// Starts with no connection when the saved list cannot be read, and says
    /// why in the log.
    pub fn open(state_dir: StateDir, http: Http) -> Self {
        Self::serving(state_dir, http, registry::integrations())
    }

    fn serving(
        state_dir: StateDir,
        http: Http,
        integrations: &'static [&'static dyn Integration],
    ) -> Self {
        let records = load_connections(&state_dir).unwrap_or_else(|error| {
            tracing::warn!(%error, "the saved integrations could not be read");
            Vec::new()
        });
        Self {
            viewed: ViewedStore::new(state_dir.clone()),
            state_dir,
            http,
            integrations,
            saved: Mutex::new(
                records
                    .into_iter()
                    .map(|record| Saved {
                        record,
                        status: ConnectionStatus::Unchecked,
                        detail: None,
                    })
                    .collect(),
            ),
            cli_credentials: Mutex::default(),
        }
    }

    pub fn overview(&self) -> Overview {
        Overview {
            integrations: self
                .integrations
                .iter()
                .map(|integration| integration.descriptor())
                .collect(),
            connections: self.saved().iter().map(Saved::view).collect(),
        }
    }

    /// Probes the credential and saves the connection only if it works. A
    /// connection to the same service and host takes the old one's place.
    pub fn connect(&self, new: NewConnection) -> Result<ConnectionView, IntegrationError> {
        let integration = self.integration(&new.integration).ok_or_else(|| {
            IntegrationError::Invalid(format!("{UNKNOWN_INTEGRATION} {}", new.integration))
        })?;
        let descriptor = integration.descriptor();
        let host = Host::parse(&new.host)?;
        self.admit_host(descriptor, &host, &self.saved())?;
        if !descriptor.sources.contains(&new.source) {
            return Err(IntegrationError::Unsupported(format!(
                "{} cannot connect with {:?}",
                descriptor.name, new.source
            )));
        }
        let credential = match new.source {
            CredentialSource::Token => token_credential(descriptor, new.fields)?,
            CredentialSource::Cli => integration.cli_credential(&host)?,
        };
        let id = self
            .saved()
            .iter()
            .find(|saved| {
                saved.record.integration == descriptor.id && saved.record.host == host.as_str()
            })
            .map_or_else(new_connection_id, |saved| saved.record.id.clone());
        self.http.forget(&id);
        let connection = Connection::new(
            id.clone(),
            host.clone(),
            credential,
            self.http.clone(),
            integration.request_policy(),
        );
        let account = integration.probe(&connection)?;
        let plain = |field: &str| {
            descriptor
                .fields
                .iter()
                .any(|known| known.id == field && !known.secret)
        };
        let credential = connection.credential();
        let record = ConnectionRecord {
            id: id.clone(),
            integration: descriptor.id.to_owned(),
            host: host.to_string(),
            source: match new.source {
                CredentialSource::Token => StoredSource::Token,
                CredentialSource::Cli => StoredSource::Cli,
            },
            account: Some(StoredAccount {
                login: account.login,
                name: account.name,
                url: account.url,
            }),
            fields: credential
                .fields()
                .filter(|(field, _)| plain(field))
                .map(|(field, value)| (field.to_owned(), value.expose().to_owned()))
                .collect(),
        };
        let mut saved = self.saved();
        self.admit_host(descriptor, &host, &saved)?;
        match new.source {
            CredentialSource::Token => save_credential(
                &self.state_dir,
                &id,
                &StoredCredential(
                    credential
                        .fields()
                        .filter(|(field, _)| !plain(field))
                        .map(|(field, value)| (field.to_owned(), value.expose().to_owned()))
                        .collect(),
                ),
            )
            .map_err(unsaved)?,
            CredentialSource::Cli => {
                delete_credential(&self.state_dir, &id).map_err(unsaved)?;
            }
        }
        let entry = Saved {
            record,
            status: ConnectionStatus::Connected,
            detail: None,
        };
        let view = entry.view();
        match saved.iter_mut().find(|saved| {
            saved.record.integration == descriptor.id && saved.record.host == host.as_str()
        }) {
            Some(existing) => {
                if existing.record.id != id {
                    delete_credential(&self.state_dir, &existing.record.id).map_err(unsaved)?;
                }
                *existing = entry;
            }
            None => saved.push(entry),
        }
        self.persist(&saved)?;
        let mut cli_credentials = self.cli_credentials();
        match new.source {
            CredentialSource::Cli => cli_credentials.insert(id, credential.clone()),
            CredentialSource::Token => cli_credentials.remove(&id),
        };
        Ok(view)
    }

    pub fn disconnect(&self, id: &str) -> Result<(), IntegrationError> {
        let mut saved = self.saved();
        let position = saved
            .iter()
            .position(|saved| saved.record.id == id)
            .ok_or_else(|| unknown_connection(id))?;
        saved.remove(position);
        self.persist(&saved)?;
        delete_credential(&self.state_dir, id).map_err(unsaved)?;
        self.viewed.forget(id);
        self.cli_credentials().remove(id);
        self.http.forget(id);
        Ok(())
    }

    /// Checks the connection's credential again. A refusal comes back as the
    /// connection's status, not as an error.
    pub fn probe(&self, id: &str) -> Result<ConnectionView, IntegrationError> {
        let record = self
            .saved()
            .iter()
            .find(|saved| saved.record.id == id)
            .map(|saved| saved.record.clone())
            .ok_or_else(|| unknown_connection(id))?;
        let integration = self.known(&record)?;
        self.cli_credentials().remove(id);
        self.http.forget(id);
        let probed = self
            .connection(integration, &record)
            .and_then(|connection| integration.probe(&connection));
        let mut saved = self.saved();
        let entry = saved
            .iter_mut()
            .find(|saved| saved.record.id == id)
            .ok_or_else(|| unknown_connection(id))?;
        match probed {
            Ok(account) => {
                entry.status = ConnectionStatus::Connected;
                entry.detail = None;
                let account = Some(StoredAccount {
                    login: account.login,
                    name: account.name,
                    url: account.url,
                });
                if entry.record.account != account {
                    entry.record.account = account;
                    let view = entry.view();
                    self.persist(&saved)?;
                    return Ok(view);
                }
            }
            Err(error) => {
                entry.status = status_of(&error);
                entry.detail = Some(error.to_string());
            }
        }
        Ok(entry.view())
    }

    /// Runs `call` against the change requests of the connection for exactly
    /// `host`. Nothing is sent anywhere when there is none.
    pub fn with_change_requests<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequests, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.change_requests(),
            |change_requests, connection| call(change_requests, connection),
        )
    }

    /// Runs the write `call` against the connection for exactly `host`, then
    /// drops every answer kept for that connection, whether the write went
    /// through or not, so the next read sees what the service holds now.
    pub fn with_review<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequestReview, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.review(),
            |review, connection| forgetting(connection, call(review, connection)),
        )
    }

    /// Runs the write `call` that edits a description, a comment or a
    /// reaction, then drops the connection's kept answers.
    pub fn with_editing<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequestEditing, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.editing(),
            |editing, connection| forgetting(connection, call(editing, connection)),
        )
    }

    /// Runs the read `call`, such as listing reviewer or label candidates.
    pub fn with_triage<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequestTriage, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.triage(),
            |able, connection| call(able, connection),
        )
    }

    /// Runs the write `call` that sets reviewers or labels, then drops the
    /// connection's kept answers.
    pub fn write_triage<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequestTriage, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.triage(),
            |triage, connection| forgetting(connection, call(triage, connection)),
        )
    }

    /// Runs the write `call` on a head branch, then drops the connection's
    /// kept answers.
    pub fn with_branches<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ChangeRequestBranches, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.branches(),
            |branches, connection| forgetting(connection, call(branches, connection)),
        )
    }

    /// Runs the read `call` against the service's own viewed marks, or the
    /// ones this hub keeps for a service whose descriptor says `server`.
    pub fn with_viewed_files<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ViewedFiles, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(host, viewed_source, |service, connection| {
            self.on_viewed_files(service, connection, call)
        })
    }

    /// Runs the write `call` that marks files, then drops the connection's
    /// kept answers.
    pub fn write_viewed_files<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn ViewedFiles, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(host, viewed_source, |service, connection| {
            forgetting(connection, self.on_viewed_files(service, connection, call))
        })
    }

    fn on_viewed_files<T>(
        &self,
        service: &dyn Integration,
        connection: &Connection,
        call: impl FnOnce(&dyn ViewedFiles, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        if let Some(viewed) = service.viewed_files() {
            return call(viewed, connection);
        }
        let change_requests = service.change_requests().ok_or_else(|| {
            IntegrationError::Unsupported(format!("{} {NOT_OFFERED}", service.descriptor().name))
        })?;
        let viewer = self
            .saved()
            .iter()
            .find(|saved| saved.record.id == connection.id())
            .and_then(|saved| saved.record.account.as_ref())
            .map(|account| account.login.clone())
            .unwrap_or_default();
        call(
            &KeptViewedFiles {
                store: &self.viewed,
                change_requests,
                viewer: &viewer,
            },
            connection,
        )
    }

    pub fn with_references<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn References, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.references(),
            |able, connection| call(able, connection),
        )
    }

    pub fn with_media<T>(
        &self,
        host: &str,
        call: impl FnOnce(&dyn Media, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_capability(
            host,
            |service| service.media(),
            |able, connection| call(able, connection),
        )
    }

    /// Which of `urls`, found in markdown of `repo`, the service on `host`
    /// hosts as media. Deciding sends nothing.
    pub fn hosts_media(
        &self,
        host: &str,
        repo: &RepoRef,
        urls: &[Url],
    ) -> Result<Vec<bool>, IntegrationError> {
        self.with_media(host, |media, connection| {
            urls.iter()
                .map(|url| Ok(media.media_request(connection, repo, url)?.is_some()))
                .collect()
        })
    }

    /// Streams the media at `url`, found in markdown of `repo`, from the
    /// service on `host` with `forwarded` range and revalidation headers.
    /// `None` when the service does not host it.
    pub fn media(
        &self,
        host: &str,
        repo: &RepoRef,
        url: &Url,
        forwarded: &[(&'static str, String)],
    ) -> Result<Option<StreamResponse>, IntegrationError> {
        self.with_media(host, |media, connection| {
            let Some(request) = media.media_request(connection, repo, url)? else {
                return Ok(None);
            };
            media
                .fetch_media(connection, repo, request, forwarded)
                .map(Some)
        })
    }

    /// Streams the `side` of `path`, a file `change` changes, from the
    /// service on `host` with `forwarded` range and revalidation headers.
    /// `None` when the file is absent on that side.
    pub fn revision_media(
        &self,
        host: &str,
        change: &ChangeRequestRef,
        path: &str,
        side: Side,
        forwarded: &[(&'static str, String)],
    ) -> Result<Option<StreamResponse>, IntegrationError> {
        self.with_media(host, |media, connection| {
            let Some(request) = media.revision_media(connection, change, path, side)? else {
                return Ok(None);
            };
            media
                .fetch_media(connection, &change.repo, request, forwarded)
                .map(Some)
        })
    }

    /// Runs `call` against the connection for exactly `host` that offers
    /// `capability`. A host whose connections all lack it is refused as
    /// unsupported, and one with no connection as not connected.
    fn with_capability<C: ?Sized + 'static, T>(
        &self,
        host: &str,
        capability: impl Fn(&'static dyn Integration) -> Option<&'static C>,
        call: impl FnOnce(&C, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        let host = Host::parse(host)?;
        let connected: Vec<(&'static dyn Integration, ConnectionRecord)> = self
            .saved()
            .iter()
            .filter(|saved| saved.record.host == host.as_str())
            .filter_map(|saved| {
                Some((
                    self.integration(&saved.record.integration)?,
                    saved.record.clone(),
                ))
            })
            .collect();
        let Some((first, _)) = connected.first() else {
            return Err(IntegrationError::NotConnected(format!(
                "{NOT_CONNECTED} {host}"
            )));
        };
        let name = first.descriptor().name;
        let (service, able, record) = connected
            .into_iter()
            .find_map(|(service, record)| Some((service, capability(service)?, record)))
            .ok_or_else(|| IntegrationError::Unsupported(format!("{name} {NOT_OFFERED}")))?;
        self.call_on(service, &record, |connection| call(able, connection))
    }

    /// Runs `call` against the issues of the connection `id`.
    pub fn with_issues<T>(
        &self,
        id: &str,
        call: impl FnOnce(&dyn IssueTracker, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_connection(
            id,
            |service| service.issues(),
            NO_ISSUES,
            |able, connection| call(able, connection),
        )
    }

    /// Runs the read `call` against the repositories of the connection `id`.
    pub fn with_repositories<T>(
        &self,
        id: &str,
        call: impl FnOnce(&dyn Repositories, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_connection(
            id,
            |service| service.repositories(),
            NO_REPOSITORIES,
            |able, connection| call(able, connection),
        )
    }

    /// Runs the write `call`, such as creating a repository, against the
    /// connection `id`, then drops its kept answers.
    pub fn write_repositories<T>(
        &self,
        id: &str,
        call: impl FnOnce(&dyn Repositories, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        self.with_connection(
            id,
            |service| service.repositories(),
            NO_REPOSITORIES,
            |repositories, connection| forgetting(connection, call(repositories, connection)),
        )
    }

    fn with_connection<C: ?Sized + 'static, T>(
        &self,
        id: &str,
        capability: impl Fn(&'static dyn Integration) -> Option<&'static C>,
        missing: &str,
        call: impl FnOnce(&C, &Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        let record = self
            .saved()
            .iter()
            .find(|saved| saved.record.id == id)
            .map(|saved| saved.record.clone())
            .ok_or_else(|| unknown_connection(id))?;
        let service = self.known(&record)?;
        let able = capability(service).ok_or_else(|| {
            IntegrationError::Unsupported(format!("{} {missing}", service.descriptor().name))
        })?;
        self.call_on(service, &record, |connection| call(able, connection))
    }

    /// Runs `call` against the connection `record` saves, and marks it
    /// unauthorized when the service refused its credential.
    fn call_on<T>(
        &self,
        service: &dyn Integration,
        record: &ConnectionRecord,
        call: impl FnOnce(&Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        let connection = self.connection(service, record)?;
        let answer = call(&connection);
        if let Err(error @ IntegrationError::Unauthorized(_)) = &answer {
            self.cli_credentials().remove(&record.id);
            if let Some(entry) = self
                .saved()
                .iter_mut()
                .find(|saved| saved.record.id == record.id)
            {
                entry.status = ConnectionStatus::Unauthorized;
                entry.detail = Some(error.to_string());
            }
        }
        answer
    }

    fn connection(
        &self,
        integration: &dyn Integration,
        record: &ConnectionRecord,
    ) -> Result<Connection, IntegrationError> {
        let host = Host::parse(&record.host)?;
        let credential = match record.source {
            StoredSource::Token => load_credential(&self.state_dir, &record.id)
                .map_err(|error| {
                    tracing::warn!(%error, connection = %record.id, "{UNREADABLE}");
                    IntegrationError::Failed(UNREADABLE.to_owned())
                })?
                .map(|stored| {
                    Credential::new(
                        stored
                            .0
                            .into_iter()
                            .chain(record.fields.clone())
                            .map(|(field, value)| (field, Secret::new(value)))
                            .collect(),
                    )
                })
                .ok_or_else(|| IntegrationError::Unauthorized(MISSING_SECRET.to_owned()))?,
            StoredSource::Cli => {
                let known = self.cli_credentials().get(&record.id).cloned();
                match known {
                    Some(credential) => credential,
                    None => {
                        let credential = integration.cli_credential(&host)?;
                        self.cli_credentials()
                            .insert(record.id.clone(), credential.clone());
                        credential
                    }
                }
            }
        };
        Ok(Connection::new(
            record.id.clone(),
            host,
            credential,
            self.http.clone(),
            integration.request_policy(),
        ))
    }

    fn integration(&self, id: &str) -> Option<&'static dyn Integration> {
        self.integrations
            .iter()
            .copied()
            .find(|integration| integration.descriptor().id == id)
    }

    fn known(
        &self,
        record: &ConnectionRecord,
    ) -> Result<&'static dyn Integration, IntegrationError> {
        self.integration(&record.integration).ok_or_else(|| {
            IntegrationError::Unsupported(format!("{UNKNOWN_INTEGRATION} {}", record.integration))
        })
    }

    /// Refuses `host` for the service `descriptor` describes when the service
    /// connects only elsewhere, when another service connects only to it, or
    /// when another service's connection in `saved` already holds it.
    fn admit_host(
        &self,
        descriptor: &Descriptor,
        host: &Host,
        saved: &[Saved],
    ) -> Result<(), IntegrationError> {
        if let Some(fixed) = descriptor.fixed_host
            && fixed != host.as_str()
        {
            return Err(IntegrationError::Invalid(format!(
                "{} {CONNECTS_ONLY_TO} {fixed}",
                descriptor.name
            )));
        }
        if let Some(owner) = self
            .integrations
            .iter()
            .map(|integration| integration.descriptor())
            .find(|other| other.id != descriptor.id && other.fixed_host == Some(host.as_str()))
        {
            return Err(IntegrationError::Invalid(format!(
                "Connect {host} as {}",
                owner.name
            )));
        }
        if let Some(holder) = saved
            .iter()
            .filter(|saved| {
                saved.record.host == host.as_str() && saved.record.integration != descriptor.id
            })
            .find_map(|saved| self.integration(&saved.record.integration))
        {
            return Err(IntegrationError::Conflict(format!(
                "{host} {ALREADY_CONNECTED_AS} {}. {DISCONNECT_THERE_FIRST}",
                holder.descriptor().name
            )));
        }
        Ok(())
    }

    fn persist(&self, saved: &[Saved]) -> Result<(), IntegrationError> {
        let records: Vec<ConnectionRecord> =
            saved.iter().map(|saved| saved.record.clone()).collect();
        save_connections(&self.state_dir, &records).map_err(unsaved)
    }

    fn saved(&self) -> MutexGuard<'_, Vec<Saved>> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cli_credentials(&self) -> MutexGuard<'_, HashMap<String, Credential>> {
        self.cli_credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The service itself when it keeps viewed marks, or when the hub keeps
/// them for it.
fn viewed_source(service: &'static dyn Integration) -> Option<&'static dyn Integration> {
    let kept = service.descriptor().capabilities.viewed_files == ViewedFilesMode::Server
        && service.change_requests().is_some();
    (service.viewed_files().is_some() || kept).then_some(service)
}

/// Every field the descriptor asks for, and no other.
fn token_credential(
    descriptor: &Descriptor,
    fields: BTreeMap<String, Secret>,
) -> Result<Credential, IntegrationError> {
    if let Some(unknown) = fields.keys().find(|id| {
        !descriptor
            .fields
            .iter()
            .any(|field| field.id == id.as_str())
    }) {
        return Err(IntegrationError::Invalid(format!(
            "{UNKNOWN_FIELD} {unknown}"
        )));
    }
    if let Some(missing) = descriptor.fields.iter().find(|field| {
        fields
            .get(field.id)
            .is_none_or(|value| value.expose().trim().is_empty())
    }) {
        return Err(IntegrationError::Invalid(format!(
            "{} {MISSING_FIELD}",
            missing.label
        )));
    }
    Ok(Credential::new(
        fields
            .into_iter()
            .map(|(id, value)| (id, Secret::new(value.expose().trim().to_owned())))
            .collect(),
    ))
}

/// `answer` after dropping every answer kept for `connection`, whether the
/// write went through or not, so the next read sees what the service holds.
fn forgetting<T>(
    connection: &Connection,
    answer: Result<T, IntegrationError>,
) -> Result<T, IntegrationError> {
    connection.forget_answers();
    answer
}

fn status_of(error: &IntegrationError) -> ConnectionStatus {
    match error {
        IntegrationError::Unauthorized(_) | IntegrationError::Forbidden(_) => {
            ConnectionStatus::Unauthorized
        }
        _ => ConnectionStatus::Unreachable,
    }
}

fn unknown_connection(id: &str) -> IntegrationError {
    IntegrationError::NotConnected(format!("{UNKNOWN_CONNECTION} {id}"))
}

fn unsaved(error: StorageError) -> IntegrationError {
    tracing::warn!(%error, "{UNSAVED}");
    IntegrationError::Failed(UNSAVED.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::connection::RequestPolicy;
    use crate::integration::{Capabilities, CredentialField, TemplateLocations};
    use crate::testing::{Fake, TOKEN, TOKEN_FIELD, http};
    use crate::transport::Request;

    const SELF_HOSTED_ID: &str = "self_hosted";
    const SELF_HOSTED_NAME: &str = "Self Hosted";
    const NEIGHBOUR_ID: &str = "neighbour";
    const NEIGHBOUR_NAME: &str = "Neighbour";
    const FIXED_ID: &str = "fixed";
    const FIXED_NAME: &str = "Fixed";
    const FIXED_HOST: &str = "fixed.example";
    const FIXED_HOST_WITH_DEFAULT_PORT: &str = "fixed.example:443";
    const HOST: &str = "code.example";
    const LOGIN: &str = "ada";
    const JSON: &str = "application/json";
    const USER_PATH: &str = "user";
    const PROBE_READS: usize = 2;
    const REVALIDATING: RequestPolicy = RequestPolicy {
        fresh_for: Duration::ZERO,
        ..RequestPolicy::DEFAULT
    };

    /// A service whose probe reads the same answer twice through the
    /// connection the hub built.
    struct Service {
        descriptor: &'static Descriptor,
        policy: RequestPolicy,
    }

    impl Integration for Service {
        fn descriptor(&self) -> &'static Descriptor {
            self.descriptor
        }

        fn request_policy(&self) -> RequestPolicy {
            self.policy.clone()
        }

        fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
            for _ in 0..PROBE_READS {
                connection.send(Request::get(user_url(connection.host().as_str()), JSON))?;
            }
            Ok(Account {
                login: LOGIN.to_owned(),
                name: None,
                url: None,
            })
        }
    }

    const fn descriptor(
        id: &'static str,
        name: &'static str,
        fixed_host: Option<&'static str>,
    ) -> Descriptor {
        Descriptor {
            id,
            name,
            default_host: fixed_host,
            fixed_host,
            host_label: "",
            host_placeholder: "",
            sources: &[CredentialSource::Token],
            fields: &[CredentialField {
                id: TOKEN_FIELD,
                label: "",
                secret: true,
                placeholder: "",
            }],
            token_url: None,
            cli_name: None,
            capabilities: Capabilities {
                change_requests: false,
                review: false,
                issues: false,
                issues_need_repository: false,
                merge_methods: &[],
                resolve_threads: false,
                comment_ranges: false,
                drafts: false,
                create_change_requests: false,
                change_request_noun: None,
                change_request_short_noun: None,
                change_request_sigil: None,
                reactions: false,
                edit_comments: false,
                delete_comments: false,
                edit_change_requests: false,
                reviewers: false,
                labels: false,
                viewed_files: ViewedFilesMode::None,
                update_methods: &[],
                auto_merge: false,
                delete_branch: false,
                revert: false,
                approve_workflows: false,
                mentions: false,
                media: false,
                reference_sigils: &[],
                autolinks: &[],
                repositories: false,
                change_request_templates: TemplateLocations {
                    files: &[],
                    directories: &[],
                    preferred: None,
                },
            },
        }
    }

    static SELF_HOSTED: Descriptor = descriptor(SELF_HOSTED_ID, SELF_HOSTED_NAME, None);
    static NEIGHBOUR: Descriptor = descriptor(NEIGHBOUR_ID, NEIGHBOUR_NAME, None);
    static FIXED: Descriptor = descriptor(FIXED_ID, FIXED_NAME, Some(FIXED_HOST));
    static SERVICES: [&dyn Integration; 3] = [
        &Service {
            descriptor: &SELF_HOSTED,
            policy: RequestPolicy::DEFAULT,
        },
        &Service {
            descriptor: &NEIGHBOUR,
            policy: REVALIDATING,
        },
        &Service {
            descriptor: &FIXED,
            policy: RequestPolicy::DEFAULT,
        },
    ];

    fn user_url(host: &str) -> Url {
        Url::parse(&format!("https://{host}/{USER_PATH}")).unwrap()
    }

    fn hub() -> (Hub, Arc<Fake>, TempDir) {
        let temp = TempDir::new().unwrap();
        let fake = Arc::new(Fake::default());
        for host in [HOST, FIXED_HOST] {
            fake.json(user_url(host).as_str(), &json!({}));
        }
        let hub = Hub::serving(
            StateDir::from_path(temp.path().to_path_buf()),
            http(&fake),
            &SERVICES,
        );
        (hub, fake, temp)
    }

    fn with_token(integration: &str, host: &str) -> NewConnection {
        NewConnection {
            fields: [(TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned()))].into(),
            ..without_token(integration, host)
        }
    }

    /// A connection whose refusal must come before its credential is read,
    /// which would refuse the missing token.
    fn without_token(integration: &str, host: &str) -> NewConnection {
        NewConnection {
            integration: integration.to_owned(),
            host: host.to_owned(),
            source: CredentialSource::Token,
            fields: BTreeMap::new(),
        }
    }

    #[test]
    fn a_service_with_a_fixed_host_connects_only_there() {
        let (hub, fake, _temp) = hub();

        let refused = hub.connect(without_token(FIXED_ID, HOST));

        assert_eq!(
            refused,
            Err(IntegrationError::Invalid(format!(
                "{FIXED_NAME} {CONNECTS_ONLY_TO} {FIXED_HOST}"
            )))
        );
        assert!(fake.sent().is_empty());
    }

    #[test_case(FIXED_HOST; "as_named")]
    #[test_case(FIXED_HOST_WITH_DEFAULT_PORT; "with_the_default_port")]
    fn another_services_fixed_host_is_refused(host: &str) {
        let (hub, fake, _temp) = hub();

        let refused = hub.connect(without_token(SELF_HOSTED_ID, host));

        assert_eq!(
            refused,
            Err(IntegrationError::Invalid(format!(
                "Connect {FIXED_HOST} as {FIXED_NAME}"
            )))
        );
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn a_host_connected_as_another_service_is_a_conflict() {
        let (hub, fake, _temp) = hub();
        hub.connect(with_token(SELF_HOSTED_ID, HOST)).unwrap();
        let sent = fake.sent().len();

        let refused = hub.connect(without_token(NEIGHBOUR_ID, HOST));

        assert_eq!(
            refused,
            Err(IntegrationError::Conflict(format!(
                "{HOST} {ALREADY_CONNECTED_AS} {SELF_HOSTED_NAME}. {DISCONNECT_THERE_FIRST}"
            )))
        );
        assert_eq!(fake.sent().len(), sent);
        assert_eq!(hub.overview().connections.len(), 1);
    }

    #[test_case(SELF_HOSTED_ID, HOST; "self_hosted")]
    #[test_case(FIXED_ID, FIXED_HOST; "fixed_host")]
    fn the_same_service_on_the_same_host_replaces_in_place(integration: &str, host: &str) {
        let (hub, _fake, _temp) = hub();
        let first = hub.connect(with_token(integration, host)).unwrap();

        let second = hub.connect(with_token(integration, host)).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(hub.overview().connections, vec![second]);
    }

    #[test_case(SELF_HOSTED_ID, 1; "fresh_answers_are_reused")]
    #[test_case(NEIGHBOUR_ID, PROBE_READS; "every_read_revalidates")]
    fn a_connection_follows_its_services_request_policy(integration: &str, sent: usize) {
        let (hub, fake, _temp) = hub();

        hub.connect(with_token(integration, HOST)).unwrap();

        assert_eq!(fake.sent().len(), sent);
    }
}
