//! What the decision and embedding endpoints of `providers.toml` share:
//! the one place their tables, keys and active rows change, the revision a
//! remote editor names them at, and the rule that a key goes only to the
//! destination it was saved for. The command line, the terminal UI and the
//! manage API all edit through here.

use std::error::Error;
use std::fmt::Write;
use std::fs::File;
use std::sync::{Arc, PoisonError, RwLock};

use caudra_config::api_key::ApiKeySetting;
use caudra_config::atomic_file::Locking;
use caudra_config::decisions::{DecisionEndpoint, DecisionEndpointDef, DecisionProtocol};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingEndpointDef};
use caudra_config::interpolation::has_reference;
use caudra_config::named_endpoint::{ApiKey, KeySource, ModelClass};
use caudra_config::providers::{EndpointTable, PROVIDERS_FILE, ProvidersFile, ProvidersFileError};
use caudra_config::spaces::Price;
use caudra_providers::copilot_decisions::decision_sign_in;
use caudra_providers::endpoint_models::{
    ListedModel, ModelListError, decision_models, embedding_models,
};
use caudra_providers::provider_accounts::CredentialSource;
use caudra_providers::provider_accounts::hub::{
    Lent, LentEndpoints, lent_endpoints, lent_key, rescreen_lent,
};
use caudra_storage::active_endpoint::{
    ActiveEndpoint, EndpointSelection, PendingEndpointRename, advance_key_generation,
    begin_endpoint_rename, end_endpoint_rename, key_generation, lock_endpoints,
    pending_endpoint_rename, try_lock_endpoints,
};
use caudra_storage::auth::{
    copy_decision_credentials, copy_embedding_credentials, delete_decision_credentials,
    delete_embedding_credentials, load_decision_credentials, load_embedding_credentials,
    save_decision_credentials, save_embedding_credentials, validate_name,
};
use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::endpoint_usage::{UsageClass, rename_endpoint_usage};
use caudra_storage::private_file::FileRevision;
use caudra_storage::{StateDir, StorageError};
use sha2::{Digest, Sha256};
use smol::block_on;
use thiserror::Error;
use tracing::{error, info, warn};
use url::{Host, Url};

use crate::mcp::config::risky_ip;

const SEPARATOR: &[u8] = &[0];
/// Stands for the model of an endpoint asked for its models before one is
/// chosen. Nothing sends it.
const NO_MODEL_YET: &str = "none";
const SIGNS_IN_MESSAGE: &str = "a GitHub Copilot endpoint takes no key: it sends your Copilot sign-in (caudra auth login copilot)";
/// How names that only the user's own network answers for end.
const OWN_NETWORK_SUFFIXES: [&str; 3] = [".internal", ".local", ".localhost"];

