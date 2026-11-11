//! Unified patches, which carry only the lines around each change: their
//! hunks, each hunk's two sides compared again, and the excerpt of the file a
//! diff view draws from them.

use std::ops::Range;

use crate::wire::{Excerpt, Structure, View};
use crate::{
    ChangeKind, Diff, DiffHunk, DiffLine, DiffSpan, Engine, FallbackReason, MoveId, MovePair,
    SpanKind,
};

/// Opens a hunk, numbered or not: a patch streamed before it ran marks its
/// chunks without saying where in the file they land.
const HUNK_MARKER: &str = "@@";
/// Past this many lines in one hunk, diffing its two sides again costs more
/// than the grouping it buys, so the wire's own order is kept instead.
pub const MAX_REDIFF_LINES: usize = 4096;

/// The side of the file a hunk's body line belongs to. A `\ No newline at end
/// of file` marker belongs to neither, and a line that lost its leading space
/// is context rather than a line whose first character is a prefix.
enum Side<'a> {
    Before(&'a str),
    After(&'a str),
    Both(&'a str),
    Neither,
}

fn side(raw: &str) -> Side<'_> {
    match raw.split_at_checked(1) {
        Some(("-", text)) => Side::Before(text),
        Some(("+", text)) => Side::After(text),
        Some(("\\", _)) => Side::Neither,
        Some((" ", text)) => Side::Both(text),
        _ => Side::Both(raw),
    }
}

/// The `-a` and `+c` of a `@@ -a,b +c,d @@` header, which is where the hunk's
/// numbering restarts on each side. `None` for any line that is not a hunk
/// header, and for a header whose before side does not parse; a missing after
/// side falls back to the before one rather than losing the hunk.
fn hunk_start(line: &str) -> Option<(usize, usize)> {
    let mut fields = line.strip_prefix("@@ -")?.split(' ');
    let number = |field: Option<&str>| field?.split(',').next()?.parse().ok();
    let before: usize = number(fields.next())?;
    Some((
        before,
        number(fields.next().and_then(|f| f.strip_prefix('+'))).unwrap_or(before),
    ))
}

/// One hunk of a unified patch: where its numbering restarts on each side,
/// `None` for a hunk that does not say, and the body lines it describes.
pub struct PatchHunk<'a> {
    pub start: Option<(usize, usize)>,
    pub body: Vec<&'a str>,
}

impl PatchHunk<'_> {
    /// The last line number the hunk prints on each side. `None` for a hunk
    /// that numbers nothing.
    pub fn ends(&self) -> Option<(usize, usize)> {
        let (before_start, after_start) = self.start?;
        let (before, after) = self
            .body
            .iter()
            .fold((0usize, 0usize), |(before, after), raw| match side(raw) {
                Side::Before(_) => (before + 1, after),
                Side::After(_) => (before, after + 1),
                Side::Both(_) => (before + 1, after + 1),
                Side::Neither => (before, after),
            });
        Some((
            before_start + before.saturating_sub(1),
            after_start + after.saturating_sub(1),
        ))
    }

    /// The two file states the hunk describes, each line ended by `\n`.
    pub fn sides(&self) -> (String, String) {
        let (mut before, mut after) = (String::new(), String::new());
        let push = |out: &mut String, text: &str| {
            out.push_str(text);
            out.push('\n');
        };
        for raw in &self.body {
            match side(raw) {
                Side::Before(text) => push(&mut before, text),
                Side::After(text) => push(&mut after, text),
                Side::Both(text) => {
                    push(&mut before, text);
                    push(&mut after, text);
                }
                Side::Neither => {}
            }
        }
        (before, after)
    }

    /// The hunk's own diff of its [`sides`](Self::sides), numbered from its
    /// first line. The wire's grouping is not trusted: an applied chunk
    /// arrives as the whole region it matched followed by the whole region it
    /// produced, so the two sides are compared again, unless the hunk is past
    /// [`MAX_REDIFF_LINES`], which keeps the wire's order.
    pub fn diff(&self, before: &str, after: &str) -> Diff {
        if self.body.len() <= MAX_REDIFF_LINES {
            return crate::diff(None, before, after);
        }
        Diff {
            hunks: vec![DiffHunk {
                before_start: 1,
                after_start: 1,
                lines: self.wire_lines(),
                kind: ChangeKind::Edited,
                scope: None,
            }],
            moves: Vec::new(),
            engine: Engine::Line(FallbackReason::NoGrammar),
        }
    }

    /// Moves found within the hunk's own sides, renumbered to the file lines
    /// its gutter counts. A hunk that does not say where it lands numbers
    /// nothing, so the moves keep the hunk's own numbering.
    pub fn placed(&self, moves: Vec<MovePair>) -> Vec<MovePair> {
        let Some((before, after)) = self.start else {
            return moves;
        };
        moves
            .into_iter()
            .map(|pair| MovePair {
                before_lines: shift(pair.before_lines, before - 1),
                after_lines: shift(pair.after_lines, after - 1),
                ..pair
            })
            .collect()
    }

    fn wire_lines(&self) -> Vec<DiffLine> {
        self.body
            .iter()
            .filter_map(|raw| match side(raw) {
                Side::Before(text) => Some(DiffLine::Removed(DiffSpan::one(text))),
                Side::After(text) => Some(DiffLine::Added(DiffSpan::one(text))),
                Side::Both(text) => Some(DiffLine::Unchanged(text.to_owned())),
                Side::Neither => None,
            })
            .collect()
    }
}

