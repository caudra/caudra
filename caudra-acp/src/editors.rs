//! `_caudra/editor/save`: before an agent `drawing` or `sheet` call reads or writes a file, every
//! attached connection that announced `caudra/editorSaves` is asked to save the edits its editors
//! of the file hold, and the call waits until each answered, for as long as
//! [`EDITOR_SAVE_WAIT`](caudra_agent::code::editors::EDITOR_SAVE_WAIT) at most.

use std::collections::BTreeSet;
use std::future;

use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::code::editors::{EditorHost, SaveRequest};
use caudra_agent::mcp::transport::BoxFuture;
use serde_json::json;

use crate::locked;
use crate::outbound::{ConnectionId, Outbound, PendingState, next_request_id};

pub(crate) const EDITOR_SAVE: &str = "_caudra/editor/save";
/// The client `_meta` flag of a client whose editors save when asked.
pub(crate) const CLIENT_EDITOR_SAVES: &str = "caudra/editorSaves";

/// The connections a save request still waits on, and the call waiting, which hears once none is
/// left or the request is dropped.
pub(crate) struct EditorSave {
    waiting: BTreeSet<ConnectionId>,
    _done: flume::Sender<()>,
}

/// Keeps the editors of session `sid` reachable through the connections `outbound` reaches, for
/// as long as the host lives.
pub(crate) fn host(
    sid: &SessionId,
    outbound: Outbound,
    pending: PendingState,
) -> Option<EditorHost> {
    let session = sid.0.parse().ok()?;
    let sid = sid.clone();
    Some(EditorHost::new(session, move |request| {
        ask(&outbound, &pending, &sid, &request)
    }))
}

/// Asks every connection that shows files in editors to save the files `request` names, and
/// answers once each answered. The request is registered before it is sent, so no answer can race
/// past it.
fn ask(
    outbound: &Outbound,
    pending: &PendingState,
    sid: &SessionId,
    request: &SaveRequest,
) -> BoxFuture<'static, ()> {
    let id = next_request_id();
    let mut owed = locked(pending);
    let SaveRequest { paths, named, file } = request;
    let params = json!({ "sessionId": sid, "paths": paths, "named": named, "file": file });
    let waiting = outbound.ask_editors(id, params);
    if waiting.is_empty() {
        return Box::pin(future::ready(()));
    }
    let (done, answered) = flume::bounded(0);
    owed.editor_saves.insert(
        id,
        EditorSave {
            waiting,
            _done: done,
        },
    );
    drop(owed);
    let forget = Forget {
        pending: pending.clone(),
        id,
    };
    Box::pin(async move {
        let _forget = forget;
        let _ = answered.recv_async().await;
    })
}

/// Takes `from`'s answer to request `id`, whether it saved or not. False where `id` is no save
/// request a call waits on.
pub(crate) fn answered(pending: &PendingState, id: i64, from: ConnectionId) -> bool {
    let mut owed = locked(pending);
    let Some(save) = owed.editor_saves.get_mut(&id) else {
        return false;
    };
    save.waiting.remove(&from);
    if save.waiting.is_empty() {
        owed.editor_saves.remove(&id);
    }
    true
}

/// Drops a save request once its call stops waiting, as when the wait ran out.
struct Forget {
    pending: PendingState,
    id: i64,
}

impl Drop for Forget {
    fn drop(&mut self) {
        locked(&self.pending).editor_saves.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_agent::code::editors::saved;
    use caudra_storage::id::SessionRef;
    use flume::Receiver;
    use futures::FutureExt;
    use serde_json::Value;

    use super::*;
    use crate::outbound::{AskCaps, Frame};
    use crate::test_support::TestServer;

    const DRAWING: &str = "/project/plan.excalidraw";
    const LINK: &str = "/project/link.excalidraw";
    const WAITS: &str = "the call goes on before every editor answered";

    fn request() -> SaveRequest {
        SaveRequest {
            paths: vec![PathBuf::from(DRAWING), PathBuf::from(LINK)],
            named: PathBuf::from(LINK),
            file: PathBuf::from(DRAWING),
        }
    }

    fn connection(editors: bool) -> (ConnectionId, Outbound, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, usize::MAX, usize::MAX);
        outbound.renders(&AskCaps {
            editor_saves: editors,
            ..AskCaps::default()
        });
        (id, outbound, frames.queue)
    }

