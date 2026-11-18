//! A session this server spawns reverts the files its calls changed, and
//! its conversation, through its own runtime.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::ErrorCode;
use caudra_agent::StoredSession;
use caudra_agent::agent::change_recording::RecordClient;
use caudra_agent::session::changes::{
    ChangeServiceFactory, ChangeStores, fetch_index, files_pending, holder_of,
};
use caudra_providers::{
    ContentBlock, HistoryItem, HistoryItemKind, Message, Role, active_history_items,
    resolve_history_head,
};
use caudra_storage::StateDir;
use caudra_storage::id::{ItemId, MessageId, SessionId, SessionRef};
use caudra_storage::projects::workspace_key;
use caudra_storage::sessions::{RecordCoverage, SessionLease};
use caudra_workcell::WorkcellHost;
use caudra_workspace::{
    RecordLimits, RecordRequest, RecordScope, WorkspaceChangeService, WorkspacePath,
};
use serde_json::{Value, json};
use test_case::test_case;

use super::native::open_tab;
use super::{Client, Host, Models, Reply, Script, isolated, params};
use crate::controls::{SESSION_REVERT, SESSION_UNREVERT};
use crate::methods::{META_PENDING_REVERT, REVERT_AT_FEATURE};
use crate::rewind::SESSION_FORK_BEFORE;
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabParams};
use crate::session::REVERT_PENDING_METHOD;
use crate::test_support::{SELECTED_SPEC, history_items};
use crate::translate::META_NAMESPACE;
use crate::{AcpParams, AcpRuntime, locked, structured};

const PROJECT: &str = "reverting";
const PROMPT: &str = "change the file";
const REPLY: &str = "changed";
const NEW_WORK: &str = "keep going";
const CHANGED: &str = "a.txt";
const BEFORE: &str = "before";
const AFTER: &str = "after";
const CALL_ID: &str = "call-1";
const SECOND_CALL_ID: &str = "call-2";
const UNKNOWN_CALL: &str = "call-missing";
const TOOL: &str = "file_read";
const THOUGHT: &str = "reading";
const DONE: &str = "done";
const BOTH: &str = "both";
const FILES: &str = "files";
const CONVERSATION: &str = "conversation";
const PREVIEW: &str = "preview";
const APPLIED: &str = "applied";
const REFUSED: &str = "refused";
const TARGET: &str = "target";
const BUSY: &str = "busy";
const ELSEWHERE: &str = "elsewhere";
const ALLOW_ONCE: &str = "allow_once";
const LIMITS: RecordLimits = RecordLimits {
    max_files: 1_000,
    max_file_bytes: 1024 * 1024,
    max_total_bytes: 16 * 1024 * 1024,
};

/// Each project's one change store, shared by the sessions the server
/// spawns there and the test that records in it.
#[derive(Clone, Default)]
struct Stores(Arc<Mutex<HashMap<PathBuf, Arc<dyn WorkspaceChangeService>>>>);

impl Stores {
    fn service(&self, cwd: &Path) -> Arc<dyn WorkspaceChangeService> {
        let cwd = cwd.canonicalize().unwrap();
        Arc::clone(locked(&self.0).entry(cwd.clone()).or_insert_with(|| {
            WorkcellHost::new(&cwd)
                .unwrap()
                .change_service(&cwd, &StateDir::resolve().unwrap())
        }))
    }
}

/// [`params`] whose sessions record their changes in `stores`.
fn recording(stores: Stores, models: &Models) -> AcpParams {
    let mut params = params(SELECTED_SPEC, models);
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let stores = stores.clone();
        let factory: ChangeServiceFactory = Arc::new(move |dir: &Path| Some(stores.service(dir)));
        Ok(AcpRuntime {
            change_stores: ChangeStores::new(Some(factory)),
            ..resolve(cwd, stored)?
        })
    });
    params
}

