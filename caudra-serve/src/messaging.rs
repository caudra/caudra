mod work;

use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use caudra_agent::peers::hub::{MembershipChange, OwnerPost, Participant};
use caudra_storage::messages::{
    ActivityFilter, ActivityPage, MessageLog, MessageLogError, TopicEntry, Trace,
};
use futures_util::stream::{self, StreamExt};
use http::{StatusCode, header::CONNECTION};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    access::Scope,
    agents::space_refusal,
    auth::{Principal, unauthorized},
    lifetime::Lifetime,
    link::now_ms,
    mail_ingress::{BODY_LIMIT, MailError, MailIngress, service},
    routes::AppState,
};

const MESSAGING: &str = "/api/messaging";
const PARTICIPANTS: &str = "/api/messaging/participants";
const PAGE_SIZE: usize = 200;
const ACTIVITY: &str = "/api/messaging/activity";
const TRACE: &str = "/api/messaging/activity/{seq}";
const READ: &str = "/api/messaging/activity/{seq}/read";
const TOPICS: &str = "/api/messaging/topics";
const MEMBERSHIP: &str = "/api/messaging/membership";
const PREVIEW: &str = "/api/messaging/preview";
const SEND: &str = "/api/messaging/send";
const EVENTS: &str = "/api/messaging/events";
const CHECK_INTERVAL: Duration = Duration::from_secs(2);
const MAX_AGE: Duration = Duration::from_secs(300);
const RECONCILE_TICKS: u8 = 15;
pub(crate) const TOPIC_ARCHIVED: &str = "topic_archived";
const REVISION_CONFLICT: &str = "revision_conflict";
const NOT_FOUND: &str = "message_not_found";
const REFUSED: &str = "messaging_refused";
const STREAM_LIMIT: &str = "too_many_streams";

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(MESSAGING, get(snapshot))
        .route(PARTICIPANTS, get(participants))
        .route(ACTIVITY, get(activity))
        .route(TRACE, get(trace))
        .route(READ, post(read))
        .route(TOPICS, post(save_topic))
        .route(MEMBERSHIP, post(membership))
        .route(PREVIEW, post(preview))
        .route(SEND, post(send))
        .route(EVENTS, get(events))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .merge(work::routes())
}

fn history_error(error: MessageLogError) -> MailError {
    match error {
        MessageLogError::TopicArchived => MailError::new(StatusCode::CONFLICT, TOPIC_ARCHIVED),
        MessageLogError::TopicConflict => MailError::new(StatusCode::CONFLICT, REVISION_CONFLICT),
        MessageLogError::Invalid(reason) => MailError::bad(reason),
        MessageLogError::Space(error) => space_refusal(error),
        _ => MailError::internal(error),
    }
}

async fn history<T: Send + 'static>(
    mail: &MailIngress,
    action: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
) -> Result<T, MailError> {
    let state = mail.state.clone();
    tokio::task::spawn_blocking(move || action(&mut MessageLog::open_existing(&state)?))
        .await
        .map_err(MailError::internal)?
        .map_err(history_error)
}

#[derive(Deserialize)]
struct Cursor {
    #[serde(default)]
    after: String,
}

fn roster_page(mail: &MailIngress, after: &str) -> (Vec<Participant>, Option<String>) {
    let mut peers = mail.router.participants();
    peers.retain(|peer| peer.instance.as_str() > after);
    peers.sort_unstable_by(|a, b| a.instance.cmp(&b.instance));
    let more = peers.len() > PAGE_SIZE;
    peers.truncate(PAGE_SIZE);
    let next = peers
        .last()
        .filter(|_| more)
        .map(|peer| peer.instance.clone());
    (peers, next)
}

async fn participants(
    State(state): State<Arc<AppState>>,
    Query(cursor): Query<Cursor>,
) -> Result<Json<Value>, MailError> {
    let mail = service(&state)?;
    let (participants, next) = roster_page(&mail, &cursor.after);
    Ok(Json(json!({"participants":participants,"next":next})))
}

async fn snapshot(State(state): State<Arc<AppState>>) -> Result<Json<Value>, MailError> {
    let mail = service(&state)?;
    let mut machines =
        vec![json!({"node":mail.node.id, "machine":mail.node.label, "online":true, "mail":true})];
    if let Ok(links) = state.nodes.links() {
        let nodes = links.views().await.map_err(MailError::internal)?;
        machines.extend(nodes.into_iter().filter(|node| node.id != mail.node.id && node.revoked_at.is_none()).map(|node| json!({
            "node":node.id, "machine":node.label, "online":node.online, "mail":node.scopes.contains(&Scope::Mail)
        })));
    }
    let (topics, groups, activity, unread) = history(&mail, |log| {
        Ok((
            log.topics()?,
            log.groups()?,
            log.activity(&ActivityFilter::default())?,
            log.unread_count()?,
        ))
    })
    .await?;
    let (participants, next) = roster_page(&mail, "");
    Ok(Json(json!({
        "machines": machines,
        "participants": participants,
        "next":next,
        "topics":topics,
        "groups":groups,
        "activity":activity,
        "unread":unread,
        "paused":mail.router.paused()
    })))
}

