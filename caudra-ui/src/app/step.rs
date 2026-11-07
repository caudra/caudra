use std::sync::Arc;

use caudra_agent::session::control::{ControlError, TransitionReceipt};
use caudra_agent::session::persist::SaveAcknowledgment;
use caudra_storage::sessions::SessionError;
use flume::{Receiver, RecvError, Selector};
use tracing::warn;

use super::App;
use super::shell::RemoteDirectoryChange;
use crate::AppSession;

pub(crate) const REMOTE_CD_UNSAVED: &str =
    "cd: session persistence failed; directory was not changed";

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
}

/// What a step's stage came back with.
pub(crate) enum Landed {
    Moved(Result<TransitionReceipt, ControlError>),
    Saved(bool),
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
                selector.recv(saved, move |answer| wake(Landed::saved(answer)))
            }
        }
    }

    /// Waits for the answer, for a caller that may block.
    pub(crate) fn wait(&self) -> Landed {
        match self {
            Self::RemoteCdMoving { moved, .. } => Landed::moved(moved.recv()),
            Self::RemoteCdSaving { saved, .. } => Landed::saved(saved.recv()),
        }
    }
}

impl Landed {
    fn moved(answer: Result<Result<TransitionReceipt, ControlError>, RecvError>) -> Self {
        Self::Moved(answer.unwrap_or(Err(ControlError::Closed)))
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

    /// Saves the session at `change` once the runtime moved there, as the step's next stage.
    pub(super) fn save_remote_working_directory(
        &mut self,
        change: Box<RemoteDirectoryChange>,
        receipt: TransitionReceipt,
    ) -> Result<(), String> {
        let candidate = self.remote_working_directory_candidate(&change)?;
        let saved = self.storage_writer.save_acked(Arc::clone(&candidate));
        self.step = Some(Step::RemoteCdSaving {
            change,
            receipt,
            candidate,
            saved,
        });
        Ok(())
    }
}
