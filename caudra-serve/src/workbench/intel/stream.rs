use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_code_intel::{Event, RootHandle, Scope, ScopedReport};
use futures_util::StreamExt;
use http::StatusCode;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use workcell_code_intel::{Capabilities, OverlayOwner, PositionEncoding};

use super::protocol::{Diagnostics, Input, Output};
use super::{Intel, MAX_DOCUMENT_BYTES, MAX_FRAME, deadline, failure, root, validate_path};
use crate::acp_socket::send;
use crate::auth::Principal;
use crate::node::NodeState;
use crate::workbench::streams::Socket;
use crate::workbench::{Access, ApiError, run};

pub(in crate::workbench) const MAX_OPEN_DOCUMENTS: usize = 16;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const EVENT_CAPACITY: usize = 64;
const ID_BYTES: usize = 24;
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const DOCUMENT_LIMIT: &str = "The document exceeds the 4 MiB code intelligence limit";
const OVERLAY_LIMIT: &str = "This connection has reached its open document or text size limit";
const REVISION_MISMATCH: &str =
    "The document revision changed; resync before sending another change";
const NOT_OPEN: &str = "Open the document before changing it";
const INVALID_MESSAGE: &str = "Expected an open, change, close or resync message";
const FRAME_LIMIT: &str = "The code intelligence snapshot exceeds the output frame limit";

pub(super) struct Document {
    pub revision: u64,
    bytes: usize,
}

pub(super) struct Connection {
    pub owner: OverlayOwner,
    pub principal: Principal,
    pub worktree: String,
    pub root: RootHandle,
    pub closed: CancellationToken,
    pub documents: Mutex<HashMap<String, Document>>,
}

struct Session<'a> {
    intel: &'a Intel,
    connection: Arc<Connection>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.connection.closed.cancel();
        self.intel.connections().remove(&self.connection.owner.0);
        self.connection.root.close_owner(&self.connection.owner);
    }
}

pub(in crate::workbench) async fn serve(
    socket: &mut Socket,
    state: &Arc<NodeState>,
    id: &str,
    principal: Principal,
    closed: CancellationToken,
) {
    let root = match root(state, id, None).await {
        Ok(root) => root,
        Err(error) => {
            emit_error(socket, error).await;
            return;
        }
    };
    let mut bytes = [0; ID_BYTES];
    if let Err(error) = getrandom::fill(&mut bytes) {
        emit_error(
            socket,
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error),
        )
        .await;
        return;
    }
    let owner = OverlayOwner(URL_SAFE_NO_PAD.encode(bytes));
    let events = root.subscribe(Some(owner.clone()), PositionEncoding::Utf16, EVENT_CAPACITY);
    let connection = Arc::new(Connection {
        owner: owner.clone(),
        principal,
        worktree: id.to_owned(),
        root,
        closed: closed.child_token(),
        documents: Mutex::default(),
    });
    let session = Session {
        intel: &state.projects.intel,
        connection,
    };
    session
        .intel
        .connections()
        .insert(owner.0.clone(), Arc::clone(&session.connection));
    let connection = &session.connection;
    let ready = Output::Ready {
        connection: owner.0.clone(),
        epoch: owner.0,
        capabilities: Capabilities {
            highlights: false,
            call_hierarchy: false,
            ..Capabilities::ALL
        },
        status: connection.root.status(),
    };
    if !emit(socket, &ready).await {
        return;
    }
    let Some(mut seq) = snapshot(socket, connection).await else {
        return;
    };
    loop {
        tokio::select! {
            biased;
            event = events.recv_async() => {
                let Ok(event) = event else { return; };
                if event.seq <= seq { continue; }
                if matches!(event.event, Event::Resync) {
                    if !emit(socket, &Output::Resync).await { return; }
                    let Some(latest) = snapshot(socket, connection).await else { return; };
                    seq = latest;
                    continue;
                }
                seq = event.seq;
                let output = match event.event {
                    Event::Status(status) => Output::Status { seq, status },
                    Event::Diagnostics(report) => Output::Diagnostics { seq, report: diagnostics(connection, report).await },
                    Event::Cleared { scope, path } => Output::Cleared { seq, path, scope: scope.into() },
                    Event::Resync => continue,
                };
                if !emit(socket, &output).await { return; }
            }
            message = socket.next() => {
                let Some(Ok(message)) = message else { return; };
                let input = match message {
                    Message::Text(text) => serde_json::from_str::<Input>(&text),
                    Message::Ping(bytes) => {
                        if !send(socket, Message::Pong(bytes), SEND_TIMEOUT).await { return; }
                        continue;
                    }
                    Message::Close(_) => return,
                    Message::Pong(_) => continue,
                    _ => {
                        if !emit_error(socket, ApiError::bad(INVALID_MESSAGE)).await { return; }
                        continue;
                    }
                };
                let input = match input {
                    Ok(input) => input,
                    Err(_) => {
                        if !emit_error(socket, ApiError::bad(INVALID_MESSAGE)).await { return; }
                        continue;
                    }
                };
                if matches!(input, Input::Resync) {
                    let Some(latest) = snapshot(socket, connection).await else { return; };
                    seq = latest;
                    continue;
                }
                match apply(state, connection, input).await {
                    Ok(Some(ack)) => if !emit(socket, &ack).await { return; },
                    Ok(None) => (),
                    Err(error) => {
                        let fatal = error.status.is_server_error();
                        if !emit_error(socket, error).await || fatal { return; }
                    },
                }
            }
        }
    }
}

