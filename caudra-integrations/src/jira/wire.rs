//! Jira's answers as it sends them.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::model::Person;

const OFFSET_DIGITS: usize = 4;
const OFFSET_SIGNS: &[u8] = b"+-";
const OFFSET_COLON: char = ':';
const HOURS_DIGITS: usize = 2;

#[derive(Deserialize)]
pub(super) struct Errors {
    #[serde(default, rename = "errorMessages")]
    pub error_messages: Vec<String>,
    #[serde(default)]
    pub errors: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JiraUser {
    account_id: String,
    display_name: Option<String>,
    email_address: Option<String>,
}

impl From<JiraUser> for Person {
    /// Jira has no handle: the email address stands in for one where the
    /// account shows it, and the account id where it does not.
    fn from(user: JiraUser) -> Self {
        Self {
            login: user
                .email_address
                .filter(|email| !email.is_empty())
                .unwrap_or(user.account_id),
            name: user.display_name.filter(|name| !name.is_empty()),
            url: None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct StatusCategory {
    pub key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Status {
    pub name: String,
    pub status_category: Option<StatusCategory>,
}

#[derive(Deserialize)]
pub(super) struct IssueType {
    pub name: String,
}

#[derive(Deserialize)]
pub(super) struct Fields {
    pub summary: String,
    pub status: Option<Status>,
    pub issuetype: Option<IssueType>,
    pub assignee: Option<JiraUser>,
    pub reporter: Option<JiraUser>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(deserialize_with = "jira_time")]
    pub created: Timestamp,
    #[serde(deserialize_with = "jira_time")]
    pub updated: Timestamp,
    pub description: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct JiraIssue {
    pub key: String,
    pub fields: Fields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SearchPage {
    pub issues: Vec<JiraIssue>,
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub is_last: bool,
}

#[derive(Deserialize)]
pub(super) struct JiraComment {
    pub id: String,
    pub author: Option<JiraUser>,
    pub body: Option<Value>,
    #[serde(deserialize_with = "jira_time")]
    pub created: Timestamp,
    #[serde(deserialize_with = "jira_time")]
    pub updated: Timestamp,
}

#[derive(Deserialize)]
pub(super) struct CommentPage {
    pub comments: Vec<JiraComment>,
}

/// Jira writes its offsets without a colon, as `2026-11-10T09:00:00.000+0000`.
fn jira_time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_time(&text).map_err(serde::de::Error::custom)
}

pub(super) fn parse_time(text: &str) -> Result<Timestamp, jiff::Error> {
    let split = text.len().saturating_sub(OFFSET_DIGITS + 1);
    let bare_offset = text.is_char_boundary(split)
        && text
            .as_bytes()
            .get(split)
            .is_some_and(|sign| OFFSET_SIGNS.contains(sign))
        && text[split + 1..].bytes().all(|byte| byte.is_ascii_digit());
    if !bare_offset {
        return text.parse();
    }
    let (time, offset) = text.split_at(split + 1 + HOURS_DIGITS);
    format!("{time}{OFFSET_COLON}{offset}").parse()
}
