use std::sync::Arc;

use arc_swap::ArcSwapOption;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use flume::{Receiver, TryRecvError};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use caudra_agent::pstack::roles::{Kind, Seat};
use caudra_config::ModelPolicy;
use caudra_config::decisions::DecisionEndpoint;
use caudra_config::embeddings::EmbeddingEndpoint;
use caudra_config::images::ImageSpec;
use caudra_config::named_endpoint::KeySource;
use caudra_config::providers::{ProvidersConfig, builtin_provider};
use caudra_grab::grab_scope;
use caudra_providers::endpoint_models::ListedModel;
use caudra_providers::images::{DiscoveredImages, ImageChoice};
use caudra_providers::model_registry::{self, Binding};
use caudra_providers::provider::{ProviderKind, provider_display_name};
use caudra_providers::{Model, ModelPurpose, catalog_display_name, dynamic};
use caudra_storage::active_endpoint::EndpointSelection;

use crate::components::docs_link::DocsTopic;
use crate::components::keybindings::key;
use crate::components::list_picker::{ListPicker, PickerAction, PickerItem};
use crate::components::tooltip::Tip;
use crate::components::{Hint, Overlay};
use crate::repaint::{Cadence, Dirty, Watch};

const HOME_TITLE: &str = " Models ";
const JOBS_SECTION: &str = "Jobs";
const TARGET_SECTION: &str = "Binding";
const DEFAULT_ROW: &str = "Default";
const DEFAULT_DETAIL: &str = "automatic resolution";
const SAME_PREFIX: &str = "Same as ";
const SAME_DETAIL: &str = "follow this job";
const SAVED_DETAIL: &str = "saved exact model";
const RECENT_SECTION: &str = "Recent";
const FAVORITES_SECTION: &str = "Favorites";
const FAVORITE_MARK: &str = "★";
const RECENT_MARK: &str = "↺";
const FREE_LABEL: &str = "Free";
const DETAIL_SEPARATOR: &str = " · ";
const LOADING_MODELS: &str = "Loading models...";
const NO_MATCHES: &str = "No matches";
const DEFAULT_BINDING: &str = "default";
const PINNED_BINDING: &str = "pinned";
const UNAVAILABLE_PREFIX: &str = "Unavailable: ";
const NOT_IN_SPACE: &str = "cannot be used in this space";
const JOB_KEY_PREFIX: &str = "@job:";
const PICKER_WIDTH_PERCENT: u16 = 90;
const UNBIND_LABEL: &str = "R";
const ENDPOINT_OFF: &str = "off";
const ENDPOINT_OFF_ROW: &str = "Off";
const ENDPOINT_ADD_DETAIL: &str = "opens /login";
const ENDPOINT_INVALID: &str = "invalid";
const ENDPOINT_FROM_HUB: &str = "from hub";
const ENDPOINT_KEY_PREFIX: &str = "key: ";
const DECISION_LABELS: EndpointLabels = EndpointLabels {
    row: "Decisions",
    title: " Models · Decisions ",
    section: "Decision endpoint",
    off_detail: "no endpoint screens tool calls",
    add_row: "Add decision endpoint…",
    spec_prefix: "@decision:",
};
const EMBEDDING_LABELS: EndpointLabels = EndpointLabels {
    row: "Embeddings",
    title: " Models · Embeddings ",
    section: "Embedding endpoint",
    off_detail: "no endpoint embeds text",
    add_row: "Add embedding endpoint…",
    spec_prefix: "@embedding:",
};
const IMAGES_ROW: &str = "Images";
const IMAGES_TITLE: &str = " Models · Images ";
const IMAGES_SECTION: &str = "Image model";
const IMAGES_DEFAULT_ROW: &str = "Default";
const IMAGES_DEFAULT_SUFFIX: &str = "default";
const IMAGES_PICKED_SUFFIX: &str = "picked";
const IMAGES_DEFAULT_DETAIL: &str = "[images] model, else the first backend with a credential";
const IMAGE_NO_CREDENTIAL: &str = "no credential: ";
const LISTING_MODELS: &str = "· listing models… ";
const MODELS_NOT_LISTED: &str = "models not listed: ";
const ENDPOINT_MODELS: &str = " models";
const ENDPOINT_OTHER_MODELS: &str = " other models";
const IMAGE_SPEC_PREFIX: &str = "@image:";
const PSTACK_TITLE_PREFIX: &str = " pstack › ";
const PSTACK_SEAT: &str = " seat ";
const PSTACK_NEW_SEAT: &str = " new seat";
const PSTACK_SECTION: &str = "Seat";
const INHERIT_ROW: &str = "inherit";
const INHERIT_DETAIL: &str =
    "omit model and thinking: the profile's subagent_model, else the Subagent model";
const INHERIT_SPEC: &str = "@inherit";
const TASK_TITLE_PREFIX: &str = " Models · task ";

fn home_footer_line() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "select/open"),
        Hint::bind(key::TOGGLE_FAVORITE, "favorite"),
        Hint::bind(key::ESC, "close"),
    ]
}

fn assignment_footer_line() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "assign"),
        Hint::bind(key::TOGGLE_FAVORITE, "favorite"),
        Hint::char(UNBIND_LABEL, "unbind"),
        Hint::bind(key::ESC, "back"),
    ]
}

fn pstack_footer_line() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "assign"),
        Hint::bind(key::TOGGLE_FAVORITE, "favorite"),
        Hint::char(UNBIND_LABEL, "auto"),
        Hint::bind(key::ESC, "back"),
    ]
}

fn task_footer_line() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, "switch"),
        Hint::bind(key::TOGGLE_FAVORITE, "favorite"),
        Hint::bind(key::ESC, "close"),
    ]
}

fn task_title(task_name: &str) -> String {
    format!("{TASK_TITLE_PREFIX}{task_name} ")
}

/// The Decisions, Images and Embeddings pages: one choice, then back.
fn use_footer_line() -> Vec<Hint> {
    vec![Hint::bind(key::ENTER, "use"), Hint::bind(key::ESC, "back")]
}

fn is_reset_key(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('R') => key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT,
        KeyCode::Char('r') => key.modifiers == KeyModifiers::SHIFT,
        _ => false,
    }
}

pub enum ModelPickerAction {
    Consumed,
    Select(String),
    /// A model for the task the picker was opened on, not the session.
    SelectForTask {
        task_id: String,
        spec: String,
    },
    Bind(ModelPurpose, Binding),
    Unbind(ModelPurpose),
    ToggleFavorite(String),
    /// The endpoint to screen with, `None` for off.
    SelectDecision(Option<EndpointSelection>),
    /// Runs this machine's own `endpoint` on another of its server's models,
    /// and makes it the one in use.
    SelectDecisionModel {
        endpoint: String,
        model: ListedModel,
    },
    AddDecisionEndpoint,
    /// The embedding endpoint to make active, `None` for off.
    SelectEmbedding(Option<EndpointSelection>),
    SelectEmbeddingModel {
        endpoint: String,
        model: ListedModel,
    },
    AddEmbeddingEndpoint,
    /// The image model to run, `None` for the default.
    SelectImage(Option<ImageSpec>),
    /// A pstack kind's seat, `seat: None` for a new one.
    AssignPstack {
        kind: Kind,
        seat: Option<usize>,
        value: Seat,
    },
    /// Returns a pstack kind to auto.
    ClearPstack(Kind),
    Close,
    Copy(String),
}

/// What a page shows of a named endpoint that resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSummary {
    pub name: String,
    pub protocol: &'static str,
    pub model: String,
    pub host: String,
    /// Whether the managing hub lends it.
    pub lent: bool,
}

impl EndpointSummary {
    pub fn decision(endpoint: &DecisionEndpoint) -> Self {
        Self {
            name: endpoint.name.clone(),
            protocol: endpoint.protocol.as_str(),
            model: endpoint.model.clone(),
            host: endpoint.base_url.authority().to_owned(),
            lent: endpoint.lent,
        }
    }

    pub fn embedding(endpoint: &EmbeddingEndpoint) -> Self {
        Self {
            name: endpoint.name.clone(),
            protocol: endpoint.protocol.as_str(),
            model: endpoint.model.clone(),
            host: endpoint.base_url.authority().to_owned(),
            lent: endpoint.lent,
        }
    }
}

/// One `[decisions.<name>]` or `[embeddings.<name>]` table, or an endpoint
/// the managing hub lends, as its page lists it, read once when the page
/// opens.
pub struct EndpointChoice {
    pub name: String,
    /// Why it cannot be used, shown in place of its details.
    pub endpoint: Result<EndpointSummary, String>,
    pub key: Option<KeySource>,
    /// The hub that lends it, `None` for one of this machine's own.
    pub hub: Option<String>,
}

impl EndpointChoice {
    fn selection(&self) -> EndpointSelection {
        match &self.hub {
            Some(hub) => EndpointSelection::Hub {
                hub: hub.clone(),
                name: self.name.clone(),
            },
            None => EndpointSelection::Own(self.name.clone()),
        }
    }
}

/// What the server of this machine's own endpoint `name` lists for the
/// endpoint's class, or why it did not.
pub struct EndpointModels {
    pub name: String,
    pub listed: Result<Vec<ListedModel>, String>,
}

type ChoiceSource = Box<dyn Fn() -> Vec<EndpointChoice>>;
type ActiveSource = Box<dyn Fn() -> Option<EndpointSummary>>;
type ImageSource = Box<dyn Fn() -> Vec<ImageChoice>>;
type ModelsSource = Box<dyn Fn(EndpointClass, Vec<String>) -> Receiver<EndpointModels>>;
type DiscoveredSource = Box<dyn Fn() -> Receiver<DiscoveredImages>>;
type ImagePickSource = Box<dyn Fn() -> Option<ImageSpec>>;

/// A class of named endpoints with a page of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointClass {
    Decisions,
    Embeddings,
}

struct EndpointLabels {
    row: &'static str,
    title: &'static str,
    section: &'static str,
    off_detail: &'static str,
    add_row: &'static str,
    spec_prefix: &'static str,
}

