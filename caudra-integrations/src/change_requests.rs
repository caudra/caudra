//! Change requests, such as pull requests: what the web UI reads, and the few
//! things it may do to one.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangedFiles, Check, Comment,
    FileRevisions, ListQuery, MergeSubmission, NewChangeRequest, Page, RepoRef, Repository, Review,
    ReviewSubmission, TargetState, Thread,
};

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
