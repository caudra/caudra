//! Two sequences of lines aligned as a patience diff aligns them, by the rules of the web's
//! `caudra-serve/web/client/src/sheet/align.ts`.

use std::collections::HashMap;

/// The most cells of a table a stretch fills to find its longest common run. A longer stretch
/// pairs its lines in order.
const MAX_TABLE: usize = 250_000;

/// One line of two aligned sequences, by index: in both, only in the old (deleted), or only in
/// the new (inserted). A pair whose items differ is a line changed in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub old: Option<usize>,
    pub new: Option<usize>,
}

/// Whether the old line and the new line at two indexes are one line changed in place.
pub type Similar<'a> = &'a dyn Fn(usize, usize) -> bool;

#[derive(Clone, Copy)]
struct Stretch {
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

impl Stretch {
    fn fits(&self) -> bool {
        (self.old_end - self.old_start) * (self.new_end - self.new_start) <= MAX_TABLE
    }
}

#[derive(Clone, Copy)]
enum Same {
    Exact,
    Similar,
}

#[derive(Clone, Copy)]
enum Between {
    Unmatched,
    InOrder,
}

/// `old` and `new` aligned: common ends first, then lines unique on both sides as anchors, then
/// the longest common run of what lies between. The lines left between two matches pair as the
/// longest run of `similar` ones, and what is left between those pairs in order, the lines one
/// side has over the other standing as deleted, then inserted.
pub fn align_lines(old: &[String], new: &[String], similar: Option<Similar>) -> Vec<Pair> {
    let mut aligner = Aligner {
        old,
        new,
        similar,
        pairs: Vec::new(),
    };
    aligner.walk(Stretch {
        old_start: 0,
        old_end: old.len(),
        new_start: 0,
        new_end: new.len(),
    });
    aligner.pairs
}

struct Aligner<'a> {
    old: &'a [String],
    new: &'a [String],
    similar: Option<Similar<'a>>,
    pairs: Vec<Pair>,
}

impl Aligner<'_> {
    fn same(&self, same: Same, old: usize, new: usize) -> bool {
        match (same, self.similar) {
            (Same::Similar, Some(similar)) => similar(old, new),
            _ => self.old[old] == self.new[new],
        }
    }

    fn pair(&mut self, old: Option<usize>, new: Option<usize>) {
        self.pairs.push(Pair { old, new });
    }

    fn in_order(&mut self, stretch: Stretch) {
        let paired = (stretch.old_end - stretch.old_start).min(stretch.new_end - stretch.new_start);
        for offset in 0..paired {
            self.pair(
                Some(stretch.old_start + offset),
                Some(stretch.new_start + offset),
            );
        }
        for index in stretch.old_start + paired..stretch.old_end {
            self.pair(Some(index), None);
        }
        for index in stretch.new_start + paired..stretch.new_end {
            self.pair(None, Some(index));
        }
    }

    fn between(&mut self, between: Between, stretch: Stretch) {
        match between {
            Between::Unmatched if self.similar.is_some() && stretch.fits() => {
                self.common(Same::Similar, stretch, Between::InOrder);
            }
            _ => self.in_order(stretch),
        }
    }

    fn walk(&mut self, stretch: Stretch) {
        let Stretch {
            mut old_start,
            mut old_end,
            mut new_start,
            mut new_end,
        } = stretch;
        while old_start < old_end
            && new_start < new_end
            && self.same(Same::Exact, old_start, new_start)
        {
            self.pair(Some(old_start), Some(new_start));
            old_start += 1;
            new_start += 1;
        }
        let mut tail = Vec::new();
        while old_end > old_start
            && new_end > new_start
            && self.same(Same::Exact, old_end - 1, new_end - 1)
        {
            old_end -= 1;
            new_end -= 1;
            tail.push(Pair {
                old: Some(old_end),
                new: Some(new_end),
            });
        }
        let stretch = Stretch {
            old_start,
            old_end,
            new_start,
            new_end,
        };
        let anchors = unique_anchors(self.old, self.new, stretch);
        if !anchors.is_empty() {
            for (old, new) in anchors {
                self.walk(Stretch {
                    old_start,
                    old_end: old,
                    new_start,
                    new_end: new,
                });
                self.pair(Some(old), Some(new));
                old_start = old + 1;
                new_start = new + 1;
            }
            self.walk(Stretch {
                old_start,
                old_end,
                new_start,
                new_end,
            });
        } else if stretch.fits() {
            self.common(Same::Exact, stretch, Between::Unmatched);
        } else {
            self.between(Between::Unmatched, stretch);
        }
        self.pairs.extend(tail.into_iter().rev());
    }

    /// The longest run of lines of `stretch` that `same` pairs, from a table of the runs every
    /// pair of suffixes shares, with what lies between two of them handed to `between`.
    fn common(&mut self, same: Same, stretch: Stretch, between: Between) {
        let Stretch {
            old_start,
            old_end,
            new_start,
            new_end,
        } = stretch;
        let rows = old_end - old_start;
        let columns = new_end - new_start;
        let width = columns + 1;
        let mut table = vec![0_u32; (rows + 1) * width];
        for row in (0..rows).rev() {
            for column in (0..columns).rev() {
                table[row * width + column] =
                    match self.same(same, old_start + row, new_start + column) {
                        true => table[(row + 1) * width + column + 1] + 1,
                        false => {
                            table[(row + 1) * width + column].max(table[row * width + column + 1])
                        }
                    };
            }
        }
        let (mut row, mut column, mut from_row, mut from_column) = (0, 0, 0, 0);
        while row < rows && column < columns {
            if self.same(same, old_start + row, new_start + column) {
                self.between(
                    between,
                    Stretch {
                        old_start: old_start + from_row,
                        old_end: old_start + row,
                        new_start: new_start + from_column,
                        new_end: new_start + column,
                    },
                );
                self.pair(Some(old_start + row), Some(new_start + column));
                row += 1;
                column += 1;
                (from_row, from_column) = (row, column);
            } else if table[(row + 1) * width + column] >= table[row * width + column + 1] {
                row += 1;
            } else {
                column += 1;
            }
        }
        self.between(
            between,
            Stretch {
                old_start: old_start + from_row,
                old_end,
                new_start: new_start + from_column,
                new_end,
            },
        );
    }
}

