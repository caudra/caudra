use std::mem;
use std::ops::Not;
use std::sync::Arc;

use agent_client_protocol_schema::v1::Error as AcpError;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::ThinkingConfig;
use caudra_providers::model::Model;
use caudra_providers::provider::provider_display_name;
use caudra_storage::StateDir;
use caudra_storage::model::{read_favorites, set_favorite};
use caudra_storage::prefs::SelectionPrefs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smol::Task;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, parse_params};
use crate::lifecycle::thinking_on_open;
use crate::methods::{current_effort, effort_levels, split_spec};
use crate::outbound::{Caller, ConnectionId};
use crate::server::{Discovery, Incoming, Queued, Server, discover_models};

pub(crate) const MODELS_LIST: &str = "_caudra/models/list";
pub(crate) const MODELS_CHANGED: &str = "_caudra/models/changed";
pub(crate) const MODELS_FAVORITE: &str = "_caudra/models/favorite";
pub(crate) const UNLISTED_FAVORITE: &str =
    "only a model _caudra/models/list lists can be marked as a favorite";

/// Every model a client can open a session on, before it opens one.
#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelCatalog {
    pub(crate) models: Vec<CatalogModel>,
    pub(crate) default_model: String,
}

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogModel {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) provider: String,
    pub(crate) provider_name: String,
    pub(crate) context_window: u32,
    /// The `effort` option's values on this model, empty when it cannot reason.
    pub(crate) efforts: Vec<String>,
    /// The effort a session started on this model without naming one opens on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_effort: Option<String>,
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
    /// is left out. `opening` is the thinking a new session on a model opens on.
    pub(crate) fn new(
        specs: &[String],
        default: &Model,
        favorites: &[String],
        opening: impl Fn(&Model) -> ThinkingConfig,
    ) -> Self {
        let default_model = default.spec();
        let listed = specs.contains(&default_model);
        let providers = ProvidersConfig::load();
        let mut catalog = Self {
            models: (!listed)
                .then(|| CatalogModel::of(default, &providers, &opening))
                .into_iter()
                .chain(
                    specs
                        .iter()
                        .filter_map(|spec| Model::from_spec(spec).ok())
                        .map(|model| CatalogModel::of(&model, &providers, &opening)),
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
/// before then follows the models read. A change to the providers a hub
/// lends starts a new listing, which replaces what the earlier one listed.
/// A host that discovers models itself runs one listing at a time: changes
/// while one runs start a single listing once it ends.
#[derive(Default)]
pub(crate) struct ModelSpecs {
    specs: Vec<String>,
    reading: Reading,
    waiting: Vec<Queued>,
    discovery: Discovery,
    listing: Listing,
    /// What discovery found in the current listing, which its read settles with.
    found: Vec<String>,
    /// How many of the current listing's read and discovery still run.
    running: u8,
    /// Whether the providers changed while a listing ran.
    relist_asked: bool,
    /// Hears each change to the providers a hub lends, while it runs.
    follower: Option<Task<()>>,
}

/// What a front end that discovers the models itself tells its host of
/// each of its listings, through [`crate::AcpHost::models_listed`].
pub enum ListedModels {
    /// A listing started, whose models replace the earlier listing's.
    Started,
    /// Models the listing that started last found.
    Found(Vec<String>),
}

/// One listing of the models. What an earlier one reads or discovers once a
/// later one started is dropped.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Listing(u64);

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Reading {
    #[default]
    Unread,
    Running,
    Done,
}

impl ModelSpecs {
    pub(crate) fn new(discovery: Discovery) -> Self {
        Self {
            discovery,
            ..Self::default()
        }
    }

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

    pub(crate) fn discovers(&self) -> bool {
        self.discovery == Discovery::Live
    }

    pub(crate) fn listing(&self) -> Listing {
        self.listing
    }

    /// Whether `batch`, found in the current listing, added a model.
    pub(crate) fn merge(&mut self, batch: Vec<String>) -> bool {
        merge(&mut self.found, batch.iter().cloned());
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

    pub(crate) fn follow(&mut self, follower: Task<()>) {
        self.follower = Some(follower);
    }

    /// The listing a read starts for now, none when one ran already.
    fn begin_read(&mut self) -> Option<Listing> {
        (self.reading == Reading::Unread).then(|| {
            self.reading = Reading::Running;
            self.running += 1;
            self.listing
        })
    }

    /// The listing a discovery starts for now.
    fn begin_discovery(&mut self) -> Listing {
        self.running += 1;
        self.listing
    }

    /// Takes the end of `listing`'s discovery, unless a later listing started.
    fn end_discovery(&mut self, listing: Listing) {
        if listing == self.listing {
            self.running = self.running.saturating_sub(1);
        }
    }

    /// Starts a listing in place of the current one, answering it when a
    /// read must run for it, as one did for the current. With none yet, the
    /// first read lists what is there by then. A host that discovers models
    /// itself only notes the change while a listing runs, for
    /// [`ModelSpecs::take_relist`].
    fn relist(&mut self) -> Option<Listing> {
        if self.discovers() && self.running > 0 {
            self.relist_asked = true;
            return None;
        }
        self.listing = Listing(self.listing.0 + 1);
        self.found.clear();
        self.running = 0;
        (self.reading != Reading::Unread).then(|| {
            self.running += 1;
            self.listing
        })
    }

    /// Whether a listing asked for while the last one ran starts now that
    /// none runs.
    fn take_relist(&mut self) -> bool {
        self.running == 0 && mem::take(&mut self.relist_asked)
    }

    /// Takes `read` ahead of what discovery found meanwhile, in place of what
    /// an earlier listing listed, handing back the messages that waited for
    /// it. A read of an earlier listing settles nothing.
    fn settle(&mut self, listing: Listing, mut read: Vec<String>) -> Option<Vec<Queued>> {
        if listing != self.listing {
            return None;
        }
        merge(&mut read, self.found.iter().cloned());
        self.specs = read;
        self.reading = Reading::Done;
        self.running = self.running.saturating_sub(1);
        Some(self.take_waiting())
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
    fn of(
        model: &Model,
        providers: &ProvidersConfig,
        opening: impl Fn(&Model) -> ThinkingConfig,
    ) -> Self {
        let id = model.spec();
        let (provider, name) = split_spec(&id);
        let levels = effort_levels(model);
        Self {
            name: name.to_owned(),
            provider: provider.to_owned(),
            provider_name: provider_display_name(provider, providers),
            context_window: model.context_window,
            default_effort: current_effort(model, &opening(model), &levels)
                .map(ToString::to_string),
            efforts: levels.iter().map(ToString::to_string).collect(),
            fast: model.supports_fast(),
            favorite: false,
            id,
        }
    }
}

impl Server {
    /// Reads the models off the loop, unless a read ran already.
    pub(crate) fn read_models(&mut self) {
        if let Some(listing) = self.model_specs.begin_read() {
            self.spawn_read(listing);
        }
    }

    /// Lists the models again, as the providers a hub lends changed: a
    /// provider that came brings its models, and one that went takes its
    /// own along once the read lands. Until then the earlier list stands.
    pub(crate) fn relist_models(&mut self) {
        let Some(listing) = self.model_specs.relist() else {
            return;
        };
        if self.model_specs.discovers() {
            self.start_discovery();
        }
        self.spawn_read(listing);
    }

    /// Starts discovery for the current listing.
    pub(crate) fn start_discovery(&mut self) {
        discover_models(
            Arc::clone(&self.params.model_policy),
            self.events.clone(),
            self.model_specs.begin_discovery(),
        );
    }

    /// Takes the end of `listing`'s discovery, then lists again if the
    /// providers changed meanwhile.
    pub(crate) fn end_discovery(&mut self, listing: Listing) {
        self.model_specs.end_discovery(listing);
        self.relist_if_asked();
    }

    fn relist_if_asked(&mut self) {
        if self.model_specs.take_relist() {
            self.relist_models();
        }
    }

    fn spawn_read(&self, listing: Listing) {
        let provider_accounts = Arc::clone(&self.params.provider_accounts);
        let events = self.events.clone();
        smol::spawn(async move {
            let specs = smol::unblock(move || provider_accounts.model_specs()).await;
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::ModelsRead(listing, specs));
            }
        })
        .detach();
    }

    /// Takes the models read, then handles in order what waited for them.
    /// A list read again that changed is announced as discovery's is.
    pub(crate) fn settle_models(&mut self, listing: Listing, read: Vec<String>) {
        let listed = self
            .model_specs
            .is_read()
            .then(|| self.model_specs.get().to_vec());
        let Some(waiting) = self.model_specs.settle(listing, read) else {
            return;
        };
        if listed.is_some_and(|listed| listed != self.model_specs.get()) {
            self.announce_models();
        }
        for queued in waiting {
            self.handle_message(queued.from, queued.message);
        }
        self.relist_if_asked();
    }

    /// Takes what discovery found in `listing`, unless a later listing started.
    pub(crate) fn follow_discovery(&mut self, listing: Listing, batch: Vec<String>) {
        if listing == self.model_specs.listing() {
            self.refresh_models(batch);
        }
    }

    pub(crate) fn model_catalog(&self) -> ModelCatalog {
        ModelCatalog::new(
            self.model_specs.get(),
            &self.default_model,
            &self.favorites,
            |model| thinking_on_open(&self.params, || self.selection.clone(), model),
        )
    }

    /// Loads the levels last chosen per model off the loop, which lists them once loaded.
    pub(crate) fn load_selection(&self) {
        let storage = self.storage.clone();
        let events = self.events.clone();
        smol::spawn(async move {
            let selection = smol::unblock(move || SelectionPrefs::shared(&storage)).await;
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::SelectionLoaded(selection));
            }
        })
        .detach();
    }

    /// Takes the levels last chosen, telling every client when the efforts listed changed.
    pub(crate) fn follow_selection(&mut self, selection: Arc<SelectionPrefs>) {
        let listed = self.model_catalog();
        self.selection = Some(selection);
        if self.model_catalog() != listed {
            self.announce_catalog();
        }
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
    use caudra_providers::ThinkingSupport;
    use caudra_storage::model::toggle_favorite;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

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
    const DEFAULT_EFFORT_FIELD: &str = "defaultEffort";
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
            |_| ThinkingConfig::default(),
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

    fn listed<'a>(catalog: &'a Value, spec: &str) -> &'a Value {
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["id"] == spec)
            .unwrap()
    }

    #[test_case(false ; "remembered_for_the_model")]
    #[test_case(true ; "configured_over_what_was_remembered")]
    fn a_model_lists_the_effort_a_new_session_opens_on(configured: bool) {
        let (_temp, mut test) = listing_server();
        let levels = effort_levels(&Model::from_spec(OFFLINE_SPEC).unwrap());
        let [.., remembered, set] = levels.as_slice() else {
            panic!("the model declares two levels at least: {levels:?}");
        };
        let selection = SelectionPrefs::shared(&test.server.storage);
        selection.remember_thinking(OFFLINE_SPEC, remembered.clone().into());
        if configured {
            Arc::get_mut(&mut test.server.params).unwrap().thinking = Some(set.clone());
        }

        test.server.follow_selection(selection);
        test.server.handle_message(request(MODELS_LIST, json!({})));

        let expected = if configured { set } else { remembered };
        if !configured {
            let changed = test.next_message();
            assert_eq!(changed["method"], MODELS_CHANGED);
            assert_eq!(
                listed(&changed["params"], OFFLINE_SPEC)[DEFAULT_EFFORT_FIELD],
                expected.to_string()
            );
        }
        assert_eq!(
            listed(&test.awaited_message()["result"], OFFLINE_SPEC)[DEFAULT_EFFORT_FIELD],
            expected.to_string()
        );
    }

    #[test]
    fn a_model_that_cannot_reason_lists_no_default_effort() {
        let model = Model {
            thinking_override: Some(ThinkingSupport::No),
            ..Model::from_spec(OFFLINE_SPEC).unwrap()
        };

        let catalog = serde_json::to_value(ModelCatalog::new(&[], &model, &[], |_| {
            ThinkingConfig::default()
        }))
        .unwrap();

        assert!(catalog["models"][0].get(DEFAULT_EFFORT_FIELD).is_none());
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
        specs.settle(Listing::default(), vec![OFFLINE_SPEC.to_owned()]);

        assert!(specs.is_read());
        assert_eq!(specs.get(), [OFFLINE_SPEC, DISCOVERED_SPEC]);
    }

    /// A read that lands after a later listing started cannot put back what
    /// that listing no longer lists.
    #[test]
    fn a_read_of_an_earlier_listing_settles_nothing() {
        let mut specs = ModelSpecs::default();
        specs.set(vec![OFFLINE_SPEC.to_owned()]);
        let earlier = specs.listing();
        let later = specs.relist().unwrap();

        assert!(
            specs
                .settle(earlier, vec![DISCOVERED_SPEC.to_owned()])
                .is_none()
        );
        assert!(specs.settle(later, vec![OFFLINE_SPEC.to_owned()]).is_some());
        assert_eq!(specs.get(), [OFFLINE_SPEC]);
    }

    /// Changes heard while a listing reads and discovers start one more
    /// listing, once both ended, instead of one each.
    #[test]
    fn changes_while_a_listing_runs_start_one_listing_once_it_ends() {
        let mut specs = ModelSpecs::new(Discovery::Live);
        let first = specs.begin_discovery();
        assert_eq!(specs.begin_read(), Some(first));

        for _ in 0..3 {
            assert_eq!(specs.relist(), None);
        }
        specs.settle(first, vec![OFFLINE_SPEC.to_owned()]).unwrap();
        assert!(!specs.take_relist());
        specs.end_discovery(first);
        assert!(specs.take_relist());
        assert!(!specs.take_relist());

        let second = specs.relist().unwrap();
        assert_ne!(second, first);
        specs.begin_discovery();
        assert_eq!(specs.relist(), None);
    }

    /// The host of a front end that discovers models lists again as the
    /// front end starts a listing: what that listing finds before the read
    /// lands stays, and what the earlier one found goes.
    #[test]
    fn a_front_end_listing_replaces_what_its_earlier_one_found() {
        let mut test = TestServer::with_session();
        for listed in [
            ListedModels::Found(vec![FAST_SPEC.to_owned()]),
            ListedModels::Started,
            ListedModels::Found(vec![DISCOVERED_SPEC.to_owned()]),
        ] {
            assert!(
                test.server
                    .handle_incoming(Incoming::Listed(listed))
                    .is_continue()
            );
        }
        test.settle_next();

        assert_eq!(
            test.server.model_specs.get(),
            [OFFLINE_SPEC, DISCOVERED_SPEC]
        );
    }

    fn option_values(update: &Value) -> Vec<&str> {
        update["params"]["update"]["configOptions"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["options"].as_array().into_iter().flatten())
            .filter_map(|option| option["value"].as_str())
            .collect()
    }

    /// The providers a hub lends changed, so the models are listed again in
    /// place of what was listed, and each session and client hears of it.
    #[test_case(&[OFFLINE_SPEC], &[OFFLINE_SPEC, DISCOVERED_SPEC], true ; "a_lent_provider_appears")]
    #[test_case(&[OFFLINE_SPEC, DISCOVERED_SPEC], &[OFFLINE_SPEC], false ; "a_withdrawn_provider_leaves")]
    fn a_change_to_the_lent_providers_lists_the_models_again(
        before: &[&str],
        after: &[&str],
        listed: bool,
    ) {
        let mut test = TestServer::with_session();
        test.server
            .refresh_models(before.iter().map(|spec| (*spec).to_owned()).collect());
        while test.frames.try_recv().is_ok() {}
        test.provider_accounts.list(after);

        assert!(
            test.server
                .handle_incoming(Incoming::ProvidersChanged)
                .is_continue()
        );
        test.settle_next();

        let update = test.next_message();
        assert_eq!(
            option_values(&update).contains(&DISCOVERED_SPEC),
            listed,
            "{update}"
        );
        let changed = test.next_message();
        assert_eq!(changed["method"], MODELS_CHANGED);
        assert_eq!(
            ids(&changed["params"]).contains(&DISCOVERED_SPEC),
            listed,
            "{changed}"
        );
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
