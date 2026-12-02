//! Model-facing renderings for filesystem tool results.
//!
//! A tool result carries two forms. The structured record is the canonical data
//! a program consumes; the content block is what a model reads. Serializing the
//! record into the content block makes every result carry its payload twice, so
//! each output type instead renders the one view a reader needs.
//!
//! A field is dropped from the structured record only when it is exactly
//! derivable from a field that remains, so nothing here is lossy: `numberedText`
//! follows from `text` and `lineStart`, a directory listing from its entry
//! details, and a combined patch from the per-file patches.

use std::borrow::Cow;

use crate::types::{
    FileApplyPatchOutput, FileEditOutput, FileGlobOutput, FileGrepOutput, FileReadOutput,
    FileWriteOutput,
};

/// Renders the content block for a tool result.
///
/// Public because a native host renders the same content block the MCP adapter
/// does. A host that re-derived it would carry the payload twice for exactly the
/// reason above, and would have to restate every truncation notice.
pub trait ModelText {
    fn model_text(&self) -> Cow<'_, str>;
}

/// Says that a read's `limit` was over the line cap and was lowered to it. A native host appends the
/// same sentence to its own rendering.
#[must_use]
pub fn limit_clamped_notice(max_lines: usize) -> String {
    format!("[limit clamped to {max_lines} lines, the most one read returns]")
}

fn read_continuation_notice(line_end: usize, total_lines: usize) -> String {
    format!(
        "[truncated: showing lines up to {line_end} of {total_lines}; continue with offset={}]",
        line_end + 1
    )
}

impl ModelText for FileReadOutput {
    fn model_text(&self) -> Cow<'_, str> {
        match self {
            Self::File {
                numbered_text,
                line_end,
                total_lines,
                truncated,
                limit_clamped_to,
                read_only_notice,
                ..
            } => {
                let notices = limit_clamped_to
                    .map(limit_clamped_notice)
                    .into_iter()
                    .chain(
                        (*truncated && line_end < total_lines)
                            .then(|| read_continuation_notice(*line_end, *total_lines)),
                    );
                let mut text = Cow::Borrowed(numbered_text.as_str());
                for notice in notices {
                    let text = text.to_mut();
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&notice);
                }
                match read_only_notice {
                    Some(notice) => Cow::Owned(format!("{notice}\n\n{text}")),
                    None => text,
                }
            }
            Self::Directory { entries, .. } => Cow::Owned(entries.join("\n")),
        }
    }
}

impl ModelText for FileGlobOutput {
    fn model_text(&self) -> Cow<'_, str> {
        let mut text = self
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        // Without this the content block is indistinguishable from a complete
        // result, so a reader cannot tell that narrowing the query is needed.
        if self.truncated {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&if self.scan_complete {
                format!(
                    "[truncated: showing {} of {} matching files]",
                    self.count, self.total
                )
            } else if self.total > self.count {
                format!(
                    "[truncated: showing {} of at least {} matching files; scan stopped early]",
                    self.count, self.total
                )
            } else {
                // Nothing was withheld by the result cap, so quoting a total
                // that equals the shown count would only look like a complete
                // answer. The scan itself is what was cut short.
                format!(
                    "[truncated: showing {} matching files; scan stopped early]",
                    self.count
                )
            });
        }
        append_traversal_notes(
            &mut text,
            self.ignored,
            self.ignore_complete,
            &self.pruned_repositories,
        );
        Cow::Owned(text)
    }
}

