//! Image generation across backends. Each wire family has an adapter that
//! maps one [`ImageRequest`] onto its API and reports what the call used,
//! so the caller can price and book it.

mod backend;
mod bfl;
mod fal;
mod gemini;
mod http;
mod openai;
mod openrouter;
pub mod pricing;
mod responses;
mod size;

use std::sync::atomic::AtomicBool;

use caudra_config::images::ImageWire;

pub use backend::{
    BackendStatus, DiscoveredImages, ImageBackend, ImageChoice, ImageSelection, NO_IMAGE_BACKEND,
    SelectionSource, backend_status, choices, discover, images_available, resolve_backend, select,
};
pub use caudra_models::{ImageModel, ImagePricing};
pub use pricing::{
    ImageCost, image_cost, image_entry, image_pricing, list_price_backend, price_summary,
};
pub use responses::chat_cost;
pub use size::{ImageSize, SizeTier};

use crate::AgentError;
use crate::model::{Billing, TokenUsage};
use crate::types::{ImageMediaType, ImageSource};

/// One image to generate, in backend-neutral terms. Adapters map what their
/// API accepts and report what they could not honour as warnings.
#[derive(Debug, Clone, Copy)]
pub struct ImageRequest<'a> {
    pub prompt: &'a str,
    pub model: &'a str,
    pub quality: Option<&'a str>,
    pub size: ImageSize,
    pub references: &'a [ImageSource],
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedImage {
    pub bytes: Vec<u8>,
    pub media_type: ImageMediaType,
    /// The model id that answered, which may be a dated snapshot of the one
    /// requested.
    pub model: String,
    pub usage: ImageUsage,
    /// Parts of the request the backend could not honour.
    pub warnings: Vec<String>,
}

/// What one call used, as far as its backend reports it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImageUsage {
    pub images: u32,
    pub output_pixels: u64,
    pub input_images: u32,
    pub input_pixels: u64,
    pub text_input_tokens: u32,
    pub image_input_tokens: u32,
    pub output_tokens: u32,
    /// The charge in US dollars, when the backend states it.
    pub reported_cost: Option<f64>,
    /// The units the backend billed, in its model's price unit, when it
    /// states them.
    pub billable_units: Option<f64>,
    /// What the chat model used that ran the request, on a backend with one.
    pub chat: TokenUsage,
}

/// A backend with its credential resolved, ready to send.
#[derive(Debug, Clone)]
pub struct ImageEndpoint {
    pub backend: String,
    pub wire: ImageWire,
    pub base_url: String,
    pub headers: Vec<(String, String)>,
    pub billing: Billing,
    /// The provider account the call signs with, for the usage ledger.
    pub provider_account: String,
}

/// Generates one image on `endpoint`. `accepted` turns true once the backend
/// has taken the job and will bill it, so a caller whose call then fails or
/// is cancelled can still book what it cost.
pub async fn generate(
    endpoint: &ImageEndpoint,
    request: &ImageRequest<'_>,
    accepted: &AtomicBool,
) -> Result<GeneratedImage, AgentError> {
    match endpoint.wire {
        ImageWire::Responses => responses::generate(endpoint, request, accepted).await,
        ImageWire::Openai => openai::generate(endpoint, request, accepted).await,
        ImageWire::Openrouter => openrouter::generate(endpoint, request, accepted).await,
        ImageWire::Gemini => gemini::generate(endpoint, request, accepted).await,
        ImageWire::Bfl => bfl::generate(endpoint, request, accepted).await,
        ImageWire::Fal => fal::generate(endpoint, request, accepted).await,
    }
}

/// The media type `bytes` start with, for backends that return a URL or
/// leave the format to the model.
pub fn sniff_media_type(bytes: &[u8]) -> Option<ImageMediaType> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const JPEG: &[u8] = b"\xff\xd8\xff";
    const GIF: &[u8] = b"GIF8";
    const RIFF: &[u8] = b"RIFF";
    const WEBP: &[u8] = b"WEBP";
    const WEBP_TAG_OFFSET: usize = 8;
    if bytes.starts_with(PNG) {
        Some(ImageMediaType::Png)
    } else if bytes.starts_with(JPEG) {
        Some(ImageMediaType::Jpeg)
    } else if bytes.starts_with(GIF) {
        Some(ImageMediaType::Gif)
    } else if bytes.starts_with(RIFF)
        && bytes.get(WEBP_TAG_OFFSET..WEBP_TAG_OFFSET + WEBP.len()) == Some(WEBP)
    {
        Some(ImageMediaType::Webp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::sniff_media_type;
    use crate::types::ImageMediaType;

    #[test_case(b"\x89PNG\r\n\x1a\nrest", Some(ImageMediaType::Png); "png")]
    #[test_case(b"\xff\xd8\xff\xe0", Some(ImageMediaType::Jpeg); "jpeg")]
    #[test_case(b"GIF89a", Some(ImageMediaType::Gif); "gif")]
    #[test_case(b"RIFF\0\0\0\0WEBPVP8 ", Some(ImageMediaType::Webp); "webp")]
    #[test_case(b"RIFF\0\0\0\0WAVEfmt ", None; "riff_audio")]
    #[test_case(b"<html>", None; "html_error_page")]
    fn media_types_are_sniffed_from_magic_bytes(bytes: &[u8], expected: Option<ImageMediaType>) {
        assert_eq!(sniff_media_type(bytes), expected);
    }
}
