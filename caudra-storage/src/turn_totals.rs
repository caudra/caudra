//! What one user turn spent and how long it took, kept per turn so a reload
//! shows each turn's footer the way the live session did.

use serde::{Deserialize, Serialize};

/// The running totals of a user turn, summed over every model request it
/// made. Token counts keep the names a live turn's usage is reported under.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    /// `None` once any request of the turn had no known cost.
    pub cost_usd: Option<f64>,
    /// The model and provider that answered the turn's latest request.
    pub model: String,
    pub provider: String,
    /// From the admission of the turn's prompt to its end. `None` while the
    /// turn runs.
    pub duration_ms: Option<u64>,
}

impl TurnTotals {
    /// Adds the spend of one more request of the turn.
    pub fn add(&mut self, request: Self) {
        self.input_tokens = self.input_tokens.saturating_add(request.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(request.output_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .saturating_add(request.cache_creation_input_tokens);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .saturating_add(request.cache_read_input_tokens);
        self.cost_usd = self
            .cost_usd
            .zip(request.cost_usd)
            .map(|(sum, cost)| sum + cost);
        self.model = request.model;
        self.provider = request.provider;
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const FIRST_MODEL: &str = "first";
    const LAST_MODEL: &str = "last";
    const PROVIDER: &str = "anthropic";

    fn request(model: &str, cost_usd: Option<f64>) -> TurnTotals {
        TurnTotals {
            input_tokens: 1,
            output_tokens: 2,
            cache_creation_input_tokens: 3,
            cache_read_input_tokens: 4,
            cost_usd,
            model: model.into(),
            provider: PROVIDER.into(),
            duration_ms: None,
        }
    }

    #[test_case(Some(0.5), Some(0.25), Some(0.75) ; "every_request_priced")]
    #[test_case(Some(0.5), None, None ; "a_request_with_no_known_cost")]
    #[test_case(None, Some(0.25), None ; "a_first_request_with_no_known_cost")]
    fn a_turn_sums_its_requests_and_names_the_last_model(
        first: Option<f64>,
        second: Option<f64>,
        cost_usd: Option<f64>,
    ) {
        let mut totals = request(FIRST_MODEL, first);

        totals.add(request(LAST_MODEL, second));

        assert_eq!(
            totals,
            TurnTotals {
                input_tokens: 2,
                output_tokens: 4,
                cache_creation_input_tokens: 6,
                cache_read_input_tokens: 8,
                cost_usd,
                model: LAST_MODEL.into(),
                provider: PROVIDER.into(),
                duration_ms: None,
            }
        );
    }
}
