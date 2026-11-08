//! Turns `@path` mentions into hidden context ahead of the user's turn.
//!
//! Each mention becomes one synthetic message carrying the file's contents, so
//! the visible transcript keeps the short `@src/main.rs:L12-L20` the user typed
//! while the model is handed what it names. Reading goes through Workcell's
//! `file_read` rather than a private reader, so truncation, binary sniffing and
//! line-number prefixes match what the model sees when it calls the tool
//! itself.
//!
//! Content is resolved once, at send time, and then lives in history like any
//! other message: a later turn sees what the file said when it was mentioned,
//! not what it says now.
//!
//! A PDF is the exception to inlining: its message carries the file as a
//! document, which the caller moves onto the prompt, so the model reads the
//! PDF itself and a rewind or fork of the prompt keeps it.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_providers::pdf::{
    MAX_PROMPT_PDF_BYTES, PDF_HEADER_WINDOW, has_pdf_header, pdf_pages_over_budget, pdfs_too_large,
};
use caudra_providers::{DocumentSource, ImageMediaType, Message};
use caudra_workspace::{ReadTextRequest, ResourceKind, ResourceSelector, TextRange, WorkspacePath};
use serde_json::json;
use url::Url;

use super::tool_dispatch::mcp_call_scope;
use crate::mcp::resources::ResourceContents;
use crate::mentions::{Mention, MentionTarget, ResourceMention};
use crate::remote_project_context::RemoteProjectContext;
use crate::tools::image_bytes;
use crate::tools::{ToolContext, ToolRegistry};

const READ_TOOL: &str = "file_read";
const PDF_EXTENSION: &str = "pdf";
const PDF_ATTACHED: &str = "[a PDF, attached to the user's message]";
const RESOURCE_CLOSE: &str = "</resource>";
const RESOURCE_TRUNCATED: &str = "\n[resource truncated: this turn's mention budget ran out]";
const NO_MCP_ERROR: &str = "not inlined: MCP is not running in this session";
/// Total inlined bytes one turn may spend across every kind of attachment. One
/// ceiling rather than one per kind, so a prompt that mixes files and commits
/// cannot quietly spend twice what either alone is allowed.
pub const MAX_TOTAL_BYTES: usize = 96 * 1024;
pub(crate) const BUDGET_ERROR: &str = "not inlined: this turn's mention budget was already spent";
const UNAVAILABLE_ERROR: &str = "not inlined: the file_read tool is not registered";
const NO_VISION_ERROR: &str = "not inlined: this model cannot read images";

/// What a mention needs to resolve. The two contexts differ only in their file
/// tracker, which is the whole point: Workcell records every successful
/// `file_read` against the tracker it is handed, without regard for `offset`,
/// so a slice must be given one whose records are thrown away.
pub struct Resolution<'a> {
    pub root: &'a Path,
    pub registry: &'a ToolRegistry,
    /// Records the read, letting a later `file_edit` proceed.
    pub whole_file: &'a ToolContext,
    /// Discards the read: seeing 20 lines is not grounds for editing the file.
    pub slice: &'a ToolContext,
    pub vision: bool,
    pub remote_context: Option<&'a Arc<RemoteProjectContext>>,
}

pub async fn build(
    mentions: &[Mention],
    resolution: Resolution<'_>,
    budget: &mut usize,
) -> Vec<Message> {
    build_beside(mentions, resolution, budget, &[]).await
}

/// [`build`] for a prompt that already carries `documents`: a PDF mention
/// attaches a file only once, and only while the prompt's PDFs, `documents`
/// among them, stay within what one prompt may send.
pub(crate) async fn build_beside(
    mentions: &[Mention],
    resolution: Resolution<'_>,
    budget: &mut usize,
    documents: &[DocumentSource],
) -> Vec<Message> {
    let mut pdfs = PromptPdfs::carried(documents);
    let mut seen: Vec<&Mention> = Vec::with_capacity(mentions.len());
    let mut messages = Vec::new();
    for mention in mentions {
        if seen
            .iter()
            .any(|other| other.target == mention.target && other.lines == mention.lines)
        {
            continue;
        }
        seen.push(mention);
        match pdf(mention, &resolution, &mut pdfs).await {
            PdfMention::Attached(message) => messages.push(*message),
            PdfMention::Repeated => {}
            PdfMention::NotPdf => messages.push(resolve(mention, &resolution, budget).await),
        }
    }
    messages
}

