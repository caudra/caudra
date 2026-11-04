//! The TUI and a controller reverting one session's files through the same
//! engine and the same preview.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use caudra_agent::agent::change_recording::RecordClient;
use caudra_agent::session::changes::{NO_RECORDED_CHANGES, holder_of};
use caudra_agent::session::control::{
    RestoreMode, RestoreOutcome, RestoreRefusal, SessionCommand, Transition,
};
use caudra_providers::{HistoryItem, Message};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::RecordCoverage;
use caudra_workcell::WorkcellHost;
use caudra_workspace::{
    RecordLimits, RecordRequest, RecordScope, WorkspaceChangeService, WorkspacePath,
};
use tempfile::TempDir;
use test_case::test_case;

use super::SessionControls;
use crate::event_loop::tests::idle_runtime_with_context;
use crate::event_loop::{SessionRuntime, SpawnCtx};

const PROMPT: &str = "change the file";
const CHANGED: &str = "changed.txt";
const BEFORE: &str = "before";
const AFTER: &str = "after";
const CALL_ID: &str = "call-1";
const STORE: &str = "store";
const WORKSPACE: &str = "workspace";
const STATE: &str = "state";
const LIMITS: RecordLimits = RecordLimits {
    max_files: 1_000,
    max_file_bytes: 1024 * 1024,
    max_total_bytes: 16 * 1024 * 1024,
};

/// A session whose one call changed `CHANGED` after its prompt, recorded in
/// a real store.
struct Recorded {
    sessions: Vec<SessionRuntime>,
    ctx: SpawnCtx,
    items: Vec<HistoryItem>,
    service: Arc<dyn WorkspaceChangeService>,
    file: PathBuf,
    _dir: TempDir,
}

impl Recorded {
    fn new() -> Self {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let dir = TempDir::new().unwrap();
        let [workspace, state] = [WORKSPACE, STATE].map(|name| dir.path().join(name));
        for path in [&workspace, &state] {
            fs::create_dir(path).unwrap();
        }
        let file = workspace.join(CHANGED);
        fs::write(&file, BEFORE).unwrap();
        let service = WorkcellHost::new(&workspace)
            .unwrap()
            .change_service(&workspace, &StateDir::from_path(state));
        let items = crate::history_items(&[Message::user(PROMPT.into())]);
        let request = RecordRequest {
            scope: RecordScope::Paths([WorkspacePath::new(CHANGED).unwrap()].into()),
            holder: holder_of(runtime.app.state.session.id).unwrap(),
            client: serde_json::to_value(RecordClient {
                call_id: CALL_ID.into(),
                root_call_id: CALL_ID.into(),
                at: CaudraId::generate(),
            })
            .unwrap(),
            limits: LIMITS,
        };
        let ticket = smol::block_on(service.begin(&request)).unwrap();
        fs::write(&file, AFTER).unwrap();
        smol::block_on(service.finish(&ticket)).unwrap();
        runtime.app.shared_history = None;
        let session = runtime.app.state.session_mut();
        session.replace_messages(items.clone());
        session.meta.record_coverage = Some(RecordCoverage {
            store: STORE.into(),
            since: None,
        });
        runtime.app.changes.local = Some(Arc::clone(&service));
        Self {
            sessions: vec![runtime],
            ctx,
            items,
            service,
            file,
            _dir: dir,
        }
    }

    fn controls(&mut self) -> SessionControls<'_> {
        SessionControls {
            sessions: &mut self.sessions,
            ctx: &self.ctx,
        }
    }

    fn prompt(&self) -> CaudraId {
        self.items[0].id
    }

    /// A controller asks for the file revert at the prompt.
    fn controller_reverts(&mut self) -> RestoreOutcome {
        let item_id = self.prompt();
        self.controls()
            .control(0, |reply| SessionCommand::Revert {
                item_id,
                mode: RestoreMode::Files,
                reply,
            })
            .unwrap()
    }

    /// The TUI asks for the file revert at the prompt.
    fn tui_reverts(&mut self) -> RestoreOutcome {
        let item_id = self.prompt();
        self.sessions[0]
            .app
            .control_revert(item_id, RestoreMode::Files)
            .0
    }

    fn file(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }

    fn pending_reverts(&self) -> usize {
        let holder = holder_of(self.sessions[0].app.state.session.id).unwrap();
        smol::block_on(self.service.status(&holder))
            .unwrap()
            .pending
            .len()
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        for runtime in self.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }
}

#[test_case(true; "the_tui_confirms_first")]
#[test_case(false; "the_controller_confirms_first")]
fn the_tui_and_the_ade_confirm_one_preview_at_once_and_exactly_one_applies(tui_first: bool) {
    let mut recorded = Recorded::new();
    let previewed = recorded.controller_reverts();

    let confirmations = if tui_first {
        [recorded.tui_reverts(), recorded.controller_reverts()]
    } else {
        [recorded.controller_reverts(), recorded.tui_reverts()]
    };

    assert_eq!(previewed, RestoreOutcome::Preview);
    assert_eq!(
        confirmations,
        [
            RestoreOutcome::Applied,
            RestoreOutcome::Refused(RestoreRefusal::Files(NO_RECORDED_CHANGES.into()))
        ]
    );
    assert_eq!(recorded.file(), BEFORE);
    assert_eq!(recorded.pending_reverts(), 1);
}

#[test]
fn a_restore_releases_the_file_revert_previewed_before_it() {
    let mut recorded = Recorded::new();
    let previewed = recorded.tui_reverts();
    let history = recorded.items.clone();
    let rewrite_generation = recorded.sessions[0]
        .app
        .state
        .session
        .meta
        .rewrite_generation;

    recorded
        .controls()
        .control(0, |reply| SessionCommand::Transition {
            transition: Transition::Restore {
                history,
                rewrite_generation,
                model: None,
            },
            reply,
        })
        .unwrap();
    let asked_again = recorded.controller_reverts();

    assert_eq!(
        [previewed, asked_again],
        [RestoreOutcome::Preview, RestoreOutcome::Preview]
    );
    assert_eq!(recorded.file(), AFTER);
    assert_eq!(recorded.pending_reverts(), 0);
}
