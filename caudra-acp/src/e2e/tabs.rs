//! A host serving a front end's tabs: each tab's session runs in a slot of the host, which its
//! clients see only while the tab publishes it.

use std::future::ready;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caudra_agent::AgentMode;
use caudra_agent::StoredSession;
use caudra_agent::headless::TabRuntime;
use caudra_agent::session::control::{ControlReply, ModeModel, SessionCommand};
use caudra_providers::model::Model;
use caudra_providers::{Message, expand_message};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{
    PermissionMode, SessionDatabase, SessionLease, StoredMode, hold_lease_catalog,
};
use caudra_storage::spaces::GENERAL;
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use smol::{Timer, future};
use tempfile::TempDir;
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, queue, texts_until_reply};
use super::{Client, Host, Reply, is_response, methods, update_kind, updates};
use crate::activity::{ActivityChange, ActivitySink};
use crate::claims::SESSION_CLOSED_METHOD;
use crate::errors::{NOT_SERVED, NOT_SERVED_KIND};
use crate::fork::NO_HANDOFF;
use crate::lifecycle::{META_SPACE, STOP_WITHIN, StartStep};
use crate::listing::{META_FIRST_PROMPT, UNTITLED};
use crate::methods::{MODE_BUILD, MODE_PLAN};
use crate::outbound::{TURN_ENDED_METHOD, TURN_STARTED_METHOD};
use crate::owner::NativeAttachment;
use crate::ownership::NewSessionError;
use crate::policy::{ConnectionPolicy, NEW_SESSIONS_OFF, OUTSIDE_ROOTS};
use crate::prompt_queue::QUEUE_CHANGED;
use crate::server::{ALREADY_OPEN, Open, TabParams};
use crate::tabs::{Publication, TAB_SESSION, TabChannel, TabOpen};
use crate::test_support::{FRAME_TIMEOUT, HeldStarts, OFFLINE_SPEC, SELECTED_SPEC, client_space};
use crate::translate::META_NAMESPACE;
use crate::turn::{DELIVERY_STEER, META_DELIVERY};

const FORKED: &str = "_caudra/session/forked";
const WITHDRAWN: &str = "withdrawn";
const WORKTREE: &str = "/removed/worktree";
const HIDDEN: &str = "a tab's session stays unknown to every client until the tab publishes it";
const SHOWN: &str = "a published tab's session is known to every client";
const NOT_RELEASED: &str = "the tab's lease stays held while its session runs in the host";
const REOPENED: &str = "a closed tab's slot is gone once its close ended";
const NOTHING_AFTER: &str = "a withdrawn client hears nothing of the session after it closed";
const RUNS_ON: &str = "a client closing a tab's session leaves the tab running it";
const OTHERS_STAY: &str = "a client closing a tab's session leaves its other clients attached";
const UNPUBLISHED_ANSWER: &str = "a hub creation answered before its tab was published fails";
const RELEASED_EARLY: &str = "a release ends only once the session let go of its lease";
const STILL_LEASED: &str = "a released session is free to lease once the release ended";
const STORED_UNKNOWN: &str = "a stored session no tab serves answers as one never stored";
const NEVER_ASKED: &str = "a refused session never reaches the front end";
const TAB_MODE: &str = "a client's prompt to a tab's session runs in the tab's mode";
const SWITCH_TOLD_ONCE: &str = "a tab's clients hear each mode the tab switches to once";
const UNATTACHED: &str = "a client a refused load left unattached prompts as a stranger does";
const PLAN_FILE: &str = "plan.md";
const CLIENT_PROMPT: &str = "now rename bar to baz";
const CLIENT_REPLY: &str = "Renamed again.";
const STARTED_AS_IT_CLOSED: &str =
    "a session closed mid-turn must start nothing new and keep its queue for its next open";
const NATIVE_PROMPT_UNSHOWN: &str =
    "a session that is not a tab shows its clients no prompt its native client sends";
const HELD_REPLY: &str = "Renaming";
const TAB_TURN_TOLD: &str =
    "a tab's clients are told once that a turn the tab leads started and ended";
const TAB_TURN_REPLAYED: &str =
    "a client loading mid-turn is told of the turn the tab leads as one attached all along is";
const STEER_JOINED: &str = "a client's steer joins the turn the tab leads";
const TAB_TITLE: &str = "Renaming foo in a tab";
/// How long a release must keep waiting while another process holds the lock every lease takes.
const LOCK_HELD_FOR: Duration = Duration::from_secs(1);

type TabAsk = (TabOpen, Sender<Result<SessionId, NewSessionError>>);

/// A front end that hands each tab a client asks for to the test.
fn front_end() -> (TabChannel, Receiver<TabAsk>) {
    front_end_on(SELECTED_SPEC)
}

/// A front end whose new tabs open on `default` unless the client asks for another model.
fn front_end_on(default: &'static str) -> (TabChannel, Receiver<TabAsk>) {
    let (asks, asked) = flume::unbounded();
    let channel = TabChannel {
        model: Arc::new(move || Box::pin(ready(Ok(Model::from_spec(default).unwrap())))),
        open: Arc::new(move |open| {
            let (reply, answer) = flume::bounded(1);
            let _ = asks.send((open, reply));
            Box::pin(async move {
                answer
                    .recv_async()
                    .await
                    .unwrap_or_else(|_| Err(NewSessionError::Failed(String::new())))
            })
        }),
    };
    (channel, asked)
}

