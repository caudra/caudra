//! The connections the server holds: made by probing a credential, kept in the
//! state directory, and resolved by exact host for each call.

use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::integrations::{
    ConnectionRecord, StoredAccount, StoredCredential, StoredSource, delete_credential,
    load_connections, load_credential, new_connection_id, save_connections, save_credential,
};
use caudra_storage::{StateDir, StorageError};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::api::{self, ApiRequest, AppTarget, Sent};
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests, ViewedFiles,
};
use crate::connection::{Connection, Credential, CredentialSource, Host, Http, Secret};
use crate::cutoff::Cutoff;
use crate::integration::{Descriptor, Integration, ViewedFilesMode};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{Account, ChangeRequestRef, RepoRef, Side};
use crate::references::References;
use crate::repositories::Repositories;
use crate::transport::{Response, StreamResponse};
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
pub const SIGNS_IN_AS: &str = "The connection now signs in as";
const REBIND: &str = "so bind the role to it again with apps.bind";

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

/// A saved connection as an app's role binds to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConnection {
    pub id: String,
    /// The integration id, such as `jira`.
    pub service: String,
    pub host: String,
    /// The user it signs in as when it was made or last checked, empty when the service named
    /// none.
    pub identity: String,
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
        self.call_on(service, &record, None, |connection| call(able, connection))
    }

    /// Reads the saved connections again, for a hub beside the server that
    /// makes them. A connection still saved keeps its status.
    pub fn reload(&self) {
        if let Err(error) = self.refresh() {
            tracing::warn!(%error, "the saved integrations could not be read");
        }
    }

    /// Reads the saved connections again. A connection still saved as it was keeps its status;
    /// one removed or changed loses the command-line login and the answers kept for it.
    fn refresh(&self) -> Result<(), StorageError> {
        let records = load_connections(&self.state_dir)?;
        let mut saved = self.saved();
        let kept = mem::take(&mut *saved);
        for gone in kept.iter().filter(|known| !records.contains(&known.record)) {
            self.cli_credentials().remove(&gone.record.id);
            self.http.forget(&gone.record.id);
        }
        *saved = records
            .into_iter()
            .map(|record| {
                let known = kept.iter().find(|saved| saved.record == record);
                Saved {
                    status: known.map_or(ConnectionStatus::Unchecked, |known| known.status),
                    detail: known.and_then(|known| known.detail.clone()),
                    record,
                }
            })
            .collect();
        Ok(())
    }

    /// Every saved connection as an app binds it, read again from the state directory.
    pub fn app_connections(&self) -> Result<Vec<AppConnection>, IntegrationError> {
        self.refresh().map_err(unreadable)?;
        Ok(self
            .saved()
            .iter()
            .map(|saved| AppConnection {
                id: saved.record.id.clone(),
                service: saved.record.integration.clone(),
                host: saved.record.host.clone(),
                identity: identity(&saved.record).to_owned(),
            })
            .collect())
    }

    /// Sends an app's `request` through the connection `target` names to its service's API,
    /// with the credential values the answer must never show.
    pub fn app_request(&self, target: &AppTarget, request: ApiRequest) -> Sent<Response> {
        self.for_app(target, |service, connection| {
            api::send(connection, service.authorize(connection)?, request)
        })
    }

    /// Runs an app's read `call` against the issues of the connection `target` names, with the
    /// credential values its answer must never show.
    pub fn app_issues<T>(
        &self,
        target: &AppTarget,
        call: impl FnOnce(&dyn IssueTracker, &Connection) -> Result<T, IntegrationError>,
    ) -> Sent<T> {
        self.for_app(target, |service, connection| {
            let issues = service.issues().ok_or_else(|| {
                IntegrationError::Unsupported(format!("{} {NO_ISSUES}", service.descriptor().name))
            })?;
            call(issues, connection)
        })
    }

    /// Runs `call` against the connection `target` names, as the saved list on disk holds it
    /// now. A connection removed since, or signed in as another user than the app's binding
    /// expects, is refused before anything is sent.
    fn for_app<T>(
        &self,
        target: &AppTarget,
        call: impl FnOnce(&'static dyn Integration, &Connection) -> Result<T, IntegrationError>,
    ) -> Sent<T> {
        let mut hidden = Vec::new();
        let answer = self.app_record(target).and_then(|record| {
            let service = self.known(&record)?;
            self.call_on(
                service,
                &record,
                Some(Arc::clone(&target.cutoff)),
                |connection| {
                    hidden = api::hidden(service, connection);
                    call(service, connection)
                },
            )
        });
        Sent { answer, hidden }
    }

    fn app_record(&self, target: &AppTarget) -> Result<ConnectionRecord, IntegrationError> {
        self.refresh().map_err(unreadable)?;
        let record = self
            .saved()
            .iter()
            .find(|saved| saved.record.id == target.connection)
            .map(|saved| saved.record.clone())
            .ok_or_else(|| unknown_connection(&target.connection))?;
        let signs_in_as = identity(&record);
        if signs_in_as != target.identity {
            return Err(IntegrationError::Forbidden(format!(
                "{SIGNS_IN_AS} {signs_in_as}, not as {}, {REBIND}",
                target.identity
            )));
        }
        Ok(record)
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
        self.call_on(service, &record, None, |connection| call(able, connection))
    }

    /// Runs `call` against the connection `record` saves, for an app's call when it has a
    /// `cutoff`, and marks it unauthorized when the service refused its credential.
    fn call_on<T>(
        &self,
        service: &dyn Integration,
        record: &ConnectionRecord,
        cutoff: Option<Arc<Cutoff>>,
        call: impl FnOnce(&Connection) -> Result<T, IntegrationError>,
    ) -> Result<T, IntegrationError> {
        let connection = self.connection(service, record)?;
        let connection = match cutoff {
            Some(cutoff) => connection.for_app(cutoff),
            None => connection,
        };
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

/// The login `record` signs in as, empty when the service named none.
fn identity(record: &ConnectionRecord) -> &str {
    record
        .account
        .as_ref()
        .map_or("", |signed_in| signed_in.login.as_str())
}

fn unreadable(error: StorageError) -> IntegrationError {
    tracing::warn!(%error, "{UNREADABLE}");
    IntegrationError::Failed(UNREADABLE.to_owned())
}

fn unsaved(error: StorageError) -> IntegrationError {
    tracing::warn!(%error, "{UNSAVED}");
    IntegrationError::Failed(UNSAVED.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::connection::RequestPolicy;
    use crate::cutoff::CUT_OFF;
    use crate::integration::{ApiAccess, Capabilities, CredentialField, TemplateLocations};
    use crate::testing::{CONNECTION_ID, Fake, TOKEN, TOKEN_FIELD, http};
    use crate::transport::{AUTHORIZATION_HEADER, ApiBase, MAX_JSON_BYTES, Method, Request};

    const SELF_HOSTED_ID: &str = "self_hosted";
    const SELF_HOSTED_NAME: &str = "Self Hosted";
    const NEIGHBOUR_ID: &str = "neighbour";
    const NEIGHBOUR_NAME: &str = "Neighbour";
    const FIXED_ID: &str = "fixed";
    const FIXED_NAME: &str = "Fixed";
    const FIXED_HOST: &str = "fixed.example";
    const FIXED_HOST_WITH_DEFAULT_PORT: &str = "fixed.example:443";
    const CLI_ID: &str = "command_line";
    const CLI_NAME: &str = "Command Line";
    const TOKENS: &[CredentialSource] = &[CredentialSource::Token];
    const HOST: &str = "code.example";
    const CLI_HOST: &str = "cli.example";
    const OTHER_TOKEN: &str = "ghp_other0815";
    const FAR: Duration = Duration::from_secs(60);
    const JSON: &str = "application/json";
    const USER_PATH: &str = "user";
    const PROBE_READS: usize = 2;
    const BEARER: &str = "Bearer";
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

        fn authorize(&self, connection: &Connection) -> Result<ApiAccess, IntegrationError> {
            let token = connection.credential().field(TOKEN_FIELD).unwrap();
            Ok(ApiAccess {
                root: ApiBase::parse(&format!("https://{}", connection.host()))?,
                accept: JSON,
                headers: &[],
                credential_header: AUTHORIZATION_HEADER,
                credential: Secret::new(format!("{BEARER} {}", token.expose())),
            })
        }

        /// Signs in as the token itself, so another token is another user.
        fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
            for _ in 0..PROBE_READS {
                connection.send(Request::get(user_url(connection.host().as_str()), JSON))?;
            }
            Ok(Account {
                login: connection
                    .credential()
                    .field(TOKEN_FIELD)
                    .unwrap()
                    .expose()
                    .to_owned(),
                name: None,
                url: None,
            })
        }

        fn cli_credential(&self, _host: &Host) -> Result<Credential, IntegrationError> {
            Ok(Credential::new(
                [(TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned()))].into(),
            ))
        }
    }

    const fn descriptor(
        id: &'static str,
        name: &'static str,
        fixed_host: Option<&'static str>,
        sources: &'static [CredentialSource],
    ) -> Descriptor {
        Descriptor {
            id,
            name,
            default_host: fixed_host,
            fixed_host,
            host_label: "",
            host_placeholder: "",
            sources,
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

    static SELF_HOSTED: Descriptor = descriptor(SELF_HOSTED_ID, SELF_HOSTED_NAME, None, TOKENS);
    static NEIGHBOUR: Descriptor = descriptor(NEIGHBOUR_ID, NEIGHBOUR_NAME, None, TOKENS);
    static FIXED: Descriptor = descriptor(FIXED_ID, FIXED_NAME, Some(FIXED_HOST), TOKENS);
    static COMMAND_LINE: Descriptor = descriptor(CLI_ID, CLI_NAME, None, &[CredentialSource::Cli]);
    static SERVICES: [&dyn Integration; 4] = [
        &Service {
            descriptor: &COMMAND_LINE,
            policy: RequestPolicy::DEFAULT,
        },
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
        for host in [HOST, FIXED_HOST, CLI_HOST] {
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

    fn user_request() -> ApiRequest {
        ApiRequest {
            method: Method::Get,
            path: USER_PATH.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            max_body: MAX_JSON_BYTES,
        }
    }

    fn target(connection: &str, identity: &str) -> AppTarget {
        AppTarget {
            connection: connection.to_owned(),
            identity: identity.to_owned(),
            cutoff: Arc::new(Cutoff::new(Instant::now() + FAR)),
        }
    }

    /// A hub beside the server's on the same state directory, as an agent process opens it.
    fn beside(fake: &Arc<Fake>, temp: &TempDir) -> Hub {
        Hub::serving(
            StateDir::from_path(temp.path().to_path_buf()),
            http(fake),
            &SERVICES,
        )
    }

    #[test]
    fn an_app_request_carries_the_credential_and_names_every_value_to_hide() {
        let (hub, fake, _temp) = hub();
        let id = hub.connect(with_token(NEIGHBOUR_ID, HOST)).unwrap().id;

        let sent = hub.app_request(&target(&id, TOKEN), user_request());

        assert_eq!(sent.answer.unwrap().status, 200);
        let bearer = format!("{BEARER} {TOKEN}");
        assert_eq!(
            fake.sent().last().unwrap().authorization.as_deref(),
            Some(bearer.as_str())
        );
        let hidden: Vec<&str> = sent.hidden.iter().map(Secret::expose).collect();
        assert!(hidden.contains(&TOKEN) && hidden.contains(&bearer.as_str()));
    }

    #[test]
    fn an_app_finds_a_connection_the_server_saved_after_its_hub_opened() {
        let (server, fake, temp) = hub();
        let beside = beside(&fake, &temp);
        let id = server.connect(with_token(SELF_HOSTED_ID, HOST)).unwrap().id;

        let sent = beside.app_request(&target(&id, TOKEN), user_request());

        assert_eq!(sent.answer.unwrap().status, 200);
    }

    #[test]
    fn an_app_request_through_an_unknown_connection_sends_nothing() {
        let (hub, fake, _temp) = hub();

        let sent = hub.app_request(&target(CONNECTION_ID, TOKEN), user_request());

        assert!(matches!(
            sent.answer,
            Err(IntegrationError::NotConnected(_))
        ));
        assert!(sent.hidden.is_empty() && fake.sent().is_empty());
    }

    #[test]
    fn a_command_line_connection_the_server_removed_is_refused() {
        let (server, fake, temp) = hub();
        let beside = beside(&fake, &temp);
        let id = server
            .connect(NewConnection {
                source: CredentialSource::Cli,
                ..without_token(CLI_ID, CLI_HOST)
            })
            .unwrap()
            .id;
        let reached = beside.app_request(&target(&id, TOKEN), user_request());
        assert_eq!(reached.answer.unwrap().status, 200);
        let sent = fake.sent().len();

        server.disconnect(&id).unwrap();
        let refused = beside.app_request(&target(&id, TOKEN), user_request());

        assert!(matches!(
            refused.answer,
            Err(IntegrationError::NotConnected(_))
        ));
        assert_eq!(fake.sent().len(), sent);
    }

    #[test]
    fn a_connection_made_again_as_another_user_is_refused_until_bound_again() {
        let (server, fake, temp) = hub();
        let beside = beside(&fake, &temp);
        let id = server.connect(with_token(SELF_HOSTED_ID, HOST)).unwrap().id;
        let mut other = with_token(SELF_HOSTED_ID, HOST);
        other.fields = [(TOKEN_FIELD.to_owned(), Secret::new(OTHER_TOKEN.to_owned()))].into();
        server.connect(other).unwrap();
        let sent = fake.sent().len();

        let refused = beside.app_request(&target(&id, TOKEN), user_request());

        assert_eq!(
            refused.answer.err(),
            Some(IntegrationError::Forbidden(format!(
                "{SIGNS_IN_AS} {OTHER_TOKEN}, not as {TOKEN}, {REBIND}"
            )))
        );
        assert_eq!(fake.sent().len(), sent);
        let rebound = beside.app_request(&target(&id, OTHER_TOKEN), user_request());
        assert_eq!(rebound.answer.unwrap().status, 200);
    }

    #[test]
    fn an_app_request_cut_off_before_it_was_sent_sends_nothing() {
        let (hub, fake, _temp) = hub();
        let id = hub.connect(with_token(SELF_HOSTED_ID, HOST)).unwrap().id;
        let sent = fake.sent().len();
        let target = target(&id, TOKEN);

        assert!(!target.cutoff.cut());
        let refused = hub.app_request(&target, user_request());

        assert_eq!(
            refused.answer.err(),
            Some(IntegrationError::Unreachable(CUT_OFF.to_owned()))
        );
        assert_eq!(fake.sent().len(), sent);
    }

    #[test]
    fn app_connections_name_who_each_signs_in_as() {
        let (server, fake, temp) = hub();
        let id = server.connect(with_token(SELF_HOSTED_ID, HOST)).unwrap().id;

        let listed = beside(&fake, &temp).app_connections().unwrap();

        assert_eq!(
            listed,
            [AppConnection {
                id,
                service: SELF_HOSTED_ID.to_owned(),
                host: HOST.to_owned(),
                identity: TOKEN.to_owned(),
            }]
        );
    }

    #[test_case(SELF_HOSTED_ID, 1; "fresh_answers_are_reused")]
    #[test_case(NEIGHBOUR_ID, PROBE_READS; "every_read_revalidates")]
    fn a_connection_follows_its_services_request_policy(integration: &str, sent: usize) {
        let (hub, fake, _temp) = hub();

        hub.connect(with_token(integration, HOST)).unwrap();

        assert_eq!(fake.sent().len(), sent);
    }
}
