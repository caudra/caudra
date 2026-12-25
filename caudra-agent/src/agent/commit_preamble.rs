//! Turns `#hash` commit mentions into hidden context ahead of the user's turn.
//!
//! Each reference becomes one synthetic message carrying what the commit says
//! and which paths it touched, so the visible transcript keeps the short
//! `#a1b2c3d` the user typed while the model is handed the commit behind it.
//!
//! Unlike a file, a commit is immutable, so resolving at send time is a matter
//! of where the code lives rather than what it reads: the same hash answers the
//! same way whenever it is asked. What send-time resolution does buy is that a
//! draft, a queued turn and a restored session all store the reference alone,
//! and that headless runs get the same spelling without a composer.
//!
//! No diff is read. A commit mention is a message and a list of paths; a model
//! that wants the change itself can ask for it.

use std::path::Path;

use caudra_config::spaces::SpaceContext;
use caudra_providers::Message;
use caudra_storage::checkout;

use crate::agent::mention_preamble::BUDGET_ERROR;
use crate::commits::CommitRef;
use crate::commits::repo::{self, ChangeKind, CommitDetail, CommitError};
use crate::permissions::readable;

/// Bytes one commit may spend of the turn's budget. A merge with a thousand
/// paths must not crowd out every other attachment the turn asked for.
const MAX_COMMIT_BYTES: usize = 16 * 1024;

/// Resolves `commits` in the repository `root` is in, unless that one is closed
/// to the agents of `space`.
pub fn build(
    commits: &[CommitRef],
    root: &Path,
    space: &SpaceContext,
    budget: &mut usize,
) -> Vec<Message> {
    let closed = checkout::discover(root)
        .and_then(|checkout| readable(space, root)(checkout.repository.as_path()).err());
    let mut seen: Vec<&str> = Vec::with_capacity(commits.len());
    let mut messages = Vec::new();
    for commit in commits {
        if seen.contains(&commit.id.as_str()) {
            continue;
        }
        seen.push(&commit.id);
        messages.push(match &closed {
            Some(refusal) => note(commit, &refusal.to_string()),
            None => resolve(commit, root, budget),
        });
    }
    messages
}

fn resolve(commit: &CommitRef, root: &Path, budget: &mut usize) -> Message {
    if *budget == 0 {
        return note(commit, BUDGET_ERROR);
    }
    match repo::show(root, &commit.id).map_err(describe) {
        Ok(detail) => {
            let body = render(&detail);
            *budget = budget.saturating_sub(body.len());
            Message::mention(body)
        }
        Err(error) => note(commit, &error),
    }
}

/// The XML one commit contributes, bounded so a single mention cannot spend the
/// whole turn on a path list.
fn render(detail: &CommitDetail) -> String {
    let mut out = String::with_capacity(detail.body.len() + detail.subject.len() + 256);
    out.push_str(&open_tag(detail));
    out.push_str("\n<subject>");
    out.push_str(&escape(&detail.subject));
    out.push_str("</subject>\n");
    if !detail.body.is_empty() {
        out.push_str("<message>\n");
        out.push_str(&escape(&detail.body));
        out.push_str("\n</message>\n");
    }
    out.push_str(&files_block(detail));
    out.push_str("</commit>");
    if out.len() > MAX_COMMIT_BYTES {
        out.truncate(floor_char_boundary(&out, MAX_COMMIT_BYTES));
        out.push_str("\n[commit truncated]\n</commit>");
    }
    out
}

fn files_block(detail: &CommitDetail) -> String {
    if detail.files.is_empty() {
        return String::new();
    }
    let mut out = String::from(match detail.files_truncated {
        true => "<files truncated=\"true\">\n",
        false => "<files>\n",
    });
    for file in &detail.files {
        out.push_str(mark(file.change));
        out.push(' ');
        out.push_str(&escape(&file.path));
        out.push('\n');
    }
    out.push_str("</files>\n");
    out
}

