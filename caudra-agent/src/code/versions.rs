//! The version of each workbook and each drawing an agent last saw: what its next `sheet` call
//! merges against, and what a turn's start compares each file with. A session's record keeps its
//! main agent's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::media::MediaHash;

use crate::types::ToolOutput;

/// Each version by its file's canonical path, as a call's output names it, which is the form a
/// session's record keeps.
#[derive(Clone, Default)]
pub struct SeenVersions(Arc<Mutex<BTreeMap<String, MediaHash>>>);

impl SeenVersions {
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

    /// Stops comparing the file at `path` with a version, until a call sees it again.
    pub fn forget(&self, path: &Path) {
        self.lock().remove(path.to_string_lossy().as_ref());
    }

    /// Every file seen, with its version.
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

/// The versions an agent's `sheet` and `drawing` calls last saw, shared with each holder.
#[derive(Clone, Default)]
pub struct SeenFiles {
    pub sheets: SeenVersions,
    pub drawings: SeenVersions,
}

impl SeenFiles {
    pub fn restored(versions: FileVersions) -> Self {
        Self {
            sheets: SeenVersions::restored(versions.sheets),
            drawings: SeenVersions::restored(versions.drawings),
        }
    }

    pub fn stored(&self) -> FileVersions {
        FileVersions {
            sheets: self.sheets.stored(),
            drawings: self.drawings.stored(),
        }
    }

    /// Takes `versions` in place of every version seen, for each holder of these handles.
    pub fn replace(&self, versions: FileVersions) {
        self.sheets.replace(versions.sheets);
        self.drawings.replace(versions.drawings);
    }
}

/// The version of each workbook and each drawing, by its canonical path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileVersions {
    pub sheets: BTreeMap<String, MediaHash>,
    pub drawings: BTreeMap<String, MediaHash>,
}

/// The version each file's last `sheet` or `drawing` call in `transcript` left or read, which is
/// what a conversation taken back to an earlier point had seen there. `output` finds a call's
/// stored output. A turn-start reminder leaves no output, so a change one reported after the
/// file's last call counts as unseen again.
pub fn retraced<'o>(
    transcript: &[HistoryItem],
    output: impl Fn(&str) -> Option<&'o ToolOutput>,
) -> FileVersions {
    let mut versions = FileVersions::default();
    for item in transcript {
        if let HistoryItemKind::ToolResult { call_id, .. } = &item.kind
            && let Some(output) = output(call_id)
        {
            versions.retrace(output);
        }
    }
    versions
}

impl FileVersions {
    /// Keeps the version of each file call in `output`, in the order they ran: the call itself, a
    /// `code` run's hosted calls, or a batch's children.
    fn retrace(&mut self, output: &ToolOutput) {
        match output {
            ToolOutput::Sheet(sheet) => {
                self.sheets
                    .insert(sheet.path.clone(), sheet.media.sha256.clone());
            }
            ToolOutput::Drawing(drawing) => {
                self.drawings
                    .insert(drawing.path.clone(), drawing.media.sha256.clone());
            }
            ToolOutput::Code(run) => run
                .calls
                .iter()
                .filter_map(|call| call.hosted.as_ref()?.output.as_ref())
                .for_each(|output| self.retrace(output)),
            ToolOutput::Batch { entries, .. } => entries
                .iter()
                .filter_map(|entry| entry.output.as_ref())
                .for_each(|output| self.retrace(output)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{ContentBlock, Message, Role, expand_message};
    use caudra_storage::media::StoredMedia;
    use test_case::test_case;

    use super::*;
    use crate::code::drawing::edit::Change;
    use crate::code::drawing::{DrawingAction, DrawingOutput};
    use crate::code::output::{CodeCall, CodeOutput, HostedResult};
    use crate::code::sheet::{SheetAction, SheetOutput};
    use crate::tools::{CODE_TOOL_NAME, ToolEffect};
    use crate::types::{BatchToolEntry, BatchToolStatus, ToolAccounting};

    const BOOK: &str = "/project/budget.xlsx";
    const DRAWING: &str = "/project/flow.excalidraw";
    const CALL: &str = "code-call";
    const CREATED: &[u8] = b"created";
    const WRITTEN: &[u8] = b"written";
    const DRAWN: &[u8] = b"drawn";

    fn media(contents: &[u8]) -> StoredMedia {
        StoredMedia {
            sha256: MediaHash::of(contents),
            bytes: contents.len() as u64,
            width: None,
            height: None,
        }
    }

    /// What a `sheet` call that left the workbook holding `contents` answered.
    fn sheet(contents: &[u8]) -> ToolOutput {
        ToolOutput::Sheet(SheetOutput {
            action: SheetAction::Write,
            path: BOOK.to_owned(),
            media: media(contents),
            before_media: None,
            sheets: Vec::new(),
            changed: Vec::new(),
            more: 0,
            refused: Vec::new(),
            copied_from: None,
            preview: None,
            text: String::new(),
        })
    }

    /// What a `drawing` call that left the drawing holding `contents` answered.
    fn drawing(contents: &[u8]) -> ToolOutput {
        ToolOutput::Drawing(DrawingOutput::of(
            DrawingAction::Add,
            DRAWING.to_owned(),
            media(contents),
            &Change::default(),
            String::new(),
        ))
    }

    /// A `code` run whose snippet created the workbook, drew, then wrote to the workbook.
    fn created_drawn_then_written() -> ToolOutput {
        let calls = [sheet(CREATED), drawing(DRAWN), sheet(WRITTEN)]
            .map(|output| CodeCall {
                hosted: Some(Box::new(HostedResult {
                    output: Some(output),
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

    #[test_case(created_drawn_then_written() ; "a_code_run")]
    #[test_case(in_a_batch(created_drawn_then_written()) ; "a_code_run_in_a_batch")]
    fn each_file_retraces_to_the_version_its_last_call_left(output: ToolOutput) {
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
            FileVersions {
                sheets: BTreeMap::from([(BOOK.to_owned(), MediaHash::of(WRITTEN))]),
                drawings: BTreeMap::from([(DRAWING.to_owned(), MediaHash::of(DRAWN))]),
            }
        );
    }
}
