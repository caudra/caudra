//! What the decision and embedding endpoints of `providers.toml` share:
//! the one place their tables, keys and active rows change, the revision a
//! remote editor names them at, and the rule that a key goes only to the
//! destination it was saved for. The command line, the terminal UI and the
//! manage API all edit through here.

use std::fmt::Write;
use std::fs::File;

use caudra_config::atomic_file::Locking;
use caudra_config::decisions::{DecisionEndpoint, DecisionEndpointDef, DecisionProtocol};
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingEndpointDef};
use caudra_config::named_endpoint::{ApiKey, KeySource, ModelClass};
use caudra_config::providers::{EndpointTable, PROVIDERS_FILE, ProvidersFile, ProvidersFileError};
use caudra_providers::copilot_decisions::decision_sign_in;
use caudra_providers::provider_accounts::CredentialSource;
use caudra_providers::provider_accounts::hub::{
    Lent, LentEndpoints, lent_endpoints, lent_key, rescreen_lent,
};
use caudra_storage::active_endpoint::{
    ActiveEndpoint, EndpointSelection, advance_key_generation, key_generation, lock_endpoints,
};
use caudra_storage::auth::{
    delete_decision_credentials, delete_embedding_credentials, load_decision_credentials,
    load_embedding_credentials, save_decision_credentials, save_embedding_credentials,
};
use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::private_file::FileRevision;
use caudra_storage::{StateDir, StorageError};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::{error, info, warn};

const SEPARATOR: &[u8] = &[0];
const SIGNS_IN_MESSAGE: &str = "a GitHub Copilot endpoint takes no key: it sends your Copilot sign-in (caudra auth login copilot)";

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

    fn resolve(def: &Self::Def, name: &str) -> Result<Self::Endpoint, String>;

    /// `stored`, else the value of the endpoint's `api_key_env`.
    fn api_key(endpoint: &Self::Endpoint, stored: Option<String>)
    -> Result<Option<ApiKey>, String>;

    fn load_key(dir: &StateDir, name: &str) -> Result<Option<String>, StorageError>;

    fn save_key(dir: &StateDir, name: &str, key: &str) -> Result<(), StorageError>;

    fn delete_key(dir: &StateDir, name: &str) -> Result<bool, StorageError>;

    /// The endpoints of the class among those the hub lends.
    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>>;

    fn name_of(endpoint: &Self::Endpoint) -> &str;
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

    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>> {
        lent.decisions
    }

    fn name_of(endpoint: &Self::Endpoint) -> &str {
        &endpoint.name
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

    fn lent_of(lent: LentEndpoints) -> Vec<Lent<Self::Endpoint>> {
        lent.embeddings
    }

    fn name_of(endpoint: &Self::Endpoint) -> &str {
        &endpoint.name
    }
}

/// What an edit or a draft test does with the endpoint's key.
#[derive(Clone, Copy)]
pub enum KeyInput<'a> {
    /// Keeps the saved key, which only goes to the destination it was saved
    /// for.
    Keep,
    Given(&'a str),
    /// Drops the saved key and the variable, for a server that takes none.
    Keyless,
}

