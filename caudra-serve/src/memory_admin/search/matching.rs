use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::Serialize;
use unicode_segmentation::UnicodeSegmentation;

const SNIPPET: usize = 200;
const CONTEXT: usize = SNIPPET / 4;
const NAME_BONUS: u32 = 32;
const HEADING_BONUS: u32 = 16;
const EXACT_BONUS: u32 = 1 << 16;

#[derive(Debug, Serialize)]
pub(super) struct Hit {
    field: &'static str,
    text: String,
    highlights: Vec<[usize; 2]>,
}

pub(super) struct QueryMatcher {
    pattern: Pattern,
    exact: Pattern,
    matcher: Matcher,
    chars: Vec<char>,
    indices: Vec<u32>,
}

fn haystack<'a>(s: &'a str, buf: &'a mut Vec<char>) -> Utf32Str<'a> {
    if s.is_ascii() {
        Utf32Str::Ascii(s.as_bytes())
    } else {
        buf.clear();
        buf.extend(nucleo_matcher::chars::graphemes(s));
        Utf32Str::Unicode(buf)
    }
}

fn atom_score(
    fuzzy: &Atom,
    exact: &Atom,
    s: Utf32Str<'_>,
    matcher: &mut Matcher,
    compact: bool,
    indices: &mut Vec<u32>,
) -> Option<u32> {
    let start = indices.len();
    if compact && let Some(score) = exact.indices(s, matcher, indices) {
        return Some(EXACT_BONUS + u32::from(score));
    }
    let score = fuzzy.indices(s, matcher, indices)?;
    let hits = &indices[start..];
    let span = (hits.last()? - hits.first()? + 1) as usize;
    if compact && span > hits.len() + (hits.len() / 2).max(2) {
        indices.truncate(start);
        return None;
    }
    Some(u32::from(score) + if span == hits.len() { EXACT_BONUS } else { 0 })
}

impl QueryMatcher {
    pub(super) fn new(q: &str) -> Self {
        Self {
            pattern: Pattern::new(
                q,
                CaseMatching::Smart,
                Normalization::Smart,
                AtomKind::Fuzzy,
            ),
            matcher: Matcher::new(Config::DEFAULT),
            exact: Pattern::new(
                q,
                CaseMatching::Smart,
                Normalization::Smart,
                AtomKind::Substring,
            ),
            chars: Vec::new(),
            indices: Vec::new(),
        }
    }

    pub(super) fn best<'a>(
        &mut self,
        fields: impl IntoIterator<Item = (&'static str, &'a str)>,
    ) -> Option<(u32, Hit)> {
        let mut best = None;
        let mut best_indices = Vec::new();
        for (field, text) in fields {
            let bonus = match field {
                "name" => NAME_BONUS,
                "heading" => HEADING_BONUS,
                _ => 0,
            };
            let s = haystack(text, &mut self.chars);
            self.indices.clear();
            let score =
                self.pattern
                    .atoms
                    .iter()
                    .zip(&self.exact.atoms)
                    .try_fold(bonus, |sum, (f, e)| {
                        atom_score(
                            f,
                            e,
                            s,
                            &mut self.matcher,
                            field != "name",
                            &mut self.indices,
                        )
                        .map(|score| sum + score)
                    });
            if let Some(score) = score
                && best.is_none_or(|(old, _, _)| score > old)
            {
                best = Some((score, field, text));
                best_indices.clone_from(&self.indices);
            }
        }
        best.map(|(score, field, text)| (score, snippet(field, text, best_indices)))
    }

    pub(super) fn note(&mut self, name: &str, heading: &str, body: &str) -> Option<(u32, Hit)> {
        let best = self.best(
            [("name", name), ("heading", heading)]
                .into_iter()
                .chain(body.lines().map(|line| ("body", line))),
        );
        if best.is_some() || self.pattern.atoms.len() < 2 || !body.contains('\n') {
            return best;
        }
        // All atoms may occur in the body without sharing a line. Show the
        // strongest line in that case, never splice together unrelated text.
        let mut found = vec![false; self.pattern.atoms.len()];
        let mut strongest = None;
        let mut best_indices = Vec::new();
        for line in body.lines() {
            let s = haystack(line, &mut self.chars);
            let mut total = 0;
            self.indices.clear();
            for ((hit, atom), exact) in found
                .iter_mut()
                .zip(&self.pattern.atoms)
                .zip(&self.exact.atoms)
            {
                if let Some(score) =
                    atom_score(atom, exact, s, &mut self.matcher, true, &mut self.indices)
                {
                    *hit = true;
                    total += score;
                }
            }
            if total > 0 && strongest.is_none_or(|(old, _)| total > old) {
                strongest = Some((total, line));
                best_indices.clone_from(&self.indices);
            }
        }
        if !found.into_iter().all(|m| m) {
            return None;
        }
        strongest.map(|(score, line)| (score, snippet("body", line, best_indices)))
    }
}

