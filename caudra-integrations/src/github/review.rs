//! Pull requests, written: conversation comments, thread replies and
//! resolution, reviews, merges and state.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitHub;
use super::api::{Api, decode, refusal_message};
use super::pulls::{PULLS, REPOS, owner_and_name, pull, pull_query};
use super::queries::{DRAFT, Document, READY, REPLY, RESOLVE, SUMMARY, UNRESOLVE};
use super::wire::{
    CreatedPull, DiffSide, ReplyData, RestComment, RestReview, Summary, ValidationFailure,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestReview;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestRef, Comment, MergeMethod, MergeSubmission, NewChangeRequest,
    RepoRef, Review, ReviewSubmission, ReviewVerdict, TargetState,
};
use crate::transport::{Method, Response};

const ISSUES: &str = "issues";
const COMMENTS: &str = "comments";
const REVIEWS: &str = "reviews";
const MERGE: &str = "merge";
const OPEN: &str = "open";
const CLOSED: &str = "closed";
/// GitHub's answer when the pull request cannot merge as it stands.
const NOT_MERGEABLE: u16 = 405;
/// GitHub's answer when the head moved past the expected one.
const HEAD_MOVED: u16 = 409;
/// GitHub's answer when it refuses what a write asks for.
const UNPROCESSABLE: u16 = 422;
/// How GitHub words a 422 for a pull request already open on the branches.
const ALREADY_EXISTS: &str = "pull request already exists";
/// GitHub's name for a head branch in another account's fork.
const FORK_SEPARATOR: char = ':';
const NO_COMMENT: &str = "GitHub answered without the comment";
const INCOMPLETE: &str = "A pull request needs a title, a head branch and a base branch";
const FORK_HEAD: &str =
    "The head branch must be a branch of this repository, named without an owner";

#[derive(Serialize)]
struct CreateBody<'a> {
    head: &'a str,
    base: &'a str,
    title: &'a str,
    body: &'a str,
    draft: bool,
}

#[derive(Serialize)]
struct CommentBody<'a> {
    body: &'a str,
}

#[derive(Serialize)]
struct ThreadVariables<'a> {
    thread: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

#[derive(Serialize)]
struct PullVariables<'a> {
    pull: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Event {
    Approve,
    RequestChanges,
    Comment,
}

impl From<ReviewVerdict> for Event {
    fn from(verdict: ReviewVerdict) -> Self {
        match verdict {
            ReviewVerdict::Approve => Self::Approve,
            ReviewVerdict::RequestChanges => Self::RequestChanges,
            ReviewVerdict::Comment => Self::Comment,
        }
    }
}

#[derive(Serialize)]
struct InlineComment<'a> {
    path: &'a str,
    line: u64,
    side: DiffSide,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_side: Option<DiffSide>,
    body: &'a str,
}

#[derive(Serialize)]
struct ReviewBody<'a> {
    event: Event,
    body: &'a str,
    comments: Vec<InlineComment<'a>>,
}

#[derive(Serialize)]
struct MergeBody<'a> {
    merge_method: MergeMethod,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_message: Option<&'a str>,
    sha: &'a str,
}

#[derive(Serialize)]
struct StateBody {
    state: &'static str,
}

