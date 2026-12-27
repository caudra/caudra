//! Model registry with prefix-based lookup and token accounting.
//! Lookup is prefix-based: `claude-sonnet-4-5-20250929` matches the `claude-sonnet-4-5` entry,
//! so dated snapshots resolve without registry churn. `context_tokens()` sums input + output
//! + cache reads/writes because the context window limit applies to all of them combined.

use std::any::Any;
use std::borrow::Cow;
use std::ops::{AddAssign, Range};
use std::sync::Arc;

pub use caudra_config::providers::ModelPurpose;
use caudra_config::providers::{ModelFields, ProvidersConfig, UnknownPurpose};
use caudra_config::{ModelPolicy, ModelRefusal};
use caudra_models::Api;
use caudra_storage::sessions::{StoredTokenUsage, cache_hit_rate};
use caudra_storage::thinking::{ReasoningOption, ReasoningOptions};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::manifest::{
    ManifestRegistry, ProviderManifest, catalog_pricing, catalog_reasoning_options,
};
use crate::model_registry::{self, Binding};
use crate::pricing::DatedRates;
use crate::provider::provider_display_name;
use crate::provider_rename::renamed_provider;
use crate::providers::{anthropic, custom, dynamic};
use crate::types::{DOCUMENT_TOKENS_PER_PAGE, ThinkingFields};

/// Pages of PDF one Anthropic request may carry. A quarter of any window up
/// to 1.8M tokens is fewer pages, so the larger allowance some long-context
/// models get never comes into play.
const DOCUMENT_PAGE_LIMIT: usize = 100;
/// Attached PDFs may fill at most this fraction of the context window.
const DOCUMENT_WINDOW_DIVISOR: usize = 4;
const PER_MILLION: f64 = 1_000_000.0;
/// Thousands, millions and billions, the units a compact count steps through.
const COUNT_UNITS: [u128; 3] = [1_000, 1_000_000, 1_000_000_000];
const COUNT_UNIT_STEP: u128 = 1_000;
const DECIMAL_BASE: u128 = 10;
const PERCENT: u128 = 100;
/// A remainder in this band of percents of a unit reads as a half: `999.5K`.
const HALF_BAND_PERCENT: Range<u128> = 45..55;
/// A remainder under this percent of a unit leaves hundreds whole: `600K`.
const SLIVER_PERCENT: u128 = 5;
/// Past this percent of the next unit a count shows two decimals.
const CROWDED_PERCENT: u128 = 90;
/// Past this percent of the next unit, or under [`FEW_UNITS`], it shows one.
const PAST_HALF_PERCENT: u128 = 50;
const FEW_UNITS: u128 = 10;
const MANY_UNITS: u128 = 100;
const TOKEN_SUFFIXES: CountSuffixes = ["k", "m", "b"];
pub const COUNT_SUFFIXES: CountSuffixes = ["K", "M", "B"];
const GPT_PREFIX: &str = "gpt-";
const GPT_4_PREFIX: &str = "gpt-4";
const OPEN_WEIGHTS_PREFIX: &str = "gpt-oss";
/// OpenAI ids trained on the Codex envelope that never spell `gpt`.
const CODEX_TRAINED_PREFIXES: [&str; 3] = ["o3", "o4", "codex"];

/// Vendor slugs aggregators use that spell a builtin provider differently.
/// Aggregators follow OpenRouter's naming, which hyphenates some vendors caudra
/// does not, so an exact slug match alone would miss them.
const VENDOR_ALIASES: [(&str, &str); 5] = [
    ("z-ai", "zai"),
    ("x-ai", "xai"),
    ("mistralai", "mistral"),
    ("google-vertex", "google"),
    ("github-copilot", "copilot"),
];

fn builtin_for_vendor(vendor: &str) -> &str {
    VENDOR_ALIASES
        .iter()
        .find(|(alias, _)| *alias == vendor)
        .map_or(vendor, |(_, slug)| slug)
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model must be in 'provider/model' format (e.g. anthropic/claude-sonnet-4-20250514)")]
    InvalidFormat,
    #[error("unsupported provider '{0}'")]
    UnsupportedProvider(String),
    #[error("unknown model '{0}'")]
    UnknownModel(String),
    #[error("model '{model}' needs a newer Caudra ({reason}). Upgrade Caudra to use this model.")]
    NeedsNewerCaudra { model: String, reason: &'static str },
    #[error(transparent)]
    InvalidPurpose(#[from] UnknownPurpose),
    #[error(transparent)]
    NotAllowed(#[from] ModelRefusal),
    #[error("model purpose {0} is bound in a cycle")]
    PurposeCycle(ModelPurpose),
}

/// Input, output, cache write and cache read, per million tokens.
type Rates = (f64, f64, f64, f64);
/// The suffixes for [`COUNT_UNITS`], smallest first.
pub type CountSuffixes = [&'static str; 3];

/// Rates that replace the base ones once a prompt crosses `above` tokens.
/// OpenAI, Anthropic and Grok all bill long prompts this way, and a single
/// flat rate cannot express any of them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PricingTier {
    /// Prompt tokens above which these rates apply.
    pub above: u32,
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default)]
    pub cache_read: f64,
    /// Fast mode's rates past `above`. `None` keeps fast mode on its flat rates
    /// across the whole window, which is how Anthropic bills it. OpenAI charges
    /// a multiple of whichever rate applies, so its tiers state their own.
    #[serde(default)]
    pub fast: Option<FastPricing>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ModelPricing {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    /// Fast mode charges a premium that differs per model. `None` means the
    /// model has no fast tier, so asking for fast mode quietly falls back to
    /// standard rates instead of overcharging.
    #[serde(default)]
    pub fast: Option<FastPricing>,
    /// Context-size tiers, ascending by `above`. Empty for the flat majority.
    /// Borrowed when the static table states them, owned when a catalog or a
    /// provider's listing does.
    #[serde(default)]
    pub tiers: Cow<'static, [PricingTier]>,
}

/// Metadata discovered at runtime from a provider's `/models` endpoint.
/// All fields optional -- most providers only return an ID.
#[derive(Debug, Clone)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: Option<u32>,
    /// `context_window` is a prompt budget and `max_output_tokens` is granted
    /// on top of it, rather than the total the two share. Only the source that
    /// reported the window knows which it is.
    pub window_excludes_output: bool,
    pub max_output_tokens: Option<u32>,
    pub pricing: Option<ModelPricing>,
    pub supports_thinking: Option<bool>,
    pub supports_vision: Option<bool>,
    /// Levels and bounds the provider just told us about, which outrank both
    /// the static table and the catalog.
    pub reasoning_options: Option<ReasoningOptions>,
    /// Store of additional metadata from the provider.
    pub provider_info: Option<Arc<dyn Any + Send + Sync>>,
}

impl ModelInfo {
    pub fn id_only(id: String) -> Self {
        Self {
            id,
            context_window: None,
            window_excludes_output: false,
            max_output_tokens: None,
            pricing: None,
            supports_thinking: None,
            supports_vision: None,
            reasoning_options: None,
            provider_info: None,
        }
    }
}

/// Cache rates are stated rather than derived from `input`, because the ratio
/// is the model's own: Opus 5.5 reads cache at a twentieth of its input rate
/// where every model before it read at a tenth, so deriving would double the
/// bill on the tokens agentic work is mostly made of.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct FastPricing {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
}

impl FastPricing {
    /// Rates for a source that publishes only the two headline numbers, such as
    /// a `providers.toml` endpoint: cache follows input with the multipliers
    /// Anthropic applies to its standard rates.
    pub fn derived(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache_write: input * ModelPricing::CACHE_WRITE_MULTIPLIER,
            cache_read: input * ModelPricing::CACHE_READ_MULTIPLIER,
        }
    }

    fn rates(&self) -> Rates {
        (self.input, self.output, self.cache_write, self.cache_read)
    }
}

impl ModelPricing {
    pub const UNTIERED: Cow<'static, [PricingTier]> = Cow::Borrowed(&[]);

    pub const ZERO: Self = Self {
        input: 0.0,
        output: 0.0,
        cache_write: 0.0,
        cache_read: 0.0,
        fast: None,
        tiers: Self::UNTIERED,
    };

    pub fn is_zero(&self) -> bool {
        self.input == 0.0 && self.output == 0.0 && self.cache_write == 0.0 && self.cache_read == 0.0
    }

    /// Rates for a request whose prompt is `prompt_tokens`: the highest tier it
    /// crosses, else the base rates. Tiers are ascending, so the last match
    /// wins. In fast mode a crossed tier's own fast rates win, and a tier that
    /// states none leaves fast mode on its flat rates.
    fn rates_at(&self, prompt_tokens: u64, fast: bool) -> Rates {
        let crossed = self
            .tiers
            .iter()
            .take_while(|tier| prompt_tokens > u64::from(tier.above))
            .last();
        let Some(tier) = crossed else {
            return self.base_rates(fast);
        };
        match &self.fast {
            Some(flat) if fast => tier.fast.as_ref().unwrap_or(flat).rates(),
            _ => (tier.input, tier.output, tier.cache_write, tier.cache_read),
        }
    }

    /// The rates below every tier.
    fn base_rates(&self, fast: bool) -> Rates {
        match &self.fast {
            Some(flat) if fast => flat.rates(),
            _ => (self.input, self.output, self.cache_write, self.cache_read),
        }
    }

    /// Cache multipliers Anthropic applies on top of the base input rate.
    const CACHE_WRITE_MULTIPLIER: f64 = 1.25;
    const CACHE_READ_MULTIPLIER: f64 = 0.10;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFamily {
    Claude,
    Generic,
    Gemini,
    Glm,
    Gpt,
    Synthetic,
}

/// Provider-supplied size and default facts, kept separate so a known model is
/// not mistaken for a preferred one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFacts {
    /// Whether the provider deliberately presents this as a small model.
    pub small: bool,
    /// Whether this is the preferred model in its size lane.
    pub default: bool,
}

/// Marker suitable for presenting model supply metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelMarker {
    Small,
    Fast,
    Best,
}

impl ModelMarker {
    /// The name `caudra models`, the providers page, and the agent all show.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Fast => "Fast",
            Self::Best => "Best",
        }
    }
}

impl ModelFacts {
    pub const fn class(&self) -> ModelPurpose {
        if self.small {
            ModelPurpose::Fast
        } else {
            ModelPurpose::Best
        }
    }

    pub const fn marker(&self) -> Option<ModelMarker> {
        match (self.small, self.default) {
            (true, false) => Some(ModelMarker::Small),
            (true, true) => Some(ModelMarker::Fast),
            (false, true) => Some(ModelMarker::Best),
            (false, false) => None,
        }
    }
}

/// Const-constructible mirror of [`ReasoningOption`], so the static tables can
/// carry a correction for a model the catalog gets wrong or has not reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticReasoningOption {
    Toggle,
    Effort(&'static [&'static str]),
    BudgetTokens { min: Option<u32>, max: Option<u32> },
}

pub(crate) fn reasoning_options_from_static(options: &[StaticReasoningOption]) -> ReasoningOptions {
    ReasoningOptions::new(
        options
            .iter()
            .map(|option| match option {
                StaticReasoningOption::Toggle => ReasoningOption::Toggle,
                StaticReasoningOption::Effort(values) => ReasoningOption::Effort {
                    values: values.iter().map(|v| (*v).to_string()).collect(),
                },
                StaticReasoningOption::BudgetTokens { min, max } => ReasoningOption::BudgetTokens {
                    min: *min,
                    max: *max,
                },
            })
            .collect(),
    )
}

#[derive(Debug, PartialEq)]
pub struct ModelEntry {
    pub prefixes: &'static [&'static str],
    /// Whether this is a deliberately small model. False means known non-small,
    /// not that it is the provider's flagship.
    pub small: bool,
    pub family: ModelFamily,
    /// Gates vision-only tools (`view_image`) and image blocks at request time.
    pub vision: bool,
    /// The preferred model within its small or non-small lane.
    pub default: bool,
    pub pricing: ModelPricing,
    pub max_output_tokens: Option<u32>,
    pub context_window: u32,
    pub window_excludes_output: bool,
    pub unsupported: Option<&'static str>,
    /// Corrects the catalog where it describes the model rather than the
    /// request caudra sends. `None` defers to discovery and the catalog.
    pub reasoning_options: Option<&'static [StaticReasoningOption]>,
    pub api: Option<Api>,
    pub plan_context_window: Option<u32>,
    pub supports_thinking: Option<bool>,
}

/// A release line, so a routing lane can answer inside the line the user is
/// already on: moving to `gpt-6-sol` should move Fast to `gpt-6-luna` rather
/// than leave it on the previous generation's small model.
///
/// `members` are id prefixes. The longest match wins, so a line can be spelled
/// as broadly as `gpt-6-` without capturing a narrower line declared beside it.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
pub struct ModelGeneration {
    pub label: &'static str,
    pub members: &'static [&'static str],
}

impl ModelGeneration {
    /// Whether a curated entry sits in this line. Read from the entry's own
    /// prefixes rather than a separate list, so the two can never disagree.
    pub fn contains(&self, entry: &ModelEntry) -> bool {
        entry
            .prefixes
            .iter()
            .any(|prefix| self.members.iter().any(|member| prefix.starts_with(member)))
    }
}

impl ModelEntry {
    pub const fn facts(&self) -> ModelFacts {
        ModelFacts {
            small: self.small,
            default: self.default,
        }
    }

    /// Compatibility size class for routing callers.
    pub const fn class(&self) -> ModelPurpose {
        self.facts().class()
    }
}

pub(crate) fn lookup_entry<'a>(
    entries: &'a [ModelEntry],
    model_id: &str,
) -> Result<&'a ModelEntry, ModelError> {
    entries
        .iter()
        .flat_map(|e| e.prefixes.iter().map(move |p| (p, e)))
        .filter(|(p, _)| model_id.starts_with(*p))
        .max_by_key(|(p, _)| p.len())
        .map(|(_, e)| e)
        .ok_or_else(|| ModelError::UnknownModel(model_id.to_string()))
}

impl ModelFamily {
    pub fn supports_tool_examples(self) -> bool {
        match self {
            ModelFamily::Claude | ModelFamily::Gpt | ModelFamily::Synthetic => true,
            ModelFamily::Generic | ModelFamily::Gemini | ModelFamily::Glm => false,
        }
    }

