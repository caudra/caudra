//! The embedding endpoints in `providers.toml` and the one made active, read
//! from the `embeddings.active` state row.

use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingEndpointDef, EmbeddingEndpointError};
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::{
    PROVIDERS_FILE, ProvidersConfig, ProvidersFile, ProvidersFileError,
};
use caudra_providers::embeddings::{EmbeddingClient, EmbeddingError, EmbeddingProbe, TEST_TIMEOUT};
use caudra_storage::auth::{
    delete_embedding_credentials, load_embedding_credentials, save_embedding_credentials,
};
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::{StateDir, StorageError};
use thiserror::Error;
use tracing::{info, warn};

#[derive(Debug, Error)]
pub enum EmbeddingsError {
    #[error(transparent)]
    Endpoint(#[from] EmbeddingEndpointError),
    #[error("embedding endpoint credential: {0}")]
    Credential(#[from] StorageError),
    #[error(transparent)]
    Providers(#[from] ProvidersFileError),
    #[error("persist the active embedding endpoint: {0}")]
    ActiveRow(#[source] StorageError),
    #[error(
        "no embedding endpoint named `{0}` in {PROVIDERS_FILE}; run: caudra auth login --embedding"
    )]
    UnknownEndpoint(String),
    #[error(transparent)]
    Test(#[from] EmbeddingError),
}

/// What [`save_embedding_endpoint`] did, for the caller to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedEmbeddingEndpoint {
    pub endpoint: EmbeddingEndpoint,
    pub added: bool,
    pub active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovedEmbeddingEndpoint {
    pub removed: bool,
    /// It was the active endpoint, so none is active now.
    pub deactivated: bool,
}

/// `name`'s endpoint from `providers.toml`, or `None` when it has no table.
/// A table that does not validate is an error, so a typo never reads as off.
pub fn resolve_embedding_endpoint(
    providers: &ProvidersConfig,
    name: &str,
) -> Result<Option<EmbeddingEndpoint>, EmbeddingsError> {
    Ok(providers
        .embeddings
        .get(name)
        .map(|def| def.resolve(name))
        .transpose()?)
}

/// `name`'s endpoint, or why it cannot be used: it has no table, or its
/// table does not resolve.
pub fn named_embedding_endpoint(
    providers: &ProvidersConfig,
    name: &str,
) -> Result<EmbeddingEndpoint, EmbeddingsError> {
    resolve_embedding_endpoint(providers, name)?
        .ok_or_else(|| EmbeddingsError::UnknownEndpoint(name.into()))
}

/// The active endpoint. `providers` is only read when one is active. An
/// active name whose table is gone answers `None` with a warning naming it.
pub fn resolve_active_embedding_endpoint(
    state_dir: &StateDir,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Result<Option<EmbeddingEndpoint>, EmbeddingsError> {
    let Some(name) = ACTIVE_EMBEDDING_ENDPOINT.read(state_dir) else {
        return Ok(None);
    };
    let endpoint = resolve_embedding_endpoint(&providers(), &name)?;
    if endpoint.is_none() {
        warn!(endpoint = %name, "active embedding endpoint is not in providers.toml; none is active");
    }
    Ok(endpoint)
}

/// The saved key for `endpoint`, else the global value of its `api_key_env`.
pub fn embedding_api_key(
    endpoint: &EmbeddingEndpoint,
    state_dir: &StateDir,
) -> Result<Option<ApiKey>, EmbeddingsError> {
    let stored = load_embedding_credentials(state_dir, &endpoint.name)?;
    Ok(endpoint.api_key(stored.map(|credentials| credentials.api_key))?)
}

/// Embeds one word through `endpoint`. A nonblank `api_key` is tried in
/// place of the saved or environment key, so a form can test before saving.
pub async fn test_embedding_endpoint(
    state_dir: &StateDir,
    endpoint: EmbeddingEndpoint,
    api_key: Option<&str>,
) -> Result<EmbeddingProbe, EmbeddingsError> {
    let api_key = match api_key.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => Some(key.to_owned()),
        None => embedding_api_key(&endpoint, state_dir)?.map(|key| key.value),
    };
    let name = endpoint.name.clone();
    let result = EmbeddingClient::new(endpoint, api_key.as_deref())?
        .test(TEST_TIMEOUT)
        .await;
    match &result {
        Ok(probe) => {
            info!(endpoint = %name, width = probe.width, latency_ms = probe.latency.as_millis(), "embedding endpoint test passed")
        }
        Err(error) => warn!(endpoint = %name, %error, "embedding endpoint test failed"),
    }
    Ok(result?)
}

/// Saves `name` as `def` in `providers.toml`, and `api_key` when it is not
/// blank; a blank key keeps the stored one. A new endpoint becomes active
/// only when none is.
pub fn save_embedding_endpoint(
    state_dir: &StateDir,
    name: &str,
    def: EmbeddingEndpointDef,
    api_key: Option<&str>,
) -> Result<SavedEmbeddingEndpoint, EmbeddingsError> {
    save_embedding_endpoint_to(&mut ProvidersFile::load()?, state_dir, name, def, api_key)
}

/// [`save_embedding_endpoint`] into `file` as it was loaded, so the save is
/// refused once another edit changed it since.
pub fn save_embedding_endpoint_to(
    file: &mut ProvidersFile,
    state_dir: &StateDir,
    name: &str,
    def: EmbeddingEndpointDef,
    api_key: Option<&str>,
) -> Result<SavedEmbeddingEndpoint, EmbeddingsError> {
    save_endpoint_in(file, ProvidersFile::save, state_dir, name, def, api_key)
}

fn save_endpoint_in(
    file: &mut ProvidersFile,
    persist: impl FnOnce(&mut ProvidersFile) -> Result<(), ProvidersFileError>,
    state_dir: &StateDir,
    name: &str,
    def: EmbeddingEndpointDef,
    api_key: Option<&str>,
) -> Result<SavedEmbeddingEndpoint, EmbeddingsError> {
    let endpoint = def.resolve(name)?;
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        endpoint.api_key(Some(key.into()))?;
        save_embedding_credentials(state_dir, name, key)?;
    }
    let added = !file.endpoints::<EmbeddingEndpointDef>().contains_key(name);
    file.upsert_endpoint(name, &def)?;
    persist(file)?;
    let active = match ACTIVE_EMBEDDING_ENDPOINT.read(state_dir) {
        Some(active) => active == name,
        None => {
            ACTIVE_EMBEDDING_ENDPOINT
                .persist(state_dir, Some(name))
                .map_err(EmbeddingsError::ActiveRow)?;
            true
        }
    };
    info!(endpoint = %name, protocol = endpoint.protocol.as_str(), added, active, "saved embedding endpoint");
    Ok(SavedEmbeddingEndpoint {
        endpoint,
        added,
        active,
    })
}

/// Deletes `name`'s stored key and `providers.toml` table, and leaves no
/// endpoint active when it was the active one.
pub fn remove_embedding_endpoint(
    state_dir: &StateDir,
    name: &str,
) -> Result<RemovedEmbeddingEndpoint, EmbeddingsError> {
    remove_embedding_endpoint_from(&mut ProvidersFile::load()?, state_dir, name)
}

/// [`remove_embedding_endpoint`] from `file` as it was loaded, so the save
/// is refused once another edit changed it since.
pub fn remove_embedding_endpoint_from(
    file: &mut ProvidersFile,
    state_dir: &StateDir,
    name: &str,
) -> Result<RemovedEmbeddingEndpoint, EmbeddingsError> {
    remove_endpoint_in(file, ProvidersFile::save, state_dir, name)
}

fn remove_endpoint_in(
    file: &mut ProvidersFile,
    persist: impl FnOnce(&mut ProvidersFile) -> Result<(), ProvidersFileError>,
    state_dir: &StateDir,
    name: &str,
) -> Result<RemovedEmbeddingEndpoint, EmbeddingsError> {
    let deleted_key = delete_embedding_credentials(state_dir, name)?;
    let removed_table = file.remove_endpoint::<EmbeddingEndpointDef>(name);
    if removed_table {
        persist(file)?;
    }
    let deactivated = ACTIVE_EMBEDDING_ENDPOINT.read(state_dir).as_deref() == Some(name);
    if deactivated {
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(state_dir, None)
            .map_err(EmbeddingsError::ActiveRow)?;
    }
    info!(endpoint = %name, deleted_key, removed_table, deactivated, "removed embedding endpoint");
    Ok(RemovedEmbeddingEndpoint {
        removed: deleted_key || removed_table,
        deactivated,
    })
}

/// Makes `name` the active endpoint once it resolves, or leaves none active
/// for `None`.
pub fn use_embedding_endpoint(
    state_dir: &StateDir,
    name: Option<&str>,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Result<Option<EmbeddingEndpoint>, EmbeddingsError> {
    let endpoint = name
        .map(|name| named_embedding_endpoint(&providers(), name))
        .transpose()?;
    ACTIVE_EMBEDDING_ENDPOINT
        .persist(state_dir, name)
        .map_err(EmbeddingsError::ActiveRow)?;
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use caudra_config::embeddings::{EMBEDDING_PRESETS, EmbeddingPreset, EmbeddingProtocol};
    use caudra_config::providers::ProvidersFile;
    use caudra_storage::StateDir;
    use caudra_storage::auth::load_embedding_credentials;
    use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        EmbeddingEndpointDef, EmbeddingsError, ProvidersConfig, RemovedEmbeddingEndpoint,
        SavedEmbeddingEndpoint, remove_endpoint_in, resolve_active_embedding_endpoint,
        save_endpoint_in, test_embedding_endpoint, use_embedding_endpoint,
    };

    const MISSING: &str = "gone";
    const OPENAI: &str = "openai";
    const OLLAMA: &str = "ollama";
    const TUNNEL: &str = "tunnel";
    const TUNNEL_BASE_URL: &str = "http://100.64.0.2:8080/v1";
    const REMOTE_HTTP_BASE_URL: &str = "http://embeddings.example.test/v1";
    const NEW_KEY: &str = "new-embedding-key";
    const STORED_KEY: &str = "stored-embedding-key";
    const PROVIDERS_UNREAD: &str = "providers.toml must not be read while none is active";
    const WAIT: Duration = Duration::from_secs(5);

    /// Answers one embedding request and hands over its head.
    fn embedding_server() -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let body = json!({"data": [{"embedding": [0.5]}]}).to_string();
        let (sent, received) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let head: String = BufReader::new(stream.try_clone().unwrap())
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .map(|line| line + "\n")
                .collect();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            sent.send(head).unwrap();
        });
        (base_url, received)
    }

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        for preset in &EMBEDDING_PRESETS {
            providers
                .embeddings
                .insert(preset.name.into(), preset.def());
        }
        providers
    }

    fn saved(
        file: &mut ProvidersFile,
        dir: &StateDir,
        name: &str,
        api_key: Option<&str>,
    ) -> SavedEmbeddingEndpoint {
        let def = EmbeddingPreset::find(name).map_or_else(
            || EmbeddingEndpointDef {
                protocol: EmbeddingProtocol::OpenAI,
                base_url: TUNNEL_BASE_URL.into(),
                model: "embedder".into(),
                dimensions: None,
                api_key_env: None,
                allow_http: Some(true),
            },
            EmbeddingPreset::def,
        );
        save_endpoint_in(file, |_| Ok(()), dir, name, def, api_key).unwrap()
    }

    fn stored_key(dir: &StateDir, name: &str) -> Option<String> {
        load_embedding_credentials(dir, name)
            .unwrap()
            .map(|credentials| credentials.api_key)
    }

    #[test]
    fn none_active_reads_no_providers() {
        let (_tmp, dir) = state_dir();
        let endpoint =
            resolve_active_embedding_endpoint(&dir, || panic!("{PROVIDERS_UNREAD}")).unwrap();
        assert!(endpoint.is_none());
    }

    #[test]
    fn a_missing_active_endpoint_is_none() {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&dir, Some(MISSING))
            .unwrap();
        assert!(
            resolve_active_embedding_endpoint(&dir, providers)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn only_the_first_endpoint_becomes_active() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let first = saved(&mut file, &dir, OPENAI, Some(STORED_KEY));
        let second = saved(&mut file, &dir, TUNNEL, None);
        assert!(first.added && first.active);
        assert!(second.added && !second.active);
        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(&dir).as_deref(),
            Some(OPENAI)
        );
        assert_eq!(stored_key(&dir, OPENAI).as_deref(), Some(STORED_KEY));
        assert!(
            file.endpoints::<EmbeddingEndpointDef>()
                .contains_key(TUNNEL)
        );
    }

    #[test_case(None; "none")]
    #[test_case(Some("  "); "blank")]
    fn a_blank_key_keeps_the_stored_one(api_key: Option<&str>) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(&mut file, &dir, OPENAI, Some(STORED_KEY));
        saved(&mut file, &dir, OPENAI, api_key);
        assert_eq!(stored_key(&dir, OPENAI).as_deref(), Some(STORED_KEY));
    }

    #[test]
    fn rekeying_replaces_the_stored_key() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(&mut file, &dir, OPENAI, Some(STORED_KEY));
        let result = saved(&mut file, &dir, OPENAI, Some(NEW_KEY));
        assert!(!result.added && result.active);
        assert_eq!(stored_key(&dir, OPENAI).as_deref(), Some(NEW_KEY));
    }

    #[test]
    fn an_invalid_endpoint_saves_nothing() {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        let mut def = EMBEDDING_PRESETS[0].def();
        def.base_url = REMOTE_HTTP_BASE_URL.into();
        assert!(
            save_endpoint_in(&mut file, |_| Ok(()), &dir, OPENAI, def, Some(STORED_KEY)).is_err()
        );
        assert!(file.endpoints::<EmbeddingEndpointDef>().is_empty());
        assert!(stored_key(&dir, OPENAI).is_none());
        assert!(ACTIVE_EMBEDDING_ENDPOINT.read(&dir).is_none());
    }

    #[test_case(OPENAI, true; "removing_the_active_one")]
    #[test_case(TUNNEL, false; "removing_another_one")]
    fn removing_clears_only_its_own_active_row(removed: &str, deactivated: bool) {
        let (_tmp, dir) = state_dir();
        let mut file = ProvidersFile::default();
        saved(&mut file, &dir, OPENAI, Some(STORED_KEY));
        saved(&mut file, &dir, TUNNEL, Some(STORED_KEY));
        let result = remove_endpoint_in(&mut file, |_| Ok(()), &dir, removed).unwrap();
        assert_eq!(
            result,
            RemovedEmbeddingEndpoint {
                removed: true,
                deactivated
            }
        );
        assert!(
            !file
                .endpoints::<EmbeddingEndpointDef>()
                .contains_key(removed)
        );
        assert!(stored_key(&dir, removed).is_none());
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.read(&dir).is_some(), !deactivated);
    }

    #[test]
    fn removing_an_unknown_endpoint_removes_nothing() {
        let (_tmp, dir) = state_dir();
        let result =
            remove_endpoint_in(&mut ProvidersFile::default(), |_| Ok(()), &dir, MISSING).unwrap();
        assert!(!result.removed && !result.deactivated);
    }

    #[test_case(Some(OLLAMA), Some(OLLAMA); "endpoint")]
    #[test_case(None, None; "off")]
    fn use_persists_the_active_row(name: Option<&str>, expected: Option<&str>) {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&dir, Some(OPENAI))
            .unwrap();
        let endpoint = use_embedding_endpoint(&dir, name, providers).unwrap();
        assert_eq!(endpoint.map(|endpoint| endpoint.name).as_deref(), expected);
        assert_eq!(ACTIVE_EMBEDDING_ENDPOINT.read(&dir).as_deref(), expected);
    }

    #[test]
    fn use_rejects_an_unknown_endpoint() {
        let (_tmp, dir) = state_dir();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&dir, Some(OPENAI))
            .unwrap();
        let error = use_embedding_endpoint(&dir, Some(MISSING), providers).unwrap_err();
        assert!(matches!(error, EmbeddingsError::UnknownEndpoint(name) if name == MISSING));
        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(&dir).as_deref(),
            Some(OPENAI)
        );
    }

    #[test_case(Some(NEW_KEY), NEW_KEY; "a_form_key_wins")]
    #[test_case(Some(" "), STORED_KEY; "a_blank_form_key_uses_the_stored_one")]
    #[test_case(None, STORED_KEY; "no_form_key_uses_the_stored_one")]
    fn a_test_sends_the_key_a_form_gave_else_the_stored_one(form_key: Option<&str>, sent: &str) {
        let (_tmp, dir) = state_dir();
        let (base_url, requests) = embedding_server();
        let mut file = ProvidersFile::default();
        let def = EmbeddingEndpointDef {
            base_url,
            ..EMBEDDING_PRESETS[0].def()
        };
        let endpoint = save_endpoint_in(&mut file, |_| Ok(()), &dir, OPENAI, def, Some(STORED_KEY))
            .unwrap()
            .endpoint;
        let probe = smol::block_on(test_embedding_endpoint(&dir, endpoint, form_key)).unwrap();
        assert_eq!(probe.width, 1);
        let head = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();
        assert!(
            head.contains(&format!(
                "authorization: bearer {}",
                sent.to_ascii_lowercase()
            )),
            "{head}"
        );
    }
}