/// A sink keeping the sessions it heard of.
fn activity() -> (Arc<Mutex<Vec<String>>>, ActivitySink) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    let sink: ActivitySink = Arc::new(move |change| {
        if let ActivityChange::Doing(doing) = change {
            sink.lock().unwrap().push(doing.session);
        }
    });
    (heard, sink)
}

/// A tab's session never stored, and the lease the tab holds for it.
fn held(cwd: &Path) -> (StoredSession, Arc<SessionLease>) {
    let session = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
    let lease = Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
    (session, lease)
}

fn attach(
    host: &Host,
    session: &StoredSession,
    lease: &Arc<SessionLease>,
    cwd: &Path,
) -> Result<NativeAttachment, agent_client_protocol_schema::v1::Error> {
    attach_as(host, session, lease, cwd, TabParams::default())
}

fn attach_as(
    host: &Host,
    session: &StoredSession,
    lease: &Arc<SessionLease>,
    cwd: &Path,
    tab: TabParams,
) -> Result<NativeAttachment, agent_client_protocol_schema::v1::Error> {
    smol::block_on(host.host.open_native(
        Open::Attach {
            session: Box::new(session.clone()),
            lease: Arc::clone(lease),
            cwd: cwd.to_path_buf(),
            plan: None,
        },
        tab,
    ))
}

fn publish(host: &Host, id: SessionId) -> Publication {
    publish_in(host, id, AgentMode::Build)
}

fn publish_in(host: &Host, id: SessionId, mode: AgentMode) -> Publication {
    smol::block_on(host.host.publisher().publish(id, mode)).unwrap()
}

/// What every client of `host` knows of `id`: whether the host lists it among its sessions,
/// whether `client` lists it, and how loading it answers.
fn known(host: &Host, client: &mut Client, id: SessionId, cwd: &Path) -> (bool, bool, Value) {
    let hosted = smol::block_on(host.host.sessions())
        .iter()
        .any(|open| open.id == id);
    let list = client.request(methods::SESSION_LIST, json!({}));
    let listed = client.response(list)["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|session| session["sessionId"] == json!(id.to_string()));
    let loaded = client.load(&json!(id.to_string()), cwd).pop().unwrap();
    (hosted, listed, loaded)
}

/// Whether `frame` is the agent saying `text`.
fn said(frame: &Value, text: &str) -> bool {
    update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
        && frame["params"]["update"]["content"]["text"] == text
}

/// The text of every update of `kind` among `frames`.
fn texts(frames: &[Value], kind: &str) -> Vec<Value> {
    frames
        .iter()
        .filter(|frame| update_kind(frame) == Some(kind))
        .map(|frame| frame["params"]["update"]["content"]["text"].clone())
        .collect()
}

/// A tab's session runs in a slot of the host under the tab's own lease: the host leases it
/// no second time, opens it no second time, and shows it to its clients only once published.
#[test]
fn a_tab_session_runs_in_a_host_slot_under_the_tabs_own_lease() {
    super::isolated(|| {
        let (heard, sink) = activity();
        let host = Host::for_tabs(None, Some(sink));
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;

        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let again = attach(&host, &session, &lease, &cwd).err().unwrap();
        let leased_again = SessionLease::acquire(&StateDir::resolve().unwrap(), id).is_ok();
        let (hosted_hidden, listed_hidden, loaded_hidden) = known(&host, &mut client, id, &cwd);
        let reported_hidden = heard.lock().unwrap().contains(&id.to_string());
        let publication = publish(&host, id);
        let (hosted_shown, listed_shown, loaded_shown) = known(&host, &mut client, id, &cwd);
        let reported_shown = heard.lock().unwrap().contains(&id.to_string());
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(again.message, ALREADY_OPEN);
        assert!(!leased_again, "{NOT_RELEASED}");
        assert!(
            !hosted_hidden && !listed_hidden && !reported_hidden,
            "{HIDDEN}"
        );
        assert_eq!(loaded_hidden["error"]["message"], NOT_SERVED, "{HIDDEN}");
        assert!(hosted_shown && listed_shown && reported_shown, "{SHOWN}");
        assert!(
            loaded_shown.get("result").is_some(),
            "{SHOWN}: {loaded_shown}"
        );
    });
}

/// Closing a tab closes the slot its session runs in, so the tab opens it again at once.
#[test]
fn closing_a_tab_stops_its_slot_so_it_opens_again() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);

        let first = attach(&host, &session, &lease, &cwd).unwrap();
        smol::block_on(first.session.unwrap().close());
        let reopened = attach(&host, &session, &lease, &cwd);
        let leased_again = SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).is_ok();
        host.shutdown();

        assert!(reopened.is_ok(), "{REOPENED}: {:?}", reopened.err());
        assert!(!leased_again, "{NOT_RELEASED}");
    });
}

