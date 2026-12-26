//! What an image call costs. A cost the backend reports wins; otherwise the
//! price comes from the `image_models` table of the model file.

use caudra_config::images::{ImageBackendPreset, ImageCredential};
use caudra_models::{ImageModel, ImagePricing};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::ImageUsage;
use crate::model::Billing;
use crate::pricing::price_at;

const PIXELS_PER_MEGAPIXEL: f64 = 1_000_000.0;
const ESTIMATE_MARK: &str = "≈";
const PLAN_LABEL: &str = "plan";
const DIME: f64 = 0.1;
const TOKENS_PER_MILLION: f64 = 1_000_000.0;
const FROM_PREFIX: &str = "from ";
const PER_IMAGE: &str = "/image";
const PER_MEGAPIXEL: &str = "/MP";
const PER_MILLION_IMAGE_TOKENS: &str = "/M image tokens";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "usd", rename_all = "snake_case")]
pub enum ImageCost {
    /// The charge the backend stated.
    Reported(f64),
    /// Computed from the model file's prices.
    Estimated(f64),
    /// Billed against a subscription plan.
    Subscription,
    /// Neither reported nor in the price table.
    Unpriced,
}

impl ImageCost {
    pub fn usd(self) -> Option<f64> {
        match self {
            Self::Reported(usd) | Self::Estimated(usd) => Some(usd),
            Self::Subscription | Self::Unpriced => None,
        }
    }

    /// How a card shows it: `$0.04` when stated, `≈$0.04` when estimated,
    /// `plan` on a subscription, nothing when unknown.
    pub fn label(self) -> Option<String> {
        match self {
            Self::Reported(usd) => Some(dollars(usd)),
            Self::Estimated(usd) => Some(format!("{ESTIMATE_MARK}{}", dollars(usd))),
            Self::Subscription => Some(PLAN_LABEL.to_owned()),
            Self::Unpriced => None,
        }
    }
}

/// Cents, with a tenth of a cent below a dime when it has one, so a cheap
/// image does not read as free.
fn dollars(usd: f64) -> String {
    if usd >= DIME {
        return format!("${usd:.2}");
    }
    let tenths = format!("${usd:.3}");
    match tenths.strip_suffix('0') {
        Some(cents) => cents.to_owned(),
        None => tenths,
    }
}

/// A list price in a few words, for the model picker and the docs table:
/// `$0.04/image`, `from $0.01/image` when quality changes it,
/// `$0.03/MP`, `$30/M image tokens`, or `plan`.
pub fn price_summary(pricing: &ImagePricing) -> Option<String> {
    match pricing {
        ImagePricing::PerImage {
            image, by_quality, ..
        } => {
            let cheapest = by_quality.values().copied().fold(*image, f64::min);
            let prefix = if by_quality.is_empty() {
                ""
            } else {
                FROM_PREFIX
            };
            Some(format!("{prefix}{}{PER_IMAGE}", dollars(cheapest)))
        }
        ImagePricing::PerMegapixel { first, .. } => {
            Some(format!("{}{PER_MEGAPIXEL}", dollars(*first)))
        }
        ImagePricing::Tokens { image_output, .. } => {
            Some(format!("${image_output}{PER_MILLION_IMAGE_TOKENS}"))
        }
        ImagePricing::Subscription => Some(PLAN_LABEL.to_owned()),
        ImagePricing::Unknown => None,
    }
}

/// The price `entry` has at `at`. The picker shows the one in force now.
pub fn image_pricing(entry: &ImageModel, at: Timestamp) -> &ImagePricing {
    price_at(&entry.pricing, &entry.price_periods, at)
}

