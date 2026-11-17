use std::path::PathBuf;
use std::sync::Arc;

use caudra_acp::NativeAttachment;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::changes::{RestoreStep, SessionChanges};
use caudra_agent::session::control::{
    ControlError, ControlReply, RestoreOutcome, Restored as RuntimeRestored, TransitionReceipt,
};
use caudra_agent::session::persist::SaveAcknowledgment;
use caudra_agent::session_fork::BeforePrompt;
use caudra_storage::id::{ItemId, MessageId, SessionId};
use caudra_storage::sessions::{PendingConversationRevert, SessionError, SessionLease};
use flume::{Receiver, RecvError, Selector};
use tracing::warn;

use super::shell::RemoteDirectoryChange;
use super::{App, RestoreMode};
use crate::AppSession;
use crate::agent::{REOPEN_ABANDONED, Reopening};
use crate::components::{Action, PlanHandoff};
use crate::event_loop::SessionTransition;

pub(crate) const REMOTE_CD_UNSAVED: &str =
    "cd: session persistence failed; directory was not changed";
pub(crate) const RESERVATION_ABANDONED: &str = "the tabs stopped being held before they were";
#[cfg(test)]
const NO_RESTORE: &str = "the tab started no restore";

/// Work a session started that the event loop waits on off its thread. Until it lands, the
/// session takes up none of its own events, and no tab takes input or controls.
pub(crate) enum Step {
    /// The session's runtime moves it to another remote directory.
    RemoteCdMoving {
        change: Box<RemoteDirectoryChange>,
        moved: Receiver<Result<TransitionReceipt, ControlError>>,
    },
    /// The runtime moved, and the tab follows once the session saved at the new directory is
    /// on disk.
    RemoteCdSaving {
        change: Box<RemoteDirectoryChange>,
        receipt: TransitionReceipt,
        candidate: Arc<AppSession>,
        saved: SaveAcknowledgment,
    },
    /// The change service reverts or unreverts the session's files, and the tab follows once
    /// it answered.
    Restore {
        previous_head: Option<ItemId>,
        unrevert: bool,
        /// The prompt a rewind goes back to, which it answers with.
        rewound: Option<Box<BeforePrompt>>,
        finish: Finish,
        restored: Receiver<Box<Restored>>,
    },
    /// The runtime that writes the session's record reverts, unreverts or rewinds it, and the
    /// tab follows once it answered. The session takes no next turn meanwhile.
    RuntimeRestore {
        previous_head: Option<ItemId>,
        unrevert: bool,
        finish: Finish,
        answered: Receiver<Result<RuntimeRestored, ControlError>>,
        /// The tab sharing the workspace that worked when the runtime asked to hold it, which
        /// the busy refusal names as a restore the tab runs names it.
        refused_by: Option<SessionId>,
    },
    /// The tab opens the session it switched to once the one it retires has stopped, then
    /// goes on with what it was asked meanwhile.
    Reopening {
        reopening: Reopening,
        /// The leases of the sessions the tab let go of, released once it stopped.
        departing: Vec<Arc<SessionLease>>,
        /// What the tab was asked to do next, in order.
        then: Vec<Action>,
        /// A plan the session the tab opens implements, after `then`.
        implement: Option<Box<PlanHandoff>>,
    },
    /// The tabs a local `/cd` moves are held still off the loop, and the tab moves the process
    /// and them to `cwd` once they are.
    Reserving {
        cwd: PathBuf,
        /// The sessions the move takes along, in the order `reserved` holds them.
        moving: Vec<SessionId>,
        reserved: Receiver<Result<Vec<SessionTransition>, String>>,
    },
    /// The tabs sharing the session's workspace are held still off the loop for a revert,
    /// unrevert or rewind the tab runs, which starts once they are.
    RestoreReserving {
        restore: Restore,
        finish: Finish,
        reserved: Receiver<Result<Vec<SessionTransition>, ControlError>>,
    },
}

