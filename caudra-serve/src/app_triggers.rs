//! Apps' triggers under `caudra serve`: the scheduler that records and runs the
//! occurrences of every active app's triggers, the route webhook deliveries arrive on, and the
//! sessions a handler commissions.
//!
//! The scheduler passes over the apps when the next schedule falls due, when a delivery was
//! received or a space changed, and at least every [`POLL_INTERVAL`], so an app published or
//! rolled back in any process takes effect by its next pass. A pass records what fell due,
//! leases waiting occurrences, and runs each handler as the trigger, with the grants its publish
//! approved, recording what fell due again between handlers. A deny or an ask of the user's global
//! permission rules refuses the handler, since no one is there to answer, and the ledger says
//! which rule. While the space of an app is paused, its occurrences settle as skipped. A pass also
//! tells the inbox when the budgets that are spent changed, and offers the mail queued for agents
//! again once a space changed or a UTC day began. One app or
//! trigger that fails is logged and the others go on. Stopping the server
//! cancels the run in progress; an occurrence it leased and never started is leased again by the
//! next server.
//!
//! `POST /apps/webhooks/{app}/{trigger}` takes a delivery without a device credential: the
//! trigger's secret signs it. Before the body is read, a delivery must carry the headers of a
//! signing scheme, fit its route's rate, and find one of [`MAX_DELIVERIES`] slots free. A
//! delivery turned away for any reason of the webhook answers the same 404, so the route tells no
//! one which apps and triggers exist; one that verified and could not be recorded answers 503.
//!
//! A commissioned session opens on this server's own ACP host as a page's would, in the space the
//! app belongs to and the canonical form of a directory under one of the roots the app declares,
//! titled for the app and the trigger, in Ask mode whatever the default mode, with the handler's
//! prompt as its first user message. When that space may not work in the directory, the handler
//! learns only that no session opened, and the server's log says why. The handler gets the
//! session's id once the prompt went in. When the session's first
//! turn ends, the app's `on_commission_finished` runs with how it ended and the text of its last
//! reply; a commission whose end this server did not see, because it stopped or lost the
//! session's connection, is recorded as cancelled when the next server starts. A session that
//! opened and never took its prompt is deleted. At most
//! [`MAX_WORKING_COMMISSIONS`] commissioned sessions work at once: one counts while its first
//! turn runs, and stops counting once that turn ends or waits on an answer. One whose connection
//! was lost counts until the server sees its turn stop.
//!
//! A handler's message goes to the hub as mail from the app, which the receiving session's
//! inbound policy holds or lets in, as it does mail from a script.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
#[cfg(test)]
use std::pin::pin;
use std::process;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::to_bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path as RoutePath, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use caudra_agent::apps::health::{Dependencies, DependencyStamp};
use caudra_agent::apps::host::AgentAppHost;
use caudra_agent::apps::{home_host, refused, shared, trigger_policy};
use caudra_agent::cancel::CancelToken;
use caudra_agent::code::apps::trigger_refusal;
use caudra_agent::spaces::{check_folder_an_agent_picks, of_session};
use caudra_apps::health::preflight;
use caudra_apps::host::StopHandle;
use caudra_apps::meta::AppMeta;
use caudra_apps::notify::{PUSH_OFF, QUEUED as NOTICE_QUEUED};
use caudra_apps::sessions::framed_prompt;
use caudra_apps::triggers::SPACE_PAUSED;
use caudra_apps::webhook::{Delivery, MAX_BODY_BYTES, has_envelope};
use caudra_apps::{
    AppHost, Apps, CommissionFailure, CommissionOutcome, CommissionRequest, ConnectionAnswer,
    ConnectionCall, DecisionCall, EmbeddingCall, EndpointFailure, FailureKind, Fired, HostFailure,
    HttpAnswer, McpAnswer, McpCall, McpFailure, MessageRequest, ModelCall, NotifyRequest,
    OutboundRequest, Received, Reply, Revision, Secret, ToolSpec, TriggerPolicy, Unreceived,
};
use caudra_config::load_global_permissions;
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::StateDir;
use caudra_storage::apps::AppBinding;
use caudra_storage::chains::day_of;
use caudra_storage::id::SessionId;
use caudra_storage::spaces::ItemKind;
use caudra_terminal_host::status::PaneState;
use futures_lite::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use http::header::RETRY_AFTER;
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task;
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{AcpInput, AcpOutput, SOCKET_LIMITS};
use crate::events::StatusFeed;
use crate::mail_ingress::MailIngress;
use crate::push::{AppNotice, AppNotices, NoticeTitle, NoticesBusy};
use crate::routes::AppState;

pub(crate) const WEBHOOK_PATH: &str = "/apps/webhooks/{app}/{trigger}";
/// The longest a publish or a rollback waits for the scheduler to see it.
const POLL_INTERVAL: Duration = Duration::from_secs(15);
/// How many occurrences one pass leases; a full batch starts the next pass at once.
const CLAIM_BATCH: usize = 4;
/// How long a settled schedule occurrence stays in the ledger. Longer than the budget's window,
/// so every run the budget counts is still there.
const OCCURRENCE_RETENTION: Duration = Duration::from_secs(7 * 24 * 3_600);
/// The most commissioned sessions whose first turn runs at once, across every app.
pub(crate) const MAX_WORKING_COMMISSIONS: usize = 4;
/// How long a commission waits for the host to open its session and take the prompt, at most.
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
/// How long deleting a session that never took its prompt may take.
const DELETE_TIMEOUT: Duration = Duration::from_secs(5);
/// The most webhook deliveries verified and recorded at once.
pub(crate) const MAX_DELIVERIES: usize = 8;
/// How many deliveries one route takes in [`ROUTE_WINDOW`], whatever they come to.
pub(crate) const ROUTE_DELIVERIES: u32 = 120;
const ROUTE_WINDOW: Duration = Duration::from_secs(60);
/// The routes whose rate is tracked at once; past it, the windows start over.
const MAX_ROUTES: usize = 1_024;
const RETRY_AFTER_SECONDS: u64 = 60;
const HOLDER_PREFIX: &str = "serve:";
const CONTROLLER_PREFIX: &str = "app:";
const TITLE_SEPARATOR: &str = " · ";
const ACP_PROTOCOL_VERSION: u64 = 1;
const PIPE_CAPACITY: usize = 64 * 1024;
const LINE_END: u8 = b'\n';
const INITIALIZE: &str = "initialize";
const SESSION_NEW: &str = "session/new";
const SET_CONFIG_OPTION: &str = "session/set_config_option";
const SESSION_RENAME: &str = "_caudra/session/rename";
const SESSION_PROMPT: &str = "session/prompt";
const SESSION_DELETE: &str = "session/delete";
const SESSION_UPDATE: &str = "session/update";
const UPDATE_KIND: &str = "sessionUpdate";
const MESSAGE_CHUNK: &str = "agent_message_chunk";
const TOOL_CALL: &str = "tool_call";
const CONTENT: &str = "content";
const CONTENT_TYPE: &str = "type";
const TEXT: &str = "text";
const STOP_REASON: &str = "stopReason";
const END_TURN: &str = "end_turn";
const CANCELLED: &str = "cancelled";
const PERMISSIONS_OPTION: &str = "permissions";
const ASK_MODE: &str = "ask";
const INITIALIZE_ID: u64 = 1;
const NEW_ID: u64 = 2;
const MODE_ID: u64 = 3;
const RENAME_ID: u64 = 4;
const PROMPT_ID: u64 = 5;
const DELETE_ID: u64 = 6;
pub(crate) const NO_WEBHOOK: &str = "no such webhook";
pub(crate) const HOOK_LIMITED: &str =
    "the trigger started its most runs in the last hour; deliver again later";
pub(crate) const ROUTE_LIMITED: &str = "too many deliveries to this webhook; deliver again later";
pub(crate) const HOOKS_BUSY: &str = "too many deliveries at once; deliver again later";
pub(crate) const NO_CWD: &str = "cwd is not an existing directory";
pub(crate) const OUTSIDE_ROOTS: &str =
    "cwd resolves outside every directory meta.uses.sessions.cwd names";
pub(crate) const COMMISSIONS_BUSY: &str =
    "sessions apps opened are still on their first turn; at most";
pub(crate) const NOT_OPENED: &str = "the session did not open";
pub(crate) const NOT_PROMPTED: &str = "the session opened, and the prompt did not go in";
pub(crate) const NOT_RECORDED: &str =
    "the session opened, and its commission was not recorded, so it got no prompt";
pub(crate) const HOST_GONE: &str = "the server's session host stopped answering";
pub(crate) const OPEN_TIMED_OUT: &str = "the session host did not answer in time";
pub(crate) const STOPPED: &str = "the server is stopping";
pub(crate) const UNKNOWN_OPENING: &str =
    "the session may have opened, or taken its prompt, before the commission gave up";
pub(crate) const NO_MAIL: &str = "this server routes no mail, so it delivers no messages";
pub(crate) const MESSAGE_REFUSED: &str = "the hub did not take the message";
pub(crate) const UNKNOWN_DELIVERY: &str =
    "the message may have reached the hub before the call gave up";
const FAILED: &str = "the delivery verified and was not recorded";
pub(crate) const NOTICES_BUSY: &str = "too many notifications wait to go out; push again later";

/// The commissioned sessions on their first turn, which a [`Working`] counts.
type WorkingCount = Arc<watch::Sender<usize>>;

/// Opens the sessions trigger handlers commission, through `connect`, which serves one more ACP
/// client of this server's host, named by the controller it gets, and answers whether it did.
pub(crate) struct Commissioner {
    connect: Box<dyn Fn(AcpInput, AcpOutput, String) -> bool + Send + Sync>,
    runtime: Handle,
    working: WorkingCount,
    status: StatusFeed,
    /// Told once the end of a commissioned session's first turn was recorded to run.
    ended: Arc<Notify>,
}

/// One commissioned session still on its first turn.
struct Working(WorkingCount);

impl Working {
    fn take(working: &WorkingCount) -> Option<Self> {
        working
            .send_if_modified(|count| {
                let free = *count < MAX_WORKING_COMMISSIONS;
                *count += usize::from(free);
                free
            })
            .then(|| Self(Arc::clone(working)))
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

/// How far a commission got with the host, which says what giving up on it means.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    /// Nothing that opens a session was sent.
    Unsent,
    /// `session/new` was sent and not answered: a session may have opened.
    Opening,
    /// The session opened, and its prompt was not sent.
    Opened(String),
    /// The prompt is on its way: the session may have taken it.
    Prompting(String),
}

/// Why opening a session stopped short.
enum Stopped {
    /// The host refused a request.
    Refused(HostFailure),
    /// The host's connection closed.
    Gone,
    TimedOut,
    Cancelled,
}

impl Commissioner {
    pub(crate) fn new(
        connect: impl Fn(AcpInput, AcpOutput, String) -> bool + Send + Sync + 'static,
        runtime: Handle,
        status: StatusFeed,
    ) -> Self {
        Self {
            connect: Box::new(connect),
            runtime,
            working: Arc::default(),
            status,
            ended: Arc::default(),
        }
    }

    /// Opens the session `request` asks for on behalf of `app`'s `trigger`, in the app's own
    /// `space`, and answers its id once the prompt went in, recorded in `apps` so the end of its
    /// first turn runs the app's `on_commission_finished`. Gives up once the request's time is up
    /// or `cancel` fires; one given up on after `session/new` was sent fails as an unknown
    /// outcome. Blocks; never call it on the runtime.
    fn commission(
        &self,
        app: &str,
        trigger: &str,
        space: &SpaceContext,
        request: CommissionRequest,
        cancel: &CancelToken,
        apps: &Arc<Apps>,
    ) -> Result<String, CommissionFailure> {
        let cwd = admitted_cwd(&request.cwd, &request.roots)?;
        let closed = || {
            check_folder_an_agent_picks(space, &cwd).err().map(|error| {
                tracing::info!(%app, %trigger, cwd = %cwd.display(), %error, "the space of an app refused the session it commissioned");
                HostFailure::new(FailureKind::Refused, NOT_OPENED)
            })
        };
        if let Some(failure) = closed() {
            return Err(failure.into());
        }
        let slot = Working::take(&self.working).ok_or_else(|| {
            HostFailure::new(
                FailureKind::Unavailable,
                format!("{COMMISSIONS_BUSY} {MAX_WORKING_COMMISSIONS} work at once"),
            )
        })?;
        if cancel.is_cancelled() {
            return Err(HostFailure::new(FailureKind::Unavailable, STOPPED).into());
        }
        let (input, to_host) = piper::pipe(PIPE_CAPACITY);
        let (from_host, output) = piper::pipe(PIPE_CAPACITY);
        if !(self.connect)(
            Box::new(BufReader::new(input)),
            Box::new(output),
            format!("{CONTROLLER_PREFIX}{app}"),
        ) {
            return Err(HostFailure::new(FailureKind::Unavailable, HOST_GONE).into());
        }
        let mut client = Client {
            to_host,
            from_host: BufReader::new(from_host),
        };
        let title = format!("{app}{TITLE_SEPARATOR}{trigger}");
        let mut stage = Stage::Unsent;
        let deadline = OPEN_TIMEOUT.min(request.timeout);
        let prompt = framed_prompt(&request.prompt, &request.attach);
        let mut new = json!({
            "cwd": cwd,
            "mcpServers": [],
            "_meta": { "caudra": { "space": space.held().space() } },
        });
        if let Some(model) = &request.model {
            new["_meta"]["caudra"]["model"] = json!(model);
        }
        let record = |session: &str| {
            apps.commissioned(app, trigger, session)
                .map_err(|error| error.to_string())
        };
        let opened = self.runtime.block_on(async {
            let opening = client.open(new, &title, &prompt, record, &mut stage);
            tokio::select! {
                opened = tokio::time::timeout(deadline, opening) => {
                    opened.unwrap_or(Err(Stopped::TimedOut))
                }
                () = cancel.cancelled() => Err(Stopped::Cancelled),
            }
        });
        let (cwd, model) = (cwd.display(), &request.model);
        let stopped = match opened {
            Ok(session) => {
                tracing::info!(%app, %trigger, %session, %cwd, ?model, "an app commissioned a session");
                self.watch_first_turn(
                    client,
                    app.to_owned(),
                    session.clone(),
                    slot,
                    space.clone(),
                    Arc::clone(apps),
                );
                return Ok(session);
            }
            Err(stopped) => stopped,
        };
        let failure = match (stopped, &stage) {
            (Stopped::Refused(failure), Stage::Opening) => closed().unwrap_or(failure),
            (Stopped::Refused(failure), _) => failure,
            (_, Stage::Opening | Stage::Prompting(_)) => {
                HostFailure::new(FailureKind::UnknownOutcome, UNKNOWN_OPENING)
            }
            (Stopped::Cancelled, _) => HostFailure::new(FailureKind::Unavailable, STOPPED),
            (Stopped::TimedOut, _) => HostFailure::new(FailureKind::Unavailable, OPEN_TIMED_OUT),
            (Stopped::Gone, _) => HostFailure::new(FailureKind::Unavailable, HOST_GONE),
        };
        let session = match stage {
            Stage::Unsent | Stage::Opening => None,
            Stage::Opened(session) => (!self.delete(&mut client, &session)).then_some(session),
            Stage::Prompting(session) => Some(session),
        };
        tracing::info!(%app, %trigger, ?session, %cwd, ?model, kind = ?failure.kind, reason = %failure.message, "a commissioned session did not open");
        Err(CommissionFailure { failure, session })
    }

