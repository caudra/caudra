//! A local `/worktree remove` or `close` first moves the other tabs working
//! in the worktree out, through the fence a hub removal uses, and only then
//! restarts the UI to remove it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use caudra_agent::session::control::{ControlError, ControlReply, Departed, Leave, LeaveOrder};
use caudra_agent::worktree::{
    CLOSING_WITHIN, CloseRequest, RemoveRequest, Request as WorktreeRequest,
};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{SessionDatabase, own_sessions, session_holders};
use flume::{Receiver, TryRecvError};
use smol::Task;

use super::{SessionRuntime, SpawnCtx, canonical_cwd};

const TAB_STAYED: &str = "The worktree was kept, because a tab working in it did not leave:";
const OPEN_ELSEWHERE: &str = "The worktree was kept, because another process has sessions open in it. Close them there first:";
pub(super) const REMOVAL_UNDER_WAY: &str =
    "A worktree is being removed. Wait until its tabs have moved out";

/// A local removal waiting for the other tabs working in its worktree to
/// leave it, asked for from the tab of `requester`.
pub(super) struct LocalRemoval {
    request: WorktreeRequest,
    requester: CaudraId,
    stage: Stage,
}

enum Stage {
    /// Each tab saves and fences itself, agreeing to leave.
    Agreeing(Vec<Asked>),
    /// Every tab agreed and was told to go.
    Going(Vec<Going>),
}

struct Asked {
    label: String,
    agreement: Receiver<Result<(), ControlError>>,
    agreed: bool,
    order: LeaveOrder,
}

struct Going {
    label: String,
    departed: Task<Result<Departed, ControlError>>,
}

/// Where a local removal stands after one more step.
pub(super) enum Progress {
    Waiting(LocalRemoval),
    /// Every other tab left the worktree, so the removal goes on.
    Vacated {
        request: WorktreeRequest,
        requester: CaudraId,
    },
    /// A tab stayed, so nothing is removed, `reason` saying why.
    Kept {
        requester: CaudraId,
        reason: String,
    },
}

impl LocalRemoval {
    /// Asks every tab but the one at `requester` working in the worktree
    /// `request` removes or closes to leave it for the main checkout, as
    /// [`SessionRuntime::vacate`] does for a hub removal, each agreeing
    /// within [`CLOSING_WITHIN`] as there. A busy tab refuses, which keeps
    /// the worktree. A worktree created has no tab to leave.
    pub(super) fn start(
        request: WorktreeRequest,
        requester: usize,
        sessions: &mut [SessionRuntime],
        ctx: &SpawnCtx,
    ) -> Progress {
        let requester_id = sessions[requester].id();
        let (root, main_root) = match &request {
            WorktreeRequest::Remove(RemoveRequest {
                root, main_root, ..
            })
            | WorktreeRequest::Close(CloseRequest {
                root, main_root, ..
            }) => (root.clone(), main_root.clone()),
            WorktreeRequest::Create(_) => {
                return Progress::Vacated {
                    request,
                    requester: requester_id,
                };
            }
        };
        let deadline = Instant::now() + CLOSING_WITHIN;
        let asked = sessions
            .iter_mut()
            .enumerate()
            .filter(|(index, runtime)| *index != requester && works_in(runtime, &root))
            .map(|(_, runtime)| {
                let (order, leave) = Leave::pair();
                let (reply, agreement) = ControlReply::channel();
                let destination = Some(main_root.clone());
                runtime.vacate(root.clone(), destination, deadline, leave, reply, ctx);
                Asked {
                    label: runtime.release_label(),
                    agreement,
                    agreed: false,
                    order,
                }
            })
            .collect();
        Self {
            request,
            requester: requester_id,
            stage: Stage::Agreeing(asked),
        }
        .advance()
    }

