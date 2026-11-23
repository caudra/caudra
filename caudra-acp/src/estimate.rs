//! `_caudra/tokens/estimate`: what each of a list of prompt parts would add
//! to a session's context, read as a prompt reads it: a quote under its
//! `--- uri ---` line, an image by its pixels, a PDF by its pages. Every count
//! is an estimate, o200k scaled by what the session model's provider billed.

use agent_client_protocol_schema::v1::{ContentBlock, EmbeddedResourceResource, SessionId};
use caudra_agent::Message;
use caudra_agent::agent::estimate_content_tokens;
use caudra_providers::{TokenScale, calibration};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch::ext_response;
use crate::errors::{invalid_target, parse_params};
use crate::outbound::Caller;
use crate::server::Server;
use crate::session::extract_prompt_content;

pub(crate) const TOKENS_ESTIMATE: &str = "_caudra/tokens/estimate";
pub(crate) const TOKENS_ESTIMATE_FEATURE: &str = "tokens/estimate";
const MAX_ITEMS: usize = 64;
/// Text and base64 across one request's items. The tokenizer counts about
/// 10 MB a second, so this keeps one answer under a second.
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MIB: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EstimateRequest {
    session_id: SessionId,
    /// Each item is the blocks one part of a prompt sends, such as an
    /// attachment and the marks drawn on it.
    items: Vec<Vec<ContentBlock>>,
}

#[derive(Serialize)]
struct Estimate {
    /// Each item's tokens, `None` for one the agent reads elsewhere, such as
    /// a file link, or could not read.
    tokens: Vec<Option<u32>>,
    /// The sum of the items with a count.
    total: u32,
}

fn too_many_items() -> String {
    format!("Estimate at most {MAX_ITEMS} items at once")
}

fn too_large() -> String {
    format!("Estimate at most {} MiB at once", MAX_BYTES / MIB)
}

fn checked(request: EstimateRequest) -> Result<EstimateRequest, String> {
    if request.items.len() > MAX_ITEMS {
        return Err(too_many_items());
    }
    let bytes: usize = request.items.iter().flatten().map(payload_bytes).sum();
    if bytes > MAX_BYTES {
        return Err(too_large());
    }
    Ok(request)
}

fn payload_bytes(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text(text) => text.text.len(),
        ContentBlock::Image(image) => image.data.len(),
        ContentBlock::Resource(resource) => match &resource.resource {
            EmbeddedResourceResource::TextResourceContents(text) => text.text.len(),
            EmbeddedResourceResource::BlobResourceContents(blob) => blob.blob.len(),
            _ => 0,
        },
        _ => 0,
    }
}

fn estimate(items: &[Vec<ContentBlock>], scale: TokenScale) -> Estimate {
    let tokens: Vec<Option<u32>> = items
        .iter()
        .map(|blocks| item_tokens(blocks).map(|tokens| scale.apply(tokens)))
        .collect();
    let total = tokens
        .iter()
        .flatten()
        .fold(0, |total: u32, tokens| total.saturating_add(*tokens));
    Estimate { tokens, total }
}

/// What `blocks` add to a prompt, without the framing the prompt pays once.
/// A file link sends only its path, and the agent reads the file itself.
fn item_tokens(blocks: &[ContentBlock]) -> Option<u32> {
    if blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ResourceLink(_)))
    {
        return None;
    }
    let content = extract_prompt_content(blocks, None).ok()?;
    let mut message = Message::user_with_images(content.text, content.images);
    message.documents = content.documents;
    Some(estimate_content_tokens(&message))
}

impl Server {
    pub(crate) fn estimate_tokens(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<EstimateRequest>(raw)
            .and_then(|request| checked(request).map_err(|refusal| invalid_target(&refusal)))
        {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let scale = calibration::scale(&state.model);
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result =
                smol::unblock(move || ext_response(&estimate(&request.items, scale))).await;
            outbound.reply(caller, result);
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::{
        BlobResourceContents, EmbeddedResource, ImageContent, ResourceLink, TextContent,
        TextResourceContents,
    };
    use caudra_providers::DOCUMENT_TOKENS_PER_PAGE;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::test_support::{PROMPT_ID, TestServer};

    const QUOTE: &str = "The agent reads this quote under its heading.";
    const QUOTE_URI: &str = "context:Reply";
    const FILE_URI: &str = "file:///project/src/main.rs";
    const PNG: &str = "image/png";
    const PDF: &str = "application/pdf";
    const OCTET_STREAM: &str = "application/octet-stream";
    /// `%PDF-1.4\n`: a header and nothing else, which counts as one page.
    const ONE_PAGE_PDF: &str = "JVBERi0xLjQK";
    const NOT_BASE64: &str = "not base64 at all!!";

    fn text(text: &str) -> ContentBlock {
        ContentBlock::Text(TextContent::new(text))
    }

    fn quote() -> ContentBlock {
        ContentBlock::Resource(EmbeddedResource::new(
            EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
                QUOTE, QUOTE_URI,
            )),
        ))
    }

