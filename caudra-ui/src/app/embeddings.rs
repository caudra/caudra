//! The `/model` Embeddings page: the `[embeddings.<name>]` tables of
//! `providers.toml` and the active row, which no session holds in memory.

use caudra_agent::embeddings::{
    embedding_api_key, named_embedding_endpoint, resolve_active_embedding_endpoint,
};
use caudra_config::embeddings::EmbeddingEndpoint;
use caudra_config::providers::ProvidersConfig;
use caudra_storage::StateDir;
use tracing::warn;

use super::App;
use crate::components::model_picker::{EndpointChoice, EndpointSummary};

const EMBEDDINGS_OFF: &str = "Embeddings off";

/// Every `[embeddings.<name>]` table in name order, with where its key comes
/// from. A table that does not resolve lists with its error.
pub(super) fn embedding_choices(
    providers: &ProvidersConfig,
    state_dir: &StateDir,
) -> Vec<EndpointChoice> {
    providers
        .embeddings
        .iter()
        .map(|(name, def)| {
            let endpoint = def.resolve(name).map_err(|error| error.to_string());
            let key = endpoint.as_ref().ok().and_then(|endpoint| {
                embedding_api_key(endpoint, state_dir)
                    .inspect_err(
                        |error| warn!(endpoint = %name, %error, "embedding key unreadable"),
                    )
                    .ok()
                    .flatten()
                    .map(|key| key.source)
            });
            EndpointChoice {
                name: name.clone(),
                endpoint: endpoint.map(|endpoint| EndpointSummary::embedding(&endpoint)),
                key,
            }
        })
        .collect()
}

/// The active endpoint as the Home row shows it, `None` when none is or it
/// cannot be read.
pub(super) fn active_embedding(state_dir: &StateDir) -> Option<EndpointSummary> {
    resolve_active_embedding_endpoint(state_dir, ProvidersConfig::load)
        .inspect_err(|error| warn!(%error, "active embedding endpoint unreadable"))
        .ok()
        .flatten()
        .as_ref()
        .map(EndpointSummary::embedding)
}

fn switched(endpoint: Option<&EmbeddingEndpoint>) -> String {
    endpoint.map_or_else(
        || EMBEDDINGS_OFF.to_owned(),
        |endpoint| format!("Embeddings: {} · {}", endpoint.name, endpoint.model),
    )
}

impl App {
    /// Makes `name` the active embedding endpoint, or none for `None`. One
    /// that does not resolve is flashed and changes nothing.
    pub(super) fn select_embedding_endpoint(
        &mut self,
        name: Option<String>,
        providers: impl FnOnce() -> ProvidersConfig,
    ) {
        let endpoint = name
            .as_deref()
            .map(|name| named_embedding_endpoint(&providers(), name))
            .transpose();
        match endpoint {
            Ok(endpoint) => {
                self.prefs.select_embedding_endpoint(name);
                self.flash(switched(endpoint.as_ref()));
                self.model_picker
                    .set_active_embedding(endpoint.as_ref().map(EndpointSummary::embedding));
            }
            Err(error) => {
                warn!(endpoint = name, %error, "embedding endpoint switch failed");
                self.flash(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::embeddings::EmbeddingsError;
    use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
    use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::app::prefs;
    use crate::app::tests::tempdir_app;
    use crate::components::Overlay;
    use crate::components::model_picker::ModelPickerAction;

    const ENDPOINT: &str = "local";
    const BROKEN_ENDPOINT: &str = "broken";
    const UNKNOWN_ENDPOINT: &str = "gone";
    const MODEL: &str = "embed-small";
    const LOOPBACK_URL: &str = "http://127.0.0.1:11434/v1";
    const REMOTE_HTTP_URL: &str = "http://192.0.2.1/v1";
    const SWITCHED_FLASH: &str = "Embeddings: local · embed-small";

    fn def(base_url: &str) -> EmbeddingEndpointDef {
        EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.into(),
            model: MODEL.into(),
            dimensions: None,
            api_key_env: None,
            allow_http: None,
        }
    }

    /// `broken` sorts first but never resolves: plain HTTP to a remote host.
    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        providers
            .embeddings
            .insert(ENDPOINT.into(), def(LOOPBACK_URL));
        providers
            .embeddings
            .insert(BROKEN_ENDPOINT.into(), def(REMOTE_HTTP_URL));
        providers
    }

    fn app() -> (TempDir, App) {
        let (tmp, _dir, _writer, app) = tempdir_app();
        (tmp, app)
    }

    #[test]
    fn choices_list_every_table_and_explain_the_invalid_one() {
        let (_tmp, app) = app();

        let choices = embedding_choices(&providers(), &app.storage);

        let names: Vec<_> = choices.iter().map(|choice| choice.name.as_str()).collect();
        assert_eq!(names, [BROKEN_ENDPOINT, ENDPOINT]);
        assert!(choices[0].endpoint.is_err());
        assert!(matches!(
            &choices[1].endpoint,
            Ok(summary) if summary.model == MODEL && choices[1].key.is_none()
        ));
    }

    #[test_case(Some(ENDPOINT), SWITCHED_FLASH; "endpoint")]
    #[test_case(None, EMBEDDINGS_OFF; "off")]
    fn a_picked_endpoint_is_stored_and_shown(name: Option<&str>, flash: &str) {
        let (_tmp, mut app) = app();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&app.storage, Some(BROKEN_ENDPOINT))
            .unwrap();

        app.select_embedding_endpoint(name.map(Into::into), providers);

        prefs::flushed().recv().unwrap();
        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(&app.storage).as_deref(),
            name
        );
        assert_eq!(app.status_bar.flash_text(), Some(flash));
    }

    #[test]
    fn an_unknown_endpoint_flashes_and_changes_nothing() {
        let (_tmp, mut app) = app();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&app.storage, Some(ENDPOINT))
            .unwrap();

        app.select_embedding_endpoint(Some(UNKNOWN_ENDPOINT.into()), providers);

        assert_eq!(
            ACTIVE_EMBEDDING_ENDPOINT.read(&app.storage).as_deref(),
            Some(ENDPOINT)
        );
        assert_eq!(
            app.status_bar.flash_text(),
            Some(
                EmbeddingsError::UnknownEndpoint(UNKNOWN_ENDPOINT.into())
                    .to_string()
                    .as_str()
            )
        );
    }

    #[test]
    fn adding_an_endpoint_opens_login_at_the_embedding_section() {
        let (_tmp, mut app) = app();

        let actions = app.handle_model_picker_action(ModelPickerAction::AddEmbeddingEndpoint);

        assert!(actions.is_empty());
        assert!(!app.model_picker.is_open());
        assert!(app.login_picker.is_open());
        assert!(app.login_picker.on_embedding_row());
    }
}
