//! A session this server spawns reverts the files its calls changed, and
//! its conversation, through its own runtime.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use caudra_agent::StoredSession;
use caudra_agent::agent::change_recording::RecordClient;
use caudra_agent::session::changes::{
    ChangeServiceFactory, ChangeStores, fetch_index, files_pending, holder_of,
};
use caudra_providers::{ContentBlock, Message, Role, resolve_history_head};
use caudra_storage::StateDir;
use caudra_storage::id::{ItemId, SessionId, SessionRef};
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
use crate::server::{CONNECTION_BUDGET_BYTES, Open, TabParams};
use crate::test_support::{SELECTED_SPEC, history_items};
use crate::{AcpParams, AcpRuntime, locked};

const PROJECT: &str = "reverting";
const PROMPT: &str = "change the file";
const REPLY: &str = "changed";
const NEW_WORK: &str = "keep going";
const CHANGED: &str = "a.txt";
const BEFORE: &str = "before";
const AFTER: &str = "after";
const CALL_ID: &str = "call-1";
const BOTH: &str = "both";
const FILES: &str = "files";
const PREVIEW: &str = "preview";
const APPLIED: &str = "applied";
const REFUSED: &str = "refused";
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

fn answer(client: &mut Client, changed: &Changed) -> Value {
    let id = client.request(
        SESSION_REVERT,
        json!({"sessionId": changed.sid, "itemId": changed.prompt, "mode": BOTH}),
    );
    client.response(id)["result"].take()
}