fn snippet(field: &'static str, value: &str, mut indices: Vec<u32>) -> Hit {
    indices.sort_unstable();
    indices.dedup();
    if !value.is_ascii() {
        let mut scalars = Vec::new();
        let mut offset = 0;
        for (i, g) in value.graphemes(true).enumerate() {
            let end = offset + g.chars().count() as u32;
            if indices.binary_search(&(i as u32)).is_ok() {
                scalars.extend(offset..end);
            }
            offset = end;
        }
        indices = scalars;
    }
    let len = value.chars().count();
    let first = indices.first().copied().unwrap_or_default() as usize;
    let last = indices.last().copied().unwrap_or_default() as usize;
    let start = if len <= SNIPPET {
        0
    } else {
        first
            .saturating_sub(CONTEXT)
            .max((last + 1).saturating_sub(SNIPPET - 2).min(first))
            .min(len - SNIPPET + 1)
    };
    // At the cap a full match takes precedence over an ellipsis.
    let leading = start > 0 && last.saturating_sub(start) != SNIPPET - 1;
    let room = SNIPPET - usize::from(leading);
    let trailing = len > start + room && last != start + room - 1;
    let end = len.min(start + room - usize::from(trailing));
    let mut text = String::new();
    let mut offset = usize::from(leading);
    if leading {
        text.push('…');
    }
    let mut highlights: Vec<[usize; 2]> = Vec::new();
    for (i, ch) in value.chars().enumerate().take(end).skip(start) {
        let next = offset + ch.len_utf16();
        if indices.binary_search(&(i as u32)).is_ok() {
            if let Some(last) = highlights.last_mut().filter(|r| r[1] == offset) {
                last[1] = next;
            } else {
                highlights.push([offset, next]);
            }
        }
        text.push(ch);
        offset = next;
    }
    if trailing {
        text.push('…');
    }
    Hit {
        field,
        text,
        highlights,
    }
}

#[cfg(test)]
mod tests {
    use super::{QueryMatcher, SNIPPET};
    use test_case::test_case;

    #[test_case("beta alpha", "Alpha then Beta", true; "unordered_atoms")]
    #[test_case("Beta", "beta", false; "smart_case")]
    #[test_case("cafe", "café", true; "normalized")]
    fn matches_atoms(q: &str, field: &str, expected: bool) {
        assert_eq!(
            QueryMatcher::new(q).best([("name", field)]).is_some(),
            expected
        );
    }

    #[test_case("é🚀", "🌟 é🚀", &[[3, 6]]; "utf16")]
    #[test_case("👩‍💻", "📦 👩‍💻", &[[3, 8]]; "joined_emoji")]
    fn highlights(q: &str, text: &str, expected: &[[usize; 2]]) {
        assert_eq!(
            QueryMatcher::new(q)
                .best([("name", text)])
                .unwrap()
                .1
                .highlights,
            expected
        );
    }

    #[test_case(199, 0; "exactly_fits")]
    #[test_case(300, 300; "both_ends_clipped")]
    fn clipped_highlights_still_index_the_snippet(left: usize, right: usize) {
        let text = format!("{}🚀{}", "a".repeat(left), "b".repeat(right));
        let hit = QueryMatcher::new("🚀")
            .best([("body", text.as_str())])
            .unwrap()
            .1;
        assert_eq!(hit.text.chars().count(), SNIPPET);
        assert_eq!(hit.text.starts_with('…'), right > 0);
        assert_eq!(hit.text.ends_with('…'), right > 0);
        let [start, end] = hit.highlights[0];
        assert_eq!(
            &hit.text.encode_utf16().collect::<Vec<_>>()[start..end],
            "🚀".encode_utf16().collect::<Vec<_>>()
        );
    }

    #[test_case("target", "t a r g e t\ntarget here", "target here"; "strongest_line")]
    #[test_case("alpha beta", "alpha\nbeta", "alpha"; "across_lines")]
    fn body_snippet(q: &str, text: &str, expected: &str) {
        assert_eq!(
            QueryMatcher::new(q).note("x", "y", text).unwrap().1.text,
            expected
        );
    }

    #[test_case("target")]
    fn name_beats_heading_beats_body(q: &str) {
        let mut m = QueryMatcher::new(q);
        assert!(m.note(q, "", "").unwrap().0 > m.note("", q, "").unwrap().0);
        assert!(m.note("", q, "").unwrap().0 > m.note("", "", q).unwrap().0);
    }

    #[test_case("target", "t a r g e t", "tar-get"; "compact_contents")]
    fn compact_fuzzy_content_and_unrestricted_names(q: &str, scattered: &str, compact: &str) {
        let mut matcher = QueryMatcher::new(q);
        assert!(matcher.best([("name", scattered)]).is_some());
        for field in ["body", "heading", "description", "belongs", "excludes"] {
            assert!(matcher.best([(field, scattered)]).is_none());
            assert!(
                matcher.best([(field, q)]).unwrap().0 > matcher.best([(field, compact)]).unwrap().0
            );
        }
    }

    #[test_case(188; "long_contiguous_match")]
    #[test_case(200; "full_window_match")]
    fn snippet_keeps_both_ends(len: usize) {
        let q = "x".repeat(len);
        let text = format!("{}{}{}", "a".repeat(100), q, "b".repeat(100));
        let hit = QueryMatcher::new(&q).note("", "", &text).unwrap().1;
        assert!(hit.text.contains(&q));
        assert_eq!(hit.text.chars().count(), SNIPPET);
    }
}