async fn diagnostics(connection: &Connection, report: ScopedReport) -> Diagnostics {
    let revision = match report.scope {
        Scope::Disk => None,
        Scope::Overlay(_) => connection
            .documents
            .lock()
            .await
            .get(&report.report.path)
            .map(|document| document.revision),
    };
    Diagnostics::new(report, revision)
}

async fn snapshot(socket: &mut Socket, connection: &Connection) -> Option<u64> {
    let state = match connection
        .root
        .diagnostics_state(Some(&connection.owner), PositionEncoding::Utf16, deadline())
        .await
    {
        Ok(state) => state,
        Err(error) => {
            emit_error(socket, failure(error)).await;
            return None;
        }
    };
    let mut reports = Vec::with_capacity(state.reports.len());
    for report in state.reports {
        reports.push(diagnostics(connection, report).await);
    }
    emit(
        socket,
        &Output::Snapshot {
            seq: state.seq,
            status: state.status,
            diagnostics: reports,
        },
    )
    .await
    .then_some(state.seq)
}

async fn apply(
    state: &Arc<NodeState>,
    connection: &Connection,
    input: Input,
) -> Result<Option<Output>, ApiError> {
    let (path, change) = match input {
        Input::Open {
            path,
            revision,
            text,
        } => (path, Some((None, revision, text))),
        Input::Change {
            path,
            base_revision,
            revision,
            text,
        } => (path, Some((Some(base_revision), revision, text))),
        Input::Close { path } => (path, None),
        Input::Resync => return Ok(None),
    };
    let checked = path.clone();
    validate_path(&checked)?;
    run(
        Arc::clone(state),
        connection.worktree.clone(),
        Access::Read,
        move |root, _| {
            root.resolve(&checked, false)?;
            Ok(())
        },
    )
    .await?;
    let mut documents = connection.documents.lock().await;
    let Some((base, revision, text)) = change else {
        connection
            .root
            .close(&connection.owner, &path, deadline())
            .await
            .map_err(failure)?;
        documents.remove(&path);
        return Ok(None);
    };
    if text.len() > MAX_DOCUMENT_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, DOCUMENT_LIMIT));
    }
    let previous = documents.get(&path);
    if let Some(base) = base {
        let previous = previous.ok_or_else(|| ApiError::new(StatusCode::CONFLICT, NOT_OPEN))?;
        if previous.revision != base {
            return Err(ApiError::new(StatusCode::CONFLICT, REVISION_MISMATCH));
        }
    }
    if previous.is_some_and(|document| revision <= document.revision) {
        return Err(ApiError::new(StatusCode::CONFLICT, REVISION_MISMATCH));
    }
    let total: usize = documents.values().map(|document| document.bytes).sum();
    if (previous.is_none() && documents.len() >= MAX_OPEN_DOCUMENTS)
        || total - previous.map_or(0, |document| document.bytes) + text.len() > MAX_TOTAL_BYTES
    {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, OVERLAY_LIMIT));
    }
    let bytes = text.len();
    let result = if base.is_some() {
        connection
            .root
            .change(&connection.owner, &path, text, revision, deadline())
            .await
    } else {
        connection
            .root
            .open(&connection.owner, &path, text, revision, deadline())
            .await
    };
    result.map_err(failure)?;
    documents.insert(path.clone(), Document { revision, bytes });
    Ok(Some(Output::Ack { path, revision }))
}

async fn emit_error(socket: &mut Socket, error: ApiError) -> bool {
    let code = match error.status {
        StatusCode::PAYLOAD_TOO_LARGE => "limitExceeded",
        StatusCode::FORBIDDEN => "invalidPath",
        StatusCode::CONFLICT => "revisionMismatch",
        StatusCode::BAD_REQUEST => "invalidMessage",
        _ => "unavailable",
    };
    emit(
        socket,
        &Output::Error {
            code,
            message: error.message,
        },
    )
    .await
}

async fn emit(socket: &mut Socket, output: &Output) -> bool {
    let Ok(text) = serde_json::to_string(output) else {
        return false;
    };
    if text.len() > MAX_FRAME {
        if let Ok(error) = serde_json::to_string(&Output::Error {
            code: "limitExceeded",
            message: FRAME_LIMIT.to_owned(),
        }) {
            send(socket, Message::Text(error.into()), SEND_TIMEOUT).await;
        }
        return false;
    }
    send(socket, Message::Text(text.into()), SEND_TIMEOUT).await
}