/// A host serving tabs lists a published session by the name it was restored with, beside the
/// prompt it opened with, as a host listing stored sessions does.
#[test_case(TAB_TITLE, TAB_TITLE, true ; "titled")]
#[test_case(" ", UNTITLED, false ; "untitled")]
fn a_published_tab_session_lists_its_title_and_first_prompt(
    title: &str,
    listed: &str,
    dated: bool,
) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (mut session, lease) = held(&cwd);
        session.set_title(title.to_owned());
        for item in expand_message(&Message::user(PROMPT.to_owned()), None) {
            session.push_message(item);
        }
        SessionDatabase::open(&StateDir::resolve().unwrap())
            .unwrap()
            .save(&session, None)
            .unwrap();

        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let publication = publish(&host, session.id);
        let list = client.request(methods::SESSION_LIST, json!({}));
        let response = client.response(list);
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let row = &response["result"]["sessions"][0];
        assert_eq!(row["title"], listed);
        assert_eq!(row["_meta"][META_NAMESPACE][META_FIRST_PROMPT], PROMPT);
        assert_eq!(row["updatedAt"].is_string(), dated);
    });
}

/// A host serving tabs names the space a published session works in, and a list of another space
/// leaves the session out.
#[test]
fn a_published_tab_session_lists_in_its_space() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let space = client_space(&StateDir::resolve().unwrap(), &cwd);
        let (mut session, lease) = held(&cwd);
        session.set_space(Some(space));
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let publication = publish(&host, session.id);

        let [own, other] = [space, GENERAL].map(|asked| {
            let asked = json!({"_meta": {META_NAMESPACE: {META_SPACE: asked}}});
            let list = client.request(methods::SESSION_LIST, asked);
            client.response(list)["result"]["sessions"].take()
        });
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(own[0]["_meta"][META_NAMESPACE][META_SPACE], json!(space));
        assert_eq!(other, json!([]));
    });
}

/// A dropped publication tells each attached client the session closed, withdrawn, and a
/// vacated one names the worktree being removed. Either way the client hears nothing of the
/// turn the tab runs after.
#[test_case(false; "dropped")]
#[test_case(true; "vacated")]
fn a_withdrawn_publication_closes_its_clients_and_nothing_after(vacated: bool) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let publication = publish(&host, id);
        client.load(&json!(id.to_string()), &cwd);

        if vacated {
            publication.vacate(Path::new(WORKTREE));
        } else {
            drop(publication);
        }
        let closing = client.until(|frame| frame["method"] == SESSION_CLOSED_METHOD);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let hosted = smol::block_on(host.host.sessions())
            .iter()
            .any(|open| open.id == id);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();
        let frames = client.rest();

        let closed = &closing.last().unwrap()["params"];
        let reason = if vacated {
            json!({"sessionId": id.to_string(), "worktree": WORKTREE})
        } else {
            json!({"sessionId": id.to_string(), "reason": WITHDRAWN})
        };
        assert_eq!(closed, &reason, "{closing:#?}");
        assert!(
            !frames
                .iter()
                .any(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)),
            "{NOTHING_AFTER}: {frames:#?}"
        );
        assert!(!hosted, "{HIDDEN}");
    });
}

/// A load admitted while the tab published its session, which reads the conversation past the
/// drop of that publication, is refused as a session the host does not serve, even once the tab
/// published it again. The client hears nothing of the turn the tab runs after, and its prompt
/// is refused as a stranger's.
#[test_case(false; "dropped")]
#[test_case(true; "republished")]
fn a_load_reading_past_a_dropped_publication_attaches_nothing(republished: bool) {
    super::isolated(|| {
        let mut holding = None;
        let host = Host::for_tabs_with(None, None, STOP_WITHIN, |params| {
            holding = Some(HeldStarts::hold(params, |_, step| {
                step == StartStep::ReadingHistory
            }));
        });
        let starts = holding.expect("the host was given its params");
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let publication = publish(&host, id);
        let load = client.request(
            methods::SESSION_LOAD,
            json!({"sessionId": id.to_string(), "cwd": cwd, "mcpServers": []}),
        );

        let reading = starts.next();
        drop(publication);
        let republication = republished.then(|| publish(&host, id));
        drop(reading);
        let answer = client.response(load);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let sid = json!(id.to_string());
        let prompted = client.prompt(&sid, CLIENT_PROMPT);
        script.reply(Reply::Text(CLIENT_REPLY));
        let mut frames = client.until_response(prompted);
        let prompted = frames.pop().unwrap();
        let mut stranger = host.connect();
        let stranger_prompted = stranger.prompt(&sid, CLIENT_PROMPT);
        let stranger_prompted = stranger.response(stranger_prompted);
        drop(republication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();
        frames.extend(client.rest());

        assert_eq!(answer["error"]["message"], NOT_SERVED, "{HIDDEN}: {answer}");
        assert_eq!(answer["error"]["data"]["kind"], NOT_SERVED_KIND);
        assert!(prompted.get("result").is_none(), "{UNATTACHED}: {prompted}");
        assert_eq!(
            prompted["error"], stranger_prompted["error"],
            "{UNATTACHED}"
        );
        assert!(
            !frames
                .iter()
                .any(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)),
            "{NOTHING_AFTER}: {frames:#?}"
        );
    });
}

