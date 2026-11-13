//! Pull requests, written: comments, thread replies and resolution,
//! reviews, merges and state.

use serde::Serialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use super::api::{Api, Empty, decode, message, repo_path};
use super::pulls::{
    CLOSED, COMMENTS, ISSUES, OPEN, PULLS, REVIEWS, base_repository, fresh_pull, merge_methods,
    merge_style, review_of,
};
use super::wire::{
    APPROVED, COMMENT, IssueComment, PullRequest, PullReview, REQUEST_CHANGES, ReviewComment,
    drafted, undrafted,
};
use super::{Flavor, Forge, version};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestReview;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestRef, Comment, DraftComment, MergeSubmission, NewChangeRequest,
    RepoRef, Review, ReviewSubmission, ReviewVerdict, Side, TargetState,
};
use crate::transport::{Method, Response};

pub(super) const MERGE: &str = "merge";
const REPLIES: &str = "replies";
const RESOLVE: &str = "resolve";
const UNRESOLVE: &str = "unresolve";
const MERGE_STYLE_FIELD: &str = "Do";
const MERGE_TITLE_FIELD: &str = "MergeTitleField";
const MERGE_MESSAGE_FIELD: &str = "MergeMessageField";
const SNAKE_MERGE_STYLE_FIELD: &str = "do";
const SNAKE_MERGE_TITLE_FIELD: &str = "merge_title_field";
const SNAKE_MERGE_MESSAGE_FIELD: &str = "merge_message_field";
const HEAD_COMMIT_FIELD: &str = "head_commit_id";
const DELETE_BRANCH_FIELD: &str = "delete_branch_after_merge";
const WHEN_CHECKS_SUCCEED_FIELD: &str = "merge_when_checks_succeed";
const NOT_MERGEABLE: u16 = 405;
const HEAD_MOVED: u16 = 409;
const UNPROCESSABLE: u16 = 422;
pub(super) const INCOMPLETE: &str = "A pull request needs a title, a head branch and a base branch";
pub(super) const METHOD_REFUSED: &str = "This repository does not merge that way";
pub(super) const CANNOT_MERGE: &str = "This pull request cannot merge as it stands";
pub(super) const NO_REPLIES: &str =
    "Replying to a review thread needs Gitea 1.27 or Forgejo 18 or later";
pub(super) const NO_RESOLVING: &str =
    "Resolving a review thread needs Gitea 1.26 or Forgejo 18 or later";
pub(super) const UNKNOWN_THREAD: &str = "is not a review thread of this pull request";
pub(super) const ONE_LINE_ONLY: &str = "Gitea comments on one line at a time";
pub(super) const RANGES_NEED_FORGEJO_16: &str =
    "Comments on a range of lines need Forgejo 16 or later";

#[derive(Serialize)]
struct CreateBody<'a> {
    head: &'a str,
    base: &'a str,
    title: &'a str,
    body: &'a str,
}

#[derive(Serialize)]
pub(super) struct BodyOnly<'a> {
    pub body: &'a str,
}

#[derive(Serialize)]
struct StateBody {
    state: &'static str,
}

#[derive(Serialize)]
struct TitleBody<'a> {
    title: &'a str,
}

#[derive(Serialize)]
struct LineComment<'a> {
    path: &'a str,
    body: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_position: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_position: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra_lines_count: Option<u64>,
}

#[derive(Serialize)]
struct ReviewBody<'a> {
    event: &'static str,
    body: &'a str,
    comments: Vec<LineComment<'a>>,
}

impl ChangeRequestReview for Forge {
    fn create(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        change: &NewChangeRequest,
    ) -> Result<ChangeRequest, IntegrationError> {
        if [&change.title, &change.head, &change.base]
            .iter()
            .any(|field| field.trim().is_empty())
        {
            return Err(IntegrationError::Invalid(INCOMPLETE.to_owned()));
        }
        let title = if change.draft {
            drafted(&change.title)
        } else {
            undrafted(&change.title).to_owned()
        };
        let api = Api::new(connection)?;
        let response = api.write(
            Method::Post,
            &repo_path(repo, &[PULLS])?,
            &CreateBody {
                head: &change.head,
                base: &change.base,
                title: &title,
                body: &change.body,
            },
        )?;
        if !response.is_success() {
            return Err(api.refusal(&response));
        }
        connection.forget_answers();
        Ok(decode::<PullRequest>(&response.body)?.summary())
    }