/// The table entry for the first of `models` it knows on `backend`: the id
/// that answered, then the one requested. The longest matching id wins, so a
/// dated snapshot is priced by its model's entry.
pub fn image_entry(backend: &str, models: &[&str]) -> Option<ImageModel> {
    let current = crate::model_data::current();
    models.iter().find_map(|model| {
        current
            .image_models
            .iter()
            .filter(|entry| entry.backend == backend && model.starts_with(entry.id.as_str()))
            .max_by_key(|entry| entry.id.len())
            .cloned()
    })
}

/// The backend whose prices are the list prices of `backend`. A subscription
/// has none of its own, so the API of its provider counts.
pub fn list_price_backend(backend: &str) -> &str {
    match ImageBackendPreset::find(backend).map(|preset| preset.credential) {
        Some(ImageCredential::Subscription { provider }) => provider,
        _ => backend,
    }
}

/// What a call that ended at `at` cost, priced at the rates in force then.
pub fn image_cost(
    backend: &str,
    models: &[&str],
    quality: Option<&str>,
    usage: &ImageUsage,
    billing: Billing,
    at: Timestamp,
) -> ImageCost {
    if billing.is_subscription() {
        return ImageCost::Subscription;
    }
    if let Some(reported) = usage.reported_cost.filter(|cost| cost.is_finite()) {
        return ImageCost::Reported(reported);
    }
    image_entry(backend, models).map_or(ImageCost::Unpriced, |entry| {
        priced(image_pricing(&entry, at), quality, usage)
    })
}

