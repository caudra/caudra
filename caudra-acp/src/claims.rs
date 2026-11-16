//! The worktrees the host's owner is removing. No session starts inside one
//! until its claim lets go, so a removal that finds none of the host's
//! sessions there has nothing of the host's to wait for, and one that finds
//! them idle closes them first.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::session::control::{ControlError, Departed, LeaveOrder};
use caudra_storage::id::SessionId as CaudraSessionId;
use caudra_storage::paths::incremental_canonicalize;
use flume::{Sender, WeakSender};

use crate::locked;
use crate::server::Incoming;

/// Tells each connection attached to a session that a worktree removal
/// closed it, with `sessionId` and the `worktree` removed.
pub(crate) const SESSION_CLOSED_METHOD: &str = "_caudra/session/closed";

/// A worktree as claimed and with each symlink in it resolved, so a start
/// inside it counts however either is written.
#[derive(Clone)]
pub(crate) struct ClaimedRoot {
    root: PathBuf,
    resolved: PathBuf,
}

/// Refuses the host's new starts inside one worktree until dropped.
#[must_use]
pub struct WorktreeClaim {
    id: u64,
    events: WeakSender<Incoming>,
}

/// How the host answered a removal asking it to close its sessions.
#[derive(Debug, PartialEq, Eq)]
pub enum IdleClose {
    /// Each session asked about is closed, its lease free.
    Closed,
    /// The host closed none, since sessions asked about still run in the
    /// worktree: `working` run a turn, wait on their client, or are starting,
    /// and `stopping` closed before but have not stopped yet.
    Busy {
        working: Vec<CaudraSessionId>,
        stopping: Vec<CaudraSessionId>,
    },
    /// The host is stopping, and keeps every session until it has stopped.
    Stopping,
    /// Each session asked about left the worktree, these by their owner
    /// moving their tab out of it in place, and the rest by closing.
    Moved(Vec<CaudraSessionId>),
}

/// What a session the host has open is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Runs a turn, waits on its client, or is starting.
    Working,
    Idle,
    /// Closed, but has not stopped yet.
    Stopping,
}

/// The claims the host's loop holds, and the removals waiting on the
/// sessions it closed for them.
#[derive(Default)]
pub(crate) struct Claims {
    held: HashMap<u64, ClaimedRoot>,
    published: ClaimedRoots,
    next_id: u64,
    waiting: Vec<Waiter>,
}

/// What the front end of a tab's session answered a removal asking it to
/// leave the worktree, with the order that tells it to go or, dropped, to
/// stay.
pub(crate) struct Agreement {
    pub(crate) session: SessionId,
    pub(crate) order: LeaveOrder,
    pub(crate) answer: Result<(), ControlError>,
}

/// What the front ends of a removal's tab sessions answered, with every
/// session the removal asked about.
pub(crate) struct Vacated {
    pub(crate) claim: u64,
    pub(crate) sessions: Vec<SessionId>,
    pub(crate) agreements: Vec<Agreement>,
    pub(crate) reply: Sender<IdleClose>,
}

/// What the owners told to go answered once gone, with the sessions still
/// closing for the removal.
pub(crate) struct Left {
    pub(crate) claim: u64,
    pub(crate) closing: HashSet<SessionId>,
    pub(crate) answers: Vec<(SessionId, Result<Departed, ControlError>)>,
    pub(crate) reply: Sender<IdleClose>,
}

/// The worktrees claimed, for an owner outside the host's loop to check a
/// directory it would start a session in against.
#[derive(Clone, Default)]
pub(crate) struct ClaimedRoots(Arc<Mutex<Vec<ClaimedRoot>>>);

impl ClaimedRoots {
    /// Whether `cwd`, with each symlink in it resolved, is inside a claimed
    /// worktree.
    pub(crate) fn hold(&self, cwd: &Path) -> bool {
        let roots = locked(&self.0).clone();
        resolved_holder(&roots, cwd).is_some()
    }
}

/// A removal, by the ID of its claim, waiting on the sessions still closing.
struct Waiter {
    claim: u64,
    closing: HashSet<SessionId>,
    moved: Vec<CaudraSessionId>,
    reply: Sender<IdleClose>,
}

impl ClaimedRoot {
    /// Resolves `root` on the caller's thread, never the host's loop.
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            resolved: resolved(root),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Whether `cwd`, as written or resolved, is inside.
    fn holds(&self, cwd: &Path) -> bool {
        cwd.starts_with(&self.root) || cwd.starts_with(&self.resolved)
    }
}

impl WorktreeClaim {
    #[cfg(test)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Closes each of `sessions` the host has open, in one step of its loop,
    /// unless one is busy, then answers once each has closed. A tab's front
    /// end moves its tab to `destination`, the main checkout, instead when
    /// it can, once it agreed, which it refuses when its save
    /// is not stored by `agree_by`. A request the host takes later finds
    /// them closed or moved.
    pub fn close_idle(
        &self,
        sessions: &[CaudraSessionId],
        destination: Option<&Path>,
        agree_by: Instant,
    ) -> impl Future<Output = IdleClose> + Send + use<> {
        let (reply, answer) = flume::bounded(1);
        if let Some(events) = self.events.upgrade() {
            let sessions = session_ids(sessions);
            let _ = events.send(Incoming::CloseIdle {
                claim: self.id,
                sessions,
                destination: destination.map(Path::to_path_buf),
                agree_by,
                reply,
            });
        }
        async move { answer.recv_async().await.unwrap_or(IdleClose::Stopping) }
    }