/// The `---`/`+++` preamble precedes the first header, so a line that starts
/// the same way inside a hunk is content. A body line always leads with its
/// side's mark, so a line that leads with the hunk marker opens one.
pub fn hunks(patch: &str) -> Vec<PatchHunk<'_>> {
    let mut hunks: Vec<PatchHunk> = Vec::new();
    for raw in patch.lines() {
        if raw.starts_with(HUNK_MARKER) {
            hunks.push(PatchHunk {
                start: hunk_start(raw),
                body: Vec::new(),
            });
        } else if let Some(hunk) = hunks.last_mut() {
            hunk.body.push(raw);
        }
    }
    hunks
}

fn shift(lines: Range<usize>, by: usize) -> Range<usize> {
    lines.start + by..lines.end + by
}

/// `diff` moved down by `lines` on each side, its moves numbered from `ids`.
fn shifted(diff: Diff, lines: (usize, usize), ids: u32) -> Diff {
    let renumber = |spans: &mut Vec<DiffSpan>| {
        for span in spans {
            if let SpanKind::Moved(id) = &mut span.kind {
                id.0 += ids;
            }
        }
    };
    let hunks = diff
        .hunks
        .into_iter()
        .map(|mut hunk| {
            hunk.before_start += lines.0;
            hunk.after_start += lines.1;
            for line in &mut hunk.lines {
                match line {
                    DiffLine::Unchanged(_) => {}
                    DiffLine::Reindented { before, after } => {
                        renumber(before);
                        renumber(after);
                    }
                    DiffLine::Added(spans) | DiffLine::Removed(spans) => renumber(spans),
                }
            }
            hunk
        })
        .collect();
    let moves = diff
        .moves
        .into_iter()
        .map(|pair| MovePair {
            id: MoveId(pair.id.0 + ids),
            before_lines: shift(pair.before_lines, lines.0),
            after_lines: shift(pair.after_lines, lines.1),
        })
        .collect();
    Diff {
        hunks,
        moves,
        engine: diff.engine,
    }
}