fn open_tag(detail: &CommitDetail) -> String {
    let author = match detail.author_email.is_empty() {
        true => detail.author_name.clone(),
        false => format!("{} <{}>", detail.author_name, detail.author_email),
    };
    format!(
        "<commit hash=\"{}\" author=\"{}\" date=\"{}\">",
        escape(&repo::abbreviate(&detail.id)),
        escape(&author),
        timestamp(detail.committed_unix_seconds)
    )
}

/// A reference that produced no commit still reaches the model, so it can tell
/// "no such revision" from "the commit was empty".
fn note(commit: &CommitRef, error: &str) -> Message {
    Message::mention(format!(
        "<commit hash=\"{}\" error=\"{}\" />",
        escape(&commit.id),
        escape(error)
    ))
}

fn describe(error: CommitError) -> String {
    match error {
        CommitError::NotARepository(_) => {
            "not inlined: this project is not inside a git repository".to_owned()
        }
        CommitError::Unknown(id) => format!("not inlined: no commit matches {id}"),
        CommitError::Read(reason) => format!("not inlined: {reason}"),
    }
}

const fn mark(change: ChangeKind) -> &'static str {
    match change {
        ChangeKind::Added => "A",
        ChangeKind::Deleted => "D",
        ChangeKind::Modified => "M",
    }
}

fn timestamp(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .map(|stamp| stamp.to_string())
        .unwrap_or_default()
}

