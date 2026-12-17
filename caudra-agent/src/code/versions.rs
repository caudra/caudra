//! The version of each workbook and each drawing an agent last saw: what its next `sheet` call
//! merges against, and what a turn's start compares each file with. A session's record keeps its
//! main agent's.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::media::MediaHash;

use crate::agent::is_stand_in_result;
use crate::code::hosted::{holds, seen_once_committed};
use crate::types::ToolOutput;

/// How long after a file last changed a check of it counts: FAT keeps a file's time in steps of
/// two seconds, and a change within the step of a check could keep the file's size and time.
const RACY: Duration = Duration::from_secs(2);

/// The last version of each file by its canonical path, as a call's output names it, which is the
/// form a session's record keeps, every version seen of each, the only ones a handle may name, the
/// version a turn start found each file holding, which the next one does not read again while the
/// file keeps its size and modification time, the versions the engine refused to compare, and the
/// file the next turn start compares first.
#[derive(Clone, Default)]
pub struct SeenVersions(Arc<Mutex<Versions>>);

#[derive(Default)]
struct Versions {
    last: BTreeMap<String, MediaHash>,
    every: BTreeMap<String, BTreeSet<MediaHash>>,
    /// The version a turn start last found each file holding, and the file's stamp.
    checked: BTreeMap<String, (MediaHash, Stamp)>,
    /// The version of each file that a turn start told this agent the engine refused
    /// to compare with the version last seen.
    refused: BTreeMap<String, MediaHash>,
    /// The first file the last turn start left to compare.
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

impl SeenVersions {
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

    /// Whether `version` of the file at `path` was seen, last or before.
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

    /// Stops comparing the file at `path` with a version, until a call sees it again.
    pub fn forget(&self, path: &Path) {
        self.lock().last.remove(path.to_string_lossy().as_ref());
    }

    /// Sees each of `seen`, a path's version, in order, as a committed result's calls left them.
    pub fn see_all(&self, seen: Vec<(String, MediaHash)>) {
        for (path, version) in seen {
            self.see(Path::new(&path), version);
        }
    }

    /// Every file seen, with its version, in the order turn starts compare them: from the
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

    /// Has the next turn start compare first `next`, the first file this one left to
    /// compare, or, when it left none, the first by path.
    pub fn resume(&self, next: Option<&Path>) {
        self.lock().next = next.map(|path| path.to_string_lossy().into_owned());
    }

    /// Takes `versions` in place of the last version of each file, for each holder of this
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

