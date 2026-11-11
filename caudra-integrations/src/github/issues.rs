//! Issues, read. GitHub answers pull requests as issues too, so every answer
//! drops them.

use super::api::Api;
use super::pulls::{PAGE, PER_PAGE, REPOS, owner_and_name};
use super::wire::{IssueSearch, IssueState, RestComment, RestIssue, User};
use super::{GitHub, USER};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::issues::{ISSUE_PAGE_SIZE, IssueTracker, MAX_ISSUE_COMMENTS};
use crate::model::{Comment, Issue, IssueDetail, Page, Person, RepoRef};

const ISSUES: &str = "issues";
const COMMENTS: &str = "comments";
const SEARCH: &str = "search";
const ASSIGNEE: &str = "assignee";
const STATE: &str = "state";
const SORT: &str = "sort";
const UPDATED: &str = "updated";
const DIRECTION: &str = "direction";
const DESCENDING: &str = "desc";
const QUERY: &str = "q";
const OPEN: &str = "open";
const CLOSED: &str = "closed";
const ISSUE_QUALIFIER: &str = "is:issue";
const KEY_MARK: char = '#';
const FIRST_PAGE: u32 = 1;
/// GitHub's search answers no more than its first 1000 results.
const MAX_SEARCH_RESULTS: u64 = 1000;
const NO_REPO: &str = "GitHub issues need a repo such as owner/name";
const INVALID_KEY: &str = "An issue key is a number such as 12, #12 or owner/name#12";
const INVALID_CURSOR: &str = "The cursor is not one this search gave";
const NOT_AN_ISSUE: &str = "is a pull request, not an issue";

impl IssueTracker for GitHub {
    fn search(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Issue>, IntegrationError> {
        let repo = repo.ok_or_else(|| IntegrationError::Invalid(NO_REPO.to_owned()))?;
        let (owner, name) = owner_and_name(repo)?;
        let page = match cursor {
            Some(cursor) => cursor
                .parse::<u32>()
                .ok()
                .filter(|page| *page > FIRST_PAGE)
                .ok_or_else(|| IntegrationError::Invalid(INVALID_CURSOR.to_owned()))?,
            None => FIRST_PAGE,
        };
        let page_text = page.to_string();
        let size_text = ISSUE_PAGE_SIZE.to_string();
        let paging = [(PER_PAGE, size_text.as_str()), (PAGE, page_text.as_str())];
        let next = (page + 1).to_string();
        let api = Api::new(connection)?;
        let query = query.trim();
        if query.is_empty() {
            let viewer: User = api.get(&[USER], &[])?;
            let found: Vec<RestIssue> = api.get(
                &[REPOS, owner, name, ISSUES],
                &[
                    [
                        (ASSIGNEE, viewer.login.as_str()),
                        (STATE, OPEN),
                        (SORT, UPDATED),
                        (DIRECTION, DESCENDING),
                    ]
                    .as_slice(),
                    &paging,
                ]
                .concat(),
            )?;
            let full = found.len() == ISSUE_PAGE_SIZE as usize;
            return Ok(Page {
                items: found
                    .into_iter()
                    .filter(|issue| issue.pull_request.is_none())
                    .map(|issue| detail(repo, issue, Vec::new()).issue)
                    .collect(),
                next_cursor: full.then_some(next),
            });
        }
        let mut items = Vec::new();
        if page == FIRST_PAGE
            && let Ok(number) = number_in(repo, query)
        {
            match api.get::<RestIssue>(&[REPOS, owner, name, ISSUES, &number.to_string()], &[]) {
                Ok(issue) if issue.pull_request.is_none() => {
                    items.push(detail(repo, issue, Vec::new()).issue);
                }
                Ok(_) | Err(IntegrationError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let search = format!("repo:{repo} {ISSUE_QUALIFIER} {query}");
        let found: IssueSearch = api.get(
            &[SEARCH, ISSUES],
            &[[(QUERY, search.as_str())].as_slice(), &paging].concat(),
        )?;
        let reached = u64::from(page) * u64::from(ISSUE_PAGE_SIZE);
        let more = found.items.len() == ISSUE_PAGE_SIZE as usize
            && reached < found.total_count.min(MAX_SEARCH_RESULTS);
        let repository = format!("/{REPOS}/{repo}");
        for issue in found.items {
            let in_repo = issue
                .repository_url
                .to_ascii_lowercase()
                .ends_with(&repository.to_ascii_lowercase());
            if issue.pull_request.is_some() || !in_repo {
                continue;
            }
            let issue = detail(repo, issue, Vec::new()).issue;
            if !items.iter().any(|known: &Issue| known.key == issue.key) {
                items.push(issue);
            }
        }
        Ok(Page {
            items,
            next_cursor: more.then_some(next),
        })
    }

    fn issue(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        key: &str,
    ) -> Result<IssueDetail, IntegrationError> {
        let repo = repo.ok_or_else(|| IntegrationError::Invalid(NO_REPO.to_owned()))?;
        let (owner, name) = owner_and_name(repo)?;
        let number = number_in(repo, key)?.to_string();
        let api = Api::new(connection)?;
        let issue: RestIssue = api.get(&[REPOS, owner, name, ISSUES, &number], &[])?;
        if issue.pull_request.is_some() {
            return Err(IntegrationError::NotFound(format!(
                "{repo}{KEY_MARK}{number} {NOT_AN_ISSUE}"
            )));
        }
        let comments: Vec<RestComment> = api.get(
            &[REPOS, owner, name, ISSUES, &number, COMMENTS],
            &[(PER_PAGE, &MAX_ISSUE_COMMENTS.to_string())],
        )?;
        Ok(detail(
            repo,
            issue,
            comments.into_iter().map(Comment::from).collect(),
        ))
    }
}

/// The number `key` names in `repo`: `12`, `#12` or `owner/name#12`.
pub(super) fn number_in(repo: &RepoRef, key: &str) -> Result<u64, IntegrationError> {
    let key = key.trim();
    let number = match key.rsplit_once(KEY_MARK) {
        Some((named, number)) if named.is_empty() || named.eq_ignore_ascii_case(repo.as_str()) => {
            number
        }
        Some(_) => return Err(IntegrationError::Invalid(INVALID_KEY.to_owned())),
        None => key,
    };
    number
        .parse::<u64>()
        .ok()
        .filter(|_| number.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or_else(|| IntegrationError::Invalid(INVALID_KEY.to_owned()))
}

fn detail(repo: &RepoRef, issue: RestIssue, comments_list: Vec<Comment>) -> IssueDetail {
    let done = issue.state == IssueState::Closed;
    IssueDetail {
        issue: Issue {
            key: format!("{repo}{KEY_MARK}{}", issue.number),
            title: issue.title,
            url: issue.html_url,
            state: if done { CLOSED } else { OPEN }.to_owned(),
            done,
            kind: None,
            assignee: issue.assignee.map(Person::from),
            updated_at: issue.updated_at,
            labels: issue.labels.into_iter().map(|label| label.name).collect(),
        },
        body: issue.body.unwrap_or_default(),
        reporter: issue.user.map(Person::from),
        created_at: issue.created_at,
        comments_list,
    }
}
