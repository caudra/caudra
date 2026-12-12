use std::mem;
use std::ops::Not;
use std::sync::Arc;

use agent_client_protocol_schema::v1::Error as AcpError;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::model::Model;
use caudra_providers::provider::provider_display_name;
use caudra_storage::StateDir;
use caudra_storage::model::{read_favorites, set_favorite};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, parse_params};
use crate::methods::{effort_levels, split_spec};
use crate::outbound::{Caller, ConnectionId};
use crate::server::{Incoming, Queued, Server};

pub(crate) const MODELS_LIST: &str = "_caudra/models/list";
pub(crate) const MODELS_CHANGED: &str = "_caudra/models/changed";
pub(crate) const MODELS_FAVORITE: &str = "_caudra/models/favorite";
pub(crate) const UNLISTED_FAVORITE: &str =
    "only a model _caudra/models/list lists can be marked as a favorite";

/// Every model a client can open a session on, before it opens one.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelCatalog {
    pub(crate) models: Vec<CatalogModel>,
    pub(crate) default_model: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogModel {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) provider: String,
    pub(crate) provider_name: String,
    pub(crate) context_window: u32,
    /// The `effort` option's values on this model, empty when it cannot reason.
    pub(crate) efforts: Vec<String>,
    pub(crate) fast: bool,
    /// Starred in the TUI's model picker or over `_caudra/models/favorite`.
    /// Left out when not, so a client that never asks sees what it always did.
    #[serde(skip_serializing_if = "Not::not")]
    pub(crate) favorite: bool,
}

/// `_caudra/models/favorite`: marks a listed model as a favorite, or
/// unmarks any model.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FavoriteRequest {
    pub(crate) model_id: String,
    pub(crate) favorite: bool,
}

impl ModelCatalog {
    /// `specs` in order, the default first when the list misses it, as the
    /// model option lists the current model. A spec that no longer resolves
    /// is left out.
    pub(crate) fn new(specs: &[String], default: &Model, favorites: &[String]) -> Self {
        let default_model = default.spec();
        let listed = specs.contains(&default_model);
        let providers = ProvidersConfig::load();
        let mut catalog = Self {
            models: (!listed)
                .then(|| CatalogModel::of(default, &providers))
                .into_iter()
                .chain(
                    specs
                        .iter()
                        .filter_map(|spec| Model::from_spec(spec).ok())
                        .map(|model| CatalogModel::of(&model, &providers)),
                )
                .collect(),
            default_model,
        };
        catalog.mark_favorites(favorites);
        catalog
    }

    pub(crate) fn mark_favorites(&mut self, favorites: &[String]) {
        for model in &mut self.models {
            model.favorite = favorites.contains(&model.id);
        }
    }

    pub(crate) fn lists(&self, spec: &str) -> bool {
        self.models.iter().any(|model| model.id == spec)
    }
}

/// The models a client can pick, and the messages waiting for them. Reading
/// them walks every provider's catalog and credentials, so
/// it runs off the server's loop: from the start in a process that serves
/// clients, else once the first client needs them. What discovery finds
/// before then follows the models read.
#[derive(Default)]
pub(crate) struct ModelSpecs {
    specs: Vec<String>,
    reading: Reading,
    waiting: Vec<Queued>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Reading {
    #[default]
    Unread,
    Running,
    Done,
}

impl ModelSpecs {
    #[cfg(test)]
    pub(crate) fn set(&mut self, specs: Vec<String>) {
        self.specs = specs;
        self.reading = Reading::Done;
    }

    pub(crate) fn get(&self) -> &[String] {
        &self.specs
    }

    pub(crate) fn is_read(&self) -> bool {
        self.reading == Reading::Done
    }

    /// Whether `batch` added a model.
    pub(crate) fn merge(&mut self, batch: Vec<String>) -> bool {
        merge(&mut self.specs, batch)
    }

    pub(crate) fn wait(&mut self, queued: Queued) {
        self.waiting.push(queued);
    }

    pub(crate) fn waits_on(&self, connection: ConnectionId) -> bool {
        self.waiting.iter().any(|queued| queued.from == connection)
    }

    pub(crate) fn forget(&mut self, connection: ConnectionId) {
        self.waiting.retain(|queued| queued.from != connection);
    }

    pub(crate) fn take_waiting(&mut self) -> Vec<Queued> {
        mem::take(&mut self.waiting)
    }

