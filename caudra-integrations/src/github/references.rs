//! What a GitHub comment box suggests: issues and pull requests by number or
//! title, and the people who can be mentioned.

use serde::{Deserialize, Serialize};

use super::api::Api;
use super::pulls::owner_and_name;
use super::queries::Document;
use super::search::quoted;
use super::{GitHub, NUMBER_SIGIL};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{Participant, Reference, ReferenceKind, ReferenceState, RepoRef};
use crate::references::{MAX_SUGGESTIONS, References};

/// The highest number GitHub's `Int` takes.
const MAX_NUMBER: u64 = i32::MAX as u64;
const UNKNOWN_SIGIL: &str = "GitHub has no references with that sigil";
const REFERENCE_FIELDS: &str = "fragment ReferenceFields on IssueOrPullRequest {
  __typename
  ... on Issue { number title url issueState: state }
  ... on PullRequest { number title url isDraft pullState: state }
}";
const LOOKUP: Document = Document {
    operation: "ReferenceLookup",
    text: "query ReferenceLookup($owner: String!, $name: String!, $number: Int!, $search: String!) {
  repository(owner: $owner, name: $name) { issueOrPullRequest(number: $number) { ...ReferenceFields } }
  search(query: $search, type: ISSUE, first: 20) { nodes { ...ReferenceFields } }
}",
    fragments: &[REFERENCE_FIELDS],
};
const SEARCH: Document = Document {
    operation: "ReferenceSearch",
    text: "query ReferenceSearch($search: String!) {
  search(query: $search, type: ISSUE, first: 20) { nodes { ...ReferenceFields } }
}",
    fragments: &[REFERENCE_FIELDS],
};
const MENTIONABLE: Document = Document {
    operation: "MentionableUsers",
    text: "query MentionableUsers($owner: String!, $name: String!, $query: String!) {
  repository(owner: $owner, name: $name) { mentionableUsers(first: 50, query: $query) { nodes { login name } } }
}",
    fragments: &[],
};

#[derive(Serialize)]
struct LookupVariables<'a> {
    owner: &'a str,
    name: &'a str,
    number: u64,
    search: &'a str,
}

#[derive(Serialize)]
struct SearchVariables<'a> {
    search: &'a str,
}

#[derive(Serialize)]
struct MentionVariables<'a> {
    owner: &'a str,
    name: &'a str,
    query: &'a str,
}

