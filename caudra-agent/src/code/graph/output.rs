//! What a `graph` call reports: the structured output a card, the web and a session replay read,
//! kept serde-stable because sessions store it.
//!
//! `ToolOutput::Graph` carries one [`GraphOutput`]. Its JSON is
//! `{ action, path, media?, before_media?, size?, changes?, review?, problems?, more_problems?,
//! text }`:
//! `path` is the graph's canonical path, `media` the version the call left or read when it read
//! the file's bytes, and `before_media` the version a patch started from or a diff compared with.
//! `size` counts what the version holds, `changes` what a write or a diff changed, `review` what a
//! proposal, a review or the queue counted, and `problems`
//! lists the first [`MAX_LISTED_PROBLEMS`] of the validator's diagnostics, with `more_problems`
//! counting the rest. `text` is what the model reads: a read's answer, a handle, or a diff's
//! fenced summary.

use caudra_graph::{Document, Kind};
use caudra_storage::media::StoredMedia;
use serde::{Deserialize, Serialize};

use crate::media_diff::GraphCounts;
use crate::types::{counted, tally};

/// The most diagnostics a card lists; `more_problems` counts the rest.
pub const MAX_LISTED_PROBLEMS: usize = 5;
const UNCHANGED: &str = "unchanged";
const VALID: &str = "valid";
const MANIFEST_CHANGED: &str = "manifest changed";
const NODE_NOUN: &str = "node";
const LINK_NOUN: &str = "link";
const CLAIM_NOUN: &str = "claim";
const PROBLEM_NOUN: &str = "problem";
const MORE_PROBLEM: &str = "more problem";
const MORE_PROBLEMS: &str = "more problems";
const SEPARATOR: &str = ", ";
const PATH_SEPARATOR: &str = " · ";
const PROBLEM_BULLET: &str = "- ";
const PROPOSED: &str = "proposed";
const REVIEWED: &str = "reviewed";
const JUDGED: &str = "judged";
const WAITING: &str = "waiting";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphAction {
    Create,
    Open,
    Schema,
    Get,
    Find,
    Neighbors,
    Paths,
    Evidence,
    Claims,
    Facts,
    Query,
    Resolve,
    Queue,
    Patch,
    Propose,
    Review,
    Validate,
    Diff,
}

impl GraphAction {
    pub const ALL: [Self; 18] = [
        Self::Create,
        Self::Open,
        Self::Schema,
        Self::Get,
        Self::Find,
        Self::Neighbors,
        Self::Paths,
        Self::Evidence,
        Self::Claims,
        Self::Facts,
        Self::Query,
        Self::Resolve,
        Self::Queue,
        Self::Patch,
        Self::Propose,
        Self::Review,
        Self::Validate,
        Self::Diff,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Open => "open",
            Self::Schema => "schema",
            Self::Get => "get",
            Self::Find => "find",
            Self::Neighbors => "neighbors",
            Self::Paths => "paths",
            Self::Evidence => "evidence",
            Self::Claims => "claims",
            Self::Facts => "facts",
            Self::Query => "query",
            Self::Resolve => "resolve",
            Self::Queue => "queue",
            Self::Patch => "patch",
            Self::Propose => "propose",
            Self::Review => "review",
            Self::Validate => "validate",
            Self::Diff => "diff",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call writes the graph file.
    pub fn writes(self) -> bool {
        matches!(
            self,
            Self::Create | Self::Patch | Self::Propose | Self::Review
        )
    }

    /// Whether a card shows the model's text: a read's answer or a diff's summary, rather than
    /// the handle a card already tells by its counts.
    fn shows_text(self) -> bool {
        !matches!(
            self,
            Self::Create | Self::Open | Self::Patch | Self::Propose | Self::Review | Self::Validate
        )
    }
}

/// What a version of a graph holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSize {
    pub nodes: usize,
    pub links: usize,
    pub claims: usize,
}

impl GraphSize {
    pub fn of(document: &Document) -> Self {
        let count = |kind| document.records_of(&kind).len();
        Self {
            nodes: count(Kind::Object),
            links: count(Kind::Link),
            claims: count(Kind::Claim),
        }
    }

