use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use caudra_agent::session::persist::SaveAcknowledgment;
use caudra_storage::id::SessionId;
use flume::TryRecvError;

use super::SessionRuntime;
use crate::AppSession;

const SAVE_LOST: &str = "the session save ended without reporting its commit";
const SAVE_UNANSWERED: &str = "the session save did not answer in time";

/// The saves a workspace change waits on before it starts, one per tab, each through whoever
/// writes the tab's session, so the loop goes on while they land.
pub(super) struct TabSaves {
    saves: Vec<TabSave>,
    deadline: Instant,
    asked: bool,
}

struct TabSave {
    id: SessionId,
    saved: Arc<AppSession>,
    done: Option<SaveAcknowledgment>,
}

pub(super) enum Landing {
    Waiting,
    /// Every tab is stored as it stands now.
    Stored,
    Failed {
        id: SessionId,
        error: String,
    },
}

impl TabSaves {
    pub(super) fn start(sessions: &mut [SessionRuntime], within: Duration) -> Self {
        let saves = sessions
            .iter_mut()
            .map(|runtime| {
                runtime.app.checkpoint_now();
                TabSave {
                    id: runtime.id(),
                    saved: Arc::clone(&runtime.app.state.session),
                    done: Some(runtime.app.save_answered()),
                }
            })
            .collect();
        Self {
            saves,
            deadline: Instant::now() + within,
            asked: true,
        }
    }

    /// Where the saves stand. `None` once every save landed but a tab changed since, so they
    /// start over.
    pub(super) fn poll(&mut self, sessions: &mut [SessionRuntime]) -> Option<Landing> {
        self.asked = true;
        let late = Instant::now() >= self.deadline;
        for save in &mut self.saves {
            let Some(done) = &save.done else {
                continue;
            };
            let failed = |error: &str| {
                Some(Landing::Failed {
                    id: save.id,
                    error: error.to_owned(),
                })
            };
            match done.try_recv() {
                Ok(Ok(())) => save.done = None,
                Ok(Err(error)) => return failed(&error.to_string()),
                Err(TryRecvError::Disconnected) => return failed(SAVE_LOST),
                Err(TryRecvError::Empty) if late => return failed(SAVE_UNANSWERED),
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.saves.iter().any(|save| save.done.is_some()) {
            return Some(Landing::Waiting);
        }
        let unchanged = sessions.len() == self.saves.len()
            && sessions.iter_mut().zip(&self.saves).all(|(runtime, save)| {
                runtime.app.checkpoint_now();
                runtime.id() == save.id && Arc::ptr_eq(&runtime.app.state.session, &save.saved)
            });
        unchanged.then_some(Landing::Stored)
    }

    /// Forgets that a change asked after them, so one no change asks after again is let go.
    pub(super) fn unask(&mut self) {
        self.asked = false;
    }

    pub(super) fn asked(&self) -> bool {
        self.asked
    }
}

/// The saves of the tabs a `/cd` moved, of which only a failure is told.
pub(super) struct CdSaves {
    pub(super) asker: SessionId,
    saves: Vec<SaveAcknowledgment>,
    failed: Option<String>,
}

impl CdSaves {
    pub(super) fn new(asker: SessionId, saves: Vec<SaveAcknowledgment>) -> Self {
        Self {
            asker,
            saves,
            failed: None,
        }
    }

    /// Ready once every save answered, with the first that failed.
    pub(super) fn poll(&mut self) -> Poll<Result<(), String>> {
        let failed = &mut self.failed;
        self.saves.retain(|save| {
            let error = match save.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(Ok(())) => return false,
                Ok(Err(error)) => error.to_string(),
                Err(TryRecvError::Disconnected) => SAVE_LOST.to_owned(),
            };
            failed.get_or_insert(error);
            false
        });
        if !self.saves.is_empty() {
            return Poll::Pending;
        }
        Poll::Ready(self.failed.take().map_or(Ok(()), Err))
    }
}
