//! A host serving a front end's tabs: each tab's session runs in a slot of the host, which its
//! clients see only while the tab publishes it.

use std::future::ready;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caudra_agent::AgentMode;
use caudra_agent::StoredSession;
use caudra_providers::model::Model;
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{SessionLease, hold_lease_catalog};
use flume::{Receiver, Sender};
use serde_json::{Value, json};
use smol::{Timer, future};
use test_case::test_case;

use super::native::{PROJECT, PROMPT, REPLY, queue, texts_until_reply};
use super::{Client, Host, Reply, is_response, methods, update_kind, updates};
use crate::activity::{ActivityChange, ActivitySink};
use crate::adopting::NewSessionError;
use crate::claims::SESSION_CLOSED_METHOD;
use crate::errors::NOT_SERVED;
use crate::owner::NativeAttachment;
use crate::server::{ALREADY_OPEN, Open, TabParams};
use crate::tabs::{Publication, TAB_SESSION, TabChannel, TabOpen};
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC};
use crate::translate::META_NAMESPACE;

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
const TAB_MODE: &str = "a client's prompt to a tab's session runs in the tab's mode";
const PLAN_FILE: &str = "plan.md";
/// How long a release must keep waiting while another process holds the lock every lease takes.
const LOCK_HELD_FOR: Duration = Duration::from_secs(1);

type TabAsk = (TabOpen, Sender<Result<CaudraId, NewSessionError>>);

/// A front end that hands each tab a client asks for to the test.
fn front_end() -> (TabChannel, Receiver<TabAsk>) {
    let (asks, asked) = flume::unbounded();
    let channel = TabChannel {
        model: Arc::new(|| Box::pin(ready(Ok(Model::from_spec(SELECTED_SPEC).unwrap())))),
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
    smol::block_on(host.host.open_native(
        Open::Attach {
            session: Box::new(session.clone()),
            lease: Arc::clone(lease),
            cwd: cwd.to_path_buf(),
            plan: None,
        },
        TabParams::default(),
    ))
}

fn publish(host: &Host, id: CaudraId) -> Publication {
    publish_in(host, id, AgentMode::Build)
}

fn publish_in(host: &Host, id: CaudraId, mode: AgentMode) -> Publication {
    smol::block_on(host.host.publisher().publish(id, mode)).unwrap()
}

/// What every client of `host` knows of `id`: whether the host lists it among its sessions,
/// whether `client` lists it, and how loading it answers.
fn known(host: &Host, client: &mut Client, id: CaudraId, cwd: &Path) -> (bool, bool, Value) {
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

/// A tab releasing its session for another process waits until the session has stopped and let
/// go of its share of the lease, which waits on the lock every lease takes, so the session is
/// free to lease once the release ends. Whether the host runs it in a slot or the tab attached
/// it.
#[test_case(true; "slot")]
#[test_case(false; "attached")]
fn a_released_tab_session_lets_go_of_its_lease_before_the_release_ends(slot: bool) {
    super::isolated(|| {
        let host = if slot {
            Host::for_tabs(None, None)
        } else {
            Host::start()
        };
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
        drop(catalog);
        smol::block_on(releasing);
        let leased_again = SessionLease::acquire(&storage, session.id).is_ok();
        host.shutdown();

        assert!(!ended_while_locked, "{RELEASED_EARLY}");
        assert!(leased_again, "{STILL_LEASED}");
    });
}
