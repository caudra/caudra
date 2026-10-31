use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_files::fs::confined::{self, Root};
use caudra_files::fs::watch::Watch;
use caudra_files::search::engine::{Event, Query as SearchQuery, Run};
use futures_util::StreamExt;
use http::StatusCode;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::{task, time};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{
    Message,
    protocol::{Role, WebSocketConfig},
};

use super::{Access, Admission, ApiError, STOPPING, admit, run};
use crate::acp_socket::{Handshake, TOO_MANY_SOCKETS, TicketReply, accept, send};
use crate::auth::Principal;
use crate::routes::AppState;

pub(super) const PROTOCOL: &str = "caudra.workbench";
const HANDSHAKE: Handshake = Handshake {
    protocol: PROTOCOL,
    no_protocol: "Ask for the caudra.workbench subprotocol",
    ticket_refused: "Request a fresh ticket for this worktree and stream",
};
const TICK: Duration = Duration::from_millis(50);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const REGISTER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_INPUT: usize = 16 * 1024;
const MAX_FRAME: usize = 1024 * 1024;
const MAX_WATCH_PATHS: usize = 1000;
const MAX_QUERY_BYTES: usize = 4096;
const WATCH_UNAVAILABLE: &str = "The filesystem watcher could not start";

type Socket = WebSocketStream<TokioIo<Upgraded>>;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StreamKind {
    Search,
    Watch,
}

impl StreamKind {
    fn scope(&self, id: &str) -> String {
        format!(
            "{id}/{}",
            match self {
                Self::Search => "search",
                Self::Watch => "watch",
            }
        )
    }
}

#[derive(Default, Deserialize)]
pub(super) struct WatchQuery {
    #[serde(default)]
    include_ignored: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Search {
        id: u64,
        query: String,
        #[serde(default)]
        regex: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        whole_word: bool,
        #[serde(default)]
        include: String,
        #[serde(default)]
        exclude: String,
        #[serde(default)]
        include_ignored: bool,
    },
    Cancel {
        id: u64,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Output {
    Ready,
    Hit {
        id: u64,
        path: String,
        line: u64,
        text: String,
        start: usize,
        end: usize,
    },
    Done {
        id: u64,
        truncated: bool,
        cancelled: bool,
    },
    Error {
        error: String,
    },
    Changes {
        sequence: u64,
        paths: Vec<String>,
        structural: bool,
        git: bool,
        resync: bool,
    },
}

struct Search {
    id: u64,
    run: Run,
    truncated: bool,
    admission: Admission,
}

pub(super) async fn ticket(
    State(state): State<Arc<AppState>>,
    Path((id, kind)): Path<(String, StreamKind)>,
    Extension(holder): Extension<Principal>,
) -> Result<Json<TicketReply>, ApiError> {
    run(Arc::clone(&state), id.clone(), Access::Read, |_, _| Ok(())).await?;
    let ticket = state
        .auth
        .mint_workbench_ticket(kind.scope(&id), holder, Instant::now())
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(TicketReply { ticket }))
}

pub(super) async fn connect(
    State(state): State<Arc<AppState>>,
    Path((id, kind)): Path<(String, StreamKind)>,
    Query(query): Query<WatchQuery>,
    mut request: Request,
) -> Response {
    let accepted = match accept(&mut request, &HANDSHAKE, |ticket| {
        state
            .auth
            .redeem_workbench_ticket(ticket, &kind.scope(&id), Instant::now())
    }) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let root = match run(Arc::clone(&state), id.clone(), Access::Read, |root, _| {
        Ok(root.path().to_owned())
    })
    .await
    {
        Ok(root) => root,
        Err(error) => return error.into_response(),
    };
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let closed = accepted.closed;
    task::spawn(async move {
        if let Ok(upgraded) = accepted.upgrading.await {
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_INPUT))
                .max_frame_size(Some(MAX_INPUT))
                .max_write_buffer_size(MAX_FRAME * 2);
            let mut socket = WebSocketStream::from_raw_socket(
                TokioIo::new(upgraded),
                Role::Server,
                Some(config),
            )
            .await;
            tokio::select! {
                _ = closed.cancelled() => (),
                _ = state.stop.cancelled() => (),
                _ = serve(&mut socket, &state, &id, kind, root, query) => (),
            }
        }
        drop(slot);
    });
    accepted.response
}

async fn emit(socket: &mut Socket, output: &Output) -> bool {
    let Ok(text) = serde_json::to_string(output) else {
        return false;
    };
    text.len() <= MAX_FRAME && send(socket, Message::Text(text.into()), SEND_TIMEOUT).await
}

async fn serve(
    socket: &mut Socket,
    state: &Arc<AppState>,
    id: &str,
    kind: StreamKind,
    root: PathBuf,
    query: WatchQuery,
) {
    match kind {
        StreamKind::Search => search(socket, state, id).await,
        StreamKind::Watch => watch(socket, state, root, query.include_ignored).await,
    }
}

