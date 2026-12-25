use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_agent::peers::mail::{CommandAnswer, MailActor, MailCommand};
use caudra_agent::peers::parse_group;
use caudra_storage::id::SpaceId;
use caudra_storage::messages::{
    GroupChange, GroupPolicy, WorkAttempt, WorkDetail, WorkFilter, WorkGroup, WorkItem, WorkOwner,
    WorkState,
};
use caudra_storage::spaces::{GENERAL, scoped};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::mail_ingress::{BODY_LIMIT, MailError, MailIngress, service};
use crate::routes::AppState;

const GROUPS: &str = "/api/messaging/groups";
const GROUP: &str = "/api/messaging/groups/{name}";
const WORK: &str = "/api/messaging/work";
const ITEM: &str = "/api/messaging/work/{name}";
const ACTION: &str = "/api/messaging/work/{name}/{action}";
const PAGE: u32 = 50;
const STALE: &str = "work_changed";
const REFUSED: &str = "work_refused";

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(GROUPS, post(create))
        .route(GROUP, get(group).patch(edit).delete(remove))
        .route(WORK, get(list))
        .route(ITEM, get(detail))
        .route(ACTION, post(manage))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewGroup {
    space: Option<SpaceId>,
    name: String,
    patterns: Vec<String>,
    #[serde(default)]
    policy: GroupPolicy,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditGroup {
    expected: WorkGroup,
    change: GroupChange,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveGroup {
    expected: WorkGroup,
}

async fn run(mail: &MailIngress, command: MailCommand) -> Result<CommandAnswer, MailError> {
    let command = MailCommand::As {
        actor: MailActor::Owner,
        request: Box::new(command),
    };
    match mail.router.command(mail.node.clone(), command).await {
        CommandAnswer::Refused { reason } => {
            Err(MailError::new(StatusCode::CONFLICT, REFUSED).with_detail(reason))
        }
        answer => Ok(answer),
    }
}

fn stale() -> MailError {
    MailError::new(StatusCode::CONFLICT, STALE).with_detail(
        "This changed since you opened it. Review the current state and try again.".into(),
    )
}

/// The group `command` of `name` answers, under the name the page knows it
/// by.
async fn read_group(
    mail: &MailIngress,
    name: String,
    command: impl FnOnce(String) -> MailCommand,
) -> Result<Json<WorkGroup>, MailError> {
    let CommandAnswer::Group { mut group } = run(mail, command(name.clone())).await? else {
        return Err(MailError::unavailable());
    };
    group.name = name;
    Ok(Json(group))
}

async fn create(
    State(state): State<Arc<AppState>>,
    Json(new): Json<NewGroup>,
) -> Result<Json<WorkGroup>, MailError> {
    let mail = service(&state)?;
    let name = parse_group(&new.name).map_err(|why| MailError::bad(REFUSED).with_detail(why))?;
    let name = scoped(new.space.unwrap_or(GENERAL), &name);
    read_group(&mail, name, |name| MailCommand::CreateGroup {
        name,
        patterns: new.patterns,
        policy: new.policy,
    })
    .await
}

async fn group(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Json<WorkGroup>, MailError> {
    let mail = service(&state)?;
    read_group(&mail, name, |name| MailCommand::Group { name }).await
}

async fn edit(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(EditGroup {
        mut expected,
        change,
    }): Json<EditGroup>,
) -> Result<Json<WorkGroup>, MailError> {
    let mail = service(&state)?;
    let Json(current) = read_group(&mail, name.clone(), |name| MailCommand::Group { name }).await?;
    // Throughput doesn't invalidate a policy edit. Deletion also removes history,
    // so that confirmation covers counts too.
    expected.counts = current.counts.clone();
    if expected != current {
        return Err(stale());
    }
    read_group(&mail, name, |name| MailCommand::ChangeGroup {
        name,
        change,
    })
    .await
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(input): Json<RemoveGroup>,
) -> Result<StatusCode, MailError> {
    let mail = service(&state)?;
    let Json(current) = read_group(&mail, name.clone(), |name| MailCommand::Group { name }).await?;
    if current != input.expected {
        return Err(stale());
    }
    let CommandAnswer::Deleted = run(&mail, MailCommand::DeleteGroup { name }).await? else {
        return Err(MailError::unavailable());
    };
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkQuery {
    group: Option<String>,
    status: Option<WorkState>,
    before: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Page {
    items: Vec<Summary>,
    next: Option<String>,
}

#[derive(Serialize)]
struct Summary {
    name: String,
    group: String,
    state: WorkState,
    attempts: u32,
    max_attempts: u32,
    available_ms: u64,
    owner: Option<WorkOwner>,
    lease_until_ms: Option<u64>,
    changed: u64,
    created_ms: u64,
    seq: i64,
    topic: String,
}

impl TryFrom<WorkItem> for Summary {
    type Error = MailError;

    fn try_from(item: WorkItem) -> Result<Self, MailError> {
        // WorkDetail also finds internal commission requests. Only topic
        // publications belong in the consumer queue.
        let topic = item
            .message
            .message
            .audience
            .topic()
            .ok_or_else(MailError::not_found)?;
        Ok(Self {
            name: item.name,
            group: item.group,
            state: item.state,
            attempts: item.attempts,
            max_attempts: item.max_attempts,
            available_ms: item.available_ms,
            owner: item.owner,
            lease_until_ms: item.lease_until_ms,
            changed: item.changed,
            created_ms: item.created_ms,
            seq: item.message.seq,
            topic: topic.into(),
        })
    }
}

async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<WorkQuery>,
) -> Result<Json<Page>, MailError> {
    let mail = service(&state)?;
    let limit = query.limit.unwrap_or(PAGE).clamp(1, PAGE);
    let command = MailCommand::Work {
        filter: WorkFilter {
            group: query.group,
            states: query.status.into_iter().collect(),
            ..WorkFilter::default()
        },
        before: query.before,
        limit: limit + 1,
    };
    let CommandAnswer::Work { mut items } = run(&mail, command).await? else {
        return Err(MailError::unavailable());
    };
    let limit = limit as usize;
    let next = (items.len() > limit).then(|| items[limit - 1].name.clone());
    items.truncate(limit);
    let items = items
        .into_iter()
        .map(Summary::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(Page { items, next }))
}

#[derive(Serialize)]
struct Detail {
    item: Summary,
    reason: Option<String>,
    result: Option<String>,
    attempts: Vec<WorkAttempt>,
}

async fn inspect(mail: &MailIngress, work: String) -> Result<Detail, MailError> {
    let CommandAnswer::WorkDetail { detail } = run(mail, MailCommand::WorkDetail { work }).await?
    else {
        return Err(MailError::unavailable());
    };
    let WorkDetail { mut item, attempts } = detail;
    Ok(Detail {
        reason: item.reason.take(),
        result: item.result.take(),
        item: item.try_into()?,
        attempts,
    })
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Path(work): Path<String>,
) -> Result<Json<Detail>, MailError> {
    let mail = service(&state)?;
    inspect(&mail, work).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Pause,
    Retry,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    changed: u64,
}

async fn manage(
    State(state): State<Arc<AppState>>,
    Path((work, action)): Path<(String, Action)>,
    Json(confirm): Json<Confirm>,
) -> Result<Json<Summary>, MailError> {
    let mail = service(&state)?;
    if inspect(&mail, work.clone()).await?.item.changed != confirm.changed {
        return Err(stale());
    }
    let command = match action {
        Action::Pause => MailCommand::HoldWork { work },
        Action::Retry => MailCommand::RetryWork { work },
        Action::Cancel => MailCommand::CancelWork { work },
    };
    let CommandAnswer::WorkItem { item } = run(&mail, command).await? else {
        return Err(MailError::unavailable());
    };
    Ok(Json(item.try_into()?))
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace, scoped};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{GROUPS, STALE, WORK};
    use crate::link::now_ms;
    use crate::mail_ingress::PUBLISH_PATH;
    use crate::mail_tokens::{CreatedToken, TOKENS_PATH};
    use crate::test_server::{Reply, TestServer};
    use crate::workbench::page::encoded;

    const GROUP: &str = "ci-workers";
    const PATTERN: &str = "ci.*";
    const TOPIC: &str = "ci.failed";
    const BODY: &str = "private-payload";
    const SPACE: &str = "Release";
    const TESTER: &str = "tester";

    fn response(reply: Reply, expected: StatusCode) -> Value {
        assert_eq!(reply.status, expected, "{}", reply.body);
        if expected == StatusCode::NO_CONTENT {
            return Value::Null;
        }
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test]
    fn only_a_signed_in_device_can_manage_groups() {
        let server = TestServer::start();
        let body = json!({"name":GROUP, "patterns":[PATTERN]});
        let reply = server.send(Method::POST, GROUPS, |request| request.json(&body));
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    fn new_space(server: &TestServer) -> SpaceId {
        let space = NewSpace {
            name: SPACE.into(),
            parent: ALL_SPACES,
            limits: Default::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        database.spaces().create(space, TESTER).unwrap().id
    }

    #[test_case(false; "in_general")]
    #[test_case(true; "in_another_space")]
    fn group_changes_validate_names_and_recheck_the_confirmation(elsewhere: bool) {
        let server = TestServer::start();
        let space = elsewhere.then(|| new_space(&server));
        let device = server.device_token();
        let send = |method, path: &str, body: Value| {
            server.send(method, path, |request| {
                request.bearer_auth(&device).json(&body)
            })
        };
        let create = |name| {
            send(
                Method::POST,
                GROUPS,
                json!({"space":space, "name":name, "patterns":[PATTERN]}),
            )
        };
        assert_eq!(create("not valid").status, StatusCode::BAD_REQUEST);
        let before = response(create(GROUP), StatusCode::OK);
        let name = scoped(space.unwrap_or(GENERAL), GROUP);
        assert_eq!(before["name"], name);
        let path = format!("{GROUPS}/{}", encoded(&name));
        let edit = json!({"expected":before,"change":{"paused": true, "concurrency": 2}});
        let after = response(send(Method::PATCH, &path, edit.clone()), StatusCode::OK);
        assert_eq!(after["paused"], true);
        assert_eq!(after["policy"]["concurrency"], 2);
        assert_eq!(after["patterns"], before["patterns"]);
        let refused = response(send(Method::PATCH, &path, edit), StatusCode::CONFLICT);
        assert_eq!(refused["reason"], STALE);
        response(
            send(Method::DELETE, &path, json!({"expected":after})),
            StatusCode::NO_CONTENT,
        );
    }

    #[test]
    fn work_pages_hide_message_bodies_and_actions_require_a_fresh_stamp() {
        let server = TestServer::start();
        let device = server.device_token();
        let post = |path: &str, body: Value| {
            server.send(Method::POST, path, |request| {
                request.bearer_auth(&device).json(&body)
            })
        };
        let get = |path: &str| {
            response(
                server.send(Method::GET, path, |request| request.bearer_auth(&device)),
                StatusCode::OK,
            )
        };
        response(
            post(GROUPS, json!({"name":GROUP, "patterns":[PATTERN]})),
            StatusCode::OK,
        );
        let token = post(
            TOKENS_PATH,
            json!({"label":"build-bot", "scopes":{"topics":[PATTERN]}}),
        );
        let token: CreatedToken = serde_json::from_str(&token.body).unwrap();
        for id in ["first", "second"] {
            let reply = server.send(Method::POST, PUBLISH_PATH, |request| {
                request.bearer_auth(token.secret.expose()).json(&json!({
                    "text":BODY, "request_id":id, "timestamp_ms":now_ms(), "topic":TOPIC
                }))
            });
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        }
        let query = format!("{WORK}?group={GROUP}&limit=1&status=pending");
        let page = get(&query);
        assert!(!page.to_string().contains(BODY));
        let name = page["next"].as_str().unwrap();
        assert_eq!(page["items"][0]["name"], name);
        let older = get(&format!("{query}&before={name}"));
        assert_ne!(older["items"][0]["name"], name);
        assert!(older["next"].is_null());

        let path = format!("{WORK}/{name}");
        let detail = get(&path);
        assert_eq!(detail["item"], page["items"][0]);
        assert_eq!(detail["attempts"], json!([]));
        let act = |action, item: &Value| {
            post(
                &format!("{path}/{action}"),
                json!({"changed":item["changed"]}),
            )
        };
        let paused = response(act("pause", &detail["item"]), StatusCode::OK);
        assert_eq!(paused["state"], "paused");
        let refused = response(act("cancel", &detail["item"]), StatusCode::CONFLICT);
        assert_eq!(refused["reason"], STALE);
        let cancelled = response(act("cancel", &paused), StatusCode::OK);
        assert_eq!(cancelled["state"], "cancelled");
        let retried = response(act("retry", &cancelled), StatusCode::OK);
        assert_eq!(retried["state"], "pending");
    }
}
