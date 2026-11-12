//! A pull request's head branch: brought up to date, deleted, merged
//! automatically, reverted, and its workflow runs approved. Every action
//! reads what GitHub holds right before it acts.

use serde::Serialize;
use serde::de::IgnoredAny;

use super::GitHub;
use super::api::{Api, refusal_message};
use super::pulls::{HeadVariables, PER_PAGE, PULLS, REPOS, not_found, owner_and_name};
use super::queries::{
    BRANCH_STATE, DELETE_BRANCH, DISABLE_AUTO_MERGE, ENABLE_AUTO_MERGE, REVERT, UPDATE_BRANCH,
};
use super::wire::{
    ACTION_REQUIRED, BaseRef, BranchState, MergeMethodWire, Pull, PullRequestOf, PullState,
    RepositoryData, Reverted, WorkflowRun, WorkflowRuns,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequestBranches;
use crate::connection::Connection;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequest, ChangeRequestRef, Check, CheckConclusion,
    CheckStatus, UpdateMethod,
};
use crate::transport::Method;

const ACTIONS: &str = "actions";
const RUNS: &str = "runs";
const APPROVE: &str = "approve";
const HEAD_SHA: &str = "head_sha";
const EVENT: &str = "event";
const PULL_REQUEST_EVENT: &str = "pull_request";
const STATUS: &str = "status";
const RUNS_PAGE: &str = "100";
const BRANCH_REFS: &str = "refs/heads/";
/// The object id that names no object, which `updateRefs` reads as delete.
const NO_OBJECT: &str = "0000000000000000000000000000000000000000";
const UNNAMED_WORKFLOW: &str = "Workflow";
pub(super) const HEAD_MOVED: &str =
    "The head branch has new commits since this pull request was read, so reload and try again";
pub(super) const NOT_OPEN: &str = "The pull request is no longer open";
pub(super) const STILL_OPEN: &str = "The branch of an open pull request cannot be deleted";
pub(super) const HEAD_IS_BASE: &str =
    "The head branch is also the base branch, so it cannot be deleted";
pub(super) const DEFAULT_BRANCH: &str =
    "The head branch is the default branch of its repository, so it cannot be deleted";
pub(super) const NOT_MERGED: &str = "Only a merged pull request can be reverted";
pub(super) const SAME_REPOSITORY: &str =
    "Only workflows of a pull request from another repository wait for approval";
pub(super) const AWAITS_APPROVAL: &str =
    "A maintainer must approve this workflow before it can run";
const NO_REVERT: &str = "GitHub answered without the reverting pull request";

#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum BranchUpdateMethod {
    Merge,
    Rebase,
}

impl From<UpdateMethod> for BranchUpdateMethod {
    fn from(method: UpdateMethod) -> Self {
        match method {
            UpdateMethod::Merge => Self::Merge,
            UpdateMethod::Rebase => Self::Rebase,
        }
    }
}

#[derive(Serialize)]
struct PullVariables<'a> {
    pull: &'a str,
}

#[derive(Serialize)]
struct HeadedVariables<'a, M> {
    pull: &'a str,
    head: &'a str,
    method: M,
}

#[derive(Serialize)]
struct RefVariables<'a> {
    repository: &'a str,
    #[serde(rename = "ref")]
    name: String,
    before: &'a str,
    after: &'static str,
}

#[derive(Serialize)]
struct NoBody {}

impl ChangeRequestBranches for GitHub {
    /// Does nothing when the base has no commit the head lacks.
    fn update_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        update: &BranchUpdate,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let state = open_at(&api, change, &update.expected_head_sha)?;
        if BaseRef::behind_by(state.base_ref) == Some(0) {
            return Ok(());
        }
        let updated = api.mutate::<IgnoredAny, _>(
            &UPDATE_BRANCH,
            &HeadedVariables {
                pull: &state.id,
                head: &update.expected_head_sha,
                method: BranchUpdateMethod::from(update.method),
            },
        );
        guarded(&api, change, &update.expected_head_sha, updated)
    }

    fn delete_branch(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let state = branch_state(&api, change)?;
        if state.state == PullState::Open {
            return Err(IntegrationError::Conflict(STILL_OPEN.to_owned()));
        }
        let current = state.head_ref.and_then(|head| head.target);
        let (Some(current), Some(repository)) = (current, state.head_repository) else {
            return Ok(());
        };
        if !state.is_cross_repository && state.head_ref_name == state.base_ref_name {
            return Err(IntegrationError::Conflict(HEAD_IS_BASE.to_owned()));
        }
        if repository
            .default_branch_ref
            .is_some_and(|default| default.name == state.head_ref_name)
        {
            return Err(IntegrationError::Conflict(DEFAULT_BRANCH.to_owned()));
        }
        if current.oid != expected_head_sha || state.head_ref_oid != expected_head_sha {
            return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
        }
        let _: IgnoredAny = api.mutate(
            &DELETE_BRANCH,
            &RefVariables {
                repository: &repository.id,
                name: format!("{BRANCH_REFS}{}", state.head_ref_name),
                before: &current.oid,
                after: NO_OBJECT,
            },
        )?;
        Ok(())
    }

    fn set_auto_merge(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        auto_merge: &AutoMergeChange,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let state = open_at(&api, change, &auto_merge.expected_head_sha)?;
        let set = match auto_merge.method {
            Some(method) => api.mutate::<IgnoredAny, _>(
                &ENABLE_AUTO_MERGE,
                &HeadedVariables {
                    pull: &state.id,
                    head: &auto_merge.expected_head_sha,
                    method: MergeMethodWire::from(method),
                },
            ),
            None => api.mutate(&DISABLE_AUTO_MERGE, &PullVariables { pull: &state.id }),
        };
        guarded(&api, change, &auto_merge.expected_head_sha, set)
    }

    fn revert(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequest, IntegrationError> {
        let api = Api::new(connection)?;
        let state = branch_state(&api, change)?;
        if state.state != PullState::Merged {
            return Err(IntegrationError::Conflict(NOT_MERGED.to_owned()));
        }
        let reverted: Reverted = api.mutate(&REVERT, &PullVariables { pull: &state.id })?;
        reverted
            .revert_pull_request
            .revert_pull_request
            .map(ChangeRequest::from)
            .ok_or_else(|| IntegrationError::Failed(NO_REVERT.to_owned()))
    }

    /// Approves each run of the head that waits for approval, reading the
    /// pull request again before each so a head pushed meanwhile never runs
    /// unseen.
    fn approve_workflows(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        expected_head_sha: &str,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(&change.repo)?;
        let pull = fresh_pull(&api, change)?;
        if !pull.cross_repository() {
            return Err(IntegrationError::Invalid(SAME_REPOSITORY.to_owned()));
        }
        if pull.head.sha != expected_head_sha {
            return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
        }
        for run in waiting_runs(&api, change, &pull, true)? {
            let now = fresh_pull(&api, change)?;
            if now.head.sha != pull.head.sha
                || now.head.branch != pull.head.branch
                || now.head_owner() != pull.head_owner()
            {
                return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
            }
            let id = run.id.to_string();
            let current: WorkflowRun =
                api.get_fresh(&[REPOS, owner, name, ACTIONS, RUNS, &id], &[])?;
            if !current.awaits_approval() {
                continue;
            }
            let response = api.write(
                Method::Post,
                &[REPOS, owner, name, ACTIONS, RUNS, &id, APPROVE],
                &NoBody {},
            )?;
            if !response.is_success() {
                return Err(IntegrationError::from_status(
                    response.status,
                    refusal_message(&response),
                ));
            }
        }
        Ok(())
    }
}

