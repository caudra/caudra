use std::iter;

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use flume::Receiver;

use caudra_agent::decisions::{
    DecisionsError, SavedDecisionEndpoint, preset_def, save_decision_endpoint,
};
use caudra_agent::embeddings::{EmbeddingsError, SavedEmbeddingEndpoint, save_embedding_endpoint};
use caudra_agent::named_endpoints::{
    DecisionEndpoints, EmbeddingEndpoints, EndpointClass as _, KeyInput, available_models,
};
use caudra_config::api_key::env_key;
use caudra_config::decisions::{
    DECISION_PRESETS, DecisionEndpointDef, DecisionPreset, DecisionProtocol, DecisionsConfigError,
};
use caudra_config::embeddings::{
    EMBEDDING_PRESETS, EmbeddingEndpointDef, EmbeddingEndpointError, EmbeddingPreset,
    EmbeddingProtocol,
};
use caudra_config::providers::{
    self, EndpointTable, Protocol, ProviderDef, ProviderSlugError, ProvidersConfig, ProvidersFile,
    custom_provider_def, custom_provider_slug, provider_key_env,
};
use caudra_grab::grab_scope;
use caudra_providers::catalog_providers;
use caudra_providers::copilot_auth::{self, CopilotIdentity};
use caudra_providers::copilot_decisions::decision_sign_in;
use caudra_providers::endpoint_models::ListedModel;
use caudra_providers::provider_accounts::{LoginCredential, save_login};
use caudra_storage::StateDir;
use caudra_storage::auth::{
    NameError, ProviderAuthKind, ProviderCredentials, load_decision_credentials,
    load_embedding_credentials, validate_name,
};
use caudra_storage::decisions::read_active_decision_endpoint;
use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountName, StoredProviderAccount, StoredSecret,
    list_provider_accounts,
};
use caudra_workbench::text_field::{FieldKind, TextField, TextKey};

use crate::app::prefs::Prefs;
use crate::components::docs_link::DocsTopic;
use crate::components::endpoint_model_step::{Listing, ModelItem, ModelStep};
use crate::components::list_picker::{ListPicker, PickerAction, PickerItem};
use crate::components::modal::Modal;
use crate::components::tooltip::Tip;
use crate::components::{
    Overlay, SubscriptionProvider, chevron_span, field_styles, input_text_style,
};
use crate::repaint::Dirty;
use crate::theme;

const TITLE: &str = " Login ";
const CATALOG_SECTION: &str = "Providers from Models.dev";
const DETAIL_ACTIVE: &str = "active";
const DETAIL_SAVED_KEY: &str = "saved key";
const DETAIL_ENV: &str = "env";
const DETAIL_CONFIGURED: &str = "configured";
const DETAIL_SIGNED_IN: &str = "signed in";
const COPILOT_PROTOCOL_DETAIL: &str = "GitHub Copilot · /v1/decisions or /v1/systemone, by model";
const ENDPOINT_NAME_HINT: &str = "Lowercase letters, digits, - and _, then Enter";
const DECISION_PROTOCOL_TITLE: &str = " Decision protocol ";
const PLAIN_HTTP_TITLE: &str = " Plain HTTP ";
const PLAIN_HTTP_PROMPT: &str = "Allow plain HTTP? Enter to allow, Esc to edit";
const DECISION_LABELS: EndpointLabels = EndpointLabels {
    section: "Decision models",
    custom: "Custom decision endpoint...",
    name_title: " Decision endpoint name ",
    url_title: " Decision base URL ",
    plain_http_warning: "Plain HTTP sends decision context and the key unencrypted; use it only over a tunnel you trust.",
    saved: "Decision endpoint",
};
const EMBEDDING_LABELS: EndpointLabels = EndpointLabels {
    section: "Embedding models",
    custom: "Custom embedding endpoint...",
    name_title: " Embedding endpoint name ",
    url_title: " Embedding base URL ",
    plain_http_warning: "Plain HTTP sends the text to embed and the key unencrypted; use it only over a tunnel you trust.",
    saved: "Embedding endpoint",
};
const KEEPS_SAVED_KEY: &str = "Enter keeps the saved key";
const SKIPS_KEY: &str = "Enter to skip";
const NOT_ACTIVE: &str = "; saved, not active";
const ADD_PROVIDER_ACCOUNT: &str = "Add an account";
const ADD_PROVIDER_ACCOUNT_DETAIL: &str = "named after whoever signs in";
const SIGNED_OUT_DETAIL: &str = "signed out";
const SUBSCRIPTION_DETAIL: &str = "subscription";
const API_KEY_DETAIL: &str = "API key";
const PROMPT_WIDTH_PERCENT: u16 = 65;
const PROMPT_HEIGHT_PERCENT: u16 = 40;
const PROMPT_ROWS: u16 = 2;
const DONE_WIDTH_PERCENT: u16 = 50;
const DONE_HEIGHT_PERCENT: u16 = 30;

/// How a decision endpoint is saved, [`save_decision_endpoint`] outside tests.
type SaveDecision = fn(
    &StateDir,
    &str,
    DecisionEndpointDef,
    Option<&str>,
) -> Result<SavedDecisionEndpoint, DecisionsError>;

/// How an embedding endpoint is saved, [`save_embedding_endpoint`] outside
/// tests.
type SaveEmbedding = fn(
    &StateDir,
    &str,
    EmbeddingEndpointDef,
    Option<&str>,
) -> Result<SavedEmbeddingEndpoint, EmbeddingsError>;

const PROTOCOLS: &[(&str, &str)] = &[
    ("openai", "OpenAI Chat Completions"),
    ("openai-responses", "OpenAI Responses API"),
    ("anthropic", "Anthropic"),
    ("google", "Google Gemini"),
];

#[derive(Clone)]
struct ProviderItem {
    slug: String,
    display_name: String,
    stored_auth: Option<ProviderAuthKind>,
    has_env: bool,
    configured: bool,
    section: Option<&'static str>,
    kind: ItemKind,
}

#[derive(Clone)]
enum ItemKind {
    Chat,
    Endpoint { draft: EndpointDraft, active: bool },
    CustomEndpoint(EndpointClass),
}

impl ProviderItem {
    fn endpoint_class(&self) -> Option<EndpointClass> {
        match &self.kind {
            ItemKind::Endpoint { draft, .. } => Some(draft.class()),
            ItemKind::Chat | ItemKind::CustomEndpoint(_) => None,
        }
    }
}

impl PickerItem for ProviderItem {
    fn label(&self) -> &str {
        &self.display_name
    }

    fn section(&self) -> Option<&str> {
        self.section
    }

    fn detail(&self) -> Option<&str> {
        if matches!(self.kind, ItemKind::Endpoint { active: true, .. }) {
            Some(DETAIL_ACTIVE)
        } else if self.stored_auth.is_some()
            && matches!(&self.kind, ItemKind::Endpoint { draft, .. } if draft.signs_in())
        {
            Some(DETAIL_SIGNED_IN)
        } else if self.stored_auth == Some(ProviderAuthKind::OAuth) {
            Some("oauth")
        } else if self.stored_auth == Some(ProviderAuthKind::ApiKey) {
            Some(
                if matches!(self.kind, ItemKind::Chat)
                    && CopilotIdentity::from_slug(&self.slug).is_some()
                {
                    "saved token"
                } else {
                    DETAIL_SAVED_KEY
                },
            )
        } else if self.has_env {
            Some(DETAIL_ENV)
        } else if self.configured {
            Some(DETAIL_CONFIGURED)
        } else {
            None
        }
    }
}

/// Which kind of named endpoint a `/login` row configures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndpointClass {
    Decision,
    Embedding,
}

struct EndpointLabels {
    section: &'static str,
    custom: &'static str,
    name_title: &'static str,
    url_title: &'static str,
    plain_http_warning: &'static str,
    /// What the done message calls a saved endpoint.
    saved: &'static str,
}

impl EndpointClass {
    const fn labels(self) -> &'static EndpointLabels {
        match self {
            Self::Decision => &DECISION_LABELS,
            Self::Embedding => &EMBEDDING_LABELS,
        }
    }

    fn stored_key(self, storage: &StateDir, name: &str) -> bool {
        let stored = match self {
            Self::Decision => load_decision_credentials(storage, name),
            Self::Embedding => load_embedding_credentials(storage, name),
        };
        stored.ok().flatten().is_some()
    }

    fn active(self, storage: &StateDir) -> Option<String> {
        match self {
            Self::Decision => read_active_decision_endpoint(storage),
            Self::Embedding => ACTIVE_EMBEDDING_ENDPOINT.read(storage),
        }
    }
}

#[derive(Clone)]
enum EndpointDef {
    Decision(DecisionEndpointDef),
    Embedding(EmbeddingEndpointDef),
}

/// Starts asking a draft's server for its models, signed with the key given.
type Discover = fn(StateDir, EndpointDraft, String) -> Receiver<Listing>;

fn discover_models(storage: StateDir, draft: EndpointDraft, api_key: String) -> Receiver<Listing> {
    let (listed, listing) = flume::bounded(1);
    smol::unblock(move || {
        let _ = listed.send(draft.listed_models(&storage, &api_key));
    })
    .detach();
    listing
}

/// A decision or embedding endpoint on its way to `providers.toml`.
#[derive(Clone)]
struct EndpointDraft {
    name: String,
    display_name: String,
    def: EndpointDef,
}

impl EndpointDraft {
    fn custom(name: String, def: EndpointDef) -> Self {
        Self {
            display_name: name.clone(),
            name,
            def,
        }
    }

    fn custom_decision(name: String, protocol: DecisionProtocol) -> Self {
        Self::custom(
            name,
            EndpointDef::Decision(DecisionEndpointDef {
                protocol,
                base_url: String::new(),
                model: None,
                api_key: None,
                allow_http: None,
                images: None,
                usage_provider: None,
            }),
        )
    }

    fn custom_embedding(name: String) -> Self {
        Self::custom(
            name,
            EndpointDef::Embedding(EmbeddingEndpointDef {
                protocol: EmbeddingProtocol::OpenAI,
                base_url: String::new(),
                model: String::new(),
                dimensions: None,
                api_key: None,
                allow_http: None,
                usage_provider: None,
            }),
        )
    }

    fn class(&self) -> EndpointClass {
        match self.def {
            EndpointDef::Decision(_) => EndpointClass::Decision,
            EndpointDef::Embedding(_) => EndpointClass::Embedding,
        }
    }

    fn base_url(&self) -> &str {
        match &self.def {
            EndpointDef::Decision(def) => &def.base_url,
            EndpointDef::Embedding(def) => &def.base_url,
        }
    }

    fn key_env(&self) -> Option<&str> {
        match &self.def {
            EndpointDef::Decision(def) => def.key_env(),
            EndpointDef::Embedding(def) => def.key_env(),
        }
    }

    /// Whether it sends a Copilot sign-in rather than a key.
    fn signs_in(&self) -> bool {
        matches!(&self.def, EndpointDef::Decision(def) if def.signs_in())
    }

