//! The other models the servers of this machine's own decision and embedding
//! endpoints list, for the endpoint pages of `/model`.

use caudra_agent::named_endpoints::{
    DecisionEndpoints, EmbeddingEndpoints, EndpointClass, EndpointsError, available_models,
    set_model,
};
use caudra_config::atomic_file::Locking;
use caudra_config::providers::{ProvidersConfig, ProvidersFile};
use caudra_providers::endpoint_models::ListedModel;
use caudra_storage::StateDir;
use caudra_storage::active_endpoint::EndpointSelection;
use flume::Receiver;
use tracing::warn;

use super::App;
use crate::components::Action;
use crate::components::model_picker::{EndpointClass as Page, EndpointModels};

/// Asks each of the endpoints `names` at once, and hands over each answer as
/// it comes.
pub(super) fn list(
    state_dir: &StateDir,
    class: Page,
    names: Vec<String>,
) -> Receiver<EndpointModels> {
    let (listed, listing) = flume::unbounded();
    for name in names {
        let state_dir = state_dir.clone();
        let sender = listed.clone();
        smol::unblock(move || {
            let models = match class {
                Page::Decisions => models_of::<DecisionEndpoints>(&state_dir, &name),
                Page::Embeddings => models_of::<EmbeddingEndpoints>(&state_dir, &name),
            };
            let _ = sender.send(EndpointModels {
                name,
                listed: models,
            });
        })
        .detach();
    }
    listing
}

fn models_of<C: EndpointClass>(
    state_dir: &StateDir,
    name: &str,
) -> Result<Vec<ListedModel>, String> {
    let file = ProvidersFile::load().map_err(|error| error.to_string())?;
    available_models::<C>(&file, state_dir, name, None)
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

impl App {
    /// Runs this machine's own decision endpoint on `model`, then hands the
    /// event loop the switch to it, which rebuilds the engine.
    pub(super) fn select_decision_model(
        &mut self,
        endpoint: String,
        model: &ListedModel,
    ) -> Vec<Action> {
        if self.set_endpoint_model::<DecisionEndpoints>(&endpoint, model) {
            vec![Action::SetDecisionEndpoint(Some(EndpointSelection::Own(
                endpoint,
            )))]
        } else {
            Vec::new()
        }
    }

    pub(super) fn select_embedding_model(&mut self, endpoint: String, model: &ListedModel) {
        if self.set_endpoint_model::<EmbeddingEndpoints>(&endpoint, model) {
            self.select_embedding_endpoint(
                Some(EndpointSelection::Own(endpoint)),
                ProvidersConfig::load,
            );
        }
    }

    /// A failure is flashed and changes nothing.
    fn set_endpoint_model<C: EndpointClass>(
        &mut self,
        endpoint: &str,
        model: &ListedModel,
    ) -> bool {
        set_model::<C>(&self.storage, Locking::BestEffort, endpoint, model)
            .inspect_err(|error: &EndpointsError| {
                warn!(class = C::CLASS, endpoint, model = model.id, %error, "endpoint model not changed");
                self.flash(error.to_string());
            })
            .is_ok()
    }
}
