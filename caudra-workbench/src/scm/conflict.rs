//! A conflicted path read as a three-way merge: the regions each side changed,
//! what the reader accepted in each conflict, and the result that makes.
//!
//! The tab is one column. Each conflict shows its Current and Incoming lines
//! and the Result it takes now, while a change only one side made is merged
//! already. A side that is not text, or that deleted the file, is never merged
//! line by line: the conflict is settled by keeping one side whole.

use std::ops::Range;
use std::slice;

use caudra_diff::{Merge, MergeRegion, RegionKind, Take};
use caudra_files::scm::engine::ConflictRead;

use super::diff::{DiffRow, MAX_HIGHLIGHT_LINES, colours_at, parsed_lines, side_colours, windows};
use super::repo::{ConflictKind, ConflictSides, Expected, Resolution, WorkingResult};
use crate::editor::DiffKind;

pub(crate) const CURRENT: &str = "Current";
pub(crate) const INCOMING: &str = "Incoming";
pub(crate) const RESULT: &str = "Result";
const HEADER_OPEN: &str = "@@ ";
const HEADER_CLOSE: &str = " @@";
const SEPARATOR: &str = " \u{b7} ";
pub(crate) const UNRESOLVED: &str = "unresolved";
const ACCEPTED_CURRENT: &str = "accepted current";
const ACCEPTED_INCOMING: &str = "accepted incoming";
const ACCEPTED_CURRENT_FIRST: &str = "accepted current, then incoming";
const ACCEPTED_INCOMING_FIRST: &str = "accepted incoming, then current";
const MERGES_CLEANLY: &str = "no conflicts: every change merges cleanly";
const CONFLICT: &str = "conflict";
const CONFLICTS: &str = "conflicts";
const CONFLICT_HEADING: &str = "Conflict";
const NO_LINES: &str = "no lines";
const UNCHANGED_LINES: &str = "unchanged lines";
pub(crate) const HAND_RESOLVED: &str =
    "the file on disk has no conflict markers left, and resolving here replaces it";
pub(crate) const DELETED: &str = "deleted the file";
const NOT_TEXT: &str = "not text";
const DELETED_BY_CURRENT: &str = "Current deleted the file and Incoming changed it";
const DELETED_BY_INCOMING: &str = "Current changed the file and Incoming deleted it";
const BOTH_NOT_TEXT: &str = "The sides are not text";
pub(crate) const SETTLE_WHOLE: &str = "keep one side, or delete the file";
/// How git opens a conflict it wrote into the file.
const MARKER: &[u8] = b"<<<<<<<";
const LINE_END: [char; 2] = ['\n', '\r'];
/// Unchanged lines kept beside a change, the rest of the run folded away.
const CONTEXT: usize = 3;

/// What a key asks a conflict to take. The two sides toggle like checkboxes,
/// so accepting both one at a time keeps them in the order they were picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accept {
    Current,
    Incoming,
    Both,
}

pub struct Resolver {
    relative: String,
    sides: ConflictSides,
    /// `None` for a conflict settled whole, which has no regions.
    merge: Option<Merge>,
    /// What each conflict region takes, in order: `None` until accepted.
    takes: Vec<Option<Take>>,
    expected: Expected,
    /// The file on disk holds no conflict markers, so it was settled by hand
    /// and a resolution from here replaces that work.
    hand_resolved: bool,
}

impl Resolver {
    /// The conflict at `relative` the git engine read, merged there, and `on_disk`, the file a
    /// resolution replaces.
    pub fn new(relative: String, read: ConflictRead, on_disk: Option<WorkingResult>) -> Self {
        let ConflictRead { sides, merge } = read;
        let conflicts = merge.as_ref().map_or(0, |merge| {
            merge
                .regions
                .iter()
                .filter(|region| region.kind == RegionKind::Conflict)
                .count()
        });
        let hand_resolved = merge.is_some()
            && on_disk
                .as_ref()
                .is_some_and(|file| !has_markers(&file.bytes));
        Self {
            relative,
            expected: Expected {
                stage_ids: sides.stages.clone(),
                result_hash: on_disk.map(|file| file.hash),
            },
            sides,
            merge,
            takes: vec![None; conflicts],
            hand_resolved,
        }
    }