/// A stored session whose one prompt changed [`CHANGED`] from [`BEFORE`] to
/// [`AFTER`] under a record, in a project of its own.
struct Changed {
    cwd: PathBuf,
    sid: Value,
    id: SessionId,
    prompt: ItemId,
    reply: ItemId,
    service: Arc<dyn WorkspaceChangeService>,
    script: Script,
}

impl Changed {
    fn new(host: &Host, stores: &Stores) -> Self {
        let (cwd, script) = host.connect().project(PROJECT);
        fs::write(cwd.join(CHANGED), BEFORE).unwrap();
        let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        stored.replace_messages(history_items(&[
            Message::user(PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: REPLY.into() }],
                ..Default::default()
            },
        ]));
        stored.meta.record_coverage = Some(RecordCoverage {
            store: workspace_key(&cwd).unwrap(),
            since: None,
        });
        stored.save(&StateDir::resolve().unwrap()).unwrap();
        let service = stores.service(&cwd);
        let request = RecordRequest {
            scope: RecordScope::Paths([WorkspacePath::new(CHANGED).unwrap()].into()),
            holder: holder_of(stored.id).unwrap(),
            client: serde_json::to_value(RecordClient {
                call_id: CALL_ID.into(),
                root_call_id: CALL_ID.into(),
                at: ItemId::generate(),
            })
            .unwrap(),
            limits: LIMITS,
        };
        let ticket = smol::block_on(service.begin(&request)).unwrap();
        fs::write(cwd.join(CHANGED), AFTER).unwrap();
        smol::block_on(service.finish(&ticket)).unwrap();
        let items = stored.messages();
        Self {
            sid: json!(SessionRef::from(stored.id).to_string()),
            id: stored.id,
            prompt: items[0].id,
            reply: items[items.len() - 1].id,
            cwd,
            service,
            script,
        }
    }

    fn file(&self) -> String {
        fs::read_to_string(self.cwd.join(CHANGED)).unwrap()
    }

    fn stored(&self) -> StoredSession {
        StoredSession::load(self.id, &StateDir::resolve().unwrap()).unwrap()
    }

    fn revert(&self, client: &mut Client, mode: &str) -> Value {
        status(
            client,
            SESSION_REVERT,
            json!({"sessionId": self.sid, "itemId": self.prompt, "mode": mode}),
        )
    }

    fn unrevert(&self, client: &mut Client) -> Value {
        status(client, SESSION_UNREVERT, json!({"sessionId": self.sid}))
    }

    /// Reverts the files in the store alone, as a process that stopped before
    /// it saved the conversation leaves them.
    fn revert_in_the_store(&self) {
        let holder = holder_of(self.id).unwrap();
        let index = smol::block_on(fetch_index(self.service.as_ref(), &holder)).unwrap();
        let seqs: Vec<u64> = index.marks.iter().map(|mark| mark.seq).collect();
        let prepared = smol::block_on(self.service.prepare_revert(&holder, &seqs)).unwrap();
        smol::block_on(self.service.execute(&prepared)).unwrap();
    }
}

fn head(session: &StoredSession) -> Option<ItemId> {
    resolve_history_head(
        session.messages(),
        session.meta.history_head,
        session.meta.pending_revert.is_some(),
    )
}

fn status(client: &mut Client, method: &str, params: Value) -> Value {
    let id = client.request(method, params);
    client.response(id)["result"]["status"].take()
}

/// A spawned session previews the revert, runs it when asked again, and
/// unreverts both its files and its conversation.
#[test]
fn a_spawned_session_reverts_and_unreverts_files_and_conversation() {
    isolated(|| {
        let stores = Stores::default();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            recording(stores.clone(), models)
        });
        let changed = Changed::new(&host, &stores);
        let mut client = host.connect();
        client.load(&changed.sid, &changed.cwd);

        let reverting = [
            changed.revert(&mut client, BOTH),
            changed.revert(&mut client, BOTH),
        ];
        let reverted = (changed.file(), changed.stored());
        client.load(&changed.sid, &changed.cwd);
        let unreverting = changed.unrevert(&mut client);
        let unreverted = (changed.file(), changed.stored());
        host.shutdown();

        assert_eq!(reverting, [PREVIEW, APPLIED]);
        assert_eq!(reverted.0, BEFORE);
        assert_eq!(head(&reverted.1), None);
        assert!(
            reverted
                .1
                .meta
                .pending_revert
                .as_ref()
                .is_some_and(files_pending)
        );
        assert_eq!(unreverting, APPLIED);
        assert_eq!(unreverted.0, AFTER);
        assert_eq!(head(&unreverted.1), Some(changed.reply));
        assert!(unreverted.1.meta.pending_revert.is_none());
    });
}

