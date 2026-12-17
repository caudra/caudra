use std::collections::BTreeMap;

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::catalog::CatalogProvider;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Snapshot {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub format: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub updated_at: Timestamp,
    pub content_sha256: String,
    #[serde(flatten)]
    pub payload: Payload,
}

/// `Snapshot`'s fields as one flat struct, to deserialize it. Through
/// `#[serde(flatten)]`, serde buffers the whole document first, and parsing the
/// model catalog takes about 40% longer.
#[derive(Deserialize)]
struct SnapshotFields {
    #[serde(rename = "$schema", default)]
    schema: Option<String>,
    format: u32,
    updated_at: Timestamp,
    content_sha256: String,
    #[serde(default)]
    providers: Vec<Provider>,
    #[serde(default)]
    decision_models: Vec<DecisionModel>,
    #[serde(default)]
    image_models: Vec<ImageModel>,
    #[serde(default)]
    embedding_models: Vec<EmbeddingModel>,
    #[serde(default)]
    catalog: BTreeMap<String, CatalogProvider>,
}

impl<'de> Deserialize<'de> for Snapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = SnapshotFields::deserialize(deserializer)?;
        Ok(Self {
            schema: fields.schema,
            format: fields.format,
            updated_at: fields.updated_at,
            content_sha256: fields.content_sha256,
            payload: Payload {
                providers: fields.providers,
                decision_models: fields.decision_models,
                image_models: fields.image_models,
                embedding_models: fields.embedding_models,
                catalog: fields.catalog,
            },
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Payload {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decision_models: Vec<DecisionModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_models: Vec<ImageModel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embedding_models: Vec<EmbeddingModel>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub catalog: BTreeMap<String, CatalogProvider>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Provider {
    pub slug: String,
    pub display_name: String,
    pub family: Family,
    #[serde(default)]
    pub supports_thinking: bool,
    #[serde(default)]
    pub accepts_arbitrary_models: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_max_output: Option<u32>,
    pub fallback_context_window: u32,
    #[serde(default)]
    pub serves_fast_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_schedule: Option<PricingSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generations: Vec<Generation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price_periods: Vec<PricePeriod>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub availability: Vec<Availability>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModelEntry {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    #[serde(default)]
    pub small: bool,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub vision: bool,
    pub family: Family,
    pub pricing: Pricing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub context_window: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub window_excludes_output: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_options: Option<Vec<ReasoningOption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<Api>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A span of UTC days.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Period {
    /// The first day in the span. Without it, the span has no start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub from: Option<Date>,
    /// The first day after the span. Without it, the span has no end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub until: Option<Date>,
}

impl Period {
    /// Whether `day` falls inside: `from <= day < until`, with a missing
    /// bound open.
    pub fn contains(&self, day: Date) -> bool {
        self.from.is_none_or(|from| from <= day) && self.until.is_none_or(|until| day < until)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<FastPricing>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<Tier>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FastPricing {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Tier {
    pub above: u32,
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<FastPricing>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricingSchedule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<PricingWindow>,
    pub multiplier: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricingWindow {
    pub start: u8,
    pub end: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Generation {
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PricePeriod {
    pub prefix: String,
    pub during: Period,
    pub pricing: Pricing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Availability {
    pub prefix: String,
    pub during: Period,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DecisionModel {
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    pub pricing: Pricing,
    /// A price for a span of days. At most one per entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price_periods: Vec<EntryPricePeriod<Pricing>>,
    pub source: String,
}

/// A price an entry has for a span of UTC days. Outside `during`, the entry's
/// own `pricing` applies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "{P}Period"))]
pub struct EntryPricePeriod<P> {
    /// The days this price applies. Needs a `from` or an `until` date.
    pub during: Period,
    pub pricing: P,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The page that announces the price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The price on `day`: that of the period around it, else `pricing`.
pub fn price_on<'a, P>(pricing: &'a P, periods: &'a [EntryPricePeriod<P>], day: Date) -> &'a P {
    periods
        .iter()
        .find(|period| period.during.contains(day))
        .map_or(pricing, |period| &period.pricing)
}

impl DecisionModel {
    pub fn pricing_on(&self, day: Date) -> &Pricing {
        price_on(&self.pricing, &self.price_periods, day)
    }
}

/// A model behind `image_generate`. Image models are their own class: they
/// never appear among the chat models of `/model`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImageModel {
    /// The image backend that serves it, such as `openai`, `bfl` or `fal`.
    pub backend: String,
    /// The id sent to the backend. An answered id that starts with it, such
    /// as a dated snapshot, is priced by this entry.
    pub id: String,
    pub display_name: String,
    /// The model a backend uses when none is chosen. At most one per backend.
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
    pub pricing: ImagePricing,
    /// A price for a span of days. At most one per entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price_periods: Vec<EntryPricePeriod<ImagePricing>>,
    /// How many reference images one call may carry. 0 means text only.
    #[serde(default)]
    pub max_references: u32,
    /// The `quality` values the backend accepts, cheapest first. Empty when
    /// it has no quality setting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub qualities: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub seed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The provider page that states the prices.
    pub source: String,
}

/// What one generated image costs, in US dollars. Token rates are per million
/// tokens. A cost the backend reports itself always wins over this estimate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImagePricing {
    PerImage {
        image: f64,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        by_quality: BTreeMap<String, f64>,
        #[serde(default)]
        input_image: f64,
    },
    /// The first megapixel at `first`, each further one at `extra`, and every
    /// reference megapixel at `input`.
    PerMegapixel {
        first: f64,
        extra: f64,
        #[serde(default)]
        input: f64,
    },
    Tokens {
        text_input: f64,
        image_input: f64,
        image_output: f64,
    },
    /// Billed against a subscription plan, with no list price per image.
    Subscription,
    /// A pricing type this Caudra does not know: the model stays usable, unpriced.
    #[serde(other)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    Unknown,
}

impl ImageModel {
    pub fn pricing_on(&self, day: Date) -> &ImagePricing {
        price_on(&self.pricing, &self.price_periods, day)
    }
}

/// A model an embedding endpoint serves. Caudra uses these prices for
/// estimates only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EmbeddingModel {
    /// The embedding preset that serves it, such as `openai`, `gemini` or
    /// `voyage`.
    pub backend: String,
    /// Model ids this entry prices. The longest prefix an id starts with
    /// wins, so a dated snapshot is priced by its model's entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub pricing: EmbeddingPricing,
    /// The default vector width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    /// The most tokens one input may hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    /// A price for a span of days. At most one per entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price_periods: Vec<EntryPricePeriod<EmbeddingPricing>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The provider page that states the prices.
    pub source: String,
}

/// What embedding input costs, in US dollars per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EmbeddingPricing {
    pub input: f64,
    /// The rate through the provider's batch API, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_input: Option<f64>,
}

impl EmbeddingModel {
    pub fn pricing_on(&self, day: Date) -> &EmbeddingPricing {
        price_on(&self.pricing, &self.price_periods, day)
    }
}

/// The embedding backends Caudra has presets for. The repository publishes
/// entries for these alone, while a snapshot may name others for later
/// clients.
pub const EMBEDDING_BACKENDS: &[&str] =
    &["openai", "gemini", "mistral", "voyage", "jina", "ollama"];

/// The entry of `models` that prices `model` on `backend`: the one with the
/// longest prefix `model` starts with, so a dated snapshot is priced by its
/// model's entry.
pub fn embedding_entry<'a>(
    models: &'a [EmbeddingModel],
    backend: &str,
    model: &str,
) -> Option<&'a EmbeddingModel> {
    models
        .iter()
        .filter(|entry| entry.backend == backend)
        .flat_map(|entry| entry.prefixes.iter().map(move |prefix| (prefix, entry)))
        .filter(|(prefix, _)| model.starts_with(prefix.as_str()))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, entry)| entry)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Family {
    Claude,
    Generic,
    Gemini,
    Glm,
    Gpt,
    Synthetic,
    Unknown(String),
}

impl Serialize for Family {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Claude => "claude",
            Self::Generic => "generic",
            Self::Gemini => "gemini",
            Self::Glm => "glm",
            Self::Gpt => "gpt",
            Self::Synthetic => "synthetic",
            Self::Unknown(value) => value,
        })
    }
}

impl<'de> Deserialize<'de> for Family {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(deserializer)?.as_str() {
            "claude" => Self::Claude,
            "generic" => Self::Generic,
            "gemini" => Self::Gemini,
            "glm" => Self::Glm,
            "gpt" => Self::Gpt,
            "synthetic" => Self::Synthetic,
            value => Self::Unknown(value.to_owned()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Api {
    ChatCompletions,
    Responses,
    Unknown(String),
}

impl Serialize for Api {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::ChatCompletions => "chat_completions",
            Self::Responses => "responses",
            Self::Unknown(value) => value,
        })
    }
}

impl<'de> Deserialize<'de> for Api {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(deserializer)?.as_str() {
            "chat_completions" => Self::ChatCompletions,
            "responses" => Self::Responses,
            value => Self::Unknown(value.to_owned()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningOption {
    Toggle,
    Effort {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<String>,
    },
    BudgetTokens {
        #[serde(skip_serializing_if = "Option::is_none")]
        min: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
    Unknown,
}

impl<'de> Deserialize<'de> for ReasoningOption {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum Wire {
            Toggle,
            Effort {
                #[serde(default)]
                values: Vec<String>,
            },
            BudgetTokens {
                #[serde(default, deserialize_with = "deserialize_bound")]
                min: Option<u32>,
                #[serde(default, deserialize_with = "deserialize_bound")]
                max: Option<u32>,
            },
            #[serde(other)]
            Unknown,
        }

        Ok(match Wire::deserialize(deserializer)? {
            Wire::Toggle => Self::Toggle,
            Wire::Effort { values } => Self::Effort { values },
            Wire::BudgetTokens { min, max } => Self::BudgetTokens { min, max },
            Wire::Unknown => Self::Unknown,
        })
    }
}

fn deserialize_bound<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    let raw = Option::<i64>::deserialize(deserializer)?;
    Ok(raw.and_then(|value| u32::try_from(value).ok()))
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Provider {
    pub fn unsupported_reason(&self, supported: &[&str]) -> Option<String> {
        unsupported_reason(&self.family, &self.requires, supported)
    }
}

impl ModelEntry {
    pub fn unsupported_reason(&self, supported: &[&str]) -> Option<String> {
        unsupported_reason(&self.family, &self.requires, supported).or_else(|| {
            if let Some(Api::Unknown(api)) = &self.api {
                Some(format!("API {api:?} needs a newer Caudra"))
            } else {
                None
            }
        })
    }
}

fn unsupported_reason(family: &Family, requires: &[String], supported: &[&str]) -> Option<String> {
    if let Family::Unknown(family) = family {
        return Some(format!("family {family:?} needs a newer Caudra"));
    }
    requires
        .iter()
        .find(|requirement| !supported.contains(&requirement.as_str()))
        .map(|requirement| format!("requirement {requirement:?} needs a newer Caudra"))
}

#[cfg(feature = "schema")]
mod schema {
    use std::borrow::Cow;

    use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};

    use super::{Api, Family, ReasoningOption};

    impl JsonSchema for Api {
        fn schema_name() -> Cow<'static, str> {
            "Api".into()
        }

        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            json_schema!({
                "type": "string",
                "description": "Known APIs are chat_completions and responses. Other strings require a newer Caudra.",
                "examples": ["chat_completions", "responses"]
            })
        }
    }

    impl JsonSchema for Family {
        fn schema_name() -> Cow<'static, str> {
            "Family".into()
        }

        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            json_schema!({
                "type": "string",
                "description": "Known families are claude, generic, gemini, glm, gpt, synthetic. Other strings require a newer Caudra.",
                "examples": ["claude", "generic", "gemini", "glm", "gpt", "synthetic"]
            })
        }
    }

    impl JsonSchema for ReasoningOption {
        fn schema_name() -> Cow<'static, str> {
            "ReasoningOption".into()
        }

        fn json_schema(_: &mut SchemaGenerator) -> Schema {
            json_schema!({
                "type": "object",
                "required": ["type"],
                "oneOf": [
                    {"properties": {"type": {"const": "toggle"}}},
                    {"properties": {"type": {"const": "effort"}, "values": {"type": "array", "items": {"type": "string"}}}},
                    {"properties": {"type": {"const": "budget_tokens"}, "min": {"type": ["integer", "null"]}, "max": {"type": ["integer", "null"]}}},
                    {"properties": {"type": {"type": "string", "not": {"enum": ["toggle", "effort", "budget_tokens"]}}}}
                ]
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    #[cfg(feature = "schema")]
    use schemars::schema_for;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{Api, Family, ImagePricing, ModelEntry, ReasoningOption};
    use crate::{parse_bounded, tests::fixture};

    const FAMILY_MESSAGE: &str = "family \"future\" needs a newer Caudra";
    const REQUIREMENT_MESSAGE: &str = "requirement \"future\" needs a newer Caudra";
    const API_MESSAGE: &str = "API \"future\" needs a newer Caudra";

    #[test_case("chat_completions", Api::ChatCompletions; "chat")]
    #[test_case("responses", Api::Responses; "responses")]
    #[test_case("future", Api::Unknown("future".to_owned()); "unknown")]
    fn apis_round_trip_and_classify_support(text: &str, expected: Api) {
        let value = json!(text);
        let api: Api = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(api, expected);
        assert_eq!(serde_json::to_value(&api).unwrap(), value);
        let mut model = fixture().payload.providers.remove(0).models.remove(0);
        model.api = Some(api);
        assert_eq!(
            model.unsupported_reason(&[]).as_deref(),
            matches!(expected, Api::Unknown(_)).then_some(API_MESSAGE)
        );
    }

    #[test_case("claude", Family::Claude; "claude")]
    #[test_case("generic", Family::Generic; "generic")]
    #[test_case("gemini", Family::Gemini; "gemini")]
    #[test_case("glm", Family::Glm; "glm")]
    #[test_case("gpt", Family::Gpt; "gpt")]
    #[test_case("synthetic", Family::Synthetic; "synthetic")]
    #[test_case("future", Family::Unknown("future".to_owned()); "unknown")]
    fn families_round_trip(text: &str, expected: Family) {
        let value = json!(text);
        assert_eq!(
            serde_json::from_value::<Family>(value.clone()).unwrap(),
            expected
        );
        assert_eq!(serde_json::to_value(expected).unwrap(), value);
    }

    #[test_case(json!({"type": "toggle"}), ReasoningOption::Toggle; "toggle")]
    #[test_case(json!({"type": "effort", "values": ["low"]}), ReasoningOption::Effort { values: vec!["low".to_owned()] }; "effort")]
    #[test_case(json!({"type": "budget_tokens", "min": 1, "max": 2}), ReasoningOption::BudgetTokens { min: Some(1), max: Some(2) }; "budget")]
    #[test_case(json!({"type": "budget_tokens", "min": -1, "max": -10}), ReasoningOption::BudgetTokens { min: None, max: None }; "negative_budget")]
    #[test_case(json!({"type": "budget_tokens"}), ReasoningOption::BudgetTokens { min: None, max: None }; "absent_budget")]
    #[test_case(json!({"type": "future", "future_field": {"foo": [1]}}), ReasoningOption::Unknown; "unknown")]
    fn reasoning_options_parse(value: Value, expected: ReasoningOption) {
        let option: ReasoningOption = serde_json::from_value(value).unwrap();
        assert_eq!(option, expected);
        assert_eq!(
            serde_json::from_value::<ReasoningOption>(serde_json::to_value(option).unwrap())
                .unwrap(),
            expected
        );
    }

    #[test]
    fn unknown_enums_do_not_reject_snapshot() {
        let mut value = serde_json::to_value(fixture()).unwrap();
        value["providers"][0]["family"] = json!("future");
        value["providers"][0]["models"][0]["reasoning_options"] = json!([{"type": "future"}]);
        let snapshot = parse_bounded(&serde_json::to_vec(&value).unwrap()).unwrap();
        let provider = &snapshot.payload.providers[0];
        assert_eq!(provider.family, Family::Unknown("future".to_owned()));
        assert_eq!(
            provider.models[0].reasoning_options,
            Some(vec![ReasoningOption::Unknown])
        );
    }

    #[test_case(json!({"type": "per_image", "image": 0.04}), ImagePricing::PerImage { image: 0.04, by_quality: BTreeMap::new(), input_image: 0.0 }; "per_image")]
    #[test_case(json!({"type": "per_image", "image": 0.04, "by_quality": {"high": 0.16}, "input_image": 0.01}), ImagePricing::PerImage { image: 0.04, by_quality: BTreeMap::from([("high".to_owned(), 0.16)]), input_image: 0.01 }; "per_image_by_quality")]
    #[test_case(json!({"type": "per_megapixel", "first": 0.03, "extra": 0.015}), ImagePricing::PerMegapixel { first: 0.03, extra: 0.015, input: 0.0 }; "per_megapixel")]
    #[test_case(json!({"type": "tokens", "text_input": 5.0, "image_input": 8.0, "image_output": 30.0}), ImagePricing::Tokens { text_input: 5.0, image_input: 8.0, image_output: 30.0 }; "tokens")]
    #[test_case(json!({"type": "subscription"}), ImagePricing::Subscription; "subscription")]
    #[test_case(json!({"type": "per_second", "gpu": "h100"}), ImagePricing::Unknown; "unknown")]
    fn image_pricing_parses_and_tolerates_future_types(value: Value, expected: ImagePricing) {
        let pricing: ImagePricing = serde_json::from_value(value).unwrap();
        assert_eq!(pricing, expected);
        if expected != ImagePricing::Unknown {
            let round_trip = serde_json::to_value(&pricing).unwrap();
            assert_eq!(
                serde_json::from_value::<ImagePricing>(round_trip).unwrap(),
                expected
            );
        }
    }

    #[test_case("2026-12-31", 0.05, 0.04, 0.01; "before_the_edge")]
    #[test_case("2027-01-01", 0.1, 0.05, 0.02; "on_the_edge")]
    fn entry_periods_set_the_price_of_the_days_they_cover(
        day: &str,
        decision: f64,
        image: f64,
        embedding: f64,
    ) {
        let payload = fixture().payload;
        let day = day.parse().unwrap();
        assert_eq!(payload.decision_models[0].pricing_on(day).input, decision);
        let ImagePricing::PerImage { image: each, .. } = payload.image_models[0].pricing_on(day)
        else {
            panic!("image-a is priced per image");
        };
        assert_eq!(*each, image);
        assert_eq!(payload.embedding_models[0].pricing_on(day).input, embedding);
    }

    #[test_case(true; "provider")]
    #[test_case(false; "model")]
    fn unsupported_classification_checks_family_then_requirements(provider: bool) {
        let mut snapshot = fixture();
        let entry = &mut snapshot.payload.providers[0];
        if provider {
            assert_eq!(entry.unsupported_reason(&[]), None);
            entry.requires = vec!["future".to_owned()];
            assert_eq!(
                entry.unsupported_reason(&[]).as_deref(),
                Some(REQUIREMENT_MESSAGE)
            );
            assert_eq!(entry.unsupported_reason(&["future"]), None);
            entry.family = Family::Unknown("future".to_owned());
            assert_eq!(
                entry.unsupported_reason(&["future"]).as_deref(),
                Some(FAMILY_MESSAGE)
            );
        } else {
            let entry = &mut entry.models[0];
            assert_eq!(entry.unsupported_reason(&[]), None);
            entry.requires = vec!["future".to_owned()];
            assert_eq!(
                entry.unsupported_reason(&[]).as_deref(),
                Some(REQUIREMENT_MESSAGE)
            );
            assert_eq!(entry.unsupported_reason(&["future"]), None);
            entry.family = Family::Unknown("future".to_owned());
            assert_eq!(
                entry.unsupported_reason(&["future"]).as_deref(),
                Some(FAMILY_MESSAGE)
            );
        }
    }

    #[test_case(false; "default_false_is_omitted")]
    #[test_case(true; "input_budget_is_explicit")]
    fn input_budget_flag_round_trips(excludes_output: bool) {
        let mut model = fixture().payload.providers.remove(0).models.remove(0);
        model.window_excludes_output = excludes_output;
        let value = serde_json::to_value(&model).unwrap();
        assert_eq!(
            value.get("window_excludes_output").is_some(),
            excludes_output
        );
        assert_eq!(serde_json::from_value::<ModelEntry>(value).unwrap(), model);
    }

    #[test]
    fn optional_fields_are_omitted_but_explicit_empty_reasoning_is_preserved() {
        let mut model = fixture().payload.providers.remove(0).models.remove(0);
        model.reasoning_options = None;
        let absent = serde_json::to_value(&model).unwrap();
        for field in [
            "note",
            "source",
            "requires",
            "reasoning_options",
            "api",
            "plan_context_window",
            "supports_thinking",
        ] {
            assert!(absent.get(field).is_none());
        }
        model.reasoning_options = Some(Vec::new());
        assert_eq!(
            serde_json::to_value(&model).unwrap()["reasoning_options"],
            json!([])
        );
    }

    #[cfg(feature = "schema")]
    #[test]
    fn generated_model_schema_describes_open_enums() {
        let schema = serde_json::to_value(schema_for!(ModelEntry)).unwrap();
        let family = &schema["$defs"]["Family"];
        let api = &schema["$defs"]["Api"];
        assert_eq!(api["type"], json!("string"));
        assert!(api.get("enum").is_none());
        assert_eq!(api["examples"], json!(["chat_completions", "responses"]));
        assert_eq!(family["type"], json!("string"));
        assert!(family.get("enum").is_none());
        assert_eq!(
            family["examples"],
            json!(["claude", "generic", "gemini", "glm", "gpt", "synthetic"])
        );
        let reasoning = &schema["$defs"]["ReasoningOption"];
        assert_eq!(reasoning["required"], json!(["type"]));
        assert_eq!(
            reasoning["oneOf"][3]["properties"]["type"],
            json!({
                "type": "string", "not": {"enum": ["toggle", "effort", "budget_tokens"]}
            })
        );
    }
}