impl ChangeRequestReview for GitHub {
    /// Opens the pull request, then reads it back through the same query a
    /// list uses, since the REST answer holds no checks or review decision.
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
        if change.head.contains(FORK_SEPARATOR) {
            return Err(IntegrationError::Invalid(FORK_HEAD.to_owned()));
        }
        let (owner, name) = owner_and_name(repo)?;
        let api = Api::new(connection)?;
        let response = api.write(
            Method::Post,
            &[REPOS, owner, name, PULLS],
            &CreateBody {
                head: &change.head,
                base: &change.base,
                title: &change.title,
                body: &change.body,
                draft: change.draft,
            },
        )?;
        if !response.is_success() {
            return Err(create_refusal(&response));
        }
        let created: CreatedPull = decode(&response.body)?;
        connection.forget_answers();
        let summary: Summary = pull_query(
            &api,
            &SUMMARY,
            &ChangeRequestRef {
                repo: repo.clone(),
                number: created.number,
            },
            None,
        )?;
        Ok(summary.into())
    }

    fn comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let comment: RestComment = Api::new(connection)?.send_json(
            Method::Post,
            &[REPOS, owner, name, ISSUES, &number, COMMENTS],
            &CommentBody { body },
        )?;
        Ok(comment.into())
    }

    fn reply(
        &self,
        connection: &Connection,
        _change: &ChangeRequestRef,
        thread: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let data: ReplyData = Api::new(connection)?.mutate(
            &REPLY,
            &ThreadVariables {
                thread,
                body: Some(body),
            },
        )?;
        data.add_pull_request_review_thread_reply
            .comment
            .map(Comment::from)
            .ok_or_else(|| IntegrationError::Failed(NO_COMMENT.to_owned()))
    }

    fn set_resolved(
        &self,
        connection: &Connection,
        _change: &ChangeRequestRef,
        thread: &str,
        resolved: bool,
    ) -> Result<(), IntegrationError> {
        let document = if resolved { &RESOLVE } else { &UNRESOLVE };
        let _: IgnoredAny =
            Api::new(connection)?.mutate(document, &ThreadVariables { thread, body: None })?;
        Ok(())
    }

    fn submit_review(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        review: &ReviewSubmission,
    ) -> Result<Review, IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let comments = review
            .comments
            .iter()
            .map(|comment| {
                let side = DiffSide::from(comment.side);
                let start_line = comment.start_line.filter(|start| *start != comment.line);
                InlineComment {
                    path: &comment.path,
                    line: comment.line,
                    side,
                    start_line,
                    start_side: start_line.map(|_| side),
                    body: &comment.body,
                }
            })
            .collect();
        let submitted: RestReview = Api::new(connection)?.send_json(
            Method::Post,
            &[REPOS, owner, name, PULLS, &number, REVIEWS],
            &ReviewBody {
                event: review.verdict.into(),
                body: &review.body,
                comments,
            },
        )?;
        Ok(submitted.into())
    }

    fn merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        merge: &MergeSubmission,
    ) -> Result<(), IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let response = Api::new(connection)?.write(
            Method::Put,
            &[REPOS, owner, name, PULLS, &number, MERGE],
            &MergeBody {
                merge_method: merge.method,
                commit_title: merge.title.as_deref(),
                commit_message: merge.message.as_deref(),
                sha: &merge.expected_head_sha,
            },
        )?;
        match response.status {
            _ if response.is_success() => Ok(()),
            NOT_MERGEABLE | HEAD_MOVED => {
                Err(IntegrationError::Conflict(refusal_message(&response)))
            }
            status => Err(IntegrationError::from_status(
                status,
                refusal_message(&response),
            )),
        }
    }

    fn set_state(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        state: TargetState,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let state = match state {
            TargetState::Open => OPEN,
            TargetState::Closed => CLOSED,
            TargetState::Ready => return mark(&api, change, &READY),
            TargetState::Draft => return mark(&api, change, &DRAFT),
        };
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let _: IgnoredAny = api.send_json(
            Method::Patch,
            &[REPOS, owner, name, PULLS, &number],
            &StateBody { state },
        )?;
        Ok(())
    }
}

/// A 422 that names a pull request already open on the branches is a
/// conflict. Any other carries GitHub's first reason, which says more than
/// its summary does.
fn create_refusal(response: &Response) -> IntegrationError {
    if response.status != UNPROCESSABLE {
        return IntegrationError::from_status(response.status, refusal_message(response));
    }
    let Ok(failure) = serde_json::from_slice::<ValidationFailure>(&response.body) else {
        return IntegrationError::Failed(refusal_message(response));
    };
    if let Some(reason) = failure
        .reasons()
        .find(|reason| reason.to_ascii_lowercase().contains(ALREADY_EXISTS))
    {
        return IntegrationError::Conflict(reason.to_owned());
    }
    let message = failure
        .reasons()
        .next()
        .or(failure.message.as_deref())
        .map_or_else(|| refusal_message(response), str::to_owned);
    IntegrationError::Failed(message)
}

/// Runs a mutation that takes the pull request's node id.
fn mark(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    document: &Document,
) -> Result<(), IntegrationError> {
    let pull = pull(api, change)?;
    let _: IgnoredAny = api.mutate(
        document,
        &PullVariables {
            pull: &pull.node_id,
        },
    )?;
    Ok(())
}