    pub fn relative(&self) -> &str {
        &self.relative
    }

    pub fn expected(&self) -> &Expected {
        &self.expected
    }

    /// Whether the sides merge line by line rather than being kept whole.
    pub fn is_text(&self) -> bool {
        self.merge.is_some()
    }

    pub fn unresolved(&self) -> usize {
        self.takes.iter().filter(|take| take.is_none()).count()
    }

    pub fn accept(&mut self, conflict: usize, accept: Accept) {
        if let Some(take) = self.takes.get_mut(conflict) {
            *take = toggled(*take, accept);
        }
    }

    /// The merged text, once every conflict has taken something.
    pub fn resolution(&self) -> Option<Resolution> {
        let merge = self.merge.as_ref()?;
        (self.unresolved() == 0).then(|| Resolution::Contents(self.result(merge)))
    }

    pub fn rows(&self) -> Vec<DiffRow> {
        let mut rows = Rows {
            path: &self.relative,
            rows: Vec::new(),
            parsed: 0,
        };
        match &self.merge {
            Some(merge) => self.merged(merge, &mut rows),
            None => self.chooser(&mut rows),
        }
        rows.rows
    }

    fn texts(&self) -> (&str, &str, &str) {
        (
            self.sides.base.as_deref().unwrap_or_default(),
            self.sides.current.as_deref().unwrap_or_default(),
            self.sides.incoming.as_deref().unwrap_or_default(),
        )
    }

    /// The text every region makes now, the base standing in for a conflict
    /// nothing was accepted in yet.
    fn result(&self, merge: &Merge) -> String {
        let (base, current, incoming) = self.texts();
        let mut takes = self.takes.iter();
        merge.compose(base, current, incoming, |region| match region.kind {
            RegionKind::Conflict => takes.next().copied().flatten().unwrap_or(Take::Base),
            kind => kind.taken(),
        })
    }

    fn merged(&self, merge: &Merge, rows: &mut Rows) {
        let (_, current, incoming) = self.texts();
        let result = self.result(merge);
        let texts = Texts {
            current: Text::new(current),
            incoming: Text::new(incoming),
            result: Text::new(&result),
        };
        rows.header(summary(self.takes.len(), self.unresolved()), None);
        if self.hand_resolved {
            rows.header(HAND_RESOLVED.to_owned(), None);
        }
        let last = merge.regions.len().saturating_sub(1);
        let mut conflicts = self.takes.iter().copied().enumerate();
        let mut at = 0;
        for (index, region) in merge.regions.iter().enumerate() {
            let (conflict, take) = match region.kind {
                RegionKind::Conflict => conflicts
                    .next()
                    .map_or((None, None), |(conflict, take)| (Some(conflict), take)),
                kind => (None, Some(kind.taken())),
            };
            let taken = at..at + region.taken_lines(take.unwrap_or(Take::Base));
            at = taken.end;
            match (region.kind, conflict) {
                (RegionKind::Unchanged, _) => {
                    rows.unchanged(&texts.result, taken, index == 0, index == last);
                }
                (_, Some(conflict)) => {
                    self.conflict(rows, &texts, region, (conflict, take), taken);
                }
                _ => {
                    let block =
                        rows.block(&texts.result, taken, DiffKind::Added, Gutter::Result, None);
                    rows.rows.extend(block);
                }
            }
        }
    }