    /// Whether the sign-in it sends exists now.
    fn signed_in(&self) -> bool {
        match &self.def {
            EndpointDef::Decision(def) => def
                .resolve(&self.name)
                .is_ok_and(|endpoint| decision_sign_in(&endpoint.base_url).is_ok()),
            EndpointDef::Embedding(_) => false,
        }
    }

    /// The draft at `base_url`, consent to plain HTTP asked for again.
    fn at(&self, base_url: &str, allow_http: Option<bool>) -> Self {
        let mut draft = self.clone();
        let base_url = base_url.trim().to_owned();
        match &mut draft.def {
            EndpointDef::Decision(def) => {
                def.base_url = base_url;
                def.allow_http = allow_http;
            }
            EndpointDef::Embedding(def) => {
                def.base_url = base_url;
                def.allow_http = allow_http;
            }
        }
        draft
    }

    fn needs_allow_http(&self) -> bool {
        match &self.def {
            EndpointDef::Decision(def) => def.needs_allow_http(),
            EndpointDef::Embedding(def) => def.needs_allow_http(),
        }
    }

    /// The model the model step starts from: a decision protocol has a
    /// default, an embedding server does not.
    fn model(&self) -> &str {
        match &self.def {
            EndpointDef::Decision(def) => def
                .model
                .as_deref()
                .unwrap_or_else(|| def.protocol.default_model()),
            EndpointDef::Embedding(def) => &def.model,
        }
    }

    /// Whether [`Self::model`] is its own rather than its protocol's default.
    fn names_model(&self) -> bool {
        match &self.def {
            EndpointDef::Decision(def) => def.model.is_some(),
            EndpointDef::Embedding(_) => true,
        }
    }

    fn with_model(mut self, model: &ListedModel) -> Self {
        match &mut self.def {
            EndpointDef::Decision(def) => DecisionEndpoints::use_model(def, model),
            EndpointDef::Embedding(def) => EmbeddingEndpoints::use_model(def, model),
        }
        self
    }

    /// The models its server lists, signed with `api_key`, or as a blank
    /// key would save it.
    fn listed_models(self, storage: &StateDir, api_key: &str) -> Listing {
        let file = ProvidersFile::load().map_err(|error| error.to_string())?;
        let key = KeyInput::typed(Some(api_key));
        match self.def {
            EndpointDef::Decision(def) => {
                available_models::<DecisionEndpoints>(&file, storage, &self.name, Some((def, key)))
            }
            EndpointDef::Embedding(def) => {
                available_models::<EmbeddingEndpoints>(&file, storage, &self.name, Some((def, key)))
            }
        }
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }

    /// Why `base_url` would never save, or `None` while it might: blank, valid,
    /// or plain HTTP that waits for consent.
    fn url_error(&self, base_url: &str) -> Option<String> {
        let draft = self.at(base_url, None);
        if draft.base_url().is_empty() || draft.needs_allow_http() {
            return None;
        }
        match &draft.def {
            EndpointDef::Decision(def) => def.resolve(&draft.name).err().map(inline_error),
            EndpointDef::Embedding(def) => def
                .resolve_base_url(&draft.name)
                .err()
                .map(inline_embedding_error),
        }
    }

    fn url_hint(&self) -> String {
        let (example, path) = match &self.def {
            EndpointDef::Decision(def) => {
                (def.protocol.preset().base_url, def.protocol.endpoint_path())
            }
            EndpointDef::Embedding(def) => {
                (EMBEDDING_PRESETS[0].base_url, def.protocol.endpoint_path())
            }
        };
        format!("API base such as {example}, not the full endpoint: Caudra appends {path}")
    }

    /// Where to get a key, for a preset that names a page.
    fn key_url(&self) -> Option<&'static str> {
        match self.class() {
            EndpointClass::Decision => {
                DecisionPreset::find(&self.name).and_then(|preset| preset.key_url)
            }
            EndpointClass::Embedding => {
                EmbeddingPreset::find(&self.name).and_then(|preset| preset.key_url)
            }
        }
    }
}

/// What the done message reports of a saved endpoint.
struct SavedEndpoint {
    protocol: &'static str,
    model: String,
    active: bool,
    allow_http: bool,
}

struct DecisionProtocolItem(DecisionProtocol);

impl PickerItem for DecisionProtocolItem {
    fn label(&self) -> &str {
        self.0.as_str()
    }

    fn detail(&self) -> Option<&str> {
        Some(match &self.0 {
            DecisionProtocol::Copilot => COPILOT_PROTOCOL_DETAIL,
            protocol => protocol.endpoint_path(),
        })
    }
}

#[derive(Clone, Copy)]
enum LoginMethod {
    Oauth,
    ApiKey,
}

struct AuthMethodItem {
    method: LoginMethod,
    label: &'static str,
    detail: &'static str,
}

impl PickerItem for AuthMethodItem {
    fn label(&self) -> &str {
        self.label
    }

    fn detail(&self) -> Option<&str> {
        Some(self.detail)
    }
}

/// Where a sign-in to a provider that already has provider accounts lands.
struct ProviderAccountChoice {
    label: String,
    detail: Option<String>,
    provider_account: Option<ProviderAccountName>,
}

impl PickerItem for ProviderAccountChoice {
    fn label(&self) -> &str {
        &self.label
    }

    fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }
}

struct PlanItem {
    key: String,
    display_name: String,
    base_url: String,
}

impl PickerItem for PlanItem {
    fn label(&self) -> &str {
        &self.display_name
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.base_url)
    }
}

struct ProtocolItem(&'static str, &'static str);

impl PickerItem for ProtocolItem {
    fn label(&self) -> &str {
        self.1
    }
}

#[derive(Clone)]
struct CustomInfo {
    base_url: String,
    protocol: String,
}

#[derive(Clone)]
struct ProviderKey {
    slug: String,
    plan: Option<String>,
    display_name: String,
    custom: Option<CustomInfo>,
    builtin_url: Option<String>,
    api_key_optional: bool,
}

/// What the key typed at [`Step::EnterKey`] is for.
#[derive(Clone)]
enum KeyTarget {
    Provider(ProviderKey),
    Endpoint(EndpointDraft),
}

impl KeyTarget {
    fn display_name(&self) -> &str {
        match self {
            Self::Provider(provider) => &provider.display_name,
            Self::Endpoint(draft) => &draft.display_name,
        }
    }
}

enum Step {
    Closed,
    PickProvider(ListPicker<ProviderItem>),
    PickProviderAccount {
        picker: ListPicker<ProviderAccountChoice>,
        slug: String,
        display_name: String,
    },
    PickAuthMethod {
        picker: ListPicker<AuthMethodItem>,
        provider: SubscriptionProvider,
    },
    PickPlan {
        picker: ListPicker<PlanItem>,
        slug: String,
    },
    CustomName {
        input: TextField,
    },
    CustomProtocol {
        picker: ListPicker<ProtocolItem>,
        slug: String,
    },
    CustomUrl {
        input: TextField,
        slug: String,
        protocol: String,
    },
    BuiltinUrl {
        input: TextField,
        slug: String,
        display_name: String,
    },
    EndpointName {
        input: TextField,
        class: EndpointClass,
    },
    DecisionProtocol {
        picker: ListPicker<DecisionProtocolItem>,
        name: String,
    },
    EndpointUrl {
        input: TextField,
        draft: EndpointDraft,
    },
    EndpointHttp {
        draft: EndpointDraft,
    },
    EndpointModel {
        step: Box<ModelStep>,
        draft: EndpointDraft,
        api_key: String,
    },
    EnterKey {
        input: TextField,
        target: KeyTarget,
        hint: String,
    },
    Done {
        message: String,
    },
}

enum StepAction {
    None,
    GoPickProviderAccount {
        slug: String,
        display_name: String,
        choices: Vec<ProviderAccountChoice>,
    },
    GoEnterKey(KeyTarget),
    GoPickAuthMethod {
        provider: SubscriptionProvider,
    },
    GoOauth {
        provider: SubscriptionProvider,
    },
    GoPickPlan {
        slug: String,
    },
    GoCustomName,
    GoCustomProtocol {
        slug: String,
    },
    GoCustomUrl {
        slug: String,
        protocol: String,
    },
    GoBuiltinUrl {
        slug: String,
        display_name: String,
    },
    GoEndpointName(EndpointClass),
    GoDecisionProtocol {
        name: String,
    },
    GoEndpointUrl(EndpointDraft),
    GoEndpointHttp(EndpointDraft),
    GoEndpointModel {
        draft: EndpointDraft,
        api_key: String,
    },
    SaveEndpoint {
        draft: EndpointDraft,
        api_key: String,
    },
    GoDone {
        message: String,
        model_spec: Option<String>,
        slug: String,
    },
    GoEndpointDone {
        message: String,
        action: LoginPickerAction,
    },
    GoError {
        message: String,
    },
    Copy(String),
    Back,
    Close,
}

pub struct LoginPicker {
    step: Step,
    provider_items: Vec<ProviderItem>,
    storage: Option<caudra_storage::StateDir>,
    save_decision: SaveDecision,
    save_embedding: SaveEmbedding,
    discover: Discover,
    /// The provider account this sign-in refreshes; `None` adds one.
    provider_account: Option<ProviderAccountName>,
}

impl LoginPicker {
    pub fn new() -> Self {
        Self {
            step: Step::Closed,
            provider_items: Vec::new(),
            storage: None,
            save_decision: save_decision_endpoint,
            save_embedding: save_embedding_endpoint,
            discover: discover_models,
            provider_account: None,
        }
    }

    /// Starts a sign-in to `slug` past the provider list, as `/provider_accounts`
    /// asks: to `provider_account` again, or as a new provider account when `None`.
    pub fn open_provider(
        &mut self,
        storage: StateDir,
        slug: &str,
        provider_account: Option<ProviderAccountName>,
    ) -> LoginPickerAction {
        self.open(storage);
        self.provider_account = provider_account;
        let display_name = self
            .provider_items
            .iter()
            .find(|item| item.slug == slug)
            .map(|item| item.display_name.clone())
            .unwrap_or_else(|| {
                providers::resolve_display_name(slug, ProvidersConfig::load().get(slug))
            });
        self.transition(provider_route(slug.to_owned(), display_name))
    }

    /// The provider list with the cursor on the first decision endpoint.
    pub fn open_decisions(&mut self, storage: StateDir) {
        self.open_at(storage, EndpointClass::Decision);
    }

    /// The provider list with the cursor on the first embedding endpoint.
    pub fn open_embeddings(&mut self, storage: StateDir) {
        self.open_at(storage, EndpointClass::Embedding);
    }

    fn open_at(&mut self, storage: StateDir, class: EndpointClass) {
        self.open(storage);
        if let Step::PickProvider(picker) = &mut self.step {
            picker.select_item_by(|item| item.endpoint_class() == Some(class));
        }
    }

    #[cfg(test)]
    pub(crate) fn on_decision_row(&self) -> bool {
        self.on_endpoint_row(EndpointClass::Decision)
    }