    /// Deletes `session`, which opened and never took its prompt, and answers whether the host
    /// did in time.
    fn delete(&self, client: &mut Client, session: &str) -> bool {
        let deleting = client.call(DELETE_ID, SESSION_DELETE, json!({ "sessionId": session }));
        let deleted = self
            .runtime
            .block_on(async { tokio::time::timeout(DELETE_TIMEOUT, deleting).await });
        let deleted = matches!(deleted, Ok(Ok(Ok(_))));
        if !deleted {
            tracing::warn!(%session, "could not delete a commissioned session that never took its prompt");
        }
        deleted
    }

    /// Holds `slot` while the session's first turn runs: until its prompt is answered or the
    /// host asks the session's clients something. Once the prompt is answered, records in `apps`
    /// how the turn ended, as skipped while the space of `app` is paused, with its last reply if
    /// `app` and the session, which started in `space`, are in one space by then. Once the
    /// connection is lost, holds `slot` until the status feed sees the session do anything but
    /// work, and records nothing: the commission stays open until the next server starts.
    fn watch_first_turn(
        &self,
        mut client: Client,
        app: String,
        session: String,
        slot: Working,
        space: SpaceContext,
        apps: Arc<Apps>,
    ) {
        let session_id = session.parse::<SessionId>().ok();
        let status = self.status.clone();
        let ended = Arc::clone(&self.ended);
        self.runtime.spawn(async move {
            let mut slot = Some(slot);
            let mut reply = Reply::default();
            loop {
                match client.frame().await {
                    Frame::Answer { id, answer } if id == PROMPT_ID => {
                        drop(slot);
                        let outcome = turn_outcome(&answer);
                        let recorded = task::spawn_blocking(move || {
                            let home = home_now(&space, &app, session_id);
                            let paused = home.as_ref().and_then(|(home, _)| space_pause(home));
                            let reply = home.is_some_and(|(_, together)| together).then_some(&reply);
                            apps.commission_finished(&session, outcome, reply, paused, now_ms())
                                .inspect_err(|error| tracing::warn!(%session, %error, "could not record the end of a commissioned session's first turn"))
                        })
                        .await;
                        if matches!(recorded, Ok(Ok(true))) {
                            ended.notify_one();
                        }
                        return;
                    }
                    Frame::Asked => drop(slot.take()),
                    Frame::Update(update) => heard(&mut reply, &update),
                    Frame::Answer { .. } | Frame::Notice => {}
                    Frame::Gone => break,
                }
            }
            if let (Some(slot), Some(session)) = (slot, session_id) {
                until_not_working(&status, session).await;
                drop(slot);
            }
        });
    }
}

/// The space `app` belongs to by now, and whether `session`, which it commissioned from `space`,
/// works there as well. The user may have moved either of them.
fn home_now(
    space: &SpaceContext,
    app: &str,
    session: Option<SessionId>,
) -> Option<(Arc<SpaceView>, bool)> {
    let state = space.state_dir()?;
    let home = SpaceContext::enter_home(state, ItemKind::App, app).ok()?;
    let home = home.held();
    let works_in = of_session(state, session?, Some(space.held().space())).ok()?;
    let together = works_in == Some(home.space());
    Some((home, together))
}

/// How a turn ended, by the host's answer to its prompt.
fn turn_outcome(answer: &Result<Value, String>) -> CommissionOutcome {
    match answer.as_ref().map(|result| result[STOP_REASON].as_str()) {
        Ok(Some(END_TURN)) => CommissionOutcome::Completed,
        Ok(Some(CANCELLED)) => CommissionOutcome::Cancelled,
        Ok(_) | Err(_) => CommissionOutcome::Failed,
    }
}

/// Adds a chunk of the agent's text to `reply`, or starts a new reply once the agent calls a
/// tool, so `reply` ends as the text after the turn's last tool call.
fn heard(reply: &mut Reply, update: &Value) {
    match update[UPDATE_KIND].as_str() {
        Some(MESSAGE_CHUNK) if update[CONTENT][CONTENT_TYPE] == TEXT => {
            reply.push(update[CONTENT][TEXT].as_str().unwrap_or_default());
        }
        Some(TOOL_CALL) => reply.clear(),
        _ => {}
    }
}

/// Waits until the status feed holds `session` doing anything but work, or nothing of it.
async fn until_not_working(status: &StatusFeed, session: SessionId) {
    let mut changes = status.session_changes();
    while status
        .activity(session)
        .is_some_and(|activity| activity.state == PaneState::Working)
    {
        if changes.changed().await.is_err() {
            return;
        }
    }
}

/// The canonical form of `cwd` when it is an existing directory under the canonical form of one
/// of `roots`, so a link inside a root cannot lead a session outside it.
fn admitted_cwd(cwd: &str, roots: &[String]) -> Result<PathBuf, HostFailure> {
    let canonical = fs::canonicalize(cwd)
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| HostFailure::new(FailureKind::NotFound, format!("{NO_CWD}: {cwd}")))?;
    roots
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| canonical.starts_with(root))
        .then_some(canonical)
        .ok_or_else(|| HostFailure::new(FailureKind::Refused, format!("{OUTSIDE_ROOTS}: {cwd}")))
}

/// One frame from the host.
enum Frame {
    /// A request of the host's, which waits on a client's answer.
    Asked,
    /// The host's answer to request `id`: its result, or its refusal.
    Answer {
        id: u64,
        answer: Result<Value, String>,
    },
    /// A `session/update` notification's update.
    Update(Value),
    Notice,
    Gone,
}

/// This server's side of one ACP connection to its own host.
struct Client {
    to_host: piper::Writer,
    from_host: BufReader<piper::Reader>,
}

impl Client {
    /// Opens the session `new` asks for, switches it to Ask, names it, has `record` keep its
    /// commission, and sends the prompt without waiting for its turn, telling `stage` how far it
    /// got. A session `record` refused never gets its prompt.
    async fn open(
        &mut self,
        new: Value,
        title: &str,
        prompt: &str,
        record: impl FnOnce(&str) -> Result<(), String>,
        stage: &mut Stage,
    ) -> Result<String, Stopped> {
        let initialize =
            json!({ "protocolVersion": ACP_PROTOCOL_VERSION, "clientCapabilities": {} });
        self.call(INITIALIZE_ID, INITIALIZE, initialize)
            .await?
            .map_err(|refusal| {
                Stopped::Refused(HostFailure::new(
                    FailureKind::Unavailable,
                    format!("{HOST_GONE}: {refusal}"),
                ))
            })?;
        *stage = Stage::Opening;
        let opened = self
            .call(NEW_ID, SESSION_NEW, new)
            .await?
            .map_err(|refusal| {
                Stopped::Refused(HostFailure::new(
                    FailureKind::InvalidArgument,
                    format!("{NOT_OPENED}: {refusal}"),
                ))
            })?;
        let session = opened["sessionId"]
            .as_str()
            .ok_or(Stopped::Refused(HostFailure::new(
                FailureKind::Unavailable,
                NOT_OPENED,
            )))?
            .to_owned();
        *stage = Stage::Opened(session.clone());
        let not_prompted = |refusal: String| {
            Stopped::Refused(HostFailure::new(
                FailureKind::Refused,
                format!("{NOT_PROMPTED}: {refusal}"),
            ))
        };
        let ask =
            json!({ "sessionId": session, "configId": PERMISSIONS_OPTION, "value": ASK_MODE });
        self.call(MODE_ID, SET_CONFIG_OPTION, ask)
            .await?
            .map_err(not_prompted)?;
        let rename = json!({ "sessionId": session, "title": title });
        self.call(RENAME_ID, SESSION_RENAME, rename)
            .await?
            .map_err(not_prompted)?;
        record(&session).map_err(|error| {
            Stopped::Refused(HostFailure::new(
                FailureKind::Unavailable,
                format!("{NOT_RECORDED}: {error}"),
            ))
        })?;
        let prompt = json!({
            "sessionId": session,
            "prompt": [{ "type": "text", "text": prompt }],
        });
        *stage = Stage::Prompting(session.clone());
        self.send(PROMPT_ID, SESSION_PROMPT, prompt).await?;
        Ok(session)
    }

    async fn send(&mut self, id: u64, method: &str, params: Value) -> Result<(), Stopped> {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.to_host
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(|_| Stopped::Gone)
    }

    /// Sends request `id` and answers its result, or the host's refusal of it.
    async fn call(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, String>, Stopped> {
        self.send(id, method, params).await?;
        loop {
            match self.frame().await {
                Frame::Answer {
                    id: answered,
                    answer,
                } if answered == id => return Ok(answer),
                Frame::Gone => return Err(Stopped::Gone),
                Frame::Answer { .. } | Frame::Asked | Frame::Update(_) | Frame::Notice => {}
            }
        }
    }

    /// The next frame from the host; one that does not parse is a notice.
    async fn frame(&mut self) -> Frame {
        let longest =
            u64::try_from(SOCKET_LIMITS.max_frame_bytes).map_or(u64::MAX, |bytes| bytes + 1);
        let mut line = Vec::new();
        let read = (&mut self.from_host)
            .take(longest)
            .read_until(LINE_END, &mut line)
            .await;
        if !read.is_ok_and(|read| read > 0) || line.last() != Some(&LINE_END) {
            return Frame::Gone;
        }
        let Ok(mut frame) = serde_json::from_slice::<Value>(&line) else {
            return Frame::Notice;
        };
        let asks = !frame["id"].is_null();
        match (frame.get("method").is_some(), frame["id"].as_u64()) {
            (true, _) if asks => Frame::Asked,
            (true, _) if frame["method"] == SESSION_UPDATE => {
                Frame::Update(frame["params"]["update"].take())
            }
            (true, _) => Frame::Notice,
            (false, Some(id)) => Frame::Answer {
                id,
                answer: match frame["error"].take() {
                    Value::Null => Ok(frame["result"].take()),
                    error => Err(refusal(&error)),
                },
            },
            (false, None) => Frame::Notice,
        }
    }
}

/// What the host's refusal says: its message, and the detail it carries.
fn refusal(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or_default();
    match &error["data"] {
        Value::String(detail) => format!("{message}: {detail}"),
        Value::Null => message.to_owned(),
        detail => format!("{message}: {detail}"),
    }
}

/// A trigger handler's host: the web UI's, which opens and messages sessions besides.
struct TriggerHost<'a> {
    host: AgentAppHost,
    apps: &'a Arc<Apps>,
    commissioner: &'a Commissioner,
    mail: Option<&'a MailIngress>,
    notices: Option<&'a AppNotices>,
    cancel: CancelToken,
    app: &'a str,
    trigger: &'a str,
}

impl AppHost for TriggerHost<'_> {
    fn now_ms(&self) -> u64 {
        self.host.now_ms()
    }

    fn secret(&self, name: &str) -> Result<Secret, HostFailure> {
        self.host.secret(name)
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        self.host.send(request)
    }

    fn connection(&self, call: ConnectionCall) -> ConnectionAnswer {
        self.host.connection(call)
    }

    fn commission(&self, request: CommissionRequest) -> Result<String, CommissionFailure> {
        let space = self.host.space();
        space.check_running().map_err(refused)?;
        self.commissioner.commission(
            self.app,
            self.trigger,
            space,
            request,
            &self.cancel,
            self.apps,
        )
    }

    fn message(&self, request: MessageRequest) -> Result<String, HostFailure> {
        self.host.space().check_running().map_err(refused)?;
        let mail = self
            .mail
            .ok_or_else(|| HostFailure::new(FailureKind::Unavailable, NO_MAIL))?;
        if self.cancel.is_cancelled() {
            return Err(HostFailure::new(FailureKind::Unavailable, STOPPED));
        }
        let admitting =
            mail.admit_from_app(self.app, &request.target, &request.session, &request.text);
        let admitted = self.commissioner.runtime.block_on(async {
            tokio::select! {
                admitted = tokio::time::timeout(request.timeout, admitting) => admitted.ok(),
                () = self.cancel.cancelled() => None,
            }
        });
        let (app, trigger, target) = (self.app, self.trigger, &request.target);
        match admitted {
            Some(Ok(status)) => {
                tracing::info!(%app, %trigger, %target, %status, "an app's handler messaged a session");
                Ok(status)
            }
            Some(Err(reason)) => {
                tracing::info!(%app, %trigger, %target, %reason, "the hub refused an app's message");
                Err(HostFailure::new(
                    FailureKind::Refused,
                    format!("{MESSAGE_REFUSED}: {reason}"),
                ))
            }
            None => Err(HostFailure::new(
                FailureKind::UnknownOutcome,
                UNKNOWN_DELIVERY,
            )),
        }
    }

    fn notify(&self, request: NotifyRequest) -> Result<String, HostFailure> {
        self.host.space().check_running().map_err(refused)?;
        let Some(notices) = self.notices else {
            return Ok(PUSH_OFF.to_owned());
        };
        let notice = AppNotice {
            app: self.app.to_owned(),
            title: NoticeTitle::Handler(request.title),
            text: request.text,
        };
        notices
            .send(notice)
            .map_err(|NoticesBusy| HostFailure::new(FailureKind::Unavailable, NOTICES_BUSY))?;
        let (app, trigger) = (self.app, self.trigger);
        tracing::info!(%app, %trigger, "an app's handler pushed a notification");
        Ok(NOTICE_QUEUED.to_owned())
    }

    /// Logged under the trigger that fired, `on_commission_finished` included.
    fn decide(&self, mut call: DecisionCall) -> Result<Value, EndpointFailure> {
        call.origin.runner = self.trigger.to_owned();
        call.origin.handler = true;
        self.host.decide(call)
    }

    fn structured(&self, call: ModelCall) -> Result<Value, HostFailure> {
        self.host.structured(call)
    }

    fn embed(&self, call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        self.host.embed(call)
    }

    fn mcp(&self, call: McpCall) -> Result<McpAnswer, McpFailure> {
        self.host.mcp(call)
    }

    fn watch(&self, stop: StopHandle) {
        self.host.watch(stop);
    }
}

