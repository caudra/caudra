//! A conflicted path as git's merge stages describe it: what each side did to
//! the base they share, one section each, with the hunks that collide marked.
//!
//! Each section is an ordinary diff against the base, so a reader gets the
//! same scope headers, moves and emphasis a change of one side would show.

use std::ops::Range;
use std::path::Path;

use caudra_diff::{Diff as ComputedDiff, DiffHunk, DiffLine, diff};

use super::diff::{Diff, rendered};
use super::repo::{ConflictKind, ConflictSides};
use crate::editor::DiffKind;

const OURS: &str = "ours";
pub(crate) const THEIRS: &str = "theirs";
pub(crate) const AGAINST_BASE: &str = "vs base";
const DELETED: &str = "deleted the file";
const CONFLICTS_WITH_OURS: &str = "conflicts with ours";
pub(crate) const CONFLICTS_WITH_THEIRS: &str = "conflicts with theirs";
const BINARY: &str = "both sides changed this binary file";

/// The runs of base lines one hunk changed. A line only inserted is an empty
/// range at the base line it went in above.
type Spans = Vec<Range<usize>>;

/// Ours against the base, then theirs against the base. A side with no stage
/// deleted the file, and a conflict with no base is two sides adding the same
/// path, read against an empty file.
pub fn sections(path: &str, sides: &ConflictSides, language: Option<&Path>) -> Diff {
    let mut rows = Diff::default();
    if sides.kind == ConflictKind::Binary {
        rows.push(BINARY.to_owned(), DiffKind::Header);
        return rows;
    }
    let base = sides.base.as_deref().unwrap_or_default();
    let against_base = |text: &str| diff(language, base, text);
    let ours = sides
        .current
        .as_deref()
        .map(|text| (text, against_base(text)));
    let theirs = sides
        .incoming
        .as_deref()
        .map(|text| (text, against_base(text)));
    let (ours_spans, theirs_spans) = (changed(ours.as_ref(), base), changed(theirs.as_ref(), base));

    section(
        &mut rows,
        path,
        base,
        heading(OURS, sides.labels.current.as_deref()),
        ours,
        &clashes(&ours_spans, &theirs_spans, CONFLICTS_WITH_THEIRS),
    );
    section(
        &mut rows,
        path,
        base,
        heading(THEIRS, sides.labels.incoming.as_deref()),
        theirs,
        &clashes(&theirs_spans, &ours_spans, CONFLICTS_WITH_OURS),
    );
    rows
}

fn heading(side: &str, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{side} ({label})"),
        None => side.to_owned(),
    }
}

fn section(
    diff: &mut Diff,
    path: &str,
    base: &str,
    heading: String,
    side: Option<(&str, ComputedDiff)>,
    notes: &[Option<&str>],
) {
    let Some((text, computed)) = side else {
        diff.push(format!("{heading} {DELETED}"), DiffKind::Header);
        return;
    };
    diff.push(format!("{heading} {AGAINST_BASE}"), DiffKind::Header);
    diff.rows
        .extend(rendered(path, base, text, computed, notes).rows);
}

/// What each hunk of a side changed in the base. A side that deleted the file
/// changed all of it.
fn changed(side: Option<&(&str, ComputedDiff)>, base: &str) -> Vec<Spans> {
    match side {
        Some((_, computed)) => computed.hunks.iter().map(spans).collect(),
        None => vec![vec![1..base.lines().count() + 1]],
    }
}

fn spans(hunk: &DiffHunk) -> Spans {
    let mut spans: Spans = Vec::new();
    let mut line = hunk.before_start;
    let mut in_run = false;
    for diff_line in &hunk.lines {
        let (on_before, _) = diff_line.sides();
        let next = line + usize::from(on_before);
        match diff_line {
            DiffLine::Unchanged(_) => in_run = false,
            _ => {
                match spans.last_mut() {
                    Some(span) if in_run => span.end = next,
                    _ => spans.push(line..next),
                }
                in_run = true;
            }
        }
        line = next;
    }
    spans
}