    /// Moves the removal one step: once every tab agreed it tells them to
    /// go, and once every one left the removal goes on. A tab that refuses
    /// keeps the worktree, and dropping the orders untold has the tabs that
    /// agreed stay.
    pub(super) fn advance(self) -> Progress {
        let Self {
            request,
            requester,
            stage,
        } = self;
        let going = match stage {
            Stage::Agreeing(mut asked) => {
                for one in asked.iter_mut().filter(|one| !one.agreed) {
                    match one.agreement.try_recv() {
                        Ok(Ok(())) => one.agreed = true,
                        Err(TryRecvError::Empty) => {}
                        Ok(Err(error)) => return kept(requester, &one.label, &error),
                        Err(TryRecvError::Disconnected) => {
                            return kept(requester, &one.label, &ControlError::Closed);
                        }
                    }
                }
                if !asked.iter().all(|one| one.agreed) {
                    return Progress::Waiting(Self {
                        request,
                        requester,
                        stage: Stage::Agreeing(asked),
                    });
                }
                asked
                    .into_iter()
                    .map(|one| Going {
                        label: one.label,
                        departed: smol::spawn(one.order.go()),
                    })
                    .collect()
            }
            Stage::Going(going) => going,
        };
        if !going.iter().all(|one| one.departed.is_finished()) {
            return Progress::Waiting(Self {
                request,
                requester,
                stage: Stage::Going(going),
            });
        }
        for one in going {
            if let Err(error) = smol::block_on(one.departed) {
                return kept(requester, &one.label, &error);
            }
        }
        Progress::Vacated { request, requester }
    }
}

fn kept(requester: CaudraId, label: &str, error: &ControlError) -> Progress {
    Progress::Kept {
        requester,
        reason: format!("{TAB_STAYED} “{label}”: {error}"),
    }
}

/// Whether the tab of `runtime` works in the checkout at `root`.
pub(super) fn works_in(runtime: &SessionRuntime, root: &Path) -> bool {
    canonical_cwd(Path::new(&runtime.app.state.session.cwd)).is_ok_and(|cwd| cwd.starts_with(root))
}