#[derive(Debug, Error)]
pub enum EndpointsError {
    #[error(
        "{PROVIDERS_FILE}, a key, or the endpoint in use changed since it was read; read it again and make the change again"
    )]
    Stale,
    #[error(
        "enter the key for the changed address: the saved key only goes to the address it was saved for"
    )]
    KeyRequired,
    #[error(
        "no {class} endpoint named `{name}` in {PROVIDERS_FILE}; run: caudra auth login --{class}"
    )]
    Unknown { class: &'static str, name: String },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Providers(#[from] ProvidersFileError),
    #[error("{class} endpoint key: {source}")]
    Credential {
        class: &'static str,
        #[source]
        source: StorageError,
    },
    #[error("persist the active {class} endpoint: {source}")]
    ActiveRow {
        class: &'static str,
        #[source]
        source: StorageError,
    },
    #[error("lock the model endpoints against other editors: {0}")]
    Lock(#[source] StorageError),
    #[error("the hub holds no key lease for its {class} endpoint `{name}` now, so it is not used")]
    LeaseEnded { class: &'static str, name: String },
    #[error(
        "this machine has a {class} endpoint named `{name}` of its own, so the hub's is not used"
    )]
    NameTaken { class: &'static str, name: String },
    #[error("the hub lends the {class} endpoint `{name}`, so only the hub can take it away")]
    Lent { class: &'static str, name: String },
    #[error("this machine already has a {class} endpoint named `{name}`")]
    Exists { class: &'static str, name: String },
    #[error("the hub lends a {class} endpoint named `{name}`; choose another name")]
    LentName { class: &'static str, name: String },
    #[error("the hub lends the {class} endpoint `{name}`, so only the hub can rename it")]
    LentRename { class: &'static str, name: String },
    #[error("what this hub lends nodes did not follow the rename: {0}")]
    Lending(String),
    #[error("move the {class} endpoint's usage to its new name: {source}")]
    Usage {
        class: &'static str,
        #[source]
        source: StorageError,
    },
    #[error("the record of a model endpoint rename under way: {0}")]
    Pending(#[source] StorageError),
    #[error(
        "the {class} endpoint `{from}` was not fully renamed to `{to}` ({source}); rename it again to finish"
    )]
    PartlyRenamed {
        class: &'static str,
        from: String,
        to: String,
        #[source]
        source: Box<EndpointsError>,
    },
}

/// Why the endpoint chosen for a class is not used now, which leaves the
/// class off rather than use another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lapse {
    /// Neither this machine nor the hub it was chosen from defines it.
    Missing,
    /// The hub lends it, but this machine has one of its own by that name.
    NameTaken,
    /// The hub lends it, but holds no key lease for it now.
    LeaseEnded,
}

impl Lapse {
    /// Why `C`'s endpoint `name` is not used, as an error says it.
    pub fn error<C: EndpointClass>(self, name: &str) -> EndpointsError {
        match self {
            Self::Missing => EndpointsError::Unknown {
                class: C::CLASS,
                name: name.to_owned(),
            },
            Self::NameTaken => name_taken::<C>(name),
            Self::LeaseEnded => lease_ended::<C>(name),
        }
    }
}

/// A class of named endpoints: its `providers.toml` table, where its keys
/// are saved, and its active row.
pub trait EndpointClass {
    type Def: EndpointTable;
    type Endpoint: PartialEq;
    /// How messages name the class, which is also its login flag.
    const CLASS: &'static str;
    const ACTIVE: ActiveEndpoint;
    /// Whether a new endpoint becomes the one in use even while another is.
    const NEW_REPLACES_ACTIVE: bool;
    const MODEL_CLASS: ModelClass;
    /// What the usage ledger files the class's spend under.
    const USAGE_CLASS: UsageClass;

    fn resolve(def: &Self::Def, name: &str) -> Result<Self::Endpoint, String>;

    /// The first of `stored`, the endpoint's `api_key` and its fallback
    /// variable that yields a key.
    fn api_key(endpoint: &Self::Endpoint, stored: Option<String>)
    -> Result<Option<ApiKey>, String>;

    fn load_key(dir: &StateDir, name: &str) -> Result<Option<String>, StorageError>;

    fn save_key(dir: &StateDir, name: &str, key: &str) -> Result<(), StorageError>;

    fn delete_key(dir: &StateDir, name: &str) -> Result<bool, StorageError>;

    /// Saves `from`'s key, as saved, under `to` too. False when it has none.
    fn copy_key(dir: &StateDir, from: &str, to: &str) -> Result<bool, StorageError>;

    /// The endpoints of the class among those the hub lends.
    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>>;

    fn name_of(endpoint: &Self::Endpoint) -> &str;

    /// `endpoint` under the name `name`.
    fn named(endpoint: &Self::Endpoint, name: &str) -> Self::Endpoint;

    /// `def` with nothing that depends on its model, so it resolves before
    /// one is chosen.
    fn without_model(def: Self::Def) -> Self::Def;

    /// Makes `model` the model of `def`, dropping what `model` cannot do.
    fn use_model(def: &mut Self::Def, model: &ListedModel);

    /// Asks `endpoint`'s server for its models, sending exactly `key`.
    fn listed_models(
        endpoint: &Self::Endpoint,
        key: Option<&str>,
    ) -> Result<Vec<ListedModel>, ModelListError>;
}

pub struct DecisionEndpoints;

pub struct EmbeddingEndpoints;

impl EndpointClass for DecisionEndpoints {
    type Def = DecisionEndpointDef;
    type Endpoint = DecisionEndpoint;
    const CLASS: &'static str = "decision";
    const ACTIVE: ActiveEndpoint = ACTIVE_DECISION_ENDPOINT;
    const NEW_REPLACES_ACTIVE: bool = true;
    const MODEL_CLASS: ModelClass = ModelClass::Decisions;
    const USAGE_CLASS: UsageClass = UsageClass::Decisions;

    fn resolve(def: &Self::Def, name: &str) -> Result<Self::Endpoint, String> {
        def.resolve(name).map_err(|error| error.to_string())
    }

    fn api_key(
        endpoint: &Self::Endpoint,
        stored: Option<String>,
    ) -> Result<Option<ApiKey>, String> {
        if endpoint.protocol == DecisionProtocol::Copilot {
            return copilot_sign_in(endpoint)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        endpoint.api_key(stored).map_err(|error| error.to_string())
    }

    fn load_key(dir: &StateDir, name: &str) -> Result<Option<String>, StorageError> {
        Ok(load_decision_credentials(dir, name)?.map(|credentials| credentials.api_key))
    }

    fn save_key(dir: &StateDir, name: &str, key: &str) -> Result<(), StorageError> {
        save_decision_credentials(dir, name, key)
    }

    fn delete_key(dir: &StateDir, name: &str) -> Result<bool, StorageError> {
        delete_decision_credentials(dir, name)
    }

    fn copy_key(dir: &StateDir, from: &str, to: &str) -> Result<bool, StorageError> {
        copy_decision_credentials(dir, from, to)
    }

    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>> {
        lent.decisions
    }

    fn name_of(endpoint: &Self::Endpoint) -> &str {
        &endpoint.name
    }
    fn named(endpoint: &Self::Endpoint, name: &str) -> Self::Endpoint {
        DecisionEndpoint {
            name: name.to_owned(),
            ..endpoint.clone()
        }
    }

    fn without_model(def: Self::Def) -> Self::Def {
        DecisionEndpointDef {
            model: None,
            images: None,
            ..def
        }
    }

    fn use_model(def: &mut Self::Def, model: &ListedModel) {
        def.model = Some(model.id.clone());
    }

    fn listed_models(
        endpoint: &Self::Endpoint,
        key: Option<&str>,
    ) -> Result<Vec<ListedModel>, ModelListError> {
        block_on(decision_models(endpoint, key))
    }
}

/// The Copilot sign-in a Copilot decision endpoint sends in place of a key,
/// read now, so a later login reaches the next engine built.
pub fn copilot_sign_in(endpoint: &DecisionEndpoint) -> Result<ApiKey, EndpointsError> {
    let sign_in = decision_sign_in(&endpoint.base_url)
        .map_err(|error| EndpointsError::Invalid(error.to_string()))?;
    Ok(ApiKey {
        value: sign_in.token,
        source: match sign_in.source {
            CredentialSource::Env(_) => KeySource::Environment,
            CredentialSource::Hub { .. } => KeySource::Hub,
            _ => KeySource::Stored,
        },
    })
}

impl EndpointClass for EmbeddingEndpoints {
    type Def = EmbeddingEndpointDef;
    type Endpoint = EmbeddingEndpoint;
    const CLASS: &'static str = "embedding";
    const ACTIVE: ActiveEndpoint = ACTIVE_EMBEDDING_ENDPOINT;
    const NEW_REPLACES_ACTIVE: bool = false;
    const MODEL_CLASS: ModelClass = ModelClass::Embeddings;
    const USAGE_CLASS: UsageClass = UsageClass::Embeddings;

    fn resolve(def: &Self::Def, name: &str) -> Result<Self::Endpoint, String> {
        def.resolve(name).map_err(|error| error.to_string())
    }

    fn api_key(
        endpoint: &Self::Endpoint,
        stored: Option<String>,
    ) -> Result<Option<ApiKey>, String> {
        endpoint.api_key(stored).map_err(|error| error.to_string())
    }

    fn load_key(dir: &StateDir, name: &str) -> Result<Option<String>, StorageError> {
        Ok(load_embedding_credentials(dir, name)?.map(|credentials| credentials.api_key))
    }

    fn save_key(dir: &StateDir, name: &str, key: &str) -> Result<(), StorageError> {
        save_embedding_credentials(dir, name, key)
    }

    fn delete_key(dir: &StateDir, name: &str) -> Result<bool, StorageError> {
        delete_embedding_credentials(dir, name)
    }

    fn copy_key(dir: &StateDir, from: &str, to: &str) -> Result<bool, StorageError> {
        copy_embedding_credentials(dir, from, to)
    }

    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>> {
        lent.embeddings
    }

    fn name_of(endpoint: &Self::Endpoint) -> &str {
        &endpoint.name
    }
    fn named(endpoint: &Self::Endpoint, name: &str) -> Self::Endpoint {
        EmbeddingEndpoint {
            name: name.to_owned(),
            ..endpoint.clone()
        }
    }

    fn without_model(def: Self::Def) -> Self::Def {
        EmbeddingEndpointDef {
            model: NO_MODEL_YET.to_owned(),
            dimensions: None,
            ..def
        }
    }

    fn use_model(def: &mut Self::Def, model: &ListedModel) {
        def.model = model.id.clone();
        def.dimensions = def.dimensions.filter(|width| model.takes_width(*width));
    }

    fn listed_models(
        endpoint: &Self::Endpoint,
        key: Option<&str>,
    ) -> Result<Vec<ListedModel>, ModelListError> {
        block_on(embedding_models(endpoint, key))
    }
}

/// What an edit or a draft test does with the endpoint's key.
#[derive(Clone, Copy)]
pub enum KeyInput<'a> {
    /// Keeps the saved key, which only goes to the destination it was saved
    /// for.
    Keep,
    Given(&'a str),
    /// Text holding `{env:}` or `{file:}` references: drops the saved key,
    /// which would come first, and writes the text as `api_key`.
    Reference(&'a str),
    /// Drops the saved key and writes `api_key = ""`, for a server that
    /// takes none.
    Keyless,
}

impl<'a> KeyInput<'a> {
    /// A key as a form gives it: blank keeps the saved one, and one that
    /// holds a reference is written as one.
    pub fn typed(key: Option<&'a str>) -> Self {
        match key.map(str::trim).filter(|key| !key.is_empty()) {
            None => Self::Keep,
            Some(key) if has_reference(key) => Self::Reference(key),
            Some(key) => Self::Given(key),
        }
    }
}

/// What an edit left behind, and the revision the endpoints are at after it.
#[derive(Debug)]
pub struct Committed<T> {
    pub revision: String,
    pub value: T,
}

impl<T> Committed<T> {
    pub fn map<U>(self, change: impl FnOnce(T) -> U) -> Committed<U> {
        Committed {
            revision: self.revision,
            value: change(self.value),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved<E> {
    pub endpoint: E,
    pub added: bool,
    pub active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub removed: bool,
    /// It was the one in use, so none of its class is now.
    pub deactivated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Renamed {
    /// It is the one of its class in use, under its new name.
    pub active: bool,
}

/// What a hub on this machine lends of its own endpoints to the nodes it
/// manages, which hold them by name.
pub trait EndpointLending: Send + Sync {
    /// Drops whatever this hub lends of `class`'s endpoint `name`, which it
    /// defines no more, so nothing kept for it reaches an endpoint that
    /// takes the name later.
    fn release_endpoint(
        &self,
        dir: &StateDir,
        class: ModelClass,
        name: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>>;

    /// Moves whatever this hub lends of `class`'s endpoint `from`, renamed
    /// to `to`, so the nodes given it hold it under the new name. A second
    /// call for the same rename moves nothing.
    fn follow_endpoint(
        &self,
        dir: &StateDir,
        class: ModelClass,
        from: &str,
        to: &str,
    ) -> Result<(), Box<dyn Error + Send + Sync>>;
}

static ENDPOINT_LENDING: RwLock<Option<Arc<dyn EndpointLending>>> = RwLock::new(None);

/// Makes every rename this process makes move what `lending` lends, in
/// place of any before.
pub fn install_endpoint_lending(lending: Arc<dyn EndpointLending>) {
    *ENDPOINT_LENDING
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(lending);
}

fn endpoint_lending() -> Option<Arc<dyn EndpointLending>> {
    ENDPOINT_LENDING
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// What a save does with the key once the table is saved.
enum KeyAction<'a> {
    Keep,
    Store(&'a str),
    Delete,
}

/// The endpoints as one read saw them, under the lock, with the revision
/// those very values hash to.
pub struct Snapshot {
    pub file: ProvidersFile,
    pub revision: String,
    rows: Rows,
}

impl Snapshot {
    pub fn active<C: EndpointClass>(&self) -> Option<&EndpointSelection> {
        self.rows.active::<C>()
    }
}

/// The rows a revision covers beside `providers.toml`, and what the hub
/// lends now.
struct Rows {
    decisions: Option<EndpointSelection>,
    embeddings: Option<EndpointSelection>,
    key_generation: u64,
    lending: Vec<u8>,
}

impl Rows {
    fn read(dir: &StateDir) -> Self {
        Self {
            decisions: ACTIVE_DECISION_ENDPOINT.selection(dir),
            embeddings: ACTIVE_EMBEDDING_ENDPOINT.selection(dir),
            key_generation: key_generation(dir),
            lending: lending(),
        }
    }

    fn active<C: EndpointClass>(&self) -> Option<&EndpointSelection> {
        if C::CLASS == DecisionEndpoints::CLASS {
            self.decisions.as_ref()
        } else {
            self.embeddings.as_ref()
        }
    }

    /// One hash over `file`'s bytes, both active rows, how many times a key
    /// changed, and what the hub lends, never a key itself.
    fn revision(&self, file: &ProvidersFile) -> String {
        let mut hasher = Sha256::new();
        if let Some(FileRevision::Present(digest)) = file.revision() {
            hasher.update(digest);
        }
        for active in [&self.decisions, &self.embeddings] {
            hasher.update(SEPARATOR);
            hasher.update(active.as_ref().map(ToString::to_string).unwrap_or_default());
        }
        hasher.update(SEPARATOR);
        hasher.update(self.key_generation.to_le_bytes());
        hasher.update(SEPARATOR);
        hasher.update(&self.lending);
        hasher
            .finalize()
            .iter()
            .fold(String::new(), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
    }
}

/// What the hub lends now as a revision covers it: its hub, each endpoint's
/// class, name and definition, and whether its key is leased now, never the
/// key.
fn lending() -> Vec<u8> {
    let lent = lent_endpoints();
    let mut state = lent.hub.clone().into_bytes();
    let mut add =
        |(class, label): (ModelClass, &str), name: &str, keyed: bool, definition: &str| {
            let leased = keyed && lent_key(class, name, definition).is_some();
            for part in [label.as_bytes(), name.as_bytes(), definition.as_bytes()] {
                state.extend_from_slice(SEPARATOR);
                state.extend_from_slice(part);
            }
            state.extend([u8::from(keyed), u8::from(leased)]);
        };
    for lent in &lent.decisions {
        let class = (DecisionEndpoints::MODEL_CLASS, DecisionEndpoints::CLASS);
        add(class, &lent.endpoint.name, lent.keyed, &lent.definition);
    }
    for lent in &lent.embeddings {
        let class = (EmbeddingEndpoints::MODEL_CLASS, EmbeddingEndpoints::CLASS);
        add(class, &lent.endpoint.name, lent.keyed, &lent.definition);
    }
    state
}

/// The endpoints and the revision a remote editor names them at, once what
/// the hub lends was screened again against them.
pub fn snapshot(state_dir: &StateDir) -> Result<Snapshot, EndpointsError> {
    rescreen_lent();
    let _locked = lock(state_dir, Locking::BestEffort)?;
    let mut file = ProvidersFile::load()?;
    finish_stopped(state_dir, &mut file, Locking::BestEffort);
    let rows = Rows::read(state_dir);
    Ok(Snapshot {
        revision: rows.revision(&file),
        file,
        rows,
    })
}

/// Saves `name` as `def`, then applies `key`: the table first, and the key
/// only once it is saved, which a failed key change takes back. A new
/// endpoint becomes the one in use when its class says so or none is. With
/// `expected`, refuses unless the endpoints are still at that revision.
pub fn save<C: EndpointClass>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    name: &str,
    def: C::Def,
    key: KeyInput<'_>,
) -> Result<Committed<Saved<C::Endpoint>>, EndpointsError> {
    edit(state_dir, expected, locking, |file| {
        let mut persist = |file: &mut ProvidersFile| file.save_with(locking);
        save_in::<C>(file, &mut persist, state_dir, name, def, key)
    })
}

/// Deletes `name`'s table, then its key, and leaves none of its class in use
/// when it was the one. One the hub lends, which this machine does not
/// define, is refused before anything changes.
pub fn remove<C: EndpointClass>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    name: &str,
) -> Result<Committed<Removed>, EndpointsError> {
    edit(state_dir, expected, locking, |file| {
        if !file.endpoints::<C::Def>().contains_key(name) && lent::<C>(name).is_some() {
            return Err(EndpointsError::Lent {
                class: C::CLASS,
                name: name.to_owned(),
            });
        }
        let mut persist = |file: &mut ProvidersFile| file.save_with(locking);
        let removed = remove_in::<C>(file, &mut persist, state_dir, name)?;
        if removed.removed
            && let Some(lending) = endpoint_lending()
            && let Err(error) = lending.release_endpoint(state_dir, C::MODEL_CLASS, name)
        {
            warn!(class = C::CLASS, endpoint = %name, %error, "removed a model endpoint the hub still lends to nodes");
        }
        Ok(removed)
    })
}

/// Makes this machine's own `name` the one of its class in use once it
/// resolves, or none.
pub fn activate<C: EndpointClass>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    name: Option<&str>,
) -> Result<Committed<Option<C::Endpoint>>, EndpointsError> {
    edit(state_dir, expected, locking, |file| {
        let endpoint = name.map(|name| usable::<C>(file, name)).transpose()?;
        persist_active::<C>(state_dir, name)?;
        Ok(endpoint)
    })
}

/// Makes the endpoint the managing hub lends as `name` the one of its
/// class in use, kept as the hub's, so it never resolves to one of this
/// machine's that takes the name later. Refused while this machine has
/// one of its own by that name.
pub fn activate_lent<C: EndpointClass>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    name: &str,
) -> Result<Committed<C::Endpoint>, EndpointsError> {
    edit(state_dir, expected, locking, |file| {
        if file.endpoints::<C::Def>().contains_key(name) {
            return Err(name_taken::<C>(name));
        }
        let (hub, lent) = lent_with_hub::<C>(name).ok_or_else(|| EndpointsError::Unknown {
            class: C::CLASS,
            name: name.to_owned(),
        })?;
        let selection = EndpointSelection::Hub {
            hub,
            name: name.to_owned(),
        };
        C::ACTIVE
            .persist_selection(state_dir, Some(&selection))
            .map_err(|source| EndpointsError::ActiveRow {
                class: C::CLASS,
                source,
            })?;
        Ok(lent.endpoint)
    })
}

/// Follows the hub `hub`'s rename of the endpoint it lends from `from` to
/// `to`: a choice of the hub's `from` becomes a choice of its `to`, which
/// is used as any choice of the hub's is, and lapses the same way while
/// this machine has one of its own named `to`. The spend filed under `from`
/// moves to `to` too, unless this machine has an endpoint of its own by
/// either name, whose spend it may be. Answers whether the choice moved. A
/// second call moves nothing.
pub fn follow_hub_endpoint_rename<C: EndpointClass>(
    state_dir: &StateDir,
    hub: &str,
    from: &str,
    to: &str,
) -> Result<bool, EndpointsError> {
    let moved = move_hub_choice::<C>(state_dir, hub, from, Some(to))?;
    let file = ProvidersFile::load()?;
    let own = file.endpoints::<C::Def>();
    if !own.contains_key(from) && !own.contains_key(to) {
        move_usage::<C>(state_dir, from, to)?;
    }
    if moved {
        info!(class = C::CLASS, %hub, %from, %to, "followed the hub's rename of the endpoint in use");
    }
    Ok(moved)
}

/// Drops a choice of the hub `hub`'s endpoint `name`, for when this
/// machine cannot tell that the endpoint the hub lends by that name is the
/// one it chose, so nothing calls another in its place. Answers whether a
/// choice went.
pub fn drop_hub_endpoint_choice<C: EndpointClass>(
    state_dir: &StateDir,
    hub: &str,
    name: &str,
) -> Result<bool, EndpointsError> {
    let dropped = move_hub_choice::<C>(state_dir, hub, name, None)?;
    if dropped {
        warn!(class = C::CLASS, %hub, endpoint = %name, "dropped the choice of the hub's endpoint, which may now be another under the same name");
    }
    Ok(dropped)
}

/// Moves the spend filed under `C`'s endpoint `from` to `to`.
fn move_usage<C: EndpointClass>(
    state_dir: &StateDir,
    from: &str,
    to: &str,
) -> Result<(), EndpointsError> {
    rename_endpoint_usage(state_dir, C::USAGE_CLASS, from, to)
        .map(drop)
        .map_err(|source| EndpointsError::Usage {
            class: C::CLASS,
            source,
        })
}

/// Makes a choice of the hub `hub`'s `from` one of its `to`, or none.
fn move_hub_choice<C: EndpointClass>(
    state_dir: &StateDir,
    hub: &str,
    from: &str,
    to: Option<&str>,
) -> Result<bool, EndpointsError> {
    let _locked = lock(state_dir, Locking::BestEffort)?;
    let chosen = EndpointSelection::Hub {
        hub: hub.to_owned(),
        name: from.to_owned(),
    };
    if active_row::<C>(state_dir)? != Some(chosen) {
        return Ok(false);
    }
    let selection = to.map(|to| EndpointSelection::Hub {
        hub: hub.to_owned(),
        name: to.to_owned(),
    });
    C::ACTIVE
        .persist_selection(state_dir, selection.as_ref())
        .map_err(|source| EndpointsError::ActiveRow {
            class: C::CLASS,
            source,
        })?;
    Ok(true)
}

/// The endpoint the hub `hub` lends as `name`, as a selection of it is
/// used now: only from that hub, never while this machine defines `name`
/// itself (`defined_here`), and only while its key, if it has one, is
/// leased. Otherwise why it is not used.
pub fn hub_selection<C: EndpointClass>(
    hub: &str,
    name: &str,
    defined_here: bool,
) -> Result<C::Endpoint, Lapse> {
    if defined_here {
        return Err(Lapse::NameTaken);
    }
    let lent = lent_with_hub::<C>(name)
        .filter(|(lender, _)| lender == hub)
        .map(|(_, lent)| lent)
        .ok_or(Lapse::Missing)?;
    leased_key::<C>(&lent).map_err(|_| Lapse::LeaseEnded)?;
    Ok(lent.endpoint)
}

/// The endpoint a test of `name` as saved calls, with its references
/// expanded, and the key it sends: the saved one, else its variable's. One
/// the hub lends sends only the key the hub leases for it.
pub fn saved_probe<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
) -> Result<(C::Endpoint, Option<String>), EndpointsError> {
    let endpoint = match usable::<C>(file, name) {
        Err(unusable @ EndpointsError::Unknown { .. }) => {
            let lent = lent::<C>(name).ok_or(unusable)?;
            let key = leased_key::<C>(&lent)?;
            return Ok((lent.endpoint, key.map(|key| key.value)));
        }
        endpoint => endpoint?,
    };
    let stored = C::load_key(state_dir, name).map_err(credential::<C>)?;
    let key = C::api_key(&endpoint, stored).map_err(EndpointsError::Invalid)?;
    Ok((endpoint, key.map(|key| key.value)))
}

/// The endpoint a test of `draft`, an unsaved edit of `name`, calls and the
/// key it sends, by the rule a save follows: the key `key` gives, else the
/// saved one only while `draft` keeps its destination, and a preset's
/// variable only at that preset's server.
pub fn draft_probe<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    mut draft: C::Def,
    key: KeyInput<'_>,
) -> Result<(C::Endpoint, Option<String>), EndpointsError> {
    let stored = C::load_key(state_dir, name).map_err(credential::<C>)?;
    let existing = file.endpoints::<C::Def>().get(name);
    let action = bind::<C>(existing, stored.is_some(), &mut draft, key)?;
    let mut drafted = file.clone();
    drafted.upsert_endpoint(name, &draft)?;
    let endpoint = usable::<C>(&drafted, name)?;
    let key = match action {
        KeyAction::Store(key) => Some(key.to_owned()),
        KeyAction::Delete if !draft.signs_in() => C::api_key(&endpoint, None)
            .map_err(EndpointsError::Invalid)?
            .map(|key| key.value),
        KeyAction::Delete | KeyAction::Keep => C::api_key(&endpoint, stored)
            .map_err(EndpointsError::Invalid)?
            .map(|key| key.value),
    };
    Ok((endpoint, key))
}

/// The models the server of `name`'s endpoint lists for its class: of the
/// saved endpoint, or of `draft`, an unsaved edit of it whose model may be
/// blank. Signed with the key a test of it would send. Blocking: call it
/// off the executor.
pub fn available_models<C: EndpointClass>(
    file: &ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    draft: Option<(C::Def, KeyInput<'_>)>,
) -> Result<Result<Vec<ListedModel>, ModelListError>, EndpointsError> {
    let (endpoint, key) = match draft {
        None => saved_probe::<C>(file, state_dir, name)?,
        Some((draft, key)) => {
            draft_probe::<C>(file, state_dir, name, C::without_model(draft), key)?
        }
    };
    Ok(C::listed_models(&endpoint, key.as_deref()).inspect_err(|error| {
        warn!(class = C::CLASS, endpoint = %name, %error, "a model endpoint did not list its models");
    }))
}

/// Makes `model` the model of this machine's own endpoint `name`, which
/// keeps its address, its key and the rest of its table.
pub fn set_model<C: EndpointClass>(
    state_dir: &StateDir,
    locking: Locking,
    name: &str,
    model: &ListedModel,
) -> Result<Saved<C::Endpoint>, EndpointsError> {
    edit(state_dir, None, locking, |file| {
        let mut def = file
            .endpoints::<C::Def>()
            .get(name)
            .cloned()
            .ok_or_else(|| EndpointsError::Unknown {
                class: C::CLASS,
                name: name.to_owned(),
            })?;
        C::use_model(&mut def, model);
        let mut persist = |file: &mut ProvidersFile| file.save_with(locking);
        save_in::<C>(file, &mut persist, state_dir, name, def, KeyInput::Keep)
    })
    .map(|saved| saved.value)
}

/// Remembers `name` as the one of its class in use, or none, under the lock
/// every edit of the endpoints takes.
pub fn persist_active<C: EndpointClass>(
    state_dir: &StateDir,
    name: Option<&str>,
) -> Result<(), EndpointsError> {
    C::ACTIVE
        .persist(state_dir, name)
        .map_err(|source| EndpointsError::ActiveRow {
            class: C::CLASS,
            source,
        })
}

/// Remembers `selection` as the one of its class in use, or none, from a
/// process that holds no lock yet, such as the terminal UI switching
/// endpoints.
pub fn switch_active<C: EndpointClass>(
    state_dir: &StateDir,
    selection: Option<&EndpointSelection>,
) -> Result<(), EndpointsError> {
    let _locked = lock(state_dir, Locking::BestEffort)?;
    C::ACTIVE
        .persist_selection(state_dir, selection)
        .map_err(|source| EndpointsError::ActiveRow {
            class: C::CLASS,
            source,
        })
}

/// Runs `change` on `providers.toml` under the lock, once the endpoints are
/// still at `expected` and a rename that stopped is finished, which must
/// leave them there too.
fn edit<T>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    change: impl FnOnce(&mut ProvidersFile) -> Result<T, EndpointsError>,
) -> Result<Committed<T>, EndpointsError> {
    let _locked = lock(state_dir, locking)?;
    let mut file = ProvidersFile::load()?;
    check_revision(state_dir, &file, expected)?;
    if let Some(pending) = pending_endpoint_rename(state_dir).map_err(EndpointsError::Pending)? {
        finish_rename(state_dir, &mut file, locking, &pending)?;
        check_revision(state_dir, &file, expected)?;
    }
    let value = change(&mut file)?;
    Ok(committed(state_dir, &file, value))
}

fn check_revision(
    state_dir: &StateDir,
    file: &ProvidersFile,
    expected: Option<&str>,
) -> Result<(), EndpointsError> {
    if expected.is_some_and(|expected| Rows::read(state_dir).revision(file) != expected) {
        return Err(EndpointsError::Stale);
    }
    Ok(())
}

fn committed<T>(state_dir: &StateDir, file: &ProvidersFile, value: T) -> Committed<T> {
    Committed {
        revision: Rows::read(state_dir).revision(file),
        value,
    }
}

/// Renames this machine's own endpoint `from` to `to`: its table, where it
/// stands in `providers.toml`, its saved key, the spend filed under it, and
/// the active row while it names `from`. On a hub, what it lends nodes of
/// `from` moves too, so they follow. With `expected`, refuses unless the
/// endpoints are still at that revision. `to` is refused while this machine
/// or the hub has an endpoint of the class by that name, as `from` is while
/// the hub lends it.
///
/// A record of the rename on disk comes first and goes last, and each step
/// between does nothing a second time, so the next edit or read of the
/// endpoints finishes a rename a crash stopped, and the same rename again
/// finishes one a failure stopped at any revision.
pub fn rename<C: EndpointClass>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    from: &str,
    to: &str,
) -> Result<Committed<Renamed>, EndpointsError> {
    let _locked = lock(state_dir, locking)?;
    let mut file = ProvidersFile::load()?;
    let requested = PendingEndpointRename {
        class: C::CLASS.to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
    };
    let pending = pending_endpoint_rename(state_dir).map_err(EndpointsError::Pending)?;
    if pending.as_ref() != Some(&requested) {
        check_revision(state_dir, &file, expected)?;
    }
    if let Some(pending) = pending {
        let active = finish_rename(state_dir, &mut file, locking, &pending)?;
        if pending == requested && file.endpoints::<C::Def>().contains_key(to) {
            return Ok(committed(state_dir, &file, Renamed { active }));
        }
        if pending != requested {
            check_revision(state_dir, &file, expected)?;
        }
    }
    refuse_rename::<C>(&file, from, to)?;
    if let Some(lending) = endpoint_lending() {
        lending
            .release_endpoint(state_dir, C::MODEL_CLASS, to)
            .map_err(|error| EndpointsError::Lending(error.to_string()))?;
    }
    begin_endpoint_rename(state_dir, &requested).map_err(EndpointsError::Pending)?;
    let active = finish_rename_of::<C>(state_dir, &mut file, locking, from, to)?;
    Ok(committed(state_dir, &file, Renamed { active }))
}

/// Why `from` may not become `to`, checked before anything changes.
fn refuse_rename<C: EndpointClass>(
    file: &ProvidersFile,
    from: &str,
    to: &str,
) -> Result<(), EndpointsError> {
    let class = C::CLASS;
    let tables = file.endpoints::<C::Def>();
    if !tables.contains_key(from) {
        let name = from.to_owned();
        return Err(match lent::<C>(from) {
            Some(_) => EndpointsError::LentRename { class, name },
            None => EndpointsError::Unknown { class, name },
        });
    }
    validate_name(to).map_err(|error| {
        EndpointsError::Invalid(format!("{class} endpoint name `{to}`: {error}"))
    })?;
    let name = to.to_owned();
    if tables.contains_key(to) {
        return Err(EndpointsError::Exists { class, name });
    }
    if lent::<C>(to).is_some() {
        return Err(EndpointsError::LentName { class, name });
    }
    Ok(())
}

/// Finishes a rename a crash stopped, unless another process holds the
/// endpoints now, as one still renaming does. For a process about to read
/// the endpoint in use.
pub fn finish_stopped_rename(state_dir: &StateDir) {
    if !matches!(pending_endpoint_rename(state_dir), Ok(Some(_))) {
        return;
    }
    let finished = try_lock_endpoints(state_dir)
        .map_err(EndpointsError::Lock)
        .and_then(|locked| {
            let Some(_locked) = locked else {
                return Ok(());
            };
            let mut file = ProvidersFile::load()?;
            finish_stopped(state_dir, &mut file, Locking::BestEffort);
            Ok(())
        });
    if let Err(error) = finished {
        warn!(%error, "could not finish a model endpoint rename that stopped");
    }
}

/// Finishes the rename on record, if any, for a read under the lock. A
/// failure is logged and leaves the record for the next one.
fn finish_stopped(state_dir: &StateDir, file: &mut ProvidersFile, locking: Locking) {
    let finished = pending_endpoint_rename(state_dir)
        .map_err(EndpointsError::Pending)
        .and_then(|pending| {
            pending.map_or(Ok(()), |pending| {
                finish_rename(state_dir, file, locking, &pending).map(drop)
            })
        });
    if let Err(error) = finished {
        warn!(%error, "could not finish a model endpoint rename that stopped");
    }
}

fn finish_rename(
    state_dir: &StateDir,
    file: &mut ProvidersFile,
    locking: Locking,
    rename: &PendingEndpointRename,
) -> Result<bool, EndpointsError> {
    let PendingEndpointRename { class, from, to } = rename;
    match class.as_str() {
        DecisionEndpoints::CLASS => {
            finish_rename_of::<DecisionEndpoints>(state_dir, file, locking, from, to)
        }
        EmbeddingEndpoints::CLASS => {
            finish_rename_of::<EmbeddingEndpoints>(state_dir, file, locking, from, to)
        }
        _ => {
            warn!(%class, %from, %to, "dropped the record of a rename of an unknown model endpoint class");
            end_endpoint_rename(state_dir).map_err(EndpointsError::Pending)?;
            Ok(false)
        }
    }
}

/// Runs each step of renaming `from` to `to` that is not done yet: the key
/// saved under `to`, the table moved and saved, the active row moved, what
/// a hub on this machine lends nodes of it moved, its spend moved, the key
/// under `from` deleted, and the record last. The table moves only once
/// `to` holds the key, so whatever reads `to` finds it. A failure before
/// the table moved takes the rename back as if it never began; one after
/// keeps the record and answers [`EndpointsError::PartlyRenamed`]. A record
/// `providers.toml` no longer matches, with neither table or both, is
/// dropped. Answers whether the endpoint is the one in use.
fn finish_rename_of<C: EndpointClass>(
    state_dir: &StateDir,
    file: &mut ProvidersFile,
    locking: Locking,
    from: &str,
    to: &str,
) -> Result<bool, EndpointsError> {
    let class = C::CLASS;
    let tables = file.endpoints::<C::Def>();
    let keyed = validate_name(from).is_ok();
    let resumed = match (tables.contains_key(from), tables.contains_key(to)) {
        (true, false) => {
            if let Err(failed) = move_table::<C>(state_dir, file, locking, keyed, from, to) {
                if let Err(error) = C::delete_key(state_dir, to) {
                    warn!(class, endpoint = %to, %error, "could not delete the key a failed rename saved");
                }
                end_endpoint_rename(state_dir).map_err(EndpointsError::Pending)?;
                return Err(failed);
            }
            false
        }
        (false, true) => true,
        (with_from, with_to) => {
            warn!(class, %from, %to, with_from, with_to, "dropped the record of a model endpoint rename providers.toml no longer matches");
            end_endpoint_rename(state_dir).map_err(EndpointsError::Pending)?;
            return Ok(false);
        }
    };
    let partly = |source| EndpointsError::PartlyRenamed {
        class,
        from: from.to_owned(),
        to: to.to_owned(),
        source: Box::new(source),
    };
    let active = match active_row::<C>(state_dir).map_err(partly)? {
        Some(EndpointSelection::Own(name)) if name == from => {
            persist_active::<C>(state_dir, Some(to)).map_err(partly)?;
            true
        }
        Some(EndpointSelection::Own(name)) => name == to,
        _ => false,
    };
    if let Some(lending) = endpoint_lending() {
        lending
            .follow_endpoint(state_dir, C::MODEL_CLASS, from, to)
            .map_err(|error| partly(EndpointsError::Lending(error.to_string())))?;
    }
    move_usage::<C>(state_dir, from, to).map_err(partly)?;
    if keyed {
        C::delete_key(state_dir, from).map_err(|error| partly(credential::<C>(error)))?;
    }
    end_endpoint_rename(state_dir).map_err(|error| partly(EndpointsError::Pending(error)))?;
    rescreen_lent();
    info!(class, %from, %to, active, resumed, "renamed a model endpoint");
    Ok(active)
}

/// `C`'s active row, or why it could not be read, for a change that must
/// not take an unread row for none.
fn active_row<C: EndpointClass>(
    state_dir: &StateDir,
) -> Result<Option<EndpointSelection>, EndpointsError> {
    C::ACTIVE
        .try_selection(state_dir)
        .map_err(|source| EndpointsError::ActiveRow {
            class: C::CLASS,
            source,
        })
}

/// The name a rename under way, which another process still makes, gives
/// this machine's own `C` endpoint `name`. A process that reads the
/// endpoint in use once that rename moved its table but not the choice of
/// it uses the endpoint under its new name.
pub fn renaming_to<C: EndpointClass>(state_dir: &StateDir, name: &str) -> Option<String> {
    pending_endpoint_rename(state_dir)
        .ok()
        .flatten()
        .filter(|pending| pending.class == C::CLASS && pending.from == name)
        .map(|pending| pending.to)
}

/// Saves `from`'s key under `to`, or drops whatever `to` held, then moves
/// the table and saves `providers.toml`.
fn move_table<C: EndpointClass>(
    state_dir: &StateDir,
    file: &mut ProvidersFile,
    locking: Locking,
    keyed: bool,
    from: &str,
    to: &str,
) -> Result<(), EndpointsError> {
    advance_key_generation(state_dir).map_err(credential::<C>)?;
    let copied = keyed && C::copy_key(state_dir, from, to).map_err(credential::<C>)?;
    if !copied {
        C::delete_key(state_dir, to).map_err(credential::<C>)?;
    }
    let mut changed = file.clone();
    changed.rename_endpoint::<C::Def>(from, to)?;
    changed.save_with(locking)?;
    *file = changed;
    Ok(())
}

/// The lock while it is held. Where the file system takes none, an edit
/// from another machine is refused and one made here goes on unlocked.
fn lock(state_dir: &StateDir, locking: Locking) -> Result<Option<File>, EndpointsError> {
    match lock_endpoints(state_dir) {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if locking == Locking::Required => Err(EndpointsError::Lock(error)),
        Err(error) => {
            warn!(%error, "the model endpoints lock is unavailable, editing unlocked");
            Ok(None)
        }
    }
}

fn save_in<C: EndpointClass>(
    file: &mut ProvidersFile,
    persist: &mut impl FnMut(&mut ProvidersFile) -> Result<(), ProvidersFileError>,
    state_dir: &StateDir,
    name: &str,
    mut def: C::Def,
    key: KeyInput<'_>,
) -> Result<Saved<C::Endpoint>, EndpointsError> {
    let stored = C::load_key(state_dir, name)
        .map_err(credential::<C>)?
        .is_some();
    let existing = file.endpoints::<C::Def>().get(name);
    let added = existing.is_none();
    let action = bind::<C>(existing, stored, &mut def, key)?;
    let mut changed = file.clone();
    changed.upsert_endpoint(name, &def)?;
    let endpoint = usable::<C>(&changed, name)?;
    if let KeyAction::Store(key) = action {
        C::api_key(&endpoint, Some(key.to_owned())).map_err(EndpointsError::Invalid)?;
    }
    persist(&mut changed)?;
    if let Err(failed) = apply_key::<C>(state_dir, name, &action, stored) {
        roll_back(&mut changed, file.clone(), persist);
        return Err(failed);
    }
    *file = changed;
    rescreen_lent();
    let active = match C::ACTIVE.selection(state_dir) {
        Some(EndpointSelection::Own(active)) if active == name => true,
        current
            if (added && C::NEW_REPLACES_ACTIVE)
                || (current.is_none() && !C::NEW_REPLACES_ACTIVE) =>
        {
            persist_active::<C>(state_dir, Some(name))?;
            true
        }
        _ => false,
    };
    info!(class = C::CLASS, endpoint = %name, added, active, "saved a model endpoint");
    Ok(Saved {
        endpoint,
        added,
        active,
    })
}

fn remove_in<C: EndpointClass>(
    file: &mut ProvidersFile,
    persist: &mut impl FnMut(&mut ProvidersFile) -> Result<(), ProvidersFileError>,
    state_dir: &StateDir,
    name: &str,
) -> Result<Removed, EndpointsError> {
    let stored = C::load_key(state_dir, name)
        .map_err(credential::<C>)?
        .is_some();
    let mut changed = file.clone();
    let removed_table = changed.remove_endpoint::<C::Def>(name);
    if removed_table {
        persist(&mut changed)?;
    }
    if let Err(failed) = apply_key::<C>(state_dir, name, &KeyAction::Delete, stored) {
        if removed_table {
            roll_back(&mut changed, file.clone(), persist);
        }
        return Err(failed);
    }
    *file = changed;
    rescreen_lent();
    let deactivated = C::ACTIVE.read(state_dir).as_deref() == Some(name);
    if deactivated {
        persist_active::<C>(state_dir, None)?;
    }
    info!(class = C::CLASS, endpoint = %name, removed_table, deleted_key = stored, deactivated, "removed a model endpoint");
    Ok(Removed {
        removed: removed_table || stored,
        deactivated,
    })
}

/// Binds the key to `def`'s destination: keeps the `api_key` `def` writes
/// only while it is the one it had and its destination stays, so a key or
/// variable never follows the endpoint to another server, and says what
/// becomes of the saved key. The fallback of a preset applies at that
/// preset's own server unwritten. A changed destination with a key or
/// variable bound to the old one needs a new key, a reference, or
/// `Keyless`, which writes `api_key = ""`.
fn bind<'a, C: EndpointClass>(
    existing: Option<&C::Def>,
    stored: bool,
    def: &mut C::Def,
    key: KeyInput<'a>,
) -> Result<KeyAction<'a>, EndpointsError> {
    let destination = def.destination();
    let moved = existing.map_or(stored, |existing| {
        !existing.destination().same_as(&destination)
    });
    let bound = stored
        || existing.is_some_and(|existing| {
            existing.key_env().is_some()
                || existing
                    .api_key()
                    .is_some_and(|api_key| !api_key.is_disabled())
        });
    let written = def
        .api_key()
        .filter(|api_key| !moved && existing.and_then(EndpointTable::api_key) == Some(*api_key))
        .cloned();
    let action = match key {
        KeyInput::Given(_) | KeyInput::Reference(_) if def.signs_in() => {
            return Err(EndpointsError::Invalid(SIGNS_IN_MESSAGE.into()));
        }
        _ if def.signs_in() => KeyAction::Delete,
        KeyInput::Given(key) => KeyAction::Store(key),
        KeyInput::Reference(_) | KeyInput::Keyless => KeyAction::Delete,
        KeyInput::Keep if moved && bound => return Err(EndpointsError::KeyRequired),
        KeyInput::Keep => KeyAction::Keep,
    };
    def.set_api_key(match (&action, key) {
        _ if def.signs_in() => None,
        (_, KeyInput::Keyless) => Some(ApiKeySetting::Disabled),
        (_, KeyInput::Reference(reference)) => Some(ApiKeySetting::from(reference)),
        (KeyAction::Store(_), _) => written.filter(|api_key| !api_key.is_disabled()),
        _ => written,
    });
    Ok(action)
}

/// Saves or deletes the key. The generation moves first, so a revision
/// never outlives a key change, even one that half failed.
fn apply_key<C: EndpointClass>(
    state_dir: &StateDir,
    name: &str,
    action: &KeyAction<'_>,
    stored: bool,
) -> Result<(), EndpointsError> {
    let changes = match action {
        KeyAction::Keep => false,
        KeyAction::Store(_) => true,
        KeyAction::Delete => stored,
    };
    if !changes {
        return Ok(());
    }
    advance_key_generation(state_dir).map_err(credential::<C>)?;
    match action {
        KeyAction::Store(key) => C::save_key(state_dir, name, key),
        KeyAction::Delete => C::delete_key(state_dir, name).map(drop),
        KeyAction::Keep => Ok(()),
    }
    .map_err(credential::<C>)
}

/// Saves `previous` back over the edit in `changed` after its key change
/// failed. A rollback that fails too leaves the edit, and says so.
fn roll_back(
    changed: &mut ProvidersFile,
    previous: ProvidersFile,
    persist: &mut impl FnMut(&mut ProvidersFile) -> Result<(), ProvidersFileError>,
) {
    changed.restore(previous);
    if let Err(failure) = persist(changed) {
        error!(%failure, "a key change failed, and so did taking back the providers.toml edit before it");
    }
}

/// The endpoint `name` of the class that the managing hub lends now.
pub fn lent<C: EndpointClass>(name: &str) -> Option<Lent<C::Endpoint>> {
    lent_with_hub::<C>(name).map(|(_, lent)| lent)
}

/// [`lent`], with the hub that lends it.
fn lent_with_hub<C: EndpointClass>(name: &str) -> Option<(String, Lent<C::Endpoint>)> {
    let lent = lent_endpoints();
    let hub = lent.hub.clone();
    C::lent_of(lent)
        .into_iter()
        .find(|lent| C::name_of(&lent.endpoint) == name)
        .map(|lent| (hub, lent))
}

/// The hub and name of each endpoint of the class the managing hub lends
/// now.
pub fn lent_names<C: EndpointClass>() -> Vec<(String, String)> {
    let lent = lent_endpoints();
    let hub = lent.hub.clone();
    C::lent_of(lent)
        .iter()
        .map(|lent| (hub.clone(), C::name_of(&lent.endpoint).to_owned()))
        .collect()
}

/// The endpoint `name` the hub lends now, while it can be called: keyless,
/// or with its key leased. Otherwise none, so its class turns off.
pub fn lent_in_use<C: EndpointClass>(name: &str) -> Option<C::Endpoint> {
    let lent = lent::<C>(name)?;
    leased_key::<C>(&lent).is_ok().then_some(lent.endpoint)
}

/// The key `endpoint`, one the hub lends, sends: only what the hub leases
/// now for that very definition, never a key or variable of this
/// machine's. One the hub no longer lends as it is, or whose lease ended,
/// is refused, so nothing calls it without the hub's say and no key goes
/// to an address it was not lent for.
pub fn lent_api_key<C: EndpointClass>(
    endpoint: &C::Endpoint,
) -> Result<Option<ApiKey>, EndpointsError> {
    let name = C::name_of(endpoint);
    let lent = lent::<C>(name)
        .filter(|lent| lent.endpoint == *endpoint)
        .ok_or_else(|| lease_ended::<C>(name))?;
    leased_key::<C>(&lent)
}

/// Where an endpoint the hub lends came from: the hub, the tenure it lent
/// it in, and its origin, which stays with it when the hub renames it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lender {
    hub: String,
    tenure: String,
    origin: Option<String>,
}

/// Where the endpoint the managing hub lends as `name` comes from now.
pub fn lender<C: EndpointClass>(name: &str) -> Option<Lender> {
    let lent = lent_endpoints();
    let (hub, tenure) = (lent.hub.clone(), lent.tenure.clone());
    C::lent_of(lent)
        .into_iter()
        .find(|lent| C::name_of(&lent.endpoint) == name)
        .map(|lent| Lender {
            hub,
            tenure,
            origin: lent.origin,
        })
}

/// [`lent_api_key`] for `endpoint`, built from what `lender` lent: while the
/// same hub lends it in the same tenure, under its name or, once the hub
/// renamed it, the one name its origin goes by now, as it was built but
/// for that name. One lent with no origin keeps its name.
pub fn lent_api_key_from<C: EndpointClass>(
    lender: &Lender,
    endpoint: &C::Endpoint,
) -> Result<Option<ApiKey>, EndpointsError> {
    let name = C::name_of(endpoint);
    let lent = lent_endpoints();
    if lent.hub != lender.hub || lent.tenure != lender.tenure {
        return Err(lease_ended::<C>(name));
    }
    let mut same: Vec<Lent<C::Endpoint>> = C::lent_of(lent)
        .into_iter()
        .filter(|lent| match &lender.origin {
            Some(origin) => lent.origin.as_ref() == Some(origin),
            None => C::name_of(&lent.endpoint) == name,
        })
        .collect();
    let lent = same
        .pop()
        .filter(|lent| {
            same.is_empty() && lent.endpoint == C::named(endpoint, C::name_of(&lent.endpoint))
        })
        .ok_or_else(|| lease_ended::<C>(name))?;
    leased_key::<C>(&lent)
}

/// The key the hub leases for `lent`'s definition, none for a keyless one.
fn leased_key<C: EndpointClass>(
    lent: &Lent<C::Endpoint>,
) -> Result<Option<ApiKey>, EndpointsError> {
    if !lent.keyed {
        return Ok(None);
    }
    let name = C::name_of(&lent.endpoint);
    lent_key(C::MODEL_CLASS, name, &lent.definition)
        .map(|value| {
            Some(ApiKey {
                value,
                source: KeySource::Hub,
            })
        })
        .ok_or_else(|| lease_ended::<C>(name))
}

fn name_taken<C: EndpointClass>(name: &str) -> EndpointsError {
    EndpointsError::NameTaken {
        class: C::CLASS,
        name: name.to_owned(),
    }
}

fn lease_ended<C: EndpointClass>(name: &str) -> EndpointsError {
    EndpointsError::LeaseEnded {
        class: C::CLASS,
        name: name.to_owned(),
    }
}

/// `name`'s endpoint as a caller uses it: its references expanded from a
/// copy, the file keeping them as written.
fn usable<C: EndpointClass>(
    file: &ProvidersFile,
    name: &str,
) -> Result<C::Endpoint, EndpointsError> {
    let def = file
        .expanded::<C::Def>(name)?
        .ok_or_else(|| EndpointsError::Unknown {
            class: C::CLASS,
            name: name.to_owned(),
        })?;
    C::resolve(&def, name).map_err(EndpointsError::Invalid)
}

fn credential<C: EndpointClass>(source: StorageError) -> EndpointsError {
    EndpointsError::Credential {
        class: C::CLASS,
        source,
    }
}

/// Whether anyone knows what a model served at `url` costs, given what the catalog says a token of
/// it costs.
pub(crate) fn endpoint_price(cost: Option<f64>, url: &Url) -> Price {
    match cost {
        Some(cost) if cost > 0.0 => Price::Known,
        Some(_) => Price::Free,
        None if on_own_network(url) => Price::Free,
        None => Price::Unknown,
    }
}

/// Whether `url` leads to the user's own network, where nobody bills for a
/// model.
fn on_own_network(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            !name.contains('.')
                || OWN_NETWORK_SUFFIXES
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
        Some(Host::Ipv4(address)) => risky_ip(address.into()),
        Some(Host::Ipv6(address)) => risky_ip(address.into()),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::{env, fs, thread};

    use caudra_config::decisions::{COPILOT_PRESET, DECISION_PRESETS, DecisionPreset};
    use caudra_config::embeddings::{
        EMBEDDING_PRESETS, EMBEDDINGS_TABLE, EmbeddingPreset, EmbeddingProtocol,
    };
    use caudra_config::providers::ProvidersConfig;
    use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::decisions::serve;
    use crate::embeddings::resolve_active_embedding_endpoint;

    const CHILD_ENV: &str = "CAUDRA_TEST_NAMED_ENDPOINTS_CONFIG";
    /// What the child's test harness prints once it ran the one test it
    /// names, which a misspelt name would not.
    const RAN_ONE: &str = "1 passed";
    const STALE_REVISION: &str = "0000";
    const LENDING_UNREADABLE: &str = "the lending store is unreadable";
    const HUB: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const OTHER_HUB: &str = "node_7kq2m4n8p1r5t9v3x6z0b2c4d6";
    const OPENAI: &str = "openai";
    const TUNNEL: &str = "tunnel";
    const RENAMED: &str = "tunnel-renamed";
    const TUNNEL_BASE_URL: &str = "http://127.0.0.1:8080/v1";
    const MOVED_BASE_URL: &str = "http://127.0.0.1:9090/v1";
    const STORED_KEY: &str = "sk-stored-canary-31d9";
    const NEW_KEY: &str = "sk-new-embedding-key";
    const ENV_CANARY: &str = "sk-env-canary-77c1";
    const AUTH_DIR: &str = "auth";
    const STATUS_OK: u16 = 200;
    const LISTED: &str = r#"{"data": [
        {"id": "judge", "supported_endpoints": ["/v1/decisions"]},
        {"id": "vectors", "supported_endpoints": ["/v1/embeddings"], "embedding_dimensions": 1024}
    ]}"#;

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    fn tunnel(base_url: &str) -> EmbeddingEndpointDef {
        EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.into(),
            model: "embedder".into(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
    }

    /// Saves in memory, counting the saves `providers.toml` would take.
    fn saved(
        file: &mut ProvidersFile,
        dir: &StateDir,
        name: &str,
        def: EmbeddingEndpointDef,
        key: KeyInput<'_>,
    ) -> Result<Saved<EmbeddingEndpoint>, EndpointsError> {
        save_in::<EmbeddingEndpoints>(file, &mut |_| Ok(()), dir, name, def, key)
    }

    fn stored(dir: &StateDir, name: &str) -> Option<String> {
        EmbeddingEndpoints::load_key(dir, name).unwrap()
    }

    #[test]
    fn only_the_first_embedding_endpoint_becomes_active() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let first = saved(
            &mut file,
            &dir,
            OPENAI,
            EMBEDDING_PRESETS[0].def(),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        let second = saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Keep,
        )
        .unwrap();
        assert!(first.added && first.active);
        assert!(second.added && !second.active);
        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(&dir).as_deref(),
            Some(OPENAI)
        );
        assert_eq!(stored(&dir, OPENAI).as_deref(), Some(STORED_KEY));
    }

    #[test]
    fn a_new_decision_endpoint_becomes_active_and_a_rekeyed_one_keeps_the_choice() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let mut persist = |_: &mut ProvidersFile| Ok(());
        for preset in &DECISION_PRESETS[..2] {
            save_in::<DecisionEndpoints>(
                &mut file,
                &mut persist,
                &dir,
                preset.name,
                preset.def(),
                KeyInput::Keep,
            )
            .unwrap();
        }
        let rekeyed = save_in::<DecisionEndpoints>(
            &mut file,
            &mut persist,
            &dir,
            DECISION_PRESETS[0].name,
            DECISION_PRESETS[0].def(),
            KeyInput::Given(NEW_KEY),
        )
        .unwrap();
        assert!(!rekeyed.added && !rekeyed.active);
        assert_eq!(
            ACTIVE_DECISION_ENDPOINT.read(&dir).as_deref(),
            Some(DECISION_PRESETS[1].name)
        );
    }

    #[test]
    fn a_copilot_endpoint_saves_without_a_key_and_refuses_one() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let mut persist = |_: &mut ProvidersFile| Ok(());
        let def = DecisionPreset::find(COPILOT_PRESET).unwrap().def();
        let error = save_in::<DecisionEndpoints>(
            &mut file,
            &mut persist,
            &dir,
            COPILOT_PRESET,
            def.clone(),
            KeyInput::Given(NEW_KEY),
        )
        .unwrap_err();
        assert!(
            matches!(&error, EndpointsError::Invalid(message) if message == SIGNS_IN_MESSAGE),
            "{error}"
        );
        let saved = save_in::<DecisionEndpoints>(
            &mut file,
            &mut persist,
            &dir,
            COPILOT_PRESET,
            def,
            KeyInput::Keep,
        )
        .unwrap();
        assert!(saved.added && saved.active);
        assert_eq!(
            DecisionEndpoints::load_key(&dir, COPILOT_PRESET).unwrap(),
            None
        );
    }

    #[test]
    fn a_blank_key_keeps_the_stored_one_at_the_same_destination() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(&format!("{TUNNEL_BASE_URL}/")),
            KeyInput::typed(Some("  ")),
        )
        .unwrap();
        assert_eq!(stored(&dir, TUNNEL).as_deref(), Some(STORED_KEY));
    }

    #[test]
    fn a_changed_destination_with_a_blank_key_needs_a_key() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        let mut saves = 0;
        let error = save_in::<EmbeddingEndpoints>(
            &mut file,
            &mut |_| {
                saves += 1;
                Ok(())
            },
            &dir,
            TUNNEL,
            tunnel(MOVED_BASE_URL),
            KeyInput::Keep,
        )
        .unwrap_err();
        assert!(matches!(error, EndpointsError::KeyRequired), "{error}");
        assert_eq!(saves, 0);
        assert_eq!(
            file.endpoints::<EmbeddingEndpointDef>()[TUNNEL].base_url,
            TUNNEL_BASE_URL
        );
        assert_eq!(stored(&dir, TUNNEL).as_deref(), Some(STORED_KEY));
    }

    #[test]
    fn keyless_drops_the_stored_key_and_the_variable() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            OPENAI,
            EMBEDDING_PRESETS[0].def(),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        let generation = key_generation(&dir);
        saved(
            &mut file,
            &dir,
            OPENAI,
            tunnel(MOVED_BASE_URL),
            KeyInput::Keyless,
        )
        .unwrap();
        assert_eq!(stored(&dir, OPENAI), None);
        assert_eq!(
            file.endpoints::<EmbeddingEndpointDef>()[OPENAI].api_key,
            Some(ApiKeySetting::Disabled)
        );
        assert_ne!(key_generation(&dir), generation);
    }

    #[test_case(" {env:TUNNEL_KEY} ", "{env:TUNNEL_KEY}" ; "a_whole_reference")]
    #[test_case("sk-{file:~/tunnel.key}", "sk-{file:~/tunnel.key}" ; "a_partial_reference")]
    fn a_typed_reference_is_written_and_drops_the_stored_key(typed: &str, written: &str) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(MOVED_BASE_URL),
            KeyInput::typed(Some(typed)),
        )
        .unwrap();
        assert_eq!(stored(&dir, TUNNEL), None);
        assert_eq!(
            file.endpoints::<EmbeddingEndpointDef>()[TUNNEL].api_key,
            Some(ApiKeySetting::from(written))
        );
    }

    #[test_case(EMBEDDING_PRESETS[0].base_url, true ; "at_the_presets_server")]
    #[test_case(MOVED_BASE_URL, false ; "at_another_server")]
    fn a_preset_variable_applies_only_at_the_presets_server(base_url: &str, kept: bool) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let preset = EmbeddingPreset::find(OPENAI).unwrap();
        let def = EmbeddingEndpointDef {
            base_url: base_url.into(),
            ..preset.def()
        };
        saved(&mut file, &dir, TUNNEL, def, KeyInput::Keep).unwrap();
        let saved = &file.endpoints::<EmbeddingEndpointDef>()[TUNNEL];
        assert_eq!(saved.api_key, None);
        assert_eq!(
            saved.key_env(),
            kept.then_some(preset.fallback_env.unwrap())
        );
    }

    /// A directory where `name`'s key lock goes, so saving its key fails
    /// while reading it still works.
    fn break_keys(dir: &StateDir, name: &str) {
        let lock = dir
            .persistent_path()
            .join(AUTH_DIR)
            .join(EMBEDDINGS_TABLE)
            .join(format!("{name}.lock"));
        fs::create_dir_all(lock).unwrap();
    }

    #[test]
    fn a_failed_key_save_takes_the_table_back() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Keep,
        )
        .unwrap();
        let before = file.endpoints::<EmbeddingEndpointDef>().clone();
        break_keys(&dir, TUNNEL);
        let mut written = Vec::new();

        let error = save_in::<EmbeddingEndpoints>(
            &mut file,
            &mut |file| {
                written.push(file.endpoints::<EmbeddingEndpointDef>().clone());
                Ok(())
            },
            &dir,
            TUNNEL,
            tunnel(MOVED_BASE_URL),
            KeyInput::Given(NEW_KEY),
        )
        .unwrap_err();

        assert!(
            matches!(error, EndpointsError::Credential { .. }),
            "{error}"
        );
        assert_eq!(written.len(), 2);
        assert_eq!(written[0][TUNNEL].base_url, MOVED_BASE_URL);
        assert_eq!(written[1], before);
        assert_eq!(file.endpoints::<EmbeddingEndpointDef>(), &before);
    }

    #[test]
    fn a_refused_table_save_never_touches_the_key() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        let generation = key_generation(&dir);

        let error = save_in::<EmbeddingEndpoints>(
            &mut file,
            &mut |_| {
                Err(ProvidersFileError::File(
                    caudra_config::atomic_file::AtomicFileError::Conflict {
                        path: PROVIDERS_FILE.into(),
                    },
                ))
            },
            &dir,
            TUNNEL,
            tunnel(MOVED_BASE_URL),
            KeyInput::Given(NEW_KEY),
        )
        .unwrap_err();

        assert!(matches!(error, EndpointsError::Providers(_)), "{error}");
        assert_eq!(stored(&dir, TUNNEL).as_deref(), Some(STORED_KEY));
        assert_eq!(key_generation(&dir), generation);
    }

    #[test]
    fn an_invalid_endpoint_saves_nothing() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let error = saved(
            &mut file,
            &dir,
            OPENAI,
            tunnel("http://embeddings.example.test/v1"),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap_err();
        assert!(matches!(error, EndpointsError::Invalid(_)), "{error}");
        assert!(file.endpoints::<EmbeddingEndpointDef>().is_empty());
        assert_eq!(stored(&dir, OPENAI), None);
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.read(&dir), None);
    }

    #[test_case(OPENAI, true ; "removing_the_active_one")]
    #[test_case(TUNNEL, false ; "removing_another_one")]
    fn removing_clears_only_its_own_active_row(removed: &str, deactivated: bool) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            OPENAI,
            EMBEDDING_PRESETS[0].def(),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();
        let result =
            remove_in::<EmbeddingEndpoints>(&mut file, &mut |_| Ok(()), &dir, removed).unwrap();
        assert_eq!(
            result,
            Removed {
                removed: true,
                deactivated
            }
        );
        assert!(
            !file
                .endpoints::<EmbeddingEndpointDef>()
                .contains_key(removed)
        );
        assert_eq!(stored(&dir, removed), None);
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.read(&dir).is_some(), !deactivated);
    }

    #[test_case(MOVED_BASE_URL, KeyInput::Keep, Err(()) ; "moved_without_a_key")]
    #[test_case(MOVED_BASE_URL, KeyInput::Given(NEW_KEY), Ok(Some(NEW_KEY)) ; "moved_with_a_key")]
    #[test_case(MOVED_BASE_URL, KeyInput::Keyless, Ok(None) ; "moved_keyless")]
    #[test_case(TUNNEL_BASE_URL, KeyInput::Keep, Ok(Some(STORED_KEY)) ; "staying")]
    fn a_draft_test_sends_the_saved_key_only_where_it_was_saved_for(
        base_url: &str,
        key: KeyInput<'_>,
        expected: Result<Option<&str>, ()>,
    ) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();

        let probe = draft_probe::<EmbeddingEndpoints>(&file, &dir, TUNNEL, tunnel(base_url), key);

        match (probe, expected) {
            (Ok((endpoint, sent)), Ok(expected)) => {
                assert_eq!(sent.as_deref(), expected);
                assert_eq!(endpoint.base_url.as_str().trim_end_matches('/'), base_url);
            }
            (Err(EndpointsError::KeyRequired), Err(())) => {}
            (probe, _) => panic!("{:?}", probe.map(|(_, sent)| sent.is_some())),
        }
    }

    /// Runs `body` in a child of this test binary that runs only the test
    /// calling it, named by the test harness's thread, with a config and
    /// state directory no other test shares, as it writes `providers.toml`.
    fn in_own_config(body: impl FnOnce(&StateDir)) {
        let Some(root) = env::var_os(CHILD_ENV) else {
            let root = TempDir::new().unwrap();
            let test = thread::current().name().unwrap().to_owned();
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture"])
                .env(CHILD_ENV, root.path())
                .env("HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path().join("config"))
                .env_remove("CAUDRA_NAMESPACE")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(RAN_ONE),
                "{output:?}"
            );
            return;
        };
        body(&StateDir::from_path(PathBuf::from(root).join("state")));
    }

    fn save_endpoint(dir: &StateDir, name: &str, def: EmbeddingEndpointDef, key: KeyInput<'_>) {
        save::<EmbeddingEndpoints>(dir, None, Locking::BestEffort, name, def, key).unwrap();
    }

    fn renamed(
        dir: &StateDir,
        expected: Option<&str>,
        from: &str,
        to: &str,
    ) -> Result<Committed<Renamed>, EndpointsError> {
        rename::<EmbeddingEndpoints>(dir, expected, Locking::BestEffort, from, to)
    }

    fn names() -> Vec<String> {
        ProvidersFile::load()
            .unwrap()
            .endpoints::<EmbeddingEndpointDef>()
            .keys()
            .cloned()
            .collect()
    }

    fn pending() -> PendingEndpointRename {
        PendingEndpointRename {
            class: EmbeddingEndpoints::CLASS.to_owned(),
            from: TUNNEL.to_owned(),
            to: RENAMED.to_owned(),
        }
    }

    /// The tunnel endpoint renamed, its key and active row with it, and no
    /// record of the rename left.
    fn assert_renamed(dir: &StateDir, active: bool) {
        assert_eq!(names(), [OPENAI, RENAMED]);
        assert_eq!(stored(dir, RENAMED).as_deref(), Some(STORED_KEY));
        assert_eq!(stored(dir, TUNNEL), None);
        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(dir).as_deref(),
            Some(if active { RENAMED } else { OPENAI })
        );
        assert_eq!(pending_endpoint_rename(dir).unwrap(), None);
    }

    /// The tunnel endpoint, keyed and in use or not, beside a keyed OpenAI
    /// one.
    fn two_endpoints(dir: &StateDir, tunnel_active: bool) {
        let first = if tunnel_active { TUNNEL } else { OPENAI };
        for name in [first, if tunnel_active { OPENAI } else { TUNNEL }] {
            let def = if name == TUNNEL {
                tunnel(TUNNEL_BASE_URL)
            } else {
                EMBEDDING_PRESETS[0].def()
            };
            save_endpoint(dir, name, def, KeyInput::Given(STORED_KEY));
        }
    }

    #[test_case(true ; "the_one_in_use")]
    #[test_case(false ; "another_one")]
    fn a_rename_moves_the_table_its_key_and_the_active_row(active: bool) {
        in_own_config(|dir| {
            two_endpoints(dir, active);
            let before = snapshot(dir).unwrap().revision;

            let committed = renamed(dir, Some(&before), TUNNEL, RENAMED).unwrap();

            assert_eq!(committed.value, Renamed { active });
            assert_ne!(committed.revision, before);
            assert_eq!(snapshot(dir).unwrap().revision, committed.revision);
            assert_renamed(dir, active);
        });
    }

    #[test_case(TUNNEL, OPENAI, |error| matches!(error, EndpointsError::Exists { .. }) ; "onto_another")]
    #[test_case(TUNNEL, TUNNEL, |error| matches!(error, EndpointsError::Exists { .. }) ; "onto_itself")]
    #[test_case(TUNNEL, "Not A Name", |error| matches!(error, EndpointsError::Invalid(_)) ; "onto_an_invalid_name")]
    #[test_case(RENAMED, TUNNEL, |error| matches!(error, EndpointsError::Unknown { .. }) ; "of_an_unknown_one")]
    fn a_refused_rename_changes_nothing(
        from: &str,
        to: &str,
        refused: fn(&EndpointsError) -> bool,
    ) {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let before = snapshot(dir).unwrap().revision;

            let error = renamed(dir, Some(&before), from, to).unwrap_err();

            assert!(refused(&error), "{error}");
            assert_eq!(snapshot(dir).unwrap().revision, before);
            assert_eq!(names(), [OPENAI, TUNNEL]);
            assert_eq!(stored(dir, TUNNEL).as_deref(), Some(STORED_KEY));
            assert_eq!(pending_endpoint_rename(dir).unwrap(), None);
        });
    }

    #[test]
    fn a_rename_at_a_stale_revision_changes_nothing() {
        in_own_config(|dir| {
            two_endpoints(dir, true);

            let error = renamed(dir, Some(STALE_REVISION), TUNNEL, RENAMED).unwrap_err();

            assert!(matches!(error, EndpointsError::Stale), "{error}");
            assert_eq!(names(), [OPENAI, TUNNEL]);
        });
    }

    /// The steps a crash stopped a rename after: none but the record, the
    /// key saved under the new name, the table moved, the active row moved.
    #[test_case(0 ; "after_the_record")]
    #[test_case(1 ; "after_the_key")]
    #[test_case(2 ; "after_the_table")]
    #[test_case(3 ; "after_the_active_row")]
    fn a_rename_a_crash_stopped_finishes_before_the_endpoint_in_use_is_read(steps: usize) {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            stop_rename(dir, steps);

            finish_stopped_rename(dir);

            assert_renamed(dir, true);
        });
    }

    /// Runs the first `steps` steps of renaming the tunnel endpoint after
    /// its record.
    fn stop_rename(dir: &StateDir, steps: usize) {
        begin_endpoint_rename(dir, &pending()).unwrap();
        if steps > 0 {
            EmbeddingEndpoints::copy_key(dir, TUNNEL, RENAMED).unwrap();
        }
        if steps > 1 {
            let mut file = ProvidersFile::load().unwrap();
            file.rename_endpoint::<EmbeddingEndpointDef>(TUNNEL, RENAMED)
                .unwrap();
            file.save().unwrap();
        }
        if steps > 2 {
            ACTIVE_EMBEDDING_ENDPOINT
                .persist(dir, Some(RENAMED))
                .unwrap();
        }
    }

    #[test]
    fn the_same_rename_again_finishes_one_that_stopped_at_any_revision() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            stop_rename(dir, 2);

            let committed = renamed(dir, Some(STALE_REVISION), TUNNEL, RENAMED).unwrap();

            assert_eq!(committed.value, Renamed { active: true });
            assert_renamed(dir, true);
        });
    }

    #[test]
    fn a_failed_key_save_takes_the_rename_back() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            break_keys(dir, RENAMED);

            let error = renamed(dir, None, TUNNEL, RENAMED).unwrap_err();

            assert!(
                matches!(error, EndpointsError::Credential { .. }),
                "{error}"
            );
            assert_eq!(names(), [OPENAI, TUNNEL]);
            assert_eq!(stored(dir, TUNNEL).as_deref(), Some(STORED_KEY));
            assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.read(dir).as_deref(), Some(TUNNEL));
            assert_eq!(pending_endpoint_rename(dir).unwrap(), None);
        });
    }

    /// One call's spend filed under the embedding endpoint `name`.
    fn book(dir: &StateDir, name: &str) {
        UsageLedger::open(dir)
            .unwrap()
            .record(&TurnUsage {
                provider: EmbeddingEndpoints::USAGE_CLASS.usage_provider(name),
                provider_account: String::new(),
                model: OPENAI.into(),
                cwd: String::new(),
                purpose: LedgerPurpose::App,
                input: 1,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost: None,
                subscription: false,
            })
            .unwrap();
    }

    /// The endpoint names the ledger files spend under.
    fn booked(dir: &StateDir) -> Vec<String> {
        UsageLedger::open(dir)
            .unwrap()
            .buckets(None)
            .unwrap()
            .into_iter()
            .map(|bucket| bucket.provider)
            .collect()
    }

    fn filed(name: &str) -> Vec<String> {
        vec![EmbeddingEndpoints::USAGE_CLASS.usage_provider(name)]
    }

    #[test]
    fn a_rename_moves_the_spend_filed_under_the_old_name() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            book(dir, TUNNEL);

            renamed(dir, None, TUNNEL, RENAMED).unwrap();

            assert_eq!(booked(dir), filed(RENAMED));
        });
    }

    #[test_case(None, RENAMED ; "of_the_hubs_endpoint")]
    #[test_case(Some(TUNNEL), TUNNEL ; "of_an_own_endpoint_by_the_old_name")]
    #[test_case(Some(RENAMED), TUNNEL ; "onto_an_own_endpoint_by_the_new_name")]
    fn a_hubs_rename_moves_only_the_spend_of_its_endpoint(own: Option<&str>, filed_under: &str) {
        in_own_config(|dir| {
            if let Some(name) = own {
                save_endpoint(dir, name, tunnel(TUNNEL_BASE_URL), KeyInput::Keyless);
            }
            book(dir, TUNNEL);

            follow_hub_endpoint_rename::<EmbeddingEndpoints>(dir, HUB, TUNNEL, RENAMED).unwrap();

            assert_eq!(booked(dir), filed(filed_under));
        });
    }

    #[test]
    fn a_key_left_under_the_new_name_never_joins_a_keyless_endpoint() {
        in_own_config(|dir| {
            save_endpoint(dir, TUNNEL, tunnel(TUNNEL_BASE_URL), KeyInput::Keyless);
            EmbeddingEndpoints::save_key(dir, RENAMED, NEW_KEY).unwrap();

            renamed(dir, None, TUNNEL, RENAMED).unwrap();

            assert_eq!(stored(dir, RENAMED), None);
        });
    }

    /// A hub on this machine that hears each rename it is told to follow,
    /// and fails to follow while `failing` holds.
    #[derive(Default)]
    struct Lending {
        failing: AtomicBool,
        releasing_fails: AtomicBool,
        heard: Mutex<Vec<(ModelClass, String, String)>>,
        released: Mutex<Vec<(ModelClass, String)>>,
    }

    impl Lending {
        fn heard(&self) -> Vec<(ModelClass, String, String)> {
            self.heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn released(&self) -> Vec<(ModelClass, String)> {
            self.released
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl EndpointLending for Lending {
        fn release_endpoint(
            &self,
            _: &StateDir,
            class: ModelClass,
            name: &str,
        ) -> Result<(), Box<dyn Error + Send + Sync>> {
            if self.releasing_fails.load(Ordering::SeqCst) {
                return Err(LENDING_UNREADABLE.into());
            }
            self.released
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((class, name.to_owned()));
            Ok(())
        }

        fn follow_endpoint(
            &self,
            _: &StateDir,
            class: ModelClass,
            from: &str,
            to: &str,
        ) -> Result<(), Box<dyn Error + Send + Sync>> {
            self.heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((class, from.to_owned(), to.to_owned()));
            if self.failing.load(Ordering::SeqCst) {
                return Err(LENDING_UNREADABLE.into());
            }
            Ok(())
        }
    }

    fn followed() -> (ModelClass, String, String) {
        (
            EmbeddingEndpoints::MODEL_CLASS,
            TUNNEL.to_owned(),
            RENAMED.to_owned(),
        )
    }

    #[test]
    fn a_rename_on_a_hub_moves_what_it_lends_nodes() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let lending = Arc::new(Lending::default());
            install_endpoint_lending(Arc::clone(&lending) as Arc<dyn EndpointLending>);

            renamed(dir, None, TUNNEL, RENAMED).unwrap();

            assert_renamed(dir, true);
            assert_eq!(lending.heard(), [followed()]);
            assert_eq!(
                lending.released(),
                [(EmbeddingEndpoints::MODEL_CLASS, RENAMED.to_owned())]
            );
        });
    }

    /// A hub that could not drop what nodes still hold of an endpoint it
    /// removed under the new name refuses the rename before anything moves.
    #[test]
    fn a_rename_the_hub_could_not_clear_the_new_name_for_changes_nothing() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let lending = Arc::new(Lending {
                releasing_fails: AtomicBool::new(true),
                ..Lending::default()
            });
            install_endpoint_lending(Arc::clone(&lending) as Arc<dyn EndpointLending>);
            let before = snapshot(dir).unwrap().revision;

            let error = renamed(dir, None, TUNNEL, RENAMED).unwrap_err();

            assert!(matches!(error, EndpointsError::Lending(_)), "{error}");
            assert_eq!(snapshot(dir).unwrap().revision, before);
            assert_eq!(names(), [OPENAI, TUNNEL]);
            assert_eq!(pending_endpoint_rename(dir).unwrap(), None);
            assert!(lending.heard().is_empty());
        });
    }

    #[test]
    fn removing_an_endpoint_on_a_hub_drops_what_it_lends_of_it() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let lending = Arc::new(Lending::default());
            install_endpoint_lending(Arc::clone(&lending) as Arc<dyn EndpointLending>);

            remove::<EmbeddingEndpoints>(dir, None, Locking::BestEffort, TUNNEL).unwrap();

            assert_eq!(
                lending.released(),
                [(EmbeddingEndpoints::MODEL_CLASS, TUNNEL.to_owned())]
            );
        });
    }

    /// A hub that could not move what it lends leaves the rename on
    /// record, the old key kept, and the same rename again moves it.
    #[test]
    fn a_rename_the_hub_could_not_follow_finishes_when_sent_again() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let lending = Arc::new(Lending {
                failing: AtomicBool::new(true),
                ..Lending::default()
            });
            install_endpoint_lending(Arc::clone(&lending) as Arc<dyn EndpointLending>);

            let error = renamed(dir, None, TUNNEL, RENAMED).unwrap_err();
            let stopped = (
                names(),
                stored(dir, TUNNEL),
                pending_endpoint_rename(dir).unwrap(),
            );
            lending.failing.store(false, Ordering::SeqCst);
            renamed(dir, Some(STALE_REVISION), TUNNEL, RENAMED).unwrap();

            assert!(
                matches!(&error, EndpointsError::PartlyRenamed { source, .. } if matches!(**source, EndpointsError::Lending(_))),
                "{error}"
            );
            assert_eq!(
                stopped,
                (
                    vec![OPENAI.to_owned(), RENAMED.to_owned()],
                    Some(STORED_KEY.to_owned()),
                    Some(pending())
                )
            );
            assert_renamed(dir, true);
            assert_eq!(lending.heard(), [followed(), followed()]);
        });
    }

    /// An edit waits for a rename that stopped once its table moved: it is
    /// refused while the rename cannot finish, so a fresh endpoint under
    /// the old name never meets the record, and goes through once it can.
    #[test]
    fn an_edit_after_a_rename_that_could_not_finish_waits_for_it() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            let lending = Arc::new(Lending {
                failing: AtomicBool::new(true),
                ..Lending::default()
            });
            install_endpoint_lending(Arc::clone(&lending) as Arc<dyn EndpointLending>);
            renamed(dir, None, TUNNEL, RENAMED).unwrap_err();
            let fresh = || {
                save::<EmbeddingEndpoints>(
                    dir,
                    None,
                    Locking::BestEffort,
                    TUNNEL,
                    tunnel(MOVED_BASE_URL),
                    KeyInput::Keyless,
                )
            };

            let refused = fresh().unwrap_err();
            let stopped = (names(), pending_endpoint_rename(dir).unwrap());
            lending.failing.store(false, Ordering::SeqCst);
            fresh().unwrap();

            assert!(
                matches!(&refused, EndpointsError::PartlyRenamed { source, .. } if matches!(**source, EndpointsError::Lending(_))),
                "{refused}"
            );
            assert_eq!(
                stopped,
                (vec![OPENAI.to_owned(), RENAMED.to_owned()], Some(pending()))
            );
            assert_eq!(names(), [OPENAI, TUNNEL, RENAMED]);
            assert_eq!(pending_endpoint_rename(dir).unwrap(), None);
            assert_eq!(lending.heard(), [followed(), followed(), followed()]);
        });
    }

    /// A process that reads the endpoint in use while another still
    /// renames it, past the table but before the choice of it, uses it
    /// under its new name rather than none.
    #[test]
    fn the_endpoint_in_use_resolves_under_its_new_name_mid_rename() {
        in_own_config(|dir| {
            two_endpoints(dir, true);
            stop_rename(dir, 2);
            let _renaming = lock_endpoints(dir).unwrap();

            let endpoint = resolve_active_embedding_endpoint(dir, ProvidersConfig::load).unwrap();

            assert_eq!(
                endpoint.map(|endpoint| endpoint.name).as_deref(),
                Some(RENAMED)
            );
            assert_eq!(pending_endpoint_rename(dir).unwrap(), Some(pending()));
        });
    }

    #[test_case(Some(EndpointSelection::Hub { hub: HUB.into(), name: TUNNEL.into() }), Some(EndpointSelection::Hub { hub: HUB.into(), name: RENAMED.into() }) ; "the_hubs_in_use")]
    #[test_case(Some(EndpointSelection::Hub { hub: OTHER_HUB.into(), name: TUNNEL.into() }), Some(EndpointSelection::Hub { hub: OTHER_HUB.into(), name: TUNNEL.into() }) ; "another_hubs")]
    #[test_case(Some(EndpointSelection::Own(TUNNEL.into())), Some(EndpointSelection::Own(TUNNEL.into())) ; "the_nodes_own")]
    #[test_case(None, None ; "none_in_use")]
    fn a_hubs_rename_moves_only_the_choice_of_its_endpoint(
        chosen: Option<EndpointSelection>,
        expected: Option<EndpointSelection>,
    ) {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist_selection(&dir, chosen.as_ref())
            .unwrap();

        let moved =
            follow_hub_endpoint_rename::<EmbeddingEndpoints>(&dir, HUB, TUNNEL, RENAMED).unwrap();
        let again =
            follow_hub_endpoint_rename::<EmbeddingEndpoints>(&dir, HUB, TUNNEL, RENAMED).unwrap();

        assert_eq!(moved, chosen != expected);
        assert!(!again);
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.selection(&dir), expected);
    }

    #[test_case(Some(EndpointSelection::Hub { hub: HUB.into(), name: TUNNEL.into() }), None ; "the_hubs_in_use")]
    #[test_case(Some(EndpointSelection::Hub { hub: OTHER_HUB.into(), name: TUNNEL.into() }), Some(EndpointSelection::Hub { hub: OTHER_HUB.into(), name: TUNNEL.into() }) ; "another_hubs")]
    #[test_case(Some(EndpointSelection::Own(TUNNEL.into())), Some(EndpointSelection::Own(TUNNEL.into())) ; "the_nodes_own")]
    fn a_dropped_hub_choice_leaves_every_other_choice(
        chosen: Option<EndpointSelection>,
        expected: Option<EndpointSelection>,
    ) {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist_selection(&dir, chosen.as_ref())
            .unwrap();

        let dropped = drop_hub_endpoint_choice::<EmbeddingEndpoints>(&dir, HUB, TUNNEL).unwrap();

        assert_eq!(dropped, chosen != expected);
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.selection(&dir), expected);
    }

    fn listed(id: &str, widths: &[u32]) -> ListedModel {
        ListedModel {
            id: id.into(),
            suggested: true,
            widths: widths.into(),
        }
    }

    #[test]
    fn a_saved_endpoint_lists_its_servers_models_with_its_own_key() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let (base_url, requests) = serve(STATUS_OK, LISTED);
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(&base_url),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();

        let models = available_models::<EmbeddingEndpoints>(&file, &dir, TUNNEL, None).unwrap();

        assert_eq!(models.unwrap(), [listed("vectors", &[1024])]);
        assert!(requests.recv().unwrap().contains(STORED_KEY));
    }

    #[test]
    fn a_draft_lists_its_servers_models_before_one_is_chosen() {
        let (_tmp, dir) = state_dir();
        let file = ProvidersFile::default();
        let (base_url, requests) = serve(STATUS_OK, LISTED);
        let draft = DecisionEndpointDef {
            protocol: DecisionProtocol::OpenAI,
            base_url,
            model: None,
            api_key: None,
            allow_http: None,
            images: None,
            usage_provider: None,
        };

        let models = available_models::<DecisionEndpoints>(
            &file,
            &dir,
            TUNNEL,
            Some((draft, KeyInput::Given(NEW_KEY))),
        )
        .unwrap();

        assert_eq!(models.unwrap(), [listed("judge", &[])]);
        assert!(requests.recv().unwrap().contains(NEW_KEY));
    }

    #[test]
    fn a_draft_at_another_server_never_lists_with_the_saved_key() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(
            &mut file,
            &dir,
            TUNNEL,
            tunnel(TUNNEL_BASE_URL),
            KeyInput::Given(STORED_KEY),
        )
        .unwrap();

        let refused = available_models::<EmbeddingEndpoints>(
            &file,
            &dir,
            TUNNEL,
            Some((tunnel(MOVED_BASE_URL), KeyInput::Keep)),
        );

        assert!(matches!(refused, Err(EndpointsError::KeyRequired)));
    }

    #[test_case(&[256, 1024], Some(256) ; "a_width_the_model_takes_stays")]
    #[test_case(&[], Some(256) ; "a_width_stays_when_the_model_reports_none")]
    #[test_case(&[1024], None ; "a_width_the_model_lacks_goes")]
    fn choosing_a_model_changes_only_the_model(widths: &[u32], dimensions: Option<u32>) {
        in_own_config(|dir| {
            let def = EmbeddingEndpointDef {
                dimensions: Some(256),
                ..tunnel(TUNNEL_BASE_URL)
            };
            save_endpoint(dir, TUNNEL, def.clone(), KeyInput::Given(STORED_KEY));

            set_model::<EmbeddingEndpoints>(
                dir,
                Locking::BestEffort,
                TUNNEL,
                &listed("vectors", widths),
            )
            .unwrap();

            let file = ProvidersFile::load().unwrap();
            assert_eq!(
                file.endpoints::<EmbeddingEndpointDef>().get(TUNNEL),
                Some(&EmbeddingEndpointDef {
                    model: "vectors".into(),
                    dimensions,
                    ..def
                })
            );
            assert_eq!(stored(dir, TUNNEL).as_deref(), Some(STORED_KEY));
        });
    }

    #[test]
    fn a_draft_at_another_server_never_takes_a_presets_variable() {
        const VARIABLE: &str = "TEST_CAUDRA_NAMED_ENDPOINTS_PRESET_KEY";
        let (_tmp, dir) = state_dir();
        let file = ProvidersFile::default();
        let draft = EmbeddingEndpointDef {
            api_key: Some(ApiKeySetting::env(VARIABLE)),
            ..tunnel(MOVED_BASE_URL)
        };
        unsafe { env::set_var(VARIABLE, ENV_CANARY) };

        let probe = draft_probe::<EmbeddingEndpoints>(&file, &dir, TUNNEL, draft, KeyInput::Keep);
        unsafe { env::remove_var(VARIABLE) };

        assert_eq!(probe.unwrap().1, None);
    }
}
