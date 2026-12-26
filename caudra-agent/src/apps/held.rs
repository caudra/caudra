//! The user's connections as far as a space allows them. Limits are read again on every call, so a
//! change holds for a session that already runs.

use std::sync::Arc;

use caudra_apps::bindings::Available;
use caudra_apps::{
    ConnectionAnswer, ConnectionCall, ConnectionReply, FailureKind, HostFailure, Operation,
};
use caudra_config::limits::{Blocked, EffectiveLimits, LimitPart, Refusal};
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_integrations::api::path_segments;
use caudra_integrations::cutoff::Cutoff;
use caudra_integrations::issues::repository_of;
use caudra_integrations::registry::integration;
use serde_json::Value;

use super::Connections;

const NO_SUCH_CONNECTION: &str = "the connection is no longer saved";
/// Joins a connection's service and label to the name limits know it by.
const NAME_SEPARATOR: &str = ":";
/// Where a page of a tracker's search has its issues.
const ITEMS: &str = "items";
const KEY: &str = "key";
/// Between an owner and a name. Without one, a repository is named by its number on the service.
const PATH_SEPARATOR: char = '/';

/// `github:alice on github.com`: what limits name a connection by.
pub fn limit_name(connection: &Available) -> String {
    [connection.service.as_str(), &connection.label].join(NAME_SEPARATOR)
}

pub struct SpaceConnections {
    saved: Arc<dyn Connections>,
    space: SpaceContext,
}

impl SpaceConnections {
    pub fn new(saved: Arc<dyn Connections>, space: SpaceContext) -> Self {
        Self { saved, space }
    }

    /// What the space allows now, unless that rules out `operation` through `connection`. The
    /// issues a typed operation reads may be of other repositories than it names, which is known
    /// only once it answered.
    pub fn check(
        &self,
        connection: &Available,
        operation: &Operation,
    ) -> Result<Arc<SpaceView>, Refusal> {
        self.allowed(connection, operation)
            .map_err(|refusal| self.space.refuse(refusal))
    }

    fn allowed(
        &self,
        connection: &Available,
        operation: &Operation,
    ) -> Result<Arc<SpaceView>, Refusal> {
        let view = self.space.current()?;
        view.check_running()?;
        let limits = view.limits();
        limits.check(LimitPart::Connection, &limit_name(connection))?;
        match operation {
            Operation::Request(request) => {
                let path = path_segments(&request.path).unwrap_or_default();
                let named = integration(&connection.service)
                    .and_then(|service| service.repository_of(&path));
                match named {
                    Some(repository) => limits.check(LimitPart::Repository, &repository)?,
                    None => limits.check_unnamed(LimitPart::Repository)?,
                }
            }
            Operation::Issue { key, repo } => {
                let named = repository_of(key);
                if !named.is_empty() && named != key {
                    limits.check(LimitPart::Repository, named)?;
                }
                check_repo(limits, repo.as_deref())?;
            }
            Operation::Search { repo, .. } => check_repo(limits, repo.as_deref())?,
        }
        Ok(view)
    }

    fn admit(&self, call: &ConnectionCall) -> Result<Arc<SpaceView>, HostFailure> {
        let refused = |reason| HostFailure::new(FailureKind::Refused, reason);
        let connection = self
            .saved
            .available()
            .map_err(refused)?
            .into_iter()
            .find(|connection| connection.id == call.connection)
            .ok_or_else(|| HostFailure::new(FailureKind::NotFound, NO_SUCH_CONNECTION))?;
        self.check(&connection, &call.operation)
            .map_err(|refusal| refused(refusal.to_string()))
    }
}

impl Connections for SpaceConnections {
    fn available(&self) -> Result<Vec<Available>, String> {
        let view = self
            .space
            .current()
            .map_err(|refusal| refusal.to_string())?;
        let mut available = self.saved.available()?;
        available.retain(|connection| {
            view.limits()
                .allows(LimitPart::Connection, &limit_name(connection))
        });
        Ok(available)
    }