/// What a prompt's PDFs have spent of its allowance, and which files they
/// are.
struct PromptPdfs {
    urls: Vec<String>,
    bytes: usize,
    pages: usize,
}

impl PromptPdfs {
    fn carried(documents: &[DocumentSource]) -> Self {
        Self {
            urls: documents
                .iter()
                .map(|document| document.url.clone())
                .collect(),
            bytes: documents.iter().map(decoded_size).sum(),
            pages: documents.iter().map(|document| document.page_count).sum(),
        }
    }
}

fn decoded_size(document: &DocumentSource) -> usize {
    match (&document.stored, &document.data) {
        (Some(stored), _) => usize::try_from(stored.bytes).unwrap_or(usize::MAX),
        (None, Some(data)) => base64::decoded_len_estimate(data.len()),
        (None, None) => 0,
    }
}

enum PdfMention {
    /// Reads as any other file: not a local PDF, or not one `file_read`
    /// would open.
    NotPdf,
    /// Names a PDF the prompt already carries.
    Repeated,
    /// The PDF on the message, or a note saying why it is not.
    Attached(Box<Message>),
}

/// A local PDF, attached whole whatever lines the mention names, since a
/// page is not a line. The path resolves through `file_read`'s own
/// preparation, as the text read does, and the read is recorded against the
/// same tracker a whole-file read is.
async fn pdf(mention: &Mention, resolution: &Resolution<'_>, pdfs: &mut PromptPdfs) -> PdfMention {
    let Some(path) = mention.local_path().filter(|path| is_pdf_name(path)) else {
        return PdfMention::NotPdf;
    };
    let context = resolution.whole_file;
    let Some(target) = read_target(path, resolution.registry, context).await else {
        return PdfMention::NotPdf;
    };
    let url = Url::from_file_path(&target)
        .map_or_else(|()| target.to_string_lossy().into_owned(), String::from);
    if pdfs.urls.contains(&url) {
        return PdfMention::Repeated;
    }
    let whole = Mention {
        lines: None,
        ..mention.clone()
    };
    let left = MAX_PROMPT_PDF_BYTES.saturating_sub(pdfs.bytes);
    let source = target.clone();
    let bytes = match smol::unblock(move || read_pdf(&source, left)).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return PdfMention::NotPdf,
        Err(error) => return PdfMention::Attached(Box::new(note(&whole, &error))),
    };
    let Ok(document) = DocumentSource::attached_bytes(&url, &bytes) else {
        return PdfMention::NotPdf;
    };
    let pages = pdfs.pages + document.page_count;
    if let Some(refusal) = pdf_pages_over_budget(pages, &context.model) {
        return PdfMention::Attached(Box::new(note(&whole, &refusal)));
    }
    context.file_tracker.record_read(&target);
    pdfs.urls.push(url);
    pdfs.bytes += bytes.len();
    pdfs.pages = pages;
    PdfMention::Attached(Box::new(Message {
        documents: vec![document],
        ..Message::mention(format!("{}\n{PDF_ATTACHED}\n</file>", open_tag(&whole)))
    }))
}

/// Where `file_read` would read `path`, as its preparation resolves it.
async fn read_target(
    path: &Path,
    registry: &ToolRegistry,
    context: &ToolContext,
) -> Option<PathBuf> {
    let invocation = registry
        .get(READ_TOOL)?
        .try_parse(&json!({ "filePath": path.to_string_lossy() }))?;
    let prepared = invocation.preflight(context).await;
    let target = invocation.read_targets(context).into_iter().next();
    invocation.abandon(context).await;
    prepared.ok().and(target)
}

/// The file at `path` when it is a PDF of at most `max_bytes`, `None` when
/// it is no PDF, or the note the mention gets instead.
fn read_pdf(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let unread = |error: io::Error| format!("not inlined: {error}");
    let mut file = File::open(path).map_err(unread)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(PDF_HEADER_WINDOW as u64)
        .read_to_end(&mut bytes)
        .map_err(unread)?;
    if !has_pdf_header(&bytes) {
        return Ok(None);
    }
    let rest = (max_bytes as u64 + 1).saturating_sub(bytes.len() as u64);
    file.take(rest).read_to_end(&mut bytes).map_err(unread)?;
    if bytes.len() > max_bytes {
        return Err(pdfs_too_large());
    }
    Ok(Some(bytes))
}