    fn conflict(
        &self,
        rows: &mut Rows,
        texts: &Texts,
        region: &MergeRegion,
        (conflict, take): (usize, Option<Take>),
        taken: Range<usize>,
    ) {
        let tag = Some(conflict);
        let labels = &self.sides.labels;
        rows.header(
            format!(
                "{CONFLICT_HEADING} {} of {}{SEPARATOR}{}",
                conflict + 1,
                self.takes.len(),
                state(take)
            ),
            tag,
        );
        rows.section(
            heading(CURRENT, labels.current.as_deref()),
            &texts.current,
            region.ours.clone(),
            (DiffKind::Context, Gutter::Side),
            tag,
        );
        rows.section(
            heading(INCOMING, labels.incoming.as_deref()),
            &texts.incoming,
            region.theirs.clone(),
            (DiffKind::Context, Gutter::Side),
            tag,
        );
        let kind = match take {
            Some(_) => DiffKind::Added,
            None => DiffKind::Removed,
        };
        rows.section(
            RESULT.to_owned(),
            &texts.result,
            taken,
            (kind, Gutter::Result),
            tag,
        );
    }

    /// A conflict settled whole: why, then what each side holds.
    fn chooser(&self, rows: &mut Rows) {
        let dilemma = match self.sides.kind {
            ConflictKind::DeletedByUs => DELETED_BY_CURRENT,
            ConflictKind::DeletedByThem => DELETED_BY_INCOMING,
            ConflictKind::Binary | ConflictKind::Text | ConflictKind::AddedByBoth => BOTH_NOT_TEXT,
        };
        rows.header(format!("{dilemma}: {SETTLE_WHOLE}"), None);
        let (sides, stages) = (&self.sides, &self.sides.stages);
        for (side, label, staged, text) in [
            (
                CURRENT,
                &sides.labels.current,
                stages.current.is_some(),
                &sides.current,
            ),
            (
                INCOMING,
                &sides.labels.incoming,
                stages.incoming.is_some(),
                &sides.incoming,
            ),
        ] {
            let heading = heading(side, label.as_deref());
            match (text, staged) {
                (Some(text), _) => {
                    let text = Text::new(text);
                    let lines = 0..text.lines.len();
                    rows.section(
                        heading,
                        &text,
                        lines,
                        (DiffKind::Context, Gutter::Side),
                        None,
                    );
                }
                (None, false) => rows.header(format!("{heading}{SEPARATOR}{DELETED}"), None),
                (None, true) => rows.header(format!("{heading}{SEPARATOR}{NOT_TEXT}"), None),
            }
        }
    }
}

/// What a conflict takes once `accept` is pressed on it.
fn toggled(take: Option<Take>, accept: Accept) -> Option<Take> {
    match (accept, take) {
        (Accept::Both, Some(Take::OursThenTheirs)) => None,
        (Accept::Both, _) => Some(Take::OursThenTheirs),
        (Accept::Current, None | Some(Take::Base)) => Some(Take::Ours),
        (Accept::Current, Some(Take::Ours)) => None,
        (Accept::Current, Some(Take::Theirs)) => Some(Take::TheirsThenOurs),
        (Accept::Current, Some(Take::OursThenTheirs | Take::TheirsThenOurs)) => Some(Take::Theirs),
        (Accept::Incoming, None | Some(Take::Base)) => Some(Take::Theirs),
        (Accept::Incoming, Some(Take::Theirs)) => None,
        (Accept::Incoming, Some(Take::Ours)) => Some(Take::OursThenTheirs),
        (Accept::Incoming, Some(Take::OursThenTheirs | Take::TheirsThenOurs)) => Some(Take::Ours),
    }
}

fn state(take: Option<Take>) -> &'static str {
    match take {
        None | Some(Take::Base) => UNRESOLVED,
        Some(Take::Ours) => ACCEPTED_CURRENT,
        Some(Take::Theirs) => ACCEPTED_INCOMING,
        Some(Take::OursThenTheirs) => ACCEPTED_CURRENT_FIRST,
        Some(Take::TheirsThenOurs) => ACCEPTED_INCOMING_FIRST,
    }
}