impl ModelText for FileGrepOutput {
    fn model_text(&self) -> Cow<'_, str> {
        // grep's own separators: `:` marks a hit, `-` a context line, and `--`
        // stands between runs that are not adjacent in the file. A result with no
        // context has no runs to delimit, so it stays a plain list of hits.
        let windowed = self.rows.iter().any(|row| !row.matched);
        let mut lines = Vec::with_capacity(self.rows.len());
        let mut previous: Option<(&str, usize)> = None;
        for row in &self.rows {
            let adjacent = previous
                .is_some_and(|(path, line)| path == row.relative_path && line + 1 == row.line);
            if windowed && previous.is_some() && !adjacent {
                lines.push("--".to_owned());
            }
            let separator = if row.matched { ':' } else { '-' };
            lines.push(format!(
                "{}:{}{} {}",
                row.relative_path, row.line, separator, row.text
            ));
            previous = Some((&row.relative_path, row.line));
        }
        let mut text = lines.join("\n");
        if self.truncated {
            if !text.is_empty() {
                text.push('\n');
            }
            // "showing" keeps this from reading as the complete match count:
            // the search stops at its result cap, and the protocol ceiling can
            // shorten the returned rows further.
            text.push_str(&format!(
                "[truncated: showing {} matches from {} of {} files searched]",
                self.matches, self.files_scanned, self.files_listed
            ));
        }
        append_traversal_notes(&mut text, self.ignored, self.ignore_complete, &[]);
        Cow::Owned(text)
    }
}

/// States what the traversal declined to look at.
///
/// A result narrowed by ignore rules or a repository boundary reads exactly like a result from a
/// tree that never held those files. The reader needs to know which it got, and how to ask again.
fn append_traversal_notes(
    text: &mut String,
    ignored: usize,
    ignore_complete: bool,
    pruned_repositories: &[String],
) {
    let mut notes = Vec::new();
    if ignored > 0 {
        notes.push(format!("{ignored} entries excluded by .gitignore"));
    }
    if !ignore_complete {
        notes.push(
            "ignore rules were only partly read, so the exclusions are incomplete".to_owned(),
        );
    }
    if !pruned_repositories.is_empty() {
        notes.push(format!(
            "not traversed because they are separate repositories: {}; pass one as `path` to search it",
            pruned_repositories.join(", ")
        ));
    }
    if notes.is_empty() {
        return;
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&format!("[{}]", notes.join("; ")));
}

impl ModelText for FileWriteOutput {
    fn model_text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.diff.patch)
    }
}

impl ModelText for FileEditOutput {
    fn model_text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.diff.patch)
    }
}

impl ModelText for FileApplyPatchOutput {
    fn model_text(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.diff)
    }
}

#[cfg(test)]
mod tests {
    use super::ModelText;
    use crate::types::{FileGlobOutput, FileGrepOutput, FileListing};

    fn glob(count: usize, total: usize, scan_complete: bool, truncated: bool) -> FileGlobOutput {
        FileGlobOutput {
            cwd: "/root".into(),
            relative_path: ".".into(),
            pattern: "**/*.rs".into(),
            files: (0..count)
                .map(|index| FileListing {
                    path: format!("/root/{index}.rs"),
                    relative_path: format!("{index}.rs"),
                    size_bytes: None,
                    line_count: None,
                })
                .collect(),
            count,
            total,
            scan_complete,
            truncated,
            ignored: 0,
            ignore_complete: true,
            pruned_repositories: Vec::new(),
        }
    }

    #[test]
    fn a_complete_result_carries_no_marker() {
        assert_eq!(glob(2, 2, true, false).model_text(), "0.rs\n1.rs");
    }

    #[test]
    fn a_truncated_result_states_what_was_withheld() {
        assert_eq!(
            glob(2, 9, true, true).model_text(),
            "0.rs\n1.rs\n[truncated: showing 2 of 9 matching files]"
        );
        assert_eq!(
            glob(2, 9, false, true).model_text(),
            "0.rs\n1.rs\n[truncated: showing 2 of at least 9 matching files; scan stopped early]"
        );
        // A stalled scan that withheld nothing must not quote a total, which
        // would read as a complete answer.
        assert_eq!(
            glob(0, 0, false, true).model_text(),
            "[truncated: showing 0 matching files; scan stopped early]"
        );
    }

    #[test]
    fn a_truncated_grep_result_states_its_scan_coverage() {
        let output = FileGrepOutput {
            cwd: "/root".into(),
            relative_path: ".".into(),
            pattern: "x".into(),
            include: None,
            rows: Vec::new(),
            matches: 0,
            files_scanned: 3,
            files_listed: 40,
            truncated: true,
            ignored: 0,
            ignore_complete: true,
            revisions: Default::default(),
        };
        assert_eq!(
            output.model_text(),
            "[truncated: showing 0 matches from 3 of 40 files searched]"
        );
    }
}