    /// Fallback for models missing from the static tables; per-model truth
    /// lives in `ModelEntry::vision`.
    pub fn supports_vision(self) -> bool {
        matches!(self, Self::Claude | Self::Gpt | Self::Gemini)
    }
}

/// `Required` marks APIs that reject requests with thinking disabled;
/// [`crate::RequestOptions::clamped`] raises `Off` to minimal effort for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingSupport {
    No,
    Yes,
    Required,
}

impl ThinkingSupport {
    /// `requires` wins: an API that rejects thinking-off requests
    /// necessarily supports thinking.
    pub fn from_flags(supports: Option<bool>, requires: bool) -> Option<Self> {
        match (requires, supports) {
            (true, _) => Some(Self::Required),
            (false, Some(true)) => Some(Self::Yes),
            (false, Some(false)) => Some(Self::No),
            (false, None) => None,
        }
    }
}

/// Who pays for a turn. A subscription price is the API list price for the same
/// tokens: the arithmetic is real, the invoice is not, so the two are counted
/// apart everywhere rather than summed into one misleading total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    #[default]
    Api,
    Subscription,
}

impl Billing {
    pub fn from_oauth(oauth: bool) -> Self {
        if oauth { Self::Subscription } else { Self::Api }
    }

    pub fn is_subscription(self) -> bool {
        matches!(self, Self::Subscription)
    }
}

#[derive(Debug, Clone)]
pub struct Model {
    pub model_revision: u64,
    pub manifest: Option<&'static ProviderManifest>,
    pub entry: Option<&'static ModelEntry>,
    pub id: String,
    pub provider: Arc<str>,
    pub family: ModelFamily,
    pub supports_tool_examples_override: Option<bool>,
    /// Resolved thinking support, used by gateway providers (e.g. Aperture)
    /// that stream through a native provider chosen at runtime. `None` falls
    /// back to discovery, then the provider manifest.
    pub thinking_override: Option<ThinkingSupport>,
    pub supports_vision_override: Option<bool>,
    /// Declared by a custom endpoint that honours OpenAI's explicit
    /// `prompt_cache_breakpoint`; the builtin OpenAI provider decides by family.
    pub supports_cache_breakpoints_override: Option<bool>,
    /// A PDF can travel inside a tool result to this model. The provider sets
    /// it in `adjust_model` for a transport its vendor documents or a live
    /// check confirmed, and a custom endpoint may declare it for a protocol
    /// Caudra can encode documents in.
    pub supports_pdf: bool,
    pub pricing: ModelPricing,
    /// The table's rates on both sides of a price period with an edge still
    /// ahead, carried only while the rates came from the static table. Each
    /// turn bills the side it ends on.
    pub dated_rates: Option<DatedRates>,
    /// Discovery reported an explicit all-zero price. Distinct from a zero
    /// `pricing`, which also covers "no price is known".
    pub discovered_free: bool,
    pub catalog_free: bool,
    /// `None` when unknown, see [`ProviderKind::fallback_max_output`].
    pub max_output_tokens: Option<u32>,
    pub context_window: u32,
    /// `context_window` is an input budget and `max_output_tokens` is granted on
    /// top of it, rather than the API total the two share. True only for the
    /// working windows caudra caps itself, which is why they need less reserved
    /// for compaction than a total does.
    pub window_excludes_output: bool,
    pub thinking_fields: Option<Box<ThinkingFields>>,
    /// Levels and bounds this model accepts, resolved once at construction so a
    /// request never needs a live catalog lookup. Empty when nothing declared
    /// them, which callers read as "send nothing and take the API default".
    pub reasoning_options: ReasoningOptions,
    /// Whether a turn on this model is invoiced. Providers that serve both an
    /// API key and a subscription set it from their auth in `adjust_model`, so
    /// a model built from a spec alone is `Api` until a provider says otherwise.
    pub billing: Billing,
}

/// `ManifestRegistry::for_slug` resolves a custom slug to its base provider's
/// manifest so stubs still get thinking, display-name, and window defaults. Those
/// are transport concerns. Lineage is not: a custom provider's base is its wire
/// protocol, and an OpenAI-shaped endpoint serves whatever the operator loaded,
/// so a borrowed manifest never lends its family.
///
/// A dynamic provider names a real upstream, which is a lineage claim, so it
/// keeps inheriting. `for_slug` tries builtin, then dynamic, then custom, so a
/// borrowed manifest that is not dynamic was borrowed by a custom slug.
fn inherited_lineage(
    manifest: &ProviderManifest,
    slug: &str,
    entry: Option<&ModelEntry>,
) -> ModelFamily {
    let borrowed_by_custom = slug != manifest.slug && dynamic::base_for_slug(slug).is_none();
    if borrowed_by_custom {
        return ModelFamily::Generic;
    }
    entry.map_or(manifest.family, |entry| entry.family)
}

impl Model {
    pub fn same_configuration(&self, other: &Self) -> bool {
        self.id == other.id
            && self.provider == other.provider
            && self.family == other.family
            && self.entry == other.entry
            && self.pricing == other.pricing
            && self.dated_rates == other.dated_rates
            && self.max_output_tokens == other.max_output_tokens
            && self.context_window == other.context_window
            && self.window_excludes_output == other.window_excludes_output
            && self.thinking_fields == other.thinking_fields
            && self.reasoning_options == other.reasoning_options
            && self.billing == other.billing
            && self.discovered_free == other.discovered_free
            && self.catalog_free == other.catalog_free
            && self.supports_tool_examples_override == other.supports_tool_examples_override
            && self.thinking_override == other.thinking_override
            && self.supports_vision_override == other.supports_vision_override
            && self.supports_cache_breakpoints_override == other.supports_cache_breakpoints_override
            && self.supports_pdf == other.supports_pdf
            && self
                .manifest
                .map(|m| (m.supports_thinking, m.serves_fast_mode, m.pricing_schedule))
                == other
                    .manifest
                    .map(|m| (m.supports_thinking, m.serves_fast_mode, m.pricing_schedule))
    }

    /// When no static entry matches (a freshly released model the table has not
    /// caught up to yet), fall back to the provider defaults so it still resolves.
    fn from_base(
        manifest: &'static ProviderManifest,
        slug: &str,
        model_id: &str,
    ) -> Result<Self, ModelError> {
        let static_entry = lookup_entry(manifest.models, model_id).ok();
        if let Some(reason) = static_entry.and_then(|entry| entry.unsupported) {
            return Err(ModelError::NeedsNewerCaudra {
                model: format!("{slug}/{model_id}"),
                reason,
            });
        }
        // A wrapper's own listing wins. Before it has listed, metadata already
        // discovered through the builtin remains a useful fallback.
        let discovered = model_registry::discovered(slug, model_id).or_else(|| {
            (slug != manifest.slug)
                .then(|| model_registry::discovered(manifest.slug, model_id))
                .flatten()
        });
        let discovered = discovered.as_ref();
        let family = inherited_lineage(manifest, slug, static_entry);
        // One lookup feeds pricing, limits and the reasoning ladder below.
        let catalog = manifest.catalog_meta(model_id);
        let catalog = catalog.as_ref();
        let discovered_pricing = discovered.and_then(|info| info.pricing.as_ref());
        let catalog_pricing = catalog_pricing(catalog);
        let now = Timestamp::now();
        let dated_rates = static_entry.and_then(|entry| {
            Some(DatedRates {
                period: manifest.price_period(entry)?,
                otherwise: &entry.pricing,
            })
        });
        let static_rates =
            static_entry.map(|entry| dated_rates.map_or(&entry.pricing, |dated| dated.at(now)));
        // Base rates come from the first source that has any: what the provider
        // just reported, then the static table, then the catalog. Tiers resolve
        // on their own, from the first source that states any, because a
        // listing that reports base rates alone (xAI's) says nothing about what
        // a long prompt costs.
        let sources = [discovered_pricing, static_rates, catalog_pricing.as_ref()];
        // Dated rates belong to the table's, so they only ride along while
        // those are the ones billed and an edge can still move them.
        let dated_rates = dated_rates
            .filter(|dated| discovered_pricing.is_none() && dated.period.during.moves_after(now));
        let tiers = sources
            .into_iter()
            .flatten()
            .map(|pricing| &pricing.tiers)
            .find(|tiers| !tiers.is_empty())
            .map_or(ModelPricing::UNTIERED, Cow::clone);
        let pricing = sources
            .into_iter()
            .flatten()
            .next()
            .map(|pricing| ModelPricing {
                tiers,
                ..pricing.clone()
            })
            .unwrap_or_default();
        let max_output_tokens = discovered
            .and_then(|info| info.max_output_tokens)
            .or_else(|| static_entry.and_then(|entry| entry.max_output_tokens))
            .or_else(|| catalog.map(|meta| meta.output))
            .or(manifest.fallback_max_output);
        // Whichever source supplies the window also says whether it is an input
        // budget, because only the source knows. Asking the resolved number
        // instead would flag any window that happened to equal one caudra caps
        // itself at, and miss one that a provider reported for itself.
        let (context_window, window_excludes_output) = discovered
            .and_then(|info| {
                info.context_window
                    .map(|window| (window, info.window_excludes_output))
            })
            .or_else(|| anthropic::shared::long_context_window(model_id).map(|w| (w, false)))
            .or_else(|| {
                static_entry.map(|entry| (entry.context_window, entry.window_excludes_output))
            })
            .or_else(|| catalog.map(|meta| (meta.context, meta.context_excludes_output)))
            .unwrap_or((manifest.fallback_context_window, false));
        // The static entry wins over the catalog on purpose: it is where caudra
        // records what a *request* accepts, which is not always what the model
        // is capable of. Discovery still wins over both, since the provider
        // just told us, except where the entry says the model always reasons.
        // There a listing that offers a way off is wrong about the request,
        // since the `none` it offers is rejected, and an empty one would drop
        // the levels the entry knows.
        let static_options = static_entry
            .and_then(|entry| entry.reasoning_options)
            .map(reasoning_options_from_static);
        let always_reasons = static_options
            .as_ref()
            .is_some_and(|known| !known.can_disable());
        let reasoning_options = discovered
            .and_then(|info| info.reasoning_options.clone())
            .filter(|listed| !(always_reasons && listed.can_disable()))
            .or(static_options)
            .or_else(|| catalog_reasoning_options(catalog))
            .unwrap_or_default();
        let mut model = Self {
            model_revision: crate::model_data::current().revision,
            manifest: Some(manifest),
            entry: static_entry,
            id: model_id.to_string(),
            provider: Arc::from(slug),
            family,
            supports_tool_examples_override: None,
            thinking_override: None,
            supports_vision_override: None,
            supports_cache_breakpoints_override: None,
            supports_pdf: false,
            pricing,
            dated_rates,
            discovered_free: discovered_pricing.is_some_and(ModelPricing::is_zero),
            catalog_free: crate::providers::catalog::free_model(slug, model_id),
            max_output_tokens,
            context_window,
            window_excludes_output,
            thinking_fields: None,
            reasoning_options,
            billing: Billing::default(),
        };
        model.apply_declared_limits();
        Ok(model)
    }

    /// Lay the limits `providers.toml` declares for this model over every other
    /// source. A provider adjustment that sets a window calls this again, so
    /// the declaration still wins.
    pub(crate) fn apply_declared_limits(&mut self) {
        let declared = custom::declared_limits(&self.provider, &self.id);
        self.apply_declared(&declared);
    }

    /// A declared window is a total the reply shares until its author says
    /// otherwise, the same as on a custom provider.
    fn apply_declared(&mut self, declared: &ModelFields) {
        if let Some(window) = declared.context_window {
            self.context_window = window;
            self.window_excludes_output = false;
        }
        self.max_output_tokens = declared.max_output_tokens.or(self.max_output_tokens);
    }

    /// Build a `Model` from a catalog sub-provider such as nvidia. The slug is
    /// the catalog's provider key, not a builtin; metadata is read once from the
    /// catalog and cached on the `Model` so `supports_thinking`/`supports_vision`
    /// do not need a live catalog lookup.
    pub(crate) fn from_catalog(
        slug: &str,
        model_id: &str,
        meta: crate::providers::catalog::CatalogMetaView,
    ) -> Self {
        Self {
            model_revision: crate::model_data::current().revision,
            manifest: None,
            entry: None,
            id: model_id.to_string(),
            provider: Arc::from(slug),
            family: ModelFamily::Generic,
            supports_tool_examples_override: None,
            thinking_override: ThinkingSupport::from_flags(Some(meta.supports_thinking), false),
            supports_vision_override: Some(meta.supports_vision),
            supports_cache_breakpoints_override: None,
            supports_pdf: false,
            pricing: ModelPricing {
                input: meta.input_price,
                output: meta.output_price,
                cache_write: meta.cache_write,
                cache_read: meta.cache_read,
                fast: None,
                tiers: Cow::Owned(meta.pricing_tiers),
            },
            dated_rates: None,
            discovered_free: false,
            catalog_free: crate::providers::catalog::OPENCODE_FAMILY_SLUGS.contains(&slug)
                && meta.input_price == 0.0
                && meta.output_price == 0.0,
            max_output_tokens: Some(meta.output),
            context_window: meta.context,
            window_excludes_output: meta.context_excludes_output,
            thinking_fields: None,
            reasoning_options: meta.reasoning_options,
            billing: Billing::default(),
        }
    }

    /// What the model says it accepts. A local model spells its levels as
    /// `thinking_fields` keys, so read them there rather than making the user
    /// declare the same thing twice.
    pub fn reasoning_options(&self) -> ReasoningOptions {
        match &self.thinking_fields {
            Some(fields) if self.reasoning_options.is_empty() => fields.reasoning_options(),
            _ => self.reasoning_options.clone(),
        }
    }

