//! Merge requests, written: comments, thread replies and resolution,
//! reviews, merges and state.

use jiff::Timestamp;
use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitLab;
use super::api::{Api, decode, refusal_message};
use super::merge_requests::{
    MERGE_REQUESTS, NOT_CHANGED, NOTES, PROJECTS, diff_files, diff_refs, fresh_merge_request,
    line_pair, merge_methods, merge_request, own_comment, project, requests_changes,
};
use super::wire::{DiffFile, DiffRefs, MergeRequest, Note, drafted, undrafted};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestReview;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestRef, Comment, DraftComment, MergeMethod, MergeSubmission,
    NewChangeRequest, RepoRef, Review, ReviewState, ReviewSubmission, ReviewVerdict, TargetState,
};
use crate::transport::{Method, Response};

const DISCUSSIONS: &str = "discussions";
const MERGE: &str = "merge";
const APPROVE: &str = "approve";
const DRAFT_NOTES: &str = "draft_notes";
const BULK_PUBLISH: &str = "bulk_publish";
const REQUESTED_CHANGES: &str = "requested_changes";
const CLOSE: &str = "close";
const REOPEN: &str = "reopen";
const TEXT_POSITION: &str = "text";
const NEW_LINE_TYPE: &str = "new";
const OLD_LINE_TYPE: &str = "old";
const MESSAGE_SEPARATOR: &str = "\n\n";
const APPROVAL_ID: &str = "approval";
/// GitLab's answer when this account may not merge or approve. It sends it
/// for a credential it accepted, so it is a missing permission here.
const NOT_PERMITTED: u16 = 401;
const NOT_MERGEABLE: u16 = 405;
const NOT_ACCEPTABLE: u16 = 406;
const HEAD_MOVED: u16 = 409;
const UNPROCESSABLE: u16 = 422;
pub(super) const INCOMPLETE: &str =
    "A merge request needs a title, a source branch and a target branch";
pub(super) const NO_REQUEST_CHANGES: &str =
    "This GitLab cannot ask for changes in a review, so comment or approve instead";
pub(super) const METHOD_REFUSED: &str = "This project does not merge that way";

#[derive(Serialize)]
struct CreateBody<'a> {
    source_branch: &'a str,
    target_branch: &'a str,
    title: &'a str,
    description: &'a str,
}

#[derive(Serialize)]
pub(super) struct BodyOnly<'a> {
    pub body: &'a str,
}

#[derive(Serialize)]
struct ResolveBody {
    resolved: bool,
}

#[derive(Serialize)]
struct LinePoint {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_line: Option<u64>,
}

#[derive(Serialize)]
struct LineRange {
    start: LinePoint,
    end: LinePoint,
}

#[derive(Serialize)]
struct Position<'a> {
    position_type: &'static str,
    base_sha: &'a str,
    start_sha: &'a str,
    head_sha: &'a str,
    old_path: &'a str,
    new_path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_range: Option<LineRange>,
}

#[derive(Serialize)]
struct LineDiscussion<'a> {
    body: &'a str,
    position: Position<'a>,
}

#[derive(Serialize)]
struct Publish<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
    reviewer_state: &'static str,
}

#[derive(Serialize)]
struct Empty {}

#[derive(Serialize)]
pub(super) struct MergeBody<'a> {
    pub sha: &'a str,
    pub squash: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_when_pipeline_succeeds: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub squash_commit_message: Option<String>,
}

#[derive(Serialize)]
pub(super) struct StateBody {
    pub state_event: &'static str,
}

#[derive(Serialize)]
pub(super) struct TitleBody<'a> {
    pub title: &'a str,
}

