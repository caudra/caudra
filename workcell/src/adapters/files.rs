//! The filesystem group as MCP tools.

use rmcp::{
    ErrorData,
    model::{CallToolResult, Tool},
};
use serde::Serialize;
use serde_json::{Error as JsonError, Value};
use tokio_util::sync::CancellationToken;
use workcell_mcp_files::{
    FileApplyPatchInput, FileEditInput, FileGlobInput, FileGrepInput, FileReadInput, FileToolGroup,
    FileWriteInput, FilesystemError, IndexInput, IndexOutput, ModelText, fit_glob_output,
    fit_grep_output, fit_index_output,
};

use super::{parse_arguments, structured_result, tool_error};

const SERIALIZATION_FAILED: &str = "Failed to serialize filesystem tool result";
const INDEX_SERIALIZATION_FAILED: &str = "Failed to serialize index result";

/// Order is part of the public compatibility contract.
///
/// `allow_write` must be the write authority of the group that will serve these tools.
/// Advertising a mutation tool a call can never satisfy would spend model turns on a guaranteed
/// failure, so the read-only catalog omits them entirely.
#[must_use]
pub fn catalog(allow_write: bool) -> Vec<Tool> {
    super::catalog(&workcell_mcp_files::specs(allow_write))
}

pub async fn dispatch(
    group: &FileToolGroup,
    name: &str,
    arguments: Value,
    token: CancellationToken,
) -> Option<Result<CallToolResult, ErrorData>> {
    let result = match name {
        "file_read" => match parse_arguments::<FileReadInput>(name, arguments) {
            Ok(input) => run(group.file_read(input, &token).await),
            Err(error) => Ok(tool_error(error)),
        },
        "file_glob" => match parse_arguments::<FileGlobInput>(name, arguments) {
            Ok(input) => run_search(group.file_glob(input, &token).await, fit_glob_output),
            Err(error) => Ok(tool_error(error)),
        },
        "file_grep" => match parse_arguments::<FileGrepInput>(name, arguments) {
            Ok(input) => run_search(group.file_grep(input, &token).await, fit_grep_output),
            Err(error) => Ok(tool_error(error)),
        },
        // Resolution must match enumeration: a read-only catalog omits these names, so the group
        // does not own them and must not answer for them.
        "file_write" if group.allow_write() => {
            match parse_arguments::<FileWriteInput>(name, arguments) {
                Ok(input) => run(group.file_write(input, &token).await),
                Err(error) => Ok(tool_error(error)),
            }
        }
        "file_edit" if group.allow_write() => {
            match parse_arguments::<FileEditInput>(name, arguments) {
                Ok(input) => run(group.file_edit(input, &token).await),
                Err(error) => Ok(tool_error(error)),
            }
        }
        "file_apply_patch" if group.allow_write() => {
            match parse_arguments::<FileApplyPatchInput>(name, arguments) {
                Ok(input) => run(group.file_apply_patch(input, &token).await),
                Err(error) => Ok(tool_error(error)),
            }
        }
        "file_index" => match parse_arguments::<IndexInput>(name, arguments) {
            Ok(input) => run_index(group.index(input, &token).await),
            Err(error) => Ok(tool_error(error)),
        },
        _ => return None,
    };
    Some(result)
}

fn run<T: Serialize + ModelText>(
    result: Result<T, FilesystemError>,
) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(output) => success(&output),
        Err(error) => Ok(tool_error(error.to_string())),
    }
}

/// `max_search_results` is a coarse count bound, and a single grep row can carry a full
/// `max_line_length` line, so the byte ceiling is enforced by `fit` rather than assumed.
fn run_search<T: Serialize + ModelText>(
    result: Result<T, FilesystemError>,
    fit: impl FnOnce(T) -> Result<T, JsonError>,
) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(output) => success(&fit(output).map_err(serialization_failed)?),
        Err(error) => Ok(tool_error(error.to_string())),
    }
}

fn success(output: &(impl Serialize + ModelText)) -> Result<CallToolResult, ErrorData> {
    build_success_result(output).map_err(serialization_failed)
}

fn serialization_failed(error: JsonError) -> ErrorData {
    ErrorData::internal_error(SERIALIZATION_FAILED, Some(Value::String(error.to_string())))
}

fn run_index(result: Result<IndexOutput, FilesystemError>) -> Result<CallToolResult, ErrorData> {
    let index_failed = |_| ErrorData::internal_error(INDEX_SERIALIZATION_FAILED, None);
    match result {
        Ok(output) => {
            let output = fit_index_output(output).map_err(index_failed)?;
            let structured = serde_json::to_value(&output).map_err(index_failed)?;
            Ok(structured_result(
                output.model_text().to_owned(),
                structured,
            ))
        }
        Err(error) => Ok(tool_error(error.to_string())),
    }
}

fn build_success_result(
    output: &(impl Serialize + ModelText),
) -> Result<CallToolResult, JsonError> {
    let structured = serde_json::to_value(output)?;
    Ok(structured_result(
        output.model_text().into_owned(),
        structured,
    ))
}

#[cfg(test)]
mod tests {
    use std::fs::write;

    use rmcp::model::{CallToolResult, ContentBlock};
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;
    use workcell_mcp_files::{
        FileToolGroup, IndexDirectoryEntry, IndexDirectoryEntryKind, IndexLineSemantic,
        IndexOutput, IndexOutputLine, IndexSourceRange, ModelText, mcp_response_size,
    };

    use super::{build_success_result, run_index};

    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
    const TRANSPORT_FRAME_DELIMITER_BYTES: usize = 1;
    const PROTOCOL_RESULT_CEILING_BYTES: usize = 64_000;
    const INDEX_TRUNCATED: &str = "[truncated]";
    const WIDE_LINE_BYTES: usize = 1_000;
    const DIRECTORY_ENTRIES: usize = 1_000;