/// A client closing a tab's session withdraws it from that client alone: the tab runs on, its
/// other clients stay attached and keep it listed, and a client cannot delete it.
#[test]
fn a_client_closing_a_tab_session_leaves_the_tab_running_it() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;
        let sid = json!(id.to_string());
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let _publication = publish(&host, id);
        let mut other = host.connect();
        client.load(&sid, &cwd);
        other.load(&sid, &cwd);

        let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
        let closing = client.until_response(close);
        let list = other.request(methods::SESSION_LIST, json!({}));
        let listed = other.response(list)["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["sessionId"] == sid);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        let ran = texts_until_reply(
            &attachment.events,
            &mut attachment.events.snapshot.sequence.clone(),
        );
        let heard = other.until(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK));
        client.load(&sid, &cwd);
        let delete = client.request(methods::SESSION_DELETE, json!({"sessionId": sid}));
        let deleted = client.response(delete);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert!(listed, "{RUNS_ON}");
        assert!(
            !heard
                .iter()
                .any(|frame| frame["method"] == SESSION_CLOSED_METHOD),
            "{OTHERS_STAY}: {heard:#?}"
        );
        assert!(
            closing
                .iter()
                .any(|frame| frame["method"] == SESSION_CLOSED_METHOD
                    && frame["params"]["reason"] == WITHDRAWN),
            "{closing:#?}"
        );
        assert!(
            closing.last().unwrap().get("result").is_some(),
            "{closing:#?}"
        );
        assert_eq!(deleted["error"]["message"], TAB_SESSION);
        assert_eq!(ran, [REPLY], "{RUNS_ON}");
    });
}

/// A client's prompt to a published tab's session runs in the mode the tab published it in,
/// or in the one the tab switched to since.
#[test_case(true, None; "published_in_plan")]
#[test_case(false, Some(true); "switched_to_plan")]
#[test_case(true, Some(false); "switched_to_build")]
fn a_client_prompt_runs_in_the_tabs_mode(published: bool, switched: Option<bool>) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;
        let sid = json!(id.to_string());
        let mode = |planning| {
            if planning {
                AgentMode::Plan(cwd.join(PLAN_FILE))
            } else {
                AgentMode::Build
            }
        };
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let mut publication = publish_in(&host, id, mode(published));
        if let Some(planning) = switched {
            publication.follow_mode(mode(planning));
        }
        client.load(&sid, &cwd);

        let prompt = client.prompt(&sid, PROMPT);
        script.reply(Reply::Text(REPLY));
        let answered = client.response(prompt);
        let ran = AgentMode::clone(&attachment.reads.shares.execution_mode.load());
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert!(answered.get("result").is_some(), "{answered}");
        assert_eq!(ran, mode(switched.unwrap_or(published)), "{TAB_MODE}");
    });
}

/// Switches the tab to Plan, or back to Build, as its toggle does: the tab's runtime selects
/// the mode, and the tab follows it.
fn toggle(attachment: &NativeAttachment, publication: &mut Publication, cwd: &Path, plan: bool) {
    let (mode, stored) = if plan {
        (AgentMode::Plan(cwd.join(PLAN_FILE)), StoredMode::Plan)
    } else {
        (AgentMode::Build, StoredMode::Build)
    };
    let (reply, selected) = ControlReply::channel();
    attachment
        .control
        .request(
            SessionCommand::SetMode {
                mode: stored,
                plan: mode.plan_target(),
                model: ModeModel::Kept,
                reply,
            }
            .into(),
        )
        .unwrap();
    selected.recv_timeout(FRAME_TIMEOUT).unwrap().unwrap();
    publication.follow_mode(mode);
}

/// The mode `frame` tells a client the session switched to.
fn told_mode(frame: &Value) -> Option<&str> {
    (update_kind(frame) == Some(updates::CURRENT_MODE))
        .then(|| frame["params"]["update"]["currentModeId"].as_str())
        .flatten()
}

/// Each switch of a published tab reaches its clients once, as the mode the tab's runtime
/// selected.
#[test]
fn a_tab_switch_tells_its_clients_the_mode_once() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let sid = json!(session.id.to_string());
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let mut publication = publish(&host, session.id);
        client.load(&sid, &cwd);

        toggle(&attachment, &mut publication, &cwd, true);
        toggle(&attachment, &mut publication, &cwd, false);
        let frames = client.until(|frame| told_mode(frame) == Some(MODE_BUILD));
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let told: Vec<&str> = frames.iter().filter_map(told_mode).collect();
        assert_eq!(told, [MODE_PLAN, MODE_BUILD], "{SWITCH_TOLD_ONCE}");
    });
}

