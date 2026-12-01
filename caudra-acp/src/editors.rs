//! `_caudra/editor/save`: before an agent `drawing` or `sheet` call of any session reads or writes
//! a file, every connection that announced `caudra/editorSaves` is asked to save the edits its
//! editors of the file hold, whichever session it follows, and the call waits until each answered,
//! for as long as [`EDITOR_SAVE_WAIT`](caudra_agent::code::editors::EDITOR_SAVE_WAIT) at most. A
//! hub's connection is asked only while its policy shows every file the request names.

use std::collections::HashMap;
use std::future;
use std::sync::{Arc, Mutex};

use caudra_agent::code::editors::{EditorHost, SaveRequest};
use caudra_agent::mcp::transport::BoxFuture;
use serde_json::json;

use crate::locked;
use crate::outbound::{Outbound, next_request_id};
use crate::policy::PolicySource;

pub(crate) const EDITOR_SAVE: &str = "_caudra/editor/save";
/// The client `_meta` flag of a client whose editors save when asked.
pub(crate) const CLIENT_EDITOR_SAVES: &str = "caudra/editorSaves";

/// The save requests a connection still owes an answer, each with the call waiting on it, which
/// hears once the answer came or the request is dropped.
type Owed = Arc<Mutex<HashMap<i64, flume::Sender<()>>>>;

/// Keeps one connection's editors reachable by every session's calls while it is connected.
pub(crate) struct ConnectionEditors {
    owed: Owed,
    _host: EditorHost,
}

impl ConnectionEditors {
    /// Asks the client `outbound` reaches, which `policy` limits when a hub connected it.
    pub(crate) fn new(outbound: Outbound, policy: Option<PolicySource>) -> Self {
        let owed = Owed::default();
        let asked = Arc::clone(&owed);
        let host =
            EditorHost::new(move |request| ask(&outbound, policy.as_ref(), &asked, &request));
        Self { owed, _host: host }
    }

    /// Takes this connection's answer to request `id`, whether it saved or not. False where `id`
    /// is no save request a call waits on this connection for.
    pub(crate) fn answered(&self, id: i64) -> bool {
        locked(&self.owed).remove(&id).is_some()
    }
}

/// Asks the connection to save the files `request` names, and answers once it answered. The
/// request is registered before it is sent, so no answer can race past it.
fn ask(
    outbound: &Outbound,
    policy: Option<&PolicySource>,
    owed: &Owed,
    request: &SaveRequest,
) -> BoxFuture<'static, ()> {
    if !shown(policy, request) {
        return Box::pin(future::ready(()));
    }
    let id = next_request_id();
    let (done, answered) = flume::bounded(0);
    locked(owed).insert(id, done);
    let SaveRequest {
        session,
        paths,
        named,
        file,
    } = request;
    let params =
        json!({ "sessionId": session.as_str(), "paths": paths, "named": named, "file": file });
    let forget = Forget {
        owed: Arc::clone(owed),
        id,
    };
    if !outbound.ask_editors(id, params) {
        return Box::pin(future::ready(()));
    }
    Box::pin(async move {
        let _forget = forget;
        let _ = answered.recv_async().await;
    })
}

/// Whether the client may hear of every file `request` names: always, unless a hub connected it,
/// whose policy must be on, unpaused, and hold each file in one of its roots.
fn shown(policy: Option<&PolicySource>, request: &SaveRequest) -> bool {
    let Some(policy) = policy else {
        return true;
    };
    let current = policy();
    current.enabled
        && !current.paused
        && request
            .paths
            .iter()
            .chain([&request.named, &request.file])
            .all(|path| current.connection.shows(path))
}

/// Drops a save request once its call stops waiting, as when the wait ran out.
struct Forget {
    owed: Owed,
    id: i64,
}

impl Drop for Forget {
    fn drop(&mut self) {
        locked(&self.owed).remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_agent::code::editors::saved;
    use caudra_storage::id::SessionRef;
    use caudra_storage::sessions::PermissionMode;
    use flume::Receiver;
    use futures::FutureExt;
    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::dispatch::INITIALIZE;
    use crate::outbound::{ConnectionId, Frame};
    use crate::policy::{ConnectionPolicy, RemotePolicy};
    use crate::test_support::TestServer;

    const ROOT: &str = "/project";
    const DRAWING: &str = "/project/plan.excalidraw";
    const LINK: &str = "/project/link.excalidraw";
    const WAITS: &str = "the call goes on before every editor answered";
    const ASKED_ONCE: &str = "each editor's connection is asked once";

    fn request(session: &SessionRef) -> SaveRequest {
        SaveRequest {
            session: session.clone(),
            paths: vec![PathBuf::from(DRAWING), PathBuf::from(LINK)],
            named: PathBuf::from(LINK),
            file: PathBuf::from(DRAWING),
        }
    }

    fn requests(frames: &Receiver<Frame>) -> Vec<Value> {
        frames
            .drain()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == EDITOR_SAVE)
            .collect()
    }

