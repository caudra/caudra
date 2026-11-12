//! A merge request's source branch: rebasing it onto the target, deleting
//! it once the merge request is done, and merging it when its pipeline
//! succeeds. Every action reads the merge request fresh and refuses when
//! its head moved.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitLab;
use super::api::{Api, refusal};
use super::merge_requests::{
    MERGE_REQUESTS, PROJECTS, fresh_merge_request, merge_methods, project,
};
use super::review::{METHOD_REFUSED, MergeBody, merge_answer};
use super::wire::{Branch, MergeRequestState};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestBranches;
use crate::connection::Connection;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequest, ChangeRequestRef, MergeMethod, UpdateMethod,
};
use crate::transport::Method;

const REBASE: &str = "rebase";
const MERGE: &str = "merge";
const CANCEL_AUTO_MERGE: &str = "cancel_merge_when_pipeline_succeeds";
const REPOSITORY: &str = "repository";
const BRANCHES: &str = "branches";
/// GitLab's answer to disarming a merge request that is no longer open.
const NOT_ACCEPTABLE: u16 = 406;
const NOT_FOUND: u16 = 404;
pub(super) const HEAD_MOVED: &str = "The merge request's head moved since it was loaded";
pub(super) const ONLY_REBASE: &str = "GitLab brings a branch up to date only by rebasing";
pub(super) const STILL_OPEN: &str = "The branch of an open merge request cannot be deleted";
pub(super) const PROTECTED_BRANCH: &str =
    "The source branch is the target or the default branch, so it was kept";
pub(super) const OTHER_PROJECT: &str = "The source branch lives in another project";
pub(super) const NO_REVERT: &str = "GitLab cannot open a revert merge request from here";
pub(super) const NO_WORKFLOWS: &str = "GitLab has no pipeline approvals to give from here";

#[derive(Serialize)]
struct Empty {}

impl ChangeRequestBranches for GitLab {
    fn update_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        update: &BranchUpdate,
    ) -> Result<(), IntegrationError> {
        if update.method != UpdateMethod::Rebase {
            return Err(IntegrationError::Unsupported(ONLY_REBASE.to_owned()));
        }
        let api = Api::new(connection)?;
        head_as_expected(&api, change, &update.expected_head_sha)?;
        let iid = change.number.to_string();
        let _: IgnoredAny = api.send_json(
            Method::Put,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid, REBASE],
            &Empty {},
        )?;
        Ok(())
    }

    fn delete_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let merge_request = fresh_merge_request(&api, change)?;
        if matches!(
            merge_request.state,
            MergeRequestState::Opened | MergeRequestState::Locked
        ) {
            return Err(IntegrationError::Conflict(STILL_OPEN.to_owned()));
        }
        if merge_request.source_project_id != merge_request.target_project_id {
            return Err(IntegrationError::Conflict(OTHER_PROJECT.to_owned()));
        }
        let default_branch = project(&api, &change.repo)?.default_branch;
        let branch = merge_request.source_branch.as_str();
        if branch == merge_request.target_branch || default_branch.as_deref() == Some(branch) {
            return Err(IntegrationError::Conflict(PROTECTED_BRANCH.to_owned()));
        }
        let segments = [PROJECTS, change.repo.as_str(), REPOSITORY, BRANCHES, branch];
        let head = match api.get_fresh::<Branch>(&segments, &[]) {
            Ok(found) => found.commit.id,
            Err(IntegrationError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        if head != expected_head_sha {
            return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
        }
        let response = api.delete(&segments)?;
        if response.is_success() || response.status == NOT_FOUND {
            connection.forget_answers();
            Ok(())
        } else {
            Err(refusal(&response))
        }
    }

    /// Arms a merge that waits for the pipeline, with the method's squash
    /// choice, or disarms it. One no longer open counts as disarmed.
    fn set_auto_merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        auto_merge: &AutoMergeChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        head_as_expected(&api, change, &auto_merge.expected_head_sha)?;
        let iid = change.number.to_string();
        let segments = [PROJECTS, change.repo.as_str(), MERGE_REQUESTS, iid.as_str()];
        let Some(method) = auto_merge.method else {
            let response = api.write(
                Method::Post,
                &[segments.as_slice(), &[CANCEL_AUTO_MERGE]].concat(),
                &Empty {},
            )?;
            return match response.status {
                _ if response.is_success() => Ok(()),
                NOT_ACCEPTABLE => Ok(()),
                _ => Err(refusal(&response)),
            };
        };
        if !merge_methods(&project(&api, &change.repo)?).contains(&method) {
            return Err(IntegrationError::Invalid(METHOD_REFUSED.to_owned()));
        }
        let response = api.write(
            Method::Put,
            &[segments.as_slice(), &[MERGE]].concat(),
            &MergeBody {
                sha: &auto_merge.expected_head_sha,
                squash: method == MergeMethod::Squash,
                merge_when_pipeline_succeeds: Some(true),
                merge_commit_message: None,
                squash_commit_message: None,
            },
        )?;
        merge_answer(&response)
    }

    fn revert(
        &self,
        _connection: &Connection,
        _change: &ChangeRequestRef,
    ) -> Result<ChangeRequest, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_REVERT.to_owned()))
    }

    fn approve_workflows(
        &self,
        _connection: &Connection,
        _change: &ChangeRequestRef,
        _expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        Err(IntegrationError::Unsupported(NO_WORKFLOWS.to_owned()))
    }
}

/// Refused as a conflict when the merge request's head is no longer
/// `expected`.
fn head_as_expected(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    expected: &str,
) -> Result<(), IntegrationError> {
    if fresh_merge_request(api, change)?.head_sha() == expected {
        Ok(())
    } else {
        Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()))
    }
}