fn is_pdf_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(PDF_EXTENSION))
}

async fn resolve(mention: &Mention, resolution: &Resolution<'_>, budget: &mut usize) -> Message {
    match &mention.target {
        MentionTarget::Remote(_) => return resolve_remote(mention, resolution, budget).await,
        MentionTarget::Resource(resource) => {
            return resolve_resource(mention, resource, resolution, budget).await;
        }
        MentionTarget::Local(_) => {}
    }
    let Some(path) = mention.local_path() else {
        return note(mention, "not inlined: invalid client-local attachment");
    };
    if is_image(path) {
        return image(mention, resolution.root, resolution.vision);
    }
    if *budget == 0 {
        return note(mention, BUDGET_ERROR);
    }
    let Some(tool) = resolution.registry.get(READ_TOOL) else {
        return note(mention, UNAVAILABLE_ERROR);
    };
    let mut input = json!({ "filePath": path.to_string_lossy() });
    if let Some(lines) = &mention.lines {
        input["offset"] = json!(lines.start());
        input["limit"] = json!(lines.end() - lines.start() + 1);
    }
    let Some(invocation) = tool.try_parse(&input) else {
        return note(mention, "not inlined: the path could not be read");
    };
    let context = match mention.is_whole_file() {
        true => resolution.whole_file,
        false => resolution.slice,
    };
    let result = invocation.execute(context).await;
    if result.is_error {
        return note(mention, &result.output.err().unwrap_or_default());
    }
    // A read renders its own body now, so the model output is set only when a
    // remote hands one over. Either way the mention inlines what the model
    // would have read had it made the call itself.
    let Ok(output) = result.output else {
        return note(mention, "not inlined: the read returned nothing");
    };
    let body = result.model_output.unwrap_or_else(|| output.as_text());
    *budget = budget.saturating_sub(body.len());
    Message::mention(format!("{}\n{body}\n</file>", open_tag(mention)))
}

async fn resolve_remote(
    mention: &Mention,
    resolution: &Resolution<'_>,
    budget: &mut usize,
) -> Message {
    let Some(path) = mention.remote_path() else {
        return note(mention, "not inlined: invalid remote path");
    };
    if is_image_name(path.as_str()) {
        return remote_image(mention, resolution, path).await;
    }
    if *budget == 0 {
        return note(mention, BUDGET_ERROR);
    }
    let Some(session) = resolution.whole_file.workspace_session.as_ref() else {
        return note(mention, "not inlined: the remote workspace is unavailable");
    };
    let Some(service) = session.workspace().services().read.as_ref() else {
        return note(mention, "not inlined: remote reads are unavailable");
    };
    let resource = match service
        .resolve(session.binding(), session.cursor(), path)
        .await
    {
        Ok(resource) => resource,
        Err(_) => {
            return note(
                mention,
                "not inlined: the remote path could not be resolved",
            );
        }
    };
    if resource.kind != ResourceKind::File || resource.path.as_ref() != Some(path) {
        return note(mention, "not inlined: the remote path is not a file");
    }
    let resource_id = resource.scope.resource_id().clone();
    let stat = match service
        .stat(
            session.binding(),
            session.cursor(),
            &ResourceSelector::Id(resource_id.clone()),
        )
        .await
    {
        Ok(stat) => stat,
        Err(_) => {
            return note(
                mention,
                "not inlined: the remote file could not be inspected",
            );
        }
    };
    if stat.kind != ResourceKind::File
        || stat.path.as_ref() != Some(path)
        || stat.scope.resource_id() != &resource_id
        || stat.revision != resource.revision
    {
        return note(
            mention,
            "not inlined: the remote file changed before it was read",
        );
    }
    let range = mention.lines.as_ref().and_then(|lines| {
        Some(TextRange {
            start_line: u32::try_from(*lines.start()).ok()?,
            end_line: Some(u32::try_from(*lines.end()).ok()?),
        })
    });
    let max_bytes = u32::try_from((*budget).min(MAX_TOTAL_BYTES)).unwrap_or(MAX_TOTAL_BYTES as u32);
    let content = match service
        .read_text(
            session.binding(),
            session.cursor(),
            &ReadTextRequest {
                resource: ResourceSelector::Id(resource_id.clone()),
                range,
                byte_offset: 0,
                max_bytes,
            },
        )
        .await
    {
        Ok(content) => content,
        Err(_) => return note(mention, "not inlined: the remote file could not be read"),
    };
    if content.path != *path
        || content.resource_id != resource_id
        || stat.revision.as_ref() != Some(&content.revision)
        || content.text.len() > max_bytes as usize
    {
        return note(
            mention,
            "not inlined: the remote read did not match the requested file",
        );
    }
    *budget = budget.saturating_sub(content.text.len());
    let nested = resolution
        .remote_context
        .into_iter()
        .flat_map(|context| {
            crate::agent::find_remote_nested_instructions(
                context,
                path,
                &resolution.whole_file.loaded_instructions,
            )
        })
        .map(|(source, content)| {
            format!(
                "<instructions scope=\"project\" path=\"{source}\">\n{content}\n</instructions>\n"
            )
        })
        .collect::<String>();
    let truncation = if content.truncated {
        "\n[remote read truncated]"
    } else {
        ""
    };
    Message::mention(format!(
        "{nested}{}\n{}{truncation}\n</file>",
        open_tag(mention),
        content.text
    ))
}