    /// What each of `sessions` the host still has open is doing, once its
    /// loop has taken every request sent before, such as a close it has not
    /// answered yet. One it has not open is left out. `None` once the host
    /// is stopping.
    pub fn activity(
        &self,
        sessions: &[CaudraSessionId],
    ) -> impl Future<Output = Option<Vec<(CaudraSessionId, Activity)>>> + Send + use<> {
        asked_activity(self.events.upgrade(), sessions)
    }
}

/// Asks the host's loop on `events` what each of `sessions` is doing.
pub(crate) fn asked_activity(
    events: Option<Sender<Incoming>>,
    sessions: &[CaudraSessionId],
) -> impl Future<Output = Option<Vec<(CaudraSessionId, Activity)>>> + Send + use<> {
    let (reply, answer) = flume::bounded(1);
    if let Some(events) = events {
        let sessions = session_ids(sessions);
        let _ = events.send(Incoming::Activity { sessions, reply });
    }
    async move { answer.recv_async().await.ok() }
}

fn session_ids(sessions: &[CaudraSessionId]) -> Vec<SessionId> {
    sessions
        .iter()
        .map(|id| SessionId::from(id.to_string()))
        .collect()
}

impl Drop for WorktreeClaim {
    fn drop(&mut self) {
        if let Some(events) = self.events.upgrade() {
            let _ = events.send(Incoming::Unclaim(self.id));
        }
    }
}

impl Claims {
    pub(crate) fn insert(
        &mut self,
        root: ClaimedRoot,
        events: WeakSender<Incoming>,
    ) -> WorktreeClaim {
        let id = self.next_id;
        self.next_id += 1;
        self.held.insert(id, root);
        self.publish();
        WorktreeClaim { id, events }
    }

    /// Lets the claim `id` go, and with it the wait of its removal, which no
    /// longer listens. The sessions it waited on close all the same.
    pub(crate) fn remove(&mut self, id: u64) {
        self.held.remove(&id);
        self.publish();
        self.waiting.retain(|waiter| waiter.claim != id);
    }

    fn publish(&self) {
        *locked(&self.published.0) = self.held.values().cloned().collect();
    }

    /// The worktrees claimed from now on, as they change.
    pub(crate) fn published(&self) -> ClaimedRoots {
        self.published.clone()
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        self.waiting.len()
    }

    pub(crate) fn get(&self, id: u64) -> Option<&ClaimedRoot> {
        self.held.get(&id)
    }

    /// The claimed worktree `cwd` is inside as written, judged without
    /// touching the file system, since the host's loop asks.
    pub(crate) fn holding(&self, cwd: &Path) -> Option<&ClaimedRoot> {
        self.held.values().find(|root| root.holds(cwd))
    }

    /// Every claimed worktree, for a start to judge its directory against
    /// once off the loop.
    pub(crate) fn roots(&self) -> Vec<ClaimedRoot> {
        self.held.values().cloned().collect()
    }

    /// The host is stopping and keeps every session until it has, so each
    /// removal waiting on a close hears so, as one that asks from now on
    /// does once the loop drops what it asks.
    pub(crate) fn stop(&mut self) {
        self.waiting.clear();
    }

    /// Answers `reply`, for the removal holding `claim`, once each of
    /// `closing` has closed, at once when none is closing, naming the
    /// sessions that `moved` out in place.
    pub(crate) fn wait(
        &mut self,
        claim: u64,
        closing: HashSet<SessionId>,
        moved: Vec<CaudraSessionId>,
        reply: Sender<IdleClose>,
    ) {
        if closing.is_empty() {
            let _ = reply.send(left(moved));
        } else {
            self.waiting.push(Waiter {
                claim,
                closing,
                moved,
                reply,
            });
        }
    }

    /// `session` did not stop in time and stops on in the background, so a
    /// removal waiting on it hears it still runs there.
    pub(crate) fn stopping(&mut self, session: &SessionId) {
        self.waiting.retain(|waiter| {
            let held = waiter.closing.contains(session);
            if held {
                let _ = waiter.reply.send(IdleClose::Busy {
                    working: Vec::new(),
                    stopping: session.0.parse().into_iter().collect(),
                });
            }
            !held
        });
    }

    /// `session` closed, so a removal waiting on it alone hears it can go on.
    pub(crate) fn closed(&mut self, session: &SessionId) {
        self.waiting.retain_mut(|waiter| {
            waiter.closing.remove(session);
            let settled = waiter.closing.is_empty();
            if settled {
                let _ = waiter.reply.send(left(mem::take(&mut waiter.moved)));
            }
            !settled
        });
    }
}

/// What a removal hears once every session it asked about left, `moved`
/// naming those that moved out in place.
fn left(moved: Vec<CaudraSessionId>) -> IdleClose {
    if moved.is_empty() {
        IdleClose::Closed
    } else {
        IdleClose::Moved(moved)
    }
}

/// The claimed worktree, among `roots`, that `cwd` is inside once each
/// symlink in it is resolved, which a start asks on its own thread.
pub(crate) fn resolved_holder<'a>(roots: &'a [ClaimedRoot], cwd: &Path) -> Option<&'a ClaimedRoot> {
    if roots.is_empty() {
        return None;
    }
    let cwd = resolved(cwd);
    roots.iter().find(|root| root.holds(&cwd))
}

/// `path` with each symlink resolved in turn, and a part that is gone kept
/// as written, as `caudra serve` judges where a session works.
fn resolved(path: &Path) -> PathBuf {
    incremental_canonicalize(path).unwrap_or_else(|| path.to_path_buf())
}