/// A hub's new session opens as a tab of the front end, and the hub's client is answered from
/// the tab's published slot, attached to it. A tab answered before it was published fails.
#[test_case(true; "published")]
#[test_case(false; "answered_unpublished")]
fn a_hub_new_session_attaches_the_caller_to_the_tab_it_opened(published: bool) {
    super::isolated(|| {
        let (channel, asked) = front_end();
        let host = Host::for_tabs(Some(channel), None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);

        let new = client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
        let (TabOpen::New(request), reply) = asked.recv_timeout(FRAME_TIMEOUT).unwrap() else {
            panic!("the hub's new session reaches the front end as a new tab");
        };
        let mut session = StoredSession::new(&request.model.spec(), &cwd.to_string_lossy());
        session.id = request.session.id();
        let lease =
            Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let publication = published.then(|| publish(&host, session.id));
        reply.send(Ok(session.id)).unwrap();
        let answered = client.response(new);
        let turn = published.then(|| {
            let prompt = client.prompt(&json!(session.id.to_string()), PROMPT);
            script.reply(Reply::Text(REPLY));
            client.until_response(prompt)
        });
        drop(publication);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        if !published {
            assert!(
                answered.get("error").is_some(),
                "{UNPUBLISHED_ANSWER}: {answered}"
            );
            return;
        }
        assert_eq!(
            answered["result"]["sessionId"],
            json!(session.id.to_string())
        );
        let turn = turn.unwrap();
        assert!(
            turn.iter()
                .any(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)),
            "{turn:#?}"
        );
    });
}

/// A client's fork of a tab's session opens as a tab of the front end. The client hears the
/// fork offer, the fork asking to be loaded, and the parent's clients hear of the fork.
#[test]
fn a_tab_fork_answers_the_offer_and_tells_the_parents_clients() {
    super::isolated(|| {
        let (channel, asked) = front_end();
        let host = Host::for_tabs(Some(channel), None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (parent, lease) = held(&cwd);
        let sid = json!(parent.id.to_string());
        let attachment = attach(&host, &parent, &lease, &cwd).unwrap();
        let _publication = publish(&host, parent.id);
        client.load(&sid, &cwd);
        let prompt = client.prompt(&sid, PROMPT);
        script.reply(Reply::Text(REPLY));
        client.until_response(prompt);

        let fork = client.request(
            methods::SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        let (TabOpen::Fork(forked), reply) = asked.recv_timeout(FRAME_TIMEOUT).unwrap() else {
            panic!("a client's fork reaches the front end as a forked tab");
        };
        let fork_id = forked.session.id;
        let fork_tab = attach(&host, &forked.session, &forked.lease, &cwd).unwrap();
        let fork_publication = publish(&host, fork_id);
        reply.send(Ok(fork_id)).unwrap();
        let frames = client.until_response(fork);
        drop(fork_publication);
        smol::block_on(fork_tab.session.unwrap().close());
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let answered = frames.last().unwrap();
        assert!(is_response(answered, fork));
        assert_eq!(answered["result"]["sessionId"], json!(fork_id.to_string()));
        assert_eq!(
            answered["result"]["_meta"][META_NAMESPACE]["fork"]["loadRequired"], true,
            "{answered}"
        );
        let told = frames
            .iter()
            .find(|frame| frame["method"] == FORKED)
            .unwrap_or_else(|| panic!("{frames:#?}"));
        assert_eq!(told["params"]["sessionId"], sid);
        assert_eq!(told["params"]["forkSessionId"], json!(fork_id.to_string()));
    });
}

/// A hub's policy letting it start sessions in `cwd`, in at most `cap`.
fn policy_in(cwd: &Path, cap: PermissionMode) -> Arc<Mutex<ConnectionPolicy>> {
    Arc::new(Mutex::new(ConnectionPolicy {
        allow_new_sessions: true,
        roots: vec![cwd.canonicalize().unwrap()],
        max_permission_mode: cap,
    }))
}

/// Holds `policy` to whether it lets the hub start sessions, and in the directory it may.
fn tighten(policy: &Mutex<ConnectionPolicy>, allow_new_sessions: bool, inside_root: bool) {
    let mut policy = policy.lock().unwrap();
    policy.allow_new_sessions = allow_new_sessions;
    if !inside_root {
        policy.roots = vec![TempDir::new().unwrap().path().to_path_buf()];
    }
}

/// A session the host serves no tab for is unknown to a client whether it was stored or
/// never existed, and asking for it leaves the stored one as it was.
#[test_case(methods::SESSION_LOAD; "load")]
#[test_case(methods::SESSION_RESUME; "resume")]
#[test_case(methods::SESSION_FORK; "fork")]
#[test_case(methods::SESSION_DELETE; "delete")]
fn a_stored_session_no_tab_serves_is_as_unknown_as_one_never_stored(method: &str) {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let stored = StoredSession::new(SELECTED_SPEC, &cwd.to_string_lossy());
        SessionDatabase::open(&storage)
            .unwrap()
            .save(&stored, None)
            .unwrap();

        let answers = [stored.id, SessionId::generate()].map(|id| {
            let asked = client.request(
                method,
                json!({"sessionId": id.to_string(), "cwd": cwd, "mcpServers": []}),
            );
            client.response(asked)["error"].clone()
        });
        let hosted = smol::block_on(host.host.sessions()).len();
        host.shutdown();

        assert_eq!(answers[0], answers[1], "{STORED_UNKNOWN}");
        assert_eq!(answers[0]["message"], NOT_SERVED, "{STORED_UNKNOWN}");
        assert_eq!(answers[0]["data"]["kind"], NOT_SERVED_KIND);
        assert_eq!(hosted, 0);
        let kept: StoredSession = SessionDatabase::open(&storage)
            .unwrap()
            .load(stored.id)
            .unwrap();
        assert_eq!(kept.id, stored.id);
    });
}