/// `patch` as a client draws it: every hunk's two sides one after another,
/// each hunk compared on its own, and where its lines sit in the file.
pub fn view(patch: &str) -> View {
    let (mut before, mut after) = (String::new(), String::new());
    let mut excerpt = Excerpt::default();
    let mut whole = Diff {
        hunks: Vec::new(),
        moves: Vec::new(),
        engine: Engine::Line(FallbackReason::NoGrammar),
    };
    let mut lines = (0, 0);
    for hunk in hunks(patch) {
        let (old, new) = hunk.sides();
        if let Some((old_start, new_start)) = hunk.start {
            excerpt.old.push([lines.0 + 1, old_start]);
            excerpt.new.push([lines.1 + 1, new_start]);
        }
        let ids = whole
            .moves
            .iter()
            .map(|pair| pair.id.0 + 1)
            .max()
            .unwrap_or(0);
        let part = shifted(hunk.diff(&old, &new), lines, ids);
        whole.hunks.extend(part.hunks);
        whole.moves.extend(part.moves);
        lines.0 += old.lines().count();
        lines.1 += new.lines().count();
        before.push_str(&old);
        after.push_str(&new);
    }
    View {
        structure: Structure::new(&whole, &before, &after),
        before,
        after,
        excerpt: Some(excerpt),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::wire::Row;

    const TWO_HUNKS: &str = "--- a/lib.rs\n+++ b/lib.rs\n@@ -3,3 +3,3 @@\n keep\n-old\n+new\n tail\n@@ -40,2 +40,3 @@ fn other\n start\n+added\n end\n";
    const EXCERPT_LINES: &str = "an excerpt must hold every hunk's lines, one after another";
    const FILE_LINES: &str = "an excerpt must say where each hunk's lines sit in the file";
    const ROWS_IN_EXCERPT: &str = "rows must count lines of the excerpt, not of the file";
    const MOVES_APART: &str = "moves of different hunks must keep ids of their own";

    #[test_case("@@ -3,4 +5,6 @@", Some((3, 5)); "numbered")]
    #[test_case("@@ -3 +5 @@", Some((3, 5)); "single lines")]
    #[test_case("@@ -7 @@", Some((7, 7)); "after side missing")]
    #[test_case("@@", None; "unnumbered")]
    fn reads_where_a_hunk_starts(header: &str, expected: Option<(usize, usize)>) {
        assert_eq!(hunk_start(header), expected);
    }

    #[test_case((); "two hunks")]
    fn an_excerpt_numbers_each_hunk_from_the_file(_: ()) {
        let view = view(TWO_HUNKS);

        assert_eq!(
            view.before, "keep\nold\ntail\nstart\nend\n",
            "{EXCERPT_LINES}"
        );
        assert_eq!(
            view.after, "keep\nnew\ntail\nstart\nadded\nend\n",
            "{EXCERPT_LINES}"
        );
        assert_eq!(
            view.excerpt,
            Some(Excerpt {
                old: vec![[1, 3], [4, 40]],
                new: vec![[1, 3], [4, 40]],
            }),
            "{FILE_LINES}"
        );
        let added: Vec<usize> = view
            .structure
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.rows)
            .filter_map(|row| match row {
                Row::Added(_, line, _) => Some(*line),
                _ => None,
            })
            .collect();
        assert_eq!(added, [2, 5], "{ROWS_IN_EXCERPT}");
        assert_eq!(view.structure.stat.added, 2);
        assert_eq!(view.structure.stat.removed, 1);
    }

    #[test_case((); "moves")]
    fn moves_of_each_hunk_keep_their_own_ids(_: ()) {
        let block = "-one();\n-two();\n-three();\n-four();\n mid\n mid\n mid\n+one();\n+two();\n+three();\n+four();\n";
        let patch = format!("@@ -1,7 +1,7 @@\n{block}@@ -50,7 +50,7 @@\n{block}");
        let view = view(&patch);

        let ids: Vec<u32> = view.structure.moves.iter().map(|pair| pair.id).collect();
        let mut distinct = ids.clone();
        distinct.dedup();
        assert_eq!(distinct.len(), ids.len(), "{MOVES_APART}: {ids:?}");
        assert!(ids.len() >= 2, "{MOVES_APART}: {ids:?}");
        assert!(view.structure.moves[1].before[0] > 7, "{ROWS_IN_EXCERPT}");
    }
}