/// `note` for each hunk of `own` that changed base lines a hunk of `other`
/// changed too.
fn clashes(own: &[Spans], other: &[Spans], note: &'static str) -> Vec<Option<&'static str>> {
    own.iter()
        .map(|spans| {
            spans
                .iter()
                .any(|span| other.iter().flatten().any(|theirs| overlaps(span, theirs)))
                .then_some(note)
        })
        .collect()
}

/// Whether two changes to the base collide. Changed lines collide when they
/// share a line; an insertion collides with any change it sits inside or
/// touches, since nothing says which of the two goes first.
fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    match a.is_empty() || b.is_empty() {
        true => a.start <= b.end && b.start <= a.end,
        false => a.start < b.end && b.start < a.end,
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::path::Path;

    use test_case::test_case;

    use super::{
        AGAINST_BASE, CONFLICTS_WITH_OURS, CONFLICTS_WITH_THEIRS, DELETED, OURS, THEIRS, overlaps,
        sections,
    };
    use crate::editor::DiffKind;
    use crate::scm::diff::unified;
    use crate::scm::repo::{ConflictKind, ConflictLabels, ConflictSides, ConflictStages};

    const PATH: &str = "x.txt";
    const BRANCH: &str = "feature";
    const WRONG_OVERLAP: &str = "two changes collide exactly when they touch the same base lines";
    const WRONG_SECTIONS: &str = "a conflict shows ours, then theirs, each against the base";
    const WRONG_MARKS: &str = "only a hunk that collides with the other side is marked";
    const NOT_DELETED: &str = "a side with no stage is one row saying it deleted the file";
    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\nn\n";

    #[test_case(1..3, 5..7, false ; "disjoint")]
    #[test_case(1..4, 3..6, true ; "overlapping")]
    #[test_case(1..3, 3..5, false ; "touching but not overlapping")]
    #[test_case(3..3, 3..3, true ; "insertions at the same position")]
    #[test_case(3..3, 5..5, false ; "insertions apart")]
    #[test_case(4..4, 3..6, true ; "insertion inside a change")]
    #[test_case(3..3, 3..6, true ; "insertion where a change starts")]
    #[test_case(6..6, 3..6, true ; "insertion where a change ends")]
    #[test_case(8..8, 3..6, false ; "insertion away from a change")]
    fn changes_collide_when_they_share_base_lines(
        a: Range<usize>,
        b: Range<usize>,
        expected: bool,
    ) {
        assert_eq!(overlaps(&a, &b), expected, "{WRONG_OVERLAP}");
        assert_eq!(overlaps(&b, &a), expected, "{WRONG_OVERLAP}");
    }

    fn sides(base: Option<&str>, ours: Option<&str>, theirs: Option<&str>) -> ConflictSides {
        ConflictSides {
            kind: ConflictKind::Text,
            base: base.map(str::to_owned),
            current: ours.map(str::to_owned),
            incoming: theirs.map(str::to_owned),
            stages: ConflictStages::default(),
            labels: ConflictLabels {
                incoming: Some(BRANCH.to_owned()),
                ..ConflictLabels::default()
            },
        }
    }

    fn headers(sides: &ConflictSides) -> Vec<String> {
        sections(PATH, sides, None)
            .rows
            .into_iter()
            .filter(|row| row.kind == DiffKind::Header)
            .map(|row| row.text)
            .collect()
    }

    #[test]
    fn each_side_is_a_section_read_against_the_base() {
        let ours = BASE.replace("b\n", "B\n");
        let theirs = BASE.replace("m\n", "M\n");
        let diff = sections(PATH, &sides(Some(BASE), Some(&ours), Some(&theirs)), None);
        let texts: Vec<(&str, DiffKind)> = diff
            .rows
            .iter()
            .map(|row| (row.text.as_str(), row.kind))
            .collect();

        let ours_at = texts
            .iter()
            .position(|row| *row == (&*format!("{OURS} {AGAINST_BASE}"), DiffKind::Header));
        let theirs_at = texts.iter().position(|row| {
            *row == (
                &*format!("{THEIRS} ({BRANCH}) {AGAINST_BASE}"),
                DiffKind::Header,
            )
        });
        let added = |text| texts.iter().position(|row| *row == (text, DiffKind::Added));

        assert_eq!(ours_at, Some(0), "{WRONG_SECTIONS}: {texts:?}");
        let theirs_at = theirs_at.expect(WRONG_SECTIONS);
        assert!(
            added("B").is_some_and(|at| at < theirs_at),
            "{WRONG_SECTIONS}"
        );
        assert!(
            added("M").is_some_and(|at| at > theirs_at),
            "{WRONG_SECTIONS}"
        );
    }

    #[test]
    fn a_section_renders_as_the_plain_diff_of_its_side() {
        let ours = BASE.replace("b\n", "B\n");
        let theirs = BASE.replace("m\n", "M\n");
        let diff = sections(
            PATH,
            &sides(Some(BASE), Some(&ours), Some(&theirs)),
            Some(Path::new(PATH)),
        );
        let plain = unified(PATH, BASE, &ours).rows;

        assert_eq!(
            &diff.rows[1..=plain.len()],
            plain.as_slice(),
            "{WRONG_SECTIONS}"
        );
    }

    #[test]
    fn only_the_hunks_that_collide_are_marked() {
        let ours = BASE.replace("b\n", "ours\n").replace("m\n", "M\n");
        let theirs = BASE.replace("b\n", "theirs\n");
        let marked: Vec<String> = headers(&sides(Some(BASE), Some(&ours), Some(&theirs)))
            .into_iter()
            .filter(|header| {
                header.contains(CONFLICTS_WITH_THEIRS) || header.contains(CONFLICTS_WITH_OURS)
            })
            .collect();

        assert_eq!(
            marked,
            vec![
                format!("@@ {CONFLICTS_WITH_THEIRS} @@"),
                format!("@@ {CONFLICTS_WITH_OURS} @@"),
            ],
            "{WRONG_MARKS}"
        );
    }

    #[test]
    fn changes_apart_mark_nothing() {
        let ours = BASE.replace("b\n", "B\n");
        let theirs = BASE.replace("m\n", "M\n");
        let headers = headers(&sides(Some(BASE), Some(&ours), Some(&theirs)));
        assert!(
            headers
                .iter()
                .all(|header| !header.contains(CONFLICTS_WITH_THEIRS)
                    && !header.contains(CONFLICTS_WITH_OURS)),
            "{WRONG_MARKS}: {headers:?}"
        );
    }

    /// The edit that survived collides with the deletion, which changed every
    /// line of the base.
    #[test_case(false, THEIRS, CONFLICTS_WITH_THEIRS ; "deleted by them")]
    #[test_case(true, OURS, CONFLICTS_WITH_OURS ; "deleted by us")]
    fn a_side_that_deleted_the_file_is_one_row(ours_deleted: bool, deleted: &str, mark: &str) {
        let edited = BASE.replace("b\n", "B\n");
        let sides = match ours_deleted {
            true => sides(Some(BASE), None, Some(&edited)),
            false => sides(Some(BASE), Some(&edited), None),
        };
        let diff = sections(PATH, &sides, None);
        let row = diff
            .rows
            .iter()
            .position(|row| row.text.starts_with(deleted) && row.text.ends_with(DELETED))
            .expect(NOT_DELETED);

        assert_eq!(diff.rows[row].kind, DiffKind::Header, "{NOT_DELETED}");
        assert!(
            diff.rows
                .get(row + 1)
                .is_none_or(|next| next.kind == DiffKind::Header),
            "{NOT_DELETED}"
        );
        assert!(
            diff.rows.iter().any(|row| row.text.contains(mark)),
            "{WRONG_MARKS}: {:?}",
            diff.lines()
        );
    }

    #[test]
    fn a_file_both_sides_added_is_read_against_an_empty_base() {
        let diff = sections(PATH, &sides(None, Some("ours\n"), Some("theirs\n")), None);
        let kinds: Vec<(&str, DiffKind)> = diff
            .rows
            .iter()
            .filter(|row| row.kind != DiffKind::Header)
            .map(|row| (row.text.as_str(), row.kind))
            .collect();

        assert_eq!(
            kinds,
            vec![("ours", DiffKind::Added), ("theirs", DiffKind::Added)],
            "{WRONG_SECTIONS}"
        );
        assert!(
            headers(&sides(None, Some("ours\n"), Some("theirs\n")))
                .iter()
                .any(|header| header.contains(CONFLICTS_WITH_THEIRS)),
            "{WRONG_MARKS}"
        );
    }
}
