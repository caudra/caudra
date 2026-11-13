//! A pull request's head branch: bringing it up to date with its base,
//! deleting it once the pull request is done, merging it once its checks
//! succeed, and letting its workflow runs that wait for approval run. Every
//! action reads the pull request fresh and refuses when its head moved.

use super::api::{Api, Empty, path_segments, repo_path};
use super::pulls::{
    ACTIONS, PULLS, RUNS, base_repository, fresh_pull, merge_methods, merge_style, waiting_runs,
};
use super::review::{MERGE, METHOD_REFUSED, merge_answer, merge_body};
use super::wire::{BranchReply, PullRequest};
use super::{Flavor, Forge, version};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestBranches;
use crate::connection::Connection;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequest, ChangeRequestRef, MergeSubmission, UpdateMethod,
};
use crate::transport::Method;

const UPDATE: &str = "update";
const STYLE: &str = "style";
const STYLE_MERGE: &str = "merge";
const STYLE_REBASE: &str = "rebase";
const BRANCHES: &str = "branches";
const APPROVE: &str = "approve";
const NOT_FOUND: u16 = 404;
/// Gitea's answer to approving a run that no longer waits for it.
const NOT_WAITING: u16 = 409;
pub(super) const HEAD_MOVED: &str = "The pull request's head moved since it was loaded";
pub(super) const STILL_OPEN: &str = "The branch of an open pull request cannot be deleted";
pub(super) const PROTECTED_BRANCH: &str =
    "The head branch is the base or the default branch, so it was kept";
pub(super) const OTHER_REPOSITORY: &str = "The head branch lives in another repository";
pub(super) const NO_RUN_APPROVALS: &str = "Approving workflow runs needs Gitea 28 or later";

impl ChangeRequestBranches for Forge {
    fn update_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        update: &BranchUpdate,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        head_as_expected(&api, change, &update.expected_head_sha)?;
        let number = change.number.to_string();
        let style = match update.method {
            UpdateMethod::Merge => STYLE_MERGE,
            UpdateMethod::Rebase => STYLE_REBASE,
        };
        let response = api.write_with(
            Method::Post,
            &repo_path(&change.repo, &[PULLS, &number, UPDATE])?,
            &[(STYLE, style)],
            &Empty {},
        )?;
        if response.is_success() {
            Ok(())
        } else {
            Err(api.refusal(&response))
        }
    }

    /// Neither product deletes a branch only at a given commit, so the
    /// branch is read first and kept when it moved.
    fn delete_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let pull = fresh_pull(&api, change)?;
        if pull.open() {
            return Err(IntegrationError::Conflict(STILL_OPEN.to_owned()));
        }
        if !pull.same_repository() {
            return Err(IntegrationError::Conflict(OTHER_REPOSITORY.to_owned()));
        }
        let branch = pull.head.name.as_str();
        let default_branch = base_repository(&api, &change.repo, &pull)?.default_branch;
        if branch == pull.base.name || branch == default_branch {
            return Err(IntegrationError::Conflict(PROTECTED_BRANCH.to_owned()));
        }
        let mut rest = vec![BRANCHES];
        rest.extend(path_segments(branch)?);
        let segments = repo_path(&change.repo, &rest)?;
        let head = match api.get_fresh::<BranchReply>(&segments, &[]) {
            Ok(found) => found.commit.id,
            Err(IntegrationError::NotFound(_)) => return Ok(()),
            Err(error) => return Err(error),
        };
        if head != expected_head_sha {
            return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
        }
        let response = api.write(Method::Delete, &segments, &Empty {})?;
        if response.is_success() || response.status == NOT_FOUND {
            Ok(())
        } else {
            Err(api.refusal(&response))
        }
    }

    /// Schedules a merge that waits for the head's checks, or cancels it.
    /// One with nothing scheduled counts as cancelled.
    fn set_auto_merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        auto_merge: &AutoMergeChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let pull = head_as_expected(&api, change, &auto_merge.expected_head_sha)?;
        let number = change.number.to_string();
        let segments = repo_path(&change.repo, &[PULLS, &number, MERGE])?;
        let Some(method) = auto_merge.method else {
            let response = api.write(Method::Delete, &segments, &Empty {})?;
            return if response.is_success() || response.status == NOT_FOUND {
                Ok(())
            } else {
                Err(api.refusal(&response))
            };
        };
        let repo = base_repository(&api, &change.repo, &pull)?;
        if !merge_methods(&repo).contains(&method) {
            return Err(IntegrationError::Invalid(METHOD_REFUSED.to_owned()));
        }
        let server = version::server(&api, self.flavor)?;
        let merge = MergeSubmission {
            method,
            title: None,
            message: None,
            expected_head_sha: auto_merge.expected_head_sha.clone(),
        };
        let response = api.write(
            Method::Post,
            &segments,
            &merge_body(
                merge_style(&repo, method),
                &merge,
                server.snake_merge_fields(),
                true,
            ),
        )?;
        merge_answer(&api, &response)
    }

    fn revert(
        &self,
        _connection: &Connection,
        _change: &ChangeRequestRef,
    ) -> Result<ChangeRequest, IntegrationError> {
        Err(IntegrationError::Unsupported(format!(
            "{} cannot open a revert pull request",
            self.descriptor.name
        )))
    }

    /// Approves each run of the head that waits for it, reading the head
    /// again before each, so no run of a commit pushed since is approved.
    fn approve_workflows(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        if self.flavor == Flavor::Forgejo {
            return Err(IntegrationError::Unsupported(format!(
                "{} does not approve workflow runs through its API",
                self.descriptor.name
            )));
        }
        let api = Api::new(connection)?;
        if !version::server(&api, self.flavor)?.approves_runs() {
            return Err(IntegrationError::Unsupported(NO_RUN_APPROVALS.to_owned()));
        }
        head_as_expected(&api, change, expected_head_sha)?;
        for run in waiting_runs(&api, &change.repo, expected_head_sha)? {
            head_as_expected(&api, change, expected_head_sha)?;
            let id = run.id.to_string();
            let response = api.write(
                Method::Post,
                &repo_path(&change.repo, &[ACTIONS, RUNS, &id, APPROVE])?,
                &Empty {},
            )?;
            if !response.is_success() && response.status != NOT_WAITING {
                return Err(api.refusal(&response));
            }
        }
        Ok(())
    }
}

/// The pull request as it is now, refused as a conflict when its head is
/// no longer `expected`.
fn head_as_expected(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    expected: &str,
) -> Result<PullRequest, IntegrationError> {
    let pull = fresh_pull(api, change)?;
    if pull.head.sha == expected {
        Ok(pull)
    } else {
        Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()))
    }
}