    fn call(&self, call: ConnectionCall, cutoff: Arc<Cutoff>) -> ConnectionAnswer {
        let view = match self.admit(&call) {
            Ok(view) => view,
            Err(failure) => return ConnectionAnswer::failed(failure),
        };
        let limited = view.limits().limits_part(LimitPart::Repository);
        let call = ConnectionCall {
            follows_redirects: call.follows_redirects && !limited,
            ..call
        };
        let mut answer = self.saved.call(call, cutoff);
        if let Ok(ConnectionReply::Data(data)) = &mut answer.reply
            && let Err(blocked) = withhold(view.limits(), data)
        {
            let refusal = self.space.refuse(blocked.into());
            answer.reply = Err(HostFailure::new(FailureKind::Refused, refusal.to_string()));
        }
        answer
    }
}

/// Refuses a `repo` the limits block, and one named by a number while they limit any.
fn check_repo(limits: &EffectiveLimits, repo: Option<&str>) -> Result<(), Refusal> {
    match repo {
        Some(repo) if repo.contains(PATH_SEPARATOR) => {
            Ok(limits.check(LimitPart::Repository, repo)?)
        }
        Some(_) => limits.check_unnamed(LimitPart::Repository),
        None => Ok(()),
    }
}

/// Takes the issues of blocked repositories out of a page, and refuses one that was read alone.
fn withhold(limits: &EffectiveLimits, data: &mut Value) -> Result<(), Blocked> {
    let check = |issue: &Value| {
        let key = issue[KEY].as_str().unwrap_or_default();
        limits.check(LimitPart::Repository, repository_of(key))
    };
    match data.get_mut(ITEMS).and_then(Value::as_array_mut) {
        Some(issues) => {
            issues.retain(|issue| check(issue).is_ok());
            Ok(())
        }
        None => check(data),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use caudra_apps::HttpAnswer;
    use caudra_apps::connections::check_direct;
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const GITHUB: &str = "github";
    const JIRA: &str = "jira";
    const ALICE: &str = "alice";
    const REPOSITORIES: &str = "repositories";
    const FOLLOWS_REDIRECTS: &str = "follows_redirects";
    const TIMEOUT: Duration = Duration::from_secs(5);

    /// Answers a typed operation with `data`, and a request with whether it may
    /// follow a redirect.
    struct Saved {
        data: Value,
    }

    fn saved(service: &str) -> Available {
        Available {
            id: service.to_owned(),
            service: service.to_owned(),
            label: ALICE.to_owned(),
            identity: ALICE.to_owned(),
        }
    }

    impl Connections for Saved {
        fn available(&self) -> Result<Vec<Available>, String> {
            Ok([GITHUB, JIRA].map(saved).into())
        }

        fn call(&self, call: ConnectionCall, _cutoff: Arc<Cutoff>) -> ConnectionAnswer {
            let reply = match call.operation {
                Operation::Request(_) => ConnectionReply::Http(HttpAnswer {
                    status: 200,
                    headers: Vec::new(),
                    body: json!({FOLLOWS_REDIRECTS: call.follows_redirects})
                        .to_string()
                        .into_bytes(),
                    truncated: false,
                }),
                Operation::Issue { .. } | Operation::Search { .. } => {
                    ConnectionReply::Data(self.data.clone())
                }
            };
            ConnectionAnswer {
                reply: Ok(reply),
                hidden: Vec::new(),
            }
        }
    }

    fn held(limits: Value, data: Value) -> SpaceConnections {
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(ALICE, limits).unwrap();
        SpaceConnections::new(Arc::new(Saved { data }), space)
    }

    /// What `service` answers a call of `kind`, or why the call is refused.
    fn answer(
        connections: &SpaceConnections,
        service: &str,
        kind: &str,
        payload: Value,
    ) -> Result<Value, String> {
        let call = ConnectionCall {
            connection: service.to_owned(),
            identity: ALICE.to_owned(),
            operation: check_direct(kind, payload).unwrap().operation,
            timeout: TIMEOUT,
            follows_redirects: true,
        };
        let cutoff = Arc::new(Cutoff::new(Instant::now() + TIMEOUT));
        match connections.call(call, cutoff).reply {
            Ok(ConnectionReply::Data(data)) => Ok(data),
            Ok(ConnectionReply::Http(answer)) => Ok(serde_json::from_slice(&answer.body).unwrap()),
            Err(failure) => Err(failure.message),
        }
    }

    #[test]
    fn a_blocked_connection_is_neither_listed_nor_called() {
        let connections = held(json!({"connections": {"only": ["github:*"]}}), json!({}));
        let listed = connections.available().unwrap();
        assert_eq!(
            listed.iter().map(limit_name).collect::<Vec<_>>(),
            ["github:alice"]
        );
        let read = json!({"method": "GET", "path": "myself"});
        assert!(answer(&connections, GITHUB, "request", read.clone()).is_ok());
        let refused = answer(&connections, JIRA, "request", read).unwrap_err();
        assert!(
            refused.contains("blocks the connection jira:alice"),
            "{refused}"
        );
    }

    #[test_case(json!({"only": ["octo/hello"]}), "repos/octo/hello/issues", true; "in_the_repository")]
    #[test_case(json!({"only": ["octo/hello"]}), "repos/octo/secret/issues", false; "in_another")]
    #[test_case(json!({"except": ["octo/secret"]}), "repos/octo/hello/issues", true; "in_none_that_is_blocked")]
    #[test_case(json!({"except": ["octo/secret"]}), "search/code", false; "in_any")]
    fn a_request_stays_in_the_repositories(limits: Value, path: &str, sent: bool) {
        let connections = held(json!({REPOSITORIES: limits}), json!({}));
        let request = json!({"method": "POST", "path": path});
        let answered = answer(&connections, GITHUB, "request", request);
        assert_eq!(answered.is_ok(), sent, "{answered:?}");
    }

    #[test_case(json!({}), true; "without_limits")]
    #[test_case(json!({REPOSITORIES: {"except": ["octo/secret"]}}), false; "within_repositories")]
    fn no_redirect_leads_out_of_the_repositories(limits: Value, follows: bool) {
        let connections = held(limits, json!({}));
        let request = json!({"method": "GET", "path": "repos/octo/moved"});
        let answered = answer(&connections, GITHUB, "request", request).unwrap();
        assert_eq!(answered[FOLLOWS_REDIRECTS], follows);
    }

    #[test_case("issue", json!({"key": "1", "repo": "4711"}); "issue")]
    #[test_case("search", json!({"query": "plan", "repo": "4711"}); "search")]
    fn a_repository_named_by_its_number_is_refused(kind: &str, payload: Value) {
        let data = json!({"key": "octo/secret#1"});
        let unlimited = held(json!({}), data.clone());
        answer(&unlimited, GITHUB, kind, payload.clone()).unwrap();
        let limits = json!({REPOSITORIES: {"except": ["octo/blocked"]}});
        let refused = answer(&held(limits, data), GITHUB, kind, payload).unwrap_err();
        assert!(refused.contains("does not say which one"), "{refused}");
    }

    #[test_case("issue", json!({"key": "octo/blocked#1", "repo": "octo/hello"}); "named_by_an_issue")]
    #[test_case("issue", json!({"key": "1", "repo": "octo/blocked"}); "that_holds_an_issue")]
    #[test_case("search", json!({"query": "plan", "repo": "octo/blocked"}); "to_search")]
    fn a_blocked_repository_is_never_asked(kind: &str, payload: Value) {
        let limits = json!({REPOSITORIES: {"except": ["octo/blocked"]}});
        let connections = held(limits, json!({ITEMS: []}));
        let refused = answer(&connections, GITHUB, kind, payload).unwrap_err();
        assert!(
            refused.contains("blocks the repository octo/blocked"),
            "{refused}"
        );
    }

    #[test]
    fn a_search_leaves_out_what_an_issue_is_refused_for() {
        let limits = json!({REPOSITORIES: {"except": ["SECRET"]}});
        let issue = |key: &str| json!({"key": key});
        let page = json!({"items": [issue("PLAN-1"), issue("SECRET-2")]});
        let found = answer(
            &held(limits.clone(), page),
            JIRA,
            "search",
            json!({"query": "plan"}),
        );
        assert_eq!(found.unwrap()[ITEMS], json!([issue("PLAN-1")]));

        let connections = held(limits, issue("SECRET-2"));
        let refused = answer(&connections, JIRA, "issue", issue("SECRET-2")).unwrap_err();
        assert!(
            refused.contains("blocks the repository SECRET"),
            "{refused}"
        );
        assert!(connections.space.refusal_in(&refused).is_some());
    }
}