    /// Takes `versions` in place of every last version seen, for each holder of these handles.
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
/// stored output. Each sheet result counts what its commit counted, as [`seen_once_committed`]
/// finds it from the result's text, and a stand-in the harness wrote for a result that never
/// reached the conversation counts nothing, though the call's output was kept as it finished. A
/// turn-start reminder leaves no output, so a change one reported after the file's last call
/// counts as unseen again.
pub fn retraced<'i, 'o>(
    transcript: impl IntoIterator<Item = &'i HistoryItem>,
    output: impl Fn(&str) -> Option<&'o ToolOutput>,
) -> FileVersions {
    let mut versions = FileVersions::default();
    for item in transcript {
        if let HistoryItemKind::ToolResult {
            call_id,
            content,
            is_error,
            ..
        } = &item.kind
            && !is_stand_in_result(content, *is_error)
            && let Some(output) = output(call_id)
        {
            for observed in seen_once_committed(output, &|told| holds(content, told)) {
                versions
                    .sheets
                    .insert(observed.path.to_owned(), observed.version.clone());
            }
            versions.retrace_drawings(output);
        }
    }
    versions
}

impl FileVersions {
    /// Keeps the version of each drawing call in `output`, in the order they ran: the call itself,
    /// a `code` run's hosted calls, or a batch's children.
    fn retrace_drawings(&mut self, output: &ToolOutput) {
        match output {
            ToolOutput::Drawing(drawing) => {
                self.drawings
                    .insert(drawing.path.clone(), drawing.media.sha256.clone());
            }
            ToolOutput::Code(run) => run
                .calls
                .iter()
                .filter_map(|call| call.hosted.as_ref()?.output.as_ref())
                .for_each(|output| self.retrace_drawings(output)),
            ToolOutput::Batch { entries, .. } => entries
                .iter()
                .filter_map(|entry| entry.output.as_ref())
                .for_each(|output| self.retrace_drawings(output)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use caudra_providers::{ContentBlock, Message, Role, expand_message};
    use test_case::test_case;

    use caudra_storage::media::StoredMedia;

    use super::*;
    use crate::agent::{CANCEL_MARKER, History, SHUTDOWN_MARKER, UNAVAILABLE_RESULT};
    use crate::code::drawing::edit::Change;
    use crate::code::drawing::{DrawingAction, DrawingOutput};
    use crate::code::output::{CodeCall, CodeOutput, HostedResult};
    use crate::code::sheet::SheetOutput;
    use crate::tools::{CODE_TOOL_NAME, ToolEffect};
    use crate::types::{BatchToolEntry, BatchToolStatus, ToolAccounting, ToolDoneEvent};

    const BOOK: &str = "/project/budget.xlsx";
    const DRAWING: &str = "/project/flow.excalidraw";
    const OTHER_BOOK: &str = "/project/forecast.xlsx";
    const CALL: &str = "code-call";
    const CREATED: &[u8] = b"created";
    const WRITTEN: &[u8] = b"written";
    const FIXED: &[u8] = b"fixed";
    const DRAWN: &[u8] = b"drawn";
    /// A step no call of a run took.
    const UNTAKEN: u64 = 7;
    /// What one call told and the result shows, and what another told that it does not.
    const TOLD: &str = "Q1!B2    1200 → 1350";
    const UNTOLD: &str = "Q1!C3    (empty) → 9";
    /// What later reads told as the other side changed the cell back, then again.
    const TOLD_BACK: &str = "Q1!B2    1350 → 1200";
    const TOLD_AGAIN: &str = "Q1!B2    1200 → 1500";

    /// A `code` run whose calls of `sheet` answered `outputs`, in the order the calls began.
    fn code_run(outputs: Vec<SheetOutput>) -> ToolOutput {
        ToolOutput::Code(CodeOutput {
            calls: outputs
                .into_iter()
                .map(|output| CodeCall {
                    hosted: Some(Box::new(HostedResult {
                        output: Some(ToolOutput::Sheet(output)),
                        ..HostedResult::default()
                    })),
                    ..CodeCall::default()
                })
                .collect(),
            ..CodeOutput::default()
        })
    }

    /// A `code` run whose snippet created the workbook, then wrote to it.
    fn created_then_written() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
        ])
    }

    /// A `code` run whose snippet created the workbook, drew, then wrote to the workbook.
    fn created_drawn_then_written() -> ToolOutput {
        let ToolOutput::Code(mut run) = created_then_written() else {
            unreachable!("created_then_written is a code run");
        };
        let drawn = DrawingOutput::of(
            DrawingAction::Add,
            DRAWING.to_owned(),
            StoredMedia {
                sha256: MediaHash::of(DRAWN),
                bytes: DRAWN.len() as u64,
                width: None,
                height: None,
            },
            &Change::default(),
            String::new(),
        );
        run.calls.insert(
            1,
            CodeCall {
                hosted: Some(Box::new(HostedResult {
                    output: Some(ToolOutput::Drawing(drawn)),
                    ..HostedResult::default()
                })),
                ..CodeCall::default()
            },
        );
        ToolOutput::Code(run)
    }

