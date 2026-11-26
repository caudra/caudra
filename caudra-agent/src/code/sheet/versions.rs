//! The version of each workbook an agent last saw: what its next `sheet` call merges against, and
//! what the turn-start check compares the file with. A session's record keeps its main agent's.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::media::MediaHash;

use crate::types::ToolOutput;

/// How long after a file last changed a check of it counts: FAT keeps a file's time in steps of
/// two seconds, and a change within the step of a check could keep the file's size and time.
const RACY: Duration = Duration::from_secs(2);

/// The last version of each workbook by its canonical path, as a sheet output names it, which is
/// the form a session's record keeps, every version seen of each, the only ones a handle may
/// name, the version a turn start found each file holding, which the next one does not read
/// again while the file keeps its size and modification time, the versions the engine refused to
/// compare, and the workbook the next turn start compares first.
#[derive(Clone, Default)]
pub struct SheetVersions(Arc<Mutex<Versions>>);

#[derive(Default)]
struct Versions {
    last: BTreeMap<String, MediaHash>,
    every: BTreeMap<String, BTreeSet<MediaHash>>,
    /// The version a turn start last found each workbook's file holding, and the file's stamp.
    checked: BTreeMap<String, (MediaHash, Stamp)>,
    /// The version of each workbook's file that a turn start told this agent the engine refused
    /// to compare with the version last seen.
    refused: BTreeMap<String, MediaHash>,
    /// The first workbook the last turn start left to compare.
    next: Option<String>,
}

/// A file's size and modification time.
#[derive(PartialEq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(metadata: &Metadata) -> Option<Self> {
        Some(Self {
            size: metadata.len(),
            modified: metadata.modified().ok()?,
        })
    }
}

impl Versions {
    fn note(&mut self, path: &str, version: &MediaHash) {
        self.every
            .entry(path.to_owned())
            .or_default()
            .insert(version.clone());
    }

    fn told(&self, path: &str, seen: &MediaHash, version: &MediaHash) -> bool {
        version == seen || self.refused.get(path) == Some(version)
    }
}

impl SheetVersions {
    pub fn restored(stored: BTreeMap<String, MediaHash>) -> Self {
        let versions = Self::default();
        versions.replace(stored);
        versions
    }

    pub fn seen(&self, path: &Path) -> Option<MediaHash> {
        self.lock()
            .last
            .get(path.to_string_lossy().as_ref())
            .cloned()
    }

    /// Whether `version` of the workbook at `path` was seen, last or before.
    pub fn saw(&self, path: &Path, version: &MediaHash) -> bool {
        self.lock()
            .every
            .get(path.to_string_lossy().as_ref())
            .is_some_and(|every| every.contains(version))
    }

    pub fn see(&self, path: &Path, version: MediaHash) {
        let path = path.to_string_lossy();
        let mut versions = self.lock();
        versions.note(&path, &version);
        versions.refused.remove(path.as_ref());
        versions.last.insert(path.into_owned(), version);
    }

    /// Every workbook seen, with its version, in the order turn starts compare them: from the
    /// first one the last turn start left to compare, by path, round to the one before it.
    pub fn all(&self) -> Vec<(PathBuf, MediaHash)> {
        let versions = self.lock();
        let next = versions.next.as_deref().unwrap_or_default();
        versions
            .last
            .range::<str, _>((Bound::Included(next), Bound::Unbounded))
            .chain(
                versions
                    .last
                    .range::<str, _>((Bound::Unbounded, Bound::Excluded(next))),
            )
            .map(|(path, version)| (PathBuf::from(path), version.clone()))
            .collect()
    }

    pub fn stored(&self) -> BTreeMap<String, MediaHash> {
        self.lock().last.clone()
    }

    /// Whether the file at `path` holding `version` has nothing to tell an agent that last saw
    /// `seen` of it: it holds that version, or one the engine refused to compare with it.
    pub fn told(&self, path: &Path, seen: &MediaHash, version: &MediaHash) -> bool {
        self.lock().told(&path.to_string_lossy(), seen, version)
    }

    /// Whether the file at `path`, as `metadata` describes it now, still has the size and
    /// modification time it had when a check found it holding a version [`Self::told`] has
    /// nothing to tell of.
    pub fn unchanged(&self, path: &Path, seen: &MediaHash, metadata: &Metadata) -> bool {
        let stamp = Stamp::of(metadata);
        let path = path.to_string_lossy();
        let versions = self.lock();
        versions
            .checked
            .get(path.as_ref())
            .is_some_and(|(checked, was)| {
                stamp.as_ref() == Some(was) && versions.told(&path, seen, checked)
            })
    }

    /// Notes that a check, which opened the file at `path` after `at`, found it holding `version`
    /// as `metadata` describes it. A file that changed within [`RACY`] of `at` is left to check
    /// again, as git checks again an index entry whose file is not older than the index.
    pub fn checked(&self, path: &Path, version: MediaHash, metadata: &Metadata, at: SystemTime) {
        let Some(stamp) = Stamp::of(metadata) else {
            return;
        };
        if stamp
            .modified
            .checked_add(RACY)
            .is_none_or(|settled| settled > at)
        {
            return;
        }
        self.lock()
            .checked
            .insert(path.to_string_lossy().into_owned(), (version, stamp));
    }

    /// Notes that a turn start told this agent the engine refused to compare `version`, which
    /// the file at `path` holds, with the version last seen, so later ones skip the file while it
    /// holds `version` and no call saw another.
    pub fn refused(&self, path: &Path, version: MediaHash) {
        self.lock()
            .refused
            .insert(path.to_string_lossy().into_owned(), version);
    }

    /// Has the next turn start compare first `next`, the first workbook this one left to
    /// compare, or, when it left none, the first by path.
    pub fn resume(&self, next: Option<&Path>) {
        self.lock().next = next.map(|path| path.to_string_lossy().into_owned());
    }

    /// Takes `versions` in place of the last version of each workbook, for each holder of this
    /// handle. The versions seen before still count as seen. A refusal a turn start told is told
    /// again, as the conversation these versions come from may not hold it.
    pub fn replace(&self, versions: BTreeMap<String, MediaHash>) {
        let mut held = self.lock();
        for (path, version) in &versions {
            held.note(path, version);
        }
        held.refused.clear();
        held.last = versions;
    }

    fn lock(&self) -> MutexGuard<'_, Versions> {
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
