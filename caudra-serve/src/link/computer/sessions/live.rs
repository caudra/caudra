//! The turns the owner runs in computers from this hub, and what each has streamed so far.

use std::collections::HashMap;
use std::result::Result as StdResult;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_agent::computer::{MAX_FAILURE_BYTES, MAX_PROMPT_BYTES, TurnEnd, TurnEvent};
use caudra_link::{LinkError, NodeId};
use caudra_providers::computer::Failure;
use caudra_storage::computer_history::{self, HistoryError, Retention};
use caudra_storage::id::{CallId, ComputerId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::history::scope;
use super::turn::hub::{Ended, Payer};
use super::turn::{Open, Refused, TurnStart};
use super::{ComputerTarget, denied, valid};
use crate::computers::ComputerService;
use crate::link::registry::computers::ComputerPermit;
use crate::link::{LinkHub, blocking, now_ms};

const MAX_TURNS: usize = 64;
const MAX_EVENTS: usize = 16 * 1024;
const MAX_LOG_BYTES: usize = 512 * 1024;
const MAX_LABEL_BYTES: usize = 256;
const WATCH: Duration = Duration::from_secs(25);
/// How long a watcher waits for more once something arrived, so a fast answer costs few requests.
const GATHER: Duration = Duration::from_millis(50);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SessionAction {
    Start {
        target: ComputerTarget,
        directory: String,
        model: String,
        account: String,
        /// The computer's own setting when absent.
        retention: Option<Retention>,
        prompt: String,
    },
    Continue {
        target: ComputerTarget,
        session: SessionId,
        model: String,
        account: String,
        prompt: String,
    },
    /// What the turn streamed past `after`, once there is any or the turn ended.
    Watch {
        turn: TurnKey,
        #[serde(default)]
        after: usize,
    },
    Cancel {
        turn: TurnKey,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnKey {
    pub host: NodeId,
    pub id: ComputerId,
    pub session: SessionId,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum TurnStatus {
    Running,
    Ended {
        end: TurnEnd,
        /// Why the hub's last model request failed, as the hub knows it.
        failure: Option<Failure>,
    },
    Refused {
        reason: Refused,
    },
    FundingChanged,
    /// The computer went away. What it saved shows once it is back.
    Interrupted,
}

#[derive(Serialize)]
pub(crate) struct TurnView {
    pub turn: TurnKey,
    pub status: TurnStatus,
    pub events: Vec<TurnEvent>,
    pub next: usize,
}

#[derive(Debug, Error)]
pub(crate) enum SessionRefusal {
    #[error("Write a prompt of at most 256 KiB, and choose a folder inside the workspace.")]
    Invalid,
    #[error("Incognito sessions cannot run inside a computer yet.")]
    Incognito,
    #[error("This computer may not use that model and account. Check its model settings.")]
    Unfunded,
    #[error("This session is still answering. Wait for it to finish, or stop it first.")]
    Busy,
    #[error("This session has no turn on this hub.")]
    Missing,
    #[error("Caudra could not prepare the session's history on this hub.")]
    History(#[from] HistoryError),
    #[error(transparent)]
    Link(#[from] LinkError),
}

struct Log {
    events: Vec<TurnEvent>,
    bytes: usize,
    truncated: bool,
    status: TurnStatus,
}

impl Log {
    fn push(&mut self, mut event: TurnEvent) {
        if self.truncated {
            return;
        }
        let bytes = match &mut event {
            TurnEvent::Text { text } => text.len(),
            TurnEvent::ToolStarted { id, name } | TurnEvent::ToolFinished { id, name, .. } => {
                shorten(id, MAX_LABEL_BYTES);
                shorten(name, MAX_LABEL_BYTES);
                id.len() + name.len()
            }
            TurnEvent::Truncated => {
                self.truncated = true;
                0
            }
        };
        if self.events.len() + 1 >= MAX_EVENTS || self.bytes + bytes > MAX_LOG_BYTES {
            self.truncated = true;
            event = TurnEvent::Truncated;
        } else {
            self.bytes += bytes;
        }
        self.events.push(event);
    }

    fn since(&self, after: usize) -> Vec<TurnEvent> {
        let mut events = Vec::<TurnEvent>::new();
        for event in self.events.iter().skip(after) {
            if let (TurnEvent::Text { text }, Some(TurnEvent::Text { text: joined })) =
                (event, events.last_mut())
            {
                joined.push_str(text);
            } else {
                events.push(event.clone());
            }
        }
        events
    }
}

fn shorten(text: &mut String, limit: usize) {
    text.truncate(text.floor_char_boundary(limit));
}

struct Live {
    started: Instant,
    log: watch::Sender<Log>,
    cancel: CancellationToken,
}

impl Live {
    fn running(&self) -> bool {
        self.log.borrow().status == TurnStatus::Running
    }

    fn view(&self, turn: TurnKey, after: usize) -> TurnView {
        let log = self.log.borrow();
        TurnView {
            turn,
            status: log.status.clone(),
            events: log.since(after),
            next: log.events.len(),
        }
    }
}

#[derive(Default)]
pub(in crate::link) struct LiveTurns(HashMap<TurnKey, Arc<Live>>);

impl LiveTurns {
    fn claim(&mut self, key: TurnKey, cancel: CancellationToken) -> Option<Arc<Live>> {
        if self.0.get(&key).is_some_and(|live| live.running()) {
            return None;
        }
        if self.0.len() >= MAX_TURNS && !self.0.contains_key(&key) {
            let oldest = self
                .0
                .iter()
                .filter(|(_, live)| !live.running())
                .min_by_key(|(_, live)| live.started)
                .map(|(key, _)| *key)?;
            self.0.remove(&oldest);
        }
        let live = Arc::new(Live {
            started: Instant::now(),
            log: watch::Sender::new(Log {
                events: Vec::new(),
                bytes: 0,
                truncated: false,
                status: TurnStatus::Running,
            }),
            cancel,
        });
        self.0.insert(key, Arc::clone(&live));
        Some(live)
    }
}

/// One turn the owner asked for, before the hub checked any of it.
struct Asked {
    key: TurnKey,
    directory: Option<String>,
    model: String,
    account: String,
    retention: Option<Retention>,
    prompt: String,
}

impl LinkHub {
    fn turns(&self) -> MutexGuard<'_, LiveTurns> {
        self.computer_turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn live(&self, turn: &TurnKey) -> StdResult<Arc<Live>, SessionRefusal> {
        self.turns()
            .0
            .get(turn)
            .cloned()
            .ok_or(SessionRefusal::Missing)
    }

    pub(crate) async fn computer_session(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        action: SessionAction,
    ) -> StdResult<TurnView, SessionRefusal> {
        let (target, asked) = match action {
            SessionAction::Watch { turn, after } => {
                let live = self.live(&turn)?;
                let mut log = live.log.subscribe();
                let ready =
                    |log: &Log| log.events.len() > after || log.status != TurnStatus::Running;
                if timeout(WATCH, log.wait_for(ready)).await.is_ok() && live.running() {
                    sleep(GATHER).await;
                }
                return Ok(live.view(turn, after));
            }
            SessionAction::Cancel { turn } => {
                let live = self.live(&turn)?;
                live.cancel.cancel();
                return Ok(live.view(turn, 0));
            }
            SessionAction::Start {
                target,
                directory,
                model,
                account,
                retention,
                prompt,
            } => {
                let key = TurnKey {
                    host: target.host,
                    id: target.id,
                    session: SessionId::generate(),
                };
                let asked = Asked {
                    key,
                    directory: Some(directory),
                    model,
                    account,
                    retention,
                    prompt,
                };
                (target, asked)
            }
            SessionAction::Continue {
                target,
                session,
                model,
                account,
                prompt,
            } => {
                let key = TurnKey {
                    host: target.host,
                    id: target.id,
                    session,
                };
                let asked = Asked {
                    key,
                    directory: None,
                    model,
                    account,
                    retention: None,
                    prompt,
                };
                (target, asked)
            }
        };
        self.start_turn(service, &target, asked).await
    }

    async fn start_turn(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        target: &ComputerTarget,
        asked: Asked,
    ) -> StdResult<TurnView, SessionRefusal> {
        if asked.prompt.trim().is_empty()
            || asked.prompt.len() > MAX_PROMPT_BYTES
            || asked.directory.as_deref().is_some_and(|path| !valid(path))
        {
            return Err(SessionRefusal::Invalid);
        }
        if asked.retention == Some(Retention::Incognito) {
            return Err(SessionRefusal::Incognito);
        }
        let permit = self
            .pairing
            .registry
            .connected_computer(
                self.own_id(),
                target.host,
                target.id,
                target.enrollment,
                now_ms(),
            )
            .ok_or_else(denied)?;
        if permit.check(now_ms())?.boot != target.boot {
            return Err(denied().into());
        }
        let key = asked.key;
        let live = self
            .turns()
            .claim(key, self.stop.child_token())
            .ok_or(SessionRefusal::Busy)?;
        let hub = Arc::clone(self);
        let reviewed = Arc::clone(&permit);
        let prepared = blocking(move || hub.prepare_turn(&reviewed, asked))
            .await
            .map_err(SessionRefusal::from)
            .and_then(|prepared| prepared);
        let (payer, start, prompt) = match prepared {
            Ok(prepared) => prepared,
            Err(refusal) => {
                self.turns().0.remove(&key);
                return Err(refusal);
            }
        };
        let view = live.view(key, 0);
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            hub.follow_turn(service, &permit, payer, start, &prompt, &live)
                .await;
        });
        self.computer_changed();
        Ok(view)
    }

    fn prepare_turn(
        &self,
        permit: &ComputerPermit,
        asked: Asked,
    ) -> StdResult<(Payer, TurnStart, String), SessionRefusal> {
        let binding = permit.check(now_ms())?;
        let view = self.pairing.registry.inspect_funding(
            binding.hub,
            binding.host,
            binding.computer,
            binding.revision,
        )?;
        let access = view.access.ok_or(SessionRefusal::Unfunded)?;
        let payer = Payer {
            guest: view.review.guest,
            revision: view.review.revision,
            model: asked.model,
            account: asked.account,
            parent: CallId::generate(),
        };
        let (route, _) = self
            .computer_route(permit, &payer)
            .map_err(|_| SessionRefusal::Unfunded)?;
        let session = asked.key.session;
        let scope = scope(binding);
        let db = SessionDatabase::open_state(&self.store).map_err(HistoryError::from)?;
        let (open, retention) = match asked.directory {
            Some(directory) => {
                let retention = asked.retention.unwrap_or(access.retention);
                if retention == Retention::Hub {
                    computer_history::authorize_archive(&db, &scope, session, Retention::Hub)?;
                }
                (Open::New { directory }, retention)
            }
            None if computer_history::authorized(&db, &scope, session)? => {
                (Open::Resume, Retention::Hub)
            }
            None => (Open::Resume, Retention::GuestOnly),
        };
        let start = TurnStart {
            session,
            open,
            retention,
            model: route.selected(),
        };
        Ok((payer, start, asked.prompt))
    }

    async fn follow_turn(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
        payer: Payer,
        start: TurnStart,
        prompt: &str,
        live: &Live,
    ) {
        let session = start.session;
        let unsaved = matches!(start.open, Open::New { .. }) && start.retention == Retention::Hub;
        let progress = |event| live.log.send_modify(|log| log.push(event));
        let turn = self.computer_turn(
            permit,
            Arc::new(payer),
            start,
            prompt,
            progress,
            &live.cancel,
        );
        let status = match self.computer_work(service.as_deref(), permit, turn).await {
            Ok(Ended::Finished {
                mut end,
                dropped,
                failure,
            }) => {
                if let TurnEnd::Failed { message } = &mut end {
                    shorten(message, MAX_FAILURE_BYTES);
                }
                if dropped > 0 {
                    progress(TurnEvent::Truncated);
                }
                let failure = failure.filter(|_| matches!(end, TurnEnd::Failed { .. }));
                TurnStatus::Ended { end, failure }
            }
            Ok(Ended::Refused(reason)) => {
                if unsaved && reason != Refused::Unavailable {
                    self.forget_archive(permit, session).await;
                }
                TurnStatus::Refused { reason }
            }
            Ok(Ended::FundingChanged) => TurnStatus::FundingChanged,
            Err(error) => {
                tracing::debug!(%session, %error, "a computer turn was interrupted");
                TurnStatus::Interrupted
            }
        };
        live.log.send_modify(|log| log.status = status);
        self.computer_changed();
    }

    /// Withdraws the archive of a session the computer never opened.
    async fn forget_archive(&self, permit: &ComputerPermit, session: SessionId) {
        let state = self.store.clone();
        let Ok(scope) = permit.check(now_ms()).map(scope) else {
            return;
        };
        let forgotten = blocking(move || {
            let db = SessionDatabase::open_state(&state)?;
            computer_history::delete(&db, &scope, session)
        })
        .await;
        if !matches!(forgotten, Ok(Ok(()))) {
            tracing::warn!(%session, "could not withdraw the archive of a refused computer session");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELTA: &str = "delta";

    fn log() -> Log {
        Log {
            events: Vec::new(),
            bytes: 0,
            truncated: false,
            status: TurnStatus::Running,
        }
    }

    fn text(text: &str) -> TurnEvent {
        TurnEvent::Text { text: text.into() }
    }

    fn key() -> TurnKey {
        TurnKey {
            host: NodeId::generate(),
            id: ComputerId::generate(),
            session: SessionId::generate(),
        }
    }

    #[test]
    fn a_watcher_reads_joined_text_past_its_cursor() {
        let mut log = log();
        let tool = TurnEvent::ToolStarted {
            id: "call".into(),
            name: "file_read".into(),
        };
        for event in [text("a"), text("b"), tool.clone(), text("c"), text("d")] {
            log.push(event);
        }
        assert_eq!(log.since(0), [text("ab"), tool.clone(), text("cd")]);
        assert_eq!(log.since(1), [text("b"), tool, text("cd")]);
        assert_eq!(log.since(4), [text("d")]);
        assert!(log.since(5).is_empty());
    }

    #[test]
    fn a_guest_cannot_grow_the_log_past_its_limits() {
        let mut large = log();
        large.push(text(&"x".repeat(MAX_LOG_BYTES)));
        large.push(text(DELTA));
        large.push(text(DELTA));
        assert_eq!(large.events[1..], [TurnEvent::Truncated]);

        let mut many = log();
        for _ in 0..MAX_EVENTS + 1 {
            many.push(text(DELTA));
        }
        assert_eq!(many.events.len(), MAX_EVENTS);
        assert_eq!(many.events.last(), Some(&TurnEvent::Truncated));
    }

    #[test]
    fn a_running_turn_is_never_replaced_or_evicted() {
        let mut turns = LiveTurns::default();
        let first = key();
        let live = turns.claim(first, CancellationToken::new()).unwrap();
        assert!(turns.claim(first, CancellationToken::new()).is_none());
        for _ in 1..MAX_TURNS {
            assert!(turns.claim(key(), CancellationToken::new()).is_some());
        }
        assert!(turns.claim(key(), CancellationToken::new()).is_none());
        live.log
            .send_modify(|log| log.status = TurnStatus::Interrupted);
        assert!(turns.claim(key(), CancellationToken::new()).is_some());
        assert!(!turns.0.contains_key(&first));
    }
}
