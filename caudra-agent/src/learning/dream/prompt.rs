//! The dreamer's task prompt: its instructions, then each note on the
//! worklist with why it is there and the notes shown beside it.

use std::collections::HashMap;
use std::fmt::Write;

use super::ShownNote;
use super::worklist::{Candidate, Source};

const PROMPT: &str = include_str!("../../prompts/dreamer.md");

pub fn prompt(picked: &[Candidate], shown: &HashMap<String, ShownNote>) -> String {
    let mut prompt = format!("{PROMPT}\n## Notes\n");
    for candidate in picked {
        let Some(note) = shown.get(&candidate.address) else {
            continue;
        };
        let _ = write!(
            prompt,
            "\n### `{}`\n\nWhy: {}\n",
            candidate.address,
            reason(candidate)
        );
        push_note(&mut prompt, note);
        for address in &candidate.beside {
            if let Some(beside) = shown.get(address) {
                let _ = write!(
                    prompt,
                    "\n### `{address}`, shown beside `{}`\n",
                    candidate.address
                );
                push_note(&mut prompt, beside);
            }
        }
    }
    prompt
}

fn reason(candidate: &Candidate) -> String {
    let detail = candidate.detail.trim();
    let why = match candidate.source {
        Source::Contradicted => "later history contradicts it",
        Source::Duplicate => "it looks like a duplicate of the notes shown beside it",
        Source::FailedCheck => "a check of what it names failed",
        Source::Volatile => {
            "it records a status that goes stale, and nobody confirmed it for a month"
        }
        Source::RecalledUnread => "recall named it often, and no session read it",
        Source::New => "it is new since the last dream; the older notes nearest it follow",
    };
    match detail.is_empty() {
        true => format!("{why}."),
        false => format!("{why}: {detail}"),
    }
}

fn push_note(prompt: &mut String, note: &ShownNote) {
    if !note.cues.is_empty() {
        let _ = writeln!(prompt, "\nCue words: {}", note.cues.join(", "));
    }
    let _ = write!(prompt, "\n<note>\n{}\n</note>\n", note.body.trim_end());
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::learning::dream::Place;

    const OLDER: &str = "release.md";
    const NEWER: &str = "publishing.md";
    const OLDER_BODY: &str = "# Release\nBump the version, then tag.";
    const NEWER_BODY: &str = "# Publishing\nTag after bumping the version.";
    const CUE: &str = "publish";

    #[test]
    fn a_duplicate_is_shown_with_its_reason_and_the_note_beside_it() {
        let shown = HashMap::from([
            (
                OLDER.to_owned(),
                ShownNote::new(
                    Place::Project,
                    OLDER.to_owned(),
                    OLDER_BODY.to_owned(),
                    vec![CUE.to_owned()],
                ),
            ),
            (
                NEWER.to_owned(),
                ShownNote::new(
                    Place::Project,
                    NEWER.to_owned(),
                    NEWER_BODY.to_owned(),
                    Vec::new(),
                ),
            ),
        ]);
        let picked = [Candidate {
            address: OLDER.to_owned(),
            source: Source::Duplicate,
            detail: String::new(),
            beside: vec![NEWER.to_owned()],
            judged: BTreeMap::new(),
        }];

        let prompt = prompt(&picked, &shown);

        let notes = &prompt[prompt.find("## Notes").unwrap()..];
        let older = notes.find(OLDER_BODY).unwrap();
        let newer = notes.find(NEWER_BODY).unwrap();
        assert!(older < newer);
        assert!(notes.contains("duplicate of the notes shown beside it"));
        assert!(notes.contains(&format!("Cue words: {CUE}")));
        assert!(notes.contains(&format!("shown beside `{OLDER}`")));
    }
}