/// A run that starts after the preview leaves nothing to confirm.
#[test]
fn a_run_between_preview_and_confirm_refuses_the_confirm() {
    isolated(|| {
        let stores = Stores::default();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            recording(stores.clone(), models)
        });
        let changed = Changed::new(&host, &stores);
        let mut client = host.connect();
        client.load(&changed.sid, &changed.cwd);

        let previewed = changed.revert(&mut client, FILES);
        changed.script.reply(Reply::Text(REPLY));
        let id = client.prompt(&changed.sid, NEW_WORK);
        client.turn(id, ALLOW_ONCE);
        let confirmed = changed.revert(&mut client, FILES);
        let file = changed.file();
        let previewed_anew = changed.revert(&mut client, FILES);
        host.shutdown();

        assert_eq!(
            [previewed, confirmed, previewed_anew],
            [PREVIEW, REFUSED, PREVIEW]
        );
        assert_eq!(file, AFTER);
    });
}

/// Files a stopped process reverted without saving the conversation are
/// adopted when the session opens again, and Unrevert puts them back.
#[test]
fn a_revert_cut_off_before_the_conversation_is_reconciled_on_reopen() {
    isolated(|| {
        let stores = Stores::default();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            recording(stores.clone(), models)
        });
        let changed = Changed::new(&host, &stores);
        changed.revert_in_the_store();
        let mut client = host.connect();

        client.load(&changed.sid, &changed.cwd);
        let adopted = changed.stored();
        let unreverting = changed.unrevert(&mut client);
        let file = changed.file();
        host.shutdown();

        let pending = adopted.meta.pending_revert.unwrap();
        assert!(files_pending(&pending));
        assert_eq!(
            (pending.original_head, pending.target_head),
            (Some(changed.reply), Some(changed.reply))
        );
        assert_eq!(unreverting, APPLIED);
        assert_eq!(file, AFTER);
    });
}

/// A revert cut off before the conversation is adopted whether a tab attaches the session or a
/// client loads it: a tab's runtime reconciles the session it attaches as a load does.
#[test_case(true; "attached")]
#[test_case(false; "loaded")]
fn a_revert_cut_off_before_the_conversation_is_adopted_however_the_session_opens(attached: bool) {
    isolated(|| {
        let stores = Stores::default();
        let recorded = |models: &Models| recording(stores.clone(), models);
        let host = if attached {
            Host::tabs_on(recorded)
        } else {
            Host::start_with(CONNECTION_BUDGET_BYTES, recorded)
        };
        let changed = Changed::new(&host, &stores);
        changed.revert_in_the_store();
        let cwd = changed.cwd.clone();
        let open = if attached {
            let lease = SessionLease::acquire(&StateDir::resolve().unwrap(), changed.id).unwrap();
            Open::Attach {
                session: Box::new(changed.stored()),
                lease: Arc::new(lease),
                cwd,
                plan: None,
            }
        } else {
            Open::Load {
                session: changed.id,
                cwd,
            }
        };

        let attachment = open_tab(&host, open, TabParams::default());
        let adopted = changed.stored().meta.pending_revert.is_some();
        if let Some(session) = attachment.session {
            smol::block_on(session.close());
        }
        host.shutdown();

        assert!(adopted);
    });
}

