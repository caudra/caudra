use std::cell::Cell;
use std::ops::Range;
use std::path::Path;

use globset::GlobSet;
use grep_matcher::{Captures, Match, Matcher};
use grep_regex::RegexMatcher;
use serde::Serialize;

use super::engine::{Query, SearchError, build_globs, build_matcher, walk};
use crate::fs::confined::MAX_FILE_BYTES;

pub struct Replacement {
    matcher: RegexMatcher,
    include: Option<GlobSet>,
    exclude: Option<GlobSet>,
    replacement: String,
    regex: bool,
}

#[derive(Debug, Serialize)]
pub struct Edit {
    pub line: usize,
    pub column: usize,
    pub before: String,
    pub after: String,
    #[serde(skip)]
    range: Range<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error("Cannot match replacement: {0}")]
    Matcher(#[from] grep_matcher::NoError),
    #[error("The replacement would exceed the 8 MiB file limit")]
    TooLarge,
    #[error("The pattern or replacement splits a UTF-8 character")]
    Utf8,
}

struct BoundedCaptures<'a, C> {
    captures: &'a C,
    remaining: Cell<usize>,
    overflow: Cell<bool>,
}

impl<C: Captures> Captures for BoundedCaptures<'_, C> {
    fn len(&self) -> usize {
        self.captures.len()
    }

    fn get(&self, index: usize) -> Option<Match> {
        let found = self.captures.get(index)?;
        let Some(remaining) = self.remaining.get().checked_sub(found.len()) else {
            self.overflow.set(true);
            return None;
        };
        self.remaining.set(remaining);
        Some(found)
    }
}

impl Replacement {
    pub fn new(query: &Query, exclude: &str, replacement: String) -> Result<Self, SearchError> {
        Ok(Self {
            matcher: build_matcher(query)?,
            include: build_globs(&query.include)?,
            exclude: build_globs(exclude)?,
            replacement,
            regex: query.regex,
        })
    }

    pub fn wanted(&self, relative: &Path) -> bool {
        self.include
            .as_ref()
            .is_none_or(|globs| globs.is_match(relative))
            && self
                .exclude
                .as_ref()
                .is_none_or(|globs| !globs.is_match(relative))
    }

    pub fn paths<'a>(
        &'a self,
        root: &'a Path,
        include_ignored: bool,
    ) -> impl Iterator<Item = String> + 'a {
        walk(root, include_ignored, include_ignored).filter_map(move |entry| {
            let entry = entry.ok()?;
            if !entry.file_type()?.is_file() {
                return None;
            }
            let relative = entry.path().strip_prefix(root).ok()?;
            self.wanted(relative)
                .then(|| relative.to_str().map(|path| path.replace('\\', "/")))?
        })
    }

    /// Calls `visit` for every non-overlapping match, stopping when it returns false.
    pub fn edits(
        &self,
        text: &str,
        mut visit: impl FnMut(Edit) -> bool,
    ) -> Result<bool, EditError> {
        let mut captures = self.matcher.new_captures()?;
        let mut offset = 0;
        for (line_number, line) in text.split_inclusive('\n').enumerate() {
            let mut result = Ok(true);
            let mut column = 1;
            let mut column_offset = 0;
            self.matcher
                .captures_iter(line.as_bytes(), &mut captures, |captures| {
                    let Some(found) = captures.get(0) else {
                        return true;
                    };
                    let Some(before) = line.get(found.start()..found.end()) else {
                        result = Err(EditError::Utf8);
                        return false;
                    };
                    let after = if self.regex {
                        let bounded = BoundedCaptures {
                            captures,
                            remaining: Cell::new(MAX_FILE_BYTES as usize),
                            overflow: Cell::new(false),
                        };
                        let mut bytes = Vec::new();
                        bounded.interpolate(
                            |name| self.matcher.capture_index(name),
                            line.as_bytes(),
                            self.replacement.as_bytes(),
                            &mut bytes,
                        );
                        if bounded.overflow.get() || bytes.len() as u64 > MAX_FILE_BYTES {
                            result = Err(EditError::TooLarge);
                            return false;
                        }
                        let Ok(after) = String::from_utf8(bytes) else {
                            result = Err(EditError::Utf8);
                            return false;
                        };
                        after
                    } else {
                        self.replacement.clone()
                    };
                    column += line[column_offset..found.start()].chars().count();
                    column_offset = found.start();
                    let keep_going = visit(Edit {
                        line: line_number + 1,
                        column,
                        before: before.to_owned(),
                        after,
                        range: offset + found.start()..offset + found.end(),
                    });
                    result = Ok(keep_going);
                    keep_going
                })?;
            if !result? {
                return Ok(false);
            }
            offset += line.len();
        }
        Ok(true)
    }

    pub fn apply(&self, text: &str) -> Result<(String, usize), EditError> {
        let mut contents = String::new();
        let mut end = 0;
        let mut count = 0;
        let complete = self.edits(text, |edit| {
            let unchanged = &text[end..edit.range.start];
            if contents.len() + unchanged.len() + edit.after.len() > MAX_FILE_BYTES as usize {
                return false;
            }
            contents.push_str(unchanged);
            contents.push_str(&edit.after);
            end = edit.range.end;
            count += 1;
            true
        })?;
        if !complete || contents.len() + text.len() - end > MAX_FILE_BYTES as usize {
            return Err(EditError::TooLarge);
        }
        contents.push_str(&text[end..]);
        Ok((contents, count))
    }
}

#[cfg(test)]
mod tests {
    use super::{EditError, Replacement};
    use crate::fs::confined::MAX_FILE_BYTES;
    use crate::search::engine::Query;
    use test_case::test_case;

    #[test_case("hello", false, false, "$$1", "Hello hello\r\n", "$$1 $$1\r\n", 2; "literal_dollars_and_crlf")]
    #[test_case("(?P<name>hello) (world)", true, false, "${name}:$2:$$", "hello world\n", "hello:world:$\n", 1; "named_and_numbered_captures")]
    #[test_case("cat", false, true, "dog", "cat scatter CAT\n", "dog scatter dog\n", 2; "whole_words")]
    #[test_case("^", true, false, "> ", "a\nb\n", "> a\n> b\n", 2; "empty_matches_per_line")]
    fn replacement_matches_search_rules(
        pattern: &str,
        regex: bool,
        whole_word: bool,
        replacement: &str,
        original: &str,
        expected: &str,
        count: usize,
    ) {
        let query = Query {
            text: pattern.to_owned(),
            regex,
            whole_word,
            ..Query::default()
        };
        let replace = Replacement::new(&query, "", replacement.to_owned()).unwrap();
        assert_eq!(
            replace.apply(original).unwrap(),
            (expected.to_owned(), count)
        );
    }

    #[test_case((); "bounded_capture_expansion")]
    fn capture_expansion_is_bounded(_: ()) {
        let query = Query {
            text: "(.+)".to_owned(),
            regex: true,
            ..Query::default()
        };
        let replace = Replacement::new(&query, "", "$1$1$1".to_owned()).unwrap();
        assert!(matches!(
            replace.apply(&"a".repeat(MAX_FILE_BYTES as usize / 2)),
            Err(EditError::TooLarge)
        ));
    }
}