#[derive(Deserialize)]
struct Lookup {
    repository: Option<Numbered>,
    search: Found,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Numbered {
    issue_or_pull_request: Option<Node>,
}

#[derive(Deserialize)]
struct Searched {
    search: Found,
}

#[derive(Deserialize)]
struct Found {
    nodes: Vec<Option<Node>>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum Node {
    Issue {
        number: u64,
        title: String,
        url: String,
        #[serde(rename = "issueState")]
        state: IssueState,
    },
    PullRequest {
        number: u64,
        title: String,
        url: String,
        #[serde(rename = "isDraft")]
        draft: bool,
        #[serde(rename = "pullState")]
        state: PullState,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum IssueState {
    Open,
    Closed,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum PullState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
struct Mentionable {
    repository: Option<MentionableRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MentionableRepository {
    mentionable_users: MentionableUsers,
}

#[derive(Deserialize)]
struct MentionableUsers {
    nodes: Vec<Option<MentionableUser>>,
}

#[derive(Deserialize)]
struct MentionableUser {
    login: String,
    name: Option<String>,
}

impl Node {
    fn reference(self) -> Option<Reference> {
        match self {
            Self::Issue {
                number,
                title,
                url,
                state,
            } => Some(Reference {
                kind: ReferenceKind::Issue,
                number,
                title,
                state: match state {
                    IssueState::Open => ReferenceState::Open,
                    IssueState::Closed => ReferenceState::Closed,
                },
                draft: false,
                url,
            }),
            Self::PullRequest {
                number,
                title,
                url,
                draft,
                state,
            } => Some(Reference {
                kind: ReferenceKind::ChangeRequest,
                number,
                title,
                state: match state {
                    PullState::Open => ReferenceState::Open,
                    PullState::Closed => ReferenceState::Closed,
                    PullState::Merged => ReferenceState::Merged,
                },
                draft,
                url,
            }),
            Self::Other => None,
        }
    }
}

impl References for GitHub {
    /// The issue or pull request whose number `query` is, then those whose
    /// titles hold `query`, most recently updated first. A number GitHub
    /// does not know leaves the title matches.
    fn references(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        sigil: &str,
        query: &str,
    ) -> Result<Vec<Reference>, IntegrationError> {
        if sigil != NUMBER_SIGIL {
            return Err(IntegrationError::Invalid(UNKNOWN_SIGIL.to_owned()));
        }
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(repo)?;
        let query = query.trim();
        let search = search_text(repo, query);
        let number = (!query.is_empty() && query.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| query.parse::<u64>().ok())
            .flatten()
            .filter(|number| *number <= MAX_NUMBER);
        let searched = |api: &Api<'_>| {
            api.query::<Searched, _>(&SEARCH, &SearchVariables { search: &search })
                .map(|searched| searched.search.nodes)
        };
        let (exact, nodes) = match number {
            Some(number) => {
                let variables = LookupVariables {
                    owner,
                    name,
                    number,
                    search: &search,
                };
                match api.query::<Lookup, _>(&LOOKUP, &variables) {
                    Ok(lookup) => (
                        lookup
                            .repository
                            .and_then(|repository| repository.issue_or_pull_request),
                        lookup.search.nodes,
                    ),
                    Err(IntegrationError::NotFound(_)) => (None, searched(&api)?),
                    Err(error) => return Err(error),
                }
            }
            None => (None, searched(&api)?),
        };
        let mut found: Vec<Reference> = Vec::new();
        for reference in exact
            .into_iter()
            .chain(nodes.into_iter().flatten())
            .filter_map(Node::reference)
        {
            if !found.iter().any(|known| known.number == reference.number) {
                found.push(reference);
            }
        }
        found.truncate(MAX_SUGGESTIONS);
        Ok(found)
    }

    fn mentions(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &str,
    ) -> Result<Vec<Participant>, IntegrationError> {
        let (owner, name) = owner_and_name(repo)?;
        let found: Mentionable = Api::new(connection)?.query(
            &MENTIONABLE,
            &MentionVariables {
                owner,
                name,
                query: query.trim(),
            },
        )?;
        Ok(found
            .repository
            .map(|repository| repository.mentionable_users.nodes)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .take(MAX_SUGGESTIONS)
            .map(|user| Participant {
                login: user.login,
                name: user.name.filter(|name| !name.is_empty()),
                team: false,
            })
            .collect())
    }
}

/// A title search in `repo`, most recently updated first. `query` is quoted
/// whole with its own quotes taken out, so it can add no qualifier.
fn search_text(repo: &RepoRef, query: &str) -> String {
    match quoted(query) {
        Some(words) => format!("repo:{repo} in:title {words} sort:updated-desc"),
        None => format!("repo:{repo} sort:updated-desc"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::testing::{Fake, connection};

    const HOST: &str = "github.com";
    const REPO: &str = "octo/hello";
    const GRAPHQL_URL: &str = "https://api.github.com/graphql";

    fn repo() -> RepoRef {
        RepoRef::parse(REPO).unwrap()
    }

    fn issue(number: u64, title: &str) -> Value {
        json!({
            "__typename": "Issue", "number": number, "title": title,
            "url": format!("https://github.com/octo/hello/issues/{number}"), "issueState": "OPEN",
        })
    }

    fn pull(number: u64, title: &str) -> Value {
        json!({
            "__typename": "PullRequest", "number": number, "title": title,
            "url": format!("https://github.com/octo/hello/pull/{number}"),
            "isDraft": true, "pullState": "MERGED",
        })
    }

    fn numbers(references: &[Reference]) -> Vec<u64> {
        references
            .iter()
            .map(|reference| reference.number)
            .collect()
    }

    #[test_case("", "repo:octo/hello sort:updated-desc"; "empty")]
    #[test_case("greeting", "repo:octo/hello in:title \"greeting\" sort:updated-desc"; "a_word")]
    #[test_case("a\" repo:evil/x \"b", "repo:octo/hello in:title \"a repo:evil/x b\" sort:updated-desc"; "quotes_taken_out")]
    #[test_case("\"\"", "repo:octo/hello sort:updated-desc"; "only_quotes")]
    fn the_search_quotes_what_was_typed(query: &str, search: &str) {
        assert_eq!(search_text(&repo(), query), search);
    }

    #[test]
    fn the_exact_number_comes_first_then_title_matches_once_each() {
        let fake = Arc::new(Fake::default());
        let matches: Vec<Value> = [issue(12, "Greeting 12"), pull(7, "Localize")]
            .into_iter()
            .chain((20..30).map(|number| issue(number, "More")))
            .collect();
        fake.operation(
            GRAPHQL_URL,
            LOOKUP.operation,
            &json!({ "data": {
                "repository": { "issueOrPullRequest": pull(12, "Twelve") },
                "search": { "nodes": matches },
            }}),
        );
        let connection = connection(&fake, HOST);

        let found =
            References::references(&GitHub, &connection, &repo(), NUMBER_SIGIL, " 12 ").unwrap();

        assert_eq!(numbers(&found), [12, 7, 20, 21, 22, 23, 24, 25]);
        assert_eq!(
            (found[0].kind, found[0].state, found[0].draft),
            (ReferenceKind::ChangeRequest, ReferenceState::Merged, true)
        );
        let sent = &fake.sent()[0];
        assert_eq!(
            sent.body.as_ref().unwrap()["variables"],
            json!({
                "owner": "octo", "name": "hello", "number": 12,
                "search": "repo:octo/hello in:title \"12\" sort:updated-desc",
            })
        );
    }

    #[test]
    fn a_missing_number_still_searches_titles() {
        let fake = Arc::new(Fake::default());
        fake.operation(
            GRAPHQL_URL,
            LOOKUP.operation,
            &json!({
                "data": { "repository": { "issueOrPullRequest": null }, "search": { "nodes": [] } },
                "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to an issue or pull request with the number of 99." }],
            }),
        );
        fake.operation(
            GRAPHQL_URL,
            SEARCH.operation,
            &json!({ "data": { "search": { "nodes": [issue(990, "Release 99")] } } }),
        );
        let connection = connection(&fake, HOST);

        let found =
            References::references(&GitHub, &connection, &repo(), NUMBER_SIGIL, "99").unwrap();

        assert_eq!(numbers(&found), [990]);
        let operations: Vec<Option<String>> =
            fake.sent().into_iter().map(|sent| sent.operation).collect();
        assert_eq!(
            operations,
            [
                Some(LOOKUP.operation.to_owned()),
                Some(SEARCH.operation.to_owned())
            ]
        );
    }

    #[test_case("fix"; "words")]
    #[test_case("2147483648"; "past_github_int")]
    fn text_or_a_number_too_large_only_searches(query: &str) {
        let fake = Arc::new(Fake::default());
        fake.operation(
            GRAPHQL_URL,
            SEARCH.operation,
            &json!({ "data": { "search": { "nodes": [issue(3, "Fix it"), null] } } }),
        );
        let connection = connection(&fake, HOST);

        let found =
            References::references(&GitHub, &connection, &repo(), NUMBER_SIGIL, query).unwrap();

        assert_eq!(numbers(&found), [3]);
        assert_eq!(fake.sent().len(), 1);
    }

    #[test]
    fn another_sigil_is_refused() {
        let fake = Arc::new(Fake::default());
        let connection = connection(&fake, HOST);

        let refused = References::references(&GitHub, &connection, &repo(), "!", "1");

        assert!(matches!(refused, Err(IntegrationError::Invalid(_))));
        assert!(fake.sent().is_empty());
    }

    #[test]
    fn mentions_are_at_most_eight_mentionable_users() {
        let fake = Arc::new(Fake::default());
        let users: Vec<Value> = (0..12)
            .map(|index| json!({ "login": format!("user{index}"), "name": "" }))
            .collect();
        fake.operation(
            GRAPHQL_URL,
            MENTIONABLE.operation,
            &json!({ "data": { "repository": { "mentionableUsers": { "nodes": users } } } }),
        );
        let connection = connection(&fake, HOST);

        let found = GitHub.mentions(&connection, &repo(), " us ").unwrap();

        assert_eq!(found.len(), MAX_SUGGESTIONS);
        assert_eq!(
            found[0],
            Participant {
                login: "user0".to_owned(),
                name: None,
                team: false
            }
        );
        assert_eq!(
            fake.sent()[0].body.as_ref().unwrap()["variables"]["query"],
            "us"
        );
    }
}
