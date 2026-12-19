//! `view_image`: hand an image file to a vision model.
//!
//! `file_read` can only produce text, so images need their own path. The decode
//! and shrink pipeline lives in `image_bytes`; this module only turns the
//! result into a captioned tool output.

use std::borrow::Cow;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::tools::image_bytes::{format_size, prepare};
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent, PermissionScopes, Tool,
    ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{BoxFuture, DescriptionContext, ToolContext, relative_path, resolve_path};
use crate::types::ToolOutput;

pub const DESCRIPTION: &str = "View an image file (png, jpeg, gif, webp) so you can actually see it; it is returned as vision input alongside the tool result. Use instead of `file_read` for images.

- Paths: absolute, relative, or ~/.
- Oversized images are downscaled automatically (animated gif/webp keep only the first frame).";

static PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Path to the image file",
};
static PROPERTIES: &[Property] = &[("path", &PATH_PARAM, true, &["file_path"])];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: false,
};

pub struct ViewImage;

impl Tool for ViewImage {
    fn name(&self) -> &str {
        crate::tools::VIEW_IMAGE_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn tool_kind(&self) -> Option<&str> {
        Some("read")
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let input = validate(&SCHEMA, input.clone())?;
        let raw = input
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError::custom("path is required"))?;
        Ok(Box::new(ViewImageCall {
            raw_path: raw.to_owned(),
            local_path: OnceLock::new(),
        }))
    }
}

struct ViewImageCall {
    raw_path: String,
    /// Resolved against the session's directory once a context names it, so
    /// the permission scope and the read agree on one file.
    local_path: OnceLock<String>,
}