    fn comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let number = change.number.to_string();
        let comment: IssueComment = Api::new(connection)?.send_json(
            Method::Post,
            &repo_path(&change.repo, &[ISSUES, &number, COMMENTS])?,
            &BodyOnly { body },
        )?;
        Ok(own(comment.into_comment(None)))
    }

    fn reply(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        thread_id(thread)?;
        let api = Api::new(connection)?;
        if !version::server(&api, self.flavor)?.replies() {
            return Err(IntegrationError::Unsupported(NO_REPLIES.to_owned()));
        }
        let number = change.number.to_string();
        let comment = api
            .gated::<ReviewComment>(
                Method::Post,
                &repo_path(&change.repo, &[PULLS, &number, COMMENTS, thread, REPLIES])?,
                &BodyOnly { body },
                NO_REPLIES,
            )?
            .ok_or_else(|| IntegrationError::Unsupported(NO_REPLIES.to_owned()))?;
        Ok(own(comment.into_comment(None)))
    }

    fn set_resolved(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        resolved: bool,
    ) -> Result<(), IntegrationError> {
        thread_id(thread)?;
        let api = Api::new(connection)?;
        if !version::server(&api, self.flavor)?.resolves() {
            return Err(IntegrationError::Unsupported(NO_RESOLVING.to_owned()));
        }
        api.gated::<IgnoredAny>(
            Method::Post,
            &repo_path(
                &change.repo,
                &[
                    PULLS,
                    COMMENTS,
                    thread,
                    if resolved { RESOLVE } else { UNRESOLVE },
                ],
            )?,
            &Empty {},
            NO_RESOLVING,
        )?;
        Ok(())
    }

    /// The verdict, its body and every line comment as one review, so a
    /// review cut short never approves or asks for changes. A range the
    /// server cannot anchor is refused before anything is sent.
    fn submit_review(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        review: &ReviewSubmission,
    ) -> Result<Review, IntegrationError> {
        let api = Api::new(connection)?;
        let ranged = review.comments.iter().any(|comment| {
            comment
                .start_line
                .is_some_and(|start| start != comment.line)
        });
        if ranged {
            let server = version::server(&api, self.flavor)?;
            if !server.comments_on_ranges() {
                return Err(IntegrationError::Unsupported(
                    match self.flavor {
                        Flavor::Gitea => ONE_LINE_ONLY,
                        Flavor::Forgejo => RANGES_NEED_FORGEJO_16,
                    }
                    .to_owned(),
                ));
            }
        }
        let number = change.number.to_string();
        let submitted: PullReview = api.send_json(
            Method::Post,
            &repo_path(&change.repo, &[PULLS, &number, REVIEWS])?,
            &ReviewBody {
                event: match review.verdict {
                    ReviewVerdict::Approve => APPROVED,
                    ReviewVerdict::RequestChanges => REQUEST_CHANGES,
                    ReviewVerdict::Comment => COMMENT,
                },
                body: &review.body,
                comments: review.comments.iter().map(line_comment).collect(),
            },
        )?;
        Ok(review_of(&submitted))
    }

    fn merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        merge: &MergeSubmission,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let pull = fresh_pull(&api, change)?;
        let repo = base_repository(&api, &change.repo, &pull)?;
        if !merge_methods(&repo).contains(&merge.method) {
            return Err(IntegrationError::Invalid(METHOD_REFUSED.to_owned()));
        }
        let server = version::server(&api, self.flavor)?;
        let number = change.number.to_string();
        let response = api.write(
            Method::Post,
            &repo_path(&change.repo, &[PULLS, &number, MERGE])?,
            &merge_body(
                merge_style(&repo, merge.method),
                merge,
                server.snake_merge_fields(),
                false,
            ),
        )?;
        merge_answer(&api, &response)
    }

    fn set_state(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        state: TargetState,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let number = change.number.to_string();
        let segments = repo_path(&change.repo, &[PULLS, &number])?;
        let _: IgnoredAny = match state {
            TargetState::Open | TargetState::Closed => api.send_json(
                Method::Patch,
                &segments,
                &StateBody {
                    state: if state == TargetState::Open {
                        OPEN
                    } else {
                        CLOSED
                    },
                },
            )?,
            TargetState::Ready | TargetState::Draft => {
                let current = fresh_pull(&api, change)?.title;
                let title = if state == TargetState::Draft {
                    drafted(&current)
                } else {
                    undrafted(&current).to_owned()
                };
                if title == current {
                    return Ok(());
                }
                api.send_json(Method::Patch, &segments, &TitleBody { title: &title })?
            }
        };
        Ok(())
    }
}

