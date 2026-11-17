//! A live session moving in place to another history, system prompt profile
//! or workspace. Whichever loop runs the session's turns applies it between
//! runs: the runs before it end at a boundary, and the queue, the questions
//! waiting, the session's work and every host's link carry over.

use std::path::PathBuf;
use std::sync::Arc;

use caudra_storage::id::SessionId;
use tracing::warn;

use super::control::TransitionReceipt;
use super::session_queue::SessionQueue;
use super::sidecars::SessionSidecars;
use super::turn::{ModelSlot, TurnAssembler};
use super::{EnvelopeSender, RunCancels, SessionEvents};
use crate::agent::change_recording::ChangeRecorder;
use crate::background::{BackgroundTasks, BackgroundTransition};
use crate::code::CodeSession;
use crate::headless::prepare_background_transition;
use crate::mcp::McpHandle;
use crate::prompt::profile::SystemPromptProfile;
use crate::workflow::{
    WorkflowHandle, WorkflowTransition, WorkspaceRebind, prepare_workspace_transition,
};
use crate::{AgentEvent, EventSender, History};

/// What the session takes up at the boundary.
pub enum Swap {
    History {
        history: History,
        model: Option<Arc<ModelSlot>>,
    },
    Profile(Option<Arc<SystemPromptProfile>>),
    /// A remote session's host moved its workspace cursor.
    Remote(WorkspaceRebind),
    /// A local session moved to `cwd`. `mcp`, when set, replaces its MCP
    /// servers with the ones `cwd` configures, `Some(None)` when it has none.
    Local {
        cwd: PathBuf,
        mcp: Option<Option<McpHandle>>,
    },
}

/// A transition for the loop to take up between runs, at the boundary its
/// sender opened.
pub struct BoundarySwap {
    pub boundary: u64,
    pub swap: Swap,
    /// The recorder of the workspace the session is in now.
    pub changes: Option<ChangeRecorder>,
    /// The session runtimes its owner started for the boundary.
    pub runtimes: Option<SwapRuntimes>,
}

/// Session runtimes the turns reach from a boundary on, and the read
/// resources that name them, installed as the boundary is published.
pub struct SwapRuntimes {
    pub workflow: Option<WorkflowHandle>,
    pub background: Option<BackgroundTasks>,
    pub install: Box<dyn FnOnce() + Send>,
}

/// The parts of a live session a transition changes, borrowed from the loop
/// that runs its turns.
pub struct LiveSession<'a> {
    pub session_id: Option<SessionId>,
    pub assembler: &'a mut TurnAssembler,
    pub sidecars: &'a mut SessionSidecars,
    pub history: &'a mut History,
    pub code: &'a mut CodeSession,
    pub cancels: &'a RunCancels,
    pub queue: &'a SessionQueue,
    pub events: &'a SessionEvents,
    pub errors: EnvelopeSender,
}

