//! What embedding models list at, from the `embedding_models` table of the
//! model file. Caudra records no embedding spend: these are catalog prices.

use caudra_models::{EmbeddingModel, EmbeddingPricing};
use jiff::Timestamp;

use crate::pricing::price_at;

const TOKENS_PER_MILLION: f64 = 1_000_000.0;

/// The table entry for `model` on `backend`. The longest matching prefix
/// wins, so a dated snapshot is priced by its model's entry.
pub fn embedding_entry(backend: &str, model: &str) -> Option<EmbeddingModel> {
    caudra_models::embedding_entry(
        &crate::model_data::current().embedding_models,
        backend,
        model,
    )
    .cloned()
}

/// The price `entry` has at `at`.
pub fn embedding_pricing(entry: &EmbeddingModel, at: Timestamp) -> &EmbeddingPricing {
    price_at(&entry.pricing, &entry.price_periods, at)
}

/// What embedding `tokens` input tokens with `model` costs at the list price
/// in force at `at`. `None` for a model outside the table.
pub fn embedding_cost(backend: &str, model: &str, tokens: u64, at: Timestamp) -> Option<f64> {
    let entry = embedding_entry(backend, model)?;
    Some(tokens as f64 * embedding_pricing(&entry, at).input / TOKENS_PER_MILLION)
}

#[cfg(test)]
mod tests {
    use caudra_config::embeddings::EMBEDDING_PRESETS;
    use caudra_models::{
        EMBEDDING_BACKENDS, EmbeddingModel, EmbeddingPricing, EntryPricePeriod, Period,
    };
    use test_case::test_case;

    use super::{embedding_cost, embedding_entry};
    use crate::model_data::edit_payload;

    const TOLERANCE: f64 = 1e-12;
    const MILLION: u64 = 1_000_000;
    const NOW: &str = "2026-10-29T12:00:00Z";
    const OPENAI: &str = "openai";
    const GEMINI: &str = "gemini";
    const SMALL: &str = "text-embedding-3-small";
    const FAMILY: &str = "text-embedding-3";
    const GEMINI_MODEL: &str = "gemini-embedding-2";

    fn entry(backend: &str, prefix: &str, input: f64) -> EmbeddingModel {
        EmbeddingModel {
            backend: backend.into(),
            prefixes: vec![prefix.into()],
            display_name: None,
            pricing: EmbeddingPricing {
                input,
                batch_input: None,
            },
            dimensions: None,
            max_input_tokens: None,
            price_periods: Vec::new(),
            note: None,
            source: "fixture".into(),
        }
    }

    fn install_table() {
        edit_payload(|payload| {
            let mut gemini = entry(GEMINI, GEMINI_MODEL, 0.2);
            gemini.price_periods.push(EntryPricePeriod {
                during: Period {
                    from: None,
                    until: Some("2027-01-01".parse().unwrap()),
                },
                pricing: EmbeddingPricing {
                    input: 0.1,
                    batch_input: None,
                },
                note: None,
                source: None,
            });
            payload.embedding_models = vec![
                entry(OPENAI, FAMILY, 0.13),
                entry(OPENAI, SMALL, 0.02),
                gemini,
            ];
        });
    }

    #[test_case(OPENAI, SMALL, Some(SMALL); "exact")]
    #[test_case(OPENAI, "text-embedding-3-small-2026-01-01", Some(SMALL); "longest_prefix")]
    #[test_case(OPENAI, "text-embedding-3-large", Some(FAMILY); "broader_prefix")]
    #[test_case(GEMINI, SMALL, None; "another_backend")]
    #[test_case(OPENAI, "nomic-embed-text", None; "unknown")]
    fn entries_match_by_longest_prefix_on_their_backend(
        backend: &str,
        model: &str,
        expected: Option<&str>,
    ) {
        install_table();
        assert_eq!(
            embedding_entry(backend, model).map(|entry| entry.prefixes[0].clone()),
            expected.map(str::to_owned)
        );
    }

    #[test_case(OPENAI, SMALL, NOW, 0.02; "openai_small")]
    #[test_case(GEMINI, GEMINI_MODEL, "2026-12-31T23:59:59Z", 0.1; "inside_the_period")]
    #[test_case(GEMINI, GEMINI_MODEL, "2027-01-01T00:00:00Z", 0.2; "after_the_period")]
    fn a_million_tokens_cost_the_rate_in_force(backend: &str, model: &str, at: &str, rate: f64) {
        install_table();
        let cost = embedding_cost(backend, model, MILLION, at.parse().unwrap()).unwrap();
        assert!((cost - rate).abs() < TOLERANCE, "{cost} != {rate}");
    }

    #[test]
    fn a_model_outside_the_table_is_unpriced() {
        install_table();
        assert_eq!(
            embedding_cost(GEMINI, SMALL, MILLION, NOW.parse().unwrap()),
            None
        );
    }

    #[test]
    fn the_published_backends_are_the_embedding_presets() {
        let mut presets: Vec<_> = EMBEDDING_PRESETS.iter().map(|preset| preset.name).collect();
        presets.sort_unstable();
        let mut backends = EMBEDDING_BACKENDS.to_vec();
        backends.sort_unstable();
        assert_eq!(backends, presets);
    }
}