/// What one pass leaves the next to do.
#[derive(Default)]
pub(crate) struct Pass {
    /// When the next schedule falls due, unix milliseconds.
    pub next: Option<u64>,
    /// The pass leased a full batch, so more may be waiting.
    pub full: bool,
}

/// Why a delivery was turned away before its body was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unadmitted {
    /// It carries no signing scheme's headers, so it is an unknown webhook.
    Unsigned,
    RouteLimited,
    /// Every delivery slot is taken.
    Busy,
}

impl IntoResponse for Unadmitted {
    fn into_response(self) -> Response {
        match self {
            Self::Unsigned => unknown_hook(),
            Self::RouteLimited => come_back(StatusCode::TOO_MANY_REQUESTS, ROUTE_LIMITED),
            Self::Busy => come_back(StatusCode::SERVICE_UNAVAILABLE, HOOKS_BUSY),
        }
    }
}

/// How many deliveries one route took in its current window.
struct RouteWindow {
    since: Instant,
    deliveries: u32,
}

/// The scheduler of the apps of one state directory, and the gate its webhooks pass.
pub(crate) struct Triggers {
    state_dir: StateDir,
    commissioner: Commissioner,
    mail: Option<Arc<MailIngress>>,
    /// None when the server pushes nothing.
    notices: Option<AppNotices>,
    holder: String,
    /// When this server started, unix milliseconds: a schedule missed before it was missed
    /// while no server ran.
    started_at: u64,
    woken: Notify,
    deliveries: Arc<Semaphore>,
    routes: Mutex<HashMap<String, RouteWindow>>,
    /// What apps depended on at the last pass, which held-back occurrences wait to move.
    stamp: Mutex<Option<DependencyStamp>>,
    /// The revision of the spaces and the UTC day that queued mail was last offered at.
    offered: Mutex<Option<(u64, u64)>>,
    /// How many passes ended, which a test waits on for a run to settle.
    #[cfg(test)]
    passes: watch::Sender<u64>,
}

impl Triggers {
    pub(crate) fn new(
        state_dir: StateDir,
        commissioner: Commissioner,
        mail: Option<Arc<MailIngress>>,
        notices: Option<AppNotices>,
    ) -> Self {
        Self {
            state_dir,
            commissioner,
            mail,
            notices,
            holder: format!("{HOLDER_PREFIX}{}", process::id()),
            started_at: now_ms(),
            woken: Notify::new(),
            deliveries: Arc::new(Semaphore::new(MAX_DELIVERIES)),
            routes: Mutex::default(),
            stamp: Mutex::default(),
            offered: Mutex::default(),
            #[cfg(test)]
            passes: watch::Sender::new(0),
        }
    }

    /// Records the commissions an earlier server left open as cancelled, then passes over the
    /// apps until `stop`, which cancels the pass running then and waits for it.
    pub(crate) async fn run(self: Arc<Self>, stop: CancellationToken) {
        let triggers = Arc::clone(&self);
        if let Err(error) = task::spawn_blocking(move || triggers.abandon_commissions()).await {
            tracing::error!(%error, "recording the commissions an earlier server left open did not finish");
        }
        loop {
            let (cancel_on_stop, cancel) = CancelToken::new();
            let triggers = Arc::clone(&self);
            let mut passing = task::spawn_blocking(move || triggers.pass(now_ms(), &cancel));
            let passed = tokio::select! {
                passed = &mut passing => passed,
                () = stop.cancelled() => {
                    drop(cancel_on_stop);
                    passing.await.ok();
                    return;
                }
            };
            #[cfg(test)]
            self.passes.send_modify(|passes| *passes += 1);
            let wait = match passed {
                Ok(Pass { full: true, .. }) => Duration::ZERO,
                Ok(Pass { next, .. }) => next.map_or(POLL_INTERVAL, |due| {
                    Duration::from_millis(due.saturating_sub(now_ms())).min(POLL_INTERVAL)
                }),
                Err(error) => {
                    tracing::error!(%error, "an apps trigger pass did not finish");
                    POLL_INTERVAL
                }
            };
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
                () = self.woken.notified() => {}
                () = self.commissioner.ended.notified() => {}
            }
        }
    }

    /// Starts the next pass now, because something that waited may go on.
    pub(crate) fn wake(&self) {
        self.woken.notify_one();
    }

    /// Whether [`Self::wake`] was called since the last pass or the last time this was asked.
    #[cfg(test)]
    pub(crate) fn was_woken(&self) -> bool {
        pin!(self.woken.notified()).enable()
    }

    /// Records every commission no server saw end as cancelled. Blocks.
    fn abandon_commissions(&self) {
        let abandoned = shared(&self.state_dir)
            .map_err(|error| error.to_string())
            .and_then(|apps| {
                apps.abandon_commissions(now_ms())
                    .map_err(|error| error.to_string())
            });
        match abandoned {
            Ok(0) => {}
            Ok(abandoned) => {
                tracing::info!(%abandoned, "recorded the commissions an earlier server left open as cancelled");
            }
            Err(error) => {
                tracing::error!(%error, "could not record the commissions an earlier server left open");
            }
        }
    }

    /// Records what fell due at `now_ms` and runs a batch of what waits, recording what fell due
    /// again after each handler, on a clock that moves on from `now_ms`. Blocks.
    pub(crate) fn pass(&self, now_ms: u64, cancel: &CancelToken) -> Pass {
        if let Some(mail) = &self.mail {
            if let Err(error) = mail.budgets.tell() {
                tracing::warn!(%error, "could not read the spent budgets for the inbox");
            }
            if let Err(error) = self.offer_on_change(mail, now_ms) {
                tracing::warn!(%error, "could not offer the mail agents wait for again");
            }
        }
        let apps = match shared(&self.state_dir) {
            Ok(apps) => apps,
            Err(error) => {
                tracing::error!(%error, "the apps did not open for their triggers");
                return Pass::default();
            }
        };
        let policy = trigger_policy();
        let began = Instant::now();
        let clock = || now_ms.saturating_add(millis(began.elapsed()));
        let mut next = self.record_due(&apps, clock(), &policy);
        if let Err(error) =
            apps.prune_occurrences(clock().saturating_sub(millis(OCCURRENCE_RETENTION)))
        {
            tracing::warn!(%error, "could not prune the apps' settled occurrences");
        }
        self.release_on_change(&apps, clock());
        let dependencies = Dependencies::read(&self.state_dir);
        let claim = match apps.claim(&self.holder, clock(), &policy, CLAIM_BATCH) {
            Ok(claim) => claim,
            Err(error) => {
                tracing::error!(%error, "could not lease the apps' occurrences");
                return Pass { next, full: false };
            }
        };
        for occurrence in &claim.occurrences {
            if cancel.is_cancelled() {
                break;
            }
            let (app, trigger, key) = (&occurrence.app, &occurrence.trigger, &occurrence.key);
            let host = match home_host(&self.state_dir, app, cancel.clone()) {
                Ok(host) => TriggerHost {
                    host,
                    apps: &apps,
                    commissioner: &self.commissioner,
                    mail: self.mail.as_deref(),
                    notices: self.notices.as_ref(),
                    cancel: cancel.clone(),
                    app,
                    trigger,
                },
                Err(error) => {
                    tracing::warn!(%app, %trigger, occurrence = %key, %error, "the space of an app did not open for its trigger");
                    continue;
                }
            };
            let denied = |spec: &ToolSpec, event: &Value| {
                trigger_refusal(load_global_permissions(), &occurrence.app, spec, event)
            };
            let ready = |meta: &AppMeta, revision: &Revision, bindings: &[AppBinding]| {
                let context = dependencies.context(clock(), apps.stalled_after());
                preflight(meta, revision, bindings, &context)
            };
            let fired = match space_pause(&host.host.space().held()) {
                Some(paused) => apps.skip(occurrence, &self.holder, paused),
                None => apps.fire(occurrence, &self.holder, &policy, &host, &denied, &ready),
            };
            match fired {
                Ok(Fired::Ran(invocation)) => {
                    tracing::info!(%app, %trigger, occurrence = %key, run = %invocation.run, "an app's trigger ran");
                }
                Ok(Fired::Settled { status, reason }) => {
                    tracing::info!(%app, %trigger, occurrence = %key, status = status.as_str(), %reason, "an app's trigger occurrence settled without a run");
                }
                Ok(Fired::Failed(reason)) => {
                    tracing::warn!(%app, %trigger, occurrence = %key, %reason, "an app's trigger occurrence failed before its run started");
                }
                Ok(Fired::NeedsSetup(detail)) => {
                    tracing::info!(%app, %trigger, occurrence = %key, %detail, "refused an app's trigger occurrence: the app needs setup");
                }
                Ok(Fired::Waiting(detail)) => {
                    tracing::info!(%app, %trigger, occurrence = %key, %detail, "an app's trigger occurrence waits: the app needs setup");
                }
                Ok(Fired::LeaseLost) => {
                    tracing::warn!(%app, %trigger, occurrence = %key, "another server leased an app's trigger occurrence first; nothing ran");
                }
                Err(error) => {
                    tracing::warn!(%app, %trigger, occurrence = %key, %error, "an app's trigger did not run");
                }
            }
            next = self.record_due(&apps, clock(), &policy);
        }
        Pass {
            next,
            full: claim.full,
        }
    }

    /// Makes the occurrences this server holds back for a dependency leasable again at `now_ms`
    /// when what apps depend on moved since the last pass.
    fn release_on_change(&self, apps: &Apps, now_ms: u64) {
        let stamp = DependencyStamp::read(&self.state_dir);
        let moved = self
            .stamp
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(stamp.clone())
            .is_some_and(|before| before != stamp);
        if !moved {
            return;
        }
        match apps.release_held_back(&self.holder, now_ms) {
            Ok(0) => {}
            Ok(released) => {
                tracing::info!(%released, "what apps depend on changed: retrying the occurrences that waited on it");
            }
            Err(error) => {
                tracing::warn!(%error, "could not release the apps' occurrences that wait on a dependency");
            }
        }
    }

    /// Offers the mail queued for every agent again at the first pass and once the spaces or the
    /// UTC day moved, since the pause or the budget that held it may be over. Any other pass
    /// offers what [`MailRouter::offer_again`] does.
    fn offer_on_change(&self, mail: &MailIngress, now_ms: u64) -> Result<(), String> {
        let spaces = (mail.budgets.spaces())
            .and_then(SpaceContext::current)
            .map_err(|error| error.to_string())?;
        let now = Some((spaces.tree().revision(), day_of(now_ms)));
        let mut offered = self.offered.lock().unwrap_or_else(PoisonError::into_inner);
        let drains = if *offered == now {
            mail.router.offer_again()?
        } else {
            mail.router.offer_waiting()?
        };
        if let Some(drains) = drains {
            self.commissioner.runtime.spawn(drains);
        }
        *offered = now;
        Ok(())
    }

    /// Records the schedules due at `now_ms`, logging each app or trigger that could not be.
    fn record_due(&self, apps: &Apps, now_ms: u64, policy: &TriggerPolicy) -> Option<u64> {
        let due = match apps.record_due(now_ms, self.started_at, policy) {
            Ok(due) => due,
            Err(error) => {
                tracing::error!(%error, "could not record the apps' due schedules");
                return None;
            }
        };
        for failure in &due.failures {
            tracing::error!(app = %failure.app, trigger = ?failure.trigger, error = %failure.error, "could not record an app's due schedule");
        }
        due.next
    }

    /// Takes a delivery to the route `app`/`trigger` that carries `headers`, at `now`, into one
    /// of the delivery slots, before its body is read: refused as an unknown webhook without the
    /// headers of a signing scheme, and asked to come back past the route's rate or when no slot
    /// is free.
    fn admit(
        &self,
        app: &str,
        trigger: &str,
        headers: &[(String, String)],
        now: Instant,
    ) -> Result<OwnedSemaphorePermit, Unadmitted> {
        if !has_envelope(headers) {
            tracing::debug!(%app, %trigger, "turned away an unsigned webhook delivery");
            return Err(Unadmitted::Unsigned);
        }
        if !self.within_rate(&format!("{app}/{trigger}"), now) {
            tracing::debug!(%app, %trigger, "turned away a webhook delivery past its route's rate");
            return Err(Unadmitted::RouteLimited);
        }
        Arc::clone(&self.deliveries)
            .try_acquire_owned()
            .map_err(|_| Unadmitted::Busy)
    }

    /// Counts a delivery to `route` at `now`, and answers whether its window had room.
    fn within_rate(&self, route: &str, now: Instant) -> bool {
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        let fresh = |window: &RouteWindow| now.duration_since(window.since) < ROUTE_WINDOW;
        if routes.len() >= MAX_ROUTES && !routes.contains_key(route) {
            routes.retain(|_, window| fresh(window));
            if routes.len() >= MAX_ROUTES {
                routes.clear();
            }
        }
        let window = routes.entry(route.to_owned()).or_insert(RouteWindow {
            since: now,
            deliveries: 0,
        });
        if !fresh(window) {
            *window = RouteWindow {
                since: now,
                deliveries: 0,
            };
        }
        window.deliveries += 1;
        window.deliveries <= ROUTE_DELIVERIES
    }

    /// Verifies a delivery to `app`'s webhook trigger `trigger` and records it, as skipped while
    /// the space of the app is paused, or answers `None` when the apps did not open. Blocks.
    fn receive(
        &self,
        app: &str,
        trigger: &str,
        delivery: &Delivery<'_>,
    ) -> Option<Result<Received, Unreceived>> {
        let apps = shared(&self.state_dir)
            .inspect_err(|error| tracing::error!(%app, %trigger, %error, "the apps did not open for a webhook"))
            .ok()?;
        let host = home_host(&self.state_dir, app, CancelToken::none())
            .inspect_err(|error| tracing::error!(%app, %trigger, %error, "the space of an app did not open for its webhook"))
            .ok()?;
        let policy = trigger_policy();
        let paused = space_pause(&host.space().held());
        Some(apps.receive_webhook(app, trigger, delivery, &policy, &host, paused))
    }
}