    /// Whether a read starts now, as none has yet.
    fn begin_read(&mut self) -> bool {
        let unread = self.reading == Reading::Unread;
        if unread {
            self.reading = Reading::Running;
        }
        unread
    }

    /// Takes `read` ahead of what discovery found meanwhile, handing back
    /// the messages that waited for it.
    fn settle(&mut self, mut read: Vec<String>) -> Vec<Queued> {
        merge(&mut read, mem::take(&mut self.specs));
        self.specs = read;
        self.reading = Reading::Done;
        self.take_waiting()
    }
}

fn merge(specs: &mut Vec<String>, batch: impl IntoIterator<Item = String>) -> bool {
    let known = specs.len();
    for spec in batch {
        if !specs.contains(&spec) {
            specs.push(spec);
        }
    }
    specs.len() > known
}

impl CatalogModel {
    fn of(model: &Model, providers: &ProvidersConfig) -> Self {
        let id = model.spec();
        let (provider, name) = split_spec(&id);
        Self {
            name: name.to_owned(),
            provider: provider.to_owned(),
            provider_name: provider_display_name(provider, providers),
            context_window: model.context_window,
            efforts: effort_levels(model)
                .iter()
                .map(ToString::to_string)
                .collect(),
            fast: model.supports_fast(),
            favorite: false,
            id,
        }
    }
}

impl Server {
    /// Reads the models off the loop, unless a read ran already.
    pub(crate) fn read_models(&mut self) {
        if !self.model_specs.begin_read() {
            return;
        }
        let provider_accounts = Arc::clone(&self.params.provider_accounts);
        let events = self.events.clone();
        smol::spawn(async move {
            let specs = smol::unblock(move || provider_accounts.model_specs()).await;
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::ModelsRead(specs));
            }
        })
        .detach();
    }

    /// Takes the models read, then handles in order what waited for them.
    pub(crate) fn settle_models(&mut self, read: Vec<String>) {
        for queued in self.model_specs.settle(read) {
            self.handle_message(queued.from, queued.message);
        }
    }

    pub(crate) fn model_catalog(&self) -> ModelCatalog {
        ModelCatalog::new(self.model_specs.get(), &self.default_model, &self.favorites)
    }

    /// Answers with the favorites as stored now, since the TUI may have
    /// marked some since this host last read them.
    pub(crate) fn list_models(&self, caller: Caller) {
        self.answer_catalog(caller, |storage| Ok(read_favorites(storage)));
    }

    pub(crate) fn mark_favorite(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<FavoriteRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if request.favorite && !self.model_catalog().lists(&request.model_id) {
            return self.respond(caller, Err(invalid_params(UNLISTED_FAVORITE)));
        }
        self.answer_catalog(caller, move |storage| {
            set_favorite(storage, &request.model_id, request.favorite)
                .map_err(|error| internal(&error))
        });
    }

    /// Reads the favorites off the loop, which follows them once read.
    pub(crate) fn reread_favorites(&self) {
        let storage = self.storage.clone();
        let events = self.events.clone();
        smol::spawn(async move {
            let favorites = smol::unblock(move || read_favorites(&storage)).await;
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::Favorites(favorites));
            }
        })
        .detach();
    }

    /// Takes the favorites as stored, telling every client when they changed.
    pub(crate) fn follow_favorites(&mut self, favorites: Vec<String>) {
        if self.favorites != favorites {
            self.favorites = favorites;
            self.announce_catalog();
        }
    }

    /// Answers the catalog marked with the favorites `stored` reads or
    /// writes off the loop, which the loop then follows too.
    fn answer_catalog(
        &self,
        caller: Caller,
        stored: impl FnOnce(&StateDir) -> Result<Vec<String>, AcpError> + Send + 'static,
    ) {
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let mut catalog = self.model_catalog();
        let storage = self.storage.clone();
        let events = self.events.clone();
        smol::spawn(async move {
            let result = smol::unblock(move || stored(&storage))
                .await
                .and_then(|favorites| {
                    catalog.mark_favorites(&favorites);
                    if let Some(events) = events.upgrade() {
                        let _ = events.send(Incoming::Favorites(favorites));
                    }
                    ext_response(&catalog)
                });
            connection.respond(caller.request, result);
        })
        .detach();
    }

    /// Sends the catalog as it now stands to every initialized client. With
    /// none, the models stay unread.
    pub(crate) fn announce_catalog(&self) {
        let mut told = self
            .connections
            .values()
            .filter(|connection| connection.client.is_some())
            .peekable();
        if told.peek().is_none() {
            return;
        }
        let catalog = match serde_json::to_value(self.model_catalog()) {
            Ok(catalog) => catalog,
            Err(error) => return warn!(%error, "model catalog does not serialize"),
        };
        for connection in told {
            connection
                .outbound
                .notify_ext(MODELS_CHANGED, catalog.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_storage::model::toggle_favorite;
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::dispatch::INITIALIZE;
    use crate::tasks::TASK_LIST;
    use crate::test_support::{
        DISCOVERED_SPEC, FAST_SPEC, FRAME_TIMEOUT, OFFLINE_SPEC, PROMPT_ID, SELECTED_SPEC,
        TestServer, web_fixture,
    };
    use crate::translate::META_NAMESPACE;

    const UNKNOWN_SPEC: &str = "nobody/no-model";
    const FAVORITE_FIELD: &str = "favorite";
    const UNREAD: &str = "no client needed the models yet, so none are read";
    const ANSWERED_MEANWHILE: &str = "another session's request is answered while the read is held";
    const HELD: &str = "what needs the models waits for the read";
    const INITIALIZE_ID: i64 = 1;
    const LIST_ID: i64 = 2;
    const TASKS_ID: i64 = 3;

    fn catalog(specs: &[&str], default: &str) -> Value {
        let specs: Vec<String> = specs.iter().map(|spec| (*spec).to_owned()).collect();
        serde_json::to_value(ModelCatalog::new(
            &specs,
            &Model::from_spec(default).unwrap(),
            &[],
        ))
        .unwrap()
    }

    fn message(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn request(method: &str, params: Value) -> Value {
        message(PROMPT_ID, method, params)
    }

    fn favorite(spec: &str, favorite: bool) -> Value {
        request(
            MODELS_FAVORITE,
            json!({"modelId": spec, "favorite": favorite}),
        )
    }

    fn favorites(catalog: &Value) -> Vec<&str> {
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|model| model[FAVORITE_FIELD] == true)
            .map(|model| model["id"].as_str().unwrap())
            .collect()
    }

    /// A server listing the offline model, over a store of its own, since
    /// favorites are global state the other tests' store shares.
    fn listing_server() -> (TempDir, TestServer) {
        let temp = TempDir::new().unwrap();
        let mut test = TestServer::initialized();
        test.server.storage = StateDir::from_path(temp.path().to_path_buf());
        test.server.model_specs.set(vec![OFFLINE_SPEC.to_owned()]);
        (temp, test)
    }

    /// A model the TUI starred is a favorite in the list, which the host
    /// then follows, and the rest leave the field out.
    #[test]
    fn the_list_marks_the_models_the_tui_starred() {
        let (_temp, mut test) = listing_server();
        toggle_favorite(&test.server.storage, OFFLINE_SPEC).unwrap();

        test.server.handle_message(request(MODELS_LIST, json!({})));

        let listed = test.awaited_message();
        assert_eq!(favorites(&listed["result"]), [OFFLINE_SPEC]);
        assert!(listed["result"]["models"][0].get(FAVORITE_FIELD).is_none());
        web_fixture("models-list", &listed["result"]);
        test.settle_next();
        assert_eq!(test.server.favorites, [OFFLINE_SPEC]);
    }

    #[test]
    fn a_favorite_is_stored_and_every_client_hears_of_it() {
        let (_temp, mut test) = listing_server();
        let (_other, other_frames) = test.connect();
        let marking = favorite(OFFLINE_SPEC, true);
        web_fixture("models-favorite", &marking["params"]);

        test.server.handle_message(marking);

        let answer = test.awaited_message();
        assert_eq!(favorites(&answer["result"]), [OFFLINE_SPEC]);
        assert_eq!(read_favorites(&test.server.storage), [OFFLINE_SPEC]);
        test.settle_next();
        let changed = other_frames.try_recv().unwrap().message();
        assert_eq!(changed["method"], MODELS_CHANGED);
        assert_eq!(favorites(&changed["params"]), [OFFLINE_SPEC]);
        assert_eq!(test.next_message()["method"], MODELS_CHANGED);

        test.server.handle_message(favorite(OFFLINE_SPEC, false));

        assert!(favorites(&test.awaited_message()["result"]).is_empty());
        assert!(read_favorites(&test.server.storage).is_empty());
    }

    #[test]
    fn only_a_listed_model_becomes_a_favorite() {
        let (_temp, mut test) = listing_server();

        test.server.handle_message(favorite(UNKNOWN_SPEC, true));

        let refused = test.next_message();
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert!(read_favorites(&test.server.storage).is_empty());
    }

    fn ids(catalog: &Value) -> Vec<&str> {
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn a_model_carries_what_a_picker_shows() {
        let catalog = catalog(&[FAST_SPEC], FAST_SPEC);
        let model = Model::from_spec(FAST_SPEC).unwrap();
        let entry = &catalog["models"][0];

        assert_eq!(catalog["defaultModel"], FAST_SPEC);
        assert_eq!(entry["id"], FAST_SPEC);
        let (provider, name) = split_spec(FAST_SPEC);
        assert_eq!(entry["provider"], provider);
        assert_eq!(entry["providerName"], model.provider_display_name());
        assert_eq!(entry["name"], name);
        assert_eq!(entry["contextWindow"], model.context_window);
        assert_eq!(entry["fast"], true);
        let efforts: Vec<String> = effort_levels(&model)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(!efforts.is_empty());
        assert_eq!(entry["efforts"], serde_json::json!(efforts));
    }

    #[test]
    fn the_default_leads_a_list_that_misses_it() {
        assert_eq!(
            ids(&catalog(&[OFFLINE_SPEC], SELECTED_SPEC)),
            [SELECTED_SPEC, OFFLINE_SPEC]
        );
        assert_eq!(
            ids(&catalog(&[OFFLINE_SPEC, SELECTED_SPEC], SELECTED_SPEC)),
            [OFFLINE_SPEC, SELECTED_SPEC]
        );
    }

    #[test]
    fn what_discovery_finds_before_the_read_follows_the_models_read() {
        let mut specs = ModelSpecs::default();

        assert!(specs.merge(vec![DISCOVERED_SPEC.to_owned(), OFFLINE_SPEC.to_owned()]));
        assert!(!specs.merge(vec![DISCOVERED_SPEC.to_owned()]));
        assert!(!specs.is_read());
        specs.settle(vec![OFFLINE_SPEC.to_owned()]);

        assert!(specs.is_read());
        assert_eq!(specs.get(), [OFFLINE_SPEC, DISCOVERED_SPEC]);
    }

    #[test]
    fn a_listing_with_no_client_to_tell_reads_no_models() {
        let mut test = TestServer::initialized();
        test.server.model_specs = ModelSpecs::default();
        *test.server.client() = None;

        test.server.refresh_models(vec![DISCOVERED_SPEC.to_owned()]);

        assert_eq!(test.server.model_specs.reading, Reading::Unread, "{UNREAD}");
        assert!(test.frames.is_empty());
    }

    /// The read is held inside the provider accounts, so a read on the server's loop
    /// would hang the test before the other session's answer.
    #[test]
    fn a_held_read_holds_only_what_needs_the_models() {
        let mut test = TestServer::with_session();
        test.server.model_specs = ModelSpecs::default();
        let release = test.provider_accounts.hold_models();
        let (other, other_frames) = test.connect();

        test.server.server.handle_message(
            other,
            message(
                INITIALIZE_ID,
                INITIALIZE,
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            ),
        );
        test.server
            .server
            .handle_message(other, message(LIST_ID, MODELS_LIST, json!({})));
        test.server
            .handle_message(message(TASKS_ID, TASK_LIST, json!({"sessionId": test.sid})));

        let tasks = test.next_message();
        assert_eq!(tasks["id"], TASKS_ID, "{ANSWERED_MEANWHILE}");
        assert!(tasks["error"].is_null(), "{tasks}");
        assert!(other_frames.is_empty(), "{HELD}");

        release.send(()).unwrap();
        test.settle_next();

        let initialized = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        assert_eq!(initialized["id"], INITIALIZE_ID);
        assert_eq!(
            ids(&initialized["result"]["_meta"][META_NAMESPACE]),
            [SELECTED_SPEC, OFFLINE_SPEC]
        );
        let listed = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        assert_eq!(listed["id"], LIST_ID);
        assert_eq!(ids(&listed["result"]), [SELECTED_SPEC, OFFLINE_SPEC]);
    }
}