    pub(crate) fn exact_entry(&self) -> Option<&'static ModelEntry> {
        self.entry
            .filter(|entry| entry.prefixes.contains(&self.id.as_str()))
    }

    pub fn supports_thinking(&self) -> bool {
        if let Some(thinking) = self.thinking_override {
            return thinking != ThinkingSupport::No;
        }
        // Discovery keys `known_models` by the builtin slug; resolve dynamic
        // and custom slugs through their base manifest before looking up.
        let Some(manifest) = self.manifest else {
            return false;
        };
        // An entry that lists reasoning levels reasons, even on a provider
        // whose other models do not.
        model_registry::discovered(manifest.slug, &self.id)
            .and_then(|d| d.supports_thinking)
            .unwrap_or_else(|| {
                manifest.supports_thinking
                    || self
                        .entry
                        .and_then(|entry| entry.reasoning_options)
                        .is_some_and(|options| !options.is_empty())
            })
    }

    /// A model that cannot be asked to stop reasoning. Read from what it
    /// declared, so a new model needs no flag; the override stays for gateways
    /// that know better than the catalog.
    pub fn requires_thinking(&self) -> bool {
        self.thinking_override == Some(ThinkingSupport::Required)
            || !self.reasoning_options().can_disable()
    }

    pub fn supports_vision(&self) -> bool {
        if let Some(vision) = self.supports_vision_override {
            return vision;
        }
        let manifest = self.manifest;
        manifest
            .and_then(|m| {
                model_registry::discovered(m.slug, &self.id).and_then(|d| d.supports_vision)
            })
            .or_else(|| {
                manifest
                    .and_then(|m| lookup_entry(m.models, &self.id).ok())
                    .map(|e| e.vision)
            })
            .unwrap_or_else(|| self.family.supports_vision())
    }

    pub fn supports_tool_examples(&self) -> bool {
        self.supports_tool_examples_override
            .unwrap_or_else(|| self.family.supports_tool_examples())
    }

    pub fn supports_cache_breakpoints(&self) -> bool {
        self.supports_cache_breakpoints_override.unwrap_or(false)
    }

    /// Pages of attached PDF one request may carry: a quarter of the context
    /// window at [`DOCUMENT_TOKENS_PER_PAGE`], within the API's page limit.
    /// Zero when the model reads no PDFs, which tells webfetch to extract the
    /// text instead.
    pub fn pdf_page_budget(&self) -> usize {
        if !self.supports_pdf {
            return 0;
        }
        (self.context_window as usize / DOCUMENT_WINDOW_DIVISOR / DOCUMENT_TOKENS_PER_PAGE)
            .min(DOCUMENT_PAGE_LIMIT)
    }

    /// Which of the two editing contracts this model was trained on, so it is
    /// offered one rather than asked to choose. GPT-5 and its successors are
    /// trained on the Codex `apply_patch` envelope; everything else does better
    /// with string replacement.
    ///
    /// Matched on the id alone. [`ModelFamily`] cannot answer this: it is a
    /// per-provider label that Copilot and OpenRouter set to `Generic` for real
    /// `gpt-5*` weights, and that every OpenAI-shaped custom endpoint would
    /// otherwise set to `Gpt` for weights that are not GPT at all.
    ///
    /// `gpt-4*` predates the format and the open-weight `gpt-oss*` line was not
    /// trained on it, so both stay on string replacement. The reasoning and
    /// Codex ids never say `gpt`, so they are named.
    pub fn prefers_apply_patch(&self) -> bool {
        let id = self.id.to_ascii_lowercase();
        if id.contains(GPT_4_PREFIX) || id.starts_with(OPEN_WEIGHTS_PREFIX) {
            return false;
        }
        id.contains(GPT_PREFIX) || CODEX_TRAINED_PREFIXES.iter().any(|p| id.starts_with(p))
    }

    /// A model supports fast mode exactly when it carries fast-tier pricing and
    /// its provider knows how to ask for it, so capability and billing can never
    /// disagree. The manifest is resolved through the base provider, which is
    /// how an oauth script keeps fast mode. Bedrock separately ignores
    /// `opts.fast` at request time.
    pub fn supports_fast(&self) -> bool {
        self.pricing.fast.is_some() && self.manifest.is_some_and(|m| m.serves_fast_mode)
    }

    pub fn spec(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    /// What the provider charges right now, so it is only ever correct for a
    /// turn that just finished: under a
    /// [`PricingSchedule`](crate::pricing::PricingSchedule) or
    /// [`DatedRates`] the answer moves with the clock. Anything historical
    /// wants [`Self::list_cost`].
    ///
    /// `None` on an unpriced model (oauth, local), so callers can hide the cost
    /// instead of showing a misleading "$0.000".
    pub fn billed_cost(&self, usage: &TokenUsage, fast: bool) -> Option<f64> {
        self.billed_cost_at(usage, fast, Timestamp::now())
    }

    /// [`Self::billed_cost`] for a turn that finished at `at`, at the side of
    /// any price period it ended on.
    pub(crate) fn billed_cost_at(
        &self,
        usage: &TokenUsage,
        fast: bool,
        at: Timestamp,
    ) -> Option<f64> {
        let pricing = self.dated_rates.map_or(&self.pricing, |dated| dated.at(at));
        let cost = (!pricing.is_zero()).then(|| usage.cost(pricing, fast))?;
        let schedule = self.manifest.and_then(|m| m.pricing_schedule);
        Some(schedule.map_or(cost, |s| cost * s.multiplier_at(at)))
    }

    /// The quoted rates, with no wall-clock surcharge. Deterministic, which is
    /// what makes it right for re-pricing a session whose turns never recorded
    /// what they paid: the rate back then is unknown, and the table price is
    /// the honest guess.
    ///
    /// Always the rates below every context tier. What it prices is a sum of
    /// many requests, which has no one prompt size to pick a tier with, and
    /// summing a long session past a threshold would bill every turn in it at
    /// the long-prompt rate.
    pub fn list_cost(&self, usage: &TokenUsage, fast: bool) -> Option<f64> {
        (!self.pricing.is_zero()).then(|| usage.cost_at(self.pricing.base_rates(fast)))
    }

    pub fn provider_display_name(&self) -> String {
        provider_display_name(&self.provider, &ProvidersConfig::load())
    }

    /// Which model serves `purpose` while `anchor` is the caller's current model.
    ///
    /// A binding the user made wins. Otherwise each purpose falls back to its
    /// own rule, and every rule ends at `anchor`, so resolution never invents an
    /// id the active provider does not serve.
    pub fn resolve(
        purpose: ModelPurpose,
        anchor: &Self,
        policy: &ModelPolicy,
    ) -> Result<Self, ModelError> {
        Self::resolve_seen(purpose, anchor, policy, &mut Vec::new())
    }

    /// [`Self::resolve`] against a binding the caller already read, so a caller
    /// that reports which binding it used cannot resolve a different one.
    pub fn resolve_binding(
        purpose: ModelPurpose,
        binding: Option<&Binding>,
        anchor: &Self,
        policy: &ModelPolicy,
    ) -> Result<Self, ModelError> {
        let seen = &mut vec![purpose];
        match binding {
            Some(binding) => Self::follow(binding, anchor, policy, seen),
            None => {
                Ok(Self::auto(purpose, anchor, policy, seen)?.unwrap_or_else(|| anchor.clone()))
            }
        }
    }

    fn resolve_seen(
        purpose: ModelPurpose,
        anchor: &Self,
        policy: &ModelPolicy,
        seen: &mut Vec<ModelPurpose>,
    ) -> Result<Self, ModelError> {
        Ok(Self::resolve_chosen(purpose, anchor, policy, seen)?.unwrap_or_else(|| anchor.clone()))
    }

    /// What a binding or the purpose's own rule chooses; `None` when neither
    /// does and only the anchor is left.
    fn resolve_chosen(
        purpose: ModelPurpose,
        anchor: &Self,
        policy: &ModelPolicy,
        seen: &mut Vec<ModelPurpose>,
    ) -> Result<Option<Self>, ModelError> {
        if seen.contains(&purpose) {
            return Err(ModelError::PurposeCycle(purpose));
        }
        seen.push(purpose);
        match model_registry::usable_binding(purpose, policy) {
            Some(binding) => Self::follow(&binding, anchor, policy, seen).map(Some),
            None => Self::auto(purpose, anchor, policy, seen),
        }
    }

    fn follow(
        binding: &Binding,
        anchor: &Self,
        policy: &ModelPolicy,
        seen: &mut Vec<ModelPurpose>,
    ) -> Result<Self, ModelError> {
        match binding {
            Binding::Exact(spec) => Self::from_spec_with_policy(spec, policy),
            Binding::Same(other) => Self::resolve_seen(*other, anchor, policy, seen),
        }
    }

    fn auto(
        purpose: ModelPurpose,
        anchor: &Self,
        policy: &ModelPolicy,
        seen: &mut Vec<ModelPurpose>,
    ) -> Result<Option<Self>, ModelError> {
        match purpose {
            // A memory line stands in for its notes for months, and a learned
            // rule is read by every later session, so both are written by the
            // model trusted with compaction.
            ModelPurpose::Chat
            | ModelPurpose::Plan
            | ModelPurpose::Subagent
            | ModelPurpose::Compact
            | ModelPurpose::Memory
            | ModelPurpose::Learn => Ok(Some(anchor.clone())),
            ModelPurpose::Title
            | ModelPurpose::Goal
            | ModelPurpose::Extract
            | ModelPurpose::Browser => {
                Self::resolve_chosen(ModelPurpose::Fast, anchor, policy, seen)
            }
            ModelPurpose::Dream => Self::resolve_chosen(ModelPurpose::Learn, anchor, policy, seen),
            ModelPurpose::Autopilot => {
                Self::resolve_chosen(ModelPurpose::Best, anchor, policy, seen)
            }
            ModelPurpose::Fast | ModelPurpose::Best => {
                Ok(Self::provider_default(purpose, anchor, policy))
            }
        }
    }

    /// The provider's own answer for a slot: a `providers.toml` binding, then the
    /// curated table, then the cheapest price the provider reported.
    ///
    /// Only Fast consults price. It is a sound proxy for cheap and an unsound one
    /// for capable, so Best stops at the curated table and lets the caller fall
    /// back to the model the user already chose.
    fn provider_default(
        purpose: ModelPurpose,
        anchor: &Self,
        policy: &ModelPolicy,
    ) -> Option<Self> {
        Self::default_on(&anchor.provider, purpose, &anchor.id, policy)
    }

    /// [`Self::provider_default`] on `slug`, which need not be the anchor's
    /// provider: the generation of `anchor_id` picks among a manifest's lines.
    pub fn default_on(
        slug: &str,
        purpose: ModelPurpose,
        anchor_id: &str,
        policy: &ModelPolicy,
    ) -> Option<Self> {
        let cheapest = (purpose == ModelPurpose::Fast)
            .then(|| {
                model_registry::cheapest_known(slug)
                    .or_else(|| model_registry::smallest_known(slug))
            })
            .flatten();
        custom::declared_purpose(slug, purpose)
            .into_iter()
            .chain(
                ManifestRegistry::prefixes_for_purpose(slug, purpose, anchor_id)
                    .into_iter()
                    .map(str::to_string),
            )
            .chain(cheapest)
            .map(|model_id| format!("{slug}/{model_id}"))
            .filter(|spec| policy.allows(spec))
            .find_map(|spec| Self::from_spec(&spec).ok())
    }

    /// Supply facts declared by the operator or the curated provider table.
    /// Aggregators borrow the upstream provider's facts after removing their
    /// vendor prefix.
    ///
    /// `None` is the honest answer for a model nobody described. Nothing infers
    /// facts from price or discovery order.
    pub fn facts_of(provider: &str, model_id: &str) -> Option<ModelFacts> {
        custom::facts_for_model(provider, model_id)
            .or_else(|| ManifestRegistry::facts_for_model(provider, model_id))
            .or_else(|| {
                let (vendor, upstream) = model_id.split_once('/')?;
                ManifestRegistry::facts_for_model(builtin_for_vendor(vendor), upstream)
            })
    }

    pub fn marker_of(provider: &str, model_id: &str) -> Option<ModelMarker> {
        Self::facts_of(provider, model_id).and_then(|facts| facts.marker())
    }

    /// Compatibility view of [`Self::facts_of`] for routing consumers. It
    /// classifies every known model by size, including non-default models that
    /// intentionally have no [`ModelMarker`].
    pub fn class_of(provider: &str, model_id: &str) -> Option<ModelPurpose> {
        Self::facts_of(provider, model_id).map(|facts| facts.class())
    }

    /// Curated default for a builtin provider, with no conversation to fall back
    /// on. First-run setup only, before any model has been chosen.
    pub fn curated_default(slug: &str, purpose: ModelPurpose) -> Option<Self> {
        let entry = ManifestRegistry::find_default_for_purpose(slug, purpose)?;
        Self::from_spec(&format!("{slug}/{}", entry.prefixes[0])).ok()
    }

    pub fn from_spec_with_policy(spec: &str, policy: &ModelPolicy) -> Result<Self, ModelError> {
        policy.check(spec)?;
        Self::from_spec(spec)
    }

    pub fn from_spec(spec: &str) -> Result<Self, ModelError> {
        loop {
            let revision = crate::model_data::current().revision;
            let resolved = Self::resolve_spec(spec);
            if revision == crate::model_data::current().revision {
                let mut model = resolved?;
                model.model_revision = revision;
                return Ok(model);
            }
        }
    }

    pub fn refreshed(&self, policy: &ModelPolicy) -> Result<Self, ModelError> {
        let model = Self::from_spec_with_policy(&self.spec(), policy)?;
        if self
            .manifest
            .is_some_and(|manifest| manifest.slug == "opencode")
        {
            let (slug, id) = self.id.split_once('/').unwrap_or(("opencode", &self.id));
            if crate::providers::catalog::model_meta(slug, id).is_none() {
                return Err(ModelError::UnknownModel(self.spec()));
            }
        }
        let was_curated = self
            .manifest
            .is_some_and(|manifest| lookup_entry(manifest.models, &self.id).is_ok());
        let still_curated = model
            .manifest
            .is_some_and(|manifest| lookup_entry(manifest.models, &model.id).is_ok());
        if was_curated && !still_curated {
            return Err(ModelError::UnknownModel(self.spec()));
        }
        Ok(model)
    }

    fn resolve_spec(spec: &str) -> Result<Self, ModelError> {
        let (slug, model_id) = spec.split_once('/').ok_or(ModelError::InvalidFormat)?;
        if let Some(&reason) = crate::model_data::current().unsupported_providers.get(slug) {
            return Err(ModelError::NeedsNewerCaudra {
                model: spec.to_owned(),
                reason,
            });
        }

        // Precedence: builtin, then dynamic script, then providers.toml custom,
        // then catalog sub-provider.
        // Discovery drops any script slug a builtin or custom entry already owns,
        // so a script and a custom provider can never share a slug here.
        if let Some(manifest) = ManifestRegistry::get(slug) {
            return Self::from_base(manifest, slug, model_id);
        }

        if let Some(model) = dynamic::lookup_model(slug, model_id) {
            if let Some(reason) = model.entry.and_then(|entry| entry.unsupported) {
                return Err(ModelError::NeedsNewerCaudra {
                    model: spec.to_owned(),
                    reason,
                });
            }
            return Ok(model);
        }

        if let Some(base) = dynamic::base_for_slug(slug)
            && let Some(manifest) = ManifestRegistry::get(&base.to_string())
        {
            return Self::from_base(manifest, slug, model_id);
        }

        if let Some(model) = custom::lookup_model(slug, model_id) {
            return Ok(model);
        }

        if let Some(meta) = crate::providers::catalog::model_meta(slug, model_id) {
            return Ok(Self::from_catalog(slug, model_id, meta));
        }

        if let Some(renamed) = renamed_provider(slug) {
            return Self::resolve_spec(&format!("{renamed}/{model_id}"));
        }

        Err(ModelError::UnsupportedProvider(slug.to_string()))
    }

    /// Free public models surfaced through the OpenCode provider (Zen/Go),
    /// using the catalog's definition of free (zero input and output price),
    /// the same one that gates `enable_free_models`, plus models a provider's
    /// `/models` call reported at an explicit zero price.
    pub fn is_free(&self) -> bool {
        self.discovered_free || self.catalog_free
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Non-cached input tokens. Total input = `input + cache_read + cache_creation`.
    #[serde(rename = "input_tokens")]
    pub input: u64,
    #[serde(rename = "output_tokens")]
    pub output: u64,
    #[serde(rename = "cache_creation_input_tokens")]
    pub cache_creation: u64,
    #[serde(rename = "cache_read_input_tokens")]
    pub cache_read: u64,
    /// The part of `output` the model spent reasoning, where the provider
    /// reports it. Already counted in `output`, so it never adds to the cost.
    #[serde(
        rename = "reasoning_output_tokens",
        default,
        skip_serializing_if = "is_zero"
    )]
    pub reasoning: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl From<StoredTokenUsage> for TokenUsage {
    fn from(s: StoredTokenUsage) -> Self {
        Self {
            input: s.input,
            output: s.output,
            cache_creation: s.cache_creation,
            cache_read: s.cache_read,
            reasoning: 0,
        }
    }
}