    /// A transcript holding one result of [`CALL`] whose text is `content`.
    fn transcript(content: &str, is_error: bool) -> Vec<HistoryItem> {
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.to_owned(),
                content: content.to_owned(),
                is_error,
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

    #[test_case(created_drawn_then_written() ; "a_code_run")]
    #[test_case(in_a_batch(created_drawn_then_written()) ; "a_code_run_in_a_batch")]
    fn each_file_retraces_to_the_version_its_last_call_left(output: ToolOutput) {
        let versions = retraced(&transcript("", false), |call_id| {
            (call_id == CALL).then_some(&output)
        });

        assert_eq!(
            versions,
            FileVersions {
                sheets: BTreeMap::from([(BOOK.to_owned(), MediaHash::of(WRITTEN))]),
                drawings: BTreeMap::from([(DRAWING.to_owned(), MediaHash::of(DRAWN))]),
            }
        );
    }

    /// A call whose result never reached the conversation counts nothing, though the session kept
    /// its output as it finished: no commit counted the stand-in the harness closed it with.
    #[test_case(CANCEL_MARKER ; "a_cancel")]
    #[test_case(SHUTDOWN_MARKER ; "a_shutdown")]
    #[test_case(UNAVAILABLE_RESULT ; "a_repaired_transcript")]
    fn a_call_closed_with_a_stand_in_retraces_to_nothing(stand_in: &str) {
        let output = created_drawn_then_written();

        let versions = retraced(&transcript(stand_in, true), |_| Some(&output));

        assert_eq!(versions, FileVersions::default());
    }

    /// A run's calls in the order they began, as calls running at once leave them: the first
    /// compared the file with the version the second had left changed, and told nothing, while
    /// the second told what changed. A call on another workbook told what the result shows.
    fn begun_after_a_later_call_left() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
            SheetOutput::left(BOOK, WRITTEN, Some(UNTOLD)).at(0),
            SheetOutput::left(OTHER_BOOK, CREATED, Some(TOLD)).at(2),
        ])
    }