/// The head's workflow runs that wait for approval, `fresh` past every kept
/// answer.
fn waiting_runs(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    pull: &Pull,
    fresh: bool,
) -> Result<Vec<WorkflowRun>, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    let segments = [REPOS, owner, name, ACTIONS, RUNS];
    let query = [
        (HEAD_SHA, pull.head.sha.as_str()),
        (EVENT, PULL_REQUEST_EVENT),
        (STATUS, ACTION_REQUIRED),
        (PER_PAGE, RUNS_PAGE),
    ];
    let runs: WorkflowRuns = if fresh {
        api.get_fresh(&segments, &query)?
    } else {
        api.get(&segments, &query)?
    };
    Ok(runs
        .workflow_runs
        .into_iter()
        .filter(|run| {
            run.head_sha == pull.head.sha
                && run.head_branch == pull.head.branch
                && run.awaits_approval()
        })
        .collect())
}

/// Runs of a pull request from another repository that wait for approval,
/// as checks, for those no check names yet.
pub(super) fn waiting_checks(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    pull: &Pull,
    checks: &[Check],
) -> Result<Vec<Check>, IntegrationError> {
    if !pull.cross_repository() {
        return Ok(Vec::new());
    }
    Ok(waiting_runs(api, change, pull, false)?
        .into_iter()
        .map(|run| Check {
            name: run.name.unwrap_or_else(|| UNNAMED_WORKFLOW.to_owned()),
            status: CheckStatus::Completed,
            conclusion: Some(CheckConclusion::ActionRequired),
            url: run.html_url,
            started_at: run.created_at,
            completed_at: None,
            summary: Some(AWAITS_APPROVAL.to_owned()),
        })
        .filter(|waiting| {
            !checks.iter().any(|check| {
                check.name == waiting.name
                    && check.conclusion == Some(CheckConclusion::ActionRequired)
            })
        })
        .collect())
}

fn fresh_pull(api: &Api<'_>, change: &ChangeRequestRef) -> Result<Pull, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    api.get_fresh(
        &[REPOS, owner, name, PULLS, &change.number.to_string()],
        &[],
    )
}

fn branch_state(api: &Api<'_>, change: &ChangeRequestRef) -> Result<BranchState, IntegrationError> {
    let data: RepositoryData<PullRequestOf<BranchState>> =
        api.query_fresh(&BRANCH_STATE, &HeadVariables::of(change)?)?;
    data.repository
        .and_then(|repository| repository.pull_request)
        .ok_or_else(|| not_found(change))
}

/// The state of an open pull request whose head is still `expected`.
fn open_at(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    expected: &str,
) -> Result<BranchState, IntegrationError> {
    let state = branch_state(api, change)?;
    if state.state != PullState::Open {
        return Err(IntegrationError::Conflict(NOT_OPEN.to_owned()));
    }
    if state.head_ref_oid != expected {
        return Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()));
    }
    Ok(state)
}

/// `answer`, unless it failed because the head moved after the check, which
/// is a conflict.
fn guarded(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    expected: &str,
    answer: Result<IgnoredAny, IntegrationError>,
) -> Result<(), IntegrationError> {
    match answer {
        Ok(_) => Ok(()),
        Err(error @ IntegrationError::Failed(_)) => match branch_state(api, change) {
            Ok(state) if state.head_ref_oid != expected => {
                Err(IntegrationError::Conflict(HEAD_MOVED.to_owned()))
            }
            _ => Err(error),
        },
        Err(error) => Err(error),
    }
}