impl ToolInvocation for ViewImageCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(relative_path(&self.raw_path, root)))
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(
            self.local_path.get().cloned().map(PermissionScopes::single),
        ))
    }

    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            self.local_path(ctx)?;
            Ok(None)
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let result = match self.local_path(ctx) {
                Ok(path) => {
                    let path = path.to_owned();
                    let cwd = ctx.permissions.project_cwd();
                    smol::unblock(move || load(&path, &cwd)).await
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(output) => ToolExecResult::from(Ok(output)),
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl ViewImageCall {
    fn local_path(&self, ctx: &ToolContext) -> Result<&str, ToolError> {
        if let Some(path) = self.local_path.get() {
            return Ok(path);
        }
        let path = resolve_path(&self.raw_path, &ctx.permissions.project_cwd())
            .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
        Ok(self.local_path.get_or_init(|| path))
    }
}

/// The caption names the file relative to `cwd`, the session's directory, so
/// the model can hand it back to a tool that resolves against the same one.
fn load(path: &str, cwd: &Path) -> Result<ToolOutput, ToolError> {
    let image = prepare(path)?;
    Ok(ToolOutput::Image {
        text: caption(
            &relative_path(path, cwd),
            image.bytes,
            image.width,
            image.height,
            &image.note,
        ),
        source: image.source,
    })
}

/// Shortened path, not basename: two `screenshot.png` in different directories
/// must stay distinguishable when several images land in one turn.
fn caption(path: &str, bytes: u64, width: u32, height: u32, note: &str) -> String {
    format!(
        "[image: {path} {} {width}x{height}{note}]",
        format_size(bytes)
    )
}

#[cfg(test)]
mod tests {
    use caudra_config::{Effect, PermissionRule, ToolKey};
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::agent::tool_dispatch::{Emit, run};
    use crate::tools::VIEW_IMAGE_TOOL_NAME;
    use crate::tools::image_bytes::MAX_EDGE;
    use crate::tools::image_bytes::test_support::{png, write};
    use crate::tools::native::register;
    use crate::tools::test_support::stub_ctx_in;
    use caudra_providers::ImageMediaType;

    const SESSION_IMAGE: &str = "session-image.png";
    const SECRET_IMAGE: &str = "secret/session-image.png";
    const SECRET_SUBTREE: &str = "secret/**";
    const PERMISSION_REQUEST: &str = "view-image-request";
    fn image_text(output: &ToolOutput) -> &str {
        match output {
            ToolOutput::Image { text, .. } => text,
            other => panic!("expected an image output, got {other:?}"),
        }
    }

    #[test]
    fn incognito_returns_image_bytes_without_storing_them() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir, SESSION_IMAGE, &png(4, 3));
        let mut ctx = stub_ctx_in(dir.path(), Vec::new());
        ctx.mode = AgentMode::ReadOnly;
        ctx.opts.purpose = Some(LedgerPurpose::Incognito.storage_name());
        register(&ctx.registry).unwrap();
        let done = smol::block_on(run(
            &ctx.registry,
            None,
            PERMISSION_REQUEST.into(),
            VIEW_IMAGE_TOOL_NAME,
            &json!({"path": SESSION_IMAGE}),
            &ctx,
            Emit::Silent,
        ));
        assert!(done.holds_unstored_media(), "{:?}", done.output);
    }

    #[test]
    fn caption_reports_dimensions_and_media_type_for_a_passthrough_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "small.png", &png(4, 3));
        let output = load(&path, dir.path()).unwrap();

        assert!(image_text(&output).contains("4x3"), "{output:?}");
        assert!(!image_text(&output).contains("downscaled"), "{output:?}");
        match &output {
            ToolOutput::Image { source, .. } => {
                assert_eq!(source.media_type, ImageMediaType::Png)
            }
            other => panic!("expected an image output, got {other:?}"),
        }
    }

    #[test]
    fn caption_records_that_an_oversized_image_was_downscaled() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "big.png", &png(MAX_EDGE + 400, 10));
        let text = image_text(&load(&path, dir.path()).unwrap()).to_owned();

        assert!(text.contains(&format!("{MAX_EDGE}x")), "{text}");
        assert!(text.contains("downscaled from"), "{text}");
    }

    #[test]
    fn failures_from_the_shared_pipeline_reach_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "notes.txt", b"just text");
        assert!(
            load(&path, dir.path())
                .unwrap_err()
                .message
                .contains("is not an image")
        );
    }

    fn session_call(ctx: &ToolContext, input: &Value) -> Box<dyn ToolInvocation> {
        let call = ViewImage.parse(input).unwrap();
        assert!(smol::block_on(call.preflight(ctx)).unwrap().is_none());
        call
    }

    #[test]
    fn a_relative_path_reads_from_the_session_directory() {
        let session = tempfile::tempdir().unwrap();
        let ctx = stub_ctx_in(session.path(), Vec::new());
        let project = ctx.permissions.project_cwd();
        assert_ne!(Some(&project), std::env::current_dir().ok().as_ref());
        write(&session, SESSION_IMAGE, &png(4, 3));
        let call = session_call(&ctx, &json!({ "path": SESSION_IMAGE }));

        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap().scopes;
        let output = smol::block_on(call.execute(&ctx)).output.unwrap();

        assert_eq!(scopes, [project.join(SESSION_IMAGE).display().to_string()]);
        assert!(
            image_text(&output).starts_with(&format!("[image: {SESSION_IMAGE} ")),
            "{output:?}"
        );
    }

    #[test_case(SESSION_IMAGE, false; "outside_the_denied_subtree")]
    #[test_case(SECRET_IMAGE, true; "inside_the_denied_subtree")]
    fn a_relative_rule_judges_a_relative_path_under_the_session_directory(
        path: &str,
        denied: bool,
    ) {
        let session = tempfile::tempdir().unwrap();
        let ctx = stub_ctx_in(
            session.path(),
            vec![PermissionRule {
                tool: ToolKey::native(crate::tools::VIEW_IMAGE_TOOL_NAME),
                scope: Some(SECRET_SUBTREE.into()),
                effect: Effect::Deny,
            }],
        );
        let input = json!({ "path": path });
        let call = session_call(&ctx, &input);
        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap();

        let verdict = smol::block_on(ctx.permissions.enforce(
            &ToolKey::native(crate::tools::VIEW_IMAGE_TOOL_NAME),
            &scopes,
            &input,
            &ctx.event_tx,
            None,
            PERMISSION_REQUEST,
            &ctx.cancel,
            None,
        ));

        match verdict {
            Ok(()) => assert!(!denied),
            Err(error) => {
                assert!(denied, "{error}");
                let judged = ctx.permissions.project_cwd().join(path);
                assert!(
                    error.to_string().contains(&judged.display().to_string()),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn schema_requires_path_and_accepts_the_file_path_alias() {
        let schema = to_json_schema(&SCHEMA);
        assert_eq!(schema["required"], serde_json::json!(["path"]));
        let parsed = validate(&SCHEMA, serde_json::json!({"file_path": "/tmp/x.png"})).unwrap();
        assert_eq!(parsed["path"], serde_json::json!("/tmp/x.png"));
    }
}