impl ChangeRequestReview for GitLab {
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
        let response = Api::new(connection)?.write(
            Method::Post,
            &[PROJECTS, repo.as_str(), MERGE_REQUESTS],
            &CreateBody {
                source_branch: &change.head,
                target_branch: &change.base,
                title: &title,
                description: &change.body,
            },
        )?;
        if !response.is_success() {
            let message = refusal_message(&response);
            return Err(match response.status {
                HEAD_MOVED => IntegrationError::Conflict(message),
                status => IntegrationError::from_status(status, message),
            });
        }
        connection.forget_answers();
        Ok(decode::<MergeRequest>(&response.body)?.summary())
    }

    fn comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let api = Api::new(connection)?;
        let iid = change.number.to_string();
        let note: Note = api.send_json(
            Method::Post,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid, NOTES],
            &BodyOnly { body },
        )?;
        Ok(own_comment(connection, change, note))
    }

    fn reply(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let api = Api::new(connection)?;
        let iid = change.number.to_string();
        let note: Note = api.send_json(
            Method::Post,
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                DISCUSSIONS,
                thread,
                NOTES,
            ],
            &BodyOnly { body },
        )?;
        Ok(own_comment(connection, change, note))
    }

    fn set_resolved(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        resolved: bool,
    ) -> Result<(), IntegrationError> {
        let iid = change.number.to_string();
        let _: IgnoredAny = Api::new(connection)?.send_json(
            Method::Put,
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                DISCUSSIONS,
                thread,
            ],
            &ResolveBody { resolved },
        )?;
        Ok(())
    }

    /// Line comments first, each its own thread, then the body, then the
    /// verdict, so a review cut short never approves or asks for changes.
    fn submit_review(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        review: &ReviewSubmission,
    ) -> Result<Review, IntegrationError> {
        let api = Api::new(connection)?;
        if review.verdict == ReviewVerdict::RequestChanges && !requests_changes(&api) {
            return Err(IntegrationError::Unsupported(NO_REQUEST_CHANGES.to_owned()));
        }
        let viewer = api.viewer()?;
        let iid = change.number.to_string();
        let segments = [PROJECTS, change.repo.as_str(), MERGE_REQUESTS, iid.as_str()];
        if !review.comments.is_empty() {
            let merge_request = merge_request(&api, change)?;
            let refs = diff_refs(&merge_request)?;
            let (files, _) = diff_files(&api, change)?;
            for comment in &review.comments {
                let file = files
                    .iter()
                    .find(|file| file.new_path == comment.path || file.old_path == comment.path)
                    .ok_or_else(|| {
                        IntegrationError::Invalid(format!("{} {NOT_CHANGED}", comment.path))
                    })?;
                let _: IgnoredAny = api.send_json(
                    Method::Post,
                    &[segments.as_slice(), &[DISCUSSIONS]].concat(),
                    &LineDiscussion {
                        body: &comment.body,
                        position: position(refs, file, comment),
                    },
                )?;
            }
        }
        let body = review.body.trim();
        let mut id = None;
        if review.verdict == ReviewVerdict::RequestChanges {
            let response = api.write(
                Method::Post,
                &[segments.as_slice(), &[DRAFT_NOTES, BULK_PUBLISH]].concat(),
                &Publish {
                    note: (!body.is_empty()).then_some(review.body.as_str()),
                    reviewer_state: REQUESTED_CHANGES,
                },
            )?;
            if !response.is_success() {
                return Err(permission_refusal(&response));
            }
        } else if !body.is_empty() {
            let note: Note = api.send_json(
                Method::Post,
                &[segments.as_slice(), &[NOTES]].concat(),
                &BodyOnly { body: &review.body },
            )?;
            id = Some(note.id.to_string());
        }
        if review.verdict == ReviewVerdict::Approve {
            let response = api.write(
                Method::Post,
                &[segments.as_slice(), &[APPROVE]].concat(),
                &Empty {},
            )?;
            if !response.is_success() {
                return Err(permission_refusal(&response));
            }
        }
        Ok(Review {
            id: id.unwrap_or_else(|| format!("{APPROVAL_ID}-{}-{}", change.number, viewer.id)),
            author: Some(viewer.into()),
            state: match review.verdict {
                ReviewVerdict::Approve => ReviewState::Approved,
                ReviewVerdict::RequestChanges => ReviewState::ChangesRequested,
                ReviewVerdict::Comment => ReviewState::Commented,
            },
            body: review.body.clone(),
            submitted_at: Some(Timestamp::now()),
            reactions: Vec::new(),
        })
    }

    fn merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        merge: &MergeSubmission,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        if !merge_methods(&project(&api, &change.repo)?).contains(&merge.method) {
            return Err(IntegrationError::Invalid(METHOD_REFUSED.to_owned()));
        }
        let message = merge_message(merge);
        let squash = merge.method == MergeMethod::Squash;
        let iid = change.number.to_string();
        let response = api.write(
            Method::Put,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid, MERGE],
            &MergeBody {
                sha: &merge.expected_head_sha,
                squash,
                merge_when_pipeline_succeeds: None,
                squash_commit_message: message.clone().filter(|_| squash),
                merge_commit_message: message.filter(|_| !squash),
            },
        )?;
        merge_answer(&response)
    }

    fn set_state(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        state: TargetState,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let iid = change.number.to_string();
        let segments = [PROJECTS, change.repo.as_str(), MERGE_REQUESTS, iid.as_str()];
        let _: IgnoredAny = match state {
            TargetState::Open | TargetState::Closed => api.send_json(
                Method::Put,
                &segments,
                &StateBody {
                    state_event: if state == TargetState::Open {
                        REOPEN
                    } else {
                        CLOSE
                    },
                },
            )?,
            TargetState::Ready | TargetState::Draft => {
                let current = fresh_merge_request(&api, change)?.title;
                let title = if state == TargetState::Draft {
                    drafted(&current)
                } else {
                    undrafted(&current).to_owned()
                };
                if title == current {
                    return Ok(());
                }
                api.send_json(Method::Put, &segments, &TitleBody { title: &title })?
            }
        };
        Ok(())
    }
}