impl TokenUsage {
    /// Ready to store, with what the turn was billed and who owes it. No
    /// `From<TokenUsage>` on purpose: a caller that forgets the cost quietly
    /// loses money from the session total, so saying it out loud is mandatory.
    pub fn billed(&self, cost: Option<f64>, billing: Billing) -> StoredTokenUsage {
        match billing {
            Billing::Api => self.spent(cost, None),
            Billing::Subscription => self.spent(None, cost),
        }
    }

    /// For a caller holding both columns already, such as a goal that ran turns
    /// under an API key and a subscription both.
    pub fn spent(&self, cost: Option<f64>, subscription_cost: Option<f64>) -> StoredTokenUsage {
        StoredTokenUsage {
            input: self.input,
            output: self.output,
            cache_creation: self.cache_creation,
            cache_read: self.cache_read,
            cost,
            subscription_cost,
            no_cost_estimate: false,
        }
    }

    pub fn total_input(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }

    pub fn context_tokens(&self) -> u64 {
        self.total_input().saturating_add(self.output)
    }

    /// See [`caudra_storage::sessions::cache_hit_rate`].
    pub fn cache_hit_rate(&self) -> Option<f64> {
        cache_hit_rate(self.cache_read, self.total_input())
    }

    pub fn format(&self, cost: Option<f64>) -> String {
        self.format_cost(cost, "")
    }

    /// Like [`format`](Self::format), but marks the cost as a running total.
    pub fn format_sum_cost(&self, cost: Option<f64>) -> String {
        self.format_cost(cost, "Σ")
    }

    fn format_cost(&self, cost: Option<f64>, prefix: &str) -> String {
        let tokens = format!(
            "{}↑ {}↓",
            format_tokens(self.total_input()),
            format_tokens(self.output)
        );
        match cost {
            Some(cost) => format!("{tokens} {prefix}${cost:.3}"),
            None => tokens,
        }
    }

    /// Priced as one request. Crate-private on purpose: pricing outside
    /// [`Model`] skips the provider's schedule.
    pub(crate) fn cost(&self, pricing: &ModelPricing, fast: bool) -> f64 {
        // The tier boundary is on prompt size, which is everything the model
        // read: fresh input plus whatever came from cache.
        self.cost_at(pricing.rates_at(self.total_input(), fast))
    }

    fn cost_at(&self, (input, output, cache_write, cache_read): Rates) -> f64 {
        self.input as f64 * input / PER_MILLION
            + self.output as f64 * output / PER_MILLION
            + self.cache_creation as f64 * cache_write / PER_MILLION
            + self.cache_read as f64 * cache_read / PER_MILLION
    }
}

pub fn format_tokens(tokens: u64) -> String {
    compact_count(tokens, &TOKEN_SUFFIXES)
}

/// A count at the width a table cell or a chip can spare: `999`, `1.2k`,
/// `584k`, `999.5k`, `4.3b`. Decimals grow as the count nears the next unit,
/// and a fraction near a half reads as `.5`.
pub fn compact_count(value: u64, suffixes: &CountSuffixes) -> String {
    let value = u128::from(value);
    match COUNT_UNITS.iter().rposition(|&unit| value >= unit) {
        Some(scale) => scaled_count(value, scale, suffixes),
        None => value.to_string(),
    }
}