impl LiveSession<'_> {
    /// Opens the boundary, swaps in `swap`, and starts the turns over from
    /// it. A restart that fails leaves the session on what it swapped in,
    /// with the instructions it had, and reports why under the boundary.
    pub async fn transition(&mut self, swap: Swap) -> TransitionReceipt {
        let boundary = self.open_boundary();
        self.apply(boundary, swap).await
    }

    /// Ends the runs before a new boundary, with what waits moved past them first, as a tab's
    /// queue follows a boundary.
    pub fn open_boundary(&self) -> u64 {
        self.queue.move_past_running();
        self.cancels.open_boundary()
    }

    /// Takes up `swap` with the recorder and runtimes its sender handed over.
    pub async fn take_up(
        &mut self,
        BoundarySwap {
            boundary,
            swap,
            changes,
            runtimes,
        }: BoundarySwap,
    ) -> TransitionReceipt {
        self.assembler.base_mut().changes = changes;
        let install = runtimes.map(|runtimes| {
            self.assembler.set_workflow(runtimes.workflow);
            self.assembler.base_mut().background = runtimes.background;
            runtimes.install
        });
        self.apply_with(boundary, swap, || install.map_or((), |install| install()))
            .await
    }

    /// [`Self::transition`] at a `boundary` the caller already opened.
    pub async fn apply(&mut self, boundary: u64, swap: Swap) -> TransitionReceipt {
        self.apply_with(boundary, swap, || {}).await
    }

    /// [`Self::apply`], with `install` swapping in the read resources the
    /// session's readers take from the boundary on.
    pub async fn apply_with(
        &mut self,
        boundary: u64,
        swap: Swap,
        install: impl FnOnce(),
    ) -> TransitionReceipt {
        let relocated = match &swap {
            Swap::Remote(rebind) => Some(PathBuf::from(&rebind.cwd)),
            Swap::Local { cwd, .. } => Some(cwd.clone()),
            Swap::History { .. } | Swap::Profile(_) => None,
        };
        match swap {
            Swap::History { history, model } => {
                if let Some(slot) = model {
                    self.assembler.model_slot().store(slot);
                }
                self.history.install(history);
            }
            Swap::Profile(profile) => self.assembler.set_profile(profile),
            Swap::Remote(WorkspaceRebind {
                workspace,
                context,
                cwd,
            }) => self.assembler.rebind_remote(workspace, context, cwd),
            Swap::Local { cwd, mcp } => self.assembler.rebind_local(&cwd, mcp),
        }
        *self.code = CodeSession::new(self.history.as_slice());
        let restarted = self.assembler.restart(self.history).await;
        if relocated.is_some() {
            self.sidecars.on_relocated(self.assembler).await;
        } else {
            self.sidecars.on_memory_changed(self.assembler);
        }
        self.sidecars.publish(
            self.assembler,
            self.history,
            &self.assembler.effective_model_slot().load_full(),
        );
        let rewrite_generation = self.history.rewrite_generation();
        self.events.reset_with(
            self.session_id,
            boundary,
            rewrite_generation,
            relocated,
            install,
        );
        if let Err(error) = restarted {
            warn!(%error, boundary, "session restarted without its instructions");
            let _ = EventSender::new(self.errors.clone(), boundary).send(AgentEvent::Error {
                message: error.user_message(),
            });
        }
        TransitionReceipt {
            boundary_run_id: boundary,
            rewrite_generation,
        }
    }
}

/// The session's background tasks and workflow runtime held still for a workspace
/// transition its front end runs, until dropped.
pub struct TransitionHold {
    background: Option<BackgroundTransition>,
    workflow: Option<WorkflowTransition>,
}

impl TransitionHold {
    /// Holds `background` still once its running tasks drained, then `workflow`, which answers
    /// once the request it runs is done.
    pub async fn hold(
        background: Option<&BackgroundTasks>,
        workflow: Option<&WorkflowHandle>,
    ) -> Result<Self, String> {
        let background = match background {
            Some(tasks) => Some(tasks.suspend_settled().await?),
            None => None,
        };
        let workflow = match workflow {
            Some(workflow) => Some(
                workflow
                    .suspend()
                    .await
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        Ok(Self {
            background,
            workflow,
        })
    }

    /// What it holds still of the background tasks and of the workflow runtime.
    pub(crate) fn into_parts(self) -> (Option<BackgroundTransition>, Option<WorkflowTransition>) {
        (self.background, self.workflow)
    }
}

/// The session's background tasks and workflow runs held still while its
/// workspace moves, the workflow runtime already bound to the new one.
pub struct WorkspaceReservation {
    _background: Option<BackgroundTransition>,
    workflow: Option<WorkflowTransition>,
}

impl WorkspaceReservation {
    /// Refused while background tasks or subagents are still working. What `held` holds
    /// still already stays held through the move.
    pub async fn hold(
        background: Option<&BackgroundTasks>,
        workflow: Option<&WorkflowHandle>,
        active_agents: usize,
        rebind: WorkspaceRebind,
        held: Option<TransitionHold>,
    ) -> Result<Self, String> {
        let (held_background, held_workflow) =
            held.map_or((None, None), TransitionHold::into_parts);
        let background = prepare_background_transition(background, held_background).await?;
        let workflow =
            prepare_workspace_transition(workflow, active_agents, rebind, held_workflow).await?;
        Ok(Self {
            _background: background,
            workflow,
        })
    }

    /// Lets the workflow runtime go on in the workspace it was bound to.
    pub async fn commit(self) -> Result<(), String> {
        match self.workflow {
            Some(workflow) => workflow.commit().await.map_err(|error| error.to_string()),
            None => Ok(()),
        }
    }
}