async fn activity(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<ActivityFilter>,
) -> Result<Json<ActivityPage>, MailError> {
    let mail = service(&state)?;
    history(&mail, move |log| log.activity(&filter))
        .await
        .map(Json)
}

async fn trace(
    State(state): State<Arc<AppState>>,
    Path(seq): Path<i64>,
) -> Result<Json<Trace>, MailError> {
    let mail = service(&state)?;
    history(&mail, move |log| log.trace(seq))
        .await?
        .map(Json)
        .ok_or_else(|| MailError::new(StatusCode::NOT_FOUND, NOT_FOUND))
}

async fn read(
    State(state): State<Arc<AppState>>,
    Path(seq): Path<i64>,
) -> Result<StatusCode, MailError> {
    let mail = service(&state)?;
    history(&mail, move |log| log.mark_read(seq)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditTopic {
    name: String,
    description: String,
    archived: bool,
    revision: u64,
}

async fn save_topic(
    State(state): State<Arc<AppState>>,
    Json(edit): Json<EditTopic>,
) -> Result<Json<TopicEntry>, MailError> {
    let mail = service(&state)?;
    history(&mail, move |log| {
        log.save_topic(
            &edit.name,
            &edit.description,
            edit.archived,
            edit.revision,
            now_ms(),
        )
    })
    .await
    .map(Json)
}

fn refused(detail: String) -> MailError {
    MailError::new(StatusCode::CONFLICT, REFUSED).with_detail(detail)
}

async fn membership(
    State(state): State<Arc<AppState>>,
    Json(change): Json<MembershipChange>,
) -> Result<impl IntoResponse, MailError> {
    service(&state)?
        .router
        .change_membership(change)
        .await
        .map(Json)
        .map_err(refused)
}

async fn preview(
    State(state): State<Arc<AppState>>,
    Json(post): Json<OwnerPost>,
) -> Result<impl IntoResponse, MailError> {
    service(&state)?
        .router
        .preview_owner(&post)
        .await
        .map(Json)
        .map_err(refused)
}

async fn send(
    State(state): State<Arc<AppState>>,
    Json(post): Json<OwnerPost>,
) -> Result<impl IntoResponse, MailError> {
    service(&state)?
        .router
        .send_owner(post)
        .await
        .map(Json)
        .map_err(refused)
}

async fn events(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    Extension(holder): Extension<Principal>,
) -> Result<Response, MailError> {
    let mail = service(&state)?;
    let Some(closed) = state.auth.closer(&holder) else {
        return Ok(unauthorized());
    };
    let slot = Arc::clone(&mail.event_streams)
        .try_acquire_owned()
        .map_err(|_| MailError::new(StatusCode::TOO_MANY_REQUESTS, STREAM_LIMIT))?;
    let held = (slot, lifetime.hold_open(), mail);
    let changes = stream::unfold((held, None), |(held, previous)| async move {
        let mail = &held.2;
        for tick in 1..=RECONCILE_TICKS {
            tokio::time::sleep(CHECK_INTERVAL).await;
            let version = history(mail, |log| log.version()).await.ok()?;
            let current = (
                version,
                mail.router.paused(),
                serde_json::to_value(mail.router.participants()).ok()?,
            );
            if previous.as_ref() != Some(&current) || tick == RECONCILE_TICKS {
                let update = Event::default().event("messaging").data("changed");
                return Some((Ok::<_, Infallible>(update), (held, Some(current))));
            }
        }
        None
    })
    .take_until(closed.cancelled_owned())
    .take_until(tokio::time::sleep(MAX_AGE));
    let events = Sse::new(changes).keep_alive(KeepAlive::default());
    Ok(([(CONNECTION, "close")], events).into_response())
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{GENERAL, ItemKind, scoped};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{ACTIVITY, EVENTS, MESSAGING, PREVIEW, REVISION_CONFLICT, SEND, TOPICS};
    use crate::spaces::UNKNOWN_SPACE_KIND;
    use crate::test_server::{Reply, TestServer};

    const SPACE: &str = "Release";
    const TOPIC: &str = "ci.failures";
    const DESCRIPTION: &str = "Failed builds";
    const TEXT: &str = "Check the latest build";
    const KEY: &str = "release-1";

    fn post(server: &TestServer, path: &str, body: &Value) -> Reply {
        server.send(Method::POST, path, |request| {
            request.bearer_auth(server.device_token()).json(body)
        })
    }

    fn ok(reply: Reply) -> Value {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test_case(MESSAGING; "overview")]
    #[test_case(ACTIVITY; "history")]
    #[test_case(EVENTS; "events")]
    fn owner_reads_require_credentials(path: &str) {
        let server = TestServer::start();
        let unsigned = server.send(Method::GET, path, |request| request);
        assert_eq!(unsigned.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn creating_an_empty_topic_then_archiving_it_fences_stale_edits() {
        let server = TestServer::start();
        let mut edit =
            json!({"name":TOPIC, "description":DESCRIPTION, "revision":0, "archived":false});
        let saved = ok(post(&server, TOPICS, &edit));
        let snapshot = ok(server.send(Method::GET, MESSAGING, |request| {
            request.bearer_auth(server.device_token())
        }));
        assert_eq!(snapshot["topics"][0]["name"], TOPIC);
        edit["revision"] = saved["revision"].clone();
        edit["archived"] = true.into();
        assert_eq!(ok(post(&server, TOPICS, &edit))["archived"], true);
        let stale = post(&server, TOPICS, &edit);
        assert_eq!(stale.status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_str::<Value>(&stale.body).unwrap()["reason"],
            REVISION_CONFLICT
        );
    }

    #[test]
    fn a_new_topic_belongs_to_the_space_in_its_name_which_has_to_exist() {
        let server = TestServer::start();
        let database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let spaces = database.spaces();
        let save = |space| {
            let name = scoped(space, TOPIC);
            let edit =
                json!({"name":name, "description":DESCRIPTION, "revision":0, "archived":false});
            post(&server, TOPICS, &edit)
        };
        let homes = [GENERAL, spaces.made(SPACE)];

        for space in homes {
            ok(save(space));
        }
        let refused = save(SpaceId::generate());

        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
        assert_eq!(
            serde_json::from_str::<Value>(&refused.body).unwrap()["reason"],
            UNKNOWN_SPACE_KIND
        );
        let snapshot = ok(server.send(Method::GET, MESSAGING, |request| {
            request.bearer_auth(server.device_token())
        }));
        let tree = spaces.tree().unwrap();
        let topics = snapshot["topics"].as_array().unwrap().iter();
        let held_by: Vec<_> = topics
            .map(|topic| tree.home(ItemKind::Topic, topic["name"].as_str().unwrap()))
            .collect();
        assert_eq!(held_by, homes);
    }

    #[test]
    fn activity_narrows_to_the_space_whose_id_it_is_given() {
        let server = TestServer::start();
        let mut post_body = json!({"kind":"topic", "target":TOPIC, "key":KEY, "text":TEXT});
        let preview = ok(post(&server, PREVIEW, &post_body));
        post_body["confirmation"] = preview["confirmation"].clone();
        ok(post(&server, SEND, &post_body));
        let activity = |space: &str| {
            let path = format!("{ACTIVITY}?space={space}");
            server.send(Method::GET, &path, |request| {
                request.bearer_auth(server.device_token())
            })
        };

        let shown = [GENERAL, SpaceId::generate()].map(|space| {
            let page = ok(activity(&space.to_string()));
            page["items"].as_array().unwrap().len()
        });

        assert_eq!(shown, [1, 0]);
        assert_eq!(activity(SPACE).status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn preview_writes_nothing_and_a_repeated_send_records_one_owner_post() {
        let server = TestServer::start();
        let mut post_body = json!({"kind":"topic", "target":TOPIC, "key":KEY, "text":TEXT});
        let messages = || {
            ok(server.send(Method::GET, ACTIVITY, |request| {
                request.bearer_auth(server.device_token())
            }))
        };
        let preview = ok(post(&server, PREVIEW, &post_body));
        assert_eq!(messages()["items"], json!([]));
        post_body["confirmation"] = preview["confirmation"].clone();
        let sent = ok(post(&server, SEND, &post_body));
        let retry = ok(post(&server, SEND, &post_body));
        assert_eq!(retry["message_id"], sent["message_id"]);
        let page = messages();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert!(!page.to_string().contains(TEXT));
        let path = format!("{ACTIVITY}/{}", page["items"][0]["seq"]);
        let trace = ok(server.send(Method::GET, &path, |request| {
            request.bearer_auth(server.device_token())
        }));
        assert_eq!(trace["text"], TEXT);
    }
}