/// A revert waits for no session but one working in the same directory, which it refuses as
/// busy beside, files and conversation kept, until that one is done.
#[test_case(true; "sibling")]
#[test_case(false; "elsewhere")]
fn a_revert_beside_a_working_session_in_its_directory_is_refused_as_busy(sibling: bool) {
    isolated(|| {
        let stores = Stores::default();
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            recording(stores.clone(), models)
        });
        let changed = Changed::new(&host, &stores);
        let mut client = host.connect();
        client.load(&changed.sid, &changed.cwd);
        let mut worker = host.connect();
        let elsewhere = worker.project(ELSEWHERE);
        let (cwd, script) = if sibling {
            (&changed.cwd, &changed.script)
        } else {
            (&elsewhere.0, &elsewhere.1)
        };
        let (other, _) = worker.open(cwd);
        script.reply(Reply::Hang);
        let working = worker.prompt(&other, NEW_WORK);
        script.requested();

        let beside = answer(&mut client, &changed);
        let file = changed.file();
        worker.cancel(&other);
        worker.response(working);
        let after = changed.revert(&mut client, BOTH);
        host.shutdown();

        if sibling {
            assert_eq!(
                beside,
                json!({"status": REFUSED, "reason": BUSY, "detail": null})
            );
            assert_eq!(file, AFTER);
            assert_eq!(after, PREVIEW);
        } else {
            assert_eq!(beside, json!({"status": PREVIEW}));
        }
    });
}

/// A stored session, in a project of its own, whose prompt got a reply that thought, wrote and
/// called a tool, and a closing reply once the call came back.
struct Anchored {
    cwd: PathBuf,
    sid: Value,
    items: Vec<HistoryItem>,
    script: Script,
}

impl Anchored {
    fn new(host: &Host) -> Self {
        Self::holding(
            host,
            &[
                tool_calls(&[CALL_ID]),
                tool_results(&[CALL_ID]),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text { text: DONE.into() }],
                    ..Default::default()
                },
            ],
        )
    }

    /// A session whose reply called two tools at once and got only the first one's result.
    fn unresolved(host: &Host) -> Self {
        Self::holding(
            host,
            &[
                tool_calls(&[CALL_ID, SECOND_CALL_ID]),
                tool_results(&[CALL_ID]),
            ],
        )
    }

    /// A stored session whose prompt got the reply `after` goes on with.
    fn holding(host: &Host, after: &[Message]) -> Self {
        let (cwd, script) = host.connect().project(PROJECT);
        let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        stored.replace_messages(history_items(
            &[vec![Message::user(PROMPT.into())], after.to_vec()].concat(),
        ));
        stored.save(&StateDir::resolve().unwrap()).unwrap();
        Self {
            sid: json!(SessionRef::from(stored.id).to_string()),
            items: stored.messages().to_vec(),
            cwd,
            script,
        }
    }

    /// The `at` a web client names `row` by, and how many of the conversation's items a
    /// revert there keeps.
    fn at(&self, row: &Row) -> (Value, usize) {
        let (prompt, reply) = (self.items[0].group_id, self.items[1].group_id);
        let kept = |kind: fn(&HistoryItemKind) -> bool| {
            self.items.iter().position(|item| kind(&item.kind)).unwrap() + 1
        };
        match row {
            Row::Prompt => (json!({"messageId": prompt, "role": "user"}), 0),
            Row::Agent => (
                json!({"messageId": reply, "role": "agent"}),
                kept(
                    |kind| matches!(kind, HistoryItemKind::AssistantText { text, .. } if text == REPLY),
                ),
            ),
            Row::Thought => (
                json!({"messageId": reply, "role": "thought", "part": 0}),
                kept(|kind| matches!(kind, HistoryItemKind::Reasoning { .. })),
            ),
            Row::ToolCall => (
                json!({"toolCallId": CALL_ID}),
                kept(|kind| matches!(kind, HistoryItemKind::ToolResult { .. })),
            ),
        }
    }

    /// The `at` of a row this conversation lacks, as `lacking` names it.
    fn lacking(&self, lacking: &Lacking) -> Value {
        match lacking {
            Lacking::Call => json!({"toolCallId": UNKNOWN_CALL}),
            Lacking::Message => json!({"messageId": MessageId::generate(), "role": "agent"}),
            Lacking::ThoughtRun => {
                json!({"messageId": self.items[1].group_id, "role": "thought", "part": 1})
            }
            Lacking::Result => json!({"toolCallId": SECOND_CALL_ID}),
        }
    }

    fn fork_at(&self, client: &mut Client, at: Value) -> Value {
        let id = client.request(
            SESSION_FORK_BEFORE,
            json!({"sessionId": self.sid, "cwd": self.cwd, "mcpServers": [], "at": at}),
        );
        client.response(id)
    }

    fn revert_at(&self, client: &mut Client, at: Value) -> Value {
        let id = client.request(
            SESSION_REVERT,
            json!({"sessionId": self.sid, "at": at, "mode": CONVERSATION}),
        );
        client.response(id)["result"].take()
    }

    fn stored(&self) -> StoredSession {
        stored(&self.sid)
    }
}