/// Reads the resource through the session's MCP, so a server that asks the
/// user something first is answered the way a tool call's would be.
async fn resolve_resource(
    mention: &Mention,
    resource: &ResourceMention,
    resolution: &Resolution<'_>,
    budget: &mut usize,
) -> Message {
    if *budget == 0 {
        return note(mention, BUDGET_ERROR);
    }
    let context = resolution.whole_file;
    let Some(mcp) = context.mcp.as_ref() else {
        return note(mention, NO_MCP_ERROR);
    };
    match mcp
        .read_resource(&resource.server, &resource.uri, &mcp_call_scope(context))
        .await
    {
        Ok(contents) => attach_resource(mention, &contents, resolution.vision, budget),
        Err(error) => note(mention, &format!("not inlined: {error}")),
    }
}

/// Text inline, cut to what is left of the budget. An image becomes an image
/// block when the model can see one, outside the budget as file images are.
/// Any other blob is named by its type and size.
fn attach_resource(
    mention: &Mention,
    contents: &[ResourceContents],
    vision: bool,
    budget: &mut usize,
) -> Message {
    let mut body = Vec::with_capacity(contents.len());
    let mut images = Vec::new();
    for content in contents {
        if let Some(text) = &content.text {
            let kept = text.floor_char_boundary(*budget);
            *budget -= kept;
            body.push(match kept < text.len() {
                true => format!("{}{RESOURCE_TRUNCATED}", &text[..kept]),
                false => text.clone(),
            });
            continue;
        }
        let Some(label) = content.blob_label() else {
            continue;
        };
        if !content.is_image() {
            body.push(label);
        } else if !vision {
            body.push(format!("{label} {NO_VISION_ERROR}"));
        } else {
            match content.image() {
                Ok(source) => {
                    images.push(source);
                    body.push(label);
                }
                Err(error) => body.push(format!("{label} not inlined: {error}")),
            }
        }
    }
    let text = format!(
        "{}\n{}\n{RESOURCE_CLOSE}",
        open_tag(mention),
        body.join("\n")
    );
    match images.is_empty() {
        true => Message::mention(text),
        false => Message::user_display_with_images(text, String::new(), images),
    }
}

async fn remote_image(
    mention: &Mention,
    resolution: &Resolution<'_>,
    path: &WorkspacePath,
) -> Message {
    if !resolution.vision {
        return note(mention, NO_VISION_ERROR);
    }
    let Some(session) = resolution.whole_file.workspace_session.as_ref() else {
        return note(mention, "not inlined: the remote workspace is unavailable");
    };
    let prepared = match image_bytes::resolve_remote(session, path).await {
        Ok(resource) => image_bytes::read_remote(session, &resource).await,
        Err(error) => Err(error),
    };
    match prepared {
        Ok(prepared) => Message::user_display_with_images(
            format!("{}\n</file>", open_tag(mention)),
            String::new(),
            vec![prepared.source],
        ),
        Err(error) => note(mention, &error.message),
    }
}

/// An image is handed over as a real image block when the model can see one.
/// The read budget does not apply: images are billed by the provider as tiles,
/// not by the byte, and `prepare` already shrinks them to fit.
fn image(mention: &Mention, root: &Path, vision: bool) -> Message {
    if !vision {
        return note(mention, NO_VISION_ERROR);
    }
    let Some(local_path) = mention.local_path() else {
        return note(mention, "not inlined: invalid client-local image path");
    };
    let path = root.join(local_path);
    match image_bytes::prepare(&path.to_string_lossy()) {
        Ok(prepared) => Message::user_display_with_images(
            format!("{}\n</file>", open_tag(mention)),
            String::new(),
            vec![prepared.source],
        ),
        Err(error) => note(mention, &error.message),
    }
}

