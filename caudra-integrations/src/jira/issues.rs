//! Issues, found with JQL and read with their comments.

use url::Url;

use super::Jira;
use super::adf::to_markdown;
use super::api::Api;
use super::jql::{ASSIGNED, issue_key, text_search};
use super::wire::{CommentPage, JiraComment, JiraIssue, SearchPage};
use crate::IntegrationError;
use crate::connection::{Connection, Host};
use crate::issues::{ISSUE_PAGE_SIZE, IssueTracker, MAX_ISSUE_COMMENTS};
use crate::model::{Comment, Issue, IssueDetail, Page, Person, RepoRef};

pub(super) const ISSUE: &str = "issue";
const COMMENT: &str = "comment";
const SEARCH: &str = "search";
const JQL: &str = "jql";
const FIELDS: &str = "fields";
const MAX_RESULTS: &str = "maxResults";
const NEXT_PAGE_TOKEN: &str = "nextPageToken";
const ORDER_BY: &str = "orderBy";
const BY_CREATED: &str = "created";
const SUMMARY_FIELDS: &str = "summary,status,issuetype,assignee,labels,created,updated";
const DETAIL_FIELDS: &str =
    "summary,status,issuetype,assignee,reporter,labels,created,updated,description";
const BROWSE: &str = "browse";
const FOCUSED_COMMENT: &str = "focusedCommentId";
const DONE_CATEGORY: &str = "done";
const INVALID_KEY: &str = "A Jira issue key is a project key and a number, such as PROJ-12";

impl IssueTracker for Jira {
    fn search(
        &self,
        connection: &Connection,
        _repo: Option<&RepoRef>,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Issue>, IntegrationError> {
        let api = Api::new(connection)?;
        let host = connection.host();
        let query = query.trim();
        let mut items = Vec::new();
        if cursor.is_none()
            && let Some(key) = issue_key(query)
        {
            match api.get::<JiraIssue>(&[ISSUE, &key], &[(FIELDS, SUMMARY_FIELDS)]) {
                Ok(found) => items.push(detail(host, found, Vec::new())?.issue),
                Err(IntegrationError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let jql = if query.is_empty() {
            ASSIGNED.to_owned()
        } else {
            text_search(query)
        };
        let size = ISSUE_PAGE_SIZE.to_string();
        let mut params = vec![
            (JQL, jql.as_str()),
            (FIELDS, SUMMARY_FIELDS),
            (MAX_RESULTS, size.as_str()),
        ];
        params.extend(cursor.map(|cursor| (NEXT_PAGE_TOKEN, cursor)));
        let page: SearchPage = api.get(&[SEARCH, JQL], &params)?;
        for found in page.issues {
            let issue = detail(host, found, Vec::new())?.issue;
            if !items.iter().any(|known: &Issue| known.key == issue.key) {
                items.push(issue);
            }
        }
        Ok(Page {
            items,
            next_cursor: page.next_page_token.filter(|_| !page.is_last),
        })
    }

    fn issue(
        &self,
        connection: &Connection,
        _repo: Option<&RepoRef>,
        key: &str,
    ) -> Result<IssueDetail, IntegrationError> {
        let key =
            issue_key(key).ok_or_else(|| IntegrationError::Invalid(INVALID_KEY.to_owned()))?;
        let api = Api::new(connection)?;
        let found: JiraIssue = api.get(&[ISSUE, &key], &[(FIELDS, DETAIL_FIELDS)])?;
        let comments: CommentPage = api.get(
            &[ISSUE, &found.key, COMMENT],
            &[
                (MAX_RESULTS, &MAX_ISSUE_COMMENTS.to_string()),
                (ORDER_BY, BY_CREATED),
            ],
        )?;
        let host = connection.host();
        let comments_list = comments
            .comments
            .into_iter()
            .map(|comment| comment_of(host, &found.key, comment))
            .collect::<Result<_, _>>()?;
        detail(host, found, comments_list)
    }
}

/// Where the site shows issue `key`, with `focused` comment in view.
fn browse(host: &Host, key: &str, focused: Option<&str>) -> Result<String, IntegrationError> {
    let mut url = Url::parse(&format!("https://{host}"))
        .map_err(|error| IntegrationError::Invalid(error.to_string()))?;
    if let Ok(mut path) = url.path_segments_mut() {
        path.clear().extend([BROWSE, key]);
    }
    if let Some(id) = focused {
        url.query_pairs_mut().append_pair(FOCUSED_COMMENT, id);
    }
    Ok(url.into())
}

fn detail(
    host: &Host,
    found: JiraIssue,
    comments_list: Vec<Comment>,
) -> Result<IssueDetail, IntegrationError> {
    let fields = found.fields;
    let (state, done) = fields.status.map_or_else(Default::default, |status| {
        let done = status
            .status_category
            .is_some_and(|category| category.key == DONE_CATEGORY);
        (status.name, done)
    });
    Ok(IssueDetail {
        issue: Issue {
            url: browse(host, &found.key, None)?,
            key: found.key,
            title: fields.summary,
            state,
            done,
            kind: fields.issuetype.map(|kind| kind.name),
            assignee: fields.assignee.map(Person::from),
            updated_at: fields.updated,
            labels: fields.labels,
        },
        body: fields
            .description
            .as_ref()
            .map(to_markdown)
            .unwrap_or_default(),
        reporter: fields.reporter.map(Person::from),
        created_at: fields.created,
        comments_list,
    })
}

fn comment_of(host: &Host, key: &str, comment: JiraComment) -> Result<Comment, IntegrationError> {
    Ok(Comment {
        url: Some(browse(host, key, Some(&comment.id))?),
        id: comment.id,
        author: comment.author.map(Person::from),
        body: comment.body.as_ref().map(to_markdown).unwrap_or_default(),
        created_at: comment.created,
        updated_at: comment.updated,
        can_edit: false,
        reactions: Vec::new(),
    })
}
