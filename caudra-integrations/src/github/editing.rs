//! Pull requests, edited: the description, the viewer's own comments, and
//! reactions. Every write on a comment or review first reads which pull
//! request it belongs to, so an id from elsewhere is never touched.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitHub;
use super::api::Api;
use super::pulls::{PULLS, REPOS, owner_and_name, pull};
use super::queries::{
    ADD_REACTION, DELETE_ISSUE_COMMENT, DELETE_REVIEW_COMMENT, EDIT_ISSUE_COMMENT,
    EDIT_REVIEW_COMMENT, REMOVE_REACTION, SUBJECT,
};
use super::wire::{
    CommentSubject, EditedIssueComment, EditedReviewComment, ReactionContent, Subject, SubjectData,
    SubjectPull,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestEditing;
use crate::connection::Connection;
use crate::model::{ChangeRequestEdit, ChangeRequestRef, Comment, ReactionChange};
use crate::transport::Method;

pub(super) const NOT_ON_PULL: &str = "is not on this pull request";
pub(super) const NOT_OWN: &str = "Only your own comments can be changed";
const NO_COMMENT: &str = "GitHub answered without the comment";

#[derive(Serialize)]
struct EditBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

#[derive(Serialize)]
struct IdVariables<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

#[derive(Serialize)]
struct ReactionVariables<'a> {
    subject: &'a str,
    content: ReactionContent,
}

/// A comment of the pull request: in its conversation, or on a line.
enum OwnComment {
    Conversation(CommentSubject),
    Line(CommentSubject),
}

impl OwnComment {
    fn subject(&self) -> &CommentSubject {
        match self {
            Self::Conversation(subject) | Self::Line(subject) => subject,
        }
    }
}

impl ChangeRequestEditing for GitHub {
    fn edit(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        edit: &ChangeRequestEdit,
    ) -> Result<(), IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let _: IgnoredAny = Api::new(connection)?.send_json(
            Method::Patch,
            &[REPOS, owner, name, PULLS, &number],
            &EditBody {
                title: edit.title.as_deref(),
                body: edit.body.as_deref(),
            },
        )?;
        Ok(())
    }

    fn edit_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError> {
        let api = Api::new(connection)?;
        let own = own_comment(&api, change, comment)?;
        let subject = own.subject();
        if !(subject.viewer_did_author && subject.viewer_can_update) {
            return Err(IntegrationError::Forbidden(NOT_OWN.to_owned()));
        }
        let variables = IdVariables {
            id: comment,
            body: Some(body),
        };
        let edited = match own {
            OwnComment::Conversation(_) => {
                api.mutate::<EditedIssueComment, _>(&EDIT_ISSUE_COMMENT, &variables)?
                    .update_issue_comment
                    .issue_comment
            }
            OwnComment::Line(_) => {
                api.mutate::<EditedReviewComment, _>(&EDIT_REVIEW_COMMENT, &variables)?
                    .update_pull_request_review_comment
                    .pull_request_review_comment
            }
        };
        edited
            .map(Comment::from)
            .ok_or_else(|| IntegrationError::Failed(NO_COMMENT.to_owned()))
    }

    fn delete_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let own = own_comment(&api, change, comment)?;
        let subject = own.subject();
        if !(subject.viewer_did_author && subject.viewer_can_delete) {
            return Err(IntegrationError::Forbidden(NOT_OWN.to_owned()));
        }
        let document = match own {
            OwnComment::Conversation(_) => &DELETE_ISSUE_COMMENT,
            OwnComment::Line(_) => &DELETE_REVIEW_COMMENT,
        };
        let _: IgnoredAny = api.mutate(
            document,
            &IdVariables {
                id: comment,
                body: None,
            },
        )?;
        Ok(())
    }

    fn react(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reaction: &ReactionChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let subject = match &reaction.subject {
            Some(id) => {
                subject_on(&api, change, id)?;
                id.clone()
            }
            None => pull(&api, change)?.node_id,
        };
        let document = if reaction.on {
            &ADD_REACTION
        } else {
            &REMOVE_REACTION
        };
        let _: IgnoredAny = api.mutate(
            document,
            &ReactionVariables {
                subject: &subject,
                content: reaction.reaction.into(),
            },
        )?;
        Ok(())
    }
}

/// The comment `id` names, refused as not found unless it is on `change`.
fn own_comment(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    id: &str,
) -> Result<OwnComment, IntegrationError> {
    match subject_on(api, change, id)? {
        Subject::IssueComment(subject) => Ok(OwnComment::Conversation(subject)),
        Subject::PullRequestReviewComment(subject) => Ok(OwnComment::Line(subject)),
        Subject::PullRequestReview(_) | Subject::Other => Err(not_on_pull(id)),
    }
}

/// What `id` names, refused as not found unless it is a comment or review
/// of `change`.
fn subject_on(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    id: &str,
) -> Result<Subject, IntegrationError> {
    let data: SubjectData = api.query(&SUBJECT, &IdVariables { id, body: None })?;
    let subject = data.node.ok_or_else(|| not_on_pull(id))?;
    let pull = match &subject {
        Subject::IssueComment(comment) | Subject::PullRequestReviewComment(comment) => {
            comment.pull_request.as_ref()
        }
        Subject::PullRequestReview(review) => review.pull_request.as_ref(),
        Subject::Other => None,
    };
    if pull.is_some_and(|pull| belongs(pull, change)) {
        Ok(subject)
    } else {
        Err(not_on_pull(id))
    }
}

fn belongs(pull: &SubjectPull, change: &ChangeRequestRef) -> bool {
    pull.number == change.number
        && pull
            .repository
            .name_with_owner
            .eq_ignore_ascii_case(change.repo.as_str())
}

fn not_on_pull(id: &str) -> IntegrationError {
    IntegrationError::NotFound(format!("{id} {NOT_ON_PULL}"))
}
