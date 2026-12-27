//! The embedding endpoints in `providers.toml` and the one made active, read
//! from the `embeddings.active` state row.

use caudra_config::atomic_file::Locking;
use caudra_config::embeddings::{EmbeddingEndpoint, EmbeddingEndpointDef, EmbeddingEndpointError};
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::{PROVIDERS_FILE, ProvidersConfig, ProvidersFileError};
use caudra_providers::embeddings::{EmbeddingClient, EmbeddingError, EmbeddingProbe, TEST_TIMEOUT};
use caudra_storage::active_endpoint::EndpointSelection;
use caudra_storage::auth::load_embedding_credentials;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::{StateDir, StorageError};
use thiserror::Error;
use tracing::{info, warn};

pub mod script;
#[cfg(test)]
pub(crate) mod testing;

use crate::named_endpoints::{self, EmbeddingEndpoints, EndpointsError, KeyInput, Removed, Saved};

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
    #[error(
        "no embedding endpoint is active: set one up with `caudra auth login --embedding` or on the web UI's Models page"
    )]
    NotConfigured,
    #[error(
        "the embedding endpoint needs a key and none is saved: run `caudra auth login --embedding`"
    )]
    NoKey,
    #[error(transparent)]
    Client(#[from] EmbeddingError),
    #[error(transparent)]
    Endpoints(#[from] EndpointsError),
}

/// What [`save_embedding_endpoint`] did, for the caller to report.
pub type SavedEmbeddingEndpoint = Saved<EmbeddingEndpoint>;

pub type RemovedEmbeddingEndpoint = Removed;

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

/// The active endpoint: the node's own of that name, or the one the hub it
/// was chosen from lends now with its key, never the other. `providers` is
/// only read when one is active. An active endpoint that is not used now
/// answers `None` with a warning naming it and why.
pub fn resolve_active_embedding_endpoint(
    state_dir: &StateDir,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Result<Option<EmbeddingEndpoint>, EmbeddingsError> {
    named_endpoints::finish_stopped_rename(state_dir);
    Ok(match ACTIVE_EMBEDDING_ENDPOINT.selection(state_dir) {
        Some(EndpointSelection::Own(name)) => {
            let providers = providers();
            let own = match resolve_embedding_endpoint(&providers, &name)? {
                None => named_endpoints::renaming_to::<EmbeddingEndpoints>(state_dir, &name)
                    .map(|to| resolve_embedding_endpoint(&providers, &to))
                    .transpose()?
                    .flatten(),
                own => own,
            };
            if own.is_none() {
                warn!(endpoint = %name, "active embedding endpoint is not in providers.toml; none is active");
            }
            own
        }
        Some(EndpointSelection::Hub { hub, name }) => {
            let defined_here = providers().embeddings.contains_key(&name);
            named_endpoints::hub_selection::<EmbeddingEndpoints>(&hub, &name, defined_here)
                .inspect_err(|lapse| warn!(endpoint = %name, %hub, ?lapse, "the hub's active embedding endpoint is not used now; none is active"))
                .ok()
        }
        None => None,
    })
}

/// The key `endpoint` sends: for one the hub lends, its lease alone, else
/// the saved key, else the global value of its `api_key_env`.
pub fn embedding_api_key(
    endpoint: &EmbeddingEndpoint,
    state_dir: &StateDir,
) -> Result<Option<ApiKey>, EmbeddingsError> {
    if endpoint.lent {
        return Ok(named_endpoints::lent_api_key::<EmbeddingEndpoints>(
            endpoint,
        )?);
    }
    let stored = load_embedding_credentials(state_dir, &endpoint.name)?;
    Ok(endpoint.api_key(stored.map(|credentials| credentials.api_key))?)
}

/// Embeds one word through `endpoint`, sending exactly `api_key`: the
/// caller decides which key may go to this endpoint.
pub async fn test_embedding_endpoint(
    endpoint: EmbeddingEndpoint,
    api_key: Option<&str>,
) -> Result<EmbeddingProbe, EmbeddingsError> {
    let name = endpoint.name.clone();
    let result = EmbeddingClient::new(endpoint, api_key)?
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
/// blank; a blank key keeps the stored one while the destination stays. A
/// new endpoint becomes active only when none is.
pub fn save_embedding_endpoint(
    state_dir: &StateDir,
    name: &str,
    def: EmbeddingEndpointDef,
    api_key: Option<&str>,
) -> Result<SavedEmbeddingEndpoint, EmbeddingsError> {
    Ok(named_endpoints::save::<EmbeddingEndpoints>(
        state_dir,
        None,
        Locking::BestEffort,
        name,
        def,
        KeyInput::typed(api_key),
    )?
    .value)
}

/// Deletes `name`'s `providers.toml` table and stored key, and leaves no
/// endpoint active when it was the active one.
pub fn remove_embedding_endpoint(
    state_dir: &StateDir,
    name: &str,
) -> Result<RemovedEmbeddingEndpoint, EmbeddingsError> {
    Ok(
        named_endpoints::remove::<EmbeddingEndpoints>(state_dir, None, Locking::BestEffort, name)?
            .value,
    )
}

/// Makes `name` the active endpoint once it resolves, or leaves none active
/// for `None`.
pub fn use_embedding_endpoint(
    state_dir: &StateDir,
    name: Option<&str>,
) -> Result<Option<EmbeddingEndpoint>, EmbeddingsError> {
    Ok(
        named_endpoints::activate::<EmbeddingEndpoints>(
            state_dir,
            None,
            Locking::BestEffort,
            name,
        )?
        .value,
    )
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use caudra_config::embeddings::EMBEDDING_PRESETS;
    use caudra_storage::StateDir;
    use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        EmbeddingEndpointDef, ProvidersConfig, resolve_active_embedding_endpoint,
        test_embedding_endpoint,
    };

    const MISSING: &str = "gone";
    const KEY: &str = "given-embedding-key";
    const AUTHORIZATION: &str = "authorization:";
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

    #[test_case(Some(KEY); "the_key_given")]
    #[test_case(None; "no_key")]
    fn a_test_sends_exactly_the_key_it_is_given(key: Option<&str>) {
        let (base_url, requests) = embedding_server();
        let endpoint = EmbeddingEndpointDef {
            base_url,
            ..EMBEDDING_PRESETS[0].def()
        }
        .resolve(EMBEDDING_PRESETS[0].name)
        .unwrap();

        let probe = smol::block_on(test_embedding_endpoint(endpoint, key)).unwrap();

        assert_eq!(probe.width, 1);
        let head = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();
        let sent = head
            .lines()
            .find_map(|line| line.strip_prefix(AUTHORIZATION))
            .map(|value| value.trim().trim_start_matches("bearer ").to_owned());
        assert_eq!(sent.as_deref(), key.map(str::to_ascii_lowercase).as_deref());
    }
}