impl<'a> KeyInput<'a> {
    /// A key as a form gives it: blank keeps the saved one.
    pub fn typed(key: Option<&'a str>) -> Self {
        key.map(str::trim)
            .filter(|key| !key.is_empty())
            .map_or(Self::Keep, Self::Given)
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
    let file = ProvidersFile::load()?;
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
        remove_in::<C>(file, &mut persist, state_dir, name)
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
        KeyAction::Delete if !draft.signs_in() => None,
        KeyAction::Delete | KeyAction::Keep => C::api_key(&endpoint, stored)
            .map_err(EndpointsError::Invalid)?
            .map(|key| key.value),
    };
    Ok((endpoint, key))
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
/// still at `expected`.
fn edit<T>(
    state_dir: &StateDir,
    expected: Option<&str>,
    locking: Locking,
    change: impl FnOnce(&mut ProvidersFile) -> Result<T, EndpointsError>,
) -> Result<Committed<T>, EndpointsError> {
    let _locked = lock(state_dir, locking)?;
    let mut file = ProvidersFile::load()?;
    if expected.is_some_and(|expected| Rows::read(state_dir).revision(&file) != expected) {
        return Err(EndpointsError::Stale);
    }
    let value = change(&mut file)?;
    Ok(Committed {
        revision: Rows::read(state_dir).revision(&file),
        value,
    })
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

/// Binds the key to `def`'s destination: sets the variable `def` may use,
/// which is the one it had while its destination stays, or a preset's at
/// that preset's own server, and says what becomes of the saved key. A
/// changed destination with a key or variable bound to the old one needs a
/// new key or `Keyless`.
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
    let bound = existing.is_some_and(|existing| existing.api_key_env().is_some()) || stored;
    let variable = def
        .api_key_env()
        .filter(|variable| {
            (!moved && existing.and_then(EndpointTable::api_key_env) == Some(*variable))
                || C::Def::preset_keys().any(|(preset, preset_variable)| {
                    preset_variable == *variable && preset.same_as(&destination)
                })
        })
        .map(str::to_owned);
    let action = match key {
        KeyInput::Given(_) if def.signs_in() => {
            return Err(EndpointsError::Invalid(SIGNS_IN_MESSAGE.into()));
        }
        _ if def.signs_in() => KeyAction::Delete,
        KeyInput::Given(key) => KeyAction::Store(key),
        KeyInput::Keyless => KeyAction::Delete,
        KeyInput::Keep if moved && bound => return Err(EndpointsError::KeyRequired),
        KeyInput::Keep => KeyAction::Keep,
    };
    def.set_api_key_env(match action {
        KeyAction::Delete => None,
        KeyAction::Keep | KeyAction::Store(_) => variable,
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

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use caudra_config::decisions::{COPILOT_PRESET, DECISION_PRESETS, DecisionPreset};
    use caudra_config::embeddings::{
        EMBEDDING_PRESETS, EMBEDDINGS_TABLE, EmbeddingPreset, EmbeddingProtocol,
    };
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const OPENAI: &str = "openai";
    const TUNNEL: &str = "tunnel";
    const TUNNEL_BASE_URL: &str = "http://127.0.0.1:8080/v1";
    const MOVED_BASE_URL: &str = "http://127.0.0.1:9090/v1";
    const STORED_KEY: &str = "sk-stored-canary-31d9";
    const NEW_KEY: &str = "sk-new-embedding-key";
    const ENV_CANARY: &str = "sk-env-canary-77c1";
    const AUTH_DIR: &str = "auth";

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
            api_key_env: None,
            allow_http: None,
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
            file.endpoints::<EmbeddingEndpointDef>()[OPENAI].api_key_env,
            None
        );
        assert_ne!(key_generation(&dir), generation);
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
        assert_eq!(
            file.endpoints::<EmbeddingEndpointDef>()[TUNNEL]
                .api_key_env
                .as_deref(),
            kept.then_some(preset.api_key_env.unwrap())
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

    #[test]
    fn a_draft_at_another_server_never_takes_a_presets_variable() {
        const VARIABLE: &str = "TEST_CAUDRA_NAMED_ENDPOINTS_PRESET_KEY";
        let (_tmp, dir) = state_dir();
        let file = ProvidersFile::default();
        let draft = EmbeddingEndpointDef {
            api_key_env: Some(VARIABLE.into()),
            ..tunnel(MOVED_BASE_URL)
        };
        unsafe { env::set_var(VARIABLE, ENV_CANARY) };

        let probe = draft_probe::<EmbeddingEndpoints>(&file, &dir, TUNNEL, draft, KeyInput::Keep);
        unsafe { env::remove_var(VARIABLE) };

        assert_eq!(probe.unwrap().1, None);
    }
}