    fn requests(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == EDITOR_SAVE)
            .collect()
    }

    struct Session {
        reference: SessionRef,
        outbound: Outbound,
        pending: PendingState,
        _host: EditorHost,
    }

    fn session(opener: &Outbound, others: &[&Outbound]) -> Session {
        let reference = SessionRef::generate();
        let outbound = opener.session();
        for other in others {
            outbound.join(other);
        }
        let pending = PendingState::default();
        let sid = SessionId::from(reference.to_string());
        let host = host(&sid, outbound.clone(), pending.clone()).expect("a session id");
        Session {
            reference,
            outbound,
            pending,
            _host: host,
        }
    }

    #[test]
    fn a_call_waits_for_every_connection_that_shows_editors() {
        let (first, first_out, first_frames) = connection(true);
        let (second, second_out, second_frames) = connection(true);
        let (_, plain_out, plain_frames) = connection(false);
        let session = session(&first_out, &[&second_out, &plain_out]);
        let mut call = Box::pin(saved(session.reference.id(), request()));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");
        let asked = requests(&first_frames);
        assert_eq!(asked.len(), 1, "the editor's connection is asked once");
        assert_eq!(asked[0]["params"]["paths"], json!([DRAWING, LINK]));
        assert_eq!(asked[0]["params"]["named"], LINK);
        assert_eq!(asked[0]["params"]["file"], DRAWING);
        assert_eq!(
            asked[0]["params"]["sessionId"],
            session.reference.to_string()
        );
        assert_eq!(requests(&second_frames), vec![asked[0].clone()]);
        assert!(
            requests(&plain_frames).is_empty(),
            "a client without editors is asked"
        );
        let id = asked[0]["id"].as_i64().expect("a request id");
        assert!(answered(&session.pending, id, first));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");
        assert!(answered(&session.pending, id, second));
        assert!(
            call.now_or_never().is_some(),
            "the call waits once every editor answered"
        );
        assert!(locked(&session.pending).editor_saves.is_empty());
    }

    #[test]
    fn an_answer_the_server_takes_ends_the_wait() {
        let test = TestServer::with_session();
        let session = test.session();
        session.outbound.renders(&AskCaps {
            editor_saves: true,
            ..AskCaps::default()
        });
        let _host = host(&test.sid, session.outbound.clone(), session.pending.clone());
        let reference: SessionRef = test.sid.0.parse().expect("a session id");
        let mut call = Box::pin(saved(reference.id(), request()));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");
        let id = requests(&test.frames)[0]["id"].clone();
        test.server
            .handle_response(&json!({ "id": id, "result": {} }));
        assert!(
            call.now_or_never().is_some(),
            "the answer leaves the call waiting"
        );
    }

    #[test]
    fn a_session_no_editor_shows_goes_on_at_once() {
        let (_, plain_out, plain_frames) = connection(false);
        let session = session(&plain_out, &[]);
        let mut call = Box::pin(saved(session.reference.id(), request()));
        assert!(
            call.as_mut().now_or_never().is_some(),
            "a call waits on nobody"
        );
        assert!(requests(&plain_frames).is_empty());
        drop(session.outbound);
    }

    #[test]
    fn an_answer_after_the_wait_ended_is_no_save() {
        let (first, first_out, first_frames) = connection(true);
        let session = session(&first_out, &[]);
        let mut call = Box::pin(saved(session.reference.id(), request()));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");
        let id = requests(&first_frames)[0]["id"]
            .as_i64()
            .expect("a request id");
        drop(call);
        assert!(
            locked(&session.pending).editor_saves.is_empty(),
            "a dropped wait stays"
        );
        assert!(
            !answered(&session.pending, id, first),
            "a late answer counts"
        );
    }
}