fn summary(conflicts: usize, unresolved: usize) -> String {
    let noun = match conflicts {
        0 => return MERGES_CLEANLY.to_owned(),
        1 => CONFLICT,
        _ => CONFLICTS,
    };
    format!("{conflicts} {noun}{SEPARATOR}{unresolved} {UNRESOLVED}")
}

fn heading(side: &str, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{side} ({label})"),
        None => side.to_owned(),
    }
}

fn has_markers(bytes: &[u8]) -> bool {
    bytes
        .split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(MARKER))
}

/// A text and its lines, each keeping its terminator the way the merge counts
/// them.
struct Text<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
}

impl<'a> Text<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            lines: text.split_inclusive('\n').collect(),
        }
    }
}

struct Texts<'a> {
    current: Text<'a>,
    incoming: Text<'a>,
    result: Text<'a>,
}

/// Which gutter column numbers a block: the side its lines come from, or the
/// merged file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gutter {
    Side,
    Result,
}

struct Rows<'a> {
    path: &'a str,
    rows: Vec<DiffRow>,
    /// Lines parsed for colour so far, which stops at the same budget a diff
    /// tab keeps.
    parsed: usize,
}

impl Rows<'_> {
    fn header(&mut self, text: String, conflict: Option<usize>) {
        self.rows.push(DiffRow {
            text: format!("{HEADER_OPEN}{text}{HEADER_CLOSE}"),
            kind: DiffKind::Header,
            conflict,
            ..DiffRow::default()
        });
    }

    fn section(
        &mut self,
        heading: String,
        text: &Text,
        lines: Range<usize>,
        (kind, gutter): (DiffKind, Gutter),
        conflict: Option<usize>,
    ) {
        let heading = match lines.is_empty() {
            true => format!("{heading}{SEPARATOR}{NO_LINES}"),
            false => heading,
        };
        self.header(heading, conflict);
        let block = self.block(text, lines, kind, gutter, conflict);
        self.rows.extend(block);
    }

    /// A run neither side changed, folded down to the lines next to the
    /// changes around it.
    fn unchanged(&mut self, text: &Text, lines: Range<usize>, first: bool, last: bool) {
        let mut block = self.block(text, lines, DiffKind::Context, Gutter::Result, None);
        let lead = if first { 0 } else { CONTEXT };
        let tail = if last { 0 } else { CONTEXT };
        if block.len() > lead + tail + 1 {
            let folded: Vec<DiffRow> = block.drain(lead..block.len() - tail).collect();
            block.insert(
                lead,
                DiffRow {
                    text: format!("{} {UNCHANGED_LINES}", folded.len()),
                    kind: DiffKind::Folded,
                    folded,
                    ..DiffRow::default()
                },
            );
        }
        self.rows.extend(block);
    }

    fn block(
        &mut self,
        text: &Text,
        lines: Range<usize>,
        kind: DiffKind,
        gutter: Gutter,
        conflict: Option<usize>,
    ) -> Vec<DiffRow> {
        if lines.is_empty() {
            return Vec::new();
        }
        let numbers = lines.start + 1..lines.end + 1;
        let windows = windows(slice::from_ref(&numbers));
        self.parsed += parsed_lines(&windows);
        let colours = (self.parsed <= MAX_HIGHLIGHT_LINES)
            .then(|| side_colours(self.path, text.text, &windows));
        text.lines[lines]
            .iter()
            .zip(numbers)
            .map(|(line, number)| DiffRow {
                text: line.trim_end_matches(LINE_END).to_owned(),
                kind,
                before: (gutter == Gutter::Side).then_some(number),
                after: (gutter == Gutter::Result).then_some(number),
                segments: colours
                    .as_ref()
                    .map_or_else(Vec::new, |colours| colours_at(colours, number)),
                conflict,
                ..DiffRow::default()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        Accept, DELETED, HAND_RESOLVED, Resolver, SETTLE_WHOLE, UNCHANGED_LINES, UNRESOLVED,
        toggled,
    };
    use crate::editor::DiffKind;
    use crate::scm::diff::DiffRow;
    use crate::scm::repo::{
        ConflictKind, ConflictLabels, ConflictSides, ConflictStages, Resolution, WorkingResult,
    };
    use caudra_diff::{Take, merge3};
    use caudra_files::scm::engine::ConflictRead;

    const PATH: &str = "x.txt";
    const BRANCH: &str = "feature";
    const STAGE_ID: &str = "0123456789abcdef";
    const HASH: &str = "fedcba9876543210";
    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
    const CURRENT: &str = "a\nb-current\nc\nd\ne\nf\ng\nh-current\ni\nj\n";
    const INCOMING: &str = "a\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-incoming\ni\nj\n";
    const MARKED: &str = "a\n<<<<<<< HEAD\nb-current\n=======\nb-incoming\n>>>>>>> feature\n";
    const LONG_RUN: usize = 20;
    const WRONG_TOGGLE: &str = "the sides toggle like checkboxes, kept in the order picked";
    const WRONG_RESULT: &str = "the result must take what each conflict accepted";
    const RESOLVED_EARLY: &str = "a conflict nothing was accepted in leaves no result to write";
    const WRONG_ROWS: &str = "each conflict shows current, incoming and the result it takes";
    const NOT_FOLDED: &str = "a long unchanged run folds down to the lines beside the changes";
    const NO_NOTE: &str = "a file settled by hand says that resolving here replaces it";
    const NOT_CHOOSER: &str = "a conflict settled whole says which side deleted the file";
    const MERGED_AGAIN: &str =
        "the resolver merged the sides again instead of taking the engine's merge";

    fn sides(kind: ConflictKind, current: Option<&str>, incoming: Option<&str>) -> ConflictSides {
        let stage = |text: Option<&str>| text.map(|_| STAGE_ID.to_owned());
        ConflictSides {
            kind,
            base: Some(BASE.to_owned()),
            current: current.map(str::to_owned),
            incoming: incoming.map(str::to_owned),
            stages: ConflictStages {
                base: Some(STAGE_ID.to_owned()),
                current: stage(current),
                incoming: stage(incoming),
            },
            labels: ConflictLabels {
                incoming: Some(BRANCH.to_owned()),
                ..ConflictLabels::default()
            },
        }
    }

    /// `sides` as the git engine reads them, merged there when both are text.
    fn read(sides: ConflictSides) -> ConflictRead {
        let merge = match (sides.kind.is_text(), &sides.current, &sides.incoming) {
            (true, Some(current), Some(incoming)) => Some(merge3(
                sides.base.as_deref().unwrap_or_default(),
                current,
                incoming,
            )),
            _ => None,
        };
        ConflictRead { sides, merge }
    }

    fn on_disk(text: &str) -> Option<WorkingResult> {
        Some(WorkingResult {
            bytes: text.as_bytes().to_vec(),
            hash: HASH.to_owned(),
        })
    }

    fn resolver() -> Resolver {
        Resolver::new(
            PATH.to_owned(),
            read(sides(ConflictKind::Text, Some(CURRENT), Some(INCOMING))),
            on_disk(MARKED),
        )
    }

    fn texts(rows: &[DiffRow], conflict: usize) -> Vec<(String, DiffKind)> {
        rows.iter()
            .filter(|row| row.conflict == Some(conflict))
            .map(|row| (row.text.clone(), row.kind))
            .collect()
    }

    fn header(text: &str) -> (String, DiffKind) {
        (format!("@@ {text} @@"), DiffKind::Header)
    }

    fn line(text: &str, kind: DiffKind) -> (String, DiffKind) {
        (text.to_owned(), kind)
    }

    #[test_case(None, Accept::Current, Some(Take::Ours) ; "current")]
    #[test_case(None, Accept::Incoming, Some(Take::Theirs) ; "incoming")]
    #[test_case(None, Accept::Both, Some(Take::OursThenTheirs) ; "both")]
    #[test_case(Some(Take::Ours), Accept::Current, None ; "current again clears it")]
    #[test_case(Some(Take::Theirs), Accept::Incoming, None ; "incoming again clears it")]
    #[test_case(Some(Take::OursThenTheirs), Accept::Both, None ; "both again clears it")]
    #[test_case(Some(Take::Ours), Accept::Incoming, Some(Take::OursThenTheirs) ; "incoming after current")]
    #[test_case(Some(Take::Theirs), Accept::Current, Some(Take::TheirsThenOurs) ; "current after incoming")]
    #[test_case(Some(Take::TheirsThenOurs), Accept::Current, Some(Take::Theirs) ; "unticking current keeps incoming")]
    #[test_case(Some(Take::OursThenTheirs), Accept::Incoming, Some(Take::Ours) ; "unticking incoming keeps current")]
    #[test_case(Some(Take::Theirs), Accept::Both, Some(Take::OursThenTheirs) ; "both over one side")]
    fn the_sides_toggle_like_checkboxes(
        take: Option<Take>,
        accept: Accept,
        expected: Option<Take>,
    ) {
        assert_eq!(toggled(take, accept), expected, "{WRONG_TOGGLE}");
    }

    #[test_case(Accept::Current, "a\nb-current\nc\nd\ne-incoming\nf\ng\nh-current\ni\nj\n" ; "current")]
    #[test_case(Accept::Incoming, "a\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-incoming\ni\nj\n" ; "incoming")]
    #[test_case(Accept::Both, "a\nb-current\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-current\nh-incoming\ni\nj\n" ; "both")]
    fn every_conflict_accepted_makes_the_result(accept: Accept, expected: &str) {
        let mut resolver = resolver();
        resolver.accept(0, accept);
        assert_eq!(resolver.resolution(), None, "{RESOLVED_EARLY}");

        resolver.accept(1, accept);

        assert_eq!(resolver.unresolved(), 0, "{WRONG_RESULT}");
        assert_eq!(
            resolver.resolution(),
            Some(Resolution::Contents(expected.to_owned())),
            "{WRONG_RESULT}"
        );
    }

    #[test]
    fn a_conflict_shows_both_sides_and_the_result_it_takes() {
        let mut resolver = resolver();
        let unresolved = texts(&resolver.rows(), 0);
        resolver.accept(0, Accept::Incoming);
        let accepted = texts(&resolver.rows(), 0);

        assert_eq!(
            unresolved,
            vec![
                header(&format!("Conflict 1 of 2 \u{b7} {UNRESOLVED}")),
                header("Current"),
                line("b-current", DiffKind::Context),
                header(&format!("Incoming ({BRANCH})")),
                line("b-incoming", DiffKind::Context),
                header("Result"),
                line("b", DiffKind::Removed),
            ],
            "{WRONG_ROWS}"
        );
        assert_eq!(
            [accepted[0].clone(), accepted[6].clone()],
            [
                header("Conflict 1 of 2 \u{b7} accepted incoming"),
                line("b-incoming", DiffKind::Added),
            ],
            "{WRONG_ROWS}"
        );
    }

    #[test]
    fn a_change_only_one_side_made_is_merged_already() {
        let rows = resolver().rows();
        let merged = rows
            .iter()
            .find(|row| row.text == "e-incoming")
            .expect(WRONG_ROWS);

        assert_eq!(
            (merged.kind, merged.conflict, merged.after),
            (DiffKind::Added, None, Some(5)),
            "{WRONG_ROWS}"
        );
    }

    #[test_case(0, 0 ; "a run that opens the file keeps only its end")]
    #[test_case(LONG_RUN, 3 ; "a run between changes keeps both ends")]
    fn a_long_unchanged_run_folds(at: usize, kept_before: usize) {
        let lines: Vec<String> = (0..LONG_RUN * 2)
            .map(|index| format!("{index}\n"))
            .collect();
        let base = lines.concat();
        let edit = |text: &str| {
            let mut edited = lines.clone();
            edited[at] = format!("{text}\n");
            edited.concat()
        };
        let mut sides = sides(
            ConflictKind::Text,
            Some(&edit("ours")),
            Some(&edit("theirs")),
        );
        sides.base = Some(base);
        let rows = Resolver::new(PATH.to_owned(), read(sides), None).rows();
        let folds: Vec<&DiffRow> = rows
            .iter()
            .filter(|row| row.kind == DiffKind::Folded)
            .collect();
        let first = rows
            .iter()
            .position(|row| row.conflict.is_some())
            .expect(WRONG_ROWS);

        let before = rows[1..first]
            .iter()
            .filter(|row| row.kind == DiffKind::Context)
            .count();
        assert_eq!(before, kept_before, "{NOT_FOLDED}");
        assert!(
            folds
                .iter()
                .all(|row| row.text.ends_with(UNCHANGED_LINES) && row.folded.len() > 1),
            "{NOT_FOLDED}"
        );
        assert_eq!(
            rows.last().map(|row| row.kind),
            Some(DiffKind::Folded),
            "{NOT_FOLDED}"
        );
    }

    #[test]
    fn a_resolver_takes_the_merge_the_engine_read_and_merges_nothing_itself() {
        let read = ConflictRead {
            merge: None,
            ..read(sides(ConflictKind::Text, Some(CURRENT), Some(INCOMING)))
        };

        let resolver = Resolver::new(PATH.to_owned(), read, on_disk(MARKED));

        assert!(!resolver.is_text(), "{MERGED_AGAIN}");
        assert_eq!(resolver.unresolved(), 0, "{MERGED_AGAIN}");
    }

    #[test_case(MARKED, false ; "markers left")]
    #[test_case(CURRENT, true ; "settled by hand")]
    fn a_file_settled_by_hand_is_flagged(on: &str, flagged: bool) {
        let resolver = Resolver::new(
            PATH.to_owned(),
            read(sides(ConflictKind::Text, Some(CURRENT), Some(INCOMING))),
            on_disk(on),
        );

        assert_eq!(
            resolver
                .rows()
                .iter()
                .any(|row| row.text.contains(HAND_RESOLVED)),
            flagged,
            "{NO_NOTE}"
        );
    }

    #[test_case(ConflictKind::DeletedByUs, None, Some(INCOMING), "Current" ; "deleted by current")]
    #[test_case(ConflictKind::DeletedByThem, Some(CURRENT), None, "Incoming" ; "deleted by incoming")]
    fn a_deleted_side_is_settled_whole(
        kind: ConflictKind,
        current: Option<&str>,
        incoming: Option<&str>,
        deleted: &str,
    ) {
        let resolver = Resolver::new(PATH.to_owned(), read(sides(kind, current, incoming)), None);
        let rows = resolver.rows();
        let headers: Vec<&str> = rows
            .iter()
            .filter(|row| row.kind == DiffKind::Header)
            .map(|row| row.text.as_str())
            .collect();

        assert!(!resolver.is_text(), "{NOT_CHOOSER}");
        assert_eq!(resolver.resolution(), None, "{NOT_CHOOSER}");
        assert!(headers[0].contains(SETTLE_WHOLE), "{NOT_CHOOSER}");
        assert!(
            headers
                .iter()
                .any(|header| header.starts_with(&format!("@@ {deleted}"))
                    && header.contains(DELETED)),
            "{NOT_CHOOSER}: {headers:?}"
        );
    }
}