    /// A client connected to `test` that says on `initialize` whether its editors save.
    fn client(test: &mut TestServer, editors: bool) -> (ConnectionId, Receiver<Frame>) {
        let (id, frames) = test.connect();
        let meta = if editors {
            json!({ CLIENT_EDITOR_SAVES: true })
        } else {
            json!({})
        };
        test.server.server.handle_message(
            id,
            json!({ "jsonrpc": "2.0", "id": 0, "method": INITIALIZE, "params": {
                "protocolVersion": 1, "clientCapabilities": { "_meta": meta } } }),
        );
        frames.drain().for_each(drop);
        (id, frames)
    }

    fn answer(test: &TestServer, from: ConnectionId, asked: &Value) {
        test.server
            .server
            .handle_response(from, &json!({ "id": asked["id"], "result": {} }));
    }

    #[test]
    fn a_call_of_one_session_waits_for_an_editor_a_client_of_another_session_shows() {
        let mut test = TestServer::initialized();
        let first = test.add_session();
        let second = test.add_session();
        let (calling, calling_frames) = client(&mut test, true);
        let (editing, editing_frames) = client(&mut test, true);
        let (_, plain_frames) = client(&mut test, false);
        for (sid, connection) in [(&first, calling), (&second, editing)] {
            let outbound = test.server.reach(connection).expect("connected").clone();
            test.active(sid).outbound.join(&outbound);
        }
        let session: SessionRef = first.0.parse().expect("a session id");
        let mut call = Box::pin(saved(request(&session)));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");

        let to_caller = requests(&calling_frames);
        let to_editor = requests(&editing_frames);
        assert_eq!((to_caller.len(), to_editor.len()), (1, 1), "{ASKED_ONCE}");
        let params = &to_editor[0]["params"];
        assert_eq!(params["paths"], json!([DRAWING, LINK]));
        assert_eq!(params["named"], LINK);
        assert_eq!(params["file"], DRAWING);
        assert_eq!(params["sessionId"], session.as_str());
        assert!(
            requests(&plain_frames).is_empty(),
            "a client without editors is asked"
        );
        answer(&test, calling, &to_caller[0]);
        answer(&test, calling, &to_editor[0]);
        assert!(
            call.as_mut().now_or_never().is_none(),
            "another connection's answer stands for the editor's"
        );
        answer(&test, editing, &to_editor[0]);
        assert!(
            call.now_or_never().is_some(),
            "the call waits once every editor answered"
        );
    }

    #[test]
    fn a_connection_gone_holds_no_call() {
        let mut test = TestServer::initialized();
        let (editing, _frames) = client(&mut test, true);
        test.server.server.connections.remove(&editing);
        let mut call = Box::pin(saved(request(&SessionRef::generate())));
        assert!(
            call.as_mut().now_or_never().is_some(),
            "a gone client holds the call"
        );
    }

    #[test]
    fn an_answer_after_the_wait_ended_is_no_save() {
        let (outbound, frames) = Outbound::channel();
        let editors = ConnectionEditors::new(outbound, None);
        let mut call = Box::pin(saved(request(&SessionRef::generate())));
        assert!(call.as_mut().now_or_never().is_none(), "{WAITS}");
        let id = requests(&frames)[0]["id"].as_i64().expect("a request id");
        drop(call);
        assert!(!editors.answered(id), "a late answer counts");
    }

    #[test_case(true, false, ROOT => true ; "a_hub_whose_roots_hold_the_file")]
    #[test_case(true, false, "/elsewhere" => false ; "a_hub_whose_roots_leave_it_out")]
    #[test_case(true, true, ROOT => false ; "a_paused_hub")]
    #[test_case(false, false, ROOT => false ; "a_hub_turned_off")]
    fn asks(enabled: bool, paused: bool, root: &'static str) -> bool {
        let (outbound, frames) = Outbound::channel();
        let policy: PolicySource = Arc::new(move || RemotePolicy {
            connection: ConnectionPolicy {
                allow_new_sessions: false,
                roots: vec![PathBuf::from(root)],
                max_permission_mode: PermissionMode::Ask,
            },
            paused,
            enabled,
        });
        let _editors = ConnectionEditors::new(outbound, Some(policy));
        let _ = Box::pin(saved(request(&SessionRef::generate()))).now_or_never();
        !requests(&frames).is_empty()
    }
}
