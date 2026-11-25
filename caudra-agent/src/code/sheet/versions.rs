//! The version of each workbook an agent last saw: what its next `sheet` call merges against, and
//! what the turn-start check compares the file with. A session's record keeps its main agent's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::media::MediaHash;

use crate::types::ToolOutput;

/// Each version by its workbook's canonical path, as a sheet output names it, which is the form a
/// session's record keeps.
#[derive(Clone, Default)]
pub struct SheetVersions(Arc<Mutex<BTreeMap<String, MediaHash>>>);

impl SheetVersions {
    pub fn restored(stored: BTreeMap<String, MediaHash>) -> Self {
        Self(Arc::new(Mutex::new(stored)))
    }

    pub fn seen(&self, path: &Path) -> Option<MediaHash> {
        self.lock().get(path.to_string_lossy().as_ref()).cloned()
    }

    pub fn see(&self, path: &Path, version: MediaHash) {
        self.lock()
            .insert(path.to_string_lossy().into_owned(), version);
    }

    /// Every workbook seen, with its version.
    pub fn all(&self) -> Vec<(PathBuf, MediaHash)> {
        self.lock()
            .iter()
            .map(|(path, version)| (PathBuf::from(path), version.clone()))
            .collect()
    }

    pub fn stored(&self) -> BTreeMap<String, MediaHash> {
        self.lock().clone()
    }

    /// Takes `versions` in place of every version seen, for each holder of this handle.
    pub fn replace(&self, versions: BTreeMap<String, MediaHash>) {
        *self.lock() = versions;
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, MediaHash>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The version each workbook's last `sheet` call in `transcript` left or read, which is what a
/// conversation taken back to an earlier point had seen there. `output` finds a call's stored
/// output. A turn-start reminder leaves no output, so a change one reported after the workbook's
/// last call counts as unseen again.
pub fn retraced<'o>(
    transcript: &[HistoryItem],
    output: impl Fn(&str) -> Option<&'o ToolOutput>,
) -> BTreeMap<String, MediaHash> {
    let mut versions = BTreeMap::new();
    for item in transcript {
        if let HistoryItemKind::ToolResult { call_id, .. } = &item.kind
            && let Some(output) = output(call_id)
        {
            retrace(output, &mut versions);
        }
    }
    versions
}

/// Keeps the version of each sheet call in `output`, in the order they ran: the call itself, a
/// `code` run's hosted calls, or a batch's children.
fn retrace(output: &ToolOutput, versions: &mut BTreeMap<String, MediaHash>) {
    match output {
        ToolOutput::Sheet(sheet) => {
            versions.insert(sheet.path.clone(), sheet.media.sha256.clone());
        }
        ToolOutput::Code(run) => run
            .calls
            .iter()
            .filter_map(|call| call.hosted.as_ref()?.output.as_ref())
            .for_each(|output| retrace(output, versions)),
        ToolOutput::Batch { entries, .. } => entries
            .iter()
            .filter_map(|entry| entry.output.as_ref())
            .for_each(|output| retrace(output, versions)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{ContentBlock, Message, Role, expand_message};
    use caudra_storage::media::StoredMedia;
    use test_case::test_case;

    use super::*;
    use crate::code::output::{CodeCall, CodeOutput, HostedResult};
    use crate::code::sheet::{SheetAction, SheetOutput};
    use crate::tools::{CODE_TOOL_NAME, ToolEffect};
    use crate::types::{BatchToolEntry, BatchToolStatus, ToolAccounting};

    const BOOK: &str = "/project/budget.xlsx";
    const CALL: &str = "code-call";
    const CREATED: &[u8] = b"created";
    const WRITTEN: &[u8] = b"written";

    /// What a `sheet` call that left the workbook holding `contents` answered.
    fn sheet(contents: &[u8]) -> ToolOutput {
        ToolOutput::Sheet(SheetOutput {
            action: SheetAction::Write,
            path: BOOK.to_owned(),
            media: StoredMedia {
                sha256: MediaHash::of(contents),
                bytes: contents.len() as u64,
                width: None,
                height: None,
            },
            before_media: None,
            sheets: Vec::new(),
            changed: Vec::new(),
            more: 0,
            refused: Vec::new(),
            more_refused: 0,
            copied_from: None,
            preview: None,
            text: String::new(),
        })
    }

    /// A `code` run whose snippet created the workbook, then wrote to it.
    fn created_then_written() -> ToolOutput {
        let calls = [CREATED, WRITTEN]
            .map(|contents| CodeCall {
                hosted: Some(Box::new(HostedResult {
                    output: Some(sheet(contents)),
                    ..HostedResult::default()
                })),
                ..CodeCall::default()
            })
            .into();
        ToolOutput::Code(CodeOutput {
            calls,
            ..CodeOutput::default()
        })
    }

    fn in_a_batch(output: ToolOutput) -> ToolOutput {
        ToolOutput::Batch {
            entries: vec![BatchToolEntry {
                tool: CODE_TOOL_NAME.to_owned(),
                effect: ToolEffect::default(),
                summary: String::new(),
                status: BatchToolStatus::Success,
                input: None,
                raw_input: None,
                output: Some(output),
                annotation: None,
                model_suffix: None,
                refused: false,
                accounting: ToolAccounting::default(),
                provenance: None,
                revised: false,
            }],
            text: String::new(),
        }
    }

    #[test_case(created_then_written() ; "a_code_run")]
    #[test_case(in_a_batch(created_then_written()) ; "a_code_run_in_a_batch")]
    fn a_workbook_retraces_to_the_version_its_last_sheet_call_left(output: ToolOutput) {
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.to_owned(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Message::default()
        };
        let transcript = expand_message(&result, None);

        let versions = retraced(&transcript, |call_id| (call_id == CALL).then_some(&output));

        assert_eq!(
            versions,
            BTreeMap::from([(BOOK.to_owned(), MediaHash::of(WRITTEN))])
        );
    }
}