/// Where a revert, unrevert or rewind goes.
pub(crate) enum Restore {
    Rewind {
        message: Option<MessageId>,
    },
    Revert {
        at: HistoryAnchor,
        mode: RestoreMode,
    },
    Unrevert,
}

/// Who hears how a restore ended.
pub(crate) enum Finish {
    /// The tab's own action, which shows an error on the tab.
    Native,
    /// A controller's command.
    Controller(ControlReply<RuntimeRestored>),
}

/// A restore as the change service left it, run on a detached copy of the session's changes
/// and of the session.
pub(crate) struct Restored {
    pub(super) changes: SessionChanges,
    pub(super) history_head: Option<ItemId>,
    pub(super) pending_revert: Option<PendingConversationRevert>,
    pub(super) step: RestoreStep,
}

/// A restore that ended, for whoever asked for it, with the actions the tab follows it with.
pub(crate) struct Restoring {
    pub(crate) finish: Finish,
    pub(crate) ended: Result<(RestoreOutcome, Vec<Action>), ControlError>,
}

/// What a step's stage came back with.
pub(crate) enum Landed {
    Moved(Result<TransitionReceipt, ControlError>),
    Saved(bool),
    /// `None` when the restore stopped before it answered.
    Restored(Option<Box<Restored>>),
    RuntimeRestored(Box<Result<RuntimeRestored, ControlError>>),
    Reopened(Box<Result<NativeAttachment, String>>),
    Reserved(Result<Vec<SessionTransition>, String>),
    RestoreReserved(Result<Vec<SessionTransition>, ControlError>),
}

impl Step {
    /// Adds the answer the step waits on to `selector`.
    pub(crate) fn select<'a, T: 'a>(
        &'a self,
        selector: Selector<'a, T>,
        wake: impl Fn(Landed) -> T + 'a,
    ) -> Selector<'a, T> {
        match self {
            Self::RemoteCdMoving { moved, .. } => {
                selector.recv(moved, move |answer| wake(Landed::moved(answer)))
            }
            Self::RemoteCdSaving { saved, .. } => {
                saved.select(selector, move |answer| wake(Landed::saved(answer)))
            }
            Self::Restore { restored, .. } => {
                selector.recv(restored, move |answer| wake(Landed::Restored(answer.ok())))
            }
            Self::RuntimeRestore { answered, .. } => selector.recv(answered, move |answer| {
                wake(Landed::runtime_restored(answer))
            }),
            Self::Reopening { reopening, .. } => selector.recv(&reopening.opened, move |answer| {
                wake(Landed::reopened(answer))
            }),
            Self::Reserving { reserved, .. } => {
                selector.recv(reserved, move |answer| wake(Landed::reserved(answer)))
            }
            Self::RestoreReserving { reserved, .. } => selector.recv(reserved, move |answer| {
                wake(Landed::restore_reserved(answer))
            }),
        }
    }

    /// Waits for the answer, for a caller that may block.
    pub(crate) fn wait(&self) -> Landed {
        match self {
            Self::RemoteCdMoving { moved, .. } => Landed::moved(moved.recv()),
            Self::RemoteCdSaving { saved, .. } => Landed::saved(saved.recv()),
            Self::Restore { restored, .. } => Landed::Restored(restored.recv().ok()),
            Self::RuntimeRestore { answered, .. } => Landed::runtime_restored(answered.recv()),
            Self::Reopening { reopening, .. } => Landed::reopened(reopening.opened.recv()),
            Self::Reserving { reserved, .. } => Landed::reserved(reserved.recv()),
            Self::RestoreReserving { reserved, .. } => Landed::restore_reserved(reserved.recv()),
        }
    }
}

impl Finish {
    pub(crate) fn answer(self, ended: Result<RestoreOutcome, ControlError>, app: &mut App) {
        match self {
            Self::Native => {
                if let Err(error) = ended {
                    app.flash(error.to_string());
                }
            }
            Self::Controller(reply) => reply.send(ended.map(RuntimeRestored::unreported)),
        }
    }
}

impl Landed {
    fn moved(answer: Result<Result<TransitionReceipt, ControlError>, RecvError>) -> Self {
        Self::Moved(answer.unwrap_or(Err(ControlError::Closed)))
    }