/// A hub's new session that its policy refuses, or that no front end could open, is refused
/// with why before any front end hears of it.
#[test_case(true, false, true, NEW_SESSIONS_OFF; "new_sessions_off")]
#[test_case(true, true, false, OUTSIDE_ROOTS; "outside_every_root")]
#[test_case(false, true, true, NEW_SESSIONS_OFF; "no_front_end")]
fn a_refused_hub_new_session_never_reaches_the_front_end(
    with_front_end: bool,
    allow_new_sessions: bool,
    inside_root: bool,
    reason: &str,
) {
    super::isolated(|| {
        let (channel, asked) = front_end();
        let host = Host::for_tabs(with_front_end.then_some(channel), None);
        let (cwd, _script) = host.connect().project(PROJECT);
        let policy = policy_in(&cwd, PermissionMode::Ask);
        let mut client = host.connect_under(&policy);
        tighten(&policy, allow_new_sessions, inside_root);

        let new = client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
        let refused = client.response(new);
        let hosted = smol::block_on(host.host.sessions()).len();
        host.shutdown();

        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(message.ends_with(reason), "{refused}");
        assert!(asked.is_empty(), "{NEVER_ASKED}");
        assert_eq!(hosted, 0);
    });
}

/// A hub's new session reaches the front end on the model the hub asked for, else on the
/// front end's own, and under the permission cap the hub's policy sets.
#[test_case(None, OFFLINE_SPEC; "front_ends_default")]
#[test_case(Some(SELECTED_SPEC), SELECTED_SPEC; "asked_for")]
fn a_hub_new_session_reaches_the_front_end_capped_on_its_model(
    requested: Option<&str>,
    opened: &str,
) {
    super::isolated(|| {
        let (channel, asked) = front_end_on(OFFLINE_SPEC);
        let host = Host::for_tabs(Some(channel), None);
        let (cwd, _script) = host.connect().project(PROJECT);
        let policy = policy_in(&cwd, PermissionMode::Ask);
        let mut client = host.connect_under(&policy);
        let mut params = json!({"cwd": cwd, "mcpServers": []});
        if let Some(model) = requested {
            params["_meta"][META_NAMESPACE]["model"] = json!(model);
        }

        let new = client.request(methods::SESSION_NEW, params);
        let (TabOpen::New(request), reply) = asked.recv_timeout(FRAME_TIMEOUT).unwrap() else {
            panic!("the hub's new session reaches the front end as a new tab");
        };
        reply
            .send(Err(NewSessionError::Failed(String::new())))
            .unwrap();
        client.response(new);
        host.shutdown();

        assert_eq!(request.model.spec(), opened);
        assert_eq!(request.max_permission_mode, Some(PermissionMode::Ask));
    });
}

/// A client's fork of a tab's session that its policy refuses, or that no front end could
/// open, is refused with why before any front end hears of it.
#[test_case(true, false, true, NEW_SESSIONS_OFF; "new_sessions_off")]
#[test_case(true, true, false, OUTSIDE_ROOTS; "outside_every_root")]
#[test_case(false, true, true, NO_HANDOFF; "no_front_end")]
fn a_refused_tab_fork_never_reaches_the_front_end(
    with_front_end: bool,
    allow_new_sessions: bool,
    inside_root: bool,
    reason: &str,
) {
    super::isolated(|| {
        let (channel, asked) = front_end();
        let host = Host::for_tabs(with_front_end.then_some(channel), None);
        let (cwd, _script) = host.connect().project(PROJECT);
        let policy = policy_in(&cwd, PermissionMode::Ask);
        let mut client = host.connect_under(&policy);
        let (parent, lease) = held(&cwd);
        let sid = json!(parent.id.to_string());
        let attachment = attach(&host, &parent, &lease, &cwd).unwrap();
        let _publication = publish(&host, parent.id);
        client.load(&sid, &cwd);
        tighten(&policy, allow_new_sessions, inside_root);

        let fork = client.request(
            methods::SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        let refused = client.response(fork);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(message.ends_with(reason), "{refused}");
        assert!(asked.is_empty(), "{NEVER_ASKED}");
    });
}

/// A client's fork of a tab's session reaches the front end in the parent's permission mode,
/// lowered to the cap the client's policy sets.
#[test_case(PermissionMode::Yolo, PermissionMode::Auto; "lowered_to_the_cap")]
#[test_case(PermissionMode::Ask, PermissionMode::Ask; "kept_below_the_cap")]
fn a_tab_fork_reaches_the_front_end_capped(parent_mode: PermissionMode, expected: PermissionMode) {
    super::isolated(|| {
        let (channel, asked) = front_end();
        let host = Host::for_tabs(Some(channel), None);
        let (cwd, _script) = host.connect().project(PROJECT);
        let policy = policy_in(&cwd, PermissionMode::Auto);
        let mut client = host.connect_under(&policy);
        let (mut parent, lease) = held(&cwd);
        parent.meta.permission_mode = Some(parent_mode);
        let sid = json!(parent.id.to_string());
        let attachment = attach(&host, &parent, &lease, &cwd).unwrap();
        let _publication = publish(&host, parent.id);
        client.load(&sid, &cwd);

        let fork = client.request(
            methods::SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        let (TabOpen::Fork(forked), reply) = asked.recv_timeout(FRAME_TIMEOUT).unwrap() else {
            panic!("a client's fork reaches the front end as a forked tab");
        };
        reply
            .send(Err(NewSessionError::Failed(String::new())))
            .unwrap();
        client.response(fork);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(forked.session.meta.permission_mode, Some(expected));
    });
}

/// A client attached to a tab's session hears each prompt once, whether the tab sent it itself
/// or another client did.
#[test]
fn a_tabs_clients_hear_each_prompt_once_whoever_sent_it() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let sid = json!(session.id.to_string());
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let _publication = publish(&host, session.id);
        let mut watcher = host.connect();
        watcher.load(&sid, &cwd);
        client.load(&sid, &cwd);

        let prompt = client.prompt(&sid, CLIENT_PROMPT);
        script.reply(Reply::Text(CLIENT_REPLY));
        client.until_response(prompt);
        let mut heard = watcher.until(|frame| said(frame, CLIENT_REPLY));
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        heard.extend(watcher.until(|frame| said(frame, REPLY)));
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(
            texts(&heard, updates::USER_MESSAGE_CHUNK),
            [CLIENT_PROMPT, PROMPT],
            "{heard:#?}"
        );
    });
}