pub(super) fn own(comment: Comment) -> Comment {
    Comment {
        can_edit: true,
        ..comment
    }
}

/// A draft comment as the review form anchors it: the first line of a
/// range, on its side, and how many lines below it the range takes.
fn line_comment(comment: &DraftComment) -> LineComment<'_> {
    let start = comment
        .start_line
        .map_or(comment.line, |start| start.min(comment.line));
    let end = comment
        .start_line
        .map_or(comment.line, |start| start.max(comment.line));
    LineComment {
        path: &comment.path,
        body: &comment.body,
        new_position: (comment.side == Side::New).then_some(start),
        old_position: (comment.side == Side::Old).then_some(start),
        extra_lines_count: (end > start).then_some(end - start),
    }
}

/// The merge form, its field names as `snake` servers spell them. It never
/// deletes the branch, and waits for checks only `when_checks_succeed`, so
/// both stay explicit choices.
pub(super) fn merge_body(
    style: &str,
    merge: &MergeSubmission,
    snake: bool,
    when_checks_succeed: bool,
) -> Value {
    let (style_field, title_field, message_field) = if snake {
        (
            SNAKE_MERGE_STYLE_FIELD,
            SNAKE_MERGE_TITLE_FIELD,
            SNAKE_MERGE_MESSAGE_FIELD,
        )
    } else {
        (MERGE_STYLE_FIELD, MERGE_TITLE_FIELD, MERGE_MESSAGE_FIELD)
    };
    let mut body = Map::new();
    body.insert(style_field.to_owned(), Value::from(style));
    body.insert(
        HEAD_COMMIT_FIELD.to_owned(),
        Value::from(merge.expected_head_sha.as_str()),
    );
    body.insert(DELETE_BRANCH_FIELD.to_owned(), Value::Bool(false));
    body.insert(
        WHEN_CHECKS_SUCCEED_FIELD.to_owned(),
        Value::Bool(when_checks_succeed),
    );
    for (field, text) in [(title_field, &merge.title), (message_field, &merge.message)] {
        if let Some(text) = text {
            body.insert(field.to_owned(), Value::from(text.as_str()));
        }
    }
    Value::Object(body)
}

/// A merge the server refused because the head moved or the pull request
/// cannot merge as it stands is a conflict.
pub(super) fn merge_answer(api: &Api<'_>, response: &Response) -> Result<(), IntegrationError> {
    match response.status {
        _ if response.is_success() => Ok(()),
        NOT_MERGEABLE | HEAD_MOVED | UNPROCESSABLE => Err(IntegrationError::Conflict(
            message(response).unwrap_or_else(|| CANNOT_MERGE.to_owned()),
        )),
        _ => Err(api.refusal(response)),
    }
}

/// A thread is named by its first comment's numeric id, so nothing else can
/// reach the route it goes into.
fn thread_id(thread: &str) -> Result<u64, IntegrationError> {
    thread
        .parse()
        .map_err(|_| IntegrationError::NotFound(format!("{thread} {UNKNOWN_THREAD}")))
}