/// The commit message GitLab takes as one text: the title, a blank line,
/// then the rest.
fn merge_message(merge: &MergeSubmission) -> Option<String> {
    match (merge.title.as_deref(), merge.message.as_deref()) {
        (None, None) => None,
        (title, message) => Some(
            [title, message]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(MESSAGE_SEPARATOR),
        ),
    }
}

/// A merge GitLab refused because the head moved or the merge request
/// cannot merge as it stands is a conflict.
pub(super) fn merge_answer(response: &Response) -> Result<(), IntegrationError> {
    match response.status {
        _ if response.is_success() => Ok(()),
        NOT_MERGEABLE | NOT_ACCEPTABLE | HEAD_MOVED | UNPROCESSABLE => {
            Err(IntegrationError::Conflict(refusal_message(response)))
        }
        _ => Err(permission_refusal(response)),
    }
}

/// GitLab answers 401 to an action this account may not take, not only to
/// a credential it refuses.
fn permission_refusal(response: &Response) -> IntegrationError {
    let message = refusal_message(response);
    match response.status {
        NOT_PERMITTED => IntegrationError::Forbidden(message),
        status => IntegrationError::from_status(status, message),
    }
}

/// Where a line comment lands: the diff's commits, both paths, and the line
/// numbers GitLab expects, both of them for a line the change left alone.
fn position<'a>(refs: &'a DiffRefs, file: &'a DiffFile, comment: &DraftComment) -> Position<'a> {
    let point = |line: u64| {
        let (old_line, new_line) = line_pair(&file.diff, comment.side, line);
        LinePoint {
            kind: match (old_line, new_line) {
                (None, Some(_)) => Some(NEW_LINE_TYPE),
                (Some(_), None) => Some(OLD_LINE_TYPE),
                _ => None,
            },
            old_line,
            new_line,
        }
    };
    let end = point(comment.line);
    let line_range = comment
        .start_line
        .filter(|start| *start != comment.line)
        .map(|start| LineRange {
            start: point(start),
            end: point(comment.line),
        });
    Position {
        position_type: TEXT_POSITION,
        base_sha: &refs.base_sha,
        start_sha: &refs.start_sha,
        head_sha: &refs.head_sha,
        old_path: &file.old_path,
        new_path: &file.new_path,
        old_line: end.old_line,
        new_line: end.new_line,
        line_range,
    }
}