async fn search(socket: &mut Socket, state: &Arc<AppState>, id: &str) {
    if !emit(socket, &Output::Ready).await {
        return;
    }
    let mut active: Option<Search> = None;
    let mut ticks = time::interval(TICK);
    let mut ping = time::interval(state.sockets.limits().ping_interval);
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            message = socket.next() => {
                heard = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        let result = match serde_json::from_str::<Input>(&text) {
                            Ok(Input::Cancel { id: cancelled }) => {
                                if active.as_ref().is_some_and(|search| search.id == cancelled) {
                                    active = None;
                                }
                                if !emit(socket, &Output::Done { id: cancelled, truncated: false, cancelled: true }).await { return; }
                                Ok(None)
                            }
                            Ok(input @ Input::Search { .. }) => {
                                if let Some(previous) = active.take() {
                                    let previous_id = previous.id;
                                    drop(previous);
                                    if !emit(socket, &Output::Done { id: previous_id, truncated: false, cancelled: true }).await { return; }
                                }
                                start(Arc::clone(state), id.to_owned(), input).await.map(Some)
                            }
                            Err(error) => Err(ApiError::bad(error)),
                        };
                        match result {
                            Ok(Some(search)) => active = Some(search),
                            Ok(None) => (),
                            Err(error) => if !emit(socket, &Output::Error { error: error.message }).await { return; },
                        }
                    }
                    Some(Ok(Message::Ping(bytes))) => { if !send(socket, Message::Pong(bytes), SEND_TIMEOUT).await { return; } }
                    Some(Ok(Message::Pong(_))) => (),
                    _ => return,
                }
            }
            _ = ticks.tick(), if active.is_some() => {
                let Some(search) = active.as_mut() else { continue; };
                for event in search.run.drain() {
                    let output = match event {
                        Event::Hit(hit) => {
                            let Some(path) = hit.path.local().and_then(|path| path.strip_prefix(search.admission.root.path()).ok()).and_then(|path| path.to_str()) else { continue; };
                            let path = path.replace('\\', "/");
                            if confined::validate(&path).is_err() { continue; }
                            Output::Hit { id: search.id, path, line: hit.line, text: hit.text, start: hit.range.0, end: hit.range.1 }
                        }
                        Event::Truncated => { search.truncated = true; continue; }
                        Event::Done => continue,
                    };
                    if !emit(socket, &output).await { return; }
                }
                if !search.run.is_running() {
                    let done = Output::Done { id: search.id, truncated: search.truncated, cancelled: false };
                    active = None;
                    if !emit(socket, &done).await { return; }
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() >= state.sockets.limits().idle_timeout || !send(socket, Message::Ping(Default::default()), SEND_TIMEOUT).await { return; }
            }
        }
    }
}

async fn start(state: Arc<AppState>, id: String, input: Input) -> Result<Search, ApiError> {
    let change = state
        .projects
        .changing()
        .start()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, STOPPING))?;
    task::spawn_blocking(move || {
        let Input::Search {
            id: request,
            query,
            regex,
            case_sensitive,
            whole_word,
            include,
            exclude,
            include_ignored,
        } = input
        else {
            return Err(ApiError::bad("A search request is required"));
        };
        if query.is_empty()
            || [query.len(), include.len(), exclude.len()]
                .into_iter()
                .any(|len| len > MAX_QUERY_BYTES)
        {
            return Err(ApiError::bad(
                "Provide a nonempty query and filters of at most 4096 bytes each",
            ));
        }
        let admission = admit(&state.projects, &id, Access::Read, change)?;
        let query = SearchQuery {
            text: query,
            include,
            regex,
            case_sensitive,
            whole_word,
            hidden: include_ignored,
        };
        let run = Run::start_confined(admission.root.path(), &query, &exclude, include_ignored)
            .map_err(ApiError::bad)?;
        Ok(Search {
            id: request,
            run,
            truncated: false,
            admission,
        })
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

async fn watch(socket: &mut Socket, state: &Arc<AppState>, root: PathBuf, include_ignored: bool) {
    let Some(mut watcher) = Watch::start_with_ignored(&root, include_ignored) else {
        emit(
            socket,
            &Output::Error {
                error: WATCH_UNAVAILABLE.to_owned(),
            },
        )
        .await;
        return;
    };
    let mut ticks = time::interval(TICK);
    let mut ping = time::interval(state.sockets.limits().ping_interval);
    let mut heard = Instant::now();
    let mut started = Instant::now();
    let mut ready = false;
    let mut sequence = 0;
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                if state.projects.removals().is_removing(&root) { return; }
                if !root.is_dir() { return; }
                if !ready {
                    if watcher.is_live() {
                        ready = true;
                        if !emit(socket, &Output::Ready).await { return; }
                    } else if started.elapsed() > REGISTER_TIMEOUT {
                        emit(socket, &Output::Error { error: WATCH_UNAVAILABLE.to_owned() }).await;
                        return;
                    }
                }
                let changes = watcher.drain();
                if changes.is_empty() { continue; }
                if changes.structural {
                    let Some(next) = Watch::start_with_ignored(&root, include_ignored) else { return; };
                    watcher = next;
                    ready = false;
                    started = Instant::now();
                }
                let root = root.clone();
                sequence += 1;
                let frame = task::spawn_blocking(move || {
                    let root = Root::new(&root).ok()?;
                    let resync = changes.structural || changes.files.len() > MAX_WATCH_PATHS;
                    let mut paths: Vec<_> = changes.files.into_iter().filter_map(|path| {
                        let path = path.strip_prefix(root.path()).ok()?.to_str()?.replace('\\', "/");
                        root.resolve(&path, include_ignored).ok()?;
                        Some(path)
                    }).take(MAX_WATCH_PATHS).collect();
                    paths.sort();
                    Some(Output::Changes { sequence, paths, structural: changes.structural, git: changes.git, resync })
                }).await;
                match frame {
                    Ok(Some(frame)) => if !emit(socket, &frame).await { return; },
                    _ => return,
                }
            }
            message = socket.next() => {
                heard = Instant::now();
                match message {
                    Some(Ok(Message::Pong(_))) => (),
                    Some(Ok(Message::Ping(bytes))) => { if !send(socket, Message::Pong(bytes), SEND_TIMEOUT).await { return; } }
                    _ => return,
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() >= state.sockets.limits().idle_timeout || !send(socket, Message::Ping(Default::default()), SEND_TIMEOUT).await { return; }
            }
        }
    }
}