/// A session the host runs for a native client that is not a tab shows its ACP clients the turn
/// of a prompt that native client sends, but not the prompt itself.
#[test]
fn a_natively_opened_session_shows_its_clients_no_prompt_its_native_client_sends() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let attachment = smol::block_on(host.host.open_native(
            Open::New {
                cwd: cwd.clone(),
                space: GENERAL,
            },
            TabParams::default(),
        ))
        .unwrap();
        let sid = json!(attachment.events.snapshot.session_id.unwrap().to_string());
        client.reopen(methods::SESSION_RESUME, &sid, &cwd);

        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        let heard = client.until(|frame| said(frame, REPLY));
        host.shutdown();

        assert!(
            texts(&heard, updates::USER_MESSAGE_CHUNK).is_empty(),
            "{NATIVE_PROMPT_UNSHOWN}: {heard:#?}"
        );
    });
}

/// A tab releasing its session for another process waits until the session has stopped and let
/// go of its share of the lease, which waits on the lock every lease takes, so the session is
/// free to lease once the release ends, even once the session took longer to stop than the
/// host gives it.
#[test_case(STOP_WITHIN; "slot")]
#[test_case(Duration::ZERO; "slot_past_its_stop_time")]
fn a_released_tab_session_lets_go_of_its_lease_before_the_release_ends(within: Duration) {
    super::isolated(|| {
        let host = Host::for_tabs_with(None, None, within, |_| {});
        let client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let storage = StateDir::resolve().unwrap();
        let (session, lease) = held(&cwd);
        let NativeAttachment { session: tab, .. } = attach(&host, &session, &lease, &cwd).unwrap();
        drop(lease);

        let catalog = hold_lease_catalog(&storage).unwrap();
        let mut releasing = smol::spawn(tab.unwrap().release());
        let ended_while_locked = smol::block_on(future::or(
            async {
                (&mut releasing).await;
                true
            },
            async {
                Timer::after(LOCK_HELD_FOR).await;
                false
            },
        ));
        assert!(!ended_while_locked, "{RELEASED_EARLY}");
        drop(catalog);
        smol::block_on(releasing);
        let leased_again = SessionLease::acquire(&storage, session.id).is_ok();
        host.shutdown();

        assert!(leased_again, "{STILL_LEASED}");
    });
}

/// A client loading a tab's session is shown the conversation the tab's runtime wrote, as
/// any session the host runs shows its own. A client attached before hearing the reply shows
/// the host has taken in the run before the load.
#[test]
fn a_tab_load_replays_the_conversation_its_runtime_wrote() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let id = session.id;
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let _publication = publish(&host, id);
        let mut watcher = host.connect();
        watcher.load(&json!(id.to_string()), &cwd);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.reply(Reply::Text(REPLY));
        watcher.until(|frame| said(frame, REPLY));

        let loaded = client.load(&json!(id.to_string()), &cwd);
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        assert_eq!(
            texts(&loaded, updates::USER_MESSAGE_CHUNK),
            [PROMPT],
            "{loaded:#?}"
        );
        assert_eq!(
            texts(&loaded, updates::AGENT_MESSAGE_CHUNK),
            [REPLY],
            "{loaded:#?}"
        );
    });
}