fn open_tag(mention: &Mention) -> String {
    if let Some(resource) = mention.resource_target() {
        return format!(
            "<resource server=\"{}\" uri=\"{}\">",
            resource.server, resource.uri
        );
    }
    let path = mention.display_path();
    match &mention.lines {
        Some(lines) => format!(
            "<file path=\"{path}\" lines=\"{}-{}\">",
            lines.start(),
            lines.end()
        ),
        None => format!("<file path=\"{path}\">"),
    }
}

/// A mention that produced no content still reaches the model, so it can tell
/// "the file was empty" from "the file was never read".
fn note(mention: &Mention, error: &str) -> Message {
    let open = open_tag(mention);
    let open = open.trim_end_matches('>');
    Message::mention(format!("{open} error=\"{}\" />", error.replace('"', "'")))
}

fn is_image(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    ImageMediaType::ALL
        .into_iter()
        .any(|media| media.mime().trim_start_matches("image/") == extension)
        || extension == "jpg"
}

fn is_image_name(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            let extension = extension.to_ascii_lowercase();
            ImageMediaType::ALL
                .into_iter()
                .any(|media| media.mime().trim_start_matches("image/") == extension)
                || extension == "jpg"
        })
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::borrow::Cow;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::READ_TOOL;
    use crate::ToolOutput;
    use crate::tools::test_support::NamedMock;
    use crate::tools::{
        DescriptionContext, ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolContext,
        ToolExecResult, ToolInvocation, ToolRegistry,
    };

    const PATH_FIELD: &str = "filePath";
    const NOT_TEXT: &str = "the file is not text";
    const PDF_HEADER: &str = "%PDF-1.7\n";
    const PAGE_OBJECT: &str = "<< /Type /Page >>\n";

    /// A PDF that declares `pages` page objects.
    pub fn pdf_bytes(pages: usize) -> Vec<u8> {
        format!("{PDF_HEADER}{}", PAGE_OBJECT.repeat(pages)).into_bytes()
    }

    /// A `file_read` that reads the files under its root as text.
    struct TextRead(PathBuf);

    struct TextReadCall(PathBuf);

    impl Tool for TextRead {
        fn name(&self) -> &str {
            READ_TOOL
        }
        fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
            READ_TOOL.into()
        }
        fn schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            let path = input[PATH_FIELD].as_str().unwrap_or_default();
            Ok(Box::new(TextReadCall(self.0.join(path))))
        }
    }

    impl ToolInvocation for TextReadCall {
        fn start_header(&self, _root: &Path) -> HeaderFuture {
            HeaderFuture::Ready(HeaderResult::plain(READ_TOOL.into()))
        }
        fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
            vec![self.0.clone()]
        }
        fn execute<'a>(self: Box<Self>, _ctx: &'a ToolContext) -> ExecFuture<'a> {
            Box::pin(async move {
                ToolExecResult::from(
                    fs::read_to_string(&self.0)
                        .map(|text| ToolOutput::Plain(text.into()))
                        .map_err(|_| NOT_TEXT.to_owned()),
                )
            })
        }
    }

    /// Gives `registry` a `file_read` of the files under `root`.
    pub fn register_text_read(registry: &ToolRegistry, root: &Path) {
        registry
            .register(Arc::new(TextRead(root.to_path_buf())), NamedMock::source())
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentMode;
    use crate::mcp::resources::ResourceLists;
    use crate::mcp::{McpSession, resource_stub_session};
    use crate::tools::image_bytes::test_support::png;
    use crate::tools::test_support::stub_ctx;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use caudra_providers::model::Model;
    use caudra_providers::{ContentBlock, DOCUMENT_UNREADABLE_PREFIX, adapt_attachments_for_model};
    use caudra_storage::media::{MediaHash, StoredMedia};
    use std::fs;
    use std::ops::RangeInclusive;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};
    use tempfile::TempDir;
    use test_case::test_case;
    use test_support::{pdf_bytes, register_text_read};

    const SERVER: &str = "stub";
    const GUIDE_URI: &str = "mem://guide";
    const GUIDE_TEXT: &str = "how to begin";
    const GUIDE_TAG: &str = "<resource server=\"stub\" uri=\"mem://guide\">";
    const PNG_MIME: &str = "image/png";
    const PDF_MIME: &str = "application/pdf";
    const PDF_LABEL: &str = "[blob: application/pdf, 4 bytes]";
    const CUT_AT: usize = 3;
    const PDF_FILE: &str = "spec.pdf";
    const PDF_PAGES: usize = 3;
    const NOT_A_PDF: &str = "notes on the spec";
    const MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const CONTEXT_WINDOW: u32 = 200_000;
    const CARRIED_URL: &str = "attachment:carried.pdf";
    const LATER: Duration = Duration::from_secs(10);
    const EXPECT_READ_RECORDED: &str = "an attached PDF counts as a whole-file read";

    /// Whether a resolved message carries an image the provider will be sent.
    fn has_image(message: &Message) -> bool {
        message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Image { .. }))
    }

    const WHOLE: &str = "src/main.rs";

    fn text_of(message: &Message) -> String {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test_case(None, "<file path=\"src/main.rs\">" ; "whole_file")]
    #[test_case(Some(12..=20), "<file path=\"src/main.rs\" lines=\"12-20\">" ; "line_range")]
    fn open_tag_names_the_slice(lines: Option<std::ops::RangeInclusive<usize>>, expected: &str) {
        assert_eq!(open_tag(&Mention::new(WHOLE, lines)), expected);
    }

    #[test]
    fn a_note_is_self_closing_and_quotes_safely() {
        let message = note(&Mention::new(WHOLE, None), "he said \"no\"");
        assert_eq!(
            text_of(&message),
            "<file path=\"src/main.rs\" error=\"he said 'no'\" />"
        );
        assert_eq!(message.display_text.as_deref(), Some(""));
    }

    #[test_case("a.png", true ; "png")]
    #[test_case("a.JPG", true ; "uppercase_jpg")]
    #[test_case("a.jpeg", true ; "jpeg")]
    #[test_case("a.webp", true ; "webp")]
    #[test_case("a.rs", false ; "source_file")]
    #[test_case("a", false ; "no_extension")]
    fn image_detection_follows_the_extension(path: &str, expected: bool) {
        assert_eq!(is_image(&PathBuf::from(path)), expected);
    }

    #[test]
    fn a_model_without_vision_is_told_why_an_image_is_missing() {
        let message = image(&Mention::new("shot.png", None), Path::new("."), false);
        assert!(text_of(&message).contains(NO_VISION_ERROR));
        assert!(!has_image(&message));
    }

    fn guide() -> Mention {
        Mention::resource(SERVER, GUIDE_URI)
    }

    fn text_contents() -> ResourceContents {
        ResourceContents {
            uri: GUIDE_URI.into(),
            text: Some(GUIDE_TEXT.into()),
            ..Default::default()
        }
    }

    fn blob_contents(mime_type: &str, bytes: &[u8]) -> ResourceContents {
        ResourceContents {
            uri: GUIDE_URI.into(),
            mime_type: Some(mime_type.into()),
            blob: Some(BASE64.encode(bytes)),
            ..Default::default()
        }
    }

    #[test]
    fn a_resource_text_is_inlined_under_its_tag() {
        let mut budget = MAX_TOTAL_BYTES;
        let message = attach_resource(&guide(), &[text_contents()], false, &mut budget);
        assert_eq!(
            text_of(&message),
            format!("{GUIDE_TAG}\n{GUIDE_TEXT}\n{RESOURCE_CLOSE}")
        );
        assert_eq!(budget, MAX_TOTAL_BYTES - GUIDE_TEXT.len());
    }

    #[test]
    fn a_resource_text_is_cut_where_the_budget_runs_out() {
        let mut budget = CUT_AT;
        let message = attach_resource(&guide(), &[text_contents()], false, &mut budget);
        assert!(
            text_of(&message).contains(&format!("{}{RESOURCE_TRUNCATED}", &GUIDE_TEXT[..CUT_AT])),
            "{}",
            text_of(&message)
        );
        assert_eq!(budget, 0);
    }

    #[test_case(true ; "vision")]
    #[test_case(false ; "no_vision")]
    fn an_image_resource_is_an_image_block_only_for_a_vision_model(vision: bool) {
        let mut budget = MAX_TOTAL_BYTES;
        let message = attach_resource(
            &guide(),
            &[blob_contents(PNG_MIME, &png(4, 3))],
            vision,
            &mut budget,
        );
        assert_eq!(has_image(&message), vision);
        assert_eq!(text_of(&message).contains(NO_VISION_ERROR), !vision);
        assert_eq!(budget, MAX_TOTAL_BYTES);
    }

    #[test]
    fn another_blob_is_named_by_its_type_and_size() {
        let mut budget = MAX_TOTAL_BYTES;
        let message = attach_resource(
            &guide(),
            &[blob_contents(PDF_MIME, b"%PDF")],
            true,
            &mut budget,
        );
        assert!(
            text_of(&message).contains(PDF_LABEL),
            "{}",
            text_of(&message)
        );
        assert!(!has_image(&message));
    }

    fn resolve_guide(mcp: Option<McpSession>, mut budget: usize) -> String {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.mcp = mcp;
        let messages = smol::block_on(build(
            &[guide()],
            Resolution {
                root: Path::new("."),
                registry: &ctx.registry,
                whole_file: &ctx,
                slice: &ctx,
                vision: false,
                remote_context: None,
            },
            &mut budget,
        ));
        text_of(&messages[0])
    }

    fn guide_server() -> McpSession {
        resource_stub_session(
            ResourceLists::default(),
            json!({"contents": [{"uri": GUIDE_URI, "text": GUIDE_TEXT}]}),
        )
    }

    #[test]
    fn a_resource_mention_is_read_from_its_server() {
        assert_eq!(
            resolve_guide(Some(guide_server()), MAX_TOTAL_BYTES),
            format!("{GUIDE_TAG}\n{GUIDE_TEXT}\n{RESOURCE_CLOSE}")
        );
    }

    #[test_case(Some(guide_server()), 0, BUDGET_ERROR ; "budget_spent")]
    #[test_case(None, MAX_TOTAL_BYTES, NO_MCP_ERROR ; "no_mcp")]
    fn an_unread_resource_mention_says_why(mcp: Option<McpSession>, budget: usize, error: &str) {
        let text = resolve_guide(mcp, budget);
        assert!(text.starts_with(GUIDE_TAG.trim_end_matches('>')), "{text}");
        assert!(text.contains(error), "{text}");
    }

    #[test]
    fn a_missing_image_degrades_to_a_note_rather_than_an_empty_block() {
        let message = image(&Mention::new("absent.png", None), Path::new("."), true);
        assert!(!has_image(&message));
        assert!(text_of(&message).starts_with("<file path=\"absent.png\" error="));
    }

    fn pdf_model(supports_pdf: bool) -> Model {
        Model {
            supports_pdf,
            context_window: CONTEXT_WINDOW,
            ..Model::from_spec(MODEL_SPEC).unwrap()
        }
    }

    /// A project holding [`PDF_FILE`] with `contents`, and a context that
    /// reads it for a model that does or does not read PDFs.
    fn project(contents: &[u8], supports_pdf: bool) -> (TempDir, ToolContext) {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join(PDF_FILE), contents).unwrap();
        let mut ctx = stub_ctx(&AgentMode::Build);
        register_text_read(&ctx.registry, root.path());
        ctx.model = Arc::new(pdf_model(supports_pdf));
        (root, ctx)
    }

    fn resolve_beside(
        ctx: &ToolContext,
        root: &Path,
        mentions: &[Mention],
        carried: &[DocumentSource],
    ) -> Vec<Message> {
        let mut budget = MAX_TOTAL_BYTES;
        smol::block_on(build_beside(
            mentions,
            Resolution {
                root,
                registry: &ctx.registry,
                whole_file: ctx,
                slice: ctx,
                vision: false,
                remote_context: None,
            },
            &mut budget,
            carried,
        ))
    }

    fn attached(messages: &[Message]) -> Vec<DocumentSource> {
        messages
            .iter()
            .flat_map(|message| message.documents.clone())
            .collect()
    }

    /// A PDF the prompt carries already, of `bytes` and `pages`.
    fn carried(bytes: usize, pages: usize) -> DocumentSource {
        DocumentSource {
            url: CARRIED_URL.into(),
            filename: None,
            page_count: pages,
            stored: Some(StoredMedia {
                sha256: MediaHash::of(&[]),
                bytes: bytes as u64,
                width: None,
                height: None,
            }),
            data: None,
        }
    }

    #[test_case(None ; "whole_file")]
    #[test_case(Some(2..=4) ; "a_line_range_still_attaches_the_whole_file")]
    fn a_pdf_mention_attaches_the_file(lines: Option<RangeInclusive<usize>>) {
        let contents = pdf_bytes(PDF_PAGES);
        let (root, ctx) = project(&contents, true);

        let messages = resolve_beside(&ctx, root.path(), &[Mention::new(PDF_FILE, lines)], &[]);

        let [message] = messages.as_slice() else {
            panic!("one message per mention: {messages:?}");
        };
        assert_eq!(
            text_of(message),
            format!("<file path=\"{PDF_FILE}\">\n{PDF_ATTACHED}\n</file>")
        );
        let [document] = message.documents.as_slice() else {
            panic!("one PDF per mention: {message:?}");
        };
        assert_eq!(document.filename.as_deref(), Some(PDF_FILE));
        assert_eq!(document.page_count, PDF_PAGES);
        assert_eq!(
            document.data.as_deref(),
            Some(BASE64.encode(&contents).as_str())
        );
        let path = root.path().join(PDF_FILE);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() + LATER)
            .unwrap();
        assert!(
            ctx.file_tracker.check_before_edit(&path).is_err(),
            "{EXPECT_READ_RECORDED}"
        );
    }

    #[test]
    fn a_file_named_pdf_that_is_not_one_reads_as_text() {
        let (root, ctx) = project(NOT_A_PDF.as_bytes(), true);

        let messages = resolve_beside(&ctx, root.path(), &[Mention::new(PDF_FILE, None)], &[]);

        assert!(attached(&messages).is_empty());
        assert_eq!(
            text_of(&messages[0]),
            format!("<file path=\"{PDF_FILE}\">\n{NOT_A_PDF}\n</file>")
        );
    }

    #[test_case(true ; "reads_pdfs")]
    #[test_case(false ; "reads_no_pdf")]
    fn only_a_model_that_reads_pdfs_is_sent_the_file(supports_pdf: bool) {
        let (root, ctx) = project(&pdf_bytes(PDF_PAGES), supports_pdf);
        let messages = resolve_beside(&ctx, root.path(), &[Mention::new(PDF_FILE, None)], &[]);

        let sent = adapt_attachments_for_model(&ctx.model, &messages);

        assert_eq!(attached(&sent).len(), usize::from(supports_pdf));
        assert_eq!(
            text_of(&sent[0]).starts_with(DOCUMENT_UNREADABLE_PREFIX),
            !supports_pdf,
            "{}",
            text_of(&sent[0])
        );
    }

    #[test_case(carried(MAX_PROMPT_PDF_BYTES, 0), pdfs_too_large() ; "bytes_past_the_cap")]
    #[test_case(
        carried(0, pdf_model(true).pdf_page_budget()),
        pdf_pages_over_budget(pdf_model(true).pdf_page_budget() + PDF_PAGES, &pdf_model(true)).unwrap()
        ; "pages_past_the_budget"
    )]
    fn a_pdf_past_the_prompts_limits_is_refused(carried: DocumentSource, refusal: String) {
        let (root, ctx) = project(&pdf_bytes(PDF_PAGES), true);

        let messages = resolve_beside(
            &ctx,
            root.path(),
            &[Mention::new(PDF_FILE, None)],
            &[carried],
        );

        assert!(attached(&messages).is_empty());
        assert!(
            text_of(&messages[0]).contains(&refusal),
            "{}",
            text_of(&messages[0])
        );
    }

    /// A rerun hands the prompt back with its PDF, and the mention that
    /// named it is read again.
    #[test_case(false ; "named_twice")]
    #[test_case(true ; "named_again_beside_its_copy")]
    fn a_pdf_is_attached_once(rerun: bool) {
        let (root, ctx) = project(&pdf_bytes(PDF_PAGES), true);
        let named = [
            Mention::new(PDF_FILE, None),
            Mention::new(PDF_FILE, Some(1..=2)),
        ];
        let carried = if rerun {
            attached(&resolve_beside(&ctx, root.path(), &named[..1], &[]))
        } else {
            Vec::new()
        };

        let messages = resolve_beside(&ctx, root.path(), &named, &carried);

        assert_eq!(attached(&messages).len() + carried.len(), 1);
    }
}