enum Row {
    Prompt,
    Agent,
    Thought,
    ToolCall,
}

/// A row an anchor names that its conversation has nothing to go back to at.
enum Lacking {
    Call,
    Message,
    ThoughtRun,
    /// The call made beside one that got its result, which got none.
    Result,
}

impl Lacking {
    fn conversation(&self, host: &Host) -> Anchored {
        match self {
            Self::Result => Anchored::unresolved(host),
            _ => Anchored::new(host),
        }
    }
}

/// The reply that calls the tools `ids` names at once, after it thought and wrote.
fn tool_calls(ids: &[&str]) -> Message {
    let calls = ids.iter().map(|id| ContentBlock::ToolUse {
        id: (*id).into(),
        name: TOOL.into(),
        input: json!({}),
        thought_signature: None,
    });
    Message {
        role: Role::Assistant,
        content: [
            ContentBlock::thinking(THOUGHT.into(), None),
            ContentBlock::Text { text: REPLY.into() },
        ]
        .into_iter()
        .chain(calls)
        .collect(),
        ..Default::default()
    }
}

fn tool_results(ids: &[&str]) -> Message {
    Message {
        role: Role::User,
        content: ids
            .iter()
            .map(|id| ContentBlock::ToolResult {
                tool_use_id: (*id).into(),
                content: AFTER.into(),
                is_error: false,
                output_ref: None,
            })
            .collect(),
        ..Default::default()
    }
}

fn stored(sid: &Value) -> StoredSession {
    let session: SessionRef = sid.as_str().unwrap().parse().unwrap();
    StoredSession::load(session.id(), &StateDir::resolve().unwrap()).unwrap()
}

/// How many items of its conversation `session` holds up to its head.
fn kept(session: &StoredSession) -> usize {
    active_history_items(session.messages(), head(session))
        .unwrap()
        .len()
}

/// A client that reads `_caudra/*` updates, which is offered [`REVERT_AT_FEATURE`].
fn structured(host: &Host) -> Client {
    host.connect_as(&json!({"_meta": {structured::CAPABILITY: 1}}))
}

/// The `pending` of each `_caudra/session/revertPending` among `frames`.
fn pending_moves(frames: &[Value]) -> Vec<Value> {
    frames
        .iter()
        .filter(|frame| frame["method"] == REVERT_PENDING_METHOD)
        .map(|frame| frame["params"]["pending"].clone())
        .collect()
}

fn next_pending_move(client: &Client) -> Value {
    let frames = client.until(|frame| frame["method"] == REVERT_PENDING_METHOD);
    pending_moves(&frames).pop().unwrap()
}