/// A tab closing its session mid-turn, with a prompt waiting behind the turn, starts nothing
/// new: the stop fences the queue before its cancel ends the turn, so the session claims
/// nothing after it. The close ends within the host's stop budget, the host stops cleanly, and
/// the prompt waits in the session's queue when the tab opens it again. The session runs
/// without background tasks, as a TUI's does with them off, so nothing but the fence keeps the
/// turn's end from claiming the prompt before it sees the session closed.
#[test]
fn a_tab_session_closed_mid_turn_keeps_the_prompt_behind_it_for_its_next_open() {
    super::isolated(|| {
        let without_background = || TabParams {
            runtime: TabRuntime {
                without_background: true,
                ..TabRuntime::default()
            },
            ..TabParams::default()
        };
        let host = Host::for_tabs(None, None);
        let client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (session, lease) = held(&cwd);
        let mut attachment =
            attach_as(&host, &session, &lease, &cwd, without_background()).unwrap();
        drop(lease);
        queue(&attachment, PROMPT, AgentMode::Build);
        script.requested();
        queue(&attachment, CLIENT_PROMPT, AgentMode::Build);
        let tab = attachment.session.take().unwrap();
        drop(attachment);

        let closed = smol::block_on(future::or(
            async {
                tab.release().await;
                true
            },
            async {
                Timer::after(STOP_WITHIN).await;
                false
            },
        ));
        let started = script.requests.try_recv().is_ok();
        assert!(closed && !started, "{STARTED_AS_IT_CLOSED}");
        let stored = StoredSession::load(session.id, &StateDir::resolve().unwrap()).unwrap();
        let lease =
            Arc::new(SessionLease::acquire(&StateDir::resolve().unwrap(), session.id).unwrap());
        let reopened = attach_as(&host, &stored, &lease, &cwd, without_background()).unwrap();
        let kept: Vec<String> = reopened
            .reads
            .queue
            .entries()
            .into_iter()
            .map(|entry| entry.summary)
            .collect();
        smol::block_on(reopened.session.unwrap().close());
        drop(lease);
        host.shutdown();

        assert_eq!(kept, [CLIENT_PROMPT], "{STARTED_AS_IT_CLOSED}");
    });
}

/// R-CTURN: a turn a tab leads with its own prompt is told to the tab's clients, to one that
/// loads mid-turn too, and a client's steer joins that turn rather than starting one of its own.
#[test]
fn a_turn_a_tab_leads_is_told_to_its_clients_and_a_steer_joins_it() {
    super::isolated(|| {
        let host = Host::for_tabs(None, None);
        let mut watcher = host.connect();
        let (cwd, script) = watcher.project(PROJECT);
        let (session, lease) = held(&cwd);
        let sid = json!(session.id.to_string());
        let attachment = attach(&host, &session, &lease, &cwd).unwrap();
        let _publication = publish(&host, session.id);
        watcher.load(&sid, &cwd);
        let (release, released) = flume::bounded(1);
        script.reply(Reply::HeldText {
            prefix: HELD_REPLY,
            suffix: REPLY,
            release: released,
        });
        script.reply(Reply::Text(CLIENT_REPLY));

        queue(&attachment, PROMPT, AgentMode::Build);
        let mut watched = watcher.until(|frame| said(frame, HELD_REPLY));
        let turn = watched
            .iter()
            .find(|frame| frame["method"] == TURN_STARTED_METHOD)
            .map(|frame| frame["params"]["promptId"].clone())
            .unwrap_or_else(|| panic!("{TAB_TURN_TOLD}: {watched:#?}"));
        let mut late = host.connect();
        let loaded = late.load(&sid, &cwd);
        let mut params = super::prompt_params(&sid, CLIENT_PROMPT);
        params["_meta"] = json!({META_NAMESPACE: {META_DELIVERY: DELIVERY_STEER}});
        let steer = late.request(methods::SESSION_PROMPT, params);
        let mut seen = late.until(|frame| {
            frame["method"] == QUEUE_CHANGED && frame.to_string().contains(CLIENT_PROMPT)
        });
        release.send(()).unwrap();
        seen.extend(late.until_response(steer));
        seen.extend(late.until(|frame| frame["method"] == TURN_ENDED_METHOD));
        watched.extend(watcher.until(|frame| frame["method"] == TURN_ENDED_METHOD));
        smol::block_on(attachment.session.unwrap().close());
        host.shutdown();

        let started = (json!(TURN_STARTED_METHOD), turn.clone());
        let ended = (json!(TURN_ENDED_METHOD), turn);
        assert_eq!(
            turn_notices(&watched),
            [started.clone(), ended.clone()],
            "{TAB_TURN_TOLD}: {watched:#?}"
        );
        assert_eq!(
            turn_notices(&loaded),
            [started],
            "{TAB_TURN_REPLAYED}: {loaded:#?}"
        );
        assert_eq!(turn_notices(&seen), [ended], "{STEER_JOINED}: {seen:#?}");
        assert!(
            said_before_end(&watched, CLIENT_REPLY),
            "{STEER_JOINED}: {watched:#?}"
        );
    });
}

/// The method and prompt id of each turn notice among `frames`.
fn turn_notices(frames: &[Value]) -> Vec<(Value, Value)> {
    frames
        .iter()
        .filter(|frame| {
            frame["method"] == TURN_STARTED_METHOD || frame["method"] == TURN_ENDED_METHOD
        })
        .map(|frame| (frame["method"].clone(), frame["params"]["promptId"].clone()))
        .collect()
}

/// Whether the agent said `text` before the turn among `frames` ended.
fn said_before_end(frames: &[Value], text: &str) -> bool {
    frames
        .iter()
        .take_while(|frame| frame["method"] != TURN_ENDED_METHOD)
        .any(|frame| said(frame, text))
}