/// Why no trigger of an app runs now, while the `space` the app belongs to is paused.
fn space_pause(space: &SpaceView) -> Option<&'static str> {
    space.check_running().is_err().then_some(SPACE_PAUSED)
}

/// The route webhook deliveries arrive on, which no device credential opens.
pub(crate) fn webhook_routes() -> Router<Arc<AppState>> {
    Router::new().route(WEBHOOK_PATH, post(webhook))
}

/// `POST /apps/webhooks/{app}/{trigger}`: 202 once the delivery is recorded to run, or was before,
/// or recorded as skipped while the trigger or the app's space is paused;
/// 429 past the route's rate or the trigger's runs; 503 when no slot is free, or a delivery that
/// verified could not be recorded; 413 past [`MAX_BODY_BYTES`]; 404 for anything else.
async fn webhook(
    State(state): State<Arc<AppState>>,
    route: Result<RoutePath<(String, String)>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(RoutePath((app, trigger))) = route else {
        return unknown_hook();
    };
    let triggers = &state.triggers;
    let received_at = now_ms();
    let (parts, body) = request.into_parts();
    let headers = header_pairs(&parts.headers);
    let slot = match triggers.admit(&app, &trigger, &headers, Instant::now()) {
        Ok(slot) => slot,
        Err(refused) => return refused.into_response(),
    };
    let Ok(body) = to_bytes(body, MAX_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let (method, path) = (
        parts.method.as_str().to_owned(),
        parts.uri.path().to_owned(),
    );
    let receiving = Arc::clone(triggers);
    let (app_name, trigger_name) = (app.clone(), trigger.clone());
    let received = task::spawn_blocking(move || {
        let _slot = slot;
        let delivery = Delivery {
            method: &method,
            path: &path,
            headers: &headers,
            body: &body,
            received_at,
        };
        receiving.receive(&app_name, &trigger_name, &delivery)
    })
    .await;
    match received {
        Ok(Some(Ok(Received::Accepted(key)))) => {
            tracing::info!(%app, %trigger, occurrence = %key, "an app's webhook was delivered");
            triggers.wake();
            (StatusCode::ACCEPTED, Json(json!({ "occurrence": key }))).into_response()
        }
        Ok(Some(Ok(Received::Duplicate(key)))) => (
            StatusCode::ACCEPTED,
            Json(json!({ "occurrence": key, "duplicate": true })),
        )
            .into_response(),
        Ok(Some(Ok(Received::Paused(key)))) => {
            tracing::info!(%app, %trigger, occurrence = %key, "an app's webhook was skipped: its trigger or its space is paused");
            (
                StatusCode::ACCEPTED,
                Json(json!({ "occurrence": key, "paused": true })),
            )
                .into_response()
        }
        Ok(Some(Ok(Received::Limited))) => {
            tracing::info!(%app, %trigger, "an app's webhook was past its trigger's runs this hour");
            come_back(StatusCode::TOO_MANY_REQUESTS, HOOK_LIMITED)
        }
        Ok(Some(Err(Unreceived::Failed(error)))) => {
            tracing::error!(%app, %trigger, %error, "a verified webhook delivery was not recorded");
            (StatusCode::SERVICE_UNAVAILABLE, FAILED).into_response()
        }
        Ok(Some(Err(refused))) => {
            tracing::debug!(%app, %trigger, reason = %refused, "turned an app's webhook delivery away");
            unknown_hook()
        }
        Ok(None) => (StatusCode::SERVICE_UNAVAILABLE, FAILED).into_response(),
        Err(error) => {
            tracing::error!(%app, %trigger, %error, "an app's webhook delivery did not finish");
            (StatusCode::SERVICE_UNAVAILABLE, FAILED).into_response()
        }
    }
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

fn unknown_hook() -> Response {
    (StatusCode::NOT_FOUND, NO_WEBHOOK).into_response()
}

/// `status` with `reason`, asking the sender to deliver again a minute later.
fn come_back(status: StatusCode, reason: &'static str) -> Response {
    let mut response = (status, reason).into_response();
    response
        .headers_mut()
        .insert(RETRY_AFTER, RETRY_AFTER_SECONDS.into());
    response
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, millis)
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::mem;
    #[cfg(unix)]
    use std::os::unix::fs::symlink as link_dir;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir as link_dir;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use axum::Router;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use caudra_agent::apps::mcp::{DISCOVERY_TIMEOUT, install, stub_pool};
    use caudra_agent::apps::{home_host, shared};
    use caudra_agent::cancel::CancelToken;
    use caudra_agent::code::apps::TRIGGER_ASKED;
    use caudra_agent::engine::run_in_process;
    use caudra_agent::peers::{PeerDescriptor, PeerHost, STATUS_HELD, STATUS_QUEUED};
    use caudra_agent::projects;
    use caudra_agent::{AgentMode, StoredSession};
    use caudra_apps::bindings::{Holder, mcp_binding, session_binding};
    use caudra_apps::meta::McpRole;
    use caudra_apps::sessions::framed_prompt;
    use caudra_apps::testing::TEST_MESSAGE_STATUS;
    use caudra_apps::webhook::{
        Delivery, HUB_SIGNATURE_HEADER, REPLAY_WINDOW_MS, SIGNATURE_HEADER, TIMESTAMP_HEADER,
        caudra_signature, hub_signature,
    };
    use caudra_apps::{
        AppHost, Apps, Bundle, CommissionFailure, CommissionOutcome, CommissionRequest,
        FailureKind, HostFailure, MessageRequest, NotifyRequest, Received,
    };
    use caudra_config::InboundPolicy;
    use caudra_config::embeddings::{EMBEDDINGS_PATH, EmbeddingEndpointDef};
    use caudra_config::global_config_dir;
    use caudra_config::providers::ProvidersFile;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::apps::{OccurrenceKind, OccurrenceStatus, Principal, RunRecord, RunStatus};
    use caudra_storage::embeddings::ACTIVE_EMBEDDING_ENDPOINT;
    use caudra_storage::id::{SessionId, SpaceId};
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::secrets::save_remembered_secret;
    use caudra_storage::sessions::{
        PermissionMode, SessionDatabase, StoredInboundPolicy, StoredPeerControls,
    };
    use caudra_storage::spaces::{GENERAL, ItemKind, scoped};
    use caudra_terminal_host::status::PaneState;
    use futures_lite::future;
    use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
    use http::header::RETRY_AFTER;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::net::TcpListener;
    use tokio::runtime::Runtime;
    use tokio::time;

    use super::{
        ASK_MODE, COMMISSIONS_BUSY, Commissioner, HOOKS_BUSY, INITIALIZE, MAX_DELIVERIES,
        MAX_WORKING_COMMISSIONS, NO_CWD, NO_WEBHOOK, NOT_OPENED, NOT_PROMPTED, NOT_RECORDED,
        NOTICE_QUEUED, OPEN_TIMED_OUT, OUTSIDE_ROOTS, PERMISSIONS_OPTION, PUSH_OFF,
        ROUTE_DELIVERIES, ROUTE_LIMITED, ROUTE_WINDOW, SESSION_DELETE, SESSION_NEW, SESSION_PROMPT,
        SESSION_RENAME, SET_CONFIG_OPTION, SPACE_PAUSED, STOPPED, TriggerHost, Triggers,
        UNKNOWN_OPENING, Unadmitted, Working, now_ms,
    };
    use crate::events::{Activity, StatusFeed};
    use crate::push::{AppNotice, AppNotices, NoticeTitle};
    use crate::test_server::{
        OWN_CONFIG_DONE, OWN_CONFIG_ENV, TestServer, in_own_config, private_dir,
    };
    use crate::{Access, Messaging};

    const APP: &str = "ticker";
    const OPENER: &str = "opener";
    const APP_FILE: &str = "app.ts";
    const HOME: &str = "Company";
    const HOME_PAUSED: &str = r#"The space "Company" is paused"#;
    const PROJECT: &str = "api";
    const ACTOR: &str = "test";
    const HOURLY: &str = "hourly";
    const PUSHED: &str = "pushed";
    const HUB: &str = "hub";
    const SCHEDULE_KIND: &str = "schedule";
    const WEBHOOK_KIND: &str = "webhook";
    const SECRET_NAME: &str = "CAUDRA_TEST_TICKER_HOOK";
    const SECRET_VALUE: &str = "hook-secret-value";
    const OTHER_SECRET: &str = "another-secret";
    const UNINSTALLED: &str = "nobody";
    const BODY: &str = r#"{"ref":"refs/heads/main"}"#;
    const PROMPT: &str = "Merge main into this worktree and run make check.";
    const ATTACHED: &str = "</app-attachment> push to main";
    const MODEL: &str = "anthropic/claude-sonnet-4-5";
    const UNKNOWN_MODEL: &str = "nobody/no-model";
    const INVALID_PARAMS: &str = "Invalid params";
    const REFUSAL: &str = "model is not allowed";
    const INVALID_PARAMS_CODE: i64 = -32602;
    const PERMISSION_REQUEST: &str = "session/request_permission";
    const ASK_ID: &str = "ask-1";
    const WORK_DIR: &str = "work";
    const MISSING_DIR: &str = "gone";
    const PARENT_DIR: &str = "..";
    const SIBLING_SUFFIX: &str = "-sibling";
    const HOUR_MS: u64 = 3_600_000;
    const PAGE: usize = 100;
    const PAST_THE_REPLAY_WINDOW: Duration = Duration::from_secs(60);
    const TIME_LEFT: Duration = Duration::from_secs(60);
    const BRIEF: Duration = Duration::from_millis(200);
    const HEARING_TIMEOUT: Duration = Duration::from_secs(10);
    const ROOT_MARK: &str = "ROOT";
    const PERMISSIONS_FILE: &str = "permissions.toml";
    const DENY_TICKER: &str = "version = 4\n\n[code]\ndeny = [\"ticker\"]\n";
    const ASK_TICKER: &str = "version = 4\n\n[code]\nask = [\"ticker\"]\n";
    const RUN_AS_TRIGGER: &str = "the due occurrence must run once, as its trigger";
    const UNHEARD: &str = "the host heard less than the test waits for";
    const UNSETTLED: &str = "the working commissions did not come to the count the test waits for";
    const UNWATCHED: &str = "nothing watched the status of the session whose connection was lost";
    const UNFINISHED: &str = "the commission did not give up";
    const UNPASSED: &str = "the pass did not stop with the server";
    const SIGNED_PATH: &str = "/apps/webhooks/ticker/other";
    const UNDECODABLE_PATH: &str = "/apps/webhooks/%FF/pushed";
    const ROUTE: &str = "ticker";
    const OTHER_ROUTE: &str = "other";
    const SOME_SIGNATURE: &str = "sha256=00";
    const TELLER: &str = "teller";
    /// The messaging name the hub holds for the `@builder` that [`TELLER_SOURCE`] messages.
    const RECIPIENT: &str = "peer_builder";
    const UNFINISHED_RUN: &str = "the handler's run did not finish";
    const FINISHER: &str = "finisher";
    const FINISHED_HANDLER: &str = "on_commission_finished";
    const EARLIER_TEXT: &str = "Reading the tree first.";
    const REPLY_HEAD: &str = "Hello from ";
    const REPLY_TAIL: &str = "the worktree.";
    const UNRECORDED: &str = "the end of the commissioned turn was not recorded";
    const RAN_ONCE: &str = "the finished handler must run once per commission";
    const BELL: &str = "bell";
    const TEXT_MARK: &str = "TEXT";
    const BELL_TEXT: &str = "It is on the hour.";
    const READER: &str = "reader";
    const TRACKER: &str = "tracker";
    const LINEAR: &str = "linear";
    const LIST_ISSUES: &str = "list_issues";
    const ISSUE: &str = "PROJ-1 Fix reconnect";
    const JUDGE: &str = "judge";
    const EMBEDDER: &str = "embedder";
    const LOOPBACK: &str = "127.0.0.1:0";
    const READER_SOURCE: &str = r#"export const meta = {
  name: "reader",
  description: "Reads the issues every hour.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { mcp: { tracker: { server: "linear", tools: ["list_issues"] } } },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  const answer = await ctx.mcp.tracker.call("list_issues", { team: "core" });
  await ctx.state.put("issues", answer.text);
}
"#;

    const TELLER_SOURCE: &str = r#"export const meta = {
  name: "teller",
  description: "Tells a session where main moved.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { pushed: { webhook: { secret: "CAUDRA_TEST_TICKER_HOOK" } } },
  uses: { sessions: { message: ["@builder"] } },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_pushed(event: WebhookEvent, ctx: AppContext) {
  return await ctx.sessions.message("@builder", `main moved to ${event.body.ref}`);
}
"#;

    const BELL_SOURCE: &str = r#"export const meta = {
  name: "bell",
  description: "Rings on the hour.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { notify: true },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  return await ctx.notify("TEXT", { title: "hourly" });
}
"#;

    const SOURCE: &str = r#"export const meta = {
  name: "ticker",
  description: "Counts its schedule and webhook occurrences.",
  tools: {
    count: { description: "Reads the count.", input: { type: "object" }, read_only: true },
  },
  triggers: {
    hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } },
    pushed: { webhook: { secret: "CAUDRA_TEST_TICKER_HOOK" } },
    hub: { webhook: { secret: "CAUDRA_TEST_TICKER_HOOK", scheme: "github" } },
  },
};