/// The lines found once on each side of `stretch`, as the longest run of them in the same order
/// on both, each as its old and new index.
fn unique_anchors(old: &[String], new: &[String], stretch: Stretch) -> Vec<(usize, usize)> {
    struct Seen {
        old: usize,
        new: usize,
        at: usize,
    }
    let mut counts: HashMap<&str, Seen> = HashMap::new();
    for (index, line) in old
        .iter()
        .enumerate()
        .take(stretch.old_end)
        .skip(stretch.old_start)
    {
        counts
            .entry(line)
            .and_modify(|seen| seen.old += 1)
            .or_insert(Seen {
                old: 1,
                new: 0,
                at: index,
            });
    }
    for line in &new[stretch.new_start..stretch.new_end] {
        if let Some(seen) = counts.get_mut(line.as_str()) {
            seen.new += 1;
        }
    }
    let mut found: Vec<(usize, usize)> = (stretch.new_start..stretch.new_end)
        .filter_map(|index| {
            let seen = counts.get(new[index].as_str())?;
            (seen.old == 1 && seen.new == 1).then_some((seen.at, index))
        })
        .collect();
    found.sort_by_key(|&(old, _)| old);
    increasing_run(&found)
}

/// The longest run of `bounds`, sorted by old index, whose new indexes increase too.
fn increasing_run(bounds: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tops: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = vec![None; bounds.len()];
    for (index, &(_, new)) in bounds.iter().enumerate() {
        let low = tops.partition_point(|&top| bounds[top].1 < new);
        previous[index] = low.checked_sub(1).map(|before| tops[before]);
        match tops.get_mut(low) {
            Some(top) => *top = index,
            None => tops.push(index),
        }
    }
    let mut run = Vec::new();
    let mut at = tops.last().copied();
    while let Some(index) = at {
        run.push(bounds[index]);
        at = previous[index];
    }
    run.reverse();
    run
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Pair, align_lines};

    fn lines(text: &str) -> Vec<String> {
        text.chars().map(String::from).collect()
    }

    fn shown(pairs: &[Pair]) -> String {
        pairs
            .iter()
            .map(|pair| match (pair.old, pair.new) {
                (Some(old), Some(new)) => format!("{old}={new}"),
                (Some(old), None) => format!("{old}-"),
                (None, Some(new)) => format!("+{new}"),
                (None, None) => String::new(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test_case("abc", "abc", "0=0 1=1 2=2"; "same")]
    #[test_case("abc", "axbc", "0=0 +1 1=2 2=3"; "inserted")]
    #[test_case("abcd", "acd", "0=0 1- 2=1 3=2"; "deleted")]
    #[test_case("abcabc", "cab", "0- 1- 2=0 3=1 4=2 5-"; "common_run")]
    #[test_case("xyz", "uvw", "0=0 1=1 2=2"; "nothing_shared_pairs_in_order")]
    #[test_case("Xaa", "aaX", "+0 +1 0=2 1- 2-"; "unique_line_anchors_over_a_longer_run")]
    fn aligns_lines(old: &str, new: &str, expected: &str) {
        assert_eq!(
            shown(&align_lines(&lines(old), &lines(new), None)),
            expected
        );
    }

    #[test]
    fn similar_lines_pair_before_the_rest_pair_in_order() {
        let (old, new) = (lines("ab"), lines("aXB"));
        let similar = |old_index: usize, new_index: usize| {
            old[old_index].eq_ignore_ascii_case(&new[new_index])
        };
        assert_eq!(
            shown(&align_lines(&old, &new, Some(&similar))),
            "0=0 +1 1=2"
        );
    }
}