fn scaled_count(value: u128, scale: usize, suffixes: &CountSuffixes) -> String {
    let unit = COUNT_UNITS[scale];
    let suffix = suffixes[scale];
    let whole = value / unit;
    let remainder = value % unit;
    let percent = remainder * PERCENT / unit;
    if remainder == 0 || (percent < SLIVER_PERCENT && whole >= MANY_UNITS) {
        return format!("{whole}{suffix}");
    }
    if HALF_BAND_PERCENT.contains(&percent) {
        return format!("{whole}.5{suffix}");
    }
    let next = unit * COUNT_UNIT_STEP;
    let decimals = if value * PERCENT > next * CROWDED_PERCENT {
        2
    } else if value * PERCENT > next * PAST_HALF_PERCENT || whole < FEW_UNITS {
        1
    } else {
        0
    };
    let precision = DECIMAL_BASE.pow(decimals);
    let rounded = (value * precision + unit / 2) / unit;
    if let Some(larger) = suffixes.get(scale + 1)
        && rounded >= COUNT_UNIT_STEP * precision
    {
        return format!("1{larger}");
    }
    match decimals {
        0 => format!("{rounded}{suffix}"),
        _ => format!(
            "{}.{:0width$}{suffix}",
            rounded / precision,
            rounded % precision,
            width = decimals as usize
        ),
    }
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, rhs: Self) {
        self.input = self.input.saturating_add(rhs.input);
        self.output = self.output.saturating_add(rhs.output);
        self.cache_creation = self.cache_creation.saturating_add(rhs.cache_creation);
        self.cache_read = self.cache_read.saturating_add(rhs.cache_read);
        self.reasoning = self.reasoning.saturating_add(rhs.reasoning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{Period, PricePeriod};
    use crate::providers::copilot;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use jiff::civil;
    use serde_json::json;
    use test_case::test_case;

    fn policy(allowed: &[&str], excluded: &[&str]) -> ModelPolicy {
        ModelPolicy::new(
            &allowed
                .iter()
                .map(|pattern| (*pattern).into())
                .collect::<Vec<_>>(),
            &excluded
                .iter()
                .map(|pattern| (*pattern).into())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    }

    const SLOTS: [ModelPurpose; 2] = ModelPurpose::CLASSES;
    const REASONING_FIELD: &str = "reasoning_output_tokens";
    /// These providers curate no deliberately small model.
    const NO_FAST_DEFAULTS: [&str; 2] = ["deepseek", "xai"];

    const AGGREGATOR: &str = "tensorx";
    const ALIASED_VENDOR_MODEL: &str = "z-ai/glm-4.5-air";
    const UNCLASSIFIABLE: &str = "ollama";
    const UNKNOWN_CATALOG_PROVIDER: &str = "caudra-unknown-catalog-test-provider";
    const UNKNOWN_CATALOG_SPEC: &str = "caudra-unknown-catalog-test-provider/model";

    const OPENAI_CHAT_SPEC: &str = "openai/gpt-5.6-sol";
    const BLOCKED_SPEC: &str = "anthropic/claude-opus-5-5";

    #[test_case("anthropic", "claude-haiku-4-5", Some(ModelPurpose::Fast) ; "curated_table")]
    #[test_case("anthropic", "claude-opus-4-6", Some(ModelPurpose::Best) ; "curated_best")]
    #[test_case("anthropic", "claude-sonnet-4-6", Some(ModelPurpose::Best) ; "known_non_small")]
    #[test_case("openai", "gpt-5.4-nano", Some(ModelPurpose::Fast) ; "longest_prefix_wins")]
    #[test_case(UNCLASSIFIABLE, "llama3", None ; "no_table_means_no_class")]
    fn class_of_reads_the_providers_own_answer(
        provider: &str,
        model_id: &str,
        expected: Option<ModelPurpose>,
    ) {
        assert_eq!(Model::class_of(provider, model_id), expected);
    }

    #[test_case("zai", "glm-4.5-air", Some(ModelMarker::Small) ; "small_non_default")]
    #[test_case("anthropic", "claude-haiku-5-5", Some(ModelMarker::Fast) ; "small_default")]
    #[test_case("anthropic", "claude-haiku-4-5", Some(ModelMarker::Small) ; "superseded_small_default")]
    #[test_case("anthropic", "claude-opus-5-5", Some(ModelMarker::Best) ; "non_small_default")]
    #[test_case("anthropic", "claude-sonnet-4-6", None ; "non_small_non_default")]
    #[test_case("google", "gemini-4-argon", Some(ModelMarker::Best) ; "google_flagship")]
    #[test_case("google", "gemini-3.5-flash-lite", Some(ModelMarker::Fast) ; "google_small_default")]
    #[test_case("google", "gemini-3.8-flash", None ; "google_non_small_non_default")]
    #[test_case(UNCLASSIFIABLE, "llama3", None ; "unknown_facts")]
    fn marker_of_preserves_size_and_default_status(
        provider: &str,
        model_id: &str,
        expected: Option<ModelMarker>,
    ) {
        assert_eq!(Model::marker_of(provider, model_id), expected);
    }

    /// Aggregators carry no catalogue, and they spell some vendors differently
    /// than caudra does, so the class has to survive both hops.
    #[test]
    fn an_aggregator_borrows_the_facts_of_an_aliased_vendor() {
        assert_eq!(
            Model::facts_of(AGGREGATOR, ALIASED_VENDOR_MODEL),
            Some(ModelFacts {
                small: true,
                default: false,
            })
        );
        assert_eq!(
            Model::marker_of(AGGREGATOR, ALIASED_VENDOR_MODEL),
            Some(ModelMarker::Small)
        );
        assert_eq!(
            Model::class_of(AGGREGATOR, ALIASED_VENDOR_MODEL),
            Some(ModelPurpose::Fast)
        );
    }

    #[test_case("z-ai", "zai" ; "hyphenated_zai")]
    #[test_case("x-ai", "xai" ; "hyphenated_xai")]
    #[test_case("mistralai", "mistral" ; "run_together_mistral")]
    #[test_case("anthropic", "anthropic" ; "already_matching_slug_passes_through")]
    fn vendor_slugs_map_onto_builtins(vendor: &str, expected: &str) {
        assert_eq!(builtin_for_vendor(vendor), expected);
    }

    #[test_case(false, 1_000_000, 0 ; "a_model_without_pdf_input_attaches_none")]
    #[test_case(true, 200_000, 11 ; "a_quarter_of_a_200k_window")]
    #[test_case(true, 1_000_000, 55 ; "a_quarter_of_a_1m_window")]
    #[test_case(true, 2_000_000, DOCUMENT_PAGE_LIMIT ; "never_past_the_api_page_limit")]
    fn pdf_page_budget_is_a_quarter_of_the_window(
        supports_pdf: bool,
        context_window: u32,
        expected: usize,
    ) {
        let mut model = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();
        model.supports_pdf = supports_pdf;
        model.context_window = context_window;
        assert_eq!(model.pdf_page_budget(), expected);
    }

    const EPSILON: f64 = 1e-10;
    /// The only builtin whose rates move with the wall clock.
    const SCHEDULED_PROVIDERS: [&str; 1] = ["deepseek"];
    const DEEPSEEK_SPEC: &str = "deepseek/deepseek-v4-pro";
    const UNPRICED_DEEPSEEK_SPEC: &str = "deepseek/my-custom-model";
    const MILLION: u64 = 1_000_000;
    const INPUT_ONLY: TokenUsage = TokenUsage {
        input: MILLION,
        output: 0,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };
    /// Four counters that cannot be confused with each other.
    const COUNTERS: TokenUsage = TokenUsage {
        input: 11,
        output: 22,
        cache_creation: 33,
        cache_read: 44,
        reasoning: 0,
    };
    const RECORDED_COST: f64 = 0.25;
    const FREE_MEANS_A_KNOWN_ZERO: &str = "only a price discovery reported as zero means free";
    const PAID_PRICING: ModelPricing = ModelPricing {
        input: 3.0,
        output: 15.0,
        cache_write: 0.0,
        cache_read: 0.0,
        fast: None,
        tiers: ModelPricing::UNTIERED,
    };

    #[test_case(0, "0" ; "zero")]
    #[test_case(1, "1" ; "one")]
    #[test_case(42, "42" ; "two_digits")]
    #[test_case(999, "999" ; "under_thousand")]
    #[test_case(1_000, "1K" ; "thousand")]
    #[test_case(584_000, "584K" ; "whole_thousands")]
    #[test_case(1_500, "1.5K" ; "half_thousand")]
    #[test_case(10_000, "10K" ; "ten_thousand")]
    #[test_case(10_500, "10.5K" ; "half_past_ten_thousand")]
    #[test_case(999_499, "999.5K" ; "near_half_reads_as_half")]
    #[test_case(1_000_000, "1M" ; "million")]
    #[test_case(1_500_000, "1.5M" ; "half_million")]
    #[test_case(10_000_000, "10M" ; "ten_million")]
    #[test_case(999_500_000, "999.5M" ; "half_below_billion")]
    #[test_case(1_000_000_000, "1B" ; "billion")]
    #[test_case(1_500_000_000, "1.5B" ; "half_billion")]
    #[test_case(10_000_000_000, "10B" ; "ten_billion")]
    #[test_case(5_000, "5K" ; "five_thousand")]
    #[test_case(5_000_000, "5M" ; "five_million")]
    #[test_case(30_450, "30.5K" ; "lower_edge_of_half")]
    #[test_case(600_000, "600K" ; "past_half_the_next_unit")]
    #[test_case(600_000_000, "600M" ; "past_half_a_billion")]
    #[test_case(950_000, "950K" ; "near_the_next_unit")]
    #[test_case(990_000, "990K" ; "nearer_the_next_unit")]
    #[test_case(990_000_000, "990M" ; "near_a_billion")]
    #[test_case(1_234, "1.2K" ; "one_decimal_below_ten_units")]
    fn compact_counts_match_the_web_formatter(value: u64, expected: &str) {
        assert_eq!(compact_count(value, &COUNT_SUFFIXES), expected);
    }

    #[test_case(12_345, "12k" ; "no_decimal_between_ten_and_half_the_next_unit")]
    #[test_case(523_456, "523.5k" ; "near_half_reads_as_half")]
    #[test_case(600_040, "600k" ; "a_sliver_past_hundreds_reads_whole")]
    #[test_case(999_950, "999.95k" ; "two_decimals_near_the_next_unit")]
    #[test_case(999_999, "1m" ; "rounding_into_the_next_unit_promotes")]
    #[test_case(999_999_999, "1b" ; "rounding_into_billions_promotes")]
    #[test_case(1_000_050, "1.0m" ; "keeps_the_rounded_decimal")]
    #[test_case(u64::from(u32::MAX), "4.3b" ; "past_the_old_session_cap")]
    #[test_case(u64::MAX, "18446744073.71b" ; "largest_count")]
    fn format_tokens_display(tokens: u64, expected: &str) {
        assert_eq!(format_tokens(tokens), expected);
    }

    #[test_case(TokenUsage { input: 12_000, output: 456, cache_creation: 200, cache_read: 100, reasoning: 0 }, None, "12k↑ 456↓" ; "without_cost")]
    #[test_case(TokenUsage { input: 1_000_000, output: 100_000, cache_creation: 200_000, cache_read: 500_000, reasoning: 0 }, Some(5.4), "1.7m↑ 100k↓ $5.400" ; "with_cost")]
    #[test_case(TokenUsage { input: u64::from(u32::MAX), output: 1, cache_creation: 1, cache_read: 1, reasoning: 0 }, None, "4.3b↑ 1↓" ; "input_counts_past_u32")]
    fn usage_formatting(usage: TokenUsage, cost: Option<f64>, expected: &str) {
        assert_eq!(usage.format(cost), expected);
    }

    #[test]
    fn session_totals_keep_counting_past_u32() {
        let turn = TokenUsage {
            input: u64::from(u32::MAX),
            ..Default::default()
        };
        let mut total = turn;
        total += turn;
        assert_eq!(total.input, 2 * u64::from(u32::MAX));
    }

    #[test]
    fn session_totals_carry_reasoning() {
        let turn = TokenUsage {
            output: 10,
            reasoning: 4,
            ..Default::default()
        };
        let mut total = turn;
        total += turn;
        assert_eq!(total.reasoning, 8);
    }

    #[test_case(TokenUsage::default() ; "without_reasoning")]
    #[test_case(TokenUsage { output: 10, reasoning: 4, ..Default::default() } ; "with_reasoning")]
    fn usage_round_trips_through_json(usage: TokenUsage) {
        let json = serde_json::to_value(usage).unwrap();
        assert_eq!(
            json.get(REASONING_FIELD).is_some(),
            usage.reasoning > 0,
            "{json}"
        );
        assert_eq!(serde_json::from_value::<TokenUsage>(json).unwrap(), usage);
    }

    #[test]
    fn sum_marker_applies_only_to_the_cost() {
        let usage = TokenUsage {
            input: 12_000,
            output: 456,
            cache_creation: 200,
            cache_read: 100,
            reasoning: 0,
        };
        assert_eq!(usage.format_sum_cost(Some(1.5)), "12k↑ 456↓ Σ$1.500");
        assert_eq!(usage.format_sum_cost(None), usage.format(None));
    }

    #[test_case("no-slash-here", ModelError::InvalidFormat ; "invalid_format")]
    #[test_case("foobar/gpt-4", ModelError::UnsupportedProvider("foobar".into()) ; "unsupported_provider")]
    fn from_spec_errors(spec: &str, expected: ModelError) {
        let err = Model::from_spec(spec).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&err),
            std::mem::discriminant(&expected)
        );
    }

    /// Resolved the way production resolves them, not by assigning `family` by
    /// hand: the previous version of this test built a model no code path ever
    /// produces, which is why it passed while local models were being handed the
    /// wrong editor.
    #[test_case("openai/gpt-5.6-sol", true ; "gpt 5 on openai")]
    #[test_case("copilot/gpt-5.6-terra", true ; "gpt 5 under a generic family")]
    #[test_case("openai/o3-pro", true ; "reasoning ids never spell gpt")]
    #[test_case("openai/codex-mini", true ; "codex ids never spell gpt")]
    #[test_case("openai/gpt-4o", false ; "gpt 4 predates the format")]
    #[test_case("openrouter/gpt-oss-120b", false ; "open weights were not trained on it")]
    #[test_case("anthropic/claude-opus-4-8", false ; "claude uses string replacement")]
    #[test_case("zai/glm-4.6", false ; "glm uses string replacement")]
    #[test_case("llama-cpp/qwen3.8-27b-distill", false ; "an openai shaped local server is not gpt")]
    fn prefers_apply_patch_follows_the_model_id(spec: &str, expected: bool) {
        let model = Model::from_spec(spec).unwrap();

        assert_eq!(model.prefers_apply_patch(), expected, "{spec}");
    }

    /// A borrowed manifest lends windows and thinking defaults, never lineage.
    #[test]
    fn a_custom_slug_never_inherits_its_base_family() {
        let openai = ManifestRegistry::get("openai").unwrap();

        assert_eq!(
            inherited_lineage(openai, "ninfer-4090", None),
            ModelFamily::Generic,
            "an openai-protocol custom provider claimed GPT lineage"
        );
        assert_eq!(
            inherited_lineage(openai, "openai", None),
            ModelFamily::Gpt,
            "the provider that owns the manifest lost its own family"
        );
    }

    #[test]
    fn from_spec_with_policy_rejects_disallowed_exact_spec() {
        let policy = policy(&["anthropic/*"], &[]);
        let spec = "openai/gpt-5.6-sol";

        let error = Model::from_spec_with_policy(spec, &policy).unwrap_err();

        assert!(matches!(
            error,
            ModelError::NotAllowed(ModelRefusal::Settings(disallowed)) if disallowed == spec
        ));
    }

    #[test]
    fn from_spec_with_policy_resolves_allowed_exact_spec() {
        let policy = policy(&["openai/gpt-5.6-sol"], &[]);

        let model = Model::from_spec_with_policy("openai/gpt-5.6-sol", &policy).unwrap();

        assert_eq!(model.spec(), "openai/gpt-5.6-sol");
    }

    #[test]
    fn resolve_takes_an_allowed_curated_alternative() {
        let policy = policy(&["openai/gpt-5.4-mini"], &[]);
        let chat = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();

        let model = Model::resolve(ModelPurpose::Fast, &chat, &policy).unwrap();

        assert_eq!(model.spec(), "openai/gpt-5.4-mini");
    }

    /// Every rule ends at the conversation model, which the user already chose,
    /// so a slot the policy empties can never resolve to nothing.
    #[test]
    fn resolve_falls_back_to_chat_when_the_policy_allows_no_candidate() {
        let policy = policy(&["anthropic/*"], &[]);
        let chat = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();

        let model = Model::resolve(ModelPurpose::Fast, &chat, &policy).unwrap();

        assert_eq!(model.spec(), chat.spec());
    }

    #[test_case(ModelPurpose::Chat, OPENAI_CHAT_SPEC ; "chat_keeps_anchor")]
    #[test_case(ModelPurpose::Plan, OPENAI_CHAT_SPEC ; "plan_keeps_anchor")]
    #[test_case(ModelPurpose::Subagent, OPENAI_CHAT_SPEC ; "subagent_keeps_anchor")]
    #[test_case(ModelPurpose::Compact, OPENAI_CHAT_SPEC ; "compact_keeps_anchor")]
    #[test_case(ModelPurpose::Title, "openai/gpt-5.6-luna" ; "title_uses_fast")]
    #[test_case(ModelPurpose::Goal, "openai/gpt-5.6-luna" ; "goal_uses_fast")]
    #[test_case(ModelPurpose::Extract, "openai/gpt-5.6-luna" ; "extract_uses_fast")]
    #[test_case(ModelPurpose::Browser, "openai/gpt-5.6-luna" ; "browser_uses_fast")]
    #[test_case(ModelPurpose::Memory, OPENAI_CHAT_SPEC ; "memory_keeps_anchor")]
    #[test_case(ModelPurpose::Learn, OPENAI_CHAT_SPEC ; "learn_keeps_anchor")]
    #[test_case(ModelPurpose::Dream, OPENAI_CHAT_SPEC ; "dream_follows_learn")]
    #[test_case(ModelPurpose::Autopilot, "openai/gpt-5.6-sol" ; "autopilot_uses_best")]
    #[test_case(ModelPurpose::Fast, "openai/gpt-5.6-luna" ; "fast_uses_small_default")]
    #[test_case(ModelPurpose::Best, "openai/gpt-5.6-sol" ; "best_uses_non_small_default")]
    fn automatic_purpose_resolution_uses_the_expected_lane(purpose: ModelPurpose, expected: &str) {
        let anchor = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();

        let model = Model::resolve(purpose, &anchor, &policy(&[], &[])).unwrap();

        assert_eq!(model.spec(), expected);
    }

    /// A lane answers inside the anchor's own release line. Anthropic declares
    /// none, so it keeps answering provider-wide, which is what makes Haiku the
    /// Fast model for a Claude 5 anchor that has no small sibling.
    #[test_case("openai/gpt-6-sol", ModelPurpose::Fast, "openai/gpt-6-luna" ; "gpt_6_keeps_fast_in_line")]
    #[test_case("openai/gpt-6-sol", ModelPurpose::Best, "openai/gpt-6-astra" ; "gpt_6_keeps_best_in_line")]
    #[test_case("openai/gpt-5.6-terra", ModelPurpose::Fast, "openai/gpt-5.6-luna" ; "gpt_5_6_keeps_fast_in_line")]
    #[test_case("openai/gpt-5.6-terra", ModelPurpose::Best, "openai/gpt-5.6-sol" ; "gpt_5_6_keeps_best_in_line")]
    #[test_case("openai/gpt-4.1", ModelPurpose::Best, "openai/gpt-6-astra" ; "an_unlined_anchor_takes_the_provider_default")]
    #[test_case("anthropic/claude-opus-5-5", ModelPurpose::Fast, "anthropic/claude-haiku-5-5" ; "an_unlined_provider_answers_across_lines")]
    fn a_lane_answers_inside_the_anchors_line(
        anchor_spec: &str,
        purpose: ModelPurpose,
        expected: &str,
    ) {
        let anchor = Model::from_spec(anchor_spec).unwrap();
        let resolved = Model::resolve(purpose, &anchor, &policy(&[], &[])).unwrap();
        assert_eq!(resolved.spec(), expected);
    }

    #[test]
    fn resolution_rejects_an_unknown_exact_provider() {
        let anchor = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();
        let binding = Binding::Exact(UNKNOWN_CATALOG_SPEC.to_string());
        let model_policy = policy(&[], &[]);

        let captured_error =
            Model::resolve_binding(ModelPurpose::Plan, Some(&binding), &anchor, &model_policy)
                .unwrap_err();
        assert!(matches!(
            captured_error,
            ModelError::UnsupportedProvider(provider)
                if provider == UNKNOWN_CATALOG_PROVIDER
        ));

        let temp = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        model_registry::set_binding_and_persist(ModelPurpose::Plan, binding, &state_dir).unwrap();
        let purpose_error = Model::resolve(ModelPurpose::Plan, &anchor, &model_policy).unwrap_err();
        assert!(matches!(
            purpose_error,
            ModelError::UnsupportedProvider(provider)
                if provider == UNKNOWN_CATALOG_PROVIDER
        ));
        model_registry::clear_binding_and_persist(ModelPurpose::Plan, &state_dir).unwrap();
    }

    /// The settings bind a job for every space, so one that blocks the model
    /// leaves the job to what serves it without a binding.
    #[test_case(ModelPurpose::Plan, OPENAI_CHAT_SPEC ; "plan")]
    #[test_case(ModelPurpose::Compact, OPENAI_CHAT_SPEC ; "compact")]
    #[test_case(ModelPurpose::Title, "openai/gpt-5.6-luna" ; "title")]
    fn a_binding_to_a_model_that_the_space_blocks_counts_as_none(
        purpose: ModelPurpose,
        expected: &str,
    ) {
        let anchor = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let bound = Binding::Exact(BLOCKED_SPEC.to_owned());
        model_registry::set_binding_and_persist(purpose, bound.clone(), &state_dir).unwrap();
        let limits = json!({"models": {"chat": {"except": [BLOCKED_SPEC]}}});
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached()
            .with_limits("scout", limits)
            .unwrap();
        let in_space = policy(&[], &[]).within(&space);
        let excluding = policy(&[], &[BLOCKED_SPEC]).within(&space);

        let served = Model::resolve(purpose, &anchor, &in_space);
        let asked_for = Model::resolve_binding(purpose, Some(&bound), &anchor, &in_space);
        let left_out = Model::resolve(purpose, &anchor, &excluding);
        model_registry::clear_binding_and_persist(purpose, &state_dir).unwrap();

        assert_eq!(served.unwrap().spec(), expected);
        assert!(matches!(
            asked_for,
            Err(ModelError::NotAllowed(ModelRefusal::Space(_)))
        ));
        assert!(matches!(
            left_out,
            Err(ModelError::NotAllowed(ModelRefusal::Settings(_)))
        ));
    }

    #[test]
    fn dream_follows_a_bound_learn_until_bound_itself() {
        let anchor = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();
        let model_policy = policy(&[], &[]);
        let temp = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let learn = Binding::Exact("openai/gpt-5.6-luna".to_owned());
        model_registry::set_binding_and_persist(ModelPurpose::Learn, learn, &state_dir).unwrap();
        let followed = Model::resolve(ModelPurpose::Dream, &anchor, &model_policy).unwrap();
        assert_eq!(followed.spec(), "openai/gpt-5.6-luna");
        let dream = Binding::Exact("openai/gpt-5.6-sol".to_owned());
        model_registry::set_binding_and_persist(ModelPurpose::Dream, dream, &state_dir).unwrap();
        let bound = Model::resolve(ModelPurpose::Dream, &anchor, &model_policy).unwrap();
        assert_eq!(bound.spec(), "openai/gpt-5.6-sol");
        model_registry::clear_binding_and_persist(ModelPurpose::Dream, &state_dir).unwrap();
        model_registry::clear_binding_and_persist(ModelPurpose::Learn, &state_dir).unwrap();
    }

    /// No anchor to read a line from, so these are the provider-wide answers:
    /// the first default in table order, which is why the tables are ordered
    /// newest line first.
    #[test_case("anthropic", ModelPurpose::Fast, "claude-haiku-5-5" ; "anthropic_small")]
    #[test_case("anthropic", ModelPurpose::Best, "claude-opus-5-5" ; "anthropic_flagship")]
    #[test_case("openai", ModelPurpose::Fast, "gpt-6-luna" ; "openai_small")]
    #[test_case("openai", ModelPurpose::Best, "gpt-6-astra" ; "openai_flagship")]
    #[test_case("google", ModelPurpose::Fast, "gemini-3.5-flash-lite" ; "google_small")]
    #[test_case("google", ModelPurpose::Best, "gemini-4-argon" ; "google_flagship")]
    fn curated_defaults_select_by_size_lane(provider: &str, purpose: ModelPurpose, expected: &str) {
        assert_eq!(
            Model::curated_default(provider, purpose).unwrap().id,
            expected
        );
    }

    #[test]
    fn from_spec_unknown_catalogue_subprovider_is_unsupported() {
        let err = Model::from_spec("definitely-not-a-catalog-slug/any-model").unwrap_err();
        assert!(matches!(err, ModelError::UnsupportedProvider(_)));
    }

    #[test]
    fn total_input_includes_cached_tokens() {
        let usage = TokenUsage {
            input: 5_000,
            output: 1_000,
            cache_creation: 10_000,
            cache_read: 150_000,
            reasoning: 0,
        };
        assert_eq!(usage.total_input(), 165_000);
    }

    #[test]
    fn cost_computes_all_token_types() {
        let pricing = ModelPricing {
            input: 3.00,
            output: 15.00,
            cache_write: 3.75,
            cache_read: 0.30,
            fast: None,
            tiers: ModelPricing::UNTIERED,
        };
        let usage = TokenUsage {
            input: 1_000_000,
            output: 100_000,
            cache_creation: 200_000,
            cache_read: 500_000,
            reasoning: 0,
        };
        let cost = usage.cost(&pricing, false);
        let expected = 3.0 + 1.5 + 0.75 + 0.15;
        assert!((cost - expected).abs() < 1e-10);
    }

    #[test]
    fn fast_mode_applies_premium_rates() {
        let pricing = ModelPricing {
            input: 5.00,
            output: 25.00,
            cache_write: 6.25,
            cache_read: 0.50,
            fast: Some(FastPricing {
                input: 30.00,
                output: 150.00,
                cache_write: 37.50,
                cache_read: 3.00,
            }),
            tiers: ModelPricing::UNTIERED,
        };
        let usage = TokenUsage {
            input: 1_000_000,
            output: 1_000_000,
            cache_creation: 1_000_000,
            cache_read: 1_000_000,
            reasoning: 0,
        };
        let fast = usage.cost(&pricing, true);
        let expected = 30.0 + 150.0 + 37.5 + 3.0;
        assert!((fast - expected).abs() < 1e-10);
        assert!(fast > usage.cost(&pricing, false));
    }

    #[test]
    fn fast_flag_ignored_without_fast_tier() {
        let pricing = ModelPricing {
            input: 3.00,
            output: 15.00,
            cache_write: 3.75,
            cache_read: 0.30,
            fast: None,
            tiers: ModelPricing::UNTIERED,
        };
        let usage = TokenUsage {
            input: 1_000_000,
            output: 1_000_000,
            cache_creation: 0,
            cache_read: 0,
            reasoning: 0,
        };
        assert_eq!(usage.cost(&pricing, true), usage.cost(&pricing, false));
    }

    const LONG_PROMPT: u32 = 272_000;
    const LONGER_PROMPT: u32 = 1_000_000;
    const BASE_RATES: Rates = (1.0, 10.0, 1.25, 0.1);
    const FLAT_FAST_RATES: Rates = (6.0, 60.0, 7.5, 0.6);
    const LONG_RATES: Rates = (2.0, 15.0, 2.5, 0.2);
    const LONG_FAST_RATES: Rates = (12.0, 90.0, 15.0, 1.2);
    const LONGER_RATES: Rates = (3.0, 20.0, 3.75, 0.3);

    const fn fast_at((input, output, cache_write, cache_read): Rates) -> FastPricing {
        FastPricing {
            input,
            output,
            cache_write,
            cache_read,
        }
    }

    const fn tier_at(
        above: u32,
        (input, output, cache_write, cache_read): Rates,
        fast: Option<FastPricing>,
    ) -> PricingTier {
        PricingTier {
            above,
            input,
            output,
            cache_write,
            cache_read,
            fast,
        }
    }

    const fn tiered(tiers: &'static [PricingTier]) -> ModelPricing {
        let (input, output, cache_write, cache_read) = BASE_RATES;
        ModelPricing {
            input,
            output,
            cache_write,
            cache_read,
            fast: Some(fast_at(FLAT_FAST_RATES)),
            tiers: Cow::Borrowed(tiers),
        }
    }

    /// OpenAI's shape: fast mode rises past the threshold with every other rate.
    const FAST_RISES: ModelPricing = tiered(&[tier_at(
        LONG_PROMPT,
        LONG_RATES,
        Some(fast_at(LONG_FAST_RATES)),
    )]);
    /// Anthropic's shape: fast mode keeps one flat premium across the window.
    const FAST_STAYS_FLAT: ModelPricing = tiered(&[tier_at(LONG_PROMPT, LONG_RATES, None)]);
    const TWO_TIERS: ModelPricing = tiered(&[
        tier_at(LONG_PROMPT, LONG_RATES, None),
        tier_at(LONGER_PROMPT, LONGER_RATES, None),
    ]);

    #[test_case(&FAST_RISES, LONG_PROMPT, false, BASE_RATES           ; "a_tier_applies_only_past_its_threshold")]
    #[test_case(&FAST_RISES, LONG_PROMPT + 1, false, LONG_RATES       ; "a_prompt_past_the_threshold_bills_the_tier")]
    #[test_case(&TWO_TIERS, LONGER_PROMPT, false, LONG_RATES          ; "a_tier_not_yet_crossed_waits")]
    #[test_case(&TWO_TIERS, LONGER_PROMPT + 1, false, LONGER_RATES    ; "the_highest_crossed_tier_wins")]
    #[test_case(&FAST_RISES, LONG_PROMPT, true, FLAT_FAST_RATES       ; "fast_below_every_tier_bills_its_flat_rates")]
    #[test_case(&FAST_RISES, LONG_PROMPT + 1, true, LONG_FAST_RATES   ; "fast_follows_a_tier_that_states_fast_rates")]
    #[test_case(&FAST_STAYS_FLAT, LONG_PROMPT + 1, true, FLAT_FAST_RATES ; "fast_stays_flat_past_a_tier_without_fast_rates")]
    fn a_request_pays_the_rates_its_prompt_selects(
        pricing: &ModelPricing,
        prompt_tokens: u32,
        fast: bool,
        expected: Rates,
    ) {
        assert_eq!(pricing.rates_at(u64::from(prompt_tokens), fast), expected);
    }

    /// The threshold is on everything the model read, so a prompt served
    /// mostly from cache crosses it as surely as a fresh one.
    #[test_case(TokenUsage { input: 1, output: 0, cache_creation: 0, cache_read: u64::from(LONG_PROMPT), reasoning: 0 } ; "cache_reads")]
    #[test_case(TokenUsage { input: 1, output: 0, cache_creation: u64::from(LONG_PROMPT), cache_read: 0, reasoning: 0 } ; "cache_writes")]
    fn cached_prompt_tokens_count_toward_the_threshold(usage: TokenUsage) {
        assert_eq!(usage.cost(&FAST_RISES, false), usage.cost_at(LONG_RATES));
    }

    #[test]
    fn output_never_counts_toward_the_threshold() {
        let usage = TokenUsage {
            input: u64::from(LONG_PROMPT),
            output: u64::from(LONG_PROMPT),
            ..Default::default()
        };
        assert_eq!(usage.cost(&FAST_RISES, false), usage.cost_at(BASE_RATES));
    }

    const HAIKU_5_5_LONG_PROMPT: u32 = 100_000;
    const HAIKU_5_5_BASE_RATES: Rates = (0.10, 0.50, 0.125, 0.01);
    const HAIKU_5_5_LONG_RATES: Rates = (0.50, 2.50, 0.625, 0.05);

    /// Haiku 5.5 bills a prompt past 100K at five times its base rates, on the
    /// Anthropic API and through Copilot alike, and a prompt read from cache
    /// crosses the line as surely as a fresh one.
    #[test_case("anthropic/claude-haiku-5-5", HAIKU_5_5_LONG_PROMPT, HAIKU_5_5_BASE_RATES     ; "anthropic_at_the_threshold")]
    #[test_case("anthropic/claude-haiku-5-5", HAIKU_5_5_LONG_PROMPT + 1, HAIKU_5_5_LONG_RATES ; "anthropic_past_the_threshold")]
    #[test_case("anthropic/claude-haiku-5-5-1m", HAIKU_5_5_LONG_PROMPT + 1, HAIKU_5_5_LONG_RATES ; "anthropic_long_context_past_the_threshold")]
    #[test_case("copilot/claude-haiku-5.5", HAIKU_5_5_LONG_PROMPT, HAIKU_5_5_BASE_RATES       ; "copilot_at_the_threshold")]
    #[test_case("copilot/claude-haiku-5.5", HAIKU_5_5_LONG_PROMPT + 1, HAIKU_5_5_LONG_RATES   ; "copilot_past_the_threshold")]
    fn haiku_5_5_bills_long_prompts_from_the_table(
        spec: &str,
        prompt_tokens: u32,
        expected: Rates,
    ) {
        let model = Model::from_spec(spec).unwrap();
        let usage = TokenUsage {
            input: 1,
            output: 1_000,
            cache_creation: 0,
            cache_read: u64::from(prompt_tokens) - 1,
            reasoning: 0,
        };
        assert_eq!(usage.cost(&model.pricing, false), usage.cost_at(expected));
    }

    const GPT_6_SOL_SPEC: &str = "openai/gpt-6-sol";
    /// A 320K prompt, 300K of it cached, and an 8K reply.
    const LONG_OPENAI_REQUEST: TokenUsage = TokenUsage {
        input: 15_000,
        output: 8_000,
        cache_creation: 5_000,
        cache_read: 300_000,
        reasoning: 0,
    };

    /// The curated table owns these rates, independently of catalog metadata,
    /// know what a prompt past 272K costs.
    #[test_case(false, 0.325 ; "standard")]
    #[test_case(true, 0.650  ; "fast")]
    fn openai_bills_past_272k_from_the_table(fast: bool, expected: f64) {
        let model = Model::from_spec(GPT_6_SOL_SPEC).unwrap();
        let cost = model.billed_cost(&LONG_OPENAI_REQUEST, fast).unwrap();
        assert!(
            (cost - expected).abs() < EPSILON,
            "{cost} is not {expected}"
        );
    }

    #[test]
    fn fast_pricing_is_always_a_premium() {
        for manifest in ManifestRegistry::builtins() {
            for entry in manifest.models {
                let Some(fast) = &entry.pricing.fast else {
                    continue;
                };
                assert!(
                    fast.input >= entry.pricing.input
                        && fast.output >= entry.pricing.output
                        && fast.cache_write >= entry.pricing.cache_write
                        && fast.cache_read >= entry.pricing.cache_read,
                    "{}/{}: fast pricing must not be cheaper than standard",
                    manifest.slug,
                    entry.prefixes[0],
                );
            }
        }
    }

    #[test]
    fn spec_roundtrip() {
        for manifest in ManifestRegistry::builtins() {
            if manifest.accepts_arbitrary_models {
                continue;
            }
            let model = Model::curated_default(manifest.slug, ModelPurpose::Best).unwrap();
            let round = Model::from_spec(&model.spec()).unwrap();
            assert_eq!(round.id, model.id);
            assert_eq!(round.provider, model.provider);
        }
    }

    #[test]
    fn opencode_from_spec_parses_four_levels() {
        let spec = "opencode/nvidia/openai/gpt-oss-120b";
        let model = Model::from_spec(spec).unwrap();
        assert_eq!(model.provider, Arc::<str>::from("opencode"));
        assert_eq!(model.id, "nvidia/openai/gpt-oss-120b");
        assert_eq!(model.spec(), spec);
    }

    #[test]
    fn opencode_from_spec_parses_three_levels() {
        let spec = "opencode/opencode/big-pickle";
        let model = Model::from_spec(spec).unwrap();
        assert_eq!(model.provider, Arc::<str>::from("opencode"));
        assert_eq!(model.id, "opencode/big-pickle");
        assert_eq!(model.spec(), spec);
    }

    #[test]
    fn every_curated_slot_resolves_to_a_usable_model() {
        for manifest in ManifestRegistry::builtins() {
            if manifest.models.is_empty() {
                continue;
            }
            let slug: Arc<str> = Arc::from(manifest.slug);
            for &purpose in &SLOTS {
                if NO_FAST_DEFAULTS.contains(&manifest.slug) && purpose == ModelPurpose::Fast {
                    continue;
                }
                let model = Model::curated_default(manifest.slug, purpose).unwrap();
                assert_eq!(model.provider, slug);
                if let Some(max_output) = model.max_output_tokens {
                    assert!(max_output > 0);
                    assert!(model.context_window >= max_output);
                }
            }
        }
    }

    /// A default its provider retires hands the lane to the next one, so only
    /// the defaults that last count towards a lane's single answer.
    fn lasting_default(manifest: &ProviderManifest, entry: &ModelEntry) -> bool {
        entry.default
            && manifest
                .availability(entry)
                .is_none_or(|row| row.during.until.is_none())
    }

    /// Provider-wide, a lane still needs exactly one answer: the first default
    /// in table order, which is what `curated_default` takes on a cold start.
    #[test]
    fn exactly_one_default_per_provider_slot() {
        for manifest in ManifestRegistry::builtins() {
            if manifest.models.is_empty() {
                continue;
            }
            for &purpose in &SLOTS {
                if NO_FAST_DEFAULTS.contains(&manifest.slug) && purpose == ModelPurpose::Fast {
                    continue;
                }
                let count = manifest
                    .models
                    .iter()
                    .filter(|entry| entry.class() == purpose && lasting_default(manifest, entry))
                    .count();
                let lines = manifest.generations.len().max(1);
                assert_eq!(
                    count, lines,
                    "{}/{purpose}: expected 1 default per line ({lines}), found {count}",
                    manifest.slug
                );
            }
        }
    }

    /// A lane is answered inside a line, so a line that sells a model for that
    /// lane must name exactly one of them as its default. A line with no model
    /// in the lane names none and falls through to the provider's own answer.
    #[test]
    fn exactly_one_default_per_line_and_slot() {
        for manifest in ManifestRegistry::builtins() {
            for line in manifest.generations {
                for &purpose in &SLOTS {
                    let members: Vec<_> = manifest
                        .models
                        .iter()
                        .filter(|entry| line.contains(entry) && entry.class() == purpose)
                        .collect();
                    if members.is_empty() {
                        continue;
                    }
                    let count = members
                        .iter()
                        .filter(|entry| lasting_default(manifest, entry))
                        .count();
                    assert_eq!(
                        count, 1,
                        "{}/{}/{purpose}: expected exactly 1 default, found {count}",
                        manifest.slug, line.label
                    );
                }
            }
        }
    }

    /// A model may sit in at most one line, or `generation_of`'s longest-member
    /// tie-break would be deciding something the tables meant to state.
    #[test]
    fn declared_lines_never_overlap() {
        for manifest in ManifestRegistry::builtins() {
            for entry in manifest.models {
                let lines: Vec<_> = manifest
                    .generations
                    .iter()
                    .filter(|line| line.contains(entry))
                    .map(|line| line.label)
                    .collect();
                assert!(
                    lines.len() <= 1,
                    "{}/{}: claimed by {lines:?}",
                    manifest.slug,
                    entry.prefixes[0]
                );
            }
        }
    }

    #[test_case("anthropic/claude-99-turbo", "anthropic", "claude-99-turbo" ; "unknown_anthropic_model_accepted")]
    #[test_case("zai/glm-99", "zai", "glm-99" ; "unknown_zai_model_accepted")]
    #[test_case("openai/gpt-99", "openai", "gpt-99" ; "unknown_openai_model_accepted")]
    #[test_case("xai/grok-99", "xai", "grok-99" ; "unknown_xai_model_accepted")]
    #[test_case("synthetic/hf:nonexistent", "synthetic", "hf:nonexistent" ; "unknown_synthetic_model_accepted")]
    #[test_case("ollama/my-custom-model", "ollama", "my-custom-model" ; "unknown_ollama_model_accepted")]
    #[test_case("deepseek/my-custom-model", "deepseek", "my-custom-model" ; "unknown_deepseek_model_accepted")]
    fn unknown_model_accepted(spec: &str, expected_slug: &str, expected_id: &str) {
        let model = Model::from_spec(spec).unwrap();
        assert_eq!(model.provider, Arc::<str>::from(expected_slug));
        assert_eq!(model.id, expected_id);
        let manifest = ManifestRegistry::get(expected_slug).unwrap();
        assert_eq!(model.family, manifest.family);
    }

    #[test]
    fn from_base_unknown_model_uses_provider_fallbacks() {
        // Deliberately fake id so this stays valid when the model table changes.
        let model = Model::from_base(
            ManifestRegistry::get("anthropic").unwrap(),
            "anthropic",
            "claude-nonexistent-99",
        )
        .unwrap();
        assert_eq!(model.provider, Arc::<str>::from("anthropic"));
        assert_eq!(model.id, "claude-nonexistent-99");
        assert_eq!(model.spec(), "anthropic/claude-nonexistent-99");
        assert_eq!(model.family, ModelFamily::Claude);
        assert_eq!(model.max_output_tokens, Some(128_000));
        assert_eq!(model.context_window, 200_000);
        let p = &model.pricing;
        assert_eq!(
            (p.input, p.output, p.cache_write, p.cache_read),
            (0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test_case("anthropic/claude-opus-4-8",       true  ; "claude")]
    #[test_case("openai/gpt-5.4",                   true  ; "gpt")]
    #[test_case("xai/grok-4.6",                     true  ; "grok")]
    #[test_case("google/gemini-4-argon",            true  ; "gemini")]
    #[test_case("copilot/claude-opus-4.8",          true  ; "copilot_entry_beats_generic_family")]
    #[test_case("zai/glm-5.3",                      false ; "glm_text_only")]
    #[test_case("zai/glm-4.6v",                     true  ; "glm_vision_entry_beats_text_sibling")]
    #[test_case("mistral/mistral-large-latest",     true  ; "mistral_large_3")]
    #[test_case("deepseek/deepseek-v4-pro",         false ; "deepseek_text_only")]
    #[test_case("mistral/mistral-medium-latest",    true  ; "mistral_medium")]
    #[test_case("mistral/ministral-14b-latest",     false ; "ministral_text_only")]
    #[test_case("anthropic/claude-nonexistent-99",  true  ; "unknown_model_uses_family_fallback")]
    #[test_case("deepseek/my-custom-model",         false ; "unknown_generic_defaults_off")]
    fn vision_resolved_from_entry_or_family(spec: &str, expected: bool) {
        assert_eq!(Model::from_spec(spec).unwrap().supports_vision(), expected);
    }

    #[test_case("claude-opus-5",    true  ; "entry_with_fast_pricing")]
    #[test_case("claude-opus-5-5",  true  ; "opus_5_5_is_fast_capable")]
    #[test_case("claude-opus-5-1m", true  ; "long_context_suffix_still_matches_prefix")]
    #[test_case("claude-opus-4-7",  false ; "fast_withdrawn_from_the_table")]
    #[test_case("claude-sonnet-5",  false ; "entry_without_fast_pricing")]
    #[test_case("claude-sonnet-5-5", false ; "sonnet_5_5_sells_no_fast_mode")]
    #[test_case("claude-haiku-5-5", false ; "haiku_5_5_sells_no_fast_mode")]
    #[test_case("claude-opus-99",   false ; "no_entry_at_all")]
    fn supports_fast_follows_anthropic_table(model_id: &str, expected: bool) {
        let model = Model::from_base(
            ManifestRegistry::get("anthropic").unwrap(),
            "anthropic",
            model_id,
        )
        .unwrap();
        assert_eq!(model.supports_fast(), expected);
    }

    /// A longer id must not inherit the shorter prefix's rates. Both of these
    /// are cheaper than the entry that would otherwise swallow them, so the
    /// failure is silent overbilling rather than an error.
    #[test_case("claude-opus-5-5",  (4.00, 20.00, 5.00, 0.20)   ; "opus_5_5_does_not_inherit_opus_5")]
    #[test_case("claude-opus-5",    (5.00, 25.00, 6.25, 0.50)   ; "opus_5_keeps_its_own")]
    #[test_case("claude-fable-5-1", (10.00, 50.00, 12.50, 0.25) ; "fable_5_1_does_not_inherit_fable_5")]
    #[test_case("claude-fable-5",   (10.00, 50.00, 12.50, 1.00) ; "fable_5_keeps_its_own")]
    #[test_case("claude-haiku-5-5", (0.10, 0.50, 0.125, 0.01)   ; "haiku_5_5_keeps_its_own")]
    #[test_case("claude-haiku-5-5-1m", (0.10, 0.50, 0.125, 0.01) ; "haiku_5_5_long_context_keeps_its_base_rates")]
    #[test_case("claude-sonnet-5-5", (2.00, 10.00, 2.50, 0.10)  ; "sonnet_5_5_reads_cache_at_a_twentieth")]
    fn anthropic_rates_come_from_the_most_specific_prefix(
        model_id: &str,
        expected: (f64, f64, f64, f64),
    ) {
        let pricing = Model::from_base(
            ManifestRegistry::get("anthropic").unwrap(),
            "anthropic",
            model_id,
        )
        .unwrap()
        .pricing;
        assert_eq!(
            (
                pricing.input,
                pricing.output,
                pricing.cache_write,
                pricing.cache_read
            ),
            expected
        );
    }

    /// Opus 5.5 reads cache at a twentieth of input, so deriving the fast rate
    /// from the 0.10 multiplier every earlier model used would double the bill
    /// on the tokens agentic work is mostly made of.
    #[test]
    fn opus_5_5_fast_cache_reads_are_not_derived_from_input() {
        let model = Model::from_base(
            ManifestRegistry::get("anthropic").unwrap(),
            "anthropic",
            "claude-opus-5-5",
        )
        .unwrap();
        let usage = TokenUsage {
            cache_read: 1_000_000,
            ..Default::default()
        };
        assert_eq!(model.list_cost(&usage, true), Some(0.40));
    }

    /// A rate with no way to ask for it is a premium nobody can buy, so the
    /// provider has to serve fast mode before pricing alone can enable it.
    #[test]
    fn supports_fast_false_when_the_provider_cannot_ask_for_it() {
        let mut model = Model::from_base(
            ManifestRegistry::get("google").unwrap(),
            "google",
            "gemini-4-argon",
        )
        .unwrap();
        model.pricing.fast = Some(FastPricing::derived(30.0, 150.0));
        assert!(!model.supports_fast());
    }

    #[test]
    fn discovered_vision_flows_into_curated_provider_model() {
        use crate::model::ModelInfo;

        model_registry::set_known_models(
            "synthetic",
            vec![
                ModelInfo {
                    supports_vision: Some(true),
                    ..ModelInfo::id_only("syn:test-vision".into())
                },
                ModelInfo::id_only("syn:test-blind".into()),
            ],
        );

        let vision = |id| Model::from_spec(id).unwrap().supports_vision();
        assert!(vision("synthetic/syn:test-vision"));
        assert!(!vision("synthetic/syn:test-blind"));
    }

    const DISCOVERED_BUDGET_STAYS_A_BUDGET: &str = "a window discovery reports as a prompt budget \
         stays one, so the reply allowance is not carved out of it";

    #[test]
    fn a_discovered_prompt_budget_flows_into_from_base() {
        let model_id = "test-discovered-prompt-budget";
        let window = 272_000;
        model_registry::set_known_models(
            copilot::ENTERPRISE_SLUG,
            vec![ModelInfo {
                context_window: Some(window),
                window_excludes_output: true,
                ..ModelInfo::id_only(model_id.to_string())
            }],
        );

        let model = Model::from_spec(&format!("{}/{model_id}", copilot::ENTERPRISE_SLUG)).unwrap();

        assert_eq!(
            model.context_window, window,
            "{DISCOVERED_BUDGET_STAYS_A_BUDGET}"
        );
        assert!(
            model.window_excludes_output,
            "{DISCOVERED_BUDGET_STAYS_A_BUDGET}"
        );
    }

    const DECLARED_LIMITS_WIN: &str = "a declared limit replaces whatever the model had, and a \
         declared window is a total the reply shares";
    const BASE_WINDOW: u32 = 372_000;
    const BASE_OUTPUT: u32 = 128_000;
    const DECLARED_WINDOW: u32 = 200_000;
    const DECLARED_OUTPUT: u32 = 32_000;

    #[test_case(
        ModelFields { context_window: Some(DECLARED_WINDOW), ..Default::default() },
        DECLARED_WINDOW, BASE_OUTPUT, false
        ; "a_declared_window_is_a_total"
    )]
    #[test_case(
        ModelFields { max_output_tokens: Some(DECLARED_OUTPUT), ..Default::default() },
        BASE_WINDOW, DECLARED_OUTPUT, true
        ; "a_declared_output_keeps_the_budget"
    )]
    #[test_case(ModelFields::default(), BASE_WINDOW, BASE_OUTPUT, true ; "nothing_declared_changes_nothing")]
    fn declared_limits_lay_over_the_model(
        declared: ModelFields,
        window: u32,
        output: u32,
        excludes_output: bool,
    ) {
        let mut model = Model::from_spec(OPENAI_CHAT_SPEC).unwrap();
        model.context_window = BASE_WINDOW;
        model.max_output_tokens = Some(BASE_OUTPUT);
        model.window_excludes_output = true;

        model.apply_declared(&declared);

        assert_eq!(
            (
                model.context_window,
                model.max_output_tokens,
                model.window_excludes_output
            ),
            (window, Some(output), excludes_output),
            "{DECLARED_LIMITS_WIN}"
        );
    }

    #[test]
    fn discovered_context_window_flows_into_from_base_for_unknown_model() {
        use crate::model::ModelInfo;

        let model_id = "test-discovered-context-window-model";
        let expected_window: u32 = 131_072;

        model_registry::set_known_models(
            "ollama",
            vec![ModelInfo {
                context_window: Some(expected_window),
                ..ModelInfo::id_only(model_id.to_string())
            }],
        );

        let model =
            Model::from_base(ManifestRegistry::get("ollama").unwrap(), "ollama", model_id).unwrap();
        assert_eq!(model.context_window, expected_window);

        // A dynamic/custom slug shares its base provider's discovery.
        let wrapped = Model::from_base(
            ManifestRegistry::get("ollama").unwrap(),
            "my-ollama-wrap",
            model_id,
        )
        .unwrap();
        assert_eq!(wrapped.spec(), format!("my-ollama-wrap/{model_id}"));
        assert_eq!(wrapped.context_window, expected_window);
    }

    #[test]
    fn wrapper_discovery_wins_over_metadata_from_its_base_provider() {
        let model_id = "test-wrapper-specific-discovery";
        let wrapper_slug = "test-openai-wrapper";
        let base_window = 64_000;
        let wrapper_window = 192_000;
        model_registry::set_known_models(
            "openai",
            vec![ModelInfo {
                context_window: Some(base_window),
                ..ModelInfo::id_only(model_id.into())
            }],
        );
        model_registry::set_known_models(
            wrapper_slug,
            vec![ModelInfo {
                context_window: Some(wrapper_window),
                ..ModelInfo::id_only(model_id.into())
            }],
        );

        let model = Model::from_base(
            ManifestRegistry::get("openai").unwrap(),
            wrapper_slug,
            model_id,
        )
        .unwrap();

        assert_eq!(model.spec(), format!("{wrapper_slug}/{model_id}"));
        assert_eq!(model.context_window, wrapper_window);
    }

    /// "We could not read a price" must never reach the picker as "free", so
    /// only an explicit zero from discovery sets the flag.
    #[test_case(Some(ModelPricing::ZERO), true  ; "explicit_zero_is_free")]
    #[test_case(Some(PAID_PRICING),       false ; "priced_is_not_free")]
    #[test_case(None,                     false ; "unknown_price_is_not_free")]
    fn discovered_pricing_decides_free(pricing: Option<ModelPricing>, expected: bool) {
        let model_id = "test-discovered-free-model";
        model_registry::set_known_models(
            "ollama",
            vec![ModelInfo {
                pricing,
                ..ModelInfo::id_only(model_id.to_string())
            }],
        );

        let model =
            Model::from_base(ManifestRegistry::get("ollama").unwrap(), "ollama", model_id).unwrap();
        assert_eq!(model.is_free(), expected, "{FREE_MEANS_A_KNOWN_ZERO}");
    }

    const PRICE_PERIOD_MODEL: &str = "test-price-period-model";
    const TABLE_INPUT_RATE: f64 = 1.0;
    const PERIOD_INPUT_RATE: f64 = 2.0;
    const DISCOVERED_INPUT_RATE: f64 = 5.0;
    const fn input_only(input: f64) -> ModelPricing {
        ModelPricing {
            input,
            output: 0.0,
            cache_write: 0.0,
            cache_read: 0.0,
            fast: None,
            tiers: ModelPricing::UNTIERED,
        }
    }
    const PRICE_PERIOD_ENTRIES: &[ModelEntry] = &[ModelEntry {
        prefixes: &[PRICE_PERIOD_MODEL],
        small: false,
        family: ModelFamily::Generic,
        vision: false,
        default: true,
        pricing: input_only(TABLE_INPUT_RATE),
        max_output_tokens: None,
        context_window: 1_000,
        window_excludes_output: false,
        unsupported: None,
        reasoning_options: None,
        api: None,
        plan_context_window: None,
        supports_thinking: None,
    }];
    /// One date the suite never reaches and one long gone, so the real clock
    /// that `from_base` reads cannot move the answer.
    const NEVER_REACHED: civil::Date = civil::date(9999, 1, 1);
    const LONG_GONE: civil::Date = civil::date(2000, 1, 1);
    const fn period_rates(during: Period) -> [PricePeriod; 1] {
        [PricePeriod {
            prefix: PRICE_PERIOD_MODEL,
            during,
            pricing: input_only(PERIOD_INPUT_RATE),
        }]
    }
    const RAISE_AHEAD: &[PricePeriod] = &period_rates(Period::from(NEVER_REACHED));
    const RAISE_PASSED: &[PricePeriod] = &period_rates(Period::from(LONG_GONE));
    const PROMO_RUNNING: &[PricePeriod] = &period_rates(Period::until(NEVER_REACHED));
    const PROMO_ENDED: &[PricePeriod] = &period_rates(Period::until(LONG_GONE));
    const PERIOD_RIDES_ON_THE_TABLE: &str =
        "dated rates belong to the table's rates and to nothing a provider reported";

    /// Rates are whichever side of the period today sits on. They ride along
    /// while an edge is ahead, and rates a provider reported owe the table
    /// nothing.
    #[test_case("test-price-period-ahead", RAISE_AHEAD, None, TABLE_INPUT_RATE, true        ; "a_raise_ahead_rides_along")]
    #[test_case("test-price-period-passed", RAISE_PASSED, None, PERIOD_INPUT_RATE, false    ; "a_raise_passed_replaces_the_table")]
    #[test_case("test-price-period-promo", PROMO_RUNNING, None, PERIOD_INPUT_RATE, true     ; "a_running_promotion_rides_along")]
    #[test_case("test-price-period-ended", PROMO_ENDED, None, TABLE_INPUT_RATE, false       ; "an_ended_promotion_leaves_the_table")]
    #[test_case("test-price-period-listed", RAISE_AHEAD, Some(DISCOVERED_INPUT_RATE), DISCOVERED_INPUT_RATE, false ; "discovery_drops_it")]
    fn a_price_period_follows_the_table_rates(
        slug: &'static str,
        periods: &'static [PricePeriod],
        discovered_rate: Option<f64>,
        expected_rate: f64,
        expected_carried: bool,
    ) {
        model_registry::set_known_models(
            slug,
            vec![ModelInfo {
                pricing: discovered_rate.map(input_only),
                ..ModelInfo::id_only(PRICE_PERIOD_MODEL.to_string())
            }],
        );
        let manifest = ProviderManifest {
            slug,
            models: PRICE_PERIOD_ENTRIES,
            price_periods: periods,
            pricing_schedule: None,
            catalog_slug: None,
            ..*ManifestRegistry::get("google").unwrap()
        };

        let model =
            Model::from_base(Box::leak(Box::new(manifest)), slug, PRICE_PERIOD_MODEL).unwrap();

        assert_eq!(
            model.pricing.input, expected_rate,
            "{PERIOD_RIDES_ON_THE_TABLE}"
        );
        assert_eq!(
            model.dated_rates.is_some(),
            expected_carried,
            "{PERIOD_RIDES_ON_THE_TABLE}"
        );
    }

    /// Every entry `prefix` names in `manifest`.
    fn entries_named<'a>(manifest: &'a ProviderManifest, prefix: &str) -> Vec<&'a ModelEntry> {
        manifest
            .models
            .iter()
            .filter(|entry| entry.prefixes.contains(&prefix))
            .collect()
    }

    fn assert_dated_once(manifest: &ProviderManifest, prefixes: &[&str], period: Period) {
        for prefix in prefixes {
            let named = entries_named(manifest, prefix);
            let [entry] = named[..] else {
                panic!(
                    "{} names {} entries for {prefix}",
                    manifest.slug,
                    named.len()
                );
            };
            let rows = prefixes
                .iter()
                .filter(|other| entry.prefixes.contains(other))
                .count();
            assert_eq!(rows, 1, "{} dates {prefix}'s entry twice", manifest.slug);
        }
        if let (Some(from), Some(until)) = (period.from, period.until) {
            assert!(
                from < until,
                "{}: {from} is not before {until}",
                manifest.slug
            );
        }
    }

    /// A row in the wrong table, on the wrong prefix, twice for one entry, or
    /// one that repeats the rates it replaces changes nothing and only looks
    /// handled.
    #[test]
    fn every_dated_row_names_one_entry_and_changes_it() {
        let rates = |p: &ModelPricing| (p.input, p.output, p.cache_write, p.cache_read);
        for manifest in ManifestRegistry::builtins() {
            let priced: Vec<&str> = manifest.price_periods.iter().map(|p| p.prefix).collect();
            for period in manifest.price_periods {
                assert_dated_once(manifest, &priced, period.during);
                let entry = entries_named(manifest, period.prefix)[0];
                assert_ne!(
                    rates(&entry.pricing),
                    rates(&period.pricing),
                    "{}/{} sets the rates it has",
                    manifest.slug,
                    period.prefix
                );
            }
            let dated: Vec<&str> = manifest.availability.iter().map(|a| a.prefix).collect();
            for row in manifest.availability {
                assert_dated_once(manifest, &dated, row.during);
                assert_ne!(
                    row.during,
                    Period {
                        from: None,
                        until: None
                    },
                    "{}/{} is dated with no date",
                    manifest.slug,
                    row.prefix
                );
            }
        }
    }

    const RETIRED_PROVIDER: &str = "copilot";
    const RETIRED_ID: &str = "claude-opus-5";
    const RETIRED_ON: &str = "2026-11-16T00:00:00Z";
    /// Copilot's Opus 5 rates for [`ONE_MILLION_TOKENS`] input and output.
    const RETIRED_LIST_PRICE: f64 = 5.00 + 25.00;
    const ONE_MILLION_TOKENS: u64 = 1_000_000;
    const RETIRED_STILL_RESOLVES: &str =
        "a retired model leaves lists only: an explicit id keeps its entry and its price";

    #[test]
    fn a_retired_model_still_resolves_with_its_price() {
        let manifest = ManifestRegistry::get(RETIRED_PROVIDER).unwrap();
        let entry = lookup_entry(manifest.models, RETIRED_ID).unwrap();
        let retired: Timestamp = RETIRED_ON.parse().unwrap();
        assert!(!manifest.is_listed_at(entry, retired));

        let model = Model::from_spec(&format!("{RETIRED_PROVIDER}/{RETIRED_ID}"))
            .expect(RETIRED_STILL_RESOLVES);
        let usage = TokenUsage {
            input: ONE_MILLION_TOKENS,
            output: ONE_MILLION_TOKENS,
            ..Default::default()
        };
        assert_eq!(
            model.list_cost(&usage, false),
            Some(RETIRED_LIST_PRICE),
            "{RETIRED_STILL_RESOLVES}"
        );
        assert_eq!(
            Model::class_of(RETIRED_PROVIDER, RETIRED_ID),
            Some(ModelPurpose::Best),
            "{RETIRED_STILL_RESOLVES}"
        );
    }

    /// A schedule hung on the wrong manifest silently doubles every turn of a
    /// provider that bills flat.
    #[test]
    fn only_deepseek_bills_by_the_clock() {
        let scheduled: Vec<&str> = ManifestRegistry::builtins()
            .iter()
            .filter(|m| m.pricing_schedule.is_some())
            .map(|m| m.slug)
            .collect();
        assert_eq!(scheduled, SCHEDULED_PROVIDERS);
    }

    /// Nothing else pins the wiring: a real DeepSeek model has to pick the
    /// schedule up out of its manifest, and `list_cost` has to stay out of it.
    /// `billed_cost` reads the real clock, so the expectation is sampled either
    /// side of the call in case the hour ticks over mid-test.
    #[test]
    fn deepseek_bills_its_peak_surcharge_on_top_of_the_table() {
        let model = Model::from_spec(DEEPSEEK_SPEC).unwrap();
        let schedule = ManifestRegistry::for_slug(&model.provider)
            .and_then(|m| m.pricing_schedule)
            .expect("deepseek bills by the clock");

        let list = model.list_cost(&INPUT_ONLY, false).unwrap();
        let table_price = INPUT_ONLY.input as f64 * model.pricing.input / PER_MILLION;
        assert!(
            (list - table_price).abs() < EPSILON,
            "list_cost {list} must be the table price {table_price}, surcharge free"
        );

        let before = schedule.multiplier_at(Timestamp::now());
        let billed = model.billed_cost(&INPUT_ONLY, false).unwrap();
        let after = schedule.multiplier_at(Timestamp::now());
        assert!(
            [before, after]
                .iter()
                .any(|multiplier| (billed - list * multiplier).abs() < EPSILON),
            "billed {billed} is not {list} scaled by the schedule ({before} or {after})"
        );
    }

    /// A schedule must not turn "no price" into "$0.000". Callers hide `None`,
    /// and any multiple of nothing is still nothing.
    #[test]
    fn unpriced_models_stay_unpriced_under_a_schedule() {
        let model = Model::from_spec(UNPRICED_DEEPSEEK_SPEC).unwrap();
        assert!(model.pricing.is_zero());
        assert_eq!(model.list_cost(&INPUT_ONLY, false), None);
        assert_eq!(model.billed_cost(&INPUT_ONLY, false), None);
    }

    /// Every later total is rebuilt from what was stored, so storing a turn must
    /// not shuffle the counters, invent one, or drop the cost.
    #[test]
    fn billed_stores_every_counter_and_the_cost() {
        assert_eq!(
            COUNTERS.billed(Some(RECORDED_COST), Billing::Api),
            StoredTokenUsage {
                input: COUNTERS.input,
                output: COUNTERS.output,
                cache_creation: COUNTERS.cache_creation,
                cache_read: COUNTERS.cache_read,
                cost: Some(RECORDED_COST),
                subscription_cost: None,
                no_cost_estimate: false,
            }
        );
        assert_eq!(COUNTERS.billed(None, Billing::Api).cost, None);
    }

    const WRONG_COLUMN: &str = "a price must land under the payer that owes it";

    #[test_case(Billing::Api,          Some(RECORDED_COST), None ; "an_api_key_is_invoiced")]
    #[test_case(Billing::Subscription, None, Some(RECORDED_COST) ; "a_plan_owes_nothing")]
    fn billed_files_the_price_under_its_payer(
        billing: Billing,
        cost: Option<f64>,
        subscription_cost: Option<f64>,
    ) {
        let stored = COUNTERS.billed(Some(RECORDED_COST), billing);
        assert_eq!(stored.cost, cost, "{WRONG_COLUMN}");
        assert_eq!(
            stored.subscription_cost, subscription_cost,
            "{WRONG_COLUMN}"
        );
    }
}
