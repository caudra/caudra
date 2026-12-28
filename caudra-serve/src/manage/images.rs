//! `manage/image-models`: the model `image_generate` runs, which the Images
//! page of `/model` in the node's TUI picks. `GET` lists the models of every
//! image backend with the one picked and the one the next image uses, `PUT`
//! picks one or hands the choice back, and `POST
//! manage/image-models/available` asks the signed-in backends for the models
//! they list beyond those.

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::config_file::load_global_config;
use caudra_config::images::ImageSpec;
use caudra_config::limits::EffectiveLimits;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::images::{
    ImageBackend, ImageChoice, SelectionSource, choices, discover, select,
};
use caudra_storage::StateDir;
use caudra_storage::images::{persist_selected_image_model, read_selected_image_model};
use futures_lite::future;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::task;

use super::ManageGuard;
use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const IMAGES_PATH: &str = "/manage/image-models";
pub(super) const AVAILABLE_PATH: &str = "/manage/image-models/available";
pub(super) const READ_OPERATION: &str = "image_models.read";
pub(super) const WRITE_OPERATION: &str = "image_models.write";
const INVALID_BODY: &str =
    "Send {\"model\": \"<backend>/<model>\"}, or {\"model\": null} for the default";
const INVALID_BODY_KIND: &str = "invalid_body";
const UNKNOWN_BACKEND: &str = "This node has no image backend by that name";
const UNKNOWN_BACKEND_KIND: &str = "unknown_image_backend";
const WRITE_FAILED: &str = "The node could not save the change";
const WRITE_FAILED_KIND: &str = "write_failed";

#[derive(Serialize)]
struct ImagesReply {
    /// The model picked, `None` when the default applies.
    picked: Option<ImageSpec>,
    /// The model the next image uses unless a space blocks it, `None` when no
    /// backend is signed in or the model chosen names a backend the node no
    /// longer has.
    in_use: Option<InUse>,
    choices: Vec<Choice>,
}

#[derive(Serialize)]
struct InUse {
    model: ImageSpec,
    source: Source,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Picked,
    /// By `[images] model` in `caudra.toml`.
    Configured,
    Automatic,
}

#[derive(Serialize)]
struct Choice {
    model: ImageSpec,
    label: String,
    backend: String,
    price: Option<String>,
    /// What to do when the backend has no credential.
    login_hint: Option<String>,
}

#[derive(Serialize)]
struct AvailableReply {
    choices: Vec<Choice>,
    failures: Vec<Failure>,
}

/// A backend that did not list its models.
#[derive(Serialize)]
struct Failure {
    backend: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    #[serde(deserialize_with = "Option::deserialize")]
    model: Option<ImageSpec>,
}

impl From<&ImageChoice> for Choice {
    fn from(choice: &ImageChoice) -> Self {
        Self {
            model: choice.spec.clone(),
            label: choice.label().to_owned(),
            backend: choice.backend_display.clone(),
            price: choice.price(),
            login_hint: choice.login_hint.clone(),
        }
    }
}

impl From<SelectionSource> for Source {
    fn from(source: SelectionSource) -> Self {
        match source {
            SelectionSource::Picked => Self::Picked,
            SelectionSource::Configured => Self::Configured,
            SelectionSource::Automatic => Self::Automatic,
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(IMAGES_PATH, get(read).put(pick))
        .route(AVAILABLE_PATH, post(available))
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    blocking(move || Json(reply(&state, &ProvidersConfig::load())).into_response()).await
}

async fn pick(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    body: Bytes,
) -> Response {
    let Ok(Pick { model }) = serde_json::from_slice(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    blocking(move || {
        let providers = ProvidersConfig::load();
        if let Some(spec) = &model
            && ImageBackend::find(&spec.backend, &providers).is_err()
        {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                UNKNOWN_BACKEND,
                UNKNOWN_BACKEND_KIND,
            );
        }
        let spec = model.as_ref().map(ToString::to_string);
        match guard.commit(|| persist_selected_image_model(&state.state_dir, spec.as_deref())) {
            Ok(Ok(())) => {
                tracing::info!(model = spec.as_deref(), "chose the image model for the hub");
                Json(reply(&state, &providers)).into_response()
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "image model not saved");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    WRITE_FAILED,
                    WRITE_FAILED_KIND,
                )
            }
            Err(refusal) => refusal.into_response(),
        }
    })
    .await
}

async fn available(State(state): State<Arc<NodeState>>) -> Response {
    blocking(move || {
        let discovered = future::block_on(discover(&state.state_dir, &ProvidersConfig::load()));
        Json(AvailableReply {
            choices: discovered.choices.iter().map(Choice::from).collect(),
            failures: discovered
                .failures
                .into_iter()
                .map(|(backend, reason)| Failure { backend, reason })
                .collect(),
        })
        .into_response()
    })
    .await
}