/// A revert at the anchor a client names a row by keeps what the TUI's revert of that row
/// keeps, and a prompt comes back as the draft.
#[test_case(Row::Prompt ; "prompt")]
#[test_case(Row::Agent ; "agent")]
#[test_case(Row::Thought ; "thought_part")]
#[test_case(Row::ToolCall ; "tool_call")]
fn a_revert_at_an_anchor_keeps_what_its_row_shows(row: Row) {
    isolated(|| {
        let host = Host::start();
        let anchored = Anchored::new(&host);
        let mut client = structured(&host);
        client.load(&anchored.sid, &anchored.cwd);
        let (at, expected) = anchored.at(&row);

        let reverted = anchored.revert_at(&mut client, at);
        let session = anchored.stored();
        host.shutdown();

        assert_eq!(reverted, json!({"status": APPLIED}));
        assert_eq!(kept(&session), expected);
        assert!(session.meta.pending_revert.is_some());
    });
}

/// An anchor the conversation has nothing to go back to at is refused as the revert's target,
/// the conversation kept.
#[test_case(Lacking::Call ; "unknown_call")]
#[test_case(Lacking::Message ; "unknown_message")]
#[test_case(Lacking::ThoughtRun ; "thought_run_the_message_lacks")]
#[test_case(Lacking::Result ; "call_without_its_result")]
fn a_revert_at_an_anchor_the_conversation_lacks_is_refused(lacking: Lacking) {
    isolated(|| {
        let host = Host::start();
        let anchored = lacking.conversation(&host);
        let mut client = structured(&host);
        client.load(&anchored.sid, &anchored.cwd);

        let refused = anchored.revert_at(&mut client, anchored.lacking(&lacking));
        let session = anchored.stored();
        host.shutdown();

        assert_eq!(refused["status"], REFUSED, "{refused}");
        assert_eq!(refused["reason"], TARGET);
        assert_eq!(kept(&session), anchored.items.len());
    });
}

/// A fork at an anchor the conversation has nothing to go back to at fails as the client's
/// mistake, from a session this server runs or one it only stored, and forks nothing.
#[test_case(Lacking::Call, true ; "unknown_call_running")]
#[test_case(Lacking::Message, true ; "unknown_message_running")]
#[test_case(Lacking::ThoughtRun, true ; "thought_run_running")]
#[test_case(Lacking::Result, true ; "call_without_its_result_running")]
#[test_case(Lacking::Call, false ; "unknown_call_stored")]
#[test_case(Lacking::Message, false ; "unknown_message_stored")]
#[test_case(Lacking::ThoughtRun, false ; "thought_run_stored")]
#[test_case(Lacking::Result, false ; "call_without_its_result_stored")]
fn a_fork_at_an_anchor_the_conversation_lacks_is_refused(lacking: Lacking, running: bool) {
    isolated(|| {
        let host = Host::start();
        let anchored = lacking.conversation(&host);
        let mut client = structured(&host);
        if running {
            client.load(&anchored.sid, &anchored.cwd);
        }

        let answer = anchored.fork_at(&mut client, anchored.lacking(&lacking));
        host.shutdown();

        assert_eq!(
            answer["error"]["code"],
            i32::from(ErrorCode::InvalidParams),
            "{answer}"
        );
    });
}

/// A fork at an anchor holds what a revert there keeps, from a session this server runs or
/// one it only stored.
#[test_case(Row::Prompt, true ; "prompt_running")]
#[test_case(Row::Agent, true ; "agent_running")]
#[test_case(Row::Thought, true ; "thought_part_running")]
#[test_case(Row::ToolCall, true ; "tool_call_running")]
#[test_case(Row::Prompt, false ; "prompt_stored")]
#[test_case(Row::Agent, false ; "agent_stored")]
#[test_case(Row::ToolCall, false ; "tool_call_stored")]
fn a_fork_at_an_anchor_holds_what_a_revert_there_keeps(row: Row, running: bool) {
    isolated(|| {
        let host = Host::start();
        let anchored = Anchored::new(&host);
        let mut client = structured(&host);
        if running {
            client.load(&anchored.sid, &anchored.cwd);
        }
        let (at, expected) = anchored.at(&row);

        let forked = anchored.fork_at(&mut client, at)["result"]["sessionId"].clone();
        let fork = stored(&forked);
        let source = anchored.stored();
        host.shutdown();

        assert_ne!(forked, anchored.sid);
        assert_eq!(kept(&fork), expected);
        assert_eq!(kept(&source), anchored.items.len());
        let draft = matches!(row, Row::Prompt).then_some(PROMPT);
        assert_eq!(fork.meta.input_draft.as_deref(), draft);
    });
}