/// Billed units, when the backend states them, count in the price's own
/// unit: images for a per-image price, megapixels for a per-megapixel one.
fn priced(pricing: &ImagePricing, quality: Option<&str>, usage: &ImageUsage) -> ImageCost {
    let images = f64::from(usage.images.max(1));
    match (pricing, usage.billable_units) {
        (ImagePricing::PerImage { image, .. }, Some(units)) => {
            return ImageCost::Estimated(units * image);
        }
        (ImagePricing::PerMegapixel { first, .. }, Some(units)) => {
            return ImageCost::Estimated(units * first);
        }
        _ => {}
    }
    match pricing {
        ImagePricing::PerImage {
            image,
            by_quality,
            input_image,
        } => {
            let each = quality
                .and_then(|quality| by_quality.get(quality))
                .unwrap_or(image);
            ImageCost::Estimated(images * each + f64::from(usage.input_images) * input_image)
        }
        ImagePricing::PerMegapixel {
            first,
            extra,
            input,
        } => {
            let each = usage.output_pixels as f64 / images / PIXELS_PER_MEGAPIXEL;
            let extra_megapixels = (each.ceil() - 1.0).max(0.0);
            let input_megapixels = (usage.input_pixels as f64 / PIXELS_PER_MEGAPIXEL).ceil();
            ImageCost::Estimated(
                images * (first + extra_megapixels * extra) + input_megapixels * input,
            )
        }
        ImagePricing::Tokens {
            text_input,
            image_input,
            image_output,
        } => ImageCost::Estimated(
            (f64::from(usage.text_input_tokens) * text_input
                + f64::from(usage.image_input_tokens) * image_input
                + f64::from(usage.output_tokens) * image_output)
                / TOKENS_PER_MILLION,
        ),
        ImagePricing::Subscription => ImageCost::Subscription,
        ImagePricing::Unknown => ImageCost::Unpriced,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use caudra_models::ImagePricing;

    use caudra_models::{EntryPricePeriod, Period};
    use jiff::Timestamp;

    use super::{ImageCost, image_cost, image_entry, image_pricing, price_summary};
    use crate::images::ImageUsage;
    use crate::model::Billing;
    use crate::model_data::edit_payload;

    const TOLERANCE: f64 = 1e-9;
    const BACKEND: &str = "fixture";
    const PER_IMAGE: &str = "image-a";
    const PER_MEGAPIXEL: &str = "image-b";
    const TOKENS: &str = "image-c";
    const NOW: &str = "2026-10-29T12:00:00Z";
    const PRICE_CHANGE: &str = "2027-01-01";
    const RAISED_PRICE: f64 = 0.05;

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    /// Raises image-a's base price from `PRICE_CHANGE`.
    fn schedule_a_raise() {
        edit_payload(|payload| {
            let entry = payload
                .image_models
                .iter_mut()
                .find(|entry| entry.backend == BACKEND && entry.id == PER_IMAGE)
                .unwrap();
            entry.price_periods.push(EntryPricePeriod {
                during: Period {
                    from: Some(PRICE_CHANGE.parse().unwrap()),
                    until: None,
                },
                pricing: ImagePricing::PerImage {
                    image: RAISED_PRICE,
                    by_quality: Default::default(),
                    input_image: 0.0,
                },
                note: None,
                source: None,
            });
        });
    }

    fn usage() -> ImageUsage {
        ImageUsage {
            images: 1,
            ..ImageUsage::default()
        }
    }

    fn estimated(model: &str, quality: Option<&str>, usage: &ImageUsage) -> f64 {
        match image_cost(BACKEND, &[model], quality, usage, Billing::Api, now()) {
            ImageCost::Estimated(usd) => usd,
            other => panic!("expected an estimate, got {other:?}"),
        }
    }

    #[test_case(None, 0, 0.04; "base_price")]
    #[test_case(Some("high"), 0, 0.16; "quality_price")]
    #[test_case(Some("ultra"), 0, 0.04; "unknown_quality_falls_back")]
    #[test_case(None, 2, 0.06; "reference_images")]
    fn per_image_prices_count_quality_and_references(
        quality: Option<&str>,
        references: u32,
        expected: f64,
    ) {
        let usage = ImageUsage {
            input_images: references,
            ..usage()
        };
        let cost = estimated(PER_IMAGE, quality, &usage);
        assert!((cost - expected).abs() < TOLERANCE, "{cost} != {expected}");
    }

    #[test_case(1024 * 1024, 0, 0.03 + 0.015; "just_over_one_megapixel")]
    #[test_case(1_000_000, 0, 0.03; "one_megapixel")]
    #[test_case(0, 0, 0.03; "unknown_size_is_one_megapixel")]
    #[test_case(2048 * 2048, 1_500_000, 0.03 + 4.0 * 0.015 + 2.0 * 0.015; "large_with_references")]
    fn per_megapixel_prices_round_megapixels_up(
        output_pixels: u64,
        input_pixels: u64,
        expected: f64,
    ) {
        let usage = ImageUsage {
            output_pixels,
            input_pixels,
            ..usage()
        };
        let cost = estimated(PER_MEGAPIXEL, None, &usage);
        assert!((cost - expected).abs() < TOLERANCE, "{cost} != {expected}");
    }

    #[test]
    fn token_prices_split_text_image_and_output() {
        let usage = ImageUsage {
            text_input_tokens: 1_000,
            image_input_tokens: 2_000,
            output_tokens: 4_000,
            ..usage()
        };
        let expected = (1_000.0 * 5.0 + 2_000.0 * 8.0 + 4_000.0 * 30.0) / 1_000_000.0;
        let cost = estimated(TOKENS, None, &usage);
        assert!((cost - expected).abs() < TOLERANCE, "{cost} != {expected}");
    }

    #[test]
    fn a_reported_cost_wins_over_the_table() {
        let usage = ImageUsage {
            reported_cost: Some(0.123),
            ..usage()
        };
        assert_eq!(
            image_cost(BACKEND, &[PER_IMAGE], None, &usage, Billing::Api, now()),
            ImageCost::Reported(0.123)
        );
    }

    #[test_case(PER_IMAGE, 2.0, 0.08; "images")]
    #[test_case(PER_MEGAPIXEL, 1.5, 0.045; "megapixels")]
    fn billed_units_count_in_the_prices_unit(model: &str, units: f64, expected: f64) {
        let usage = ImageUsage {
            billable_units: Some(units),
            ..usage()
        };
        let cost = estimated(model, None, &usage);
        assert!((cost - expected).abs() < TOLERANCE, "{cost} != {expected}");
    }

    #[test]
    fn a_subscription_is_never_priced() {
        let usage = ImageUsage {
            reported_cost: Some(0.5),
            ..usage()
        };
        assert_eq!(
            image_cost(
                BACKEND,
                &[PER_IMAGE],
                None,
                &usage,
                Billing::Subscription,
                now()
            ),
            ImageCost::Subscription
        );
    }

    #[test_case(&["image-a-2026-10-01"], Some(PER_IMAGE); "dated_snapshot")]
    #[test_case(&["unknown", PER_MEGAPIXEL], Some(PER_MEGAPIXEL); "falls_back_to_requested")]
    #[test_case(&["unknown"], None; "unknown")]
    fn entries_match_by_longest_id_prefix(models: &[&str], expected: Option<&str>) {
        assert_eq!(
            image_entry(BACKEND, models).map(|entry| entry.id),
            expected.map(str::to_owned)
        );
    }

    #[test_case(ImageCost::Reported(0.04), Some("$0.04"); "reported")]
    #[test_case(ImageCost::Reported(0.0336), Some("$0.034"); "under_a_cent_step")]
    #[test_case(ImageCost::Estimated(0.16), Some("≈$0.16"); "estimated")]
    #[test_case(ImageCost::Subscription, Some("plan"); "subscription")]
    #[test_case(ImageCost::Unpriced, None; "unpriced")]
    fn costs_are_labelled_by_how_they_are_known(cost: ImageCost, expected: Option<&str>) {
        assert_eq!(cost.label().as_deref(), expected);
    }

    #[test_case(PER_IMAGE, Some("from $0.04/image"); "per_image_with_qualities")]
    #[test_case(PER_MEGAPIXEL, Some("$0.03/MP"); "per_megapixel")]
    #[test_case(TOKENS, Some("$30/M image tokens"); "tokens")]
    fn list_prices_summarize_the_cheapest_rate(model: &str, expected: Option<&str>) {
        let entry = image_entry(BACKEND, &[model]).unwrap();
        assert_eq!(price_summary(&entry.pricing).as_deref(), expected);
    }

    #[test_case(ImagePricing::Subscription, Some("plan"); "subscription")]
    #[test_case(ImagePricing::Unknown, None; "unknown")]
    fn unlisted_prices_summarize_without_a_rate(pricing: ImagePricing, expected: Option<&str>) {
        assert_eq!(price_summary(&pricing).as_deref(), expected);
    }

    #[test]
    fn another_backends_entry_never_prices_a_model() {
        assert_eq!(
            image_cost(
                "elsewhere",
                &[PER_IMAGE],
                None,
                &usage(),
                Billing::Api,
                now()
            ),
            ImageCost::Unpriced
        );
    }

    #[test_case("2026-12-31T23:59:59Z", 0.04, "from $0.04/image"; "before_the_raise")]
    #[test_case("2027-01-01T00:00:00Z", RAISED_PRICE, "$0.05/image"; "from_the_raise")]
    fn a_price_period_prices_the_calls_and_the_summary_of_its_days(
        at: &str,
        expected: f64,
        summary: &str,
    ) {
        schedule_a_raise();
        let at: Timestamp = at.parse().unwrap();
        let cost = match image_cost(BACKEND, &[PER_IMAGE], None, &usage(), Billing::Api, at) {
            ImageCost::Estimated(usd) => usd,
            other => panic!("expected an estimate, got {other:?}"),
        };
        assert!((cost - expected).abs() < TOLERANCE, "{cost} != {expected}");
        let entry = image_entry(BACKEND, &[PER_IMAGE]).unwrap();
        assert_eq!(
            price_summary(image_pricing(&entry, at)).as_deref(),
            Some(summary)
        );
    }
}