    #[cfg(test)]
    pub(crate) fn on_embedding_row(&self) -> bool {
        self.on_endpoint_row(EndpointClass::Embedding)
    }

    #[cfg(test)]
    fn on_endpoint_row(&self, class: EndpointClass) -> bool {
        matches!(
            &self.step,
            Step::PickProvider(list)
                if list.selected_item().and_then(ProviderItem::endpoint_class) == Some(class)
        )
    }

    pub fn open(&mut self, storage: caudra_storage::StateDir) {
        let builtins = providers::all_builtins();
        let config = providers::ProvidersConfig::load();
        let mut items: Vec<ProviderItem> = builtins
            .iter()
            .map(|b| {
                let stored_auth = stored_kind(&storage, b.slug);
                let has_env = match CopilotIdentity::from_slug(b.slug) {
                    Some(identity) => copilot_auth::env_override(identity).is_some(),
                    None => {
                        provider_key_env(b.slug, config.get(b.slug)).is_some_and(|v| holds_key(&v))
                    }
                };
                let configured = stored_auth.is_none()
                    && !has_env
                    && config.get(b.slug).is_some_and(|d| d.base_url.is_some());
                ProviderItem {
                    slug: b.slug.to_string(),
                    display_name: b.display_name.to_string(),
                    stored_auth,
                    has_env,
                    configured,
                    section: None,
                    kind: ItemKind::Chat,
                }
            })
            .collect();

        for (slug, def) in &config.providers {
            if slug == "opencode"
                || providers::builtin_provider(slug).is_some()
                || def.is_accounts_only()
            {
                continue;
            }
            let stored_auth = stored_kind(&storage, slug);
            let has_env = provider_key_env(slug, Some(def)).is_some_and(|v| holds_key(&v));
            items.push(ProviderItem {
                slug: slug.clone(),
                display_name: def.display_name.clone().unwrap_or_else(|| slug.clone()),
                stored_auth,
                has_env,
                configured: false,
                section: None,
                kind: ItemKind::Chat,
            });
        }

        let written = ProvidersFile::load().map_or_else(
            |error| {
                tracing::warn!(%error, "providers.toml does not load; listing no saved endpoints");
                ProvidersConfig::default()
            },
            |file| file.written().clone(),
        );
        items.extend(endpoint_items(&written, &storage));

        let catalog = catalog_providers();
        let state_dir = StateDir::resolve().ok();
        for cat in catalog {
            let stored_auth = state_dir
                .as_ref()
                .and_then(|s| cat.load_key_from_storage(s))
                .map(|_| ProviderAuthKind::ApiKey);
            let has_env = cat.env_key_set().is_some();
            items.push(ProviderItem {
                slug: cat.slug.clone(),
                display_name: cat.display_name.clone(),
                stored_auth,
                has_env,
                configured: false,
                section: Some(CATALOG_SECTION),
                kind: ItemKind::Chat,
            });
        }

        items.push(ProviderItem {
            slug: "custom".to_string(),
            display_name: "Custom provider...".to_string(),
            stored_auth: None,
            has_env: false,
            configured: false,
            section: None,
            kind: ItemKind::Chat,
        });

        self.provider_items = items.clone();
        let mut picker = ListPicker::new();
        picker.open(items, TITLE);
        self.storage = Some(storage);
        self.provider_account = None;
        self.step = Step::PickProvider(picker);
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        self.handle_text(text, true)
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        match &mut self.step {
            Step::PickProvider(picker) => picker.handle_text(text, paste),
            Step::PickProviderAccount { picker, .. } => picker.handle_text(text, paste),
            Step::PickAuthMethod { picker, .. } => picker.handle_text(text, paste),
            Step::PickPlan { picker, .. } => picker.handle_text(text, paste),
            Step::CustomProtocol { picker, .. } => picker.handle_text(text, paste),
            Step::DecisionProtocol { picker, .. } => picker.handle_text(text, paste),
            Step::EndpointModel { step, .. } => step.handle_text(text, paste),
            Step::EnterKey { input, .. }
            | Step::CustomName { input }
            | Step::CustomUrl { input, .. }
            | Step::BuiltinUrl { input, .. }
            | Step::EndpointName { input, .. }
            | Step::EndpointUrl { input, .. } => {
                input.handle_text(text, paste);
                true
            }
            Step::Closed | Step::EndpointHttp { .. } | Step::Done { .. } => false,
        }
    }