    fn blob(mime: &str, data: &str) -> ContentBlock {
        ContentBlock::Resource(EmbeddedResource::new(
            EmbeddedResourceResource::BlobResourceContents(
                BlobResourceContents::new(data, FILE_URI).mime_type(mime.to_owned()),
            ),
        ))
    }

    fn link() -> ContentBlock {
        ContentBlock::ResourceLink(ResourceLink::new(FILE_URI, FILE_URI))
    }

    fn image() -> ContentBlock {
        ContentBlock::Image(ImageContent::new(NOT_BASE64, PNG))
    }

    fn tokens(blocks: Vec<ContentBlock>) -> Option<u32> {
        estimate(&[blocks], TokenScale::UNIT).tokens[0]
    }

    #[test_case(vec![link()] ; "a_file_link_the_agent_reads_itself")]
    #[test_case(vec![quote(), link()] ; "an_item_holding_a_file_link")]
    #[test_case(vec![blob(OCTET_STREAM, ONE_PAGE_PDF)] ; "a_blob_no_prompt_reads")]
    #[test_case(vec![blob(PDF, NOT_BASE64)] ; "a_pdf_that_does_not_decode")]
    fn an_item_the_prompt_does_not_carry_has_no_count(blocks: Vec<ContentBlock>) {
        assert_eq!(tokens(blocks), None);
    }

    #[test]
    fn a_quote_counts_the_heading_the_agent_reads_it_under() {
        let bare = tokens(vec![text(QUOTE)]).unwrap();
        let headed = tokens(vec![quote()]).unwrap();

        assert!(headed > bare, "{headed} should exceed {bare}");
    }

    #[test]
    fn a_pdf_is_priced_per_page() {
        let pages = u32::try_from(DOCUMENT_TOKENS_PER_PAGE).unwrap();

        assert_eq!(tokens(vec![blob(PDF, ONE_PAGE_PDF)]), Some(pages));
    }

    #[test]
    fn an_image_it_cannot_measure_still_costs_tokens() {
        assert!(tokens(vec![image()]).is_some_and(|tokens| tokens > 0));
    }

    #[test]
    fn the_total_sums_the_counted_items_in_the_model_scale() {
        let items = [vec![text(QUOTE)], vec![link()], vec![quote()]];
        let unit = estimate(&items, TokenScale::UNIT);

        let doubled = estimate(&items, TokenScale::new(2.0));

        let counted: Vec<u32> = unit.tokens.iter().flatten().copied().collect();
        assert_eq!(unit.total, counted.iter().sum::<u32>());
        assert_eq!(unit.tokens[1], None);
        assert_eq!(doubled.total, unit.total * 2);
    }

    fn request(params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": TOKENS_ESTIMATE, "params": params})
    }

    #[test]
    fn a_session_answers_with_each_item_and_the_total() {
        let mut test = TestServer::with_session();
        let items = vec![vec![quote()], vec![link()]];
        let expected = serde_json::to_value(estimate(&items, TokenScale::UNIT)).unwrap();

        test.server
            .handle_message(request(json!({"sessionId": test.sid, "items": items})));

        assert_eq!(test.awaited_message()["result"], expected);
    }

    #[test_case(vec![vec![]; MAX_ITEMS + 1], too_many_items() ; "too_many_items")]
    #[test_case(vec![vec![text(&"a".repeat(MAX_BYTES + 1))]], too_large() ; "too_much_text")]
    fn a_request_past_the_bounds_is_refused(items: Vec<Vec<ContentBlock>>, refusal: String) {
        let mut test = TestServer::with_session();

        test.server
            .handle_message(request(json!({"sessionId": test.sid, "items": items})));

        assert_eq!(test.next_message()["error"]["message"], json!(refusal));
    }
}
