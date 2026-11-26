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

use crate::code::hosted::{holds, seen_once_committed};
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

    /// Sees each of `seen`, a path's version, in order, as a committed result's calls left them.
    pub fn see_all(&self, seen: Vec<(String, MediaHash)>) {
        for (path, version) in seen {
            self.see(Path::new(&path), version);
        }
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
/// output. A call counts as its commit counted it, only while the result's text holds what every
/// call of its run on the workbook told. A turn-start reminder leaves no output, so a change one
/// reported after the workbook's last call counts as unseen again.
pub fn retraced<'o>(
    transcript: &[HistoryItem],
    output: impl Fn(&str) -> Option<&'o ToolOutput>,
) -> BTreeMap<String, MediaHash> {
    let mut versions = BTreeMap::new();
    for item in transcript {
        if let HistoryItemKind::ToolResult {
            call_id, content, ..
        } = &item.kind
            && let Some(output) = output(call_id)
        {
            for observed in seen_once_committed(output, &|told| holds(content, told)) {
                versions.insert(observed.path.to_owned(), observed.version.clone());
            }
        }
    }
    versions
}

#[cfg(test)]
mod tests {
    use std::slice;

    use caudra_providers::{ContentBlock, Message, Role, expand_message};
    use test_case::test_case;

    use super::*;
    use crate::agent::History;
    use crate::code::output::{CodeCall, CodeOutput, HostedResult};
    use crate::code::sheet::SheetOutput;
    use crate::tools::{CODE_TOOL_NAME, ToolEffect};
    use crate::types::{BatchToolEntry, BatchToolStatus, ToolAccounting, ToolDoneEvent};

    const BOOK: &str = "/project/budget.xlsx";
    const OTHER_BOOK: &str = "/project/forecast.xlsx";
    const CALL: &str = "code-call";
    const CREATED: &[u8] = b"created";
    const WRITTEN: &[u8] = b"written";
    /// What one call told and the result shows, and what another told that it does not.
    const TOLD: &str = "Q1!B2    1200 → 1350";
    const UNTOLD: &str = "Q1!C3    (empty) → 9";

    /// A `code` run's call of `sheet` that left the workbook at `path` holding `contents`, telling
    /// `told` of the other side's changes.
    fn sheet_call(path: &str, contents: &[u8], told: Option<&str>) -> CodeCall {
        CodeCall {
            hosted: Some(Box::new(HostedResult {
                output: Some(ToolOutput::Sheet(SheetOutput::left(path, contents, told))),
                ..HostedResult::default()
            })),
            ..CodeCall::default()
        }
    }

    fn code_run(calls: Vec<CodeCall>) -> ToolOutput {
        ToolOutput::Code(CodeOutput {
            calls,
            ..CodeOutput::default()
        })
    }

    /// A `code` run whose snippet created the workbook, then wrote to it.
    fn created_then_written() -> ToolOutput {
        code_run(
            [CREATED, WRITTEN]
                .map(|contents| sheet_call(BOOK, contents, None))
                .into(),
        )
    }

    /// A transcript holding one committed result whose text is `content`.
    fn committed(content: &str) -> Vec<HistoryItem> {
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.to_owned(),
                content: content.to_owned(),
                is_error: false,
                output_ref: None,
            }],
            ..Message::default()
        };
        expand_message(&result, None)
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
        let versions = retraced(&committed(""), |call_id| {
            (call_id == CALL).then_some(&output)
        });

        assert_eq!(
            versions,
            BTreeMap::from([(BOOK.to_owned(), MediaHash::of(WRITTEN))])
        );
    }

    /// A run's calls in the order they began, as calls running at once leave them: the first
    /// began once the second had left the workbook changed, so it read that version and told
    /// nothing, while the second told what changed. A call on another workbook told what the
    /// result shows.
    fn begun_after_a_later_call_left() -> ToolOutput {
        code_run(vec![
            sheet_call(BOOK, WRITTEN, None),
            sheet_call(BOOK, WRITTEN, Some(UNTOLD)),
            sheet_call(OTHER_BOOK, CREATED, Some(TOLD)),
        ])
    }

    /// What one result showing only [`TOLD`] counts as seen.
    fn told_only() -> BTreeMap<String, MediaHash> {
        BTreeMap::from([(OTHER_BOOK.to_owned(), MediaHash::of(CREATED))])
    }

    /// A workbook counts nothing from a run whose result lacks what one of its calls on it told,
    /// not even a call that began before that one, while another workbook's calls still count.
    #[test]
    fn a_run_counts_nothing_of_a_workbook_whose_told_text_the_result_lacks() {
        let output = begun_after_a_later_call_left();

        let seen: BTreeMap<String, MediaHash> =
            seen_once_committed(&output, &|told| holds(TOLD, told))
                .into_iter()
                .map(|observed| (observed.path.to_owned(), observed.version.clone()))
                .collect();

        assert_eq!(seen, told_only());
    }

    /// A conversation taken back to a result counts what committing that result counted.
    #[test]
    fn a_retraced_result_counts_what_its_commit_counted() {
        let output = begun_after_a_later_call_left();
        let done = ToolDoneEvent {
            output: output.clone(),
            is_error: false,
            model_output: Some(TOLD.to_owned()),
            ..ToolDoneEvent::error(CALL.to_owned(), String::new())
        };

        let counted: BTreeMap<String, MediaHash> = History::default()
            .record_results(slice::from_ref(&done))
            .into_iter()
            .collect();
        let restored = retraced(&committed(&done.composed_model_output()), |_| Some(&output));

        assert_eq!(counted, told_only());
        assert_eq!(restored, counted);
    }
}