    /// A run that first opened a workbook it had not seen, then, once the other side changed it,
    /// told what changed since that version, which the result does not show.
    fn first_seen_then_untold() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, Some(UNTOLD))
                .at(1)
                .following(0),
        ])
    }

    /// A run whose calls each began before the one they started from: the first wrote over what
    /// the second left, which wrote over what the third left.
    fn each_begun_before_the_one_it_started_from() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, FIXED, None).at(2).following(1),
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
            SheetOutput::left(BOOK, CREATED, None).at(0),
        ])
    }

    /// A run that opened the workbook, then began an edit and a read at once. The read left the
    /// version it opened before the edit took the file, so the edit followed the read.
    fn an_edit_begun_before_a_read_that_left_first() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, None).at(2).following(1),
            SheetOutput::left(BOOK, CREATED, None).at(1).following(0),
        ])
    }

    /// The same run, its edit leaving the file before the read, which then read what it left.
    fn an_edit_that_left_before_a_read() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
            SheetOutput::left(BOOK, WRITTEN, None).at(2).following(1),
        ])
    }

    /// What committing `output` in a result whose text shows only `shown` counts as seen, and
    /// what a conversation taken back to that result counts.
    fn seen_once(
        output: &ToolOutput,
        shown: &str,
    ) -> (BTreeMap<String, MediaHash>, BTreeMap<String, MediaHash>) {
        let done = ToolDoneEvent {
            output: output.clone(),
            is_error: false,
            model_output: Some(shown.to_owned()),
            ..ToolDoneEvent::error(CALL.to_owned(), String::new())
        };
        let versions = SeenVersions::default();
        versions.see_all(History::default().record_results(slice::from_ref(&done)));
        let restored = retraced(&transcript(&done.composed_model_output(), false), |_| {
            Some(output)
        });
        (versions.stored(), restored.sheets)
    }

    /// A call counts once the result shows what it told and, when it compared the file with the
    /// version an earlier call of its run left, once that call counts, whatever order the calls
    /// began in. A conversation taken back to the result counts the same.
    #[test_case(begun_after_a_later_call_left(), &[(OTHER_BOOK, CREATED)] ; "a_call_after_a_version_only_an_untold_call_left")]
    #[test_case(first_seen_then_untold(), &[(BOOK, CREATED)] ; "a_workbook_first_seen_then_untold")]
    #[test_case(
        code_run(vec![
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
            SheetOutput::left(BOOK, CREATED, None).at(0),
        ]),
        &[(BOOK, WRITTEN)] ;
        "a_call_begun_before_the_one_it_started_from"
    )]
    #[test_case(each_begun_before_the_one_it_started_from(), &[(BOOK, FIXED)] ; "a_chain_begun_in_reverse")]
    #[test_case(an_edit_begun_before_a_read_that_left_first(), &[(BOOK, WRITTEN)] ; "an_edit_and_a_read_the_read_leaving_first")]
    #[test_case(an_edit_that_left_before_a_read(), &[(BOOK, WRITTEN)] ; "an_edit_and_a_read_the_edit_leaving_first")]
    #[test_case(
        code_run(vec![
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(UNTAKEN),
            SheetOutput::left(OTHER_BOOK, CREATED, Some(TOLD)).at(0),
        ]),
        &[(OTHER_BOOK, CREATED)] ;
        "a_step_no_call_took"
    )]
    #[test_case(code_run(vec![SheetOutput::left(BOOK, WRITTEN, None).at(0).following(0)]), &[] ; "a_call_following_its_own_step")]
    #[test_case(
        code_run(vec![
            SheetOutput::left(OTHER_BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, None).at(1).following(0),
        ]),
        &[(OTHER_BOOK, CREATED)] ;
        "a_step_on_another_workbook"
    )]
    #[test_case(
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None),
            SheetOutput::left(BOOK, WRITTEN, None),
        ]),
        &[(BOOK, WRITTEN)] ;
        "calls_without_steps_in_the_order_they_began"
    )]
    fn a_result_counts_each_call_after_the_counted_call_it_follows(
        output: ToolOutput,
        seen: &[(&str, &[u8])],
    ) {
        let seen: BTreeMap<String, MediaHash> = seen
            .iter()
            .map(|(path, contents)| ((*path).to_owned(), MediaHash::of(contents)))
            .collect();

        let (counted, restored) = seen_once(&output, TOLD);

        assert_eq!(counted, seen);
        assert_eq!(restored, seen);
    }

    /// Four reads of a workbook the other side changed between them, each telling what changed
    /// since the read before it: the first version, another, the first again, and a third.
    fn read_four_times() -> ToolOutput {
        code_run(vec![
            SheetOutput::left(BOOK, CREATED, None).at(0),
            SheetOutput::left(BOOK, WRITTEN, Some(TOLD))
                .at(1)
                .following(0),
            SheetOutput::left(BOOK, CREATED, Some(TOLD_BACK))
                .at(2)
                .following(1),
            SheetOutput::left(BOOK, FIXED, Some(TOLD_AGAIN))
                .at(3)
                .following(2),
        ])
    }

    /// A run that left one version twice counts each call through the call it follows, never
    /// through another that left the same version: a call counts only while every call before it
    /// in its chain told what the result shows.
    #[test_case(&[TOLD, TOLD_BACK, TOLD_AGAIN], FIXED ; "every_text_shown")]
    #[test_case(&[TOLD, TOLD_AGAIN], WRITTEN ; "the_third_text_cut")]
    #[test_case(&[TOLD_BACK, TOLD_AGAIN], CREATED ; "the_second_text_cut")]
    fn a_version_left_twice_counts_through_the_call_each_follows(shown: &[&str], seen: &[u8]) {
        let seen = BTreeMap::from([(BOOK.to_owned(), MediaHash::of(seen))]);

        let (counted, restored) = seen_once(&read_four_times(), &shown.join("\n"));

        assert_eq!(counted, seen);
        assert_eq!(restored, seen);
    }
}