export async function count(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("count")) ?? 0;
}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  await ctx.state.put("count", ((await ctx.state.get<number>("count")) ?? 0) + 1);
}

export async function on_pushed(event: WebhookEvent, ctx: AppContext) {
  await ctx.state.put("pushed", event.body);
}

export async function on_hub(event: WebhookEvent, ctx: AppContext) {
  await ctx.state.put("hub", event.body);
}
"#;
    const JUDGE_SOURCE: &str = r#"export const meta = {
  name: "ticker",
  description: "Has main embedded and judged every hour.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { embeddings: true, models: true },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  await ctx.embeddings.embed(["main"]);
  await ctx.models.structured({ model: "judge/judge", input: "main", schema: { type: "object" } });
}
"#;
    /// What an Anthropic model streams that answers with an empty object.
    const VERDICT: &str = r#"event: message_start
data: {"message": {"usage": {"input_tokens": 90}}}

event: content_block_start
data: {"index": 0, "content_block": {"type": "text"}}

event: content_block_delta
data: {"index": 0, "delta": {"type": "text_delta", "text": "{}"}}

event: message_delta
data: {"delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 10}}

event: message_stop
data: {}

"#;
    const VERDICT_TOKENS: u64 = 100;
    const VECTOR: &str = r#"{"data": [{"embedding": [1.0]}], "usage": {"prompt_tokens": 7}}"#;
    const VECTOR_TOKENS: u64 = 7;

    /// The app a fake commissioner opens sessions for, installed so its commissions record.
    const COMMISSIONER_SOURCE: &str = r#"export const meta = {
  name: "ticker",
  description: "Opens sessions in commissioner tests.",
  tools: { count: { description: "Reads nothing.", input: { type: "object" }, read_only: true } },
};

export async function count() {}
"#;

    const OPENER_SOURCE: &str = r#"export const meta = {
  name: "opener",
  description: "Opens a session every hour.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { sessions: { cwd: ["ROOT"] } },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  await ctx.sessions.commission("Say hello.", { cwd: "ROOT" });
}
"#;

    const FINISHER_SOURCE: &str = r#"export const meta = {
  name: "finisher",
  description: "Opens a session every hour and logs how its first turn ended.",
  tools: {
    noop: { description: "Does nothing.", input: { type: "object" }, read_only: true },
  },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { sessions: { cwd: ["ROOT"] } },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_hourly(_event: ScheduleEvent, ctx: AppContext) {
  await ctx.sessions.commission("Say hello.", { cwd: "ROOT" });
}