/// Refuses the removal of the checkout at `root` while another process has
/// a session saved there open, which this one cannot move out.
pub(super) fn refuse_open_elsewhere(storage: &StateDir, root: &Path) -> Result<(), String> {
    let own: HashSet<CaudraId> = own_sessions(storage).into_iter().collect();
    let held: HashSet<CaudraId> = session_holders(storage)
        .into_iter()
        .map(|held| held.id)
        .filter(|id| !own.contains(id))
        .collect();
    if held.is_empty() {
        return Ok(());
    }
    let open: Vec<String> = SessionDatabase::open_state(storage)
        .and_then(|database| database.local_session_locations())
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|location| {
            held.contains(&location.id)
                && Path::new(&location.cwd)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&location.cwd))
                    .starts_with(root)
        })
        .map(|location| format!("\"{}\" ({})", location.title, location.id))
        .collect();
    if open.is_empty() {
        Ok(())
    } else {
        Err(format!("{OPEN_ELSEWHERE} {}", open.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{self, BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use caudra_agent::worktree::{Changes, RemoveRequest, Request as WorktreeRequest};
    use caudra_storage::StateDir;
    use caudra_storage::id::CaudraId;
    use caudra_storage::sessions::{SessionDatabase, SessionLease, session_holders};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::peers::vacate_tabs;
    use super::super::tests::idle_runtime_with_context;
    use super::super::{SessionRuntime, SpawnCtx};
    use super::{LocalRemoval, OPEN_ELSEWHERE, Progress, TAB_STAYED, refuse_open_elsewhere};
    use crate::AppSession;
    use crate::components::Status;

    const WAIT: Duration = Duration::from_secs(5);
    const NOT_SETTLED: &str = "a local removal must settle once its tabs answered";
    const STAYED_IN_WORKTREE: &str = "a tab that refused must stay in the worktree";
    const MODEL: &str = "test/model";
    const SAVED_TITLE: &str = "Open in another process";
    const HOLDER_TEST: &str = "event_loop::worktree_removal::tests::lease_holder_process";
    const HOLDER_STATE_ENV: &str = "CAUDRA_UI_LEASE_HOLDER_STATE";
    const HOLDER_ID_ENV: &str = "CAUDRA_UI_LEASE_HOLDER_ID";
    const HOLDER_READY: &str = "lease-holder-ready";
    const HOLDER_NEVER_HELD: &str = "the lease holder never held its lease";

    struct Layout {
        _directories: [TempDir; 2],
        worktree: PathBuf,
        main: PathBuf,
    }

    fn layout() -> Layout {
        let worktree = TempDir::new().unwrap();
        let main = TempDir::new().unwrap();
        Layout {
            worktree: worktree.path().canonicalize().unwrap(),
            main: main.path().canonicalize().unwrap(),
            _directories: [worktree, main],
        }
    }

    fn removal(layout: &Layout) -> WorktreeRequest {
        WorktreeRequest::Remove(RemoveRequest {
            root: layout.worktree.clone(),
            main_root: layout.main.clone(),
            branch: None,
            changes: Changes::None,
        })
    }

    /// The tab asking for the removal, working elsewhere, and a second tab
    /// working in the worktree.
    fn tabs(layout: &Layout) -> (Vec<SessionRuntime>, SpawnCtx) {
        let (asking, ctx) = idle_runtime_with_context();
        let model = asking.app.state.session.model.clone();
        let inside = AppSession::new(&model, &layout.worktree.to_string_lossy());
        let inside = ctx.spawn_fresh_runtime(&inside, None).unwrap();
        (vec![asking, inside], ctx)
    }

    /// Drives the tabs and the removal, as the loop does each tick once the
    /// saves queued so far are stored, until the removal settles.
    fn settle(
        mut progress: Progress,
        sessions: &mut Vec<SessionRuntime>,
        ctx: &SpawnCtx,
    ) -> Progress {
        let deadline = Instant::now() + WAIT;
        let mut focused = 0;
        while let Progress::Waiting(removal) = progress {
            assert!(Instant::now() < deadline, "{NOT_SETTLED}");
            let stored = ctx.storage_writer.flushed().recv_timeout(WAIT);
            assert!(matches!(stored, Ok(Ok(()))), "{NOT_SETTLED}");
            let _ = vacate_tabs(sessions, &mut focused, ctx);
            progress = removal.advance();
        }
        progress
    }

    fn stop(sessions: Vec<SessionRuntime>) {
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    /// Holds the lease on the session the environment names until its input
    /// closes, when a test runs it as a child process. A no-op otherwise.
    #[test]
    fn lease_holder_process() {
        let Some(state) = env::var_os(HOLDER_STATE_ENV) else {
            return;
        };
        let storage = StateDir::from_path(PathBuf::from(state));
        let id = env::var(HOLDER_ID_ENV).unwrap().parse().unwrap();
        let _lease = SessionLease::acquire(&storage, id).unwrap();
        println!("{HOLDER_READY}");
        io::stdout().flush().unwrap();
        io::stdin().read_line(&mut String::new()).unwrap();
    }

    /// Another live process holding the lease on a session until dropped.
    struct LeaseHolder(Child);

    impl LeaseHolder {
        fn spawn(storage: &StateDir, id: CaudraId) -> Self {
            let mut child = Command::new(env::current_exe().unwrap())
                .args(["--exact", HOLDER_TEST, "--nocapture"])
                .env(HOLDER_STATE_ENV, storage.path())
                .env(HOLDER_ID_ENV, id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let ready = BufReader::new(child.stdout.take().unwrap())
                .lines()
                .map_while(Result::ok)
                .any(|line| line.contains(HOLDER_READY));
            assert!(ready, "{HOLDER_NEVER_HELD}");
            Self(child)
        }
    }

    impl Drop for LeaseHolder {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    enum Holder {
        Nobody,
        ThisProcess,
        AnotherProcess,
    }

    /// A session saved in `cwd` in a state directory of its own.
    fn saved_in(cwd: &Path) -> (TempDir, StateDir, CaudraId) {
        let state = TempDir::new().unwrap();
        let storage = StateDir::from_path(state.path().to_path_buf());
        let mut session = AppSession::new(MODEL, &cwd.to_string_lossy());
        session.set_title(SAVED_TITLE.to_owned());
        session.save(&storage).unwrap();
        (state, storage, session.id)
    }

    fn is_held(storage: &StateDir, id: CaudraId) -> bool {
        session_holders(storage).iter().any(|held| held.id == id)
    }

    /// A session saved in the worktree that another live process holds
    /// keeps the worktree, named in the refusal, since this process cannot
    /// move it out.
    #[test]
    fn a_session_another_process_holds_in_the_worktree_refuses_the_removal() {
        let layout = layout();
        let (_state, storage, id) = saved_in(&layout.worktree);
        let _holder = LeaseHolder::spawn(&storage, id);

        let refused = refuse_open_elsewhere(&storage, &layout.worktree);

        assert_eq!(
            refused,
            Err(format!("{OPEN_ELSEWHERE} \"{SAVED_TITLE}\" ({id})"))
        );
    }

    /// A session in the worktree nobody holds or this process holds, which
    /// it moves out itself, and one another process holds outside the
    /// worktree leave the removal to go on.
    #[test_case(Holder::Nobody, true ; "unheld_in_the_worktree")]
    #[test_case(Holder::ThisProcess, true ; "held_here_in_the_worktree")]
    #[test_case(Holder::AnotherProcess, false ; "held_elsewhere_outside_the_worktree")]
    fn a_session_no_other_process_holds_in_the_worktree_lets_the_removal_go_on(
        holder: Holder,
        in_worktree: bool,
    ) {
        let layout = layout();
        let cwd = if in_worktree {
            &layout.worktree
        } else {
            &layout.main
        };
        let (_state, storage, id) = saved_in(cwd);
        let _lease = matches!(holder, Holder::ThisProcess)
            .then(|| SessionLease::acquire(&storage, id).unwrap());
        let _holder =
            matches!(holder, Holder::AnotherProcess).then(|| LeaseHolder::spawn(&storage, id));

        let refused = refuse_open_elsewhere(&storage, &layout.worktree);

        assert_eq!(is_held(&storage, id), !matches!(holder, Holder::Nobody));
        assert_eq!(refused, Ok(()));
    }

    /// Another idle tab in the worktree moves to the main checkout in place,
    /// its move stored, before the removal goes on.
    #[test]
    fn a_local_removal_moves_another_idle_tab_out_before_git_removes_the_worktree() {
        let layout = layout();
        let (mut sessions, ctx) = tabs(&layout);
        let moved = sessions[1].id();

        let progress = LocalRemoval::start(removal(&layout), 0, &mut sessions, &ctx);
        let progress = settle(progress, &mut sessions, &ctx);

        assert!(
            matches!(&progress, Progress::Vacated { request, .. } if *request == removal(&layout))
        );
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[1].id(), moved);
        let main = layout.main.to_string_lossy();
        assert_eq!(sessions[1].app.state.session.cwd, main);
        assert_eq!(
            SessionDatabase::open_state(&ctx.storage)
                .unwrap()
                .local_session_cwd(moved)
                .unwrap()
                .as_deref(),
            Some(main.as_ref())
        );
        assert_eq!(sessions[1].app.check_run_admission(), Ok(()));
        stop(sessions);
    }

    /// A busy tab in the worktree refuses, so the removal stops before git
    /// runs and the tab stays where it works.
    #[test]
    fn a_local_removal_with_a_busy_tab_in_the_worktree_removes_nothing() {
        let layout = layout();
        let (mut sessions, ctx) = tabs(&layout);
        sessions[1].app.status = Status::Streaming;

        let progress = LocalRemoval::start(removal(&layout), 0, &mut sessions, &ctx);
        let progress = settle(progress, &mut sessions, &ctx);

        assert!(
            matches!(&progress, Progress::Kept { reason, .. } if reason.starts_with(TAB_STAYED)),
            "a busy tab must keep the worktree"
        );
        assert_eq!(sessions.len(), 2);
        assert_eq!(
            sessions[1].app.state.session.cwd,
            layout.worktree.to_string_lossy(),
            "{STAYED_IN_WORKTREE}"
        );
        assert!(sessions[1].vacating.is_none());
        stop(sessions);
    }
}