impl EndpointClass {
    const fn labels(self) -> &'static EndpointLabels {
        match self {
            Self::Decisions => &DECISION_LABELS,
            Self::Embeddings => &EMBEDDING_LABELS,
        }
    }

    fn select(self, selection: Option<EndpointSelection>) -> ModelPickerAction {
        match self {
            Self::Decisions => ModelPickerAction::SelectDecision(selection),
            Self::Embeddings => ModelPickerAction::SelectEmbedding(selection),
        }
    }

    fn select_model(self, endpoint: String, model: ListedModel) -> ModelPickerAction {
        match self {
            Self::Decisions => ModelPickerAction::SelectDecisionModel { endpoint, model },
            Self::Embeddings => ModelPickerAction::SelectEmbeddingModel { endpoint, model },
        }
    }

    fn add(self) -> ModelPickerAction {
        match self {
            Self::Decisions => ModelPickerAction::AddDecisionEndpoint,
            Self::Embeddings => ModelPickerAction::AddEmbeddingEndpoint,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndpointRow {
    /// The Home row that opens the class's page.
    Menu,
    Off,
    Endpoint(EndpointSelection),
    Add,
    /// Another model of this machine's own endpoint `endpoint`.
    Model {
        endpoint: String,
        model: ListedModel,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ImageRow {
    /// The Home row that opens the Images page.
    Menu,
    Default,
    Model(ImageSpec),
}

struct ModelEntry {
    spec: String,
    id: String,
    provider_display: String,
    suffix: Option<String>,
    detail: String,
    search_text: String,
    claimed_by: Vec<ModelPurpose>,
    binds: Option<Binding>,
    job: Option<ModelPurpose>,
    endpoint: Option<(EndpointClass, EndpointRow)>,
    image: Option<ImageRow>,
    selected: bool,
    free: bool,
    mark: Option<&'static str>,
}

impl ModelEntry {
    fn rebuild_search_text(&mut self) {
        self.search_text = format!(
            "{} {} {} {} {}",
            self.id,
            self.spec,
            self.provider_display,
            self.suffix.as_deref().unwrap_or_default(),
            self.detail
        );
    }

    fn with_search_text(mut self) -> Self {
        self.rebuild_search_text();
        self
    }

    fn identity(&self) -> RowIdentity {
        if let Some((class, row)) = &self.endpoint {
            return RowIdentity::Endpoint(*class, row.clone());
        }
        if let Some(row) = &self.image {
            return RowIdentity::Image(row.clone());
        }
        if let Some(purpose) = self.job {
            return RowIdentity::Job(purpose);
        }
        if self.suffix.is_some() {
            return RowIdentity::Shortlisted {
                section: self.provider_display.clone(),
                spec: self.spec.clone(),
            };
        }
        match &self.binds {
            Some(Binding::Same(target)) => RowIdentity::Binding(Some(*target)),
            Some(Binding::Exact(_)) => RowIdentity::ExactModel(self.spec.clone()),
            None => RowIdentity::Binding(None),
        }
    }
}

impl PickerItem for ModelEntry {
    fn label(&self) -> &str {
        &self.id
    }

    fn search_text(&self) -> &str {
        &self.search_text
    }

    fn suffix(&self) -> Option<&str> {
        self.suffix.as_deref()
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.detail)
    }

    fn section(&self) -> Option<&str> {
        Some(self.provider_display.as_str())
    }

    fn is_highlighted(&self) -> bool {
        !self.claimed_by.is_empty() || self.selected
    }

    fn mark(&self) -> Option<&str> {
        self.mark
    }
}

fn title_for(purpose: ModelPurpose) -> String {
    format!(" Models · {} ", purpose.label())
}

fn pstack_title(kind: Kind, seat: Option<usize>) -> String {
    let seat = match (kind.is_list(), seat) {
        (false, _) => String::new(),
        (true, Some(seat)) => format!("{PSTACK_SEAT}{}", seat + 1),
        (true, None) => PSTACK_NEW_SEAT.to_owned(),
    };
    format!("{PSTACK_TITLE_PREFIX}{}{seat} ", kind.label())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerPage {
    Home,
    Job(ModelPurpose),
    /// A pstack kind's seat from `/settings`, `seat: None` for a new one.
    Pstack {
        kind: Kind,
        seat: Option<usize>,
    },
    Endpoints(EndpointClass),
    Images,
    /// Plain models for one task, which the picker's `task_id` names.
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowIdentity {
    Job(ModelPurpose),
    Endpoint(EndpointClass, EndpointRow),
    Image(ImageRow),
    Binding(Option<ModelPurpose>),
    /// A row in Favorites or Recent, told apart by section because a model can
    /// sit in either.
    Shortlisted {
        section: String,
        spec: String,
    },
    ExactModel(String),
}

impl RowIdentity {
    fn model_spec(&self) -> Option<&str> {
        match self {
            Self::Shortlisted { spec, .. } | Self::ExactModel(spec) => Some(spec),
            Self::Job(_) | Self::Endpoint(..) | Self::Image(_) | Self::Binding(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectionAnchor {
    page: PickerPage,
    row: RowIdentity,
}

pub struct ModelPicker {
    picker: ListPicker<ModelEntry>,
    models: Arc<ArcSwapOption<Vec<String>>>,
    available: Watch<Vec<String>>,
    recents: Vec<String>,
    favorites: Vec<String>,
    current_model: Option<Model>,
    model_policy: Option<ModelPolicy>,
    page: PickerPage,
    binding: Option<Binding>,
    /// The model the pstack seat runs on now, `None` for inherit or a new seat.
    pstack_model: Option<String>,
    task_id: Option<String>,
    needs_rebuild: bool,
    anchor: Option<SelectionAnchor>,
    active_decision: Option<EndpointSummary>,
    active_embedding: Option<EndpointSummary>,
    /// The endpoints of the class whose page is open.
    endpoint_choices: Vec<EndpointChoice>,
    endpoint_models: Vec<EndpointModels>,
    endpoint_listing: Option<Receiver<EndpointModels>>,
    models_source: ModelsSource,
    decision_source: ChoiceSource,
    embedding_source: ChoiceSource,
    active_embedding_source: ActiveSource,
    image_picked: Option<ImageSpec>,
    image_choices: Vec<ImageChoice>,
    image_listing: Option<Receiver<DiscoveredImages>>,
    discovered_source: DiscoveredSource,
    image_source: ImageSource,
    image_pick_source: ImagePickSource,
}

impl ModelPicker {
    pub fn new(models: Arc<ArcSwapOption<Vec<String>>>) -> Self {
        Self {
            picker: ListPicker::new()
                .with_relevance_order()
                .with_width_percent(PICKER_WIDTH_PERCENT)
                .with_footer_builder(home_footer_line)
                .with_marks(),
            models,
            available: Watch::default(),
            recents: Vec::new(),
            favorites: Vec::new(),
            current_model: None,
            model_policy: None,
            page: PickerPage::Home,
            binding: None,
            pstack_model: None,
            task_id: None,
            needs_rebuild: false,
            anchor: None,
            active_decision: None,
            active_embedding: None,
            endpoint_choices: Vec::new(),
            endpoint_models: Vec::new(),
            endpoint_listing: None,
            models_source: Box::new(|_, _| flume::bounded(1).1),
            decision_source: Box::new(Vec::new),
            embedding_source: Box::new(Vec::new),
            active_embedding_source: Box::new(|| None),
            image_picked: None,
            image_choices: Vec::new(),
            image_listing: None,
            discovered_source: Box::new(|| flume::bounded(1).1),
            image_source: Box::new(Vec::new),
            image_pick_source: Box::new(|| None),
        }
    }

    /// Where the Decisions page reads its endpoints from when it opens.
    pub fn with_decision_source(
        mut self,
        source: impl Fn() -> Vec<EndpointChoice> + 'static,
    ) -> Self {
        self.decision_source = Box::new(source);
        self
    }

    /// Where the Embeddings page reads its endpoints when it opens, and where
    /// every open reads the active one.
    pub fn with_embedding_source(
        mut self,
        choices: impl Fn() -> Vec<EndpointChoice> + 'static,
        active: impl Fn() -> Option<EndpointSummary> + 'static,
    ) -> Self {
        self.embedding_source = Box::new(choices);
        self.active_embedding_source = Box::new(active);
        self
    }

    /// The endpoint just made active, so the open page shows it at once.
    pub fn set_active_embedding(&mut self, active: Option<EndpointSummary>) {
        self.active_embedding = active;
        if self.picker.is_open() {
            self.rebuild();
        }
    }

    /// Where the Images page reads its models when it opens, and where every
    /// open reads the model picked there.
    /// Where the models the endpoints named list come from, each as it
    /// answers.
    pub fn with_models_source(
        mut self,
        source: impl Fn(EndpointClass, Vec<String>) -> Receiver<EndpointModels> + 'static,
    ) -> Self {
        self.models_source = Box::new(source);
        self
    }

    /// Where the image models beyond [`Self::with_image_source`]'s come from.
    pub fn with_discovered_images(
        mut self,
        source: impl Fn() -> Receiver<DiscoveredImages> + 'static,
    ) -> Self {
        self.discovered_source = Box::new(source);
        self
    }

    pub fn with_image_source(
        mut self,
        choices: impl Fn() -> Vec<ImageChoice> + 'static,
        picked: impl Fn() -> Option<ImageSpec> + 'static,
    ) -> Self {
        self.image_source = Box::new(choices);
        self.image_pick_source = Box::new(picked);
        self
    }

    /// The model just picked, so the open page shows it at once.
    pub fn set_image_pick(&mut self, spec: Option<ImageSpec>) {
        self.image_picked = spec;
        if self.picker.is_open() {
            self.rebuild();
        }
    }

    pub fn set_recents(&mut self, recents: Vec<String>) {
        self.recents = recents;
        self.needs_rebuild = true;
    }

    /// Rebuilds at once rather than on the next tick, because the user just
    /// toggled one and is looking at the row.
    pub fn set_favorites(&mut self, favorites: Vec<String>) {
        self.favorites = favorites;
        if self.picker.is_open() {
            self.rebuild();
        }
    }

    pub fn favorites(&self) -> &[String] {
        &self.favorites
    }

    /// `active_decision` is the endpoint the session screens with, `None`
    /// while decisions are off.
    pub fn open(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        active_decision: Option<DecisionEndpoint>,
    ) {
        self.current_model = Some(current_model.clone());
        self.model_policy = Some(model_policy.clone());
        self.active_decision = active_decision.as_ref().map(EndpointSummary::decision);
        self.active_embedding = (self.active_embedding_source)();
        self.image_picked = (self.image_pick_source)();
        self.task_id = None;
        self.anchor = None;
        self.needs_rebuild = false;
        let _ = self.available.poll(self.models.load_full());
        self.sync_empty_text();
        self.open_home_page();
    }

    pub fn open_purpose(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        active_decision: Option<DecisionEndpoint>,
        purpose: ModelPurpose,
    ) {
        self.open(current_model, model_policy, active_decision);
        if purpose != ModelPurpose::Chat {
            self.open_job_page(purpose);
        }
    }

    /// The page that picks a pstack kind's seat: `seat: None` adds one, and `model` is the one
    /// the seat runs on now, which the cursor starts on.
    pub fn open_pstack(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        active_decision: Option<DecisionEndpoint>,
        kind: Kind,
        seat: Option<usize>,
        model: Option<String>,
    ) {
        self.open(current_model, model_policy, active_decision);
        self.page = PickerPage::Pstack { kind, seat };
        self.binding = None;
        self.pstack_model = model;
        self.picker.set_footer_builder(pstack_footer_line);
        let entries = self.load_entries();
        self.picker.open(entries, pstack_title(kind, seat));
        self.preselect_page();
        self.capture_anchor();
    }

    /// Only models, for the task `task_id`, with the cursor on the one it runs on.
    pub fn open_task(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        task_id: String,
        task_name: &str,
    ) {
        self.open(current_model, model_policy, None);
        self.page = PickerPage::Task;
        self.task_id = Some(task_id);
        self.picker.set_footer_builder(task_footer_line);
        let entries = self.load_entries();
        self.picker.open(entries, task_title(task_name));
        self.preselect_page();
        self.capture_anchor();
    }

    pub fn open_decisions(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        active_decision: Option<DecisionEndpoint>,
    ) {
        self.open(current_model, model_policy, active_decision);
        self.open_endpoints_page(EndpointClass::Decisions);
    }

    pub fn open_images(
        &mut self,
        current_model: &Model,
        model_policy: &ModelPolicy,
        active_decision: Option<DecisionEndpoint>,
    ) {
        self.open(current_model, model_policy, active_decision);
        self.open_images_page();
    }

    fn open_home_page(&mut self) {
        self.page = PickerPage::Home;
        self.binding = None;
        self.endpoint_listing = None;
        self.image_listing = None;
        self.picker.set_info_text(None);
        self.picker.set_footer_builder(home_footer_line);
        let entries = self.load_entries();
        self.picker.open(entries, HOME_TITLE);
        self.preselect_page();
        self.capture_anchor();
    }

    fn open_job_page(&mut self, purpose: ModelPurpose) {
        self.page = PickerPage::Job(purpose);
        self.binding = model_registry::binding(purpose);
        self.anchor = None;
        self.picker.set_footer_builder(assignment_footer_line);
        let entries = self.load_entries();
        self.picker.open(entries, title_for(purpose));
        self.preselect_page();
        self.capture_anchor();
    }

    fn open_endpoints_page(&mut self, class: EndpointClass) {
        self.page = PickerPage::Endpoints(class);
        self.binding = None;
        self.anchor = None;
        self.endpoint_choices = match class {
            EndpointClass::Decisions => (self.decision_source)(),
            EndpointClass::Embeddings => (self.embedding_source)(),
        };
        let own: Vec<String> = self
            .endpoint_choices
            .iter()
            .filter(|choice| choice.hub.is_none() && choice.endpoint.is_ok())
            .map(|choice| choice.name.clone())
            .collect();
        self.endpoint_models.clear();
        self.endpoint_listing = (!own.is_empty()).then(|| (self.models_source)(class, own));
        self.picker.set_footer_builder(use_footer_line);
        self.sync_empty_text();
        let entries = self.load_entries();
        let title = page_title(class.labels().title, self.endpoint_listing.is_some());
        self.picker.open(entries, title);
        self.preselect_page();
        self.capture_anchor();
    }

    fn open_images_page(&mut self) {
        self.page = PickerPage::Images;
        self.binding = None;
        self.anchor = None;
        self.image_choices = (self.image_source)();
        self.image_listing = Some((self.discovered_source)());
        self.picker.set_footer_builder(use_footer_line);
        self.sync_empty_text();
        let entries = self.load_entries();
        self.picker.open(entries, page_title(IMAGES_TITLE, true));
        self.preselect_page();
        self.capture_anchor();
    }

    /// Home again, with the cursor back on the row the page was opened from.
    fn return_home(&mut self, from: impl Fn(&ModelEntry) -> bool) {
        self.anchor = None;
        self.open_home_page();
        self.sync_empty_text();
        self.picker.select_item_by(from);
        self.capture_anchor();
    }

    fn select_current_model_row(&mut self) {
        if !self.picker.is_open() {
            self.open_home_page();
        }
        if let Some(spec) = self.current_model.as_ref().map(Model::spec) {
            self.preselect_spec(&spec);
            self.capture_anchor();
        }
    }

    /// Providers fetch their model lists in the background and drop them into
    /// a shared slot, which wakes nothing. An open picker has to notice on its
    /// own, so `App::tick` polls this instead of [`Self::view`] reading the
    /// slot mid render.
    pub fn refresh(&mut self) -> Dirty {
        if !self.picker.is_open() {
            return Dirty::NO;
        }
        let arrived = self.available.poll(self.models.load_full());
        let listed = self.take_endpoint_models() | self.take_discovered_images();
        if (arrived | listed) == Dirty::NO && !self.needs_rebuild {
            return Dirty::NO;
        }
        self.rebuild();
        Dirty::YES
    }

    fn take_endpoint_models(&mut self) -> Dirty {
        let (Some(listing), PickerPage::Endpoints(class)) = (&self.endpoint_listing, self.page)
        else {
            return Dirty::NO;
        };
        let known = self.endpoint_models.len();
        let ended = loop {
            match listing.try_recv() {
                Ok(models) => self.endpoint_models.push(models),
                Err(error) => break error == TryRecvError::Disconnected,
            }
        };
        if ended {
            self.endpoint_listing = None;
            self.picker.set_title(class.labels().title);
        }
        Dirty::from(ended || self.endpoint_models.len() > known)
    }

    fn take_discovered_images(&mut self) -> Dirty {
        let Some(listing) = &self.image_listing else {
            return Dirty::NO;
        };
        let discovered = match listing.try_recv() {
            Ok(discovered) => discovered,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Disconnected) => DiscoveredImages::default(),
        };
        self.image_listing = None;
        self.picker.set_title(IMAGES_TITLE);
        merge_discovered(&mut self.image_choices, discovered.choices);
        let failures: Vec<String> = discovered
            .failures
            .iter()
            .map(|(backend, error)| format!("{MODELS_NOT_LISTED}{backend}: {error}"))
            .collect();
        self.picker
            .set_info_text((!failures.is_empty()).then(|| failures.join("\n")));
        Dirty::YES
    }

    fn rebuild(&mut self) {
        self.needs_rebuild = false;
        if let PickerPage::Job(purpose) = self.page {
            self.binding = model_registry::binding(purpose);
        }
        self.sync_empty_text();
        let entries = self.load_entries();
        self.picker.replace_items(entries);
        if !self.restore_anchor() {
            self.preselect_page();
        }
        self.capture_anchor();
    }

    fn sync_empty_text(&mut self) {
        let models_listed = self.available.get().is_some()
            || matches!(self.page, PickerPage::Endpoints(_) | PickerPage::Images);
        self.picker.set_empty_text(if models_listed {
            NO_MATCHES
        } else {
            LOADING_MODELS
        });
    }

    fn load_entries(&self) -> Vec<ModelEntry> {
        let specs = self.available.get();
        let current_spec = self
            .current_model
            .as_ref()
            .map(Model::spec)
            .unwrap_or_default();
        let mut entries = match self.page {
            PickerPage::Home => self.job_entries(),
            PickerPage::Job(purpose) => binding_entries(purpose),
            PickerPage::Pstack { .. } => vec![inherit_entry()],
            PickerPage::Task => Vec::new(),
            PickerPage::Endpoints(class) => return self.endpoint_entries(class),
            PickerPage::Images => return self.image_entries(),
        };
        for entry in &mut entries {
            self.mark_selection(entry, &current_spec);
        }

        let providers = ProvidersConfig::load();
        let favorites = self.shortlist(
            &self.favorites,
            FAVORITES_SECTION,
            &current_spec,
            &providers,
        );
        let recents = self.shortlist(
            self.recents
                .iter()
                .filter(|spec| !self.favorites.contains(spec)),
            RECENT_SECTION,
            &current_spec,
            &providers,
        );
        let shortlisted = |spec: &str| {
            favorites
                .iter()
                .chain(&recents)
                .any(|entry| entry.spec == spec)
        };
        let mut full: Vec<ModelEntry> = specs
            .map(|s| {
                s.iter()
                    .filter_map(|spec| {
                        let mut entry = parse_model_entry(spec, &providers)?;
                        self.mark_selection(&mut entry, &current_spec);
                        Some(entry)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !current_spec.is_empty()
            && !shortlisted(&current_spec)
            && !full.iter().any(|entry| entry.spec == current_spec)
            && let Some(mut current) = parse_model_entry(&current_spec, &providers)
        {
            self.mark_selection(&mut current, &current_spec);
            full.push(current);
        }
        sort_models(&mut full);
        if matches!(self.page, PickerPage::Job(_))
            && let Some(spec) = self.bound_spec()
            && !shortlisted(spec)
            && !full.iter().any(|entry| entry.spec == spec)
        {
            entries.push(saved_binding_entry(spec));
        }
        entries.extend(favorites);
        entries.extend(recents);
        entries.extend(full);
        for entry in &mut entries {
            if entry.job.is_none() && matches!(entry.binds, Some(Binding::Exact(_))) {
                entry.mark = self.mark_for(&entry.spec);
            }
        }
        entries
    }

    /// Rows for a section of hand-picked models: each names its provider as a
    /// suffix, since the section header no longer does.
    fn shortlist<'a>(
        &self,
        specs: impl IntoIterator<Item = &'a String>,
        section: &str,
        current_spec: &str,
        providers: &ProvidersConfig,
    ) -> Vec<ModelEntry> {
        specs
            .into_iter()
            .filter_map(|spec| {
                let mut entry = parse_model_entry(spec, providers)?;
                self.mark_selection(&mut entry, current_spec);
                entry.suffix = Some(std::mem::take(&mut entry.provider_display));
                entry.provider_display = section.to_string();
                entry.rebuild_search_text();
                Some(entry)
            })
            .collect()
    }

    fn mark_for(&self, spec: &str) -> Option<&'static str> {
        let listed = |specs: &[String]| specs.iter().any(|listed| listed == spec);
        if listed(&self.favorites) {
            Some(FAVORITE_MARK)
        } else if listed(&self.recents) {
            Some(RECENT_MARK)
        } else {
            None
        }
    }

    fn job_entries(&self) -> Vec<ModelEntry> {
        let (Some(current_model), Some(model_policy)) =
            (self.current_model.as_ref(), self.model_policy.as_ref())
        else {
            return Vec::new();
        };
        ModelPurpose::ALL
            .into_iter()
            .map(|purpose| job_entry(purpose, current_model, model_policy))
            .chain([
                endpoint_menu_entry(EndpointClass::Decisions, self.active_decision.as_ref()),
                images_menu_entry(self.image_picked.as_ref()),
                endpoint_menu_entry(EndpointClass::Embeddings, self.active_embedding.as_ref()),
            ])
            .collect()
    }

    fn active_endpoint(&self, class: EndpointClass) -> Option<&EndpointSummary> {
        match class {
            EndpointClass::Decisions => self.active_decision.as_ref(),
            EndpointClass::Embeddings => self.active_embedding.as_ref(),
        }
    }

    /// Default, then every model of every backend, signed-in backends first.
    /// The picked model, or Default when none is, is the selected row.
    fn image_entries(&self) -> Vec<ModelEntry> {
        let default = image_entry(
            ImageRow::Default,
            IMAGES_DEFAULT_ROW,
            IMAGES_SECTION,
            None,
            IMAGES_DEFAULT_DETAIL.into(),
            self.image_picked.is_none(),
        );
        let models = self.image_choices.iter().map(|choice| {
            let selected = self.image_picked.as_ref() == Some(&choice.spec);
            image_choice_entry(choice, selected)
        });
        std::iter::once(default).chain(models).collect()
    }

    /// Off, every configured endpoint in name order, the row that adds one,
    /// then the other models each endpoint's server lists. The active choice
    /// is the selected row.
    fn endpoint_entries(&self, class: EndpointClass) -> Vec<ModelEntry> {
        let labels = class.labels();
        let active = self.active_endpoint(class);
        let off = endpoint_entry(
            class,
            EndpointRow::Off,
            ENDPOINT_OFF_ROW,
            None,
            labels.off_detail.into(),
            active.is_none(),
        );
        let endpoints = self.endpoint_choices.iter().map(|choice| {
            let selected = active.is_some_and(|active| {
                active.name == choice.name && active.lent == choice.hub.is_some()
            });
            let not_listed = self
                .models_of(choice)
                .and_then(|models| models.listed.as_ref().err());
            endpoint_choice_entry(class, choice, not_listed.map(String::as_str), selected)
        });
        let add = endpoint_entry(
            class,
            EndpointRow::Add,
            labels.add_row,
            None,
            ENDPOINT_ADD_DETAIL.into(),
            false,
        );
        let models = self.endpoint_choices.iter().flat_map(|choice| {
            let current = choice
                .endpoint
                .as_ref()
                .map_or("", |endpoint| &endpoint.model);
            self.models_of(choice)
                .and_then(|models| models.listed.as_deref().ok())
                .unwrap_or_default()
                .iter()
                .filter(move |model| model.id != current)
                .map(move |model| endpoint_model_entry(class, &choice.name, model))
        });
        std::iter::once(off)
            .chain(endpoints)
            .chain([add])
            .chain(models)
            .collect()
    }

    /// A lent endpoint has none, even beside an own one of the same name.
    fn models_of(&self, choice: &EndpointChoice) -> Option<&EndpointModels> {
        self.endpoint_models
            .iter()
            .find(|models| choice.hub.is_none() && models.name == choice.name)
    }

    fn mark_selection(&self, entry: &mut ModelEntry, current_spec: &str) {
        entry.selected = match self.page {
            PickerPage::Home | PickerPage::Task => {
                entry.job.is_none() && entry.spec == current_spec
            }
            PickerPage::Job(_) => entry.job.is_none() && entry.binds == self.binding,
            PickerPage::Pstack { seat, .. } => match &self.pstack_model {
                Some(model) => entry.spec == *model,
                None => seat.is_some() && entry.spec == INHERIT_SPEC,
            },
            PickerPage::Endpoints(_) | PickerPage::Images => false,
        };
    }

    fn bound_spec(&self) -> Option<&str> {
        match &self.binding {
            Some(Binding::Exact(spec)) => Some(spec),
            _ => None,
        }
    }

    fn preselect_page(&mut self) {
        match self.page {
            // Favorites are what the picker is opened for most of the time, so
            // the cursor starts there rather than above every job row.
            PickerPage::Home => {
                let current = self.current_model.as_ref().map(Model::spec);
                let favorite = |entry: &ModelEntry| entry.section() == Some(FAVORITES_SECTION);
                let current_favorite = |entry: &ModelEntry| {
                    favorite(entry) && current.as_deref() == Some(entry.spec.as_str())
                };
                if !self.picker.select_item_by(current_favorite)
                    && !self.picker.select_item_by(favorite)
                {
                    self.picker
                        .select_item_by(|entry| entry.job == Some(ModelPurpose::Chat));
                }
            }
            PickerPage::Job(_) | PickerPage::Endpoints(_) | PickerPage::Images => {
                if let Some(spec) = self.bound_spec().map(str::to_owned) {
                    self.preselect_spec(&spec);
                } else {
                    self.picker.select_item_by(|entry| entry.selected);
                }
            }
            PickerPage::Pstack { .. } => match self.pstack_model.clone() {
                Some(model) => self.preselect_spec(&model),
                None => {
                    self.picker.select_item_by(|entry| entry.selected);
                }
            },
            PickerPage::Task => {
                if let Some(spec) = self.current_model.as_ref().map(Model::spec) {
                    self.preselect_spec(&spec);
                }
            }
        }
    }

    fn preselect_spec(&mut self, spec: &str) {
        if !self
            .picker
            .select_item_by(|entry| entry.spec == spec && entry.suffix().is_none())
        {
            self.picker.select_item_by(|entry| entry.spec == spec);
        }
    }

    pub fn is_open(&self) -> bool {
        self.picker.is_open()
    }

    pub fn close(&mut self) {
        self.picker.close();
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.picker.contains(pos)
    }

    pub fn scroll(&mut self, delta: i32) {
        self.picker.scroll(delta);
        self.capture_anchor();
    }

    fn track_anchor<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let result = f(self);
        self.capture_anchor();
        result
    }

    fn capture_anchor(&mut self) {
        self.anchor = self.picker.selected_item().map(|entry| SelectionAnchor {
            page: self.page,
            row: entry.identity(),
        });
    }

    fn restore_anchor(&mut self) -> bool {
        let Some(anchor) = self
            .anchor
            .clone()
            .filter(|anchor| anchor.page == self.page)
        else {
            return false;
        };
        if self
            .picker
            .select_item_by(|entry| entry.identity() == anchor.row)
        {
            return true;
        }
        // A toggle moves a model between Favorites and Recent, and the
        // selection follows it to its first row that is still listed.
        let Some(spec) = anchor.row.model_spec() else {
            return false;
        };
        self.picker
            .select_item_by(|entry| entry.job.is_none() && entry.spec == spec)
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        self.handle_text(text, true)
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        self.track_anchor(|p| p.picker.handle_text(text, paste))
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ModelPickerAction {
        self.track_anchor(|p| p.handle_key_inner(key))
    }

    pub(crate) fn text_key(&self, key: Option<KeyEvent>) -> bool {
        !(key.is_some_and(is_reset_key)
            && matches!(self.page, PickerPage::Job(_) | PickerPage::Pstack { .. }))
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> ModelPickerAction {
        self.track_anchor(|picker| {
            let action = picker.picker.handle_mouse(event);
            picker.map_picker_action(action)
        })
    }

    fn handle_key_inner(&mut self, key: KeyEvent) -> ModelPickerAction {
        if self.page == PickerPage::Task && key.code == KeyCode::Esc {
            self.close();
            return ModelPickerAction::Close;
        }
        if let PickerPage::Pstack { kind, .. } = self.page {
            if key.code == KeyCode::Esc {
                self.close();
                return ModelPickerAction::Close;
            }
            if is_reset_key(key) {
                self.close();
                return ModelPickerAction::ClearPstack(kind);
            }
        }
        if key.code == KeyCode::Esc && self.page != PickerPage::Home {
            match self.page {
                PickerPage::Job(purpose) => self.return_home(|entry| entry.job == Some(purpose)),
                PickerPage::Images => self.return_home(|entry| entry.image == Some(ImageRow::Menu)),
                PickerPage::Endpoints(class) => {
                    self.return_home(|entry| entry.endpoint == Some((class, EndpointRow::Menu)))
                }
                PickerPage::Home | PickerPage::Pstack { .. } | PickerPage::Task => {}
            }
            return ModelPickerAction::Consumed;
        }
        if is_reset_key(key)
            && let PickerPage::Job(purpose) = self.page
        {
            self.binding = None;
            self.anchor = None;
            self.picker.clear_search();
            let entries = self.load_entries();
            self.picker.replace_items(entries);
            self.preselect_page();
            self.needs_rebuild = true;
            return ModelPickerAction::Unbind(purpose);
        }
        if key::TOGGLE_FAVORITE.matches(key) {
            return match self.picker.selected_item() {
                Some(ModelEntry {
                    job: None,
                    binds: Some(Binding::Exact(spec)),
                    ..
                }) => ModelPickerAction::ToggleFavorite(spec.clone()),
                _ => ModelPickerAction::Consumed,
            };
        }
        let action = self.picker.handle_key(key);
        self.map_picker_action(action)
    }

    fn map_picker_action(&mut self, action: PickerAction<ModelEntry>) -> ModelPickerAction {
        match action {
            PickerAction::Consumed => ModelPickerAction::Consumed,
            PickerAction::Select(ModelEntry {
                endpoint: Some((class, row)),
                ..
            }) => match row {
                EndpointRow::Menu => {
                    self.open_endpoints_page(class);
                    ModelPickerAction::Consumed
                }
                EndpointRow::Off => class.select(None),
                EndpointRow::Endpoint(selection) => class.select(Some(selection)),
                EndpointRow::Add => class.add(),
                EndpointRow::Model { endpoint, model } => class.select_model(endpoint, model),
            },
            PickerAction::Select(ModelEntry {
                image: Some(row), ..
            }) => match row {
                ImageRow::Menu => {
                    self.open_images_page();
                    ModelPickerAction::Consumed
                }
                ImageRow::Default => ModelPickerAction::SelectImage(None),
                ImageRow::Model(spec) => ModelPickerAction::SelectImage(Some(spec)),
            },
            PickerAction::Select(entry) => match self.page {
                PickerPage::Endpoints(_) | PickerPage::Images => ModelPickerAction::Consumed,
                PickerPage::Task => match self.task_id.take() {
                    Some(task_id) => ModelPickerAction::SelectForTask {
                        task_id,
                        spec: entry.spec,
                    },
                    None => ModelPickerAction::Consumed,
                },
                PickerPage::Home => match entry.job {
                    Some(purpose) => {
                        if purpose == ModelPurpose::Chat {
                            self.select_current_model_row();
                        } else {
                            self.open_job_page(purpose);
                        }
                        ModelPickerAction::Consumed
                    }
                    None => ModelPickerAction::Select(entry.spec),
                },
                PickerPage::Job(purpose) => {
                    self.binding = entry.binds.clone();
                    self.needs_rebuild = true;
                    match entry.binds {
                        Some(binding) => ModelPickerAction::Bind(purpose, binding),
                        None => ModelPickerAction::Unbind(purpose),
                    }
                }
                PickerPage::Pstack { kind, seat } => {
                    let value = match entry.binds {
                        Some(Binding::Exact(model)) => Seat::Model {
                            model,
                            thinking: None,
                        },
                        _ => Seat::Inherit,
                    };
                    self.close();
                    ModelPickerAction::AssignPstack { kind, seat, value }
                }
            },
            PickerAction::Close => ModelPickerAction::Close,
            PickerAction::Toggle(..) => ModelPickerAction::Consumed,
            PickerAction::Key(key) => self.handle_key_inner(key),
            PickerAction::Copy(text) => ModelPickerAction::Copy(text),
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("model_picker", area);
        self.picker.view(frame, area)
    }
}

fn job_entry(
    purpose: ModelPurpose,
    current_model: &Model,
    model_policy: &ModelPolicy,
) -> ModelEntry {
    let binding = model_registry::binding(purpose);
    let usable = model_registry::usable_binding(purpose, model_policy);
    job_entry_with_binding(
        purpose,
        binding,
        usable.as_ref(),
        current_model,
        model_policy,
    )
}

/// The row of a job with the `binding` the user made, of which the space may
/// leave nothing `usable`.
fn job_entry_with_binding(
    purpose: ModelPurpose,
    binding: Option<Binding>,
    usable: Option<&Binding>,
    current_model: &Model,
    model_policy: &ModelPolicy,
) -> ModelEntry {
    let suffix = match binding.as_ref() {
        None => DEFAULT_BINDING.to_string(),
        Some(Binding::Same(target)) => format!("same as {}", target.label()),
        Some(Binding::Exact(_)) => PINNED_BINDING.to_string(),
    };
    let resolved = Model::resolve_binding(purpose, usable, current_model, model_policy);
    let detail = match (resolved, &binding) {
        (Ok(model), Some(Binding::Exact(spec))) if usable.is_none() => {
            format!("{}{DETAIL_SEPARATOR}{spec} {NOT_IN_SPACE}", model.spec())
        }
        (Ok(model), _) => model.spec(),
        (Err(error), Some(Binding::Exact(spec))) => {
            format!("{spec}{DETAIL_SEPARATOR}{UNAVAILABLE_PREFIX}{error}")
        }
        (Err(error), _) => format!("{UNAVAILABLE_PREFIX}{error}"),
    };
    ModelEntry {
        spec: format!("{JOB_KEY_PREFIX}{purpose}"),
        id: purpose.label().to_string(),
        provider_display: JOBS_SECTION.to_string(),
        suffix: Some(suffix),
        detail,
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds: binding,
        job: Some(purpose),
        endpoint: None,
        image: None,
        selected: false,
        free: false,
        mark: None,
    }
    .with_search_text()
}

/// Rows that bind a purpose to something other than one exact model: the unbound
/// default, plus every slot this purpose may follow.
fn binding_entries(purpose: ModelPurpose) -> Vec<ModelEntry> {
    std::iter::once(binding_row(DEFAULT_ROW, DEFAULT_DETAIL, None))
        .chain(
            ModelPurpose::TARGETS
                .into_iter()
                .filter(|target| !model_registry::binding_would_cycle(purpose, *target))
                .map(|target| {
                    let label = format!("{SAME_PREFIX}{}", target.label());
                    binding_row(&label, SAME_DETAIL, Some(Binding::Same(target)))
                }),
        )
        .collect()
}

fn binding_row(id: &str, detail: &str, binds: Option<Binding>) -> ModelEntry {
    let spec = match &binds {
        Some(Binding::Same(target)) => format!("@same:{target}"),
        _ => format!("@{DEFAULT_DETAIL}"),
    };
    ModelEntry {
        spec,
        id: id.to_string(),
        provider_display: TARGET_SECTION.into(),
        suffix: None,
        detail: detail.into(),
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds,
        job: None,
        endpoint: None,
        image: None,
        selected: false,
        free: false,
        mark: None,
    }
    .with_search_text()
}

/// The pstack page's first row: the seat runs as `inherit`, naming no model.
fn inherit_entry() -> ModelEntry {
    ModelEntry {
        spec: INHERIT_SPEC.into(),
        id: INHERIT_ROW.into(),
        provider_display: PSTACK_SECTION.into(),
        suffix: None,
        detail: INHERIT_DETAIL.into(),
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds: None,
        job: None,
        endpoint: None,
        image: None,
        selected: false,
        free: false,
        mark: None,
    }
    .with_search_text()
}

/// A bound spec the provider no longer lists still has to be visible, otherwise
/// the picker would show the purpose as unbound.
fn saved_binding_entry(spec: &str) -> ModelEntry {
    let id = spec
        .split_once('/')
        .map_or(spec, |(_, model_id)| model_id)
        .to_string();
    ModelEntry {
        spec: spec.to_string(),
        id,
        provider_display: TARGET_SECTION.into(),
        suffix: None,
        detail: SAVED_DETAIL.into(),
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds: Some(Binding::Exact(spec.to_string())),
        job: None,
        endpoint: None,
        image: None,
        selected: true,
        free: false,
        mark: None,
    }
    .with_search_text()
}

/// The Jobs row that opens a class's page: the active endpoint's name,
/// protocol and model, or off.
fn endpoint_menu_entry(class: EndpointClass, active: Option<&EndpointSummary>) -> ModelEntry {
    let labels = class.labels();
    let (suffix, detail) = match active {
        Some(endpoint) => (
            endpoint.name.clone(),
            format!("{}{DETAIL_SEPARATOR}{}", endpoint.protocol, endpoint.model),
        ),
        None => (ENDPOINT_OFF.to_owned(), labels.off_detail.to_owned()),
    };
    let mut entry = endpoint_entry(
        class,
        EndpointRow::Menu,
        labels.row,
        Some(suffix),
        detail,
        false,
    );
    entry.provider_display = JOBS_SECTION.into();
    entry.rebuild_search_text();
    entry
}

/// An endpoint that does not resolve still lists, its error in place of the
/// details, so choosing it explains why it cannot be used.
fn endpoint_choice_entry(
    class: EndpointClass,
    choice: &EndpointChoice,
    not_listed: Option<&str>,
    selected: bool,
) -> ModelEntry {
    let source = |label: &str| match choice.hub {
        Some(_) => format!("{label}{DETAIL_SEPARATOR}{ENDPOINT_FROM_HUB}"),
        None => label.to_owned(),
    };
    let (suffix, detail) = match &choice.endpoint {
        Ok(endpoint) => (
            source(endpoint.protocol),
            format!(
                "{}{DETAIL_SEPARATOR}{}{DETAIL_SEPARATOR}{ENDPOINT_KEY_PREFIX}{}{}",
                endpoint.model,
                endpoint.host,
                KeySource::label(choice.key),
                not_listed
                    .map(|error| format!("{DETAIL_SEPARATOR}{MODELS_NOT_LISTED}{error}"))
                    .unwrap_or_default()
            ),
        ),
        Err(error) => (source(ENDPOINT_INVALID), error.clone()),
    };
    endpoint_entry(
        class,
        EndpointRow::Endpoint(choice.selection()),
        &choice.name,
        Some(suffix),
        detail,
        selected,
    )
}

/// Another model of `endpoint`, under the endpoint's name.
fn endpoint_model_entry(class: EndpointClass, endpoint: &str, model: &ListedModel) -> ModelEntry {
    let row = EndpointRow::Model {
        endpoint: endpoint.to_owned(),
        model: model.clone(),
    };
    let section = if model.suggested {
        format!("{endpoint}{ENDPOINT_MODELS}")
    } else {
        format!("{endpoint}{ENDPOINT_OTHER_MODELS}")
    };
    let mut entry = endpoint_entry(class, row, &model.id, None, String::new(), false);
    entry.spec = format!("{}{endpoint}/{}", class.labels().spec_prefix, model.id);
    entry.provider_display = section;
    entry.with_search_text()
}

fn page_title(title: &str, listing: bool) -> String {
    if listing {
        format!("{title}{LISTING_MODELS}")
    } else {
        title.to_owned()
    }
}

/// Adds each discovered model to the end of its backend's rows, or of the
/// signed-in backends' when that backend has none.
fn merge_discovered(choices: &mut Vec<ImageChoice>, discovered: Vec<ImageChoice>) {
    for choice in discovered {
        let end = choices
            .iter()
            .rposition(|other| other.spec.backend == choice.spec.backend)
            .or_else(|| choices.iter().rposition(|other| other.login_hint.is_none()))
            .map_or(0, |last| last + 1);
        choices.insert(end, choice);
    }
}

fn endpoint_entry(
    class: EndpointClass,
    row: EndpointRow,
    label: &str,
    suffix: Option<String>,
    detail: String,
    selected: bool,
) -> ModelEntry {
    let labels = class.labels();
    ModelEntry {
        spec: format!("{}{label}", labels.spec_prefix),
        id: label.into(),
        provider_display: labels.section.into(),
        suffix,
        detail,
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds: None,
        job: None,
        endpoint: Some((class, row)),
        image: None,
        selected,
        free: false,
        mark: None,
    }
    .with_search_text()
}

/// The Jobs row that opens the Images page: the picked model, or default.
fn images_menu_entry(picked: Option<&ImageSpec>) -> ModelEntry {
    let (suffix, detail) = match picked {
        Some(spec) => (IMAGES_PICKED_SUFFIX, spec.to_string()),
        None => (IMAGES_DEFAULT_SUFFIX, IMAGES_DEFAULT_DETAIL.to_owned()),
    };
    image_entry(
        ImageRow::Menu,
        IMAGES_ROW,
        JOBS_SECTION,
        Some(suffix.into()),
        detail,
        false,
    )
}

/// A model under its backend, priced from the model file. A backend without
/// a credential still lists, with what to do about it.
fn image_choice_entry(choice: &ImageChoice, selected: bool) -> ModelEntry {
    let detail = match &choice.login_hint {
        Some(hint) => format!(
            "{}{DETAIL_SEPARATOR}{IMAGE_NO_CREDENTIAL}{hint}",
            choice.spec
        ),
        None => choice.spec.to_string(),
    };
    image_entry(
        ImageRow::Model(choice.spec.clone()),
        choice.label(),
        &choice.backend_display,
        choice.price(),
        detail,
        selected,
    )
}

fn image_entry(
    row: ImageRow,
    label: &str,
    section: &str,
    suffix: Option<String>,
    detail: String,
    selected: bool,
) -> ModelEntry {
    let key = match &row {
        ImageRow::Model(spec) => spec.to_string(),
        ImageRow::Menu | ImageRow::Default => label.to_owned(),
    };
    ModelEntry {
        spec: format!("{IMAGE_SPEC_PREFIX}{key}"),
        id: label.into(),
        provider_display: section.into(),
        suffix,
        detail,
        search_text: String::new(),
        claimed_by: Vec::new(),
        binds: None,
        job: None,
        endpoint: None,
        image: Some(row),
        selected,
        free: false,
        mark: None,
    }
    .with_search_text()
}

fn sort_models(models: &mut [ModelEntry]) {
    models.sort_by(|a, b| {
        a.provider_display
            .cmp(&b.provider_display)
            .then_with(|| b.free.cmp(&a.free))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// The dim right-hand column: what the provider files this model as, then which
/// purposes point at it. A model nobody classified simply shows nothing there,
/// because the old tier label filled that gap with a guess.
fn row_detail(class: Option<ModelPurpose>, claimed_by: &[ModelPurpose], free: bool) -> String {
    let mut parts = Vec::new();
    if free {
        parts.push(FREE_LABEL.to_string());
    }
    if let Some(class) = class {
        parts.push(class.label().to_string());
    }
    if !claimed_by.is_empty() {
        parts.push(
            claimed_by
                .iter()
                .map(|purpose| purpose.as_str())
                .collect::<Vec<_>>()
                .join("/"),
        );
    }
    parts.join(DETAIL_SEPARATOR)
}

impl Overlay for ModelPicker {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Models)
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close()
    }

    fn cadence(&self) -> Cadence {
        self.picker.cadence()
    }

    fn tooltip(&self) -> Option<Tip> {
        self.picker.tooltip()
    }
}

fn parse_model_entry(spec: &str, providers: &ProvidersConfig) -> Option<ModelEntry> {
    let (provider_str, model_id) = spec.split_once('/')?;
    let known = provider_str.parse::<ProviderKind>().is_ok()
        || dynamic::display_name(provider_str).is_some()
        || catalog_display_name(provider_str).is_some()
        || builtin_provider(provider_str).is_some()
        || providers.defines_provider(provider_str);
    if !known {
        return None;
    }
    let provider_display = provider_display_name(provider_str, providers);

    let claimed_by = model_registry::purposes_bound_to(spec);
    let free = caudra_providers::Model::from_spec(spec).is_ok_and(|model| model.is_free());
    let class = caudra_providers::Model::class_of(provider_str, model_id);
    Some(
        ModelEntry {
            spec: spec.to_string(),
            id: model_id.to_string(),
            provider_display,
            suffix: None,
            detail: row_detail(class, &claimed_by, free),
            search_text: String::new(),
            claimed_by,
            binds: Some(Binding::Exact(spec.to_string())),
            job: None,
            endpoint: None,
            image: None,
            selected: false,
            free,
            mark: None,
        }
        .with_search_text(),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::components::buffer_text;
    use crate::components::key;
    use crate::components::keybindings::key as kb;
    use caudra_config::decisions::DecisionProtocol;
    use caudra_config::providers::ProviderDef;
    use caudra_providers::ModelInfo;
    use caudra_providers::ModelPricing;
    use caudra_providers::images::{ImageModel, ImagePricing};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use flume::Sender;
    use test_case::test_case;

    const IMAGE_BACKEND: &str = "bfl";
    const IMAGE_BACKEND_DISPLAY: &str = "Black Forest Labs";
    const PRICED_IMAGE_ID: &str = "flux-2-pro";
    const PRICED_IMAGE: &str = "bfl/flux-2-pro";
    const PRICED_IMAGE_LABEL: &str = "FLUX-2-PRO";
    const PRICED_IMAGE_PRICE: &str = "$0.03/MP";
    const DISCOVERED_IMAGE: &str = "bfl/flux-3";
    const SIGNED_OUT_IMAGE_ID: &str = "seedream-4";
    const SIGNED_OUT_IMAGE: &str = "fal/seedream-4";
    const SIGNED_OUT_DISPLAY: &str = "fal.ai";
    const IMAGE_LOGIN_HINT: &str = "run `caudra auth login --image fal`, or set FAL_KEY";
    const UNEXPECTED_IMAGE_ACTION: &str = "enter on an image row picks a model";

    const SAME_SIZED_LIST: &str = "a republished list of the same length is still a new list";
    const SWAPPED_SPEC: &str = "zai/glm-5";
    const SONNET_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const OPUS_SPEC: &str = "anthropic/claude-opus-4-6-20260101";
    const MISSING_SPEC: &str = "catalog-provider/vendor/model";
    const UNCLASSIFIED_SPEC: &str = "anthropic/claude-nothing-curated";
    const CURATED_PROVIDER: &str = "anthropic";
    const MODEL_QUERY: &str = "view";
    const BEST_MATCH_SPEC: &str = "anthropic/view";
    const WEAKER_MATCH_SPEC: &str = "zai/xxview";
    const NO_MODEL_QUERY: &str = "zzzz-no-model";
    const SHARED_MODEL_ID: &str = "shared-model";
    const ANTHROPIC_SHARED_SPEC: &str = "anthropic/shared-model";
    const ZAI_SHARED_SPEC: &str = "zai/shared-model";
    const ASYNC_SPEC: &str = "anthropic/search-only-model";
    const PSTACK_SEAT_TITLE: &str = "pstack › Panel seat 2";

    fn current_model(spec: &str) -> Model {
        Model::from_spec(spec).unwrap()
    }

    fn open_picker(picker: &mut ModelPicker, spec: &str) {
        picker.open(&current_model(spec), &ModelPolicy::default(), None);
    }

    fn open_job_picker(picker: &mut ModelPicker, spec: &str, purpose: ModelPurpose) {
        picker.open_purpose(&current_model(spec), &ModelPolicy::default(), None, purpose);
    }

    fn navigate_to_model(picker: &mut ModelPicker, spec: &str, section: &str) {
        let selected = picker.track_anchor(|picker| {
            picker
                .picker
                .select_item_by(|entry| entry.spec == spec && entry.section() == Some(section))
        });
        assert!(selected);
    }

    /// A provider that republishes the same number of specs has still changed
    /// the list. Comparing lengths calls that no change, and the picker goes on
    /// offering models that are gone.
    #[test]
    fn a_same_sized_model_list_owes_a_frame() {
        let models = Arc::new(ArcSwapOption::empty());
        models.store(Some(Arc::new(vec![OPUS_SPEC.into()])));
        let mut p = ModelPicker::new(Arc::clone(&models));
        open_picker(&mut p, SONNET_SPEC);
        assert_eq!(p.refresh(), Dirty::NO);

        models.store(Some(Arc::new(vec![SWAPPED_SPEC.into()])));
        assert_eq!(p.refresh(), Dirty::YES, "{SAME_SIZED_LIST}");
        let entries = p.load_entries();
        assert!(entries.iter().any(|entry| entry.spec == SWAPPED_SPEC));
        assert!(
            !entries.iter().any(|entry| entry.spec == OPUS_SPEC),
            "{SAME_SIZED_LIST}"
        );
    }

    fn test_models() -> Arc<ArcSwapOption<Vec<String>>> {
        let models = Arc::new(ArcSwapOption::empty());
        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));
        models
    }

    fn render(picker: &mut ModelPicker) -> String {
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                picker.view(frame, frame.area());
            })
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    #[test]
    fn empty_picker_distinguishes_loading_from_no_matches() {
        let models = Arc::new(ArcSwapOption::empty());
        let mut picker = ModelPicker::new(Arc::clone(&models));
        open_picker(&mut picker, SONNET_SPEC);
        picker.handle_paste(NO_MODEL_QUERY);
        assert!(render(&mut picker).contains(LOADING_MODELS));

        models.store(Some(Arc::new(Vec::new())));
        assert_eq!(picker.refresh(), Dirty::YES);

        assert!(render(&mut picker).contains(NO_MATCHES));
    }

    #[test_case(key(KeyCode::Esc)          ; "esc_closes")]
    #[test_case(kb::QUIT.to_key_event()    ; "ctrl_c_closes")]
    fn close_keys(cancel_key: KeyEvent) {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);
        let action = p.handle_key(cancel_key);
        assert!(matches!(action, ModelPickerAction::Close));
        assert!(!p.is_open());
    }

    #[test]
    fn refresh_updates_items_and_preserves_search() {
        let models = Arc::new(ArcSwapOption::empty());
        models.store(Some(Arc::new(vec![SONNET_SPEC.into()])));
        let mut p = ModelPicker::new(models.clone());
        open_picker(&mut p, SONNET_SPEC);

        p.handle_paste("search-only");

        models.store(Some(Arc::new(vec![SONNET_SPEC.into(), ASYNC_SPEC.into()])));
        let _ = p.refresh();

        let action = p.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(action, ModelPickerAction::Select(ref s) if s == ASYNC_SPEC),
            "after refresh, the active filter should match the arrived model"
        );
    }

    #[test]
    fn home_selects_chat_and_marks_the_current_model() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, OPUS_SPEC);

        assert_eq!(
            p.picker.selected_item().and_then(|entry| entry.job),
            Some(ModelPurpose::Chat)
        );
        let current = p
            .load_entries()
            .into_iter()
            .find(|entry| entry.spec == OPUS_SPEC && entry.suffix().is_none())
            .unwrap();
        assert!(current.selected);
    }

    #[test]
    fn open_retains_current_model_missing_from_discovery() {
        let models = Arc::new(ArcSwapOption::from_pointee(Vec::new()));
        let mut picker = ModelPicker::new(models);

        open_picker(&mut picker, SONNET_SPEC);
        navigate_to_model(&mut picker, SONNET_SPEC, "Anthropic");
        let action = picker.handle_key(key(KeyCode::Enter));

        assert!(matches!(action, ModelPickerAction::Select(spec) if spec == SONNET_SPEC));
    }

    #[test]
    fn home_starts_with_resolved_jobs_in_purpose_order() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);

        let entries = p.load_entries();
        let jobs: Vec<_> = entries.iter().filter_map(|entry| entry.job).collect();
        assert_eq!(jobs, ModelPurpose::ALL);

        let chat = entries
            .iter()
            .find(|entry| entry.job == Some(ModelPurpose::Chat))
            .unwrap();
        assert_eq!(chat.section(), Some(JOBS_SECTION));
        assert_eq!(chat.suffix(), Some(DEFAULT_BINDING));
        assert_eq!(chat.detail(), Some(SONNET_SPEC));

        let screen = render(&mut p);
        assert!(screen.contains(JOBS_SECTION));
        assert!(screen.contains("Chat"));
        assert!(screen.contains(DEFAULT_BINDING));
        assert!(screen.contains(SONNET_SPEC));
    }

    #[test]
    fn job_rows_show_direct_binding_and_resolution_errors() {
        let current = current_model(SONNET_SPEC);
        let entry = |binding: Binding, usable: bool, policy: &ModelPolicy| {
            job_entry_with_binding(
                ModelPurpose::Goal,
                Some(binding.clone()),
                usable.then_some(&binding),
                &current,
                policy,
            )
        };
        let opus = || Binding::Exact(OPUS_SPEC.into());
        let pinned = entry(opus(), true, &ModelPolicy::default());
        assert_eq!(pinned.suffix(), Some(PINNED_BINDING));
        assert_eq!(pinned.detail(), Some(OPUS_SPEC));

        let policy = ModelPolicy::new(&[], &[OPUS_SPEC.to_string()]).unwrap();
        let excluded = entry(opus(), true, &policy);
        assert_eq!(excluded.suffix(), Some(PINNED_BINDING));
        assert!(excluded.detail.starts_with(OPUS_SPEC));
        assert!(excluded.detail.contains(UNAVAILABLE_PREFIX));

        let blocked = entry(opus(), false, &ModelPolicy::default());
        assert_eq!(blocked.suffix(), Some(PINNED_BINDING));
        assert!(!blocked.detail.starts_with(OPUS_SPEC));
        assert!(
            blocked
                .detail
                .ends_with(&format!("{OPUS_SPEC} {NOT_IN_SPACE}"))
        );

        let same = entry(
            Binding::Same(ModelPurpose::Fast),
            true,
            &ModelPolicy::default(),
        );
        assert_eq!(same.suffix(), Some("same as Fast"));
    }

    #[test]
    fn non_chat_job_drills_down_and_escape_returns_to_selected_job() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);
        p.picker
            .select_item_by(|entry| entry.job == Some(ModelPurpose::Plan));

        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Job(ModelPurpose::Plan));

        assert!(matches!(
            p.handle_key(key(KeyCode::Esc)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert_eq!(
            p.picker.selected_item().and_then(|entry| entry.job),
            Some(ModelPurpose::Plan)
        );

        assert!(matches!(
            p.handle_key(key(KeyCode::Esc)),
            ModelPickerAction::Close
        ));
        assert!(!p.is_open());
    }

    #[test]
    fn chat_job_enter_moves_to_the_current_exact_model() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);
        p.picker
            .select_item_by(|entry| entry.job == Some(ModelPurpose::Chat));

        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert!(p.is_open());
        let selected = p.picker.selected_item().unwrap();
        assert_eq!(selected.job, None);
        assert_eq!(selected.spec, SONNET_SPEC);
        assert_eq!(selected.section(), Some("Anthropic"));
    }

    #[test]
    fn purpose_open_has_home_beneath_it() {
        let mut p = ModelPicker::new(test_models());
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        assert_eq!(p.page, PickerPage::Job(ModelPurpose::Goal));

        assert!(matches!(
            p.handle_key(key(KeyCode::Esc)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert_eq!(
            p.picker.selected_item().and_then(|entry| entry.job),
            Some(ModelPurpose::Goal)
        );
    }

    #[test]
    fn job_to_home_selection_survives_same_index_refresh() {
        let models = test_models();
        let mut p = ModelPicker::new(Arc::clone(&models));
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        for _ in 0..5 {
            p.handle_key(key(KeyCode::Down));
        }
        assert_eq!(p.picker.selected_index(), Some(5));

        p.handle_key(key(KeyCode::Esc));
        assert_eq!(p.picker.selected_index(), Some(5));
        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));

        assert_eq!(p.refresh(), Dirty::YES);
        assert_eq!(
            p.picker.selected_item().and_then(|entry| entry.job),
            Some(ModelPurpose::Goal)
        );
    }

    #[test]
    fn scroll_anchors_the_selected_row_for_refresh() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);
        p.picker
            .select_item_by(|entry| entry.job == Some(ModelPurpose::Plan));

        p.scroll(-1);
        p.needs_rebuild = true;

        assert_eq!(p.refresh(), Dirty::YES);
        assert_eq!(
            p.picker.selected_item().and_then(|entry| entry.job),
            Some(ModelPurpose::Plan)
        );
    }

    #[test]
    fn binding_picker_points_a_job_at_another_target() {
        let mut p = ModelPicker::new(test_models());
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        p.picker
            .select_item_by(|entry| entry.binds == Some(Binding::Same(ModelPurpose::Chat)));

        let action = p.handle_key(key(KeyCode::Enter));

        assert!(matches!(
            action,
            ModelPickerAction::Bind(ModelPurpose::Goal, Binding::Same(ModelPurpose::Chat))
        ));
    }

    #[test]
    fn exact_model_search_on_job_page_binds_the_model() {
        let mut p = ModelPicker::new(test_models());
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        p.handle_paste("glm");

        let action = p.handle_key(key(KeyCode::Enter));

        assert!(matches!(
            action,
            ModelPickerAction::Bind(ModelPurpose::Goal, Binding::Exact(spec)) if spec == SWAPPED_SPEC
        ));
    }

    #[test]
    fn current_model_is_an_exact_job_candidate_without_discovery() {
        let models = Arc::new(ArcSwapOption::from_pointee(Vec::new()));
        let mut p = ModelPicker::new(models);
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        navigate_to_model(&mut p, SONNET_SPEC, "Anthropic");

        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Bind(ModelPurpose::Goal, Binding::Exact(spec))
                if spec == SONNET_SPEC
        ));
    }

    /// A bound model the provider stopped listing still has to show up selected,
    /// or the purpose would read as unbound and the next Enter would change it.
    #[test]
    fn binding_picker_keeps_a_bound_model_missing_from_discovery() {
        let mut p = ModelPicker::new(test_models());
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);
        p.binding = Some(Binding::Exact(MISSING_SPEC.into()));
        p.picker.replace_items(p.load_entries());
        p.preselect_page();
        let action = p.handle_key(key(KeyCode::Enter));

        assert!(matches!(
            action,
            ModelPickerAction::Bind(ModelPurpose::Goal, Binding::Exact(spec)) if spec == MISSING_SPEC
        ));
    }

    /// A model row shows only its bare id, so a search has to surface the
    /// closest id rather than whichever provider the catalog happened to list
    /// first.
    #[test]
    fn search_surfaces_the_closest_model_id_first() {
        let models = Arc::new(ArcSwapOption::empty());
        models.store(Some(Arc::new(vec![
            WEAKER_MATCH_SPEC.into(),
            BEST_MATCH_SPEC.into(),
        ])));
        let mut p = ModelPicker::new(models);
        open_picker(&mut p, SONNET_SPEC);
        for c in MODEL_QUERY.chars() {
            p.handle_key(key(KeyCode::Char(c)));
        }

        assert_eq!(
            p.picker.selected_item().map(|e| e.spec.as_str()),
            Some(BEST_MATCH_SPEC)
        );
    }

    #[test]
    fn search_accepts_a_qualified_documented_model_spec() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, OPUS_SPEC);

        p.handle_paste(SONNET_SPEC);

        let selected = p.picker.selected_item().unwrap();
        assert_eq!(selected.spec, SONNET_SPEC);
        assert_eq!(selected.label(), "claude-sonnet-4-5");
    }

    #[test]
    fn qualified_search_disambiguates_identical_model_ids() {
        let models = Arc::new(ArcSwapOption::from_pointee(vec![
            ANTHROPIC_SHARED_SPEC.into(),
            ZAI_SHARED_SPEC.into(),
        ]));
        let mut p = ModelPicker::new(models);
        open_picker(&mut p, OPUS_SPEC);

        p.handle_paste(ZAI_SHARED_SPEC);

        let selected = p.picker.selected_item().unwrap();
        assert_eq!(selected.spec, ZAI_SHARED_SPEC);
        assert_eq!(selected.label(), SHARED_MODEL_ID);
    }

    #[test]
    fn search_accepts_provider_display_name() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, OPUS_SPEC);

        p.handle_paste("Z.AI");

        assert_eq!(
            p.picker.selected_item().map(|entry| entry.spec.as_str()),
            Some(SWAPPED_SPEC)
        );
    }

    #[test]
    fn tab_and_shift_tab_do_not_change_pages() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, OPUS_SPEC);

        assert!(matches!(
            p.handle_key(key(KeyCode::Tab)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert!(matches!(
            p.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);

        open_job_picker(&mut p, OPUS_SPEC, ModelPurpose::Plan);
        assert!(matches!(
            p.handle_key(key(KeyCode::Tab)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Job(ModelPurpose::Plan));
    }

    #[test]
    fn uppercase_r_unbinds_on_job_page_while_lowercase_r_searches() {
        let mut p = ModelPicker::new(test_models());
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Plan);

        assert!(matches!(
            p.handle_key(key(KeyCode::Char('r'))),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.picker.search_text(), "r");

        assert!(matches!(
            p.handle_key(key(KeyCode::Char('R'))),
            ModelPickerAction::Unbind(ModelPurpose::Plan)
        ));
        assert_eq!(p.page, PickerPage::Job(ModelPurpose::Plan));
        assert!(p.is_open());
    }

    fn open_pstack_picker(picker: &mut ModelPicker, seat: Option<usize>, model: Option<&str>) {
        picker.open_pstack(
            &current_model(SONNET_SPEC),
            &ModelPolicy::default(),
            None,
            Kind::Panel,
            seat,
            model.map(str::to_owned),
        );
    }

    #[test]
    fn the_pstack_page_names_the_seat_and_starts_on_its_model() {
        let mut p = ModelPicker::new(test_models());
        open_pstack_picker(&mut p, Some(1), Some(OPUS_SPEC));
        assert!(render(&mut p).contains(PSTACK_SEAT_TITLE));
        assert_eq!(
            p.picker.selected_item().map(|entry| entry.spec.as_str()),
            Some(OPUS_SPEC)
        );
        assert_eq!(p.load_entries()[0].spec, INHERIT_SPEC);
    }

    #[test]
    fn enter_on_a_model_assigns_the_pstack_seat_and_closes() {
        let mut p = ModelPicker::new(test_models());
        open_pstack_picker(&mut p, None, None);
        navigate_to_model(&mut p, SWAPPED_SPEC, "Z.AI");
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            action,
            ModelPickerAction::AssignPstack {
                kind: Kind::Panel,
                seat: None,
                value: Seat::Model { model, thinking: None },
            } if model == SWAPPED_SPEC
        ));
        assert!(!p.is_open());
    }

    #[test]
    fn enter_on_inherit_assigns_inherit() {
        let mut p = ModelPicker::new(test_models());
        open_pstack_picker(&mut p, Some(0), None);
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            action,
            ModelPickerAction::AssignPstack {
                kind: Kind::Panel,
                seat: Some(0),
                value: Seat::Inherit,
            }
        ));
    }

    #[test_case(key(KeyCode::Char('R')), true ; "uppercase_r_returns_the_kind_to_auto")]
    #[test_case(key(KeyCode::Esc), false ; "esc_closes_without_a_change")]
    fn the_pstack_page_closes_on_its_keys(pressed: KeyEvent, cleared: bool) {
        let mut p = ModelPicker::new(test_models());
        open_pstack_picker(&mut p, Some(0), Some(OPUS_SPEC));
        assert!(!p.text_key(Some(key(KeyCode::Char('R')))));
        let action = p.handle_key(pressed);
        assert_eq!(
            matches!(action, ModelPickerAction::ClearPstack(Kind::Panel)),
            cleared
        );
        assert!(!p.is_open());
    }

    #[test]
    fn a_job_filter_accepts_text_without_a_command_key() {
        let mut picker = ModelPicker::new(test_models());
        open_job_picker(&mut picker, SONNET_SPEC, ModelPurpose::Plan);
        assert!(picker.text_key(None));
        picker.handle_text(MODEL_QUERY, false);
        assert_eq!(picker.picker.search_text(), MODEL_QUERY);
        assert!(!picker.text_key(Some(key(KeyCode::Char('R')))));
        assert_eq!(picker.page, PickerPage::Job(ModelPurpose::Plan));
    }

    #[test]
    fn assignment_targets_come_from_targets_and_exclude_self() {
        let entries = binding_entries(ModelPurpose::Plan);
        let targets: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry.binds {
                Some(Binding::Same(target)) => Some(target),
                _ => None,
            })
            .collect();

        assert_eq!(
            targets,
            [ModelPurpose::Chat, ModelPurpose::Fast, ModelPurpose::Best]
        );
    }

    #[test]
    fn parse_model_entry_valid() {
        let entry = parse_model_entry(SONNET_SPEC, &ProvidersConfig::default()).unwrap();
        assert_eq!(entry.id, "claude-sonnet-4-5");
        assert_eq!(entry.provider_display, "Anthropic");
        assert_eq!(entry.binds, Some(Binding::Exact(SONNET_SPEC.into())));
    }

    /// The dim right-hand column carries the provider's own classification, so
    /// a row says what it is worth before you bind anything to it.
    #[test]
    fn a_curated_model_shows_its_class() {
        let curated = Model::curated_default(CURATED_PROVIDER, ModelPurpose::Best).unwrap();
        assert_eq!(
            parse_model_entry(&curated.spec(), &ProvidersConfig::default())
                .unwrap()
                .detail,
            ModelPurpose::Best.label()
        );
    }

    /// An unclassified model shows nothing rather than a guessed class.
    #[test]
    fn an_unclassified_model_shows_no_class() {
        assert!(
            parse_model_entry(UNCLASSIFIED_SPEC, &ProvidersConfig::default())
                .unwrap()
                .detail
                .is_empty()
        );
    }

    #[test]
    fn parse_model_entry_paid_model_not_marked_free() {
        let entry = parse_model_entry(SONNET_SPEC, &ProvidersConfig::default()).unwrap();
        assert!(
            !entry.detail.starts_with(FREE_LABEL),
            "paid anthropic model must not be marked free"
        );
    }

    #[test]
    fn a_builtin_shows_the_name_providers_toml_gives_it() {
        const RENAMED: &str = "Work Anthropic";
        let mut providers = ProvidersConfig::default();
        providers.upsert(
            ProviderKind::Anthropic.to_string(),
            ProviderDef {
                display_name: Some(RENAMED.to_owned()),
                ..ProviderDef::default()
            },
        );

        let entry = parse_model_entry(SONNET_SPEC, &providers).unwrap();

        assert_eq!(entry.provider_display, RENAMED);
    }

    #[test]
    fn parse_model_entry_no_slash() {
        assert!(parse_model_entry("no-slash", &ProvidersConfig::default()).is_none());
    }

    #[test]
    fn refresh_preserves_selection_for_current_model() {
        let models = Arc::new(ArcSwapOption::empty());
        let mut p = ModelPicker::new(models.clone());
        open_picker(&mut p, OPUS_SPEC);
        navigate_to_model(&mut p, OPUS_SPEC, "Anthropic");

        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));
        let _ = p.refresh();

        let action = p.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(action, ModelPickerAction::Select(ref s) if s == OPUS_SPEC),
            "after async model arrival, current model should still be selected"
        );
    }

    #[test]
    fn recents_include_current_model_preselected() {
        let models = test_models();
        let mut p = ModelPicker::new(models);
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, OPUS_SPEC);

        p.picker.select_item_by(|entry| {
            entry.spec == SWAPPED_SPEC && entry.section() == Some(RECENT_SECTION)
        });
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(action, ModelPickerAction::Select(ref s) if s == SWAPPED_SPEC),
            "first entry should be the most recent model",
        );

        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SWAPPED_SPEC);
        navigate_to_model(&mut p, SWAPPED_SPEC, "Z.AI");
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(action, ModelPickerAction::Select(ref s) if s == SWAPPED_SPEC),
            "current model should be preselected in its provider section",
        );
    }

    #[test]
    fn provider_model_rows_keep_the_fast_selection_flow() {
        let models = test_models();
        let mut p = ModelPicker::new(models);
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);
        navigate_to_model(&mut p, SONNET_SPEC, "Anthropic");
        p.handle_key(key(KeyCode::Down));
        let action = p.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(action, ModelPickerAction::Select(ref s) if s == SWAPPED_SPEC),
            "selecting the provider entry should return its spec",
        );

        open_picker(&mut p, SWAPPED_SPEC);
        navigate_to_model(&mut p, SWAPPED_SPEC, "Z.AI");
        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Select(spec) if spec == SWAPPED_SPEC
        ));
    }

    #[test]
    fn refresh_keeps_selection_on_provider_entry() {
        let models = test_models();
        let mut p = ModelPicker::new(models);
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);
        navigate_to_model(&mut p, SONNET_SPEC, "Anthropic");
        p.handle_key(key(KeyCode::Down));
        p.needs_rebuild = true;

        let _ = p.refresh();

        let entry = p.picker.selected_item().expect("selection after refresh");
        assert_eq!(entry.spec, SWAPPED_SPEC);
        assert_eq!(
            entry.section(),
            Some("Z.AI"),
            "selection should stay on the provider entry, not jump to Recent",
        );
    }

    #[test]
    fn refresh_after_collapse_keeps_current_model_rows() {
        let models = test_models();
        let mut p = ModelPicker::new(models.clone());
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);

        models.store(None);
        let _ = p.refresh();
        assert!(
            p.load_entries().iter().any(|entry| {
                entry.spec == SONNET_SPEC && entry.section() == Some(RECENT_SECTION)
            })
        );

        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));
        let _ = p.refresh();

        assert!(
            p.load_entries()
                .iter()
                .any(|entry| { entry.spec == SONNET_SPEC && entry.section() == Some("Anthropic") })
        );
    }

    #[test]
    fn refresh_preserves_navigation_to_recent_entry() {
        let models = test_models();
        let mut p = ModelPicker::new(models.clone());
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);
        models.store(None);
        let _ = p.refresh();
        p.handle_key(key(KeyCode::Up));
        p.handle_key(key(KeyCode::Up));

        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));
        let _ = p.refresh();

        let entry = p.picker.selected_item().expect("selection after arrival");
        assert_eq!(entry.spec, SWAPPED_SPEC);
        assert_eq!(
            entry.section(),
            Some("Recent"),
            "user navigation to a Recent entry should survive refresh",
        );
    }

    #[test]
    fn refresh_preserves_selection_with_active_search() {
        let models = test_models();
        let mut p = ModelPicker::new(models.clone());
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);
        p.handle_paste("glm");

        models.store(None);
        let _ = p.refresh();
        models.store(Some(Arc::new(vec![
            SONNET_SPEC.into(),
            OPUS_SPEC.into(),
            SWAPPED_SPEC.into(),
        ])));
        let _ = p.refresh();

        let entry = p.picker.selected_item().expect("selection after refresh");
        assert_eq!(entry.spec, SWAPPED_SPEC);
        assert_eq!(entry.section(), Some(RECENT_SECTION));
    }

    fn shortlisted_specs(p: &ModelPicker, section: &str) -> Vec<String> {
        p.load_entries()
            .into_iter()
            .filter(|entry| entry.section() == Some(section))
            .map(|entry| entry.spec)
            .collect()
    }

    fn selected_row(p: &ModelPicker) -> (String, Option<String>) {
        let entry = p.picker.selected_item().expect("a selected row");
        (entry.spec.clone(), entry.section().map(str::to_owned))
    }

    #[test]
    fn favorites_lead_and_leave_recent_without_leaving_their_providers() {
        let mut p = ModelPicker::new(test_models());
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        p.set_favorites(vec![OPUS_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);

        assert_eq!(
            shortlisted_specs(&p, FAVORITES_SECTION),
            [OPUS_SPEC, SONNET_SPEC]
        );
        assert_eq!(shortlisted_specs(&p, RECENT_SECTION), [SWAPPED_SPEC]);
        assert_eq!(shortlisted_specs(&p, "Anthropic"), [OPUS_SPEC, SONNET_SPEC]);

        let sections: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.job.is_none())
            .filter_map(|entry| entry.section().map(str::to_owned))
            .collect();
        let first = |section: &str| sections.iter().position(|s| s == section).unwrap();
        assert!(first(FAVORITES_SECTION) < first(RECENT_SECTION));
        assert!(first(RECENT_SECTION) < first("Anthropic"));
    }

    #[test_case(&[], SONNET_SPEC, None; "no_favorites_keeps_the_chat_job")]
    #[test_case(&[OPUS_SPEC, SWAPPED_SPEC], SWAPPED_SPEC, Some(SWAPPED_SPEC); "current_favorite")]
    #[test_case(&[OPUS_SPEC, SWAPPED_SPEC], SONNET_SPEC, Some(OPUS_SPEC); "first_favorite")]
    fn opening_starts_on_the_favorites(favorites: &[&str], current: &str, expected: Option<&str>) {
        let mut p = ModelPicker::new(test_models());
        p.set_favorites(favorites.iter().map(|spec| spec.to_string()).collect());
        open_picker(&mut p, current);

        let selected = p.picker.selected_item().expect("a selected row");
        match expected {
            Some(spec) => assert_eq!(
                selected_row(&p),
                (spec.into(), Some(FAVORITES_SECTION.into()))
            ),
            None => assert_eq!(selected.job, Some(ModelPurpose::Chat)),
        }
    }

    #[test_case(OPUS_SPEC, Some(FAVORITE_MARK); "favorite")]
    #[test_case(SONNET_SPEC, Some(FAVORITE_MARK); "favorite_and_recent")]
    #[test_case(SWAPPED_SPEC, Some(RECENT_MARK); "recent_only")]
    #[test_case(UNCLASSIFIED_SPEC, None; "unlisted")]
    fn every_row_of_a_model_carries_its_mark(spec: &str, expected: Option<&str>) {
        let mut p = ModelPicker::new(test_models());
        p.set_recents(vec![SONNET_SPEC.into(), SWAPPED_SPEC.into()]);
        p.set_favorites(vec![OPUS_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, UNCLASSIFIED_SPEC);

        let marks: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.job.is_none() && entry.spec == spec)
            .map(|entry| entry.mark)
            .collect();
        assert!(!marks.is_empty());
        assert!(marks.iter().all(|mark| *mark == expected), "{marks:?}");
    }

    #[test]
    fn toggle_favorite_names_the_model_row_and_ignores_job_rows() {
        let mut p = ModelPicker::new(test_models());
        open_picker(&mut p, SONNET_SPEC);
        assert!(matches!(
            p.handle_key(kb::TOGGLE_FAVORITE.to_key_event()),
            ModelPickerAction::Consumed
        ));

        navigate_to_model(&mut p, OPUS_SPEC, "Anthropic");
        assert!(matches!(
            p.handle_key(kb::TOGGLE_FAVORITE.to_key_event()),
            ModelPickerAction::ToggleFavorite(spec) if spec == OPUS_SPEC
        ));
        assert!(p.is_open());
    }

    #[test]
    fn the_selection_follows_a_model_between_recent_and_favorites() {
        let mut p = ModelPicker::new(test_models());
        p.set_recents(vec![SWAPPED_SPEC.into(), SONNET_SPEC.into()]);
        open_picker(&mut p, SONNET_SPEC);
        navigate_to_model(&mut p, SWAPPED_SPEC, RECENT_SECTION);

        p.set_favorites(vec![SWAPPED_SPEC.into()]);
        assert_eq!(
            selected_row(&p),
            (SWAPPED_SPEC.into(), Some(FAVORITES_SECTION.into()))
        );

        p.set_favorites(Vec::new());
        assert_eq!(
            selected_row(&p),
            (SWAPPED_SPEC.into(), Some(RECENT_SECTION.into()))
        );
    }

    #[test]
    fn a_job_page_lists_favorites_and_toggles_them() {
        let mut p = ModelPicker::new(test_models());
        p.set_favorites(vec![OPUS_SPEC.into()]);
        open_job_picker(&mut p, SONNET_SPEC, ModelPurpose::Goal);

        assert_eq!(shortlisted_specs(&p, FAVORITES_SECTION), [OPUS_SPEC]);
        navigate_to_model(&mut p, OPUS_SPEC, FAVORITES_SECTION);
        assert!(matches!(
            p.handle_key(kb::TOGGLE_FAVORITE.to_key_event()),
            ModelPickerAction::ToggleFavorite(spec) if spec == OPUS_SPEC
        ));
    }

    const FIRST_ENDPOINT: &str = "local";
    const SECOND_ENDPOINT: &str = "tunnel";
    const BROKEN_ENDPOINT: &str = "broken";
    const LENDER: &str = "hub-fingerprint";
    const ENDPOINT_URL: &str = "http://127.0.0.1:8080/v1";
    const ENDPOINT_AUTHORITY: &str = "127.0.0.1:8080";
    const ENDPOINT_MODEL: &str = "embed-small";
    const BROKEN_ERROR: &str = "base_url must use https";
    const LARGER_MODEL: &str = "embed-large";
    const UNLABELLED_MODEL: &str = "chat";
    const LIST_REFUSED: &str = "the key was refused";
    const SAVED_KEY_DETAIL: &str = "key: saved";
    const OPENAI_PROTOCOL: &str = "openai";
    const UNEXPECTED_ENDPOINT_ACTION: &str = "unexpected action for the endpoint row";
    const EMBEDDINGS_HOME_OFFSET: usize = 2;

    fn endpoint(name: &str) -> DecisionEndpoint {
        DecisionEndpoint::new(
            name,
            DecisionProtocol::OpenAI,
            ENDPOINT_URL.parse().unwrap(),
        )
    }

    fn summary(name: &str) -> EndpointSummary {
        EndpointSummary {
            name: name.into(),
            protocol: OPENAI_PROTOCOL,
            model: ENDPOINT_MODEL.into(),
            host: ENDPOINT_AUTHORITY.into(),
            lent: false,
        }
    }

    fn own(name: &str) -> EndpointRow {
        EndpointRow::Endpoint(EndpointSelection::Own(name.into()))
    }

    fn endpoint_choices() -> Vec<EndpointChoice> {
        vec![
            EndpointChoice {
                name: BROKEN_ENDPOINT.into(),
                endpoint: Err(BROKEN_ERROR.into()),
                key: None,
                hub: None,
            },
            EndpointChoice {
                name: FIRST_ENDPOINT.into(),
                endpoint: Ok(summary(FIRST_ENDPOINT)),
                key: Some(KeySource::Stored),
                hub: None,
            },
            EndpointChoice {
                name: SECOND_ENDPOINT.into(),
                endpoint: Ok(summary(SECOND_ENDPOINT)),
                key: None,
                hub: None,
            },
        ]
    }

    /// Both classes list the same endpoints; `active` is the active
    /// embedding endpoint every open reads.
    fn endpoints_picker(
        models: Arc<ArcSwapOption<Vec<String>>>,
        active: Option<&'static str>,
    ) -> ModelPicker {
        ModelPicker::new(models)
            .with_decision_source(endpoint_choices)
            .with_embedding_source(endpoint_choices, move || active.map(summary))
    }

    fn open_endpoints(
        picker: &mut ModelPicker,
        class: EndpointClass,
        active: Option<&'static str>,
    ) {
        let active_decision = match class {
            EndpointClass::Decisions => active.map(endpoint),
            EndpointClass::Embeddings => None,
        };
        picker.open(
            &current_model(SONNET_SPEC),
            &ModelPolicy::default(),
            active_decision,
        );
        if class == EndpointClass::Embeddings {
            picker.set_active_embedding(active.map(summary));
        }
        picker.open_endpoints_page(class);
    }

    fn endpoint_rows(picker: &ModelPicker, class: EndpointClass) -> Vec<EndpointRow> {
        picker
            .load_entries()
            .into_iter()
            .filter_map(|entry| entry.endpoint)
            .filter(|(row_class, _)| *row_class == class)
            .map(|(_, row)| row)
            .collect()
    }

    fn selected_endpoint(picker: &ModelPicker) -> Option<(EndpointClass, EndpointRow)> {
        picker
            .picker
            .selected_item()
            .and_then(|entry| entry.endpoint.clone())
    }

    fn select_endpoint(picker: &mut ModelPicker, class: EndpointClass, row: EndpointRow) {
        let selected = picker.track_anchor(|p| {
            p.picker
                .select_item_by(|entry| entry.endpoint == Some((class, row.clone())))
        });
        assert!(selected);
    }

    #[test_case(EndpointClass::Decisions, None, 0; "decisions_off")]
    #[test_case(EndpointClass::Decisions, Some(SECOND_ENDPOINT), 0; "decisions_active")]
    #[test_case(EndpointClass::Embeddings, None, EMBEDDINGS_HOME_OFFSET; "embeddings_off")]
    #[test_case(EndpointClass::Embeddings, Some(SECOND_ENDPOINT), EMBEDDINGS_HOME_OFFSET; "embeddings_active")]
    fn home_lists_each_endpoint_row_after_the_jobs(
        class: EndpointClass,
        active: Option<&'static str>,
        offset: usize,
    ) {
        let mut p = endpoints_picker(test_models(), active);
        let active_decision = active
            .filter(|_| class == EndpointClass::Decisions)
            .map(endpoint);
        p.open(
            &current_model(SONNET_SPEC),
            &ModelPolicy::default(),
            active_decision,
        );

        let entries = p.load_entries();
        let index = entries
            .iter()
            .position(|entry| entry.endpoint == Some((class, EndpointRow::Menu)))
            .unwrap();
        let row = &entries[index];
        let labels = class.labels();
        let (suffix, detail) = match active {
            Some(name) => (name, OPENAI_PROTOCOL),
            None => (ENDPOINT_OFF, labels.off_detail),
        };
        assert_eq!(index, ModelPurpose::ALL.len() + offset);
        assert_eq!(row.section(), Some(JOBS_SECTION));
        assert_eq!(row.label(), labels.row);
        assert_eq!(row.suffix(), Some(suffix));
        assert!(row.detail.starts_with(detail), "{}", row.detail);
    }

    #[test_case(EndpointClass::Decisions; "decisions")]
    #[test_case(EndpointClass::Embeddings; "embeddings")]
    fn an_endpoint_row_opens_its_page_and_escape_returns_to_it(class: EndpointClass) {
        let mut p = endpoints_picker(test_models(), None);
        open_picker(&mut p, SONNET_SPEC);
        select_endpoint(&mut p, class, EndpointRow::Menu);

        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Endpoints(class));
        assert!(render(&mut p).contains(class.labels().add_row));

        assert!(matches!(
            p.handle_key(key(KeyCode::Esc)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert_eq!(selected_endpoint(&p), Some((class, EndpointRow::Menu)));
    }

    #[test_case(EndpointClass::Decisions, None, EndpointRow::Off; "decisions_off")]
    #[test_case(EndpointClass::Decisions, Some(SECOND_ENDPOINT), own(SECOND_ENDPOINT); "decisions_active")]
    #[test_case(EndpointClass::Embeddings, None, EndpointRow::Off; "embeddings_off")]
    #[test_case(EndpointClass::Embeddings, Some(SECOND_ENDPOINT), own(SECOND_ENDPOINT); "embeddings_active")]
    fn the_page_lists_off_every_endpoint_and_add(
        class: EndpointClass,
        active: Option<&'static str>,
        preselected: EndpointRow,
    ) {
        let mut p = endpoints_picker(test_models(), None);
        open_endpoints(&mut p, class, active);

        assert_eq!(
            endpoint_rows(&p, class),
            [
                EndpointRow::Off,
                own(BROKEN_ENDPOINT),
                own(FIRST_ENDPOINT),
                own(SECOND_ENDPOINT),
                EndpointRow::Add,
            ]
        );
        assert_eq!(selected_endpoint(&p), Some((class, preselected)));
        let marked = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.selected)
            .count();
        assert_eq!(marked, 1);
    }

    #[test_case(FIRST_ENDPOINT, OPENAI_PROTOCOL, SAVED_KEY_DETAIL; "valid")]
    #[test_case(BROKEN_ENDPOINT, ENDPOINT_INVALID, BROKEN_ERROR; "invalid")]
    fn endpoint_rows_say_how_they_connect(name: &str, suffix: &str, detail: &str) {
        let mut p = endpoints_picker(test_models(), None);
        open_endpoints(&mut p, EndpointClass::Decisions, None);

        let row = p
            .load_entries()
            .into_iter()
            .find(|entry| entry.endpoint == Some((EndpointClass::Decisions, own(name))))
            .unwrap();
        assert_eq!(row.suffix(), Some(suffix));
        assert!(row.detail.contains(detail), "{}", row.detail);
        if row.suffix() != Some(ENDPOINT_INVALID) {
            assert!(row.detail.contains(ENDPOINT_AUTHORITY), "{}", row.detail);
        }
    }

    #[test_case(EndpointClass::Decisions, EndpointRow::Off, Some(None); "decisions_off")]
    #[test_case(EndpointClass::Decisions, own(SECOND_ENDPOINT), Some(Some(SECOND_ENDPOINT)); "decisions_endpoint")]
    #[test_case(EndpointClass::Decisions, EndpointRow::Add, None; "decisions_add")]
    #[test_case(EndpointClass::Embeddings, EndpointRow::Off, Some(None); "embeddings_off")]
    #[test_case(EndpointClass::Embeddings, own(SECOND_ENDPOINT), Some(Some(SECOND_ENDPOINT)); "embeddings_endpoint")]
    #[test_case(EndpointClass::Embeddings, EndpointRow::Add, None; "embeddings_add")]
    fn enter_on_an_endpoint_row_names_the_choice(
        class: EndpointClass,
        row: EndpointRow,
        expected: Option<Option<&str>>,
    ) {
        let mut p = endpoints_picker(test_models(), None);
        open_endpoints(&mut p, class, Some(FIRST_ENDPOINT));
        select_endpoint(&mut p, class, row);

        match (class, p.handle_key(key(KeyCode::Enter)), expected) {
            (EndpointClass::Decisions, ModelPickerAction::SelectDecision(name), Some(expected))
            | (
                EndpointClass::Embeddings,
                ModelPickerAction::SelectEmbedding(name),
                Some(expected),
            ) => {
                assert_eq!(name.as_ref().map(EndpointSelection::name), expected);
            }
            (EndpointClass::Decisions, ModelPickerAction::AddDecisionEndpoint, None)
            | (EndpointClass::Embeddings, ModelPickerAction::AddEmbeddingEndpoint, None) => {}
            _ => panic!("{UNEXPECTED_ENDPOINT_ACTION}"),
        }
    }

    /// An endpoint the hub lends lists as the hub's, is marked while the
    /// hub's is in use, and choosing it names the hub.
    #[test]
    fn a_lent_endpoint_lists_as_the_hubs_and_is_chosen_from_it() {
        let lent = || {
            vec![EndpointChoice {
                name: SECOND_ENDPOINT.into(),
                endpoint: Ok(EndpointSummary {
                    lent: true,
                    ..summary(SECOND_ENDPOINT)
                }),
                key: Some(KeySource::Hub),
                hub: Some(LENDER.into()),
            }]
        };
        let chosen = EndpointSelection::Hub {
            hub: LENDER.into(),
            name: SECOND_ENDPOINT.into(),
        };
        let mut p = ModelPicker::new(test_models()).with_embedding_source(lent, || None);
        open_endpoints(&mut p, EndpointClass::Embeddings, None);
        p.set_active_embedding(Some(EndpointSummary {
            lent: true,
            ..summary(SECOND_ENDPOINT)
        }));

        let row = p
            .load_entries()
            .into_iter()
            .find(|entry| entry.selected && entry.endpoint.is_some())
            .unwrap();
        assert_eq!(
            row.endpoint,
            Some((
                EndpointClass::Embeddings,
                EndpointRow::Endpoint(chosen.clone())
            ))
        );
        assert_eq!(
            row.suffix(),
            Some(format!("{OPENAI_PROTOCOL}{DETAIL_SEPARATOR}{ENDPOINT_FROM_HUB}").as_str())
        );
        select_endpoint(
            &mut p,
            EndpointClass::Embeddings,
            EndpointRow::Endpoint(chosen.clone()),
        );
        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::SelectEmbedding(Some(picked)) if picked == chosen
        ));
    }

    #[test]
    fn a_new_active_embedding_shows_on_the_open_page() {
        let mut p = endpoints_picker(test_models(), None);
        open_endpoints(&mut p, EndpointClass::Embeddings, None);

        p.set_active_embedding(Some(summary(SECOND_ENDPOINT)));

        let selected: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.selected)
            .filter_map(|entry| entry.endpoint)
            .collect();
        assert_eq!(
            selected,
            [(EndpointClass::Embeddings, own(SECOND_ENDPOINT))]
        );
    }

    #[test]
    fn the_endpoint_filter_narrows_the_page() {
        let mut p = endpoints_picker(test_models(), None);
        open_endpoints(&mut p, EndpointClass::Decisions, None);

        p.handle_paste(SECOND_ENDPOINT);

        assert_eq!(
            selected_endpoint(&p),
            Some((EndpointClass::Decisions, own(SECOND_ENDPOINT)))
        );
    }

    #[test_case(true; "endpoints_page")]
    #[test_case(false; "home_row")]
    fn toggling_a_favorite_on_an_endpoint_row_does_nothing(on_page: bool) {
        let mut p = endpoints_picker(test_models(), None);
        if on_page {
            open_endpoints(&mut p, EndpointClass::Decisions, None);
            select_endpoint(&mut p, EndpointClass::Decisions, own(FIRST_ENDPOINT));
        } else {
            open_picker(&mut p, SONNET_SPEC);
            select_endpoint(&mut p, EndpointClass::Decisions, EndpointRow::Menu);
        }

        assert!(matches!(
            p.handle_key(kb::TOGGLE_FAVORITE.to_key_event()),
            ModelPickerAction::Consumed
        ));
        assert!(p.favorites().is_empty());
        assert!(p.is_open());
    }

    #[test]
    fn the_endpoint_selection_survives_a_refresh() {
        let models = test_models();
        let mut p = endpoints_picker(Arc::clone(&models), None);
        open_endpoints(&mut p, EndpointClass::Decisions, None);
        let row = (EndpointClass::Decisions, own(SECOND_ENDPOINT));
        select_endpoint(&mut p, row.0, row.1.clone());

        models.store(Some(Arc::new(vec![SWAPPED_SPEC.into()])));
        assert_eq!(p.refresh(), Dirty::YES);

        assert_eq!(selected_endpoint(&p), Some(row));
    }

    fn listed(id: &str, suggested: bool) -> ListedModel {
        ListedModel {
            id: id.into(),
            suggested,
            widths: Vec::new(),
        }
    }

    fn model_row(id: &str, suggested: bool) -> EndpointRow {
        EndpointRow::Model {
            endpoint: FIRST_ENDPOINT.into(),
            model: listed(id, suggested),
        }
    }

    fn first_endpoint_models() -> EndpointModels {
        EndpointModels {
            name: FIRST_ENDPOINT.into(),
            listed: Ok(vec![
                listed(ENDPOINT_MODEL, true),
                listed(LARGER_MODEL, true),
                listed(UNLABELLED_MODEL, false),
            ]),
        }
    }

    /// The picker, where the test answers for the endpoints' servers, and
    /// which endpoints were asked.
    fn listing_picker(
        choices: fn() -> Vec<EndpointChoice>,
    ) -> (ModelPicker, Sender<EndpointModels>, Receiver<Vec<String>>) {
        let (answer, listing) = flume::unbounded();
        let (ask, asked) = flume::unbounded();
        let answers = RefCell::new(Some(listing));
        let picker = ModelPicker::new(test_models())
            .with_decision_source(choices)
            .with_embedding_source(choices, || None)
            .with_models_source(move |_, names| {
                ask.send(names).unwrap();
                answers.take().unwrap()
            });
        (picker, answer, asked)
    }

    #[test_case(EndpointClass::Decisions; "decisions")]
    #[test_case(EndpointClass::Embeddings; "embeddings")]
    fn the_other_models_of_an_endpoint_follow_and_can_be_chosen(class: EndpointClass) {
        let (mut p, answer, _asked) = listing_picker(endpoint_choices);
        open_endpoints(&mut p, class, None);
        select_endpoint(&mut p, class, own(SECOND_ENDPOINT));
        assert!(render(&mut p).contains(LISTING_MODELS.trim()));

        answer.send(first_endpoint_models()).unwrap();
        drop(answer);
        assert_eq!(p.refresh(), Dirty::YES);

        assert_eq!(selected_endpoint(&p), Some((class, own(SECOND_ENDPOINT))));
        assert!(!render(&mut p).contains(LISTING_MODELS.trim()));
        let models: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| matches!(entry.endpoint, Some((_, EndpointRow::Model { .. }))))
            .map(|entry| (entry.section().unwrap().to_owned(), entry.id))
            .collect();
        assert_eq!(
            models,
            [
                (
                    format!("{FIRST_ENDPOINT}{ENDPOINT_MODELS}"),
                    LARGER_MODEL.to_owned()
                ),
                (
                    format!("{FIRST_ENDPOINT}{ENDPOINT_OTHER_MODELS}"),
                    UNLABELLED_MODEL.to_owned()
                ),
            ]
        );

        select_endpoint(&mut p, class, model_row(LARGER_MODEL, true));
        match (class, p.handle_key(key(KeyCode::Enter))) {
            (
                EndpointClass::Decisions,
                ModelPickerAction::SelectDecisionModel { endpoint, model },
            )
            | (
                EndpointClass::Embeddings,
                ModelPickerAction::SelectEmbeddingModel { endpoint, model },
            ) => {
                assert_eq!(endpoint, FIRST_ENDPOINT);
                assert_eq!(model.id, LARGER_MODEL);
            }
            _ => panic!("{UNEXPECTED_ENDPOINT_ACTION}"),
        }
    }

    #[test]
    fn an_endpoint_whose_models_were_not_listed_says_why() {
        let (mut p, answer, _asked) = listing_picker(endpoint_choices);
        open_endpoints(&mut p, EndpointClass::Decisions, None);

        answer
            .send(EndpointModels {
                name: FIRST_ENDPOINT.into(),
                listed: Err(LIST_REFUSED.into()),
            })
            .unwrap();
        assert_eq!(p.refresh(), Dirty::YES);

        let refused: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.detail.contains(LIST_REFUSED))
            .filter_map(|entry| entry.endpoint)
            .collect();
        assert_eq!(refused, [(EndpointClass::Decisions, own(FIRST_ENDPOINT))]);
    }

    #[test]
    fn a_lent_endpoint_is_not_asked_and_takes_no_models_of_its_namesake() {
        let (mut p, answer, asked) = listing_picker(|| {
            let mut choices = endpoint_choices();
            choices.push(EndpointChoice {
                name: FIRST_ENDPOINT.into(),
                endpoint: Ok(EndpointSummary {
                    lent: true,
                    ..summary(FIRST_ENDPOINT)
                }),
                key: Some(KeySource::Hub),
                hub: Some(LENDER.into()),
            });
            choices
        });
        open_endpoints(&mut p, EndpointClass::Decisions, None);
        assert_eq!(asked.recv().unwrap(), [FIRST_ENDPOINT, SECOND_ENDPOINT]);

        answer.send(first_endpoint_models()).unwrap();
        assert_eq!(p.refresh(), Dirty::YES);

        let offers = endpoint_rows(&p, EndpointClass::Decisions)
            .into_iter()
            .filter(|row| *row == model_row(LARGER_MODEL, true))
            .count();
        assert_eq!(offers, 1);
    }

    fn image_spec(spec: &str) -> ImageSpec {
        spec.parse().unwrap()
    }

    fn image_choices() -> Vec<ImageChoice> {
        let model = |id: &str, pricing: ImagePricing| ImageModel {
            backend: IMAGE_BACKEND.into(),
            id: id.into(),
            display_name: id.to_uppercase(),
            default: false,
            pricing,
            price_periods: Vec::new(),
            max_references: 0,
            qualities: Vec::new(),
            seed: false,
            note: None,
            source: String::new(),
        };
        vec![
            ImageChoice {
                spec: image_spec(PRICED_IMAGE),
                backend_display: IMAGE_BACKEND_DISPLAY.into(),
                entry: Some(model(
                    PRICED_IMAGE_ID,
                    ImagePricing::PerMegapixel {
                        first: 0.03,
                        extra: 0.015,
                        input: 0.0,
                    },
                )),
                login_hint: None,
            },
            ImageChoice {
                spec: image_spec(SIGNED_OUT_IMAGE),
                backend_display: SIGNED_OUT_DISPLAY.into(),
                entry: None,
                login_hint: Some(IMAGE_LOGIN_HINT.into()),
            },
        ]
    }

    fn images_picker(picked: Option<&'static str>) -> ModelPicker {
        ModelPicker::new(test_models())
            .with_image_source(image_choices, move || picked.map(image_spec))
    }

    fn image_rows(picker: &ModelPicker) -> Vec<ImageRow> {
        picker
            .load_entries()
            .into_iter()
            .filter_map(|entry| entry.image)
            .collect()
    }

    fn selected_image(picker: &ModelPicker) -> Option<ImageRow> {
        picker
            .picker
            .selected_item()
            .and_then(|entry| entry.image.clone())
    }

    fn select_image(picker: &mut ModelPicker, row: ImageRow) {
        let selected = picker.track_anchor(|p| {
            p.picker
                .select_item_by(|entry| entry.image == Some(row.clone()))
        });
        assert!(selected);
    }

    fn open_images(picker: &mut ModelPicker) {
        picker.open_images(&current_model(SONNET_SPEC), &ModelPolicy::default(), None);
    }

    #[test_case(None, IMAGES_DEFAULT_SUFFIX, IMAGES_DEFAULT_DETAIL; "default")]
    #[test_case(Some(PRICED_IMAGE), IMAGES_PICKED_SUFFIX, PRICED_IMAGE; "picked")]
    fn home_lists_the_images_row_after_decisions(
        picked: Option<&'static str>,
        suffix: &str,
        detail: &str,
    ) {
        let mut p = images_picker(picked);
        open_picker(&mut p, SONNET_SPEC);

        let entries = p.load_entries();
        let index = entries
            .iter()
            .position(|entry| entry.image == Some(ImageRow::Menu))
            .unwrap();
        let row = &entries[index];
        assert_eq!(index, ModelPurpose::ALL.len() + 1);
        assert_eq!(row.section(), Some(JOBS_SECTION));
        assert_eq!(row.label(), IMAGES_ROW);
        assert_eq!(row.suffix(), Some(suffix));
        assert_eq!(row.detail, detail);
    }

    #[test]
    fn the_images_row_opens_its_page_and_escape_returns_to_it() {
        let mut p = images_picker(None);
        open_picker(&mut p, SONNET_SPEC);
        select_image(&mut p, ImageRow::Menu);

        assert!(matches!(
            p.handle_key(key(KeyCode::Enter)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Images);
        assert!(render(&mut p).contains(SIGNED_OUT_DISPLAY));

        assert!(matches!(
            p.handle_key(key(KeyCode::Esc)),
            ModelPickerAction::Consumed
        ));
        assert_eq!(p.page, PickerPage::Home);
        assert_eq!(selected_image(&p), Some(ImageRow::Menu));
    }

    #[test_case(None, ImageRow::Default; "default")]
    #[test_case(Some(SIGNED_OUT_IMAGE), ImageRow::Model(image_spec(SIGNED_OUT_IMAGE)); "picked")]
    fn the_images_page_lists_default_then_every_model(
        picked: Option<&'static str>,
        preselected: ImageRow,
    ) {
        let mut p = images_picker(picked);
        open_images(&mut p);

        assert_eq!(
            image_rows(&p),
            [
                ImageRow::Default,
                ImageRow::Model(image_spec(PRICED_IMAGE)),
                ImageRow::Model(image_spec(SIGNED_OUT_IMAGE)),
            ]
        );
        assert_eq!(selected_image(&p), Some(preselected));
    }

    #[test_case(PRICED_IMAGE, PRICED_IMAGE_LABEL, Some(PRICED_IMAGE_PRICE), PRICED_IMAGE; "priced")]
    #[test_case(SIGNED_OUT_IMAGE, SIGNED_OUT_IMAGE_ID, None, IMAGE_LOGIN_HINT; "signed_out")]
    fn image_rows_show_price_and_credential(
        spec: &str,
        label: &str,
        suffix: Option<&str>,
        detail: &str,
    ) {
        let mut p = images_picker(None);
        open_images(&mut p);

        let row = p
            .load_entries()
            .into_iter()
            .find(|entry| entry.image == Some(ImageRow::Model(image_spec(spec))))
            .unwrap();
        assert_eq!(row.label(), label);
        assert_eq!(row.suffix(), suffix);
        assert!(row.detail.contains(detail), "{}", row.detail);
    }

    #[test_case(ImageRow::Default, None; "default")]
    #[test_case(ImageRow::Model(image_spec(PRICED_IMAGE)), Some(PRICED_IMAGE); "model")]
    fn enter_on_an_image_row_names_the_model(row: ImageRow, expected: Option<&str>) {
        let mut p = images_picker(None);
        open_images(&mut p);
        select_image(&mut p, row);

        let ModelPickerAction::SelectImage(spec) = p.handle_key(key(KeyCode::Enter)) else {
            panic!("{UNEXPECTED_IMAGE_ACTION}");
        };
        assert_eq!(spec.map(|spec| spec.to_string()).as_deref(), expected);
    }

    #[test]
    fn a_new_pick_moves_the_selected_mark() {
        let mut p = images_picker(None);
        open_images(&mut p);

        p.set_image_pick(Some(image_spec(PRICED_IMAGE)));

        let marked: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.selected)
            .filter_map(|entry| entry.image)
            .collect();
        assert_eq!(marked, [ImageRow::Model(image_spec(PRICED_IMAGE))]);
    }

    #[test]
    fn discovered_images_join_their_backend_and_failures_are_named() {
        let (answer, listing) = flume::bounded(1);
        let answers = RefCell::new(Some(listing));
        let mut p = images_picker(None).with_discovered_images(move || answers.take().unwrap());
        open_images(&mut p);
        select_image(&mut p, ImageRow::Model(image_spec(SIGNED_OUT_IMAGE)));

        answer
            .send(DiscoveredImages {
                choices: vec![ImageChoice {
                    spec: image_spec(DISCOVERED_IMAGE),
                    backend_display: IMAGE_BACKEND_DISPLAY.into(),
                    entry: None,
                    login_hint: None,
                }],
                failures: vec![(SIGNED_OUT_DISPLAY.into(), LIST_REFUSED.into())],
            })
            .unwrap();
        assert_eq!(p.refresh(), Dirty::YES);

        assert_eq!(
            image_rows(&p),
            [
                ImageRow::Default,
                ImageRow::Model(image_spec(PRICED_IMAGE)),
                ImageRow::Model(image_spec(DISCOVERED_IMAGE)),
                ImageRow::Model(image_spec(SIGNED_OUT_IMAGE)),
            ]
        );
        assert_eq!(
            selected_image(&p),
            Some(ImageRow::Model(image_spec(SIGNED_OUT_IMAGE)))
        );
        let info = p.picker.info_text().unwrap();
        assert!(info.contains(SIGNED_OUT_DISPLAY) && info.contains(LIST_REFUSED));
    }

    fn discovered(id: &str, pricing: ModelPricing) -> ModelInfo {
        ModelInfo {
            pricing: Some(pricing),
            ..ModelInfo::id_only(id.into())
        }
    }

    const OX_SPEC: &str = "openrouter/stealth/ox-alpha";
    const PAID_ID: &str = "vendor/paid-model";
    const PAID_PRICING: ModelPricing = ModelPricing {
        tiers: ModelPricing::UNTIERED,
        input: 3.0,
        output: 15.0,
        cache_write: 0.0,
        cache_read: 0.0,
        fast: None,
    };

    fn register_openrouter_models() {
        model_registry::set_known_models(
            "openrouter",
            vec![
                discovered("stealth/ox-alpha", ModelPricing::ZERO),
                discovered(PAID_ID, PAID_PRICING),
            ],
        );
    }

    #[test]
    fn zero_priced_discovery_marks_entry_free() {
        register_openrouter_models();
        let entry = parse_model_entry(OX_SPEC, &ProvidersConfig::default()).unwrap();
        assert!(
            entry.detail.starts_with(FREE_LABEL),
            "zero-priced discovery must mark the entry free"
        );
    }

    #[test]
    fn paid_discovery_not_marked_free() {
        register_openrouter_models();
        let entry = parse_model_entry(
            &format!("openrouter/{PAID_ID}"),
            &ProvidersConfig::default(),
        )
        .unwrap();
        assert!(
            !entry.detail.starts_with(FREE_LABEL),
            "paid discovery must not mark the entry free"
        );
    }

    #[test]
    fn free_models_sort_before_paid_within_a_provider() {
        register_openrouter_models();
        let models = Arc::new(ArcSwapOption::empty());
        models.store(Some(Arc::new(vec![
            format!("openrouter/{PAID_ID}"),
            OX_SPEC.into(),
        ])));
        let mut p = ModelPicker::new(models);
        open_picker(&mut p, SONNET_SPEC);
        let entries: Vec<_> = p
            .load_entries()
            .into_iter()
            .filter(|entry| entry.spec.starts_with("openrouter/"))
            .collect();
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["stealth/ox-alpha", PAID_ID]);
    }
}