    fn reopened(answer: Result<Result<NativeAttachment, String>, RecvError>) -> Self {
        Self::Reopened(Box::new(
            answer.unwrap_or_else(|_| Err(REOPEN_ABANDONED.into())),
        ))
    }

    fn reserved(answer: Result<Result<Vec<SessionTransition>, String>, RecvError>) -> Self {
        Self::Reserved(answer.unwrap_or_else(|_| Err(RESERVATION_ABANDONED.into())))
    }

    fn restore_reserved(
        answer: Result<Result<Vec<SessionTransition>, ControlError>, RecvError>,
    ) -> Self {
        Self::RestoreReserved(
            answer.unwrap_or_else(|_| Err(ControlError::Failed(RESERVATION_ABANDONED.into()))),
        )
    }

    fn runtime_restored(answer: Result<Result<RuntimeRestored, ControlError>, RecvError>) -> Self {
        Self::RuntimeRestored(Box::new(answer.unwrap_or(Err(ControlError::Closed))))
    }

    fn saved(answer: Result<Result<(), SessionError>, RecvError>) -> Self {
        match answer {
            Ok(Ok(())) => Self::Saved(true),
            Ok(Err(error)) => {
                warn!(%error, "the session saved at a new remote directory failed to save");
                Self::Saved(false)
            }
            Err(RecvError::Disconnected) => {
                warn!("the session writer stopped before saving a new remote directory");
                Self::Saved(false)
            }
        }
    }
}

impl App {
    pub(crate) fn stepping(&self) -> bool {
        self.step.is_some()
    }

    /// Takes up what the step's stage came back with: the receipt of the boundary the tab
    /// follows once it moved, `None` while another stage waits. An error ends the step and
    /// leaves the tab where it was.
    pub(crate) fn land_step(
        &mut self,
        landed: Landed,
    ) -> Result<Option<TransitionReceipt>, ControlError> {
        match (self.step.take(), landed) {
            (Some(Step::RemoteCdMoving { change, .. }), Landed::Moved(moved)) => {
                self.save_remote_working_directory(change, moved?)
                    .map_err(ControlError::Failed)?;
                Ok(None)
            }
            (
                Some(Step::RemoteCdSaving {
                    change,
                    receipt,
                    candidate,
                    ..
                }),
                Landed::Saved(saved),
            ) => {
                if !saved {
                    return Err(ControlError::Failed(REMOTE_CD_UNSAVED.into()));
                }
                self.install_remote_working_directory(*change, candidate)
                    .map_err(ControlError::Failed)?;
                Ok(Some(receipt))
            }
            (step, _) => {
                self.step = step;
                Ok(None)
            }
        }
    }

    /// Waits out the restore the tab started, and answers how it ended.
    #[cfg(test)]
    pub(crate) fn land_restore(&mut self) -> (RestoreOutcome, Vec<Action>) {
        let Some(Step::Restore { restored, .. }) = &self.step else {
            panic!("{NO_RESTORE}");
        };
        let restored = restored.recv().ok();
        match self.restore_landed(restored).expect(NO_RESTORE).ended {
            Ok(ended) => ended,
            Err(error) => panic!("{error}"),
        }
    }

    /// The actions the restore the tab started ends with, none when it started none.
    #[cfg(test)]
    pub(crate) fn restored_actions(&mut self) -> Vec<Action> {
        if self.stepping() {
            self.land_restore().1
        } else {
            Vec::new()
        }
    }

    /// Saves the session at `change` once the runtime moved there, as the step's next stage.
    pub(super) fn save_remote_working_directory(
        &mut self,
        change: Box<RemoteDirectoryChange>,
        receipt: TransitionReceipt,
    ) -> Result<(), String> {
        let candidate = self.remote_working_directory_candidate(&change)?;
        let saved = self.save_answered_as(Arc::clone(&candidate));
        self.step = Some(Step::RemoteCdSaving {
            change,
            receipt,
            candidate,
            saved,
        });
        Ok(())
    }
}