/// Every structured client of a session hears it stand in a revert and leave it, by
/// Unrevert or by a new prompt, even one that has not reloaded since the revert's boundary,
/// and a client reads where the session stands as it loads it.
#[test]
fn every_structured_client_hears_the_pending_revert_move() {
    isolated(|| {
        let host = Host::start();
        let anchored = Anchored::new(&host);
        let mut reverter = structured(&host);
        let opened = reverter.load(&anchored.sid, &anchored.cwd);
        let mut watcher = structured(&host);
        watcher.load(&anchored.sid, &anchored.cwd);
        let (at, _) = anchored.at(&Row::Agent);

        anchored.revert_at(&mut reverter, at.clone());
        let reverted = next_pending_move(&watcher);
        let reloaded = reverter.load(&anchored.sid, &anchored.cwd);
        let unreverting = status(
            &mut reverter,
            SESSION_UNREVERT,
            json!({"sessionId": anchored.sid}),
        );
        let unreverted = next_pending_move(&watcher);
        reverter.load(&anchored.sid, &anchored.cwd);
        anchored.revert_at(&mut reverter, at);
        let reverted_again = next_pending_move(&watcher);
        reverter.load(&anchored.sid, &anchored.cwd);
        anchored.script.reply(Reply::Text(REPLY));
        let prompt = reverter.prompt(&anchored.sid, NEW_WORK);
        reverter.turn(prompt, ALLOW_ONCE);
        let prompted = next_pending_move(&watcher);
        host.shutdown();

        let pending_of = |frames: &[Value]| {
            frames.last().unwrap()["result"]["_meta"][META_NAMESPACE][META_PENDING_REVERT].clone()
        };
        assert_eq!(pending_of(&opened), json!(false));
        assert_eq!(pending_of(&reloaded), json!(true));
        assert_eq!(unreverting, APPLIED);
        assert_eq!(
            [reverted, unreverted, reverted_again, prompted],
            [json!(true), json!(false), json!(true), json!(false)]
        );
    });
}

/// A plain client neither reads where the session stands nor hears it move: by the time a
/// structured client heard the move, the plain one would have been sent it too.
#[test]
fn a_plain_client_never_hears_of_the_pending_revert() {
    isolated(|| {
        let host = Host::start();
        let anchored = Anchored::new(&host);
        let mut reverter = structured(&host);
        reverter.load(&anchored.sid, &anchored.cwd);
        let mut watcher = structured(&host);
        watcher.load(&anchored.sid, &anchored.cwd);
        let mut plain = host.connect();
        let opened = plain.load(&anchored.sid, &anchored.cwd);
        let (at, _) = anchored.at(&Row::Agent);

        anchored.revert_at(&mut reverter, at);
        next_pending_move(&watcher);
        let flushed = plain.request(SESSION_UNREVERT, json!({"sessionId": anchored.sid}));
        let heard = plain.until_response(flushed);
        host.shutdown();

        let meta = &opened.last().unwrap()["result"]["_meta"][META_NAMESPACE];
        assert!(meta.get(META_PENDING_REVERT).is_none());
        assert!(
            !meta["features"]
                .as_array()
                .unwrap()
                .contains(&json!(REVERT_AT_FEATURE))
        );
        assert!(pending_moves(&heard).is_empty());
    });
}

fn answer(client: &mut Client, changed: &Changed) -> Value {
    let id = client.request(
        SESSION_REVERT,
        json!({"sessionId": changed.sid, "itemId": changed.prompt, "mode": BOTH}),
    );
    client.response(id)["result"].take()
}