    pub fn text_input_active(&self) -> bool {
        matches!(
            self.step,
            Step::CustomName { .. }
                | Step::CustomUrl { .. }
                | Step::BuiltinUrl { .. }
                | Step::EndpointName { .. }
                | Step::EndpointUrl { .. }
                | Step::EnterKey { .. }
        )
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LoginPickerAction {
        let action = match &mut self.step {
            Step::Closed => return LoginPickerAction::Consumed,
            Step::PickProvider(picker) => {
                Self::map_provider_action(picker.handle_key(key), self.storage.as_ref())
            }
            Step::PickProviderAccount {
                picker,
                slug,
                display_name,
            } => {
                let (action, provider_account) = Self::map_provider_account_action(
                    picker.handle_key(key),
                    slug.clone(),
                    display_name.clone(),
                );
                self.provider_account = provider_account;
                action
            }
            Step::PickAuthMethod { picker, provider } => {
                Self::map_auth_method_action(picker.handle_key(key), *provider)
            }
            Step::PickPlan { picker, slug } => Self::map_plan_action(picker.handle_key(key), slug),
            Step::CustomName { input } => match key.code {
                KeyCode::Enter => match custom_provider_slug(&input.text()) {
                    Ok(slug) => StepAction::GoCustomProtocol { slug },
                    Err(ProviderSlugError::Empty) => return LoginPickerAction::Consumed,
                    Err(error) => StepAction::GoError {
                        message: format!("Error: {error}"),
                    },
                },
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::CustomProtocol { picker, slug } => {
                Self::map_protocol_action(picker.handle_key(key), slug)
            }
            Step::CustomUrl {
                input,
                slug,
                protocol,
            } => match key.code {
                KeyCode::Enter => {
                    let base_url = input.text().trim().to_string();
                    if base_url.is_empty() {
                        return LoginPickerAction::Consumed;
                    }
                    StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
                        slug: slug.clone(),
                        plan: None,
                        display_name: format!("Custom ({})", slug),
                        custom: Some(CustomInfo {
                            base_url,
                            protocol: protocol.clone(),
                        }),
                        builtin_url: None,
                        api_key_optional: false,
                    }))
                }
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::EndpointName { input, class } => match key.code {
                KeyCode::Enter => {
                    let name = input.text().trim().to_ascii_lowercase();
                    match validate_name(&name) {
                        Ok(()) => match class {
                            EndpointClass::Decision => StepAction::GoDecisionProtocol { name },
                            EndpointClass::Embedding => {
                                StepAction::GoEndpointUrl(EndpointDraft::custom_embedding(name))
                            }
                        },
                        Err(NameError::Empty) => {
                            return LoginPickerAction::Consumed;
                        }
                        Err(error) => StepAction::GoError {
                            message: format!("Error: {error}"),
                        },
                    }
                }
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::DecisionProtocol { picker, name } => {
                Self::map_decision_protocol_action(picker.handle_key(key), name)
            }
            Step::EndpointUrl { input, draft } => match key.code {
                KeyCode::Enter => {
                    let base_url = input.text();
                    if base_url.trim().is_empty() || draft.url_error(&base_url).is_some() {
                        return LoginPickerAction::Consumed;
                    }
                    let draft = draft.at(&base_url, None);
                    if draft.needs_allow_http() {
                        StepAction::GoEndpointHttp(draft)
                    } else {
                        StepAction::GoEnterKey(KeyTarget::Endpoint(draft))
                    }
                }
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::EndpointHttp { draft } => match key.code {
                KeyCode::Enter => StepAction::GoEnterKey(KeyTarget::Endpoint(
                    draft.at(draft.base_url(), Some(true)),
                )),
                KeyCode::Esc => StepAction::GoEndpointUrl(draft.clone()),
                _ => StepAction::None,
            },
            Step::EndpointModel {
                step,
                draft,
                api_key,
            } => Self::map_model_action(step.handle_key(key), draft, api_key),
            Step::EnterKey { input, target, .. } => match key.code {
                KeyCode::Enter => {
                    let api_key = input.text().trim().to_string();
                    if api_key.is_empty()
                        && matches!(target, KeyTarget::Provider(provider) if !provider.api_key_optional)
                    {
                        return LoginPickerAction::Consumed;
                    }
                    let target = target.clone();
                    let Some(storage) = self.storage.clone() else {
                        self.step = Step::Closed;
                        return LoginPickerAction::Close;
                    };
                    match target {
                        KeyTarget::Provider(provider) => save_provider_key(
                            &storage,
                            provider,
                            api_key,
                            self.provider_account.as_ref(),
                        ),
                        KeyTarget::Endpoint(draft) => {
                            StepAction::GoEndpointModel { draft, api_key }
                        }
                    }
                }
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::BuiltinUrl {
                input,
                slug,
                display_name,
            } => match key.code {
                KeyCode::Enter => {
                    let mut base_url = input.text().trim().to_string();
                    if base_url.is_empty() {
                        base_url = providers::resolve_base_url(slug, None).unwrap_or_default();
                    }
                    StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
                        slug: slug.clone(),
                        plan: None,
                        display_name: display_name.clone(),
                        custom: None,
                        builtin_url: Some(base_url),
                        api_key_optional: true,
                    }))
                }
                KeyCode::Esc => StepAction::Back,
                _ => return Self::edit(input, key),
            },
            Step::Done { .. } => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                    StepAction::Close
                } else {
                    StepAction::None
                }
            }
        };

        self.transition(action)
    }

    fn edit(input: &mut TextField, key: KeyEvent) -> LoginPickerAction {
        match input.handle_key(key) {
            TextKey::Copy(text) | TextKey::Cut(text) => LoginPickerAction::Copy(text),
            _ => LoginPickerAction::Consumed,
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> LoginPickerAction {
        let action = match &mut self.step {
            Step::PickProvider(picker) => {
                Self::map_provider_action(picker.handle_mouse(event), self.storage.as_ref())
            }
            Step::PickProviderAccount {
                picker,
                slug,
                display_name,
            } => {
                let (action, provider_account) = Self::map_provider_account_action(
                    picker.handle_mouse(event),
                    slug.clone(),
                    display_name.clone(),
                );
                self.provider_account = provider_account;
                action
            }
            Step::PickAuthMethod { picker, provider } => {
                Self::map_auth_method_action(picker.handle_mouse(event), *provider)
            }
            Step::PickPlan { picker, slug } => {
                Self::map_plan_action(picker.handle_mouse(event), slug)
            }
            Step::CustomProtocol { picker, slug } => {
                Self::map_protocol_action(picker.handle_mouse(event), slug)
            }
            Step::DecisionProtocol { picker, name } => {
                Self::map_decision_protocol_action(picker.handle_mouse(event), name)
            }
            Step::EndpointModel {
                step,
                draft,
                api_key,
            } => Self::map_model_action(step.handle_mouse(event), draft, api_key),
            Step::Closed
            | Step::CustomName { .. }
            | Step::CustomUrl { .. }
            | Step::BuiltinUrl { .. }
            | Step::EndpointName { .. }
            | Step::EndpointUrl { .. }
            | Step::EndpointHttp { .. }
            | Step::EnterKey { .. }
            | Step::Done { .. } => return LoginPickerAction::Consumed,
        };

        self.transition(action)
    }

    /// Only the list steps have anywhere to scroll; the rest are a single
    /// text input and own no viewport.
    pub fn contains(&self, pos: Position) -> bool {
        match &self.step {
            Step::PickProvider(picker) => picker.contains(pos),
            Step::PickProviderAccount { picker, .. } => picker.contains(pos),
            Step::PickAuthMethod { picker, .. } => picker.contains(pos),
            Step::PickPlan { picker, .. } => picker.contains(pos),
            Step::CustomProtocol { picker, .. } => picker.contains(pos),
            Step::DecisionProtocol { picker, .. } => picker.contains(pos),
            Step::EndpointModel { step, .. } => step.contains(pos),
            Step::Closed
            | Step::CustomName { .. }
            | Step::CustomUrl { .. }
            | Step::BuiltinUrl { .. }
            | Step::EndpointName { .. }
            | Step::EndpointUrl { .. }
            | Step::EndpointHttp { .. }
            | Step::EnterKey { .. }
            | Step::Done { .. } => false,
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        match &mut self.step {
            Step::PickProvider(picker) => picker.scroll(delta),
            Step::PickProviderAccount { picker, .. } => picker.scroll(delta),
            Step::PickAuthMethod { picker, .. } => picker.scroll(delta),
            Step::PickPlan { picker, .. } => picker.scroll(delta),
            Step::CustomProtocol { picker, .. } => picker.scroll(delta),
            Step::DecisionProtocol { picker, .. } => picker.scroll(delta),
            Step::EndpointModel { step, .. } => step.scroll(delta),
            Step::Closed
            | Step::CustomName { .. }
            | Step::CustomUrl { .. }
            | Step::BuiltinUrl { .. }
            | Step::EndpointName { .. }
            | Step::EndpointUrl { .. }
            | Step::EndpointHttp { .. }
            | Step::EnterKey { .. }
            | Step::Done { .. } => {}
        }
    }

    /// Saves the endpoint, then its key unless `api_key` is blank, which keeps
    /// the stored key or leaves the endpoint to its environment variable.
    fn save_endpoint(&self, storage: &StateDir, draft: EndpointDraft, api_key: &str) -> StepAction {
        let class = draft.class();
        let EndpointDraft { name, def, .. } = draft;
        let saved = match def {
            EndpointDef::Decision(def) => (self.save_decision)(storage, &name, def, Some(api_key))
                .map(|saved| SavedEndpoint {
                    protocol: saved.endpoint.protocol.as_str(),
                    model: saved.endpoint.model,
                    active: saved.active,
                    allow_http: saved.endpoint.allow_http,
                })
                .map_err(|error| error.to_string()),
            EndpointDef::Embedding(def) => {
                (self.save_embedding)(storage, &name, def, Some(api_key))
                    .map(|saved| SavedEndpoint {
                        protocol: saved.endpoint.protocol.as_str(),
                        model: saved.endpoint.model,
                        active: saved.active,
                        allow_http: saved.endpoint.allow_http,
                    })
                    .map_err(|error| error.to_string())
            }
        };
        match saved {
            Ok(saved) => StepAction::GoEndpointDone {
                message: done_message(class, &name, &saved),
                action: match class {
                    EndpointClass::Decision => LoginPickerAction::DecisionConfigured {
                        name,
                        activate: saved.active,
                    },
                    EndpointClass::Embedding => LoginPickerAction::Consumed,
                },
            },
            Err(error) => StepAction::GoError {
                message: format!("Error: {error}"),
            },
        }
    }

    /// An endpoint that takes no key goes on to its model, the Copilot
    /// Enterprise preset at the API of the signed-in account.
    fn signed_in_model(mut draft: EndpointDraft) -> StepAction {
        if let Some(preset) = DecisionPreset::find(&draft.name)
            && draft.base_url().is_empty()
        {
            match preset_def(preset) {
                Ok(def) => draft.def = EndpointDef::Decision(def),
                Err(error) => {
                    return StepAction::GoError {
                        message: format!("Error: {error}"),
                    };
                }
            }
        }
        StepAction::GoEndpointModel {
            draft,
            api_key: String::new(),
        }
    }

    /// A provider that already has provider accounts asks which one the sign-in is
    /// for before it goes on.
    fn map_provider_action(
        action: PickerAction<ProviderItem>,
        storage: Option<&StateDir>,
    ) -> StepAction {
        match action {
            PickerAction::Select(item) => {
                if let ItemKind::Endpoint { draft, .. } = item.kind {
                    StepAction::GoEnterKey(KeyTarget::Endpoint(draft))
                } else if let ItemKind::CustomEndpoint(class) = item.kind {
                    StepAction::GoEndpointName(class)
                } else if item.slug == "custom" {
                    StepAction::GoCustomName
                } else {
                    let config = ProvidersConfig::load();
                    let def = config.get(&item.slug);
                    let display_name =
                        if providers::builtin_provider(&item.slug).is_some() || def.is_some() {
                            providers::resolve_display_name(&item.slug, def)
                        } else {
                            item.display_name.clone()
                        };
                    let choices = storage
                        .map(|storage| provider_account_choices(storage, &item.slug, def))
                        .unwrap_or_default();
                    match choices.is_empty() {
                        true => provider_route(item.slug, display_name),
                        false => StepAction::GoPickProviderAccount {
                            slug: item.slug,
                            display_name,
                            choices,
                        },
                    }
                }
            }
            PickerAction::Close => StepAction::Close,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    fn map_provider_account_action(
        action: PickerAction<ProviderAccountChoice>,
        slug: String,
        display_name: String,
    ) -> (StepAction, Option<ProviderAccountName>) {
        match action {
            PickerAction::Select(choice) => {
                (provider_route(slug, display_name), choice.provider_account)
            }
            PickerAction::Close => (StepAction::Back, None),
            PickerAction::Copy(text) => (StepAction::Copy(text), None),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                (StepAction::None, None)
            }
        }
    }

    fn map_auth_method_action(
        action: PickerAction<AuthMethodItem>,
        provider: SubscriptionProvider,
    ) -> StepAction {
        match action {
            PickerAction::Select(item) => match item.method {
                LoginMethod::Oauth => StepAction::GoOauth { provider },
                LoginMethod::ApiKey => StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
                    slug: provider.slug().into(),
                    plan: None,
                    display_name: provider.display_name().into(),
                    custom: None,
                    builtin_url: None,
                    api_key_optional: false,
                })),
            },
            PickerAction::Close => StepAction::Back,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    fn map_plan_action(action: PickerAction<PlanItem>, slug: &str) -> StepAction {
        match action {
            PickerAction::Select(item) => {
                let config = providers::ProvidersConfig::load();
                StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
                    slug: slug.to_string(),
                    plan: Some(item.key.clone()),
                    display_name: providers::resolve_display_name(slug, config.get(slug)),
                    custom: None,
                    builtin_url: None,
                    api_key_optional: false,
                }))
            }
            PickerAction::Close => StepAction::Back,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    fn map_protocol_action(action: PickerAction<ProtocolItem>, slug: &str) -> StepAction {
        match action {
            PickerAction::Select(item) => StepAction::GoCustomUrl {
                slug: slug.to_string(),
                protocol: item.0.to_string(),
            },
            PickerAction::Close => StepAction::Back,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    fn map_decision_protocol_action(
        action: PickerAction<DecisionProtocolItem>,
        name: &str,
    ) -> StepAction {
        match action {
            PickerAction::Select(item) => {
                StepAction::GoEndpointUrl(EndpointDraft::custom_decision(name.into(), item.0))
            }
            PickerAction::Close => StepAction::Back,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    fn map_model_action(
        action: PickerAction<ModelItem>,
        draft: &EndpointDraft,
        api_key: &str,
    ) -> StepAction {
        match action {
            PickerAction::Select(item) => StepAction::SaveEndpoint {
                draft: if item.changes_nothing() {
                    draft.clone()
                } else {
                    draft.clone().with_model(&item.model)
                },
                api_key: api_key.to_owned(),
            },
            PickerAction::Close => StepAction::Back,
            PickerAction::Copy(text) => StepAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                StepAction::None
            }
        }
    }

    /// Takes in the models an endpoint's server listed, which wakes nothing.
    pub fn refresh(&mut self) -> Dirty {
        match &mut self.step {
            Step::EndpointModel { step, .. } => step.refresh(),
            _ => Dirty::NO,
        }
    }

    fn transition(&mut self, action: StepAction) -> LoginPickerAction {
        match action {
            StepAction::None => LoginPickerAction::Consumed,
            StepAction::GoEnterKey(KeyTarget::Endpoint(draft)) if draft.signs_in() => {
                self.transition(Self::signed_in_model(draft))
            }
            StepAction::GoEnterKey(target) => {
                let hint = match &target {
                    KeyTarget::Provider(provider) => {
                        if provider.custom.is_none()
                            && let Some(url) = providers::resolve_login_url(
                                &provider.slug,
                                provider.plan.as_deref(),
                            )
                            && let Err(e) = open::that(&url)
                        {
                            tracing::warn!(error = %e, url, "failed to open browser");
                        }
                        if provider.api_key_optional {
                            "Paste API key, or Enter to skip"
                        } else {
                            "Paste API key, then Enter"
                        }
                        .to_owned()
                    }
                    KeyTarget::Endpoint(draft) => endpoint_key_hint(self.storage.as_ref(), draft),
                };
                self.step = Step::EnterKey {
                    input: TextField::new(FieldKind::Line).secret(),
                    target,
                    hint,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoEndpointName(class) => {
                self.step = Step::EndpointName {
                    input: TextField::new(FieldKind::Line),
                    class,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoDecisionProtocol { name } => {
                let mut picker = ListPicker::new();
                picker.open(
                    DecisionProtocol::ALL
                        .into_iter()
                        .map(DecisionProtocolItem)
                        .collect(),
                    DECISION_PROTOCOL_TITLE,
                );
                self.step = Step::DecisionProtocol { picker, name };
                LoginPickerAction::Consumed
            }
            StepAction::GoEndpointUrl(draft) => {
                self.step = Step::EndpointUrl {
                    input: TextField::with_text(FieldKind::Line, draft.base_url()),
                    draft,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoEndpointHttp(draft) => {
                self.step = Step::EndpointHttp { draft };
                LoginPickerAction::Consumed
            }
            StepAction::GoEndpointModel { draft, api_key } => {
                let Some(storage) = self.storage.clone() else {
                    return self.transition(StepAction::Close);
                };
                let listing = (self.discover)(storage, draft.clone(), api_key.clone());
                self.step = Step::EndpointModel {
                    step: Box::new(ModelStep::open(
                        format!(" {} model ", draft.name),
                        draft.model(),
                        draft.names_model(),
                        listing,
                    )),
                    draft,
                    api_key,
                };
                LoginPickerAction::Consumed
            }
            StepAction::SaveEndpoint { draft, api_key } => {
                let Some(storage) = self.storage.clone() else {
                    return self.transition(StepAction::Close);
                };
                let action = self.save_endpoint(&storage, draft, &api_key);
                self.transition(action)
            }
            StepAction::GoEndpointDone { message, action } => {
                self.step = Step::Done { message };
                action
            }
            StepAction::GoPickAuthMethod { provider } => {
                let items = vec![
                    AuthMethodItem {
                        method: LoginMethod::Oauth,
                        label: "Subscription OAuth",
                        detail: match provider {
                            SubscriptionProvider::Anthropic => "Claude subscription",
                            SubscriptionProvider::OpenAi => "ChatGPT/Codex subscription",
                            SubscriptionProvider::Xai => "SuperGrok or X Premium subscription",
                            SubscriptionProvider::Copilot(_) => "GitHub Copilot subscription",
                        },
                    },
                    AuthMethodItem {
                        method: LoginMethod::ApiKey,
                        label: "API key",
                        detail: "provider console key",
                    },
                ];
                let mut picker = ListPicker::new();
                picker.open(
                    items,
                    format!(" {} authentication ", provider.display_name()),
                );
                self.step = Step::PickAuthMethod { picker, provider };
                LoginPickerAction::Consumed
            }
            StepAction::GoOauth { provider } => {
                let config = ProvidersConfig::load();
                let Some(model_spec) =
                    providers::resolve_default_model(provider.slug(), config.get(provider.slug()))
                else {
                    return self.transition(StepAction::GoError {
                        message: format!(
                            "No default model configured for {}",
                            provider.display_name()
                        ),
                    });
                };
                self.step = Step::Closed;
                LoginPickerAction::AuthenticateProvider {
                    provider,
                    model_spec,
                    provider_account: self.provider_account.take(),
                }
            }
            StepAction::GoPickProviderAccount {
                slug,
                display_name,
                choices,
            } => {
                let mut picker = ListPicker::new();
                picker.open(choices, format!(" {display_name} account "));
                self.step = Step::PickProviderAccount {
                    picker,
                    slug,
                    display_name,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoBuiltinUrl { slug, display_name } => {
                let config = providers::ProvidersConfig::load();
                let default =
                    providers::resolve_base_url(&slug, config.get(&slug)).unwrap_or_default();
                self.step = Step::BuiltinUrl {
                    input: TextField::with_text(FieldKind::Line, &default),
                    slug,
                    display_name,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoPickPlan { slug } => {
                let builtin = providers::builtin_provider(&slug);
                let plans = builtin.and_then(|b| b.plans).unwrap_or(&[]);
                let plan_items: Vec<PlanItem> = plans
                    .iter()
                    .map(|(key, plan)| PlanItem {
                        key: key.to_string(),
                        display_name: plan.display_name.to_string(),
                        base_url: plan.base_url.to_string(),
                    })
                    .collect();
                let display = providers::resolve_display_name(&slug, None);
                let mut plan_picker = ListPicker::new();
                plan_picker.open(plan_items, format!(" {display} plan "));
                self.step = Step::PickPlan {
                    picker: plan_picker,
                    slug,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoCustomName => {
                self.step = Step::CustomName {
                    input: TextField::new(FieldKind::Line),
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoCustomProtocol { slug } => {
                let items: Vec<ProtocolItem> = PROTOCOLS
                    .iter()
                    .map(|(name, display)| ProtocolItem(name, display))
                    .collect();
                let mut picker = ListPicker::new();
                picker.open(items, " Protocol ");
                self.step = Step::CustomProtocol { picker, slug };
                LoginPickerAction::Consumed
            }
            StepAction::GoCustomUrl { slug, protocol } => {
                self.step = Step::CustomUrl {
                    input: TextField::new(FieldKind::Line),
                    slug,
                    protocol,
                };
                LoginPickerAction::Consumed
            }
            StepAction::GoDone {
                message,
                model_spec,
                slug,
            } => {
                self.step = Step::Done { message };
                if let Some(spec) = model_spec {
                    LoginPickerAction::Authenticated { model_spec: spec }
                } else {
                    LoginPickerAction::Configured { slug }
                }
            }
            StepAction::GoError { message } => {
                self.step = Step::Done { message };
                LoginPickerAction::Consumed
            }
            StepAction::Copy(text) => LoginPickerAction::Copy(text),
            StepAction::Back => {
                self.provider_account = None;
                let mut picker = ListPicker::new();
                picker.open(self.provider_items.clone(), TITLE);
                self.step = Step::PickProvider(picker);
                LoginPickerAction::Consumed
            }
            StepAction::Close => {
                self.step = Step::Closed;
                LoginPickerAction::Close
            }
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("login_picker", area);
        match &mut self.step {
            Step::Closed => Rect::default(),
            Step::PickProvider(picker) => picker.view(frame, area),
            Step::PickProviderAccount { picker, .. } => picker.view(frame, area),
            Step::PickAuthMethod { picker, .. } => picker.view(frame, area),
            Step::PickPlan { picker, .. } => picker.view(frame, area),
            Step::CustomName { input } => render_prompt(
                frame,
                area,
                " Provider name ",
                "Enter provider name, then Enter",
                input,
            ),
            Step::CustomProtocol { picker, .. } => picker.view(frame, area),
            Step::CustomUrl { input, .. } => render_prompt(
                frame,
                area,
                " Base URL ",
                "Enter base URL, then Enter",
                input,
            ),
            Step::BuiltinUrl {
                input,
                display_name,
                ..
            } => render_prompt(
                frame,
                area,
                &format!(" {display_name} "),
                "Edit host URL, or Enter to confirm",
                input,
            ),
            Step::EndpointName { input, class } => render_prompt(
                frame,
                area,
                class.labels().name_title,
                ENDPOINT_NAME_HINT,
                input,
            ),
            Step::DecisionProtocol { picker, .. } => picker.view(frame, area),
            Step::EndpointUrl { input, draft } => {
                let hint = match draft.url_error(&input.text()) {
                    Some(error) => Span::styled(error, theme::current().error),
                    None => Span::styled(draft.url_hint(), theme::current().input_placeholder),
                };
                render_prompt_line(frame, area, draft.class().labels().url_title, hint, input)
            }
            Step::EndpointHttp { draft } => render_message(
                frame,
                area,
                PLAIN_HTTP_TITLE,
                &format!(
                    "{}\n{PLAIN_HTTP_PROMPT}",
                    draft.class().labels().plain_http_warning
                ),
            ),
            Step::EndpointModel { step, .. } => step.view(frame, area),
            Step::EnterKey {
                input,
                target,
                hint,
            } => render_prompt(
                frame,
                area,
                &format!(" {} ", target.display_name()),
                hint,
                input,
            ),
            Step::Done { message } => render_message(frame, area, TITLE, message),
        }
    }
}

/// A hint over a single-line field, the field panned to keep its caret shown.
fn render_prompt(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    hint: &str,
    input: &TextField,
) -> Rect {
    let hint = Span::styled(hint, theme::current().input_placeholder);
    render_prompt_line(frame, area, title, hint, input)
}

fn render_prompt_line(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    hint: Span<'_>,
    input: &TextField,
) -> Rect {
    let modal = Modal {
        title,
        width_percent: PROMPT_WIDTH_PERCENT,
        max_height_percent: PROMPT_HEIGHT_PERCENT,
    };
    let (popup, inner) = modal.render(frame, area, PROMPT_ROWS);
    let t = theme::current();
    let chevron = chevron_span();
    let width = usize::from(inner.width).saturating_sub(chevron.width());
    let mut field = input.paint(width, &field_styles(input_text_style()), true, "");
    field.spans.insert(0, chevron);
    frame.render_widget(
        Paragraph::new(vec![Line::from(hint), field]).style(t.surface_style()),
        inner,
    );
    popup
}

/// `message`, one row per line.
fn render_message(frame: &mut Frame, area: Rect, title: &str, message: &str) -> Rect {
    let modal = Modal {
        title,
        width_percent: DONE_WIDTH_PERCENT,
        max_height_percent: DONE_HEIGHT_PERCENT,
    };
    let lines: Vec<Line> = message.lines().map(Line::from).collect();
    let rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let (popup, inner) = modal.render(frame, area, rows);
    frame.render_widget(
        Paragraph::new(lines).style(theme::current().surface_style()),
        inner,
    );
    popup
}

impl Overlay for LoginPicker {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Login)
    }

    fn is_open(&self) -> bool {
        !matches!(self.step, Step::Closed)
    }

    fn close(&mut self) {
        self.step = Step::Closed;
    }

    fn tooltip(&self) -> Option<Tip> {
        match &self.step {
            Step::PickProvider(picker) => picker.tooltip(),
            Step::PickProviderAccount { picker, .. } => picker.tooltip(),
            Step::PickAuthMethod { picker, .. } => picker.tooltip(),
            Step::PickPlan { picker, .. } => picker.tooltip(),
            Step::CustomProtocol { picker, .. } => picker.tooltip(),
            Step::DecisionProtocol { picker, .. } => picker.tooltip(),
            Step::EndpointModel { step, .. } => step.tooltip(),
            _ => None,
        }
    }
}

pub enum LoginPickerAction {
    Consumed,
    Close,
    Authenticated {
        model_spec: String,
    },
    Configured {
        slug: String,
    },
    /// `provider_account` is the one the sign-in refreshes; `None` adds one.
    AuthenticateProvider {
        provider: SubscriptionProvider,
        model_spec: String,
        provider_account: Option<ProviderAccountName>,
    },
    /// `name` was saved; `activate` when it is the active endpoint now, new
    /// or re-keyed, so the running engine has to be rebuilt from it.
    DecisionConfigured {
        name: String,
        activate: bool,
    },
    Copy(String),
}

/// The strongest kind of credential the provider has stored: a subscription
/// outranks a key, as the picker labels it.
fn stored_kind(storage: &StateDir, slug: &str) -> Option<ProviderAuthKind> {
    let provider_accounts = list_provider_accounts(storage, slug).ok()?;
    let oauth = provider_accounts
        .iter()
        .any(|(_, provider_account)| matches!(provider_account.secret, StoredSecret::OAuth(_)));
    match (oauth, provider_accounts.is_empty()) {
        (true, _) => Some(ProviderAuthKind::OAuth),
        (false, false) => Some(ProviderAuthKind::ApiKey),
        (false, true) => None,
    }
}

/// The way into a sign-in to `slug`, once the provider account it is for is known.
fn provider_route(slug: String, display_name: String) -> StepAction {
    if let Some(provider) = SubscriptionProvider::from_slug(&slug) {
        return match provider.offers_api_key() {
            true => StepAction::GoPickAuthMethod { provider },
            false => StepAction::GoOauth { provider },
        };
    }
    let builtin = providers::builtin_provider(&slug);
    if builtin.and_then(|b| b.plans).is_some_and(|p| p.len() > 1) {
        return StepAction::GoPickPlan { slug };
    }
    if builtin.is_some_and(|b| b.needs_url) {
        return StepAction::GoBuiltinUrl { slug, display_name };
    }
    StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
        slug,
        plan: None,
        display_name,
        custom: None,
        builtin_url: None,
        api_key_optional: false,
    }))
}

/// "Add an account" and a way to sign in to each provider account a login can renew,
/// saved or listed in `providers.toml`, or nothing while there is none.
fn provider_account_choices(
    storage: &StateDir,
    slug: &str,
    def: Option<&ProviderDef>,
) -> Vec<ProviderAccountChoice> {
    let stored = list_provider_accounts(storage, slug).unwrap_or_default();
    let signed_out = def
        .into_iter()
        .flat_map(|def| &def.accounts)
        .filter(|entry| entry.api_key.is_none())
        .filter(|entry| stored.iter().all(|(name, _)| name.as_str() != entry.name))
        .filter_map(|entry| ProviderAccountName::new(&entry.name).ok())
        .map(|name| (name, SIGNED_OUT_DETAIL.to_owned()));
    let again: Vec<ProviderAccountChoice> = stored
        .iter()
        .map(|(name, provider_account)| (name.clone(), stored_detail(provider_account)))
        .chain(signed_out)
        .map(|(name, detail)| ProviderAccountChoice {
            label: format!("Update account {name}"),
            detail: Some(detail),
            provider_account: Some(name),
        })
        .collect();
    if again.is_empty() {
        return again;
    }
    let add = ProviderAccountChoice {
        label: ADD_PROVIDER_ACCOUNT.into(),
        detail: Some(ADD_PROVIDER_ACCOUNT_DETAIL.into()),
        provider_account: None,
    };
    iter::once(add).chain(again).collect()
}

fn stored_detail(provider_account: &StoredProviderAccount) -> String {
    match &provider_account.secret {
        StoredSecret::OAuth(_) => provider_account
            .identity
            .email
            .clone()
            .unwrap_or_else(|| SUBSCRIPTION_DETAIL.into()),
        StoredSecret::ApiKey(_) => API_KEY_DETAIL.into(),
    }
}

fn save_provider_key(
    storage: &StateDir,
    provider: ProviderKey,
    api_key: String,
    provider_account: Option<&ProviderAccountName>,
) -> StepAction {
    let ProviderKey {
        slug,
        plan,
        display_name,
        custom,
        builtin_url,
        ..
    } = provider;
    let saved = if api_key.is_empty() {
        None
    } else {
        let login = LoginCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key,
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
        };
        match save_login(storage, &slug, login, provider_account) {
            Ok(saved) => Some(saved),
            Err(e) => {
                return StepAction::GoError {
                    message: format!("Error: {e}"),
                };
            }
        }
    };
    let has_key = saved.is_some();

    let mut config = match ProvidersFile::load() {
        Ok(config) => config,
        Err(e) => {
            return StepAction::GoError {
                message: format!("Error: {e}"),
            };
        }
    };

    let needs_url = providers::builtin_provider(&slug).is_some_and(|b| b.needs_url);
    if let Some(info) = &custom {
        let provider_def = custom_provider_def(
            display_name.clone(),
            info.protocol
                .parse::<Protocol>()
                .unwrap_or(Protocol::Openai),
            info.base_url.clone(),
            Vec::new(),
            true,
        );
        if let Err(e) = config
            .upsert(slug.clone(), provider_def)
            .and_then(|()| config.save())
        {
            return StepAction::GoError {
                message: format!("Error saving config: {e}"),
            };
        }
    } else if plan.is_some() || builtin_url.is_some() || needs_url {
        let mut def = config.get(&slug).cloned().unwrap_or_default();
        def.plan = plan.clone();
        if let Some(url) = builtin_url {
            def.base_url = Some(url);
        }
        if let Err(e) = config
            .upsert(slug.clone(), def)
            .and_then(|()| config.save())
        {
            return StepAction::GoError {
                message: format!("Error saving config: {e}"),
            };
        }
    }

    let default_model = if needs_url {
        None
    } else {
        providers::resolve_default_model(&slug, config.get(&slug))
    };
    if let Some(model) = &default_model {
        Prefs::shared(storage).select_model_for_every_mode(model);
    }

    let verb = if has_key {
        "Authenticated"
    } else {
        "Configured"
    };
    StepAction::GoDone {
        message: format!(
            "{verb}: {display_name}{}{}",
            plan.as_deref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default(),
            saved
                .map(|saved| format!(", account {}", saved.id.name))
                .unwrap_or_default()
        ),
        model_spec: default_model,
        slug,
    }
}

/// Each class's presets, each as configured when it is, every other
/// configured endpoint, then the row that adds one.
fn endpoint_items(config: &ProvidersConfig, storage: &StateDir) -> Vec<ProviderItem> {
    let decision_presets = DECISION_PRESETS.iter().map(|preset| EndpointDraft {
        name: preset.name.into(),
        display_name: preset.display_name.into(),
        def: EndpointDef::Decision(
            config
                .decisions
                .get(preset.name)
                .cloned()
                .unwrap_or_else(|| preset_def(preset).unwrap_or_else(|_| preset.def())),
        ),
    });
    let decisions = config
        .decisions
        .iter()
        .filter(|(name, _)| DecisionPreset::find(name).is_none())
        .map(|(name, def)| EndpointDraft::custom(name.clone(), EndpointDef::Decision(def.clone())));
    let embedding_presets = EMBEDDING_PRESETS.iter().map(|preset| EndpointDraft {
        name: preset.name.into(),
        display_name: preset.display_name.into(),
        def: EndpointDef::Embedding(
            config
                .embeddings
                .get(preset.name)
                .cloned()
                .unwrap_or_else(|| preset.def()),
        ),
    });
    let embeddings = config
        .embeddings
        .iter()
        .filter(|(name, _)| EmbeddingPreset::find(name).is_none())
        .map(|(name, def)| {
            EndpointDraft::custom(name.clone(), EndpointDef::Embedding(def.clone()))
        });
    let configured = |draft: &EndpointDraft| match draft.class() {
        EndpointClass::Decision => config.decisions.contains_key(&draft.name),
        EndpointClass::Embedding => config.embeddings.contains_key(&draft.name),
    };
    let mut items = endpoint_rows(
        EndpointClass::Decision,
        decision_presets.chain(decisions),
        &configured,
        storage,
    );
    items.extend(endpoint_rows(
        EndpointClass::Embedding,
        embedding_presets.chain(embeddings),
        &configured,
        storage,
    ));
    items
}

/// Whether `variable` holds a key in the global environment.
fn holds_key(variable: &str) -> bool {
    matches!(env_key(variable), Ok(Some(_)))
}

fn endpoint_rows(
    class: EndpointClass,
    drafts: impl Iterator<Item = EndpointDraft>,
    configured: &impl Fn(&EndpointDraft) -> bool,
    storage: &StateDir,
) -> Vec<ProviderItem> {
    let labels = class.labels();
    let active = class.active(storage);
    drafts
        .map(|draft| ProviderItem {
            slug: draft.name.clone(),
            display_name: draft.display_name.clone(),
            stored_auth: if draft.signs_in() {
                draft.signed_in().then_some(ProviderAuthKind::OAuth)
            } else {
                class
                    .stored_key(storage, &draft.name)
                    .then_some(ProviderAuthKind::ApiKey)
            },
            has_env: draft.key_env().is_some_and(holds_key),
            configured: configured(&draft),
            section: Some(labels.section),
            kind: ItemKind::Endpoint {
                active: active.as_deref() == Some(draft.name.as_str()),
                draft,
            },
        })
        .chain([ProviderItem {
            slug: String::new(),
            display_name: labels.custom.into(),
            stored_auth: None,
            has_env: false,
            configured: false,
            section: Some(labels.section),
            kind: ItemKind::CustomEndpoint(class),
        }])
        .collect()
}

/// Where to get a key, and what a blank one does.
fn endpoint_key_hint(storage: Option<&StateDir>, draft: &EndpointDraft) -> String {
    let stored = storage.is_some_and(|storage| draft.class().stored_key(storage, &draft.name));
    let blank = match (draft.key_env(), stored) {
        (_, true) => KEEPS_SAVED_KEY.to_owned(),
        (Some(variable), false) => format!("Enter falls back to {variable}"),
        (None, false) => SKIPS_KEY.to_owned(),
    };
    match draft.key_url() {
        Some(url) => format!("Key from {url}; {blank}"),
        None => format!("Paste API key; {blank}"),
    }
}

fn done_message(class: EndpointClass, name: &str, saved: &SavedEndpoint) -> String {
    let labels = class.labels();
    let mut message = format!(
        "{}: {name} ({} · {})",
        labels.saved, saved.protocol, saved.model
    );
    if !saved.active {
        message.push_str(NOT_ACTIVE);
    }
    if saved.allow_http {
        message.push('\n');
        message.push_str(labels.plain_http_warning);
    }
    message
}

/// The reason alone: the prompt already names the endpoint and the field.
fn inline_error(error: DecisionsConfigError) -> String {
    match error {
        DecisionsConfigError::Invalid { message, .. }
        | DecisionsConfigError::InvalidEndpoint { message, .. } => message.into(),
        other => other.to_string(),
    }
}

fn inline_embedding_error(error: EmbeddingEndpointError) -> String {
    match error {
        EmbeddingEndpointError::Invalid { message, .. } => message.into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::buffer_text;
    use crate::components::keybindings::key;
    use caudra_config::config_version::CONFIG_VERSION_KEY;
    use caudra_config::decisions::COPILOT_PRESET;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
    use tempfile::TempDir;
    use test_case::test_case;

    const TEST_WIDTH: u16 = 80;
    const TEST_HEIGHT: u16 = 24;
    const CUSTOM_SLUG: &str = "custom";
    const API_KEY: &str = "sk-live-secret";
    const KEY_SHOWN: &str = "the API key is painted in the clear";
    const KEY_COPIED: &str = "the API key reached the clipboard";
    const KEY_CUT: &str = "a blocked cut still took the API key out";

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn render(picker: &mut LoginPicker) -> (Rect, String) {
        let backend = ratatui::backend::TestBackend::new(TEST_WIDTH, TEST_HEIGHT);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let mut popup = Rect::default();
        terminal
            .draw(|frame| {
                popup = picker.view(frame, frame.area());
            })
            .unwrap();
        (popup, buffer_text(terminal.backend().buffer()))
    }

    /// The key step for a custom provider, which opens no login page.
    fn entering_key() -> LoginPicker {
        let mut picker = LoginPicker::new();
        picker.transition(StepAction::GoEnterKey(KeyTarget::Provider(ProviderKey {
            slug: CUSTOM_SLUG.into(),
            plan: None,
            display_name: CUSTOM_SLUG.into(),
            custom: Some(CustomInfo {
                base_url: String::new(),
                protocol: String::new(),
            }),
            builtin_url: None,
            api_key_optional: false,
        })));
        picker
    }

    #[test_case(key::SELECT_ALL.to_key_event() ; "select_all")]
    #[test_case(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT) ; "shift_home")]
    fn the_api_key_is_masked_and_never_copied(select: KeyEvent) {
        let mut picker = entering_key();
        picker.handle_paste(API_KEY);
        picker.handle_key(select);

        for chord in [key::QUIT, key::CUT] {
            assert!(
                matches!(
                    picker.handle_key(chord.to_key_event()),
                    LoginPickerAction::Consumed
                ),
                "{KEY_COPIED}"
            );
        }
        assert!(
            matches!(&picker.step, Step::EnterKey { input, .. } if input.text() == API_KEY),
            "{KEY_CUT}"
        );
        let (_, screen) = render(&mut picker);
        assert!(!screen.contains(API_KEY), "{KEY_SHOWN}");
    }

    #[test]
    fn mouse_selects_provider_through_provider_transition() {
        let mut provider_picker = ListPicker::new();
        provider_picker.open(
            vec![ProviderItem {
                slug: "custom".into(),
                display_name: "Custom provider...".into(),
                stored_auth: None,
                has_env: false,
                configured: false,
                section: None,
                kind: ItemKind::Chat,
            }],
            TITLE,
        );
        let mut picker = LoginPicker::new();
        picker.step = Step::PickProvider(provider_picker);
        let (popup, _) = render(&mut picker);
        let column = popup.x + 1;
        let row = popup.y + 1;

        assert!(matches!(
            picker.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
            LoginPickerAction::Consumed
        ));
        assert!(matches!(
            picker.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), column, row)),
            LoginPickerAction::Consumed
        ));
        assert!(matches!(picker.step, Step::CustomName { .. }));
    }

    #[test]
    fn subscription_provider_prompts_for_method_before_authenticating() {
        let mut provider_picker = ListPicker::new();
        provider_picker.open(
            vec![ProviderItem {
                slug: "anthropic".into(),
                display_name: "Anthropic".into(),
                stored_auth: None,
                has_env: false,
                configured: false,
                section: None,
                kind: ItemKind::Chat,
            }],
            TITLE,
        );
        let mut picker = LoginPicker::new();
        picker.step = Step::PickProvider(provider_picker);

        assert!(matches!(
            picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            LoginPickerAction::Consumed
        ));
        assert!(matches!(picker.step, Step::PickAuthMethod { .. }));
        assert!(matches!(
            picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            LoginPickerAction::AuthenticateProvider {
                provider: SubscriptionProvider::Anthropic,
                ..
            }
        ));
    }

    #[test_case(CopilotIdentity::Public ; "public")]
    #[test_case(CopilotIdentity::Enterprise ; "enterprise")]
    fn copilot_goes_straight_to_github_sign_in(identity: CopilotIdentity) {
        let mut provider_picker = ListPicker::new();
        provider_picker.open(
            vec![ProviderItem {
                slug: identity.slug().into(),
                display_name: identity.display_name().into(),
                stored_auth: None,
                has_env: false,
                configured: false,
                section: None,
                kind: ItemKind::Chat,
            }],
            TITLE,
        );
        let mut picker = LoginPicker::new();
        picker.step = Step::PickProvider(provider_picker);

        let action = picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(
            action,
            LoginPickerAction::AuthenticateProvider {
                provider: SubscriptionProvider::Copilot(selected),
                model_spec,
                provider_account: None,
            } if selected == identity && model_spec.starts_with(&format!("{}/", identity.slug()))
        ));
    }

    #[test_case(CopilotIdentity::Public.slug(), "saved token" ; "copilot_token")]
    #[test_case(CopilotIdentity::Enterprise.slug(), "saved token" ; "enterprise_token")]
    #[test_case("zai", "saved key" ; "api_key")]
    fn stored_credentials_are_labelled_by_kind(slug: &str, expected: &str) {
        let item = ProviderItem {
            slug: slug.into(),
            display_name: slug.into(),
            stored_auth: Some(ProviderAuthKind::ApiKey),
            has_env: false,
            configured: false,
            section: None,
            kind: ItemKind::Chat,
        };
        assert_eq!(item.detail(), Some(expected));
    }

    #[test]
    fn custom_provider_can_select_openai_responses() {
        let mut picker = LoginPicker::new();
        assert!(matches!(
            picker.transition(StepAction::GoCustomProtocol {
                slug: "custom".into(),
            }),
            LoginPickerAction::Consumed
        ));

        picker.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(
            picker.step,
            Step::CustomUrl {
                ref slug,
                ref protocol,
                ..
            } if slug == "custom" && protocol == "openai-responses"
        ));
    }

    #[test]
    fn reserved_custom_name_explains_the_refusal() {
        let mut picker = LoginPicker::new();
        picker.step = Step::CustomName {
            input: TextField::with_text(FieldKind::Line, " Version "),
        };

        picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(
            &picker.step,
            Step::Done { message } if message.contains(&ProviderSlugError::Reserved { key: CONFIG_VERSION_KEY }.to_string())
        ));
    }

    #[test]
    fn mouse_is_consumed_without_changing_non_list_steps() {
        let mut picker = LoginPicker::new();
        picker.step = Step::CustomName {
            input: TextField::with_text(FieldKind::Line, "unchanged"),
        };

        assert!(matches!(
            picker.handle_mouse(mouse(MouseEventKind::Moved, 0, 0)),
            LoginPickerAction::Consumed
        ));
        assert!(matches!(
            &picker.step,
            Step::CustomName { input } if input.text() == "unchanged"
        ));

        picker.step = Step::Done {
            message: "complete".into(),
        };
        assert!(matches!(
            picker.handle_mouse(mouse(MouseEventKind::Moved, 0, 0)),
            LoginPickerAction::Consumed
        ));
        assert!(matches!(
            &picker.step,
            Step::Done { message } if message == "complete"
        ));
    }

    const TUNNEL: &str = "tunnel";
    const TYPED_TUNNEL: &str = " Tunnel ";
    const EMBEDDING_MODEL: &str = "embed-small";
    const LISTED_MODEL: &str = "listed-model";
    const REMOTE_HTTP_URL: &str = "http://100.64.0.2:8080/v1";
    const LOOPBACK_HTTP_URL: &str = "http://127.0.0.1:8080/v1";
    const REMOTE_HTTPS_URL: &str = "https://models.example.test/v1";
    const FULL_DECISIONS_URL: &str = "https://api.openai.com/v1/decisions";
    const FULL_EMBEDDINGS_URL: &str = "https://api.openai.com/v1/embeddings";
    const NOT_A_URL: &str = "decisions example";
    const SHOWN_ERROR_CHARS: usize = 24;
    const NOT_ON_URL: &str = "the flow left the base URL step";
    const NOT_ON_MODEL: &str = "the flow never reached the model step";
    const NO_ERROR: &str = "the URL was accepted";
    const NOT_LISTED: &str = "the provider list did not open";

    fn enter() -> KeyEvent {
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
    }

    fn saved_in_memory(
        _storage: &StateDir,
        name: &str,
        def: DecisionEndpointDef,
        _api_key: Option<&str>,
    ) -> Result<SavedDecisionEndpoint, DecisionsError> {
        Ok(SavedDecisionEndpoint {
            endpoint: def.resolve(name)?,
            added: true,
            active: true,
        })
    }

    fn saved_embedding_in_memory(
        _storage: &StateDir,
        name: &str,
        def: EmbeddingEndpointDef,
        _api_key: Option<&str>,
    ) -> Result<SavedEmbeddingEndpoint, EmbeddingsError> {
        Ok(SavedEmbeddingEndpoint {
            endpoint: def.resolve(name)?,
            added: true,
            active: true,
        })
    }

    fn nothing_listed(_: StateDir, _: EndpointDraft, _: String) -> Receiver<Listing> {
        flume::bounded(1).1
    }

    /// One model, only for the key typed.
    fn listed_for_the_key(_: StateDir, _: EndpointDraft, api_key: String) -> Receiver<Listing> {
        let (listed, listing) = flume::bounded(1);
        let models = (api_key == API_KEY).then(|| ListedModel {
            id: LISTED_MODEL.into(),
            suggested: true,
            widths: Vec::new(),
        });
        listed.send(Ok(models.into_iter().collect())).unwrap();
        listing
    }

    /// The endpoint rows of an empty `providers.toml`, saving in memory.
    fn endpoint_picker() -> (TempDir, LoginPicker) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut list = ListPicker::new();
        list.open(endpoint_items(&ProvidersConfig::default(), &storage), TITLE);
        let mut picker = LoginPicker::new();
        picker.save_decision = saved_in_memory;
        picker.save_embedding = saved_embedding_in_memory;
        picker.discover = nothing_listed;
        picker.storage = Some(storage);
        picker.step = Step::PickProvider(list);
        (tmp, picker)
    }

    fn select(picker: &mut LoginPicker, row: impl Fn(&ProviderItem) -> bool) {
        let Step::PickProvider(list) = &mut picker.step else {
            panic!("{NOT_LISTED}");
        };
        assert!(list.select_item_by(row));
    }

    /// A custom endpoint named, and for a decision endpoint given the OpenAI
    /// protocol, at its URL.
    fn at_custom_url(class: EndpointClass) -> (TempDir, LoginPicker) {
        let (tmp, mut picker) = endpoint_picker();
        select(
            &mut picker,
            |item| matches!(item.kind, ItemKind::CustomEndpoint(custom) if custom == class),
        );
        picker.handle_key(enter());
        assert!(matches!(picker.step, Step::EndpointName { .. }));
        picker.handle_paste(TYPED_TUNNEL);
        picker.handle_key(enter());
        if class == EndpointClass::Decision {
            assert!(matches!(&picker.step, Step::DecisionProtocol { name, .. } if name == TUNNEL));
            picker.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            picker.handle_key(enter());
        }
        assert!(matches!(
            &picker.step,
            Step::EndpointUrl { draft, .. } if draft.class() == class && match &draft.def {
                EndpointDef::Decision(def) => def.protocol == DecisionProtocol::OpenAI,
                EndpointDef::Embedding(_) => true,
            }
        ));
        (tmp, picker)
    }

    fn allow_http(draft: &EndpointDraft) -> Option<bool> {
        match &draft.def {
            EndpointDef::Decision(def) => def.allow_http,
            EndpointDef::Embedding(def) => def.allow_http,
        }
    }

    fn configured(action: LoginPickerAction) -> Option<(String, bool)> {
        match action {
            LoginPickerAction::DecisionConfigured { name, activate } => Some((name, activate)),
            _ => None,
        }
    }

    #[test_case(EndpointClass::Decision, DECISION_PRESETS[0].name, DECISION_PRESETS[0].key_url.unwrap(); "decision")]
    #[test_case(EndpointClass::Embedding, EMBEDDING_PRESETS[0].name, EMBEDDING_PRESETS[0].key_url.unwrap(); "embedding")]
    fn a_preset_goes_straight_to_its_key(class: EndpointClass, name: &str, key_url: &str) {
        let (_tmp, mut picker) = endpoint_picker();
        select(&mut picker, |item| item.endpoint_class() == Some(class));

        picker.handle_key(enter());
        assert!(matches!(
            &picker.step,
            Step::EnterKey { target: KeyTarget::Endpoint(draft), hint, .. }
                if draft.name == name && hint.contains(key_url)
        ));
        picker.handle_paste(API_KEY);
        picker.handle_key(enter());
        assert!(matches!(
            &picker.step,
            Step::EndpointModel { step, draft, .. } if step.selected() == Some(draft.model())
        ));

        let action = configured(picker.handle_key(enter()));
        let expected = (class == EndpointClass::Decision).then(|| (name.to_owned(), true));
        assert_eq!(action, expected);
        assert!(matches!(
            &picker.step,
            Step::Done { message } if message.starts_with(class.labels().saved)
        ));
    }

    #[test]
    fn a_copilot_preset_saves_without_a_key() {
        let (_tmp, mut picker) = endpoint_picker();
        select(&mut picker, |item| item.slug == COPILOT_PRESET);
        picker.handle_key(enter());
        assert!(matches!(picker.step, Step::EndpointModel { .. }));

        let action = configured(picker.handle_key(enter()));
        assert_eq!(action, Some((COPILOT_PRESET.to_owned(), true)));
        assert!(matches!(
            &picker.step,
            Step::Done { message } if message.starts_with(DECISION_LABELS.saved)
        ));
    }

    #[test_case(EndpointClass::Decision, REMOTE_HTTP_URL, true; "decision_remote_http_asks_first")]
    #[test_case(EndpointClass::Decision, LOOPBACK_HTTP_URL, false; "decision_loopback_http")]
    #[test_case(EndpointClass::Decision, REMOTE_HTTPS_URL, false; "decision_https")]
    #[test_case(EndpointClass::Embedding, REMOTE_HTTP_URL, true; "embedding_remote_http_asks_first")]
    #[test_case(EndpointClass::Embedding, LOOPBACK_HTTP_URL, false; "embedding_loopback_http")]
    #[test_case(EndpointClass::Embedding, REMOTE_HTTPS_URL, false; "embedding_https")]
    fn the_custom_flow_walks_every_step(class: EndpointClass, url: &str, plain_http: bool) {
        let (_tmp, mut picker) = at_custom_url(class);
        picker.handle_paste(url);
        picker.handle_key(enter());
        if plain_http {
            assert!(matches!(picker.step, Step::EndpointHttp { .. }));
            picker.handle_key(enter());
        }

        let Step::EnterKey {
            target: KeyTarget::Endpoint(draft),
            ..
        } = &picker.step
        else {
            panic!("{NOT_ON_URL}");
        };
        assert_eq!(draft.name, TUNNEL);
        assert_eq!(draft.base_url(), url);
        assert_eq!(allow_http(draft), plain_http.then_some(true));
        picker.handle_key(enter());
        let Step::EndpointModel { step, .. } = &picker.step else {
            panic!("{NOT_ON_MODEL}");
        };
        match class {
            EndpointClass::Decision => {
                assert_eq!(
                    step.selected(),
                    Some(DecisionProtocol::OpenAI.default_model())
                );
            }
            EndpointClass::Embedding => {
                assert_eq!(step.selected(), None);
                picker.handle_key(enter());
                assert!(matches!(picker.step, Step::EndpointModel { .. }));
                picker.handle_paste(EMBEDDING_MODEL);
            }
        }

        let action = configured(picker.handle_key(enter()));
        let expected = (class == EndpointClass::Decision).then(|| (TUNNEL.to_owned(), true));
        assert_eq!(action, expected);
        let warning = class.labels().plain_http_warning;
        assert!(matches!(
            &picker.step,
            Step::Done { message } if message.contains(warning) == plain_http
        ));
    }

    #[test_case(EndpointClass::Decision; "decision")]
    #[test_case(EndpointClass::Embedding; "embedding")]
    fn a_model_the_server_lists_for_the_typed_key_is_saved(class: EndpointClass) {
        let (_tmp, mut picker) = at_custom_url(class);
        picker.discover = listed_for_the_key;
        picker.handle_paste(REMOTE_HTTPS_URL);
        picker.handle_key(enter());
        picker.handle_paste(API_KEY);
        picker.handle_key(enter());

        assert_eq!(picker.refresh(), Dirty::YES);
        picker.handle_paste(LISTED_MODEL);
        picker.handle_key(enter());

        assert!(matches!(
            &picker.step,
            Step::Done { message } if message.contains(LISTED_MODEL)
        ));
    }

    #[test_case(EndpointClass::Decision; "decision")]
    #[test_case(EndpointClass::Embedding; "embedding")]
    fn declining_plain_http_returns_to_the_url(class: EndpointClass) {
        let (_tmp, mut picker) = at_custom_url(class);
        picker.handle_paste(REMOTE_HTTP_URL);
        picker.handle_key(enter());

        picker.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        assert!(matches!(
            &picker.step,
            Step::EndpointUrl { input, draft }
                if input.text() == REMOTE_HTTP_URL && allow_http(draft).is_none()
        ));
    }

    #[test_case(EndpointClass::Decision, FULL_DECISIONS_URL; "decision_full_endpoint")]
    #[test_case(EndpointClass::Decision, NOT_A_URL; "decision_not_a_url")]
    #[test_case(EndpointClass::Embedding, FULL_EMBEDDINGS_URL; "embedding_full_endpoint")]
    #[test_case(EndpointClass::Embedding, NOT_A_URL; "embedding_not_a_url")]
    fn a_bad_url_is_rejected_live(class: EndpointClass, url: &str) {
        let (_tmp, mut picker) = at_custom_url(class);
        picker.handle_paste(url);
        let Step::EndpointUrl { draft, .. } = &picker.step else {
            panic!("{NOT_ON_URL}");
        };
        let error = draft.url_error(url).expect(NO_ERROR);

        let (_, screen) = render(&mut picker);
        let shown: String = error.chars().take(SHOWN_ERROR_CHARS).collect();
        assert!(screen.contains(&shown), "{screen}");

        picker.handle_key(enter());
        assert!(
            matches!(picker.step, Step::EndpointUrl { .. }),
            "{NOT_ON_URL}"
        );
    }

    #[test_case(EndpointClass::Decision, DECISION_PRESETS[0].name; "decisions")]
    #[test_case(EndpointClass::Embedding, EMBEDDING_PRESETS[0].name; "embeddings")]
    fn opening_a_section_lands_on_its_first_endpoint(class: EndpointClass, first: &str) {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let mut picker = LoginPicker::new();

        match class {
            EndpointClass::Decision => picker.open_decisions(storage),
            EndpointClass::Embedding => picker.open_embeddings(storage),
        }

        let Step::PickProvider(list) = &picker.step else {
            panic!("{NOT_LISTED}");
        };
        assert!(matches!(
            list.selected_item().map(|item| &item.kind),
            Some(ItemKind::Endpoint { draft, .. }) if draft.name == first && draft.class() == class
        ));
    }

    #[test_case(true, Some(ProviderAuthKind::ApiKey), true, Some(DETAIL_ACTIVE); "active_first")]
    #[test_case(false, Some(ProviderAuthKind::ApiKey), true, Some(DETAIL_SAVED_KEY); "saved_key")]
    #[test_case(false, None, true, Some(DETAIL_ENV); "env")]
    #[test_case(false, None, false, Some(DETAIL_CONFIGURED); "configured")]
    fn endpoint_rows_say_how_they_authenticate(
        active: bool,
        stored_auth: Option<ProviderAuthKind>,
        has_env: bool,
        expected: Option<&str>,
    ) {
        let preset = &DECISION_PRESETS[0];
        let item = ProviderItem {
            slug: preset.name.into(),
            display_name: preset.display_name.into(),
            stored_auth,
            has_env,
            configured: true,
            section: Some(DECISION_LABELS.section),
            kind: ItemKind::Endpoint {
                draft: EndpointDraft {
                    name: preset.name.into(),
                    display_name: preset.display_name.into(),
                    def: EndpointDef::Decision(preset.def()),
                },
                active,
            },
        };
        assert_eq!(item.detail(), expected);
    }

    const PROVIDER_ACCOUNT_SLUG: &str = "anthropic";
    const WORK: &str = "work";
    const SPARE: &str = "spare";

    fn provider_account_name(name: &str) -> ProviderAccountName {
        ProviderAccountName::new(name).unwrap()
    }

    fn with_saved_key(tmp: &TempDir) -> StateDir {
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let login = LoginCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: API_KEY.into(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
        };
        save_login(
            &storage,
            PROVIDER_ACCOUNT_SLUG,
            login,
            Some(&provider_account_name(WORK)),
        )
        .unwrap();
        storage
    }

    fn listing(names: &[&str]) -> ProviderDef {
        ProviderDef {
            accounts: names
                .iter()
                .map(|name| providers::ProviderAccountDef {
                    name: (*name).into(),
                    api_key: None,
                    fallback: false,
                    lend_only: false,
                })
                .collect(),
            ..ProviderDef::default()
        }
    }

    fn choice_labels(choices: &[ProviderAccountChoice]) -> Vec<&str> {
        choices.iter().map(|choice| choice.label.as_str()).collect()
    }

    #[test]
    fn a_provider_with_provider_accounts_offers_to_add_or_sign_in_again() {
        let tmp = TempDir::new().unwrap();
        let storage = with_saved_key(&tmp);

        let choices = provider_account_choices(
            &storage,
            PROVIDER_ACCOUNT_SLUG,
            Some(&listing(&[WORK, SPARE])),
        );

        assert_eq!(
            choice_labels(&choices),
            [
                ADD_PROVIDER_ACCOUNT,
                "Update account work",
                "Update account spare"
            ]
        );
        assert_eq!(choices[1].detail.as_deref(), Some(API_KEY_DETAIL));
        assert_eq!(choices[2].detail.as_deref(), Some(SIGNED_OUT_DETAIL));
    }

    #[test]
    fn a_provider_without_provider_accounts_asks_nothing() {
        let tmp = TempDir::new().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());

        assert!(provider_account_choices(&storage, PROVIDER_ACCOUNT_SLUG, None).is_empty());
    }

    #[test]
    fn signing_in_again_remembers_the_provider_account_until_back() {
        let tmp = TempDir::new().unwrap();
        let storage = with_saved_key(&tmp);
        let mut picker = LoginPicker::new();
        picker.storage = Some(storage.clone());
        picker.transition(StepAction::GoPickProviderAccount {
            slug: PROVIDER_ACCOUNT_SLUG.into(),
            display_name: PROVIDER_ACCOUNT_SLUG.into(),
            choices: provider_account_choices(&storage, PROVIDER_ACCOUNT_SLUG, None),
        });

        picker.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(picker.step, Step::PickAuthMethod { .. }));
        assert_eq!(picker.provider_account, Some(provider_account_name(WORK)));
        picker.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(picker.provider_account, None);
    }
}