    /// Bytes the JSON-RPC response carrying `result` takes on the wire, framed as the largest
    /// request id a client may send.
    fn wire_size(result: &CallToolResult) -> usize {
        let response = json!({"jsonrpc": "2.0", "id": MAX_SAFE_INTEGER, "result": result});
        serde_json::to_vec(&response).unwrap().len() + TRANSPORT_FRAME_DELIMITER_BYTES
    }

    /// A published index result: its record decoded back to the native type, and its text block.
    fn published_index(result: &CallToolResult) -> (IndexOutput, &str) {
        assert_ne!(result.is_error, Some(true));
        let structured = result
            .structured_content
            .clone()
            .expect("structured content");
        let ContentBlock::Text(content) = &result.content[0] else {
            panic!("expected text")
        };
        let output = serde_json::from_value(structured).expect("typed index output");
        (output, &content.text)
    }

    /// The tool crate sizes results against a model of this envelope, so the model must be exactly
    /// what the protocol sends.
    #[tokio::test]
    async fn response_size_counts_both_result_forms_and_envelope() {
        let root = tempdir().expect("root");
        write(root.path().join("a.txt"), "x".repeat(WIDE_LINE_BYTES)).expect("file");
        let group = FileToolGroup::new(root.path(), false, None)
            .await
            .expect("group");
        let input = serde_json::from_value(json!({"pattern": "x"})).expect("grep input");
        let output = group
            .file_grep(input, &CancellationToken::new())
            .await
            .expect("grep output");
        let structured = serde_json::to_value(&output).expect("structured output");
        let structured_size = serde_json::to_vec(&structured)
            .expect("serialized structured output")
            .len();
        let result = build_success_result(&output).expect("call tool result");
        let result_size = serde_json::to_vec(&result)
            .expect("serialized call tool result")
            .len();

        // The content block carries the rendering and the structured content
        // carries the record, so a result is not two copies of one payload.
        let text = output.model_text();
        assert!(!text.contains("relativePath"));
        assert!(result_size < structured_size * 2);

        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({
                "resultType": "complete",
                "content": [{"type": "text", "text": text}],
                "structuredContent": structured,
            })
        );

        let response_size = mcp_response_size(&output).expect("response size");
        assert_eq!(response_size, wire_size(&result));
        assert!(response_size > result_size);
    }

    #[test]
    fn an_oversized_index_file_is_published_within_the_protocol_ceiling() {
        let line = "x".repeat(WIDE_LINE_BYTES);
        let lines = (1..=40)
            .map(|output_line| IndexOutputLine {
                output_line,
                text: line.clone(),
                semantic: IndexLineSemantic::Plain,
                body: Some(line.clone()),
                source_range: Some(IndexSourceRange {
                    start_line: output_line,
                    end_line: output_line,
                }),
            })
            .collect::<Vec<_>>();
        let output = IndexOutput::File {
            path: "/workspace/source.rs".into(),
            relative_path: "source.rs".into(),
            language: "rust".into(),
            skeleton: vec![line; lines.len()].join("\n"),
            lines,
            source_line_count: 40,
            parse_error: false,
            truncated: false,
        };
        assert!(output.model_text().len() < 50 * 1024);

        let result = run_index(Ok(output)).expect("tool result");

        let (fitted, text) = published_index(&result);
        let IndexOutput::File {
            lines, truncated, ..
        } = &fitted
        else {
            panic!("expected file")
        };
        assert!(truncated);
        assert_eq!(lines.last().unwrap().text, INDEX_TRUNCATED);
        for line in &lines[..lines.len() - 1] {
            assert_eq!(line.body.as_deref(), Some(line.text.as_str()));
            assert_eq!(line.source_range.unwrap().start_line, line.output_line);
        }
        // The outline is the content block, and it is exactly the retained
        // lines, which is what lets the record omit it.
        assert_eq!(
            text,
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(wire_size(&result) <= PROTOCOL_RESULT_CEILING_BYTES);
    }

    #[test]
    fn an_oversized_index_directory_is_published_as_complete_entries_within_the_ceiling() {
        let entries = (0..DIRECTORY_ENTRIES)
            .map(|index| IndexDirectoryEntry {
                name: format!("entry-{index}-{}", "\\".repeat(80)),
                kind: IndexDirectoryEntryKind::File,
            })
            .collect::<Vec<_>>();
        let output = IndexOutput::Directory {
            path: "/workspace".into(),
            relative_path: ".".into(),
            listing: entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            total_count: entries.len(),
            entries: entries.clone(),
            truncated: false,
        };

        let result = run_index(Ok(output)).expect("tool result");

        let (fitted, text) = published_index(&result);
        let IndexOutput::Directory {
            entries: retained,
            total_count,
            truncated,
            ..
        } = &fitted
        else {
            panic!("expected directory")
        };
        assert!(truncated);
        assert_eq!(*total_count, DIRECTORY_ENTRIES);
        assert!(!retained.is_empty());
        assert!(retained.len() < *total_count);
        // Fitting drops whole entries from the end and never shortens a name.
        assert_eq!(retained.as_slice(), &entries[..retained.len()]);
        // The listing is the content block; the record carries the entries.
        let mut listing = text.lines();
        assert_eq!(listing.next_back(), Some(INDEX_TRUNCATED));
        assert!(listing.eq(retained.iter().map(|entry| entry.name.as_str())));
        assert!(wire_size(&result) <= PROTOCOL_RESULT_CEILING_BYTES);
    }
}
