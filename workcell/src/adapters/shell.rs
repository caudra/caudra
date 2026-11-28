//! The shell group as an MCP tool, with live output as MCP progress notifications.

use std::sync::Arc;

use async_trait::async_trait;
use rmcp::{
    ErrorData, RoleServer,
    model::{
        CallToolResult, JsonObject, MetaObject, NotificationMetaObject, ProgressNotificationParam,
        ProgressToken, Tool,
    },
    service::Peer,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use workcell_mcp_shell::{
    ShellExecution, ShellInput, ShellProgressChunk, ShellProgressSink, ShellStream, ShellToolGroup,
    TOOL_NAME,
};

use super::{parse_arguments, success_result, tool_error};

const CANCELLED: &str = "Shell execution cancelled";
const OUTPUT_CHUNK_KEY: &str = "ai.workcell/tool-output-chunk";
const STANDARD_MESSAGE_BYTES: usize = 16 * 1024;
const ELLIPSIS: &str = "...";

#[must_use]
pub fn catalog() -> Vec<Tool> {
    super::catalog(&workcell_mcp_shell::specs())
}

pub async fn dispatch(
    group: &ShellToolGroup,
    name: &str,
    arguments: Value,
    cancellation: CancellationToken,
    progress: Option<Arc<dyn ShellProgressSink>>,
) -> Option<Result<CallToolResult, ErrorData>> {
    if name != TOOL_NAME {
        return None;
    }
    let input = match parse_arguments::<ShellInput>(TOOL_NAME, arguments) {
        Ok(input) => input,
        Err(error) => return Some(Ok(tool_error(error))),
    };
    let prepared = match group.prepare(input).await {
        Ok(prepared) => prepared,
        Err(error) => return Some(Ok(tool_error(error.to_string()))),
    };
    if let Err(error) = group.authorize_prepared(&prepared) {
        return Some(Ok(tool_error(error)));
    }
    Some(Ok(
        match group
            .execute_prepared(prepared, cancellation, progress)
            .await
        {
            Ok(Some(execution)) => result_content(execution),
            Ok(None) => tool_error(CANCELLED),
            Err(error) => tool_error(error),
        },
    ))
}

/// Publishes each chunk as a progress notification on the request's token.
#[must_use]
pub fn progress_sink(peer: Peer<RoleServer>, token: ProgressToken) -> Arc<dyn ShellProgressSink> {
    Arc::new(McpProgressSink { peer, token })
}

fn result_content(execution: ShellExecution) -> CallToolResult {
    success_result(execution.model_text, &execution.output)
}

struct McpProgressSink {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

#[async_trait]
impl ShellProgressSink for McpProgressSink {
    async fn publish(&self, chunk: ShellProgressChunk) -> Result<(), String> {
        self.peer
            .notify_progress(notification(&self.token, &chunk))
            .await
            .map_err(|_| "progress delivery failed".to_owned())
    }
}

fn notification(token: &ProgressToken, chunk: &ShellProgressChunk) -> ProgressNotificationParam {
    let mut fields = JsonObject::new();
    fields.insert(
        OUTPUT_CHUNK_KEY.to_owned(),
        serde_json::to_value(chunk).expect("output chunk serializes"),
    );
    let mut notification = ProgressNotificationParam::new(token.clone(), chunk.sequence as f64)
        .with_message(standard_message(chunk));
    notification.meta = Some(NotificationMetaObject(MetaObject(fields)));
    notification
}

/// The chunk as one line a client may print verbatim: terminal controls and bidirectional
/// overrides are escaped, and the line is bounded. The exact text stays in the metadata.
fn standard_message(chunk: &ShellProgressChunk) -> String {
    let label = match chunk.stream {
        ShellStream::Stdout => "stdout",
        ShellStream::Stderr => "stderr",
    };
    let mut rendered = format!("[{label}] ");
    for character in chunk.text.chars() {
        let escaped = match character {
            '\0' => Some("\\0".to_owned()),
            '\n' => Some("\\n".to_owned()),
            '\r' => Some("\\r".to_owned()),
            '\t' => Some("\\t".to_owned()),
            character if character.is_ascii_control() => {
                Some(format!("\\x{:02x}", character as u32))
            }
            character if character.is_control() => Some(format!("\\u{{{:x}}}", character as u32)),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => Some(format!("\\u{{{:x}}}", character as u32)),
            _ => None,
        };
        let mut encoded = [0; 4];
        let piece = escaped
            .as_deref()
            .unwrap_or_else(|| character.encode_utf8(&mut encoded));
        if rendered.len() + piece.len() > STANDARD_MESSAGE_BYTES - ELLIPSIS.len() {
            rendered.push_str(ELLIPSIS);
            break;
        }
        rendered.push_str(piece);
    }
    rendered
}

#[cfg(test)]
mod tests {
    use rmcp::model::{NumberOrString, ProgressToken};
    use serde_json::json;
    use workcell_mcp_shell::{ShellProgressChunk, ShellStream};

    use super::{
        ELLIPSIS, OUTPUT_CHUNK_KEY, STANDARD_MESSAGE_BYTES, notification, standard_message,
    };

    #[test]
    fn notification_has_standard_message_and_structured_chunk() {
        let notification = notification(
            &ProgressToken(NumberOrString::String("request-1".into())),
            &ShellProgressChunk {
                version: 1,
                sequence: 4,
                stream: ShellStream::Stderr,
                text: "compiling\n".into(),
            },
        );
        let value = serde_json::to_value(notification).unwrap();

        assert_eq!(value["progressToken"], "request-1");
        assert_eq!(value["progress"], 4.0);
        assert_eq!(value["message"], "[stderr] compiling\\n");
        assert_eq!(
            value["_meta"][OUTPUT_CHUNK_KEY],
            json!({
                "version": 1,
                "sequence": 4,
                "stream": "stderr",
                "text": "compiling\n"
            })
        );
    }

    #[test]
    fn standard_message_escapes_terminal_controls_but_metadata_remains_exact() {
        let text = "safe\x1b[31m\r\0\u{009b}\u{200f}\u{2028}\u{202e}\n\t";
        let notification = notification(
            &ProgressToken(NumberOrString::Number(1)),
            &ShellProgressChunk {
                version: 1,
                sequence: 1,
                stream: ShellStream::Stdout,
                text: text.into(),
            },
        );
        let value = serde_json::to_value(notification).unwrap();

        assert_eq!(
            value["message"],
            "[stdout] safe\\x1b[31m\\r\\0\\u{9b}\\u{200f}\\u{2028}\\u{202e}\\n\\t"
        );
        assert_eq!(value["_meta"][OUTPUT_CHUNK_KEY]["text"], text);
    }

    #[test]
    fn standard_message_is_bounded_after_control_escaping() {
        let message = ShellProgressChunk {
            version: 1,
            sequence: 1,
            stream: ShellStream::Stdout,
            text: "\x1b".repeat(STANDARD_MESSAGE_BYTES),
        };

        let rendered = standard_message(&message);

        assert!(rendered.len() <= STANDARD_MESSAGE_BYTES);
        assert!(rendered.ends_with(ELLIPSIS));
    }
}