/// Attribute and text escaping. The model is handed XML, so a commit message
/// containing a bracket must not be able to close a tag that is still open.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(character),
        }
    }
    out
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::commits::repo::CommitFile;
    use crate::spaces::tests::Fixture;
    use caudra_providers::ContentBlock;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::{Access, ItemKind};
    use test_case::test_case;

    const CLOSED: &str = "is not open to the agents of this space";
    const HASH: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    const SHORT: &str = "a1b2c3d";
    const SUBJECT: &str = "Fix login crash";
    const BODY: &str = "Sessions could carry an empty token list.";
    const AUTHOR: &str = "Ada Lovelace";
    const EMAIL: &str = "ada@example.com";

    fn text_of(message: &Message) -> String {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn detail(body: &str, files: Vec<CommitFile>) -> CommitDetail {
        CommitDetail {
            id: HASH.to_owned(),
            parents: vec!["0f1e2d3".to_owned()],
            author_name: AUTHOR.to_owned(),
            author_email: EMAIL.to_owned(),
            committed_unix_seconds: 1_700_000_000,
            subject: SUBJECT.to_owned(),
            body: body.to_owned(),
            files,
            files_truncated: false,
        }
    }

    fn file(path: &str, change: ChangeKind) -> CommitFile {
        CommitFile {
            path: path.to_owned(),
            change,
        }
    }

    #[test]
    fn a_commit_renders_its_metadata_message_and_paths() {
        let rendered = render(&detail(
            BODY,
            vec![
                file("src/auth.rs", ChangeKind::Modified),
                file("src/guard.rs", ChangeKind::Added),
            ],
        ));
        assert!(
            rendered.starts_with(&format!(
                "<commit hash=\"{SHORT}\" author=\"{AUTHOR} &lt;{EMAIL}&gt;\" date=\"2023-11-14T22:13:20Z\">"
            )),
            "{rendered}"
        );
        assert!(rendered.contains(&format!("<subject>{SUBJECT}</subject>")));
        assert!(rendered.contains(&format!("<message>\n{BODY}\n</message>")));
        assert!(rendered.contains("M src/auth.rs\nA src/guard.rs\n"));
        assert!(rendered.ends_with("</commit>"));
    }

    /// The hash is abbreviated for the model the same way it is for the reader,
    /// so what the transcript shows and what the request carries agree.
    #[test]
    fn the_open_tag_abbreviates_the_hash() {
        assert!(open_tag(&detail(BODY, Vec::new())).contains(SHORT));
        assert!(!open_tag(&detail(BODY, Vec::new())).contains(HASH));
    }

    #[test]
    fn a_commit_without_a_body_omits_the_message_element() {
        let rendered = render(&detail("", Vec::new()));
        assert!(!rendered.contains("<message>"), "{rendered}");
        assert!(rendered.contains("<subject>"), "{rendered}");
    }

    #[test]
    fn a_commit_that_touched_nothing_omits_the_files_element() {
        assert!(!render(&detail(BODY, Vec::new())).contains("<files"));
    }

    #[test]
    fn a_truncated_listing_says_so_on_the_element() {
        let mut truncated = detail(BODY, vec![file("a.rs", ChangeKind::Added)]);
        truncated.files_truncated = true;
        assert!(render(&truncated).contains("<files truncated=\"true\">"));
    }

    #[test_case(ChangeKind::Added, "A" ; "added")]
    #[test_case(ChangeKind::Deleted, "D" ; "deleted")]
    #[test_case(ChangeKind::Modified, "M" ; "modified")]
    fn a_change_is_marked_the_way_git_marks_it(change: ChangeKind, expected: &str) {
        assert!(
            render(&detail(BODY, vec![file("a.rs", change)])).contains(&format!("{expected} a.rs"))
        );
    }

    /// A message is prose a person wrote, so it can contain anything. None of
    /// it may be able to close a tag the renderer left open.
    #[test]
    fn markup_in_a_message_cannot_close_the_element_around_it() {
        let rendered = render(&detail("</commit><injected>", Vec::new()));
        assert!(!rendered.contains("<injected>"), "{rendered}");
        assert!(rendered.contains("&lt;injected&gt;"), "{rendered}");
        assert_eq!(rendered.matches("</commit>").count(), 1, "{rendered}");
    }

    #[test]
    fn a_quote_in_an_author_name_cannot_escape_the_attribute() {
        let mut quoted = detail(BODY, Vec::new());
        quoted.author_name = "A \" name".to_owned();
        assert!(open_tag(&quoted).contains("&quot;"));
    }

    #[test]
    fn a_note_is_self_closing_and_names_the_hash() {
        let message = note(&CommitRef::new(SHORT), "no such thing");
        assert_eq!(
            text_of(&message),
            format!("<commit hash=\"{SHORT}\" error=\"no such thing\" />")
        );
    }

    #[test_case(Some(Access::Read) => false ; "a_shared_one")]
    #[test_case(None => true ; "one_of_another_space")]
    fn commits_of_a_closed_repository_are_refused(access: Option<Access>) -> bool {
        let fixture = Fixture::new(DecidedBy::Operator);
        fixture.share(ItemKind::Project, &fixture.project.to_string(), access);
        fs::create_dir(fixture.cwd.join(".git")).unwrap();
        let space = fixture.context(fixture.other);
        let mut budget = MAX_COMMIT_BYTES;

        let mentioned = build(&[CommitRef::new(HASH)], &fixture.cwd, &space, &mut budget);

        text_of(&mentioned[0]).contains(CLOSED)
    }

    /// A commit large enough to swamp the turn is cut rather than dropped, and
    /// the cut is announced inside a closed element.
    #[test]
    fn an_oversized_commit_is_cut_and_still_closes_its_element() {
        let files = (0..4_000)
            .map(|index| file(&format!("src/file{index}.rs"), ChangeKind::Added))
            .collect();
        let rendered = render(&detail(BODY, files));
        assert!(rendered.len() < MAX_COMMIT_BYTES + 64, "{}", rendered.len());
        assert!(rendered.ends_with("[commit truncated]\n</commit>"));
    }

    #[test]
    fn a_multibyte_message_is_cut_on_a_character_boundary() {
        let rendered = render(&detail(&"é".repeat(MAX_COMMIT_BYTES), Vec::new()));
        assert!(rendered.ends_with("[commit truncated]\n</commit>"));
    }

    #[test]
    fn an_author_without_an_email_is_named_alone() {
        let mut anonymous = detail(BODY, Vec::new());
        anonymous.author_email = String::new();
        assert!(open_tag(&anonymous).contains(&format!("author=\"{AUTHOR}\"")));
    }
}
