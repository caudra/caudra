//! A project's issues, read.

use super::GitLab;
use super::api::Api;
use super::discovery::ISSUES;
use super::merge_requests::{
    CREATED_AT, DESCENDING, FIRST_PAGE, IIDS, IN, NOTES, ORDER_ASCENDING, ORDER_BY, PAGE, PER_PAGE,
    PROJECTS, SEARCH, SORT, STATE, TITLE, UPDATED_AT, cursor_page,
};
use super::wire::{Issue as IssueWire, IssueState, Note};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::issues::{ISSUE_PAGE_SIZE, IssueTracker, MAX_ISSUE_COMMENTS};
use crate::model::{Comment, Issue, IssueDetail, Page, Person, RepoRef};

const SCOPE: &str = "scope";
const ASSIGNED_TO_ME: &str = "assigned_to_me";
const OPENED: &str = "opened";
const CLOSED: &str = "closed";
/// The type every plain issue has, which says nothing worth showing.
const PLAIN_ISSUE: &str = "issue";
const KEY_MARK: char = '#';
const NOTE_ANCHOR: &str = "#note_";
pub(super) const NO_REPO: &str = "GitLab issues need a project such as group/name";
pub(super) const INVALID_KEY: &str = "An issue key is a number such as 12, #12 or group/name#12";

impl IssueTracker for GitLab {
    /// The issue whose number `query` is first, then open issues whose
    /// titles match it, or the open issues assigned to the account when it
    /// is empty.
    fn search(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Issue>, IntegrationError> {
        let repo = repo.ok_or_else(|| IntegrationError::Invalid(NO_REPO.to_owned()))?;
        let page = cursor_page(cursor)?;
        let page_text = page.to_string();
        let size_text = ISSUE_PAGE_SIZE.to_string();
        let segments = [PROJECTS, repo.as_str(), ISSUES];
        let api = Api::new(connection)?;
        let query = query.trim();
        let mut items = Vec::new();
        if page == FIRST_PAGE
            && let Ok(number) = number_in(repo, query)
        {
            let number = number.to_string();
            let found: Vec<IssueWire> = api.get(&segments, &[(IIDS, number.as_str())])?;
            items.extend(
                found
                    .into_iter()
                    .map(|issue| detail(repo, issue, Vec::new()).issue),
            );
        }
        let mut params = vec![
            (STATE, OPENED),
            (ORDER_BY, UPDATED_AT),
            (SORT, DESCENDING),
            (PER_PAGE, size_text.as_str()),
            (PAGE, page_text.as_str()),
        ];
        if query.is_empty() {
            params.push((SCOPE, ASSIGNED_TO_ME));
        } else {
            params.extend([(SEARCH, query), (IN, TITLE)]);
        }
        let found: Vec<IssueWire> = api.get(&segments, &params)?;
        let full = found.len() == ISSUE_PAGE_SIZE as usize;
        for issue in found {
            let issue = detail(repo, issue, Vec::new()).issue;
            if !items.iter().any(|known: &Issue| known.key == issue.key) {
                items.push(issue);
            }
        }
        Ok(Page {
            items,
            next_cursor: full.then(|| (page + 1).to_string()),
        })
    }

    fn issue(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        key: &str,
    ) -> Result<IssueDetail, IntegrationError> {
        let repo = repo.ok_or_else(|| IntegrationError::Invalid(NO_REPO.to_owned()))?;
        let number = number_in(repo, key)?.to_string();
        let api = Api::new(connection)?;
        let segments = [PROJECTS, repo.as_str(), ISSUES, number.as_str()];
        let issue: IssueWire = api.get(&segments, &[])?;
        let notes: Vec<Note> = api.get(
            &[segments.as_slice(), &[NOTES]].concat(),
            &[
                (ORDER_BY, CREATED_AT),
                (SORT, ORDER_ASCENDING),
                (PER_PAGE, &MAX_ISSUE_COMMENTS.to_string()),
            ],
        )?;
        let comments = notes
            .into_iter()
            .filter(|note| !note.system)
            .map(|note| Comment {
                id: note.id.to_string(),
                url: Some(format!("{}{NOTE_ANCHOR}{}", issue.web_url, note.id)),
                author: note.author.map(Person::from),
                body: note.body,
                created_at: note.created_at,
                updated_at: note.updated_at,
                can_edit: false,
                reactions: Vec::new(),
            })
            .collect();
        Ok(detail(repo, issue, comments))
    }
}

/// The number `key` names in `repo`: `12`, `#12` or `group/name#12`.
fn number_in(repo: &RepoRef, key: &str) -> Result<u64, IntegrationError> {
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

fn detail(repo: &RepoRef, issue: IssueWire, comments_list: Vec<Comment>) -> IssueDetail {
    let done = issue.state == IssueState::Closed;
    IssueDetail {
        issue: Issue {
            key: format!("{repo}{KEY_MARK}{}", issue.iid),
            title: issue.title,
            url: issue.web_url,
            state: if done { CLOSED } else { OPENED }.to_owned(),
            done,
            kind: issue.issue_type.filter(|kind| kind != PLAIN_ISSUE),
            assignee: issue
                .assignee
                .or_else(|| issue.assignees.into_iter().next())
                .map(Person::from),
            updated_at: issue.updated_at,
            labels: issue.labels,
        },
        body: issue.description.unwrap_or_default(),
        reporter: issue.author.map(Person::from),
        created_at: issue.created_at,
        comments_list,
    }
}