    fn told(&self) -> String {
        [
            (self.nodes, NODE_NOUN),
            (self.links, LINK_NOUN),
            (self.claims, CLAIM_NOUN),
        ]
        .map(|(count, noun)| counted(count, noun))
        .join(SEPARATOR)
    }
}

/// What a `propose`, `review` or `queue` call counted: records proposed, reviews written,
/// entries a decision model judged, what was already in the file, and entries waiting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCounts {
    pub proposed: usize,
    pub reviewed: usize,
    pub suggested: usize,
    pub unchanged: usize,
    pub waiting: usize,
}

impl ReviewCounts {
    fn told(&self, action: GraphAction) -> String {
        if action == GraphAction::Queue {
            return format!("{} {WAITING}", self.waiting);
        }
        let told: Vec<String> = [
            (self.proposed, PROPOSED),
            (self.reviewed, REVIEWED),
            (self.suggested, JUDGED),
            (self.unchanged, UNCHANGED),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect();
        match told.is_empty() {
            true => UNCHANGED.to_owned(),
            false => told.join(SEPARATOR),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphOutput {
    pub action: GraphAction,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<StoredMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_media: Option<StoredMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<GraphSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<GraphCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewCounts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more_problems: usize,
    pub text: String,
}

impl GraphOutput {
    /// A card for `action` on the graph at `path` that tells the model `text`.
    pub fn of(action: GraphAction, path: String, text: String) -> Self {
        Self {
            action,
            path,
            media: None,
            before_media: None,
            size: None,
            changes: None,
            review: None,
            problems: Vec::new(),
            more_problems: 0,
            text,
        }
    }

    /// Lists the first of `problems` and counts the rest.
    pub fn list_problems<T: ToString>(&mut self, problems: &[T]) {
        self.problems = problems
            .iter()
            .take(MAX_LISTED_PROBLEMS)
            .map(ToString::to_string)
            .collect();
        self.more_problems = problems.len() - self.problems.len();
    }

    pub fn problem_count(&self) -> usize {
        self.problems.len() + self.more_problems
    }

    /// What a card's header says: whether a check found problems, what a proposal, a review
    /// or the queue counted, what a patch or a diff changed, else what the version holds. Any
    /// other read through the engine has none.
    pub fn annotation(&self) -> Option<String> {
        if self.action == GraphAction::Validate {
            return Some(match self.problem_count() {
                0 => VALID.to_owned(),
                count => counted(count, PROBLEM_NOUN),
            });
        }
        if let Some(review) = &self.review {
            return Some(review.told(self.action));
        }
        let Some(changes) = &self.changes else {
            return self.size.as_ref().map(GraphSize::told);
        };
        let mut counts: Vec<String> = [
            (changes.added, "added"),
            (changes.changed, "changed"),
            (changes.removed, "removed"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, verb)| format!("{count} {verb}"))
        .collect();
        if changes.manifest > 0 {
            counts.push(MANIFEST_CHANGED.to_owned());
        }
        Some(match counts.is_empty() {
            true => UNCHANGED.to_owned(),
            false => counts.join(SEPARATOR),
        })
    }

    /// What the card's body shows, the graph named `shown`: the path with what the version holds
    /// when the header tells something else, the problems, and a read's answer or a diff's
    /// summary.
    pub fn display_text(&self, shown: &str) -> String {
        let mut lines = vec![match &self.size {
            Some(size) if self.annotation().as_deref() != Some(&size.told()) => {
                format!("{shown}{PATH_SEPARATOR}{}", size.told())
            }
            _ => shown.to_owned(),
        }];
        if self.action != GraphAction::Validate && self.problem_count() > 0 {
            lines.push(counted(self.problem_count(), PROBLEM_NOUN));
        }
        lines.extend(
            self.problems
                .iter()
                .map(|problem| format!("{PROBLEM_BULLET}{problem}")),
        );
        if self.more_problems > 0 {
            lines.push(format!(
                "{PROBLEM_BULLET}{}",
                tally(self.more_problems, MORE_PROBLEM, MORE_PROBLEMS)
            ));
        }
        if self.action.shows_text() {
            lines.push(self.text.clone());
        }
        lines.join("\n")
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PATH: &str = "deps.cgraph";
    const ANSWER: &str = "{\"items\":[]}";
    const PROBLEM: &str = "o_app: types names t:software/Missing, which no type declares";

    fn output(action: GraphAction) -> GraphOutput {
        GraphOutput::of(action, PATH.to_owned(), ANSWER.to_owned())
    }

    fn changes(added: usize, changed: usize, removed: usize, manifest: usize) -> GraphCounts {
        GraphCounts {
            changed,
            added,
            removed,
            manifest,
        }
    }

    #[test_case(GraphAction::Validate, None, None, 0, Some("valid") ; "a_valid_check")]
    #[test_case(GraphAction::Validate, None, None, 7, Some("7 problems") ; "a_failed_check")]
    #[test_case(GraphAction::Patch, None, Some(changes(2, 1, 0, 0)), 0, Some("2 added, 1 changed") ; "a_patch")]
    #[test_case(GraphAction::Diff, None, Some(changes(0, 0, 1, 1)), 0, Some("1 removed, manifest changed") ; "a_diff_of_the_manifest")]
    #[test_case(GraphAction::Diff, None, Some(GraphCounts::default()), 0, Some("unchanged") ; "an_empty_diff")]
    #[test_case(GraphAction::Open, Some(GraphSize { nodes: 1, links: 0, claims: 3 }), None, 0, Some("1 node, no links, 3 claims") ; "an_open")]
    #[test_case(GraphAction::Find, None, None, 0, None ; "a_read")]
    #[test_case(GraphAction::Propose, None, Some(changes(4, 0, 0, 0)), 0, Some("2 proposed, 1 judged, 1 unchanged") ; "a_proposal_tells_its_counts_over_its_changes")]
    #[test_case(GraphAction::Review, None, None, 0, Some("unchanged") ; "a_review_that_wrote_nothing")]
    #[test_case(GraphAction::Queue, None, None, 0, Some("3 waiting") ; "the_queue")]
    fn the_header_tells_problems_then_changes_then_size(
        action: GraphAction,
        size: Option<GraphSize>,
        changes: Option<GraphCounts>,
        problems: usize,
        expected: Option<&str>,
    ) {
        let mut output = output(action);
        output.size = size;
        output.changes = changes;
        output.review = match action {
            GraphAction::Propose => Some(ReviewCounts {
                proposed: 2,
                suggested: 1,
                unchanged: 1,
                ..ReviewCounts::default()
            }),
            GraphAction::Review => Some(ReviewCounts::default()),
            GraphAction::Queue => Some(ReviewCounts {
                waiting: 3,
                ..ReviewCounts::default()
            }),
            _ => None,
        };
        output.list_problems(&vec![PROBLEM; problems]);
        assert_eq!(output.annotation().as_deref(), expected);
    }

    #[test]
    fn a_card_lists_the_first_problems_and_counts_the_rest() {
        let mut output = output(GraphAction::Open);
        output.size = Some(GraphSize::default());
        output.list_problems(&[PROBLEM; MAX_LISTED_PROBLEMS + 2]);

        let shown = output.display_text(PATH);

        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines[0], PATH);
        assert_eq!(lines[1], format!("{} problems", MAX_LISTED_PROBLEMS + 2));
        assert_eq!(lines.len(), 2 + MAX_LISTED_PROBLEMS + 1);
        assert_eq!(lines.last(), Some(&"- 2 more problems"));
        assert!(!shown.contains(ANSWER), "{shown}");
    }

    #[test_case(GraphAction::Find, true ; "a_read_shows_its_answer")]
    #[test_case(GraphAction::Patch, false ; "a_patch_leaves_its_handle_to_the_model")]
    fn a_card_shows_the_models_text_only_for_reads_and_diffs(action: GraphAction, shown: bool) {
        let mut output = output(action);
        output.size = Some(GraphSize::default());
        output.changes = Some(changes(1, 0, 0, 0));
        let text = output.display_text(PATH);
        assert_eq!(text.contains(ANSWER), shown, "{text}");
        assert!(text.starts_with(&format!("{PATH} · no nodes")), "{text}");
    }

    #[test]
    fn an_output_survives_a_session_round_trip() {
        let mut output = output(GraphAction::Patch);
        output.changes = Some(changes(1, 2, 3, 0));
        output.list_problems(&[PROBLEM]);
        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["action"], "patch");
        assert_eq!(serde_json::from_value::<GraphOutput>(json).unwrap(), output);
    }
}
