//! Change requests, such as pull requests: what the web UI reads, and the
//! things it may do to one.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequest, ChangeRequestDetail, ChangeRequestEdit,
    ChangeRequestRef, ChangeStats, ChangedFiles, Check, CheckoutSource, Comment, FileRevisions,
    Label, LabelChange, ListQuery, Listing, MergeSubmission, NewChangeRequest, Page, Participant,
    ReactionChange, RepoRef, Repository, Review, ReviewSubmission, ReviewerChange, SearchQuery,
    SearchResult, TargetState, Thread, ViewedFile,
};

const NO_CHECKOUT: &str = "This service names no ref to check out a change request from";
const NO_SEARCH: &str = "This service cannot search change requests across repositories";
const NO_STATS: &str = "This service cannot count the changed lines of several change requests";

pub trait ChangeRequests: Send + Sync {
    fn repository(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Repository, IntegrationError>;

    /// Most recently updated first.
    fn list(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &ListQuery,
    ) -> Result<Page<ChangeRequest>, IntegrationError>;

    fn get(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequestDetail, IntegrationError>;

    /// Every check on the head commit.
    fn checks(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<Check>, IntegrationError>;

    fn files(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangedFiles, IntegrationError>;

    /// Both sides of the changed file at `path`.
    fn file_revisions(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
    ) -> Result<FileRevisions, IntegrationError>;

    /// The review threads anchored to lines of the diff.
    fn threads(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<Thread>, IntegrationError>;

    /// Where the head can be fetched from the base repository.
    fn checkout_source(
        &self,
        _connection: &Connection,
        _change: &ChangeRequestRef,
    ) -> Result<CheckoutSource, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_CHECKOUT.to_owned()))
    }

    /// Change requests across the query's repositories. A repository that
    /// fails lands in `errors_by_repo` while the others still answer.
    fn search_change_requests(
        &self,
        _connection: &Connection,
        _query: &SearchQuery,
    ) -> Result<SearchResult, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_SEARCH.to_owned()))
    }

    /// Additions, deletions and changed files of each change request, in
    /// one batch.
    fn stats(
        &self,
        _connection: &Connection,
        _changes: &[ChangeRequestRef],
    ) -> Result<Vec<ChangeStats>, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_STATS.to_owned()))
    }
}

pub trait ChangeRequestReview: Send + Sync {
    /// Opens a change request from one branch of `repo` into another.
    /// Refused with [`IntegrationError::Conflict`] when one is already open
    /// for the same branches.
    fn create(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        change: &NewChangeRequest,
    ) -> Result<ChangeRequest, IntegrationError>;

    fn comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        body: &str,
    ) -> Result<Comment, IntegrationError>;

    fn reply(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError>;

    fn set_resolved(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        thread: &str,
        resolved: bool,
    ) -> Result<(), IntegrationError>;

    /// The verdict, its body and every draft comment as one review.
    fn submit_review(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        review: &ReviewSubmission,
    ) -> Result<Review, IntegrationError>;

    /// Refused with [`IntegrationError::Conflict`] when the head moved past
    /// the one the user reviewed or the change cannot merge.
    fn merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        merge: &MergeSubmission,
    ) -> Result<(), IntegrationError>;

    fn set_state(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        state: TargetState,
    ) -> Result<(), IntegrationError>;
}

/// Changing what participants wrote: the description, their own comments,
/// and reactions.
pub trait ChangeRequestEditing: Send + Sync {
    fn edit(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        edit: &ChangeRequestEdit,
    ) -> Result<(), IntegrationError>;

    /// Refused unless `comment` belongs to `change` and the signed-in
    /// account may edit it.
    fn edit_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
        body: &str,
    ) -> Result<Comment, IntegrationError>;

    fn delete_comment(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        comment: &str,
    ) -> Result<(), IntegrationError>;

    /// Refused unless the reaction's subject belongs to `change`.
    fn react(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reaction: &ReactionChange,
    ) -> Result<(), IntegrationError>;
}

/// Who reviews a change request and how it is labelled.
pub trait ChangeRequestTriage: Send + Sync {
    /// People and teams who may review `change`, those already asked first,
    /// never its author.
    fn reviewer_candidates(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        query: &str,
    ) -> Result<Listing<Participant>, IntegrationError>;

    fn set_reviewers(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        reviewers: &ReviewerChange,
    ) -> Result<(), IntegrationError>;

    fn label_candidates(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Listing<Label>, IntegrationError>;

    fn set_labels(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        labels: &LabelChange,
    ) -> Result<(), IntegrationError>;
}

/// What happens to a change request's head branch. Every call that names an
/// expected head is refused with [`IntegrationError::Conflict`] when the
/// head moved.
pub trait ChangeRequestBranches: Send + Sync {
    fn update_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        update: &BranchUpdate,
    ) -> Result<(), IntegrationError>;

    /// Refused while the change request is open, or when its head is the
    /// base or the default branch. A branch already gone counts as deleted.
    fn delete_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError>;

    fn set_auto_merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        auto_merge: &AutoMergeChange,
    ) -> Result<(), IntegrationError>;

    /// Opens a change request that reverts a merged one.
    fn revert(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequest, IntegrationError>;

    /// Lets the head's workflow runs that wait for approval run.
    fn approve_workflows(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError>;
}

/// Which changed files the signed-in account has marked viewed.
pub trait ViewedFiles: Send + Sync {
    fn viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<ViewedFile>, IntegrationError>;

    fn set_viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        paths: &[String],
        viewed: bool,
    ) -> Result<(), IntegrationError>;
}