fn reply(state: &NodeState, providers: &ProvidersConfig) -> ImagesReply {
    let dir = &state.state_dir;
    let configured = configured(state.config_path.as_deref());
    ImagesReply {
        picked: picked(dir),
        in_use: select(
            dir,
            configured.as_ref(),
            providers,
            &EffectiveLimits::default(),
        )
        .ok()
        .map(|selection| InUse {
            model: selection.spec,
            source: selection.source.into(),
        }),
        choices: choices(dir, providers).iter().map(Choice::from).collect(),
    }
}

fn picked(dir: &StateDir) -> Option<ImageSpec> {
    read_selected_image_model(dir)?.parse().ok()
}

/// `[images] model`, `None` when the global config is absent or unreadable.
fn configured(config_path: Option<&Path>) -> Option<ImageSpec> {
    load_global_config(config_path?)
        .inspect_err(|error| tracing::warn!(%error, "the global config is unreadable, so its image model is not shown"))
        .ok()?
        .settings
        .images?
        .model
}

/// Runs `answer` off the runtime's workers: it reads files, and signing in
/// or listing models waits on a server.
async fn blocking(answer: impl FnOnce() -> Response + Send + 'static) -> Response {
    task::spawn_blocking(answer).await.unwrap_or_else(|error| {
        tracing::error!(%error, "an image models request did not finish");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
    use caudra_storage::paths::config_dir_path;
    use http::Method;
    use serde_json::{Value, json};

    use super::*;
    use crate::manage::models::tests::{Node, embedding_server};
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, in_own_config};

    const MODULE: &str = "manage::images::tests::";
    const KIND_FIELD: &str = "kind";
    const DECLARED: &str = "local/sd-turbo";
    const DISCOVERED: &str = "local/flux-new";
    const ELSEWHERE: &str = "nowhere/flux-new";
    const MODEL_LIST: &str = r#"{"data": [
        {"id": "sd-turbo", "supported_endpoints": ["/v1/images/generations"]},
        {"id": "flux-new", "supported_endpoints": ["/v1/images/generations"]},
        {"id": "chat", "supported_endpoints": ["/v1/chat/completions"]}
    ]}"#;
    /// Blank, so the built-in backends are signed out and never asked.
    const NO_KEYS: [(&str, &str); 6] = [
        ("OPENAI_API_KEY", ""),
        ("GEMINI_API_KEY", ""),
        ("OPENROUTER_API_KEY", ""),
        ("XAI_API_KEY", ""),
        ("BFL_API_KEY", ""),
        ("FAL_KEY", ""),
    ];

    fn models(reply: &Value) -> Vec<&str> {
        reply["choices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|choice| choice["login_hint"].is_null())
            .map(|choice| choice["model"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn a_node_offers_and_picks_the_image_models_its_backends_list() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            let test = "a_node_offers_and_picks_the_image_models_its_backends_list";
            return in_own_config(&format!("{MODULE}{test}"), &NO_KEYS);
        }
        let (base_url, _requests) = embedding_server(200, MODEL_LIST);
        let config = config_dir_path().unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join(PROVIDERS_FILE),
            format!(
                "version = {}\n[images.local]\nwire = \"openai\"\nbase_url = \"{base_url}\"\nmodels = [\"sd-turbo\"]\n",
                PROVIDERS_FORMAT.latest
            ),
        )
        .unwrap();
        let node = Node::start();
        let pick = |model: Value| {
            node.write(
                Method::PUT,
                IMAGES_PATH,
                None,
                Some(json!({ "model": model })),
            )
        };

        let (_, before) = node.write(Method::GET, IMAGES_PATH, None, None);
        let (_, listed) = node.write(Method::POST, AVAILABLE_PATH, None, None);
        let (refused, refusal) = pick(json!(ELSEWHERE));
        let (_, picked) = pick(json!(DISCOVERED));
        let (missing, error) = node.write(Method::PUT, IMAGES_PATH, None, Some(json!({})));
        let (_, unchanged) = node.write(Method::GET, IMAGES_PATH, None, None);
        let (_, cleared) = pick(Value::Null);

        assert_eq!(models(&before), [DECLARED]);
        assert_eq!(before["picked"], Value::Null);
        assert_eq!(
            before["in_use"],
            json!({ "model": DECLARED, "source": "automatic" })
        );
        assert_eq!(models(&listed), [DISCOVERED]);
        assert_eq!(listed["failures"], json!([]));
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refusal[KIND_FIELD], UNKNOWN_BACKEND_KIND);
        assert_eq!(picked["picked"], DISCOVERED);
        assert_eq!(
            picked["in_use"],
            json!({ "model": DISCOVERED, "source": "picked" })
        );
        assert_eq!(missing.status, StatusCode::BAD_REQUEST);
        assert_eq!(error[KIND_FIELD], INVALID_BODY_KIND);
        assert_eq!(unchanged["picked"], DISCOVERED);
        assert_eq!(cleared["picked"], Value::Null);
        println!("{OWN_CONFIG_DONE}");
    }
}
