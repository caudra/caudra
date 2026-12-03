//! Three-way merge of two texts that share a base, line by line.
//!
//! The base is cut into regions: runs neither side touched, and runs one side
//! or both changed. Two changes belong to one region when their base lines
//! overlap or touch, the rule git's own merge applies, so an edit right next
//! to another one is left for the reader to settle rather than guessed at.
//!
//! Every range is 0-based and end-exclusive, in lines that keep their own
//! terminators, so `"a\nb"` has two lines and `"a\nb\n"` has two as well.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use similar::{Algorithm, DiffOp, capture_diff_slices};

/// What git's merge aligns lines with, so a merge agrees with its about which
/// changes collide.
const ALGORITHM: Algorithm = Algorithm::Myers;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    Unchanged,
    /// Only ours changed these base lines.
    Ours,
    /// Only theirs changed these base lines.
    Theirs,
    /// Both sides changed them into the same text.
    Same,
    /// Both sides changed them, differently.
    Conflict,
}

/// What a resolved region holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    Base,
    Ours,
    Theirs,
    OursThenTheirs,
    TheirsThenOurs,
}

impl RegionKind {
    /// What a region holds until someone settles it: the side that changed,
    /// and the base where both did, differently.
    pub fn taken(self) -> Take {
        match self {
            Self::Unchanged | Self::Conflict => Take::Base,
            Self::Ours | Self::Same => Take::Ours,
            Self::Theirs => Take::Theirs,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRegion {
    pub kind: RegionKind,
    #[serde(with = "pair")]
    pub base: Range<usize>,
    #[serde(with = "pair")]
    pub ours: Range<usize>,
    #[serde(with = "pair")]
    pub theirs: Range<usize>,
    /// Where the region sits in [`Merge::auto_result`].
    #[serde(with = "pair")]
    pub result: Range<usize>,
}

impl MergeRegion {
    /// How many lines the region holds once it takes `take`.
    pub fn taken_lines(&self, take: Take) -> usize {
        match take {
            Take::Base => self.base.len(),
            Take::Ours => self.ours.len(),
            Take::Theirs => self.theirs.len(),
            Take::OursThenTheirs | Take::TheirsThenOurs => self.ours.len() + self.theirs.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merge {
    /// In base order, together covering every line of each input.
    pub regions: Vec<MergeRegion>,
    /// Every change only one side made, both sides' identical changes, and
    /// the base wherever they disagree, so only true conflicts are left open.
    pub auto_result: String,
}

impl Merge {
    /// The text `take` makes of each region, in order.
    pub fn compose(
        &self,
        base: &str,
        ours: &str,
        theirs: &str,
        take: impl FnMut(&MergeRegion) -> Take,
    ) -> String {
        compose(&self.regions, &Lines::new(base, ours, theirs), take)
    }
}

/// The two sides of one run of changed lines.
struct Change {
    base: Range<usize>,
    side: Range<usize>,
}

struct Lines<'a> {
    base: Vec<&'a str>,
    ours: Vec<&'a str>,
    theirs: Vec<&'a str>,
}

impl<'a> Lines<'a> {
    fn new(base: &'a str, ours: &'a str, theirs: &'a str) -> Self {
        Self {
            base: base.split_inclusive('\n').collect(),
            ours: ours.split_inclusive('\n').collect(),
            theirs: theirs.split_inclusive('\n').collect(),
        }
    }

    fn taken(&self, region: &MergeRegion, take: Take) -> Vec<&'a str> {
        let ours = &self.ours[region.ours.clone()];
        let theirs = &self.theirs[region.theirs.clone()];
        match take {
            Take::Base => self.base[region.base.clone()].to_vec(),
            Take::Ours => ours.to_vec(),
            Take::Theirs => theirs.to_vec(),
            Take::OursThenTheirs => [ours, theirs].concat(),
            Take::TheirsThenOurs => [theirs, ours].concat(),
        }
    }
}

pub fn merge3(base: &str, ours: &str, theirs: &str) -> Merge {
    let lines = Lines::new(base, ours, theirs);
    let ours_changes = changes(&lines.base, &lines.ours);
    let theirs_changes = changes(&lines.base, &lines.theirs);
    let (mut ours_next, mut theirs_next) = (
        ours_changes.iter().peekable(),
        theirs_changes.iter().peekable(),
    );
    let mut regions = Vec::new();
    let mut at = Cursor::default();
    loop {
        let start = match (ours_next.peek(), theirs_next.peek()) {
            (None, None) => break,
            (Some(change), None) | (None, Some(change)) => change.base.start,
            (Some(ours), Some(theirs)) => ours.base.start.min(theirs.base.start),
        };
        at.unchanged(&mut regions, start);
        let mut end = start;
        let (mut ours_delta, mut theirs_delta) = (None, None);
        loop {
            if let Some(change) = ours_next.next_if(|change| change.base.start <= end) {
                end = end.max(change.base.end);
                *ours_delta.get_or_insert(0) +=
                    change.side.len() as isize - change.base.len() as isize;
            } else if let Some(change) = theirs_next.next_if(|change| change.base.start <= end) {
                end = end.max(change.base.end);
                *theirs_delta.get_or_insert(0) +=
                    change.side.len() as isize - change.base.len() as isize;
            } else {
                break;
            }
        }
        let span = |from: usize, delta: Option<isize>| {
            from..from + (end - start).saturating_add_signed(delta.unwrap_or_default())
        };
        let ours_range = span(at.ours, ours_delta);
        let theirs_range = span(at.theirs, theirs_delta);
        let kind = match (ours_delta.is_some(), theirs_delta.is_some()) {
            (true, false) => RegionKind::Ours,
            (false, true) => RegionKind::Theirs,
            _ if lines.ours[ours_range.clone()] == lines.theirs[theirs_range.clone()] => {
                RegionKind::Same
            }
            _ => RegionKind::Conflict,
        };
        at.push(&mut regions, kind, start..end, ours_range, theirs_range);
    }
    at.unchanged(&mut regions, lines.base.len());
    let auto_result = compose(&regions, &lines, |region| region.kind.taken());
    Merge {
        regions,
        auto_result,
    }
}

/// Where the next region starts in each text.
#[derive(Default)]
struct Cursor {
    base: usize,
    ours: usize,
    theirs: usize,
    result: usize,
}

impl Cursor {
    /// The lines from here to base line `end`, which neither side changed.
    fn unchanged(&mut self, regions: &mut Vec<MergeRegion>, end: usize) {
        let length = end - self.base;
        if length > 0 {
            self.push(
                regions,
                RegionKind::Unchanged,
                self.base..end,
                self.ours..self.ours + length,
                self.theirs..self.theirs + length,
            );
        }
    }

    fn push(
        &mut self,
        regions: &mut Vec<MergeRegion>,
        kind: RegionKind,
        base: Range<usize>,
        ours: Range<usize>,
        theirs: Range<usize>,
    ) {
        let mut region = MergeRegion {
            kind,
            base,
            ours,
            theirs,
            result: self.result..self.result,
        };
        region.result.end += region.taken_lines(kind.taken());
        *self = Self {
            base: region.base.end,
            ours: region.ours.end,
            theirs: region.theirs.end,
            result: region.result.end,
        };
        regions.push(region);
    }
}

/// Each run of lines `side` changed in `base`, in order. Two runs never
/// touch: an unchanged line always sits between them.
fn changes(base: &[&str], side: &[&str]) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    for op in capture_diff_slices(ALGORITHM, base, side) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let (base, side) = (op.old_range(), op.new_range());
        match changes.last_mut() {
            Some(last) if last.base.end == base.start && last.side.end == side.start => {
                last.base.end = base.end;
                last.side.end = side.end;
            }
            _ => changes.push(Change { base, side }),
        }
    }
    changes
}

fn compose(
    regions: &[MergeRegion],
    lines: &Lines<'_>,
    mut take: impl FnMut(&MergeRegion) -> Take,
) -> String {
    regions
        .iter()
        .flat_map(|region| lines.taken(region, take(region)))
        .collect()
}

/// A range as the pair of its start and end.
mod pair {
    use std::ops::Range;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        range: &Range<usize>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        [range.start, range.end].serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Range<usize>, D::Error> {
        let [start, end] = <[usize; 2]>::deserialize(deserializer)?;
        Ok(start..end)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use proptest::prelude::{prop, proptest};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Merge, RegionKind, Take, merge3};

    use RegionKind::{Conflict, Ours, Same, Theirs, Unchanged};

    const BASE: &str = "a\nb\nc\nd\ne\n";
    const WRONG_REGIONS: &str = "the regions do not say who changed what";
    const WRONG_AUTO: &str = "the automatic result must take every change that does not collide";
    const NOT_GIT: &str = "the merge disagrees with git's merge-file";
    const NOT_REPRODUCED: &str = "taking one input in every region must give back that input";
    const NOT_A_PARTITION: &str = "the regions must cover every line of every input, in order";
    const WRONG_WIRE: &str = "a region travels as its kind and line pairs";
    const ALPHABET: [&str; 4] = ["a\n", "b\n", "c\n", "d"];
    const MAX_LINES: usize = 8;

    #[test_case(BASE, BASE, BASE, &[Unchanged], BASE ; "nothing changed")]
    #[test_case(BASE, "a\nB\nc\nd\ne\n", "a\nB\nc\nd\ne\n", &[Unchanged, Same, Unchanged], "a\nB\nc\nd\ne\n" ; "identical edits")]
    #[test_case(BASE, "a\nB\nc\nd\ne\n", "a\nb\nc\nD\ne\n", &[Unchanged, Ours, Unchanged, Theirs, Unchanged], "a\nB\nc\nD\ne\n" ; "edits apart")]
    #[test_case(BASE, "a\nB\nc\nd\ne\n", "a\nb\nC\nd\ne\n", &[Unchanged, Conflict, Unchanged], BASE ; "adjacent edits")]
    #[test_case(BASE, "a\nc\nd\ne\n", "a\nc\nd\ne\n", &[Unchanged, Same, Unchanged], "a\nc\nd\ne\n" ; "deletes on both sides")]
    #[test_case(BASE, "a\nc\nd\ne\n", "a\nB\nc\nd\ne\n", &[Unchanged, Conflict, Unchanged], BASE ; "delete against edit")]
    #[test_case(BASE, "A\nb\nc\nd\ne\n", "Z\nb\nc\nd\ne\n", &[Conflict, Unchanged], BASE ; "conflict at the start")]
    #[test_case(BASE, "a\nb\nc\nd\nE\n", "a\nb\nc\nd\nZ\n", &[Unchanged, Conflict], BASE ; "conflict at the end")]
    #[test_case(BASE, "a\nb\nc\nd\ne\nf\n", "a\nb\nc\nd\ne\ng\n", &[Unchanged, Conflict], BASE ; "both append")]
    #[test_case(BASE, "a\nx\nb\nc\nd\ne\n", "a\nb\nc\nd\ny\ne\n", &[Unchanged, Ours, Unchanged, Theirs, Unchanged], "a\nx\nb\nc\nd\ny\ne\n" ; "insertions apart")]
    #[test_case("", "ours\n", "theirs\n", &[Conflict], "" ; "empty base, different additions")]
    #[test_case("", "same\n", "same\n", &[Same], "same\n" ; "empty base, same additions")]
    #[test_case("", "", "theirs\n", &[Theirs], "theirs\n" ; "empty base, one addition")]
    #[test_case("", "", "", &[], "" ; "everything empty")]
    #[test_case(BASE, "", BASE, &[Ours], "" ; "ours emptied the file")]
    #[test_case("a\r\nb\r\n", "a\r\nB\r\n", "a\r\nb\r\n", &[Unchanged, Ours], "a\r\nB\r\n" ; "crlf")]
    #[test_case("a\nb", "a\nb\n", "a\nb", &[Unchanged, Ours], "a\nb\n" ; "a final newline added")]
    fn merge_partitions_the_base(
        base: &str,
        ours: &str,
        theirs: &str,
        kinds: &[RegionKind],
        auto: &str,
    ) {
        let merge = merge3(base, ours, theirs);
        let found: Vec<RegionKind> = merge.regions.iter().map(|region| region.kind).collect();

        assert_eq!(found, kinds, "{WRONG_REGIONS}");
        assert_eq!(merge.auto_result, auto, "{WRONG_AUTO}");
        assert_partition(&merge, base, ours, theirs);
        assert_eq!(git_merge(base, ours, theirs), clean(&merge), "{NOT_GIT}");
    }

    #[test_case(Take::OursThenTheirs, "a\nours\ntheirs\nc\n" ; "ours first")]
    #[test_case(Take::TheirsThenOurs, "a\ntheirs\nours\nc\n" ; "theirs first")]
    fn accepting_both_keeps_both_in_order(take: Take, expected: &str) {
        let (base, ours, theirs) = ("a\nb\nc\n", "a\nours\nc\n", "a\ntheirs\nc\n");
        let merge = merge3(base, ours, theirs);
        let composed = merge.compose(base, ours, theirs, |region| match region.kind {
            Conflict => take,
            kind => kind.taken(),
        });
        assert_eq!(composed, expected, "{WRONG_AUTO}");
    }

    #[test]
    fn a_region_travels_as_line_pairs() {
        let merge = merge3("a\nb\n", "a\nB\n", "a\nb\n");
        assert_eq!(
            serde_json::to_value(&merge.regions[1]).unwrap(),
            json!({"kind": "ours", "base": [1, 2], "ours": [1, 2], "theirs": [1, 2], "result": [1, 2]}),
            "{WRONG_WIRE}"
        );
    }

    proptest! {
        #[test]
        fn taking_one_input_everywhere_gives_it_back(
            base in prop::collection::vec(prop::sample::select(ALPHABET.to_vec()), 0..MAX_LINES),
            ours in prop::collection::vec(prop::sample::select(ALPHABET.to_vec()), 0..MAX_LINES),
            theirs in prop::collection::vec(prop::sample::select(ALPHABET.to_vec()), 0..MAX_LINES),
        ) {
            let (base, ours, theirs) = (base.concat(), ours.concat(), theirs.concat());
            let merge = merge3(&base, &ours, &theirs);
            assert_partition(&merge, &base, &ours, &theirs);
            for (take, expected) in [(Take::Base, &base), (Take::Ours, &ours), (Take::Theirs, &theirs)] {
                assert_eq!(&merge.compose(&base, &ours, &theirs, |_| take), expected, "{NOT_REPRODUCED}");
            }
        }
    }

    fn assert_partition(merge: &Merge, base: &str, ours: &str, theirs: &str) {
        let lines = |text: &str| text.split_inclusive('\n').count();
        let mut at = [0; 4];
        for region in &merge.regions {
            let ranges = [&region.base, &region.ours, &region.theirs, &region.result];
            for (cursor, range) in at.iter_mut().zip(ranges) {
                assert_eq!(range.start, *cursor, "{NOT_A_PARTITION}");
                *cursor = range.end;
            }
        }
        let ends = [base, ours, theirs, &merge.auto_result].map(lines);
        assert_eq!(at, ends, "{NOT_A_PARTITION}");
    }

    /// What git's merge of the three makes, or `None` when it stops on a
    /// conflict.
    fn git_merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
        let dir = TempDir::new().unwrap();
        let paths = [("base", base), ("ours", ours), ("theirs", theirs)].map(|(name, text)| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        });
        let output = Command::new("git")
            .args(["merge-file", "-p"])
            .args([&paths[1], &paths[0], &paths[2]])
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap())
    }

    fn clean(merge: &Merge) -> Option<String> {
        (!merge.regions.iter().any(|region| region.kind == Conflict))
            .then(|| merge.auto_result.clone())
    }
}