export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  ctx.log(`${event.trigger} ${event.outcome} ${event.reply?.text ?? ""}`);
}
"#;

    fn bundle(source: &str) -> Bundle {
        Bundle::new(vec![(APP_FILE.to_owned(), source.as_bytes().to_vec())]).unwrap()
    }

    /// Half past the hour after next, so passes close together see the same schedule due.
    fn mid_hour() -> u64 {
        (now_ms() / HOUR_MS + 2) * HOUR_MS + HOUR_MS / 2
    }

    /// How the fake host takes a session's prompt.
    #[derive(Clone, Copy, Default)]
    enum Turn {
        /// The turn runs on and never ends.
        #[default]
        Runs,
        Ends,
        /// The agent writes, calls a tool, writes its reply, and the turn ends.
        Replies,
        /// The turn waits on an answer to a permission request.
        Asks,
        /// The connection is lost while the turn runs.
        HangsUp,
    }

    /// What the fake host does besides answering each request.
    #[derive(Clone, Copy, Default)]
    struct Script {
        /// The method it never answers.
        silent: Option<&'static str>,
        /// The method it refuses.
        refused: Option<&'static str>,
        turn: Turn,
    }

    /// What the fake host heard: the controller of each connection, then each request.
    enum Heard {
        Connected(String),
        Request(Value),
    }

    struct Fake {
        commissioner: Commissioner,
        hearing: Receiver<Heard>,
        status: StatusFeed,
        session: SessionId,
        state: TempDir,
        apps: Arc<Apps>,
    }

    impl Fake {
        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_path_buf())
        }
    }

    /// A commissioner whose host follows `script`, and refuses a session on [`UNKNOWN_MODEL`]
    /// as the real host refuses it.
    fn fake(runtime: &Runtime, script: Script) -> Fake {
        let session = SessionId::generate();
        let status = StatusFeed::default();
        let (heard, hearing) = mpsc::channel();
        let opened = session.to_string();
        let commissioner = Commissioner::new(
            move |mut input, mut output, controller| {
                let heard: Sender<Heard> = heard.clone();
                let opened = opened.clone();
                heard.send(Heard::Connected(controller)).ok();
                thread::spawn(move || {
                    future::block_on(async {
                        let mut line = String::new();
                        while input.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                            let request: Value = serde_json::from_str(&line).unwrap();
                            line.clear();
                            heard.send(Heard::Request(request.clone())).ok();
                            let id = &request["id"];
                            let method = request["method"].as_str().unwrap_or_default();
                            let refused = script.refused == Some(method)
                                || (method == SESSION_NEW
                                    && request["params"]["_meta"]["caudra"]["model"]
                                        == UNKNOWN_MODEL);
                            let answer = if script.silent == Some(method) {
                                continue;
                            } else if refused {
                                json!({ "jsonrpc": "2.0", "id": id, "error": {
                                    "code": INVALID_PARAMS_CODE,
                                    "message": INVALID_PARAMS,
                                    "data": REFUSAL,
                                } })
                            } else if method == SESSION_NEW {
                                json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": opened } })
                            } else if method == SESSION_PROMPT {
                                match script.turn {
                                    Turn::Runs => continue,
                                    Turn::Ends => json!({
                                        "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" },
                                    }),
                                    Turn::Replies => {
                                        let updates = [
                                            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": EARLIER_TEXT } }),
                                            json!({ "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "read" }),
                                            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": REPLY_HEAD } }),
                                            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": REPLY_TAIL } }),
                                        ];
                                        for update in updates {
                                            let notice = json!({
                                                "jsonrpc": "2.0",
                                                "method": "session/update",
                                                "params": { "sessionId": opened, "update": update },
                                            });
                                            if output
                                                .write_all(format!("{notice}\n").as_bytes())
                                                .await
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                        json!({
                                            "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" },
                                        })
                                    }
                                    Turn::Asks => json!({
                                        "jsonrpc": "2.0",
                                        "id": ASK_ID,
                                        "method": PERMISSION_REQUEST,
                                        "params": { "sessionId": opened },
                                    }),
                                    Turn::HangsUp => return,
                                }
                            } else {
                                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                            };
                            if output
                                .write_all(format!("{answer}\n").as_bytes())
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    });
                });
                true
            },
            runtime.handle().clone(),
            status.clone(),
        );
        let state = TempDir::new().unwrap();
        let apps = shared(&StateDir::from_path(state.path().to_path_buf())).unwrap();
        apps.publish(&bundle(COMMISSIONER_SOURCE), None, &[])
            .unwrap();
        Fake {
            commissioner,
            hearing,
            status,
            session,
            state,
            apps,
        }
    }

    fn request(cwd: &Path, root: &Path, model: Option<&str>) -> CommissionRequest {
        CommissionRequest {
            prompt: PROMPT.to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.map(str::to_owned),
            roots: vec![root.to_string_lossy().into_owned()],
            timeout: TIME_LEFT,
            attach: vec![ATTACHED.to_owned()],
        }
    }

    /// A root with a working directory in it.
    fn rooted() -> (TempDir, PathBuf) {
        let root = TempDir::new().unwrap();
        let cwd = root.path().join(WORK_DIR);
        fs::create_dir(&cwd).unwrap();
        (root, cwd)
    }

    fn commission(fake: &Fake, request: CommissionRequest) -> Result<String, CommissionFailure> {
        let home = SpaceContext::enter_home(&fake.state_dir(), ItemKind::App, APP).unwrap();
        let cancel = CancelToken::none();
        fake.commissioner
            .commission(APP, HOURLY, &home, request, &cancel, &fake.apps)
    }

    /// Moves the app [`APP`] from General to a new space.
    fn move_out(state: &StateDir) -> SpaceId {
        run_in_process();
        let database = SessionDatabase::open_state(state).unwrap();
        let spaces = database.spaces();
        let home = spaces.made(HOME);
        spaces.set_home(ItemKind::App, APP, home, ACTOR).unwrap();
        home
    }

    /// Makes `folder` a project of General.
    fn make_project(state: &StateDir, folder: &Path) {
        let project = SessionDatabase::open_state(state)
            .unwrap()
            .project_registry()
            .create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        projects::bind(state, folder, project, DecidedBy::Operator).unwrap();
    }

    /// The next `count` requests the host heard, or a failed test once it hears no more.
    fn requests(hearing: &Receiver<Heard>, count: usize) -> Vec<Value> {
        let mut requests = Vec::with_capacity(count);
        while requests.len() < count {
            match hearing.recv_timeout(HEARING_TIMEOUT) {
                Ok(Heard::Request(request)) => requests.push(request),
                Ok(Heard::Connected(_)) => {}
                Err(error) => panic!("{UNHEARD}: {error}"),
            }
        }
        requests
    }

    fn methods(requests: &[Value]) -> Vec<&str> {
        requests
            .iter()
            .map(|request| request["method"].as_str().unwrap())
            .collect()
    }

    /// Waits until `count` commissioned sessions work.
    fn settle_working(runtime: &Runtime, commissioner: &Commissioner, count: usize) {
        let mut working = commissioner.working.subscribe();
        runtime
            .block_on(async {
                time::timeout(HEARING_TIMEOUT, working.wait_for(|&now| now == count)).await
            })
            .expect(UNSETTLED)
            .unwrap();
    }

    #[test]
    fn a_commission_opens_a_titled_session_in_ask_mode_and_prompts_it_as_the_user() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let roundabout = cwd.join(PARENT_DIR).join(WORK_DIR);
        let fake = fake(&runtime, Script::default());

        let session = commission(&fake, request(&roundabout, root.path(), Some(MODEL))).unwrap();

        assert_eq!(session, fake.session.to_string());
        let Ok(Heard::Connected(controller)) = fake.hearing.recv_timeout(HEARING_TIMEOUT) else {
            panic!("the host must be connected first");
        };
        assert_eq!(controller, format!("app:{APP}"));
        let requests = requests(&fake.hearing, 5);
        assert_eq!(
            methods(&requests),
            [
                INITIALIZE,
                SESSION_NEW,
                SET_CONFIG_OPTION,
                SESSION_RENAME,
                SESSION_PROMPT
            ]
        );
        let [_, new, mode, rename, prompt] = &requests[..] else {
            unreachable!();
        };
        assert_eq!(new["params"]["cwd"], json!(fs::canonicalize(&cwd).unwrap()));
        assert_eq!(
            new["params"]["_meta"]["caudra"],
            json!({ "space": GENERAL, "model": MODEL })
        );
        assert_eq!(mode["params"]["configId"], PERMISSIONS_OPTION);
        assert_eq!(mode["params"]["value"], ASK_MODE);
        assert_eq!(rename["params"]["title"], format!("{APP} · {HOURLY}"));
        assert_eq!(
            prompt["params"]["prompt"],
            json!([{ "type": "text", "text": framed_prompt(PROMPT, &[ATTACHED.to_owned()]) }])
        );
        for request in [mode, rename, prompt] {
            assert_eq!(request["params"]["sessionId"], session);
        }
    }

    #[test]
    fn a_commission_opens_in_the_apps_home() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, Script::default());
        let home = move_out(&fake.state_dir());

        commission(&fake, request(&cwd, root.path(), None)).unwrap();

        let opened = &requests(&fake.hearing, 2)[1];
        assert_eq!(
            opened["params"]["_meta"]["caudra"],
            json!({ "space": home })
        );
    }

    #[test_case(false ; "before_the_host_is_asked")]
    #[test_case(true ; "by_the_host")]
    fn a_refused_commission_names_no_project_or_space(asks_the_host: bool) {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let refusing = Script {
            refused: Some(SESSION_NEW),
            ..Script::default()
        };
        let mut fake = fake(&runtime, refusing);
        let state = fake.state_dir();
        move_out(&state);
        let folder = cwd.clone();
        let close = move || make_project(&state, &folder);
        if asks_the_host {
            let connect = mem::replace(&mut fake.commissioner.connect, Box::new(|_, _, _| false));
            fake.commissioner.connect = Box::new(move |input, output, controller| {
                close();
                connect(input, output, controller)
            });
        } else {
            close();
        }

        let refused = commission(&fake, request(&cwd, root.path(), None)).unwrap_err();

        assert_eq!(refused.failure.kind, FailureKind::Refused);
        assert_eq!(refused.failure.message, NOT_OPENED);
    }

    #[test]
    fn a_commission_opens_only_in_a_project_where_agents_change_no_other_files() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, Script::default());
        let state = fake.state_dir();
        (SessionDatabase::open_state(&state).unwrap().spaces()).changed(GENERAL, |space| {
            space.limits.changes_only_in_projects = true;
        });
        let opened = || commission(&fake, request(&cwd, root.path(), None));

        let refused = opened().unwrap_err();
        assert_eq!(refused.failure.kind, FailureKind::Refused);
        assert_eq!(refused.failure.message, NOT_OPENED);
        make_project(&state, &cwd);
        opened().unwrap();
    }

    /// Where a commission asks a session to open, beside its root.
    enum Place {
        Missing,
        OutsideTheRoot,
        /// A directory whose name starts with the root's.
        BesideTheRoot,
        /// A link in the root to a directory outside it.
        LinkedOutOfTheRoot,
    }

    #[test_case(Place::Missing, FailureKind::NotFound, NO_CWD ; "missing")]
    #[test_case(Place::OutsideTheRoot, FailureKind::Refused, OUTSIDE_ROOTS ; "outside_the_root")]
    #[test_case(Place::BesideTheRoot, FailureKind::Refused, OUTSIDE_ROOTS ; "beside_the_root")]
    #[test_case(Place::LinkedOutOfTheRoot, FailureKind::Refused, OUTSIDE_ROOTS ; "linked_out_of_the_root")]
    fn a_cwd_outside_every_root_is_refused_before_the_host_is_asked(
        place: Place,
        kind: FailureKind,
        reason: &str,
    ) {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let outside = TempDir::new().unwrap();
        let beside = PathBuf::from(format!("{}{SIBLING_SUFFIX}", root.path().display()));
        let cwd = match place {
            Place::Missing => root.path().join(MISSING_DIR),
            Place::OutsideTheRoot => outside.path().to_owned(),
            Place::BesideTheRoot => {
                fs::create_dir(&beside).unwrap();
                beside.clone()
            }
            Place::LinkedOutOfTheRoot => {
                let link = root.path().join(MISSING_DIR);
                link_dir(outside.path(), &link).unwrap();
                link
            }
        };
        let fake = fake(&runtime, Script::default());

        let refused = commission(&fake, request(&cwd, root.path(), None)).unwrap_err();

        fs::remove_dir_all(&beside).ok();
        assert_eq!(refused.failure.kind, kind);
        assert!(
            refused.failure.message.starts_with(reason),
            "{}",
            refused.failure.message
        );
        assert_eq!(refused.session, None);
        drop(fake.commissioner);
        assert!(
            fake.hearing.recv().is_err(),
            "nothing may connect to the host"
        );
    }

    #[test]
    fn an_unknown_model_is_refused_with_the_hosts_reason() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, Script::default());

        let refused =
            commission(&fake, request(&cwd, root.path(), Some(UNKNOWN_MODEL))).unwrap_err();

        assert_eq!(refused.failure.kind, FailureKind::InvalidArgument);
        assert!(
            refused.failure.message.starts_with(NOT_OPENED),
            "{}",
            refused.failure.message
        );
        assert!(
            refused.failure.message.contains(REFUSAL),
            "{}",
            refused.failure.message
        );
        assert_eq!(refused.session, None);
    }

    #[test]
    fn a_session_whose_commission_was_not_recorded_never_takes_its_prompt() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, Script::default());

        let failed = fake
            .commissioner
            .commission(
                UNINSTALLED,
                HOURLY,
                &SpaceContext::detached(),
                request(&cwd, root.path(), None),
                &CancelToken::none(),
                &fake.apps,
            )
            .unwrap_err();

        assert_eq!(failed.failure.kind, FailureKind::Unavailable);
        assert!(
            failed.failure.message.starts_with(NOT_RECORDED),
            "{}",
            failed.failure.message
        );
        assert_eq!(failed.session, None, "the session was deleted");
        assert_eq!(
            methods(&requests(&fake.hearing, 5)),
            [
                INITIALIZE,
                SESSION_NEW,
                SET_CONFIG_OPTION,
                SESSION_RENAME,
                SESSION_DELETE
            ]
        );
    }

    #[test_case(Script { refused: Some(SET_CONFIG_OPTION), ..Script::default() }, TIME_LEFT, FailureKind::Refused, NOT_PROMPTED, 4 ; "ask_mode_refused")]
    #[test_case(Script { refused: Some(SESSION_RENAME), ..Script::default() }, TIME_LEFT, FailureKind::Refused, NOT_PROMPTED, 5 ; "rename_refused")]
    #[test_case(Script { silent: Some(SET_CONFIG_OPTION), ..Script::default() }, BRIEF, FailureKind::Unavailable, OPEN_TIMED_OUT, 4 ; "ask_mode_unanswered")]
    fn a_session_that_opened_and_never_took_its_prompt_is_deleted(
        script: Script,
        time_left: Duration,
        kind: FailureKind,
        reason: &str,
        heard: usize,
    ) {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, script);

        let failed = commission(
            &fake,
            CommissionRequest {
                timeout: time_left,
                ..request(&cwd, root.path(), None)
            },
        )
        .unwrap_err();

        assert_eq!(failed.failure.kind, kind);
        assert!(
            failed.failure.message.starts_with(reason),
            "{}",
            failed.failure.message
        );
        assert_eq!(failed.session, None, "the session was deleted");
        let requests = requests(&fake.hearing, heard);
        let deleted = requests.last().unwrap();
        assert_eq!(deleted["method"], SESSION_DELETE);
        assert_eq!(deleted["params"]["sessionId"], fake.session.to_string());
        assert!(!methods(&requests).contains(&SESSION_PROMPT));
    }

    /// How a commission is given up on.
    enum GiveUp {
        ServerStops,
        TimeRunsOut,
    }

    #[test_case(INITIALIZE, GiveUp::ServerStops, FailureKind::Unavailable, STOPPED ; "stopped_before_opening")]
    #[test_case(SESSION_NEW, GiveUp::ServerStops, FailureKind::UnknownOutcome, UNKNOWN_OPENING ; "stopped_while_opening")]
    #[test_case(SESSION_NEW, GiveUp::TimeRunsOut, FailureKind::UnknownOutcome, UNKNOWN_OPENING ; "out_of_time_while_opening")]
    fn a_commission_given_up_on_fails_as_far_as_it_got(
        unanswered: &'static str,
        give_up: GiveUp,
        kind: FailureKind,
        reason: &str,
    ) {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(
            &runtime,
            Script {
                silent: Some(unanswered),
                ..Script::default()
            },
        );
        let (stop, cancel) = CancelToken::new();
        let timeout = match give_up {
            GiveUp::ServerStops => TIME_LEFT,
            GiveUp::TimeRunsOut => BRIEF,
        };
        let (finished, finishing) = mpsc::channel();

        let failed = thread::scope(|scope| {
            scope.spawn(|| {
                let commissioned = fake.commissioner.commission(
                    APP,
                    HOURLY,
                    &SpaceContext::detached(),
                    CommissionRequest {
                        timeout,
                        ..request(&cwd, root.path(), None)
                    },
                    &cancel,
                    &fake.apps,
                );
                finished.send(commissioned).unwrap();
            });
            let heard = requests(&fake.hearing, 1 + usize::from(unanswered == SESSION_NEW));
            assert_eq!(heard.last().unwrap()["method"], unanswered);
            if let GiveUp::ServerStops = give_up {
                stop.cancel();
            }
            finishing.recv_timeout(HEARING_TIMEOUT).expect(UNFINISHED)
        })
        .unwrap_err();

        assert_eq!(failed.failure.kind, kind);
        assert_eq!(failed.failure.message, reason);
        assert_eq!(failed.session, None);
    }

    #[test]
    fn past_the_working_limit_a_commission_is_refused() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(&runtime, Script::default());
        for _ in 0..MAX_WORKING_COMMISSIONS {
            commission(&fake, request(&cwd, root.path(), None)).unwrap();
        }

        let refused = commission(&fake, request(&cwd, root.path(), None)).unwrap_err();

        assert_eq!(refused.failure.kind, FailureKind::Unavailable);
        assert!(
            refused.failure.message.starts_with(COMMISSIONS_BUSY),
            "{}",
            refused.failure.message
        );
    }

    #[test]
    fn a_working_slot_frees_once_its_holder_lets_go() {
        let working = Default::default();
        let mut held: Vec<Working> = (0..MAX_WORKING_COMMISSIONS)
            .map(|_| Working::take(&working).unwrap())
            .collect();
        assert!(Working::take(&working).is_none());

        held.pop();

        assert!(Working::take(&working).is_some());
    }

    #[test_case(Turn::Ends ; "turn_ends")]
    #[test_case(Turn::Asks ; "turn_waits_on_an_answer")]
    fn a_commissioned_session_stops_counting_once_its_first_turn_stops_working(turn: Turn) {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(
            &runtime,
            Script {
                turn,
                ..Script::default()
            },
        );

        commission(&fake, request(&cwd, root.path(), None)).unwrap();

        settle_working(&runtime, &fake.commissioner, 0);
    }

    #[test]
    fn a_session_whose_connection_was_lost_counts_until_its_turn_stops_working() {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let fake = fake(
            &runtime,
            Script {
                turn: Turn::HangsUp,
                ..Script::default()
            },
        );
        let working = |state| Activity::new(state, Vec::new(), Vec::new());
        fake.status
            .hosted(fake.session, working(PaneState::Working));

        commission(&fake, request(&cwd, root.path(), None)).unwrap();

        runtime
            .block_on(async {
                time::timeout(HEARING_TIMEOUT, async {
                    while fake.status.session_watchers() == 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
            })
            .expect(UNWATCHED);
        assert_eq!(*fake.commissioner.working.borrow(), 1);
        fake.status.hosted(fake.session, working(PaneState::Idle));
        settle_working(&runtime, &fake.commissioner, 0);
    }

    fn trigger_runs(apps: &Apps, app: &str) -> Vec<RunRecord> {
        apps.runs(app, None, PAGE)
            .unwrap()
            .into_iter()
            .filter(|run| run.principal == Principal::Trigger)
            .collect()
    }

    #[test_case(None, RunStatus::Completed, None ; "allowed")]
    #[test_case(Some(DENY_TICKER), RunStatus::Refused, None ; "denied")]
    #[test_case(Some(ASK_TICKER), RunStatus::Refused, Some(TRIGGER_ASKED) ; "asked")]
    fn a_due_schedule_runs_as_its_trigger_unless_a_rule_refuses_it(
        rules: Option<&str>,
        expected: RunStatus,
        reason: Option<&str>,
    ) {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        if let Some(rules) = rules {
            fs::write(global_config_dir().unwrap().join(PERMISSIONS_FILE), rules).unwrap();
        }
        let runtime = Runtime::new().unwrap();
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        let apps = shared(&state_dir).unwrap();
        apps.publish(&bundle(SOURCE), None, &[]).unwrap();
        let triggers = Triggers::new(
            state_dir,
            Commissioner::new(
                |_, _, _| false,
                runtime.handle().clone(),
                StatusFeed::default(),
            ),
            None,
            None,
        );

        let pass = triggers.pass(now_ms() + 2 * HOUR_MS, &CancelToken::none());

        assert!(pass.next.is_some());
        assert!(!pass.full);
        let runs = trigger_runs(&apps, APP);
        let statuses: Vec<RunStatus> = runs.iter().map(|run| run.status).collect();
        assert_eq!(statuses, [expected], "{RUN_AS_TRIGGER}");
        if let Some(reason) = reason {
            let outcome = runs[0].outcome.as_deref().unwrap_or_default();
            assert!(outcome.contains(reason), "{outcome}");
        }
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_handler_calls_the_mcp_tool_its_role_was_granted() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let runtime = Runtime::new().unwrap();
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        let pool = Arc::new(stub_pool(
            LINEAR,
            &[(LIST_ISSUES, true)],
            json!({ "content": [{ "type": "text", "text": ISSUE }] }),
        ));
        install(&state_dir, Arc::clone(&pool));
        let server = pool
            .server(
                &SpaceContext::detached(),
                LINEAR,
                Instant::now() + DISCOVERY_TIMEOUT,
                &CancelToken::none(),
            )
            .unwrap()
            .unwrap();
        let role = McpRole {
            name: TRACKER.to_owned(),
            server: Some(LINEAR.to_owned()),
            tools: vec![LIST_ISSUES.to_owned()],
        };
        let apps = shared(&state_dir).unwrap();
        apps.publish(
            &bundle(READER_SOURCE),
            None,
            &[mcp_binding(&role, &server, "").unwrap()],
        )
        .unwrap();
        let triggers = Triggers::new(
            state_dir,
            Commissioner::new(
                |_, _, _| false,
                runtime.handle().clone(),
                StatusFeed::default(),
            ),
            None,
            None,
        );

        triggers.pass(now_ms() + 2 * HOUR_MS, &CancelToken::none());

        let runs = trigger_runs(&apps, READER);
        let [run] = &runs[..] else {
            panic!("{RUN_AS_TRIGGER}: {runs:?}");
        };
        assert_eq!(run.status, RunStatus::Completed, "{:?}", run.outcome);
        let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
        assert_eq!(
            effects,
            json!([{ "kind": "mcp", "role": TRACKER, "server": LINEAR, "tool": LIST_ISSUES }])
        );
        assert_eq!(pool.observed(LINEAR).unwrap().calls, 0);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case(true, BELL_TEXT, json!({ "kind": "notify", "status": NOTICE_QUEUED }), true ; "pushed")]
    #[test_case(false, BELL_TEXT, json!({ "kind": "notify", "status": PUSH_OFF }), false ; "push_off")]
    fn a_handlers_notification_reaches_the_notifier_under_the_apps_name(
        pushes: bool,
        text: &str,
        effect: Value,
        heard: bool,
    ) {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let runtime = Runtime::new().unwrap();
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        let apps = shared(&state_dir).unwrap();
        apps.publish(&bundle(&BELL_SOURCE.replace(TEXT_MARK, text)), None, &[])
            .unwrap();
        let (notices, mut waiting) = AppNotices::channel();
        let triggers = Triggers::new(
            state_dir,
            Commissioner::new(
                |_, _, _| false,
                runtime.handle().clone(),
                StatusFeed::default(),
            ),
            None,
            pushes.then_some(notices),
        );

        triggers.pass(now_ms() + 2 * HOUR_MS, &CancelToken::none());

        let runs = trigger_runs(&apps, BELL);
        let [run] = &runs[..] else {
            panic!("{RUN_AS_TRIGGER}: {runs:?}");
        };
        let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
        assert_eq!(effects, json!([effect]));
        let expected = heard.then(|| AppNotice {
            app: BELL.to_owned(),
            title: NoticeTitle::Handler(Some(HOURLY.to_owned())),
            text: text.to_owned(),
        });
        assert_eq!(waiting.try_recv().ok(), expected);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn stopping_the_server_gives_up_the_session_a_running_handler_waits_on() {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let root_path = root.path().to_string_lossy();
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        let apps = shared(&state_dir).unwrap();
        apps.publish(
            &bundle(&OPENER_SOURCE.replace(ROOT_MARK, &root_path)),
            None,
            &[],
        )
        .unwrap();
        let fake = fake(
            &runtime,
            Script {
                silent: Some(INITIALIZE),
                ..Script::default()
            },
        );
        let triggers = Triggers::new(state_dir, fake.commissioner, None, None);
        let (stop, cancel) = CancelToken::new();
        let (passed, passing) = mpsc::channel();

        thread::scope(|scope| {
            scope.spawn(|| {
                passed
                    .send(triggers.pass(now_ms() + 2 * HOUR_MS, &cancel))
                    .unwrap();
            });
            let heard = requests(&fake.hearing, 1);
            assert_eq!(heard[0]["method"], INITIALIZE);
            stop.cancel();
            passing.recv_timeout(HEARING_TIMEOUT).expect(UNPASSED);
        });

        let statuses: Vec<RunStatus> = trigger_runs(&apps, OPENER)
            .iter()
            .map(|run| run.status)
            .collect();
        assert_eq!(statuses, [RunStatus::Failed]);
    }

    /// Waits until the end of a commissioned session's first turn is recorded.
    fn await_end(runtime: &Runtime, triggers: &Triggers) {
        runtime
            .block_on(async {
                time::timeout(HEARING_TIMEOUT, triggers.commissioner.ended.notified()).await
            })
            .expect(UNRECORDED);
    }

    /// The logs of the app's finished handler's runs, after a pass that runs them.
    fn finished_logs(triggers: &Triggers, apps: &Apps, at: u64) -> Vec<String> {
        triggers.pass(at, &CancelToken::none());
        trigger_runs(apps, FINISHER)
            .into_iter()
            .filter(|run| run.tool == FINISHED_HANDLER)
            .map(|run| {
                assert_eq!(run.status, RunStatus::Completed, "{:?}", run.outcome);
                let outcome: Value = serde_json::from_str(&run.outcome.unwrap()).unwrap();
                outcome["logs"].to_string()
            })
            .collect()
    }

    #[test_case(true ; "in_the_space_of_the_app")]
    #[test_case(false ; "but_not_from_another_space")]
    fn the_end_of_a_commissioned_sessions_first_turn_runs_the_apps_handler_with_its_reply(
        together: bool,
    ) {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let fake = fake(
            &runtime,
            Script {
                turn: Turn::Replies,
                ..Script::default()
            },
        );
        let source = FINISHER_SOURCE.replace(ROOT_MARK, &root.path().to_string_lossy());
        fake.apps.publish(&bundle(&source), None, &[]).unwrap();
        let (state_dir, apps) = (fake.state_dir(), Arc::clone(&fake.apps));
        if !together {
            run_in_process();
            let database = SessionDatabase::open_state(&state_dir).unwrap();
            let mut moved = StoredSession::new(MODEL, WORK_DIR);
            moved.id = fake.session;
            moved.set_space(Some(database.spaces().made(HOME)));
            moved.save(&state_dir).unwrap();
        }
        let triggers = Triggers::new(state_dir, fake.commissioner, None, None);
        let at = mid_hour();

        triggers.pass(at, &CancelToken::none());
        await_end(&runtime, &triggers);
        let logs = finished_logs(&triggers, &apps, at);

        let [logs] = &logs[..] else {
            panic!("{RAN_ONCE}: {logs:?}");
        };
        assert!(logs.contains(&format!("{HOURLY} completed")), "{logs}");
        let reply = format!("{HOURLY} completed {REPLY_HEAD}{REPLY_TAIL}");
        assert_eq!(logs.contains(&reply), together, "{logs}");
        assert_eq!(logs.contains(REPLY_HEAD), together, "{logs}");
        assert!(!logs.contains(EARLIER_TEXT), "{logs}");
        assert_eq!(finished_logs(&triggers, &apps, at).len(), 1, "{RAN_ONCE}");
    }

    #[test]
    fn a_commission_the_last_server_left_open_ends_as_cancelled_when_the_next_starts() {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let fake = fake(&runtime, Script::default());
        let source = FINISHER_SOURCE.replace(ROOT_MARK, &root.path().to_string_lossy());
        fake.apps.publish(&bundle(&source), None, &[]).unwrap();
        fake.apps
            .commissioned(FINISHER, HOURLY, &fake.session.to_string())
            .unwrap();
        let (state_dir, apps) = (fake.state_dir(), Arc::clone(&fake.apps));
        let triggers = Triggers::new(state_dir, fake.commissioner, None, None);

        triggers.abandon_commissions();
        let logs = finished_logs(&triggers, &apps, mid_hour());

        assert!(
            logs.iter()
                .any(|logs| logs.contains(&format!("{HOURLY} cancelled"))),
            "{logs:?}"
        );
    }

    fn triggers_without_apps(runtime: &Runtime) -> (TempDir, Triggers) {
        let state = TempDir::new().unwrap();
        let triggers = Triggers::new(
            StateDir::from_path(state.path().to_path_buf()),
            Commissioner::new(
                |_, _, _| false,
                runtime.handle().clone(),
                StatusFeed::default(),
            ),
            None,
            None,
        );
        (state, triggers)
    }

    /// Moves the ticker out of General like [`move_out`], to a space with its webhooks' secret.
    fn move_out_with_secret(state: &StateDir) -> SpaceId {
        let home = move_out(state);
        save_remembered_secret(state, &scoped(home, SECRET_NAME), SECRET_VALUE).unwrap();
        home
    }

    fn set_paused(state: &StateDir, space: SpaceId, paused: bool) {
        let database = SessionDatabase::open_state(state).unwrap();
        let spaces = database.spaces();
        spaces.changed(space, |space| space.paused = paused);
    }

    /// What a trigger's handler asks its host for that reaches past the app.
    enum Act {
        Commission,
        Message,
        Notify,
    }

    #[test_case(Act::Commission ; "commission")]
    #[test_case(Act::Message ; "message")]
    #[test_case(Act::Notify ; "notify")]
    fn a_running_handler_acts_no_more_once_its_space_is_paused(act: Act) {
        let runtime = Runtime::new().unwrap();
        let (root, cwd) = rooted();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let home = move_out(&triggers.state_dir);
        let host = TriggerHost {
            host: home_host(&triggers.state_dir, APP, CancelToken::none()).unwrap(),
            apps: &shared(&triggers.state_dir).unwrap(),
            commissioner: &triggers.commissioner,
            mail: None,
            notices: None,
            cancel: CancelToken::none(),
            app: APP,
            trigger: HOURLY,
        };
        set_paused(&triggers.state_dir, home, true);

        let refused = match act {
            Act::Commission => {
                let request = request(&cwd, root.path(), None);
                host.commission(request).unwrap_err().failure
            }
            Act::Message => host
                .message(MessageRequest {
                    target: format!("@{RECIPIENT}"),
                    session: SessionId::generate().to_string(),
                    text: BELL_TEXT.to_owned(),
                    timeout: TIME_LEFT,
                })
                .unwrap_err(),
            Act::Notify => host
                .notify(NotifyRequest {
                    title: None,
                    text: BELL_TEXT.to_owned(),
                })
                .unwrap_err(),
        };

        assert_eq!(refused, HostFailure::new(FailureKind::Refused, HOME_PAUSED));
    }

    #[test_case(SOURCE, HOURLY, OccurrenceKind::Schedule ; "schedule")]
    #[test_case(SOURCE, HUB, OccurrenceKind::Webhook ; "webhook")]
    #[test_case(FINISHER_SOURCE, HOURLY, OccurrenceKind::Commission ; "commission")]
    fn a_paused_space_skips_its_apps_triggers(source: &str, trigger: &str, kind: OccurrenceKind) {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let apps = shared(&triggers.state_dir).unwrap();
        let source = source
            .replace(FINISHER, APP)
            .replace(ROOT_MARK, &root.path().to_string_lossy());
        apps.publish(&bundle(&source), None, &[]).unwrap();
        let home = move_out_with_secret(&triggers.state_dir);
        set_paused(&triggers.state_dir, home, true);

        match kind {
            OccurrenceKind::Schedule => {}
            OccurrenceKind::Webhook => {
                let signature = hub_signature(SECRET_VALUE.as_bytes(), BODY.as_bytes()).unwrap();
                let delivery = Delivery {
                    method: Method::POST.as_str(),
                    path: SIGNED_PATH,
                    headers: &[(HUB_SIGNATURE_HEADER.to_owned(), signature)],
                    body: BODY.as_bytes(),
                    received_at: now_ms(),
                };
                let received = triggers.receive(APP, trigger, &delivery).unwrap();
                assert!(matches!(received, Ok(Received::Paused(_))), "{received:?}");
            }
            OccurrenceKind::Commission => {
                let session = SessionId::generate().to_string();
                apps.commissioned(APP, trigger, &session).unwrap();
                let completed = CommissionOutcome::Completed;
                apps.commission_finished(&session, completed, None, None, now_ms())
                    .unwrap();
            }
        }
        let passed_at = mid_hour();
        triggers.pass(passed_at, &CancelToken::none());
        set_paused(&triggers.state_dir, home, false);
        triggers.pass(passed_at, &CancelToken::none());

        let paused: Vec<_> = apps
            .occurrences(APP, trigger, None, PAGE)
            .unwrap()
            .into_iter()
            .filter(|occurrence| occurrence.kind == kind)
            .filter(|occurrence| occurrence.detail.as_deref() == Some(SPACE_PAUSED))
            .map(|occurrence| occurrence.status)
            .collect();
        assert_eq!(paused, [OccurrenceStatus::Skipped]);
        assert_eq!(trigger_runs(&apps, APP), []);
    }

    #[test]
    fn a_commission_that_ends_during_a_pause_never_runs_its_handler() {
        let runtime = Runtime::new().unwrap();
        let (root, _) = rooted();
        let mut fake = fake(
            &runtime,
            Script {
                turn: Turn::Ends,
                ..Script::default()
            },
        );
        let source = FINISHER_SOURCE.replace(ROOT_MARK, &root.path().to_string_lossy());
        fake.apps.publish(&bundle(&source), None, &[]).unwrap();
        let (state, apps) = (fake.state_dir(), Arc::clone(&fake.apps));
        let home = move_out(&state);
        (SessionDatabase::open_state(&state).unwrap().spaces())
            .set_home(ItemKind::App, FINISHER, home, ACTOR)
            .unwrap();
        let connect = mem::replace(&mut fake.commissioner.connect, Box::new(|_, _, _| false));
        let paused = state.clone();
        fake.commissioner.connect = Box::new(move |input, output, controller| {
            set_paused(&paused, home, true);
            connect(input, output, controller)
        });
        let triggers = Triggers::new(state, fake.commissioner, None, None);
        let at = mid_hour();

        triggers.pass(at, &CancelToken::none());
        await_end(&runtime, &triggers);
        set_paused(&triggers.state_dir, home, false);

        assert!(finished_logs(&triggers, &apps, at).is_empty());
        let ended = (apps
            .occurrences(FINISHER, HOURLY, None, PAGE)
            .unwrap()
            .into_iter())
        .find(|occurrence| occurrence.kind == OccurrenceKind::Commission)
        .unwrap();
        assert_eq!(
            (ended.status, ended.detail.as_deref()),
            (OccurrenceStatus::Skipped, Some(SPACE_PAUSED))
        );
    }

    #[test]
    fn a_trigger_of_another_space_still_runs() {
        let runtime = Runtime::new().unwrap();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let apps = shared(&triggers.state_dir).unwrap();
        for source in [SOURCE, BELL_SOURCE] {
            apps.publish(&bundle(source), None, &[]).unwrap();
        }
        let home = move_out(&triggers.state_dir);
        set_paused(&triggers.state_dir, home, true);

        triggers.pass(now_ms() + 2 * HOUR_MS, &CancelToken::none());

        let [paused, running] = [APP, BELL].map(|app| trigger_runs(&apps, app).len());
        assert_eq!([paused, running], [0, 1]);
    }

    #[test]
    fn the_space_of_an_app_pays_for_the_models_its_trigger_asks() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(thread::current().name().unwrap(), &[]);
        }
        let runtime = Runtime::new().unwrap();
        let listener = runtime.block_on(TcpListener::bind(LOOPBACK)).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let judge = json!({
            "protocol": "anthropic",
            "base_url": base_url,
            "api_key": "",
            "discover_models": false,
        });
        let judge = serde_json::from_value(judge).unwrap();
        let embedder = json!({"protocol": "openai", "base_url": base_url, "model": EMBEDDER});
        let embedder: EmbeddingEndpointDef = serde_json::from_value(embedder).unwrap();
        let mut providers = ProvidersFile::load().unwrap();
        providers.upsert(JUDGE.to_owned(), judge).unwrap();
        providers.upsert_endpoint(EMBEDDER, &embedder).unwrap();
        providers.save().unwrap();
        let model = Router::new()
            .route(EMBEDDINGS_PATH, post(|| async { VECTOR }))
            .fallback(|| async { VERDICT });
        runtime.spawn(async { axum::serve(listener, model).await });
        let (_state, triggers) = triggers_without_apps(&runtime);
        let apps = shared(&triggers.state_dir).unwrap();
        apps.publish(&bundle(JUDGE_SOURCE), None, &[]).unwrap();
        ACTIVE_EMBEDDING_ENDPOINT
            .persist(&triggers.state_dir, Some(EMBEDDER))
            .unwrap();
        let home = move_out(&triggers.state_dir);

        triggers.pass(mid_hour(), &CancelToken::none());

        let runs = trigger_runs(&apps, APP);
        let [run] = &runs[..] else {
            panic!("{RUN_AS_TRIGGER}: {runs:?}");
        };
        assert_eq!(run.status, RunStatus::Completed, "{:?}", run.outcome);
        let database = SessionDatabase::open_state(&triggers.state_dir).unwrap();
        let spent = |space| {
            let every_day = 0..u32::MAX.into();
            let spend = database.spaces().spend(&[space].into(), every_day);
            spend.unwrap().tokens
        };
        assert_eq!(
            [home, GENERAL].map(spent),
            [VECTOR_TOKENS + VERDICT_TOKENS, 0]
        );
        println!("{OWN_CONFIG_DONE}");
    }

    fn signed_headers() -> Vec<(String, String)> {
        vec![(HUB_SIGNATURE_HEADER.to_owned(), SOME_SIGNATURE.to_owned())]
    }

    #[test]
    fn a_delivery_finding_no_slot_free_is_asked_to_come_back() {
        let runtime = Runtime::new().unwrap();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let now = Instant::now();
        let mut held: Vec<_> = (0..MAX_DELIVERIES)
            .map(|_| {
                triggers
                    .admit(ROUTE, PUSHED, &signed_headers(), now)
                    .unwrap()
            })
            .collect();

        let refused = triggers
            .admit(ROUTE, PUSHED, &signed_headers(), now)
            .unwrap_err()
            .into_response();

        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(refused.headers().contains_key(RETRY_AFTER));
        let body = runtime
            .block_on(axum::body::to_bytes(refused.into_body(), usize::MAX))
            .unwrap();
        assert_eq!(body, HOOKS_BUSY.as_bytes());
        held.pop();
        assert!(
            triggers
                .admit(ROUTE, PUSHED, &signed_headers(), now)
                .is_ok()
        );
    }

    #[test]
    fn a_route_past_its_rate_is_asked_to_come_back_until_its_window_passes() {
        let runtime = Runtime::new().unwrap();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let now = Instant::now();
        for _ in 0..ROUTE_DELIVERIES {
            drop(
                triggers
                    .admit(ROUTE, PUSHED, &signed_headers(), now)
                    .unwrap(),
            );
        }

        let refused = triggers
            .admit(ROUTE, PUSHED, &signed_headers(), now)
            .unwrap_err()
            .into_response();

        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(refused.headers().contains_key(RETRY_AFTER));
        let body = runtime
            .block_on(axum::body::to_bytes(refused.into_body(), usize::MAX))
            .unwrap();
        assert_eq!(body, ROUTE_LIMITED.as_bytes());
        assert!(
            triggers
                .admit(OTHER_ROUTE, PUSHED, &signed_headers(), now)
                .is_ok()
        );
        assert!(
            triggers
                .admit(ROUTE, PUSHED, &signed_headers(), now + ROUTE_WINDOW)
                .is_ok()
        );
    }

    #[test]
    fn an_unsigned_delivery_is_an_unknown_hook_before_it_counts() {
        let runtime = Runtime::new().unwrap();
        let (_state, triggers) = triggers_without_apps(&runtime);
        let now = Instant::now();

        for _ in 0..=ROUTE_DELIVERIES {
            let refused = triggers.admit(ROUTE, PUSHED, &[], now).unwrap_err();
            assert_eq!(refused, Unadmitted::Unsigned);
            let refused = refused.into_response();
            assert_eq!(refused.status(), StatusCode::NOT_FOUND);
        }

        assert!(
            triggers
                .admit(ROUTE, PUSHED, &signed_headers(), now)
                .is_ok()
        );
    }

    /// A server with the ticker published.
    fn hooked() -> TestServer {
        let server = TestServer::start();
        shared(&server.state_dir)
            .unwrap()
            .publish(&bundle(SOURCE), None, &[])
            .unwrap();
        server
    }

    /// How a test signs a delivery.
    #[derive(Clone, Copy)]
    enum Signing {
        Unsigned,
        /// With the `caudra` scheme, now, for the path it goes to.
        Caudra(&'static str),
        /// With the `caudra` scheme, past the replay window.
        Stale,
        /// With the `caudra` scheme, for another webhook's path.
        ForAnotherWebhook,
        /// With the `github` scheme.
        Hub(&'static str),
    }

    fn deliver(server: &TestServer, path: &str, signing: Signing) -> (StatusCode, String) {
        deliver_at(server, path, signing, SystemTime::now())
    }

    /// Delivers to `path`, signed as `signing` says at `now`.
    fn deliver_at(
        server: &TestServer,
        path: &str,
        signing: Signing,
        now: SystemTime,
    ) -> (StatusCode, String) {
        let now = now.duration_since(UNIX_EPOCH).unwrap();
        let stale = now - Duration::from_millis(REPLAY_WINDOW_MS) - PAST_THE_REPLAY_WINDOW;
        let (now_seconds, stale_seconds) = (now.as_secs(), stale.as_secs());
        let caudra = |secret: &str, seconds: u64, signed_path: &str| {
            let timestamp = seconds.to_string();
            let signature = caudra_signature(
                secret.as_bytes(),
                &timestamp,
                Method::POST.as_str(),
                signed_path,
                BODY.as_bytes(),
            )
            .unwrap();
            vec![(TIMESTAMP_HEADER, timestamp), (SIGNATURE_HEADER, signature)]
        };
        let headers = match signing {
            Signing::Unsigned => Vec::new(),
            Signing::Caudra(secret) => caudra(secret, now_seconds, path),
            Signing::Stale => caudra(SECRET_VALUE, stale_seconds, path),
            Signing::ForAnotherWebhook => caudra(SECRET_VALUE, now_seconds, SIGNED_PATH),
            Signing::Hub(secret) => vec![(
                HUB_SIGNATURE_HEADER,
                hub_signature(secret.as_bytes(), BODY.as_bytes()).unwrap(),
            )],
        };
        let reply = server.send_without_origin(Method::POST, path, |request| {
            headers
                .iter()
                .fold(request.body(BODY), |request, (name, value)| {
                    request.header(*name, value)
                })
        });
        (reply.status, reply.body)
    }

    #[test_case(PUSHED, Signing::Caudra(SECRET_VALUE) ; "caudra_scheme")]
    #[test_case(HUB, Signing::Hub(SECRET_VALUE) ; "github_scheme")]
    fn a_signed_delivery_is_recorded_once_and_its_replay_is_a_duplicate(
        trigger: &str,
        signing: Signing,
    ) {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(
                thread::current().name().unwrap(),
                &[(SECRET_NAME, SECRET_VALUE)],
            );
        }
        let server = hooked();
        let path = format!("/apps/webhooks/{APP}/{trigger}");

        let signed_at = SystemTime::now();
        let (first_status, first) = deliver_at(&server, &path, signing, signed_at);
        let (again_status, again) = deliver_at(&server, &path, signing, signed_at);

        assert_eq!(first_status, StatusCode::ACCEPTED, "{first}");
        assert_eq!(again_status, StatusCode::ACCEPTED, "{again}");
        let first: Value = serde_json::from_str(&first).unwrap();
        let again: Value = serde_json::from_str(&again).unwrap();
        assert_eq!(again["occurrence"], first["occurrence"]);
        assert_eq!(first.get("duplicate"), None);
        assert_eq!(again["duplicate"], true);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_webhook_verifies_with_the_homes_secret() {
        let server = hooked();
        let path = format!("/apps/webhooks/{APP}/{PUSHED}");
        let status = || deliver(&server, &path, Signing::Caudra(SECRET_VALUE)).0;
        assert_eq!(status(), StatusCode::NOT_FOUND);

        move_out_with_secret(&server.state_dir);

        assert_eq!(status(), StatusCode::ACCEPTED);
    }

    #[test]
    fn a_webhook_to_an_app_of_a_paused_space_is_answered_as_skipped() {
        let server = hooked();
        let home = move_out_with_secret(&server.state_dir);
        set_paused(&server.state_dir, home, true);
        let path = format!("/apps/webhooks/{APP}/{PUSHED}");

        let (status, answer) = deliver(&server, &path, Signing::Caudra(SECRET_VALUE));

        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["paused"], true);
    }

    #[test_case("/apps/webhooks/nobody/pushed", Signing::Caudra(SECRET_VALUE) ; "unknown_app")]
    #[test_case("/apps/webhooks/ticker/nothing", Signing::Caudra(SECRET_VALUE) ; "unknown_trigger")]
    #[test_case("/apps/webhooks/ticker/hourly", Signing::Caudra(SECRET_VALUE) ; "schedule")]
    #[test_case("/apps/webhooks/ticker/pushed", Signing::Unsigned ; "unsigned")]
    #[test_case("/apps/webhooks/ticker/pushed", Signing::Caudra(OTHER_SECRET) ; "wrong_secret")]
    #[test_case("/apps/webhooks/ticker/pushed", Signing::Stale ; "stale_timestamp")]
    #[test_case("/apps/webhooks/ticker/pushed", Signing::ForAnotherWebhook ; "signed_for_another_webhook")]
    #[test_case("/apps/webhooks/ticker/pushed", Signing::Hub(SECRET_VALUE) ; "github_signature_on_a_caudra_webhook")]
    #[test_case("/apps/webhooks/ticker/hub", Signing::Caudra(SECRET_VALUE) ; "caudra_signature_on_a_github_webhook")]
    #[test_case(UNDECODABLE_PATH, Signing::Caudra(SECRET_VALUE) ; "undecodable_path")]
    fn every_delivery_turned_away_gets_the_same_404(path: &str, signing: Signing) {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(
                thread::current().name().unwrap(),
                &[(SECRET_NAME, SECRET_VALUE)],
            );
        }
        let server = hooked();

        let (status, body) = deliver(&server, path, signing);

        assert_eq!((status, body.as_str()), (StatusCode::NOT_FOUND, NO_WEBHOOK));
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn the_apps_list_names_each_trigger_and_when_a_schedule_fires_next() {
        let server = hooked();
        let token = server.device_token();

        let reply = server.send(Method::GET, "/api/apps", |request| {
            request.bearer_auth(token)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed: Value = serde_json::from_str(&reply.body).unwrap();
        let triggers = listed["apps"][0]["triggers"].as_array().unwrap();
        let named = |name: &str| {
            triggers
                .iter()
                .find(|trigger| trigger["name"] == name)
                .unwrap()
                .clone()
        };
        let (hourly, pushed) = (named(HOURLY), named(PUSHED));
        assert_eq!(hourly["kind"], SCHEDULE_KIND);
        assert!(hourly["next"].as_u64().unwrap() > now_ms());
        assert_eq!(pushed, json!({ "name": PUSHED, "kind": WEBHOOK_KIND }));
    }

    #[test]
    fn a_fixture_test_answers_a_message_as_the_hub_takes_one() {
        assert_eq!(TEST_MESSAGE_STATUS, STATUS_QUEUED);
    }

    /// The first run of `app` once it finished, waiting for it at most [`HEARING_TIMEOUT`]: a
    /// pass that ends without it wakes the next look.
    fn finished_run(server: &TestServer, apps: &Apps, app: &str) -> RunRecord {
        let mut passes = server.server.triggers().passes.subscribe();
        let finished = async {
            loop {
                if let Some(run) = trigger_runs(apps, app)
                    .into_iter()
                    .find(|run| run.status != RunStatus::Started)
                {
                    return run;
                }
                passes.changed().await.unwrap();
            }
        };
        server
            .server
            .runtime
            .block_on(async { time::timeout(HEARING_TIMEOUT, finished).await })
            .expect(UNFINISHED_RUN)
    }

    #[test_case(InboundPolicy::Accept, StoredInboundPolicy::Accept, true, Some(STATUS_QUEUED), 0 ; "accept_lets_it_in")]
    #[test_case(InboundPolicy::Hold, StoredInboundPolicy::Hold, true, Some(STATUS_HELD), 1 ; "hold_keeps_it_for_the_user")]
    #[test_case(InboundPolicy::Hold, StoredInboundPolicy::Hold, false, None, 0 ; "a_session_that_took_the_name_later_gets_nothing")]
    fn a_handler_messages_the_bound_session_under_its_inbound_policy(
        inbound: InboundPolicy,
        stored: StoredInboundPolicy,
        bound_to_holder: bool,
        status: Option<&str>,
        held: usize,
    ) {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(
                thread::current().name().unwrap(),
                &[(SECRET_NAME, SECRET_VALUE)],
            );
        }
        let peers = private_dir();
        let host = PeerHost::unlinked_in(peers.path().to_owned(), Arc::default()).unwrap();
        let server = TestServer::start_with_access(Access {
            messaging: Messaging {
                host: Some(host.clone()),
                config: Default::default(),
            },
            ..Access::default()
        });
        let session_id = SessionId::generate();
        let recipient = host
            .register_with_controls(
                PeerDescriptor {
                    session_id,
                    name: RECIPIENT.into(),
                    cwd: peers.path().to_owned(),
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound,
                    blocked: false,
                    busy: false,
                },
                &Default::default(),
                Some(StoredPeerControls {
                    handle: Some(RECIPIENT.into()),
                    inbound: Some(stored),
                    ..Default::default()
                }),
            )
            .unwrap();
        recipient.claim_handle().unwrap();
        let apps = shared(&server.state_dir).unwrap();
        let bound = session_binding(
            &Holder {
                name: format!("@{RECIPIENT}"),
                session: if bound_to_holder {
                    session_id
                } else {
                    SessionId::generate()
                }
                .to_string(),
                title: RECIPIENT.to_owned(),
            },
            "",
        );
        apps.publish(&bundle(TELLER_SOURCE), None, &[bound])
            .unwrap();

        let path = format!("/apps/webhooks/{TELLER}/{PUSHED}");
        let (delivered, body) = deliver(&server, &path, Signing::Caudra(SECRET_VALUE));

        assert_eq!(delivered, StatusCode::ACCEPTED, "{body}");
        let run = finished_run(&server, &apps, TELLER);
        let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
        assert_eq!(effects[0]["target"], format!("@{RECIPIENT}"));
        match status {
            Some(status) => {
                assert_eq!(run.status, RunStatus::Completed, "{:?}", run.outcome);
                assert_eq!(effects[0]["status"], status);
            }
            None => {
                assert_eq!(run.status, RunStatus::Failed, "{:?}", run.outcome);
                assert_eq!(effects[0]["error"], json!(FailureKind::Refused));
            }
        }
        assert_eq!(recipient.held().len(), held);
        println!("{OWN_CONFIG_DONE}");
    }
}
