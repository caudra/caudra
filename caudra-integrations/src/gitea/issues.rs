//! Issues across the server's repositories, read.

use super::api::{Api, FIRST_PAGE, REPOS, cursor_page, repo_path};
use super::pulls::{ALL, COMMENTS, ISSUES, OPEN, RECENT_UPDATE, SORT, STATE};
use super::wire::{Issue as IssueReply, IssueComment};
use super::{Flavor, Forge};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::issues::{ISSUE_PAGE_SIZE, IssueTracker, MAX_ISSUE_COMMENTS};
use crate::model::{Issue, IssueDetail, Page, Person, RepoRef};

pub(super) const SEARCH: &str = "search";
pub(super) const TYPE: &str = "type";
pub(super) const ISSUES_TYPE: &str = "issues";
pub(super) const TRUE: &str = "true";
pub(super) const QUERY: &str = "q";
const ASSIGNED: &str = "assigned";
const OWNER: &str = "owner";
const KEY_MARK: char = '#';
const OPEN_STATE: &str = "open";
const CLOSED_STATE: &str = "closed";
pub(super) const INVALID_KEY: &str =
    "An issue key is owner/name#12, or a number such as 12 or #12 with its repository";

impl IssueTracker for Forge {
    /// The issue whose key `query` is first, then every issue whose text
    /// matches it, or the open issues assigned to the account when it is
    /// empty. `repo` narrows the search to that repository.
    fn search(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Issue>, IntegrationError> {
        let page = cursor_page(cursor)?;
        let api = Api::new(connection)?;
        let query = query.trim();
        let mut items = Vec::new();
        if page == FIRST_PAGE
            && !query.is_empty()
            && let Ok((repo, number)) = key_of(repo, query)
        {
            match issue_reply(&api, &repo, number) {
                Ok(found) if found.pull_request.is_none() => items.push(issue_of(&repo, found)),
                Ok(_) | Err(IntegrationError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut params = vec![(TYPE, ISSUES_TYPE)];
        if query.is_empty() {
            params.extend([(STATE, OPEN), (ASSIGNED, TRUE)]);
        } else {
            params.extend([(STATE, ALL), (QUERY, query)]);
        }
        if let Some(owner) = repo.and_then(|repo| repo.segments().next()) {
            params.push((OWNER, owner));
        }
        if self.flavor == Flavor::Forgejo {
            params.push((SORT, RECENT_UPDATE));
        }
        let size = ISSUE_PAGE_SIZE as usize;
        let found = api.page::<IssueReply>(&[REPOS, ISSUES, SEARCH], &params, page, size)?;
        let more = found.more(page * found.items.len());
        for found in found.items {
            let Some(named) = found
                .repository
                .as_ref()
                .map(|named| named.full_name.clone())
            else {
                continue;
            };
            let in_scope = repo.is_none_or(|repo| repo.as_str().eq_ignore_ascii_case(&named));
            let Ok(named) = RepoRef::parse(&named) else {
                continue;
            };
            if !in_scope || found.pull_request.is_some() {
                continue;
            }
            let issue = issue_of(&named, found);
            if !items.iter().any(|known: &Issue| known.key == issue.key) {
                items.push(issue);
            }
        }
        Ok(Page {
            items,
            next_cursor: more.then(|| (page + 1).to_string()),
        })
    }

    fn issue(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        key: &str,
    ) -> Result<IssueDetail, IntegrationError> {
        let (repo, number) = key_of(repo, key)?;
        let api = Api::new(connection)?;
        let viewer = api.viewer()?;
        let found = issue_reply(&api, &repo, number)?;
        let number = number.to_string();
        let comments: Vec<IssueComment> =
            api.get(&repo_path(&repo, &[ISSUES, &number, COMMENTS])?, &[])?;
        let comments_list = comments
            .into_iter()
            .take(MAX_ISSUE_COMMENTS as usize)
            .map(|comment| comment.into_comment(Some(&viewer)))
            .collect();
        let body = found.body.clone().unwrap_or_default();
        let reporter = found.user.clone().map(Person::from);
        let created_at = found.created_at;
        Ok(IssueDetail {
            issue: issue_of(&repo, found),
            body,
            reporter,
            created_at,
            comments_list,
        })
    }
}

fn issue_reply(api: &Api<'_>, repo: &RepoRef, number: u64) -> Result<IssueReply, IntegrationError> {
    let number = number.to_string();
    api.get(&repo_path(repo, &[ISSUES, &number])?, &[])
}

/// The repository and number `key` names: `owner/name#12`, or `#12` and
/// `12` in `repo`.
fn key_of(repo: Option<&RepoRef>, key: &str) -> Result<(RepoRef, u64), IntegrationError> {
    let invalid = || IntegrationError::Invalid(INVALID_KEY.to_owned());
    let key = key.trim();
    let (named, number) = key.rsplit_once(KEY_MARK).unwrap_or(("", key));
    let repo = if named.is_empty() {
        repo.cloned().ok_or_else(invalid)?
    } else {
        RepoRef::parse(named).map_err(|_| invalid())?
    };
    let number = number
        .parse::<u64>()
        .ok()
        .filter(|_| number.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(invalid)?;
    Ok((repo, number))
}

fn issue_of(repo: &RepoRef, issue: IssueReply) -> Issue {
    let done = issue.done();
    Issue {
        key: format!("{repo}{KEY_MARK}{}", issue.number),
        title: issue.title,
        url: issue.html_url,
        state: if done { CLOSED_STATE } else { OPEN_STATE }.to_owned(),
        done,
        kind: None,
        assignee: issue
            .assignee
            .or_else(|| issue.assignees.into_iter().flatten().next())
            .map(Person::from),
        updated_at: issue.updated_at,
        labels: issue.labels.into_iter().map(|label| label.name).collect(),
    }
}
