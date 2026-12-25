//! The turns the owner runs in computers from this hub, and what each has streamed so far.

use std::collections::HashMap;
use std::result::Result as StdResult;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_agent::computer::limits::for_guest;
use caudra_agent::computer::{
    Access, Answer, Approval, Ask, MAX_FAILURE_BYTES, MAX_PROMPT_BYTES, TurnEnd, TurnEvent,
};
use caudra_config::limits::{LimitPart, Refusal};
use caudra_link::{LinkError, NodeId};
use caudra_providers::computer::Failure;
use caudra_storage::computer_history::{self, Binding, HistoryError, Retention};
use caudra_storage::id::{CallId, ComputerId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use flume::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::history::{scope, sync_session};
use super::turn::hub::{Ended, Payer, Turn};
use super::turn::{MAX_ANSWERING, Open, Refused, TurnStart};
use super::{ComputerTarget, valid, valid_servers};
use crate::computers::ComputerService;
use crate::link::registry::computers::ComputerPermit;
use crate::link::registry::computers::funding::Initiation;
use crate::link::{LinkHub, blocking, now_ms};

const MAX_TURNS: usize = 64;
const MAX_EVENTS: usize = 16 * 1024;
const MAX_LOG_BYTES: usize = 512 * 1024;
const MAX_LABEL_BYTES: usize = 256;
const MAX_ASKS: usize = 32;
const WATCH: Duration = Duration::from_secs(25);
/// How long a watcher waits for more once something arrived, so a fast answer costs few requests.
const GATHER: Duration = Duration::from_millis(50);
pub(super) const OUTDATED: &str = "Caudra in this computer is too old to hold the limits of its space. Update Caudra in the computer, then try again.";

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
        #[serde(default)]
        access: Access,
        /// The computer's own MCP servers the session may use in this turn.
        #[serde(default)]
        servers: Vec<String>,
        prompt: String,
    },
    Continue {
        target: ComputerTarget,
        session: SessionId,
        model: String,
        account: String,
        #[serde(default)]
        access: Access,
        /// The computer's own MCP servers the session may use in this turn.
        #[serde(default)]
        servers: Vec<String>,
        prompt: String,
    },
    /// The turn once it changed past revision `seen` or ended, with the events past `after`. Once another turn runs
    /// in the session than the one that began at `started_ms`, that one at once and from its start.
    Watch {
        turn: TurnKey,
        #[serde(default)]
        started_ms: Option<u64>,
        #[serde(default)]
        seen: u64,
        #[serde(default)]
        after: usize,
    },
    Answer {
        turn: TurnKey,
        approval: Approval,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

impl TurnStatus {
    pub(super) fn failed(message: String) -> Self {
        Self::Ended {
            end: TurnEnd::Failed { message },
            failure: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct TurnView {
    pub turn: TurnKey,
    /// Tells apart the turns of one session.
    pub started_ms: u64,
    pub status: TurnStatus,
    pub events: Vec<TurnEvent>,
    pub next: usize,
    pub revision: u64,
    /// The calls that wait for the owner.
    pub asks: Vec<Ask>,
}

#[derive(Debug, Error)]
pub(crate) enum SessionRefusal {
    #[error("Write a prompt of at most 256 KiB, and choose a folder inside the workspace.")]
    Invalid,
    #[error("Incognito sessions cannot run inside a computer yet.")]
    Incognito,
    #[error("This computer may not use that model and account. Check its model settings.")]
    Unfunded,
    #[error(
        "Sessions in this computer can only start from the hub. You can change this in the computer's model settings."
    )]
    HubOnly,
    #[error("This session is still answering. Wait for it to finish, or stop it first.")]
    Busy,
    #[error(
        "This computer is already answering in {MAX_ANSWERING} sessions. Wait for one to finish, or stop one first."
    )]
    Crowded,
    #[error("This session has no turn on this hub.")]
    Missing,
    #[error("This request no longer waits for an answer.")]
    Answered,
    #[error("This hub has no copy of that session.")]
    Unarchived,
    /// The computer's space does not let the session run, or use the model.
    #[error(transparent)]
    Space(#[from] Refusal),
    #[error("Caudra could not read or save the session's history on this hub.")]
    History(#[from] HistoryError),
    #[error(transparent)]
    Link(#[from] LinkError),
}

struct Log {
    events: Vec<TurnEvent>,
    bytes: usize,
    truncated: bool,
    status: TurnStatus,
    revision: u64,
    asks: Vec<Ask>,
}

impl Log {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            bytes: 0,
            truncated: false,
            status: TurnStatus::Running,
            revision: 0,
            asks: Vec::new(),
        }
    }

    /// Keeps `ask` for the owner, or says no when it could not be shown or told apart.
    fn ask(&mut self, mut ask: Ask) -> Result<(), Approval> {
        ask.limit();
        shorten(&mut ask.tool, MAX_LABEL_BYTES);
        if let Some(waiting) = self.asks.iter_mut().find(|waiting| waiting.id == ask.id) {
            *waiting = ask;
        } else if ask.id.len() <= MAX_LABEL_BYTES && self.asks.len() < MAX_ASKS {
            self.asks.push(ask);
        } else {
            return Err(Approval {
                id: ask.id,
                answer: Answer::Deny,
            });
        }
        Ok(())
    }

    fn settle(&mut self, id: &str) -> bool {
        let waiting = self.asks.len();
        self.asks.retain(|ask| ask.id != id);
        self.asks.len() < waiting
    }

    fn end(&mut self, status: TurnStatus) {
        self.status = status;
        self.asks.clear();
        self.revision += 1;
    }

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
            TurnEvent::Asked { .. } | TurnEvent::Settled { .. } => return,
            TurnEvent::Compacting => 0,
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

pub(super) struct Live {
    started_ms: u64,
    log: watch::Sender<Log>,
    cancel: CancellationToken,
    approve: Sender<Approval>,
    approvals: Receiver<Approval>,
}

impl Live {
    fn running(&self) -> bool {
        self.log.borrow().status == TurnStatus::Running
    }

    fn observe(&self, event: TurnEvent) {
        let mut denied = None;
        self.log.send_modify(|log| {
            log.revision += 1;
            match event {
                TurnEvent::Asked { ask } => denied = log.ask(ask).err(),
                TurnEvent::Settled { id } => {
                    log.settle(&id);
                }
                event => log.push(event),
            }
        });
        if let Some(denied) = denied {
            let _ = self.approve.send(denied);
        }
    }

    fn answer(&self, approval: Approval) -> bool {
        let mut waited = false;
        self.log.send_modify(|log| {
            waited = log.settle(&approval.id);
            log.revision += 1;
        });
        waited && self.approve.send(approval).is_ok()
    }

    pub(super) fn cancel(&self) {
        self.cancel.cancel();
    }

    /// The turn once it changed past revision `seen` or ended, or as it is after [`WATCH`].
    pub(super) async fn watch(&self, turn: TurnKey, seen: u64, after: usize) -> TurnView {
        let mut log = self.log.subscribe();
        let ready = |log: &Log| log.revision > seen || log.status != TurnStatus::Running;
        if timeout(WATCH, log.wait_for(ready)).await.is_ok() && self.running() {
            sleep(GATHER).await;
        }
        self.view(turn, after)
    }

    fn view(&self, turn: TurnKey, after: usize) -> TurnView {
        let log = self.log.borrow();
        TurnView {
            turn,
            started_ms: self.started_ms,
            status: log.status.clone(),
            events: log.since(after),
            next: log.events.len(),
            revision: log.revision,
            asks: log.asks.clone(),
        }
    }
}

/// A new turn, and the finished one that made room for it.
struct Claim {
    live: Arc<Live>,
    displaced: Option<(TurnKey, Arc<Live>)>,
}

#[derive(Default)]
pub(in crate::link) struct LiveTurns(HashMap<TurnKey, Arc<Live>>);

impl LiveTurns {
    /// Starts a turn, unless its session or as many others of its computer as may still answer.
    fn claim(
        &mut self,
        key: TurnKey,
        cancel: CancellationToken,
    ) -> StdResult<Claim, SessionRefusal> {
        let running = self.running(key.host, key.id);
        if running.contains(&key.session) {
            return Err(SessionRefusal::Busy);
        }
        if running.len() >= MAX_ANSWERING {
            return Err(SessionRefusal::Crowded);
        }
        let place = if self.0.len() >= MAX_TURNS && !self.0.contains_key(&key) {
            self.0
                .iter()
                .filter(|(_, live)| !live.running())
                .min_by_key(|(_, live)| live.started_ms)
                .map(|(key, _)| *key)
                .ok_or(SessionRefusal::Busy)?
        } else {
            key
        };
        let displaced = self.0.remove(&place).map(|live| (place, live));
        let started_ms = displaced
            .as_ref()
            .filter(|(turn, _)| *turn == key)
            .map_or(0, |(_, live)| live.started_ms + 1)
            .max(now_ms());
        let (approve, approvals) = flume::unbounded();
        let live = Arc::new(Live {
            started_ms,
            log: watch::Sender::new(Log::new()),
            cancel,
            approve,
            approvals,
        });
        self.0.insert(key, Arc::clone(&live));
        Ok(Claim { live, displaced })
    }

    /// Takes back the claim on `key`, as if it was never made.
    fn release(&mut self, key: TurnKey, displaced: Option<(TurnKey, Arc<Live>)>) {
        self.0.remove(&key);
        self.0.extend(displaced);
    }

    fn running(&self, host: NodeId, id: ComputerId) -> Vec<SessionId> {
        self.0
            .iter()
            .filter(|(turn, live)| turn.host == host && turn.id == id && live.running())
            .map(|(turn, _)| turn.session)
            .collect()
    }
}

/// Who asked for a turn, and the model they chose.
pub(super) enum Choice {
    Owner {
        model: String,
        account: String,
    },
    /// Someone inside the computer, who gets the first model the owner chose that the computer's
    /// space allows, unless they name one.
    Guest {
        model: Option<String>,
    },
}

/// One turn someone asked for, before the hub checked any of it.
pub(super) struct Asked {
    pub key: TurnKey,
    pub directory: Option<String>,
    pub choice: Choice,
    pub retention: Option<Retention>,
    pub access: Access,
    pub servers: Vec<String>,
    pub prompt: String,
}

impl LinkHub {
    /// The sessions of one computer that are answering now.
    pub(super) fn answering(&self, host: NodeId, id: ComputerId) -> Vec<SessionId> {
        self.turns().running(host, id)
    }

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
            SessionAction::Watch {
                turn,
                started_ms,
                seen,
                after,
            } => {
                let live = self.live(&turn)?;
                if started_ms.is_some_and(|started_ms| started_ms != live.started_ms) {
                    return Ok(live.view(turn, 0));
                }
                return Ok(live.watch(turn, seen, after).await);
            }
            SessionAction::Answer { turn, approval } => {
                let live = self.live(&turn)?;
                if !live.answer(approval) {
                    return Err(SessionRefusal::Answered);
                }
                return Ok(live.view(turn, 0));
            }
            SessionAction::Cancel { turn } => {
                let live = self.live(&turn)?;
                live.cancel();
                return Ok(live.view(turn, 0));
            }
            SessionAction::Start {
                target,
                directory,
                model,
                account,
                retention,
                access,
                servers,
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
                    choice: Choice::Owner { model, account },
                    retention,
                    access,
                    servers,
                    prompt,
                };
                (target, asked)
            }
            SessionAction::Continue {
                target,
                session,
                model,
                account,
                access,
                servers,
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
                    choice: Choice::Owner { model, account },
                    retention: None,
                    access,
                    servers,
                    prompt,
                };
                (target, asked)
            }
        };
        let permit = self.computer_permit(&target)?;
        let turn = asked.key;
        let live = self.start_turn(service, &permit, asked).await?;
        Ok(live.view(turn, 0))
    }

    pub(super) async fn start_turn(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
        asked: Asked,
    ) -> StdResult<Arc<Live>, SessionRefusal> {
        if asked.prompt.trim().is_empty()
            || asked.prompt.len() > MAX_PROMPT_BYTES
            || asked.directory.as_deref().is_some_and(|path| !valid(path))
            || !valid_servers(&asked.servers)
        {
            return Err(SessionRefusal::Invalid);
        }
        if asked.retention == Some(Retention::Incognito) {
            return Err(SessionRefusal::Incognito);
        }
        let key = asked.key;
        let Claim { live, displaced } = self.turns().claim(key, self.stop.child_token())?;
        let hub = Arc::clone(self);
        let reviewed = Arc::clone(permit);
        let prepared = blocking(move || hub.prepare_turn(&reviewed, asked))
            .await
            .map_err(SessionRefusal::from)
            .and_then(|prepared| prepared);
        let turn = match prepared {
            Ok(prepared) => prepared,
            Err(refusal) => {
                self.turns().release(key, displaced);
                return Err(refusal);
            }
        };
        let hub = Arc::clone(self);
        let permit = Arc::clone(permit);
        let followed = Arc::clone(&live);
        tokio::spawn(async move {
            hub.follow_turn(service, &permit, turn, &followed).await;
        });
        self.computer_changed();
        Ok(live)
    }

    fn prepare_turn(
        &self,
        permit: &ComputerPermit,
        asked: Asked,
    ) -> StdResult<Turn, SessionRefusal> {
        let binding = permit.check(now_ms())?;
        let space = self.computer_space(binding.computer)?;
        let held = space.current()?;
        let limits = for_guest(&held)?;
        let view = self.pairing.registry.inspect_funding(
            binding.hub,
            binding.host,
            binding.computer,
            binding.revision,
        )?;
        let access = view.access.ok_or(SessionRefusal::Unfunded)?;
        let choices = match asked.choice {
            Choice::Owner { model, account } => vec![(model, account)],
            Choice::Guest { .. } if access.initiation != Initiation::Guest => {
                return Err(SessionRefusal::HubOnly);
            }
            Choice::Guest { model } => access
                .models
                .into_iter()
                .filter(|choice| model.as_ref().is_none_or(|model| *model == choice.model))
                .map(|choice| (choice.model, choice.account))
                .collect(),
        };
        let mut tried = choices.into_iter().map(|(model, account)| {
            let payer = Payer {
                guest: view.review.guest,
                revision: view.review.revision,
                model,
                account,
                parent: CallId::generate(),
            };
            let (route, _) = self
                .computer_route(permit, &payer)
                .map_err(|_| SessionRefusal::Unfunded)?;
            route.check(&space)?;
            Ok((payer, route))
        });
        let mut refused = SessionRefusal::Unfunded;
        let usable = tried.find_map(|choice| match choice {
            Ok(usable) => Some(usable),
            Err(refusal) => {
                if matches!(refused, SessionRefusal::Unfunded) {
                    refused = refusal;
                }
                None
            }
        });
        let (payer, route) = usable.ok_or(refused)?;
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
        let mut servers = asked.servers;
        servers.retain(|server| held.limits().allows(LimitPart::McpServer, server));
        let start = TurnStart {
            session,
            open,
            retention,
            access: asked.access,
            servers,
            limits,
            model: route.selected(),
        };
        Ok(Turn {
            payer: Arc::new(payer),
            space,
            start,
            prompt: asked.prompt,
        })
    }

    async fn follow_turn(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
        turn: Turn,
        live: &Live,
    ) {
        let session = turn.start.session;
        let kept = turn.start.retention == Retention::Hub;
        let unsaved = kept && matches!(turn.start.open, Open::New { .. });
        let progress = |event| live.observe(event);
        let turn = self.computer_turn(permit, turn, progress, &live.approvals, &live.cancel);
        let work = async {
            let ended = turn.await?;
            let archived = !kept || sync_session(&self.store, permit, session).await.is_ok();
            Ok((ended, archived))
        };
        let (ended, archived) = match self.computer_work(service.as_deref(), permit, work).await {
            Ok((ended, archived)) => (Ok(ended), archived),
            Err(error) => (Err(error), !kept),
        };
        if !archived {
            self.change_archive(permit, session, computer_history::mark_incomplete)
                .await;
        }
        let status = match ended {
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
                    self.change_archive(permit, session, computer_history::retract)
                        .await;
                }
                TurnStatus::Refused { reason }
            }
            Ok(Ended::FundingChanged) => TurnStatus::FundingChanged,
            Ok(Ended::Limited(message)) => TurnStatus::failed(message),
            Ok(Ended::Outdated) => {
                if unsaved {
                    self.change_archive(permit, session, computer_history::retract)
                        .await;
                }
                TurnStatus::failed(OUTDATED.to_owned())
            }
            Err(error) => {
                tracing::debug!(%session, %error, "a computer turn was interrupted");
                TurnStatus::Interrupted
            }
        };
        live.log.send_modify(|log| log.end(status));
        self.computer_changed();
    }

    /// Marks the archive of `session` after a turn that could not bring it up to date.
    async fn change_archive(
        &self,
        permit: &ComputerPermit,
        session: SessionId,
        change: fn(&SessionDatabase, &Binding, SessionId) -> StdResult<(), HistoryError>,
    ) {
        let _archiving = permit.archiving().await;
        let state = self.store.clone();
        let scope = scope(permit.binding());
        let changed = blocking(move || {
            let db = SessionDatabase::open_state(&state)?;
            change(&db, &scope, session)
        })
        .await;
        if !matches!(changed, Ok(Ok(()))) {
            tracing::warn!(%session, "could not mark the archive of a computer session");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELTA: &str = "delta";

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
        let mut log = Log::new();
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
        let mut large = Log::new();
        large.push(text(&"x".repeat(MAX_LOG_BYTES)));
        large.push(text(DELTA));
        large.push(text(DELTA));
        assert_eq!(large.events[1..], [TurnEvent::Truncated]);

        let mut many = Log::new();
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
        let live = turns.claim(first, CancellationToken::new()).unwrap().live;
        assert!(turns.claim(first, CancellationToken::new()).is_err());
        for _ in 1..MAX_TURNS {
            assert!(turns.claim(key(), CancellationToken::new()).is_ok());
        }
        assert!(turns.claim(key(), CancellationToken::new()).is_err());
        live.log.send_modify(|log| log.end(TurnStatus::Interrupted));
        assert!(turns.claim(key(), CancellationToken::new()).is_ok());
        assert!(!turns.0.contains_key(&first));
    }

    #[test]
    fn a_refused_turn_gives_back_the_finished_ones_it_displaced() {
        let mut turns = LiveTurns::default();
        let mut finish = |turn| {
            let live = turns.claim(turn, CancellationToken::new()).unwrap().live;
            live.log.send_modify(|log| log.end(TurnStatus::Interrupted));
            live
        };
        let oldest = key();
        let mut kept = vec![(oldest, finish(oldest))];
        for _ in 1..MAX_TURNS {
            let turn = key();
            kept.push((turn, finish(turn)));
        }
        for turn in [oldest, key()] {
            let claim = turns.claim(turn, CancellationToken::new()).unwrap();
            assert!(claim.displaced.is_some());
            turns.release(turn, claim.displaced);
            assert_eq!(turns.0.len(), MAX_TURNS);
            for (turn, live) in &kept {
                assert!(Arc::ptr_eq(&turns.0[turn], live));
            }
        }
    }

    #[test]
    fn one_computer_answers_in_a_few_sessions_at_once() {
        let mut turns = LiveTurns::default();
        let first = key();
        let session = || TurnKey {
            session: SessionId::generate(),
            ..first
        };
        for _ in 0..MAX_ANSWERING {
            assert!(turns.claim(session(), CancellationToken::new()).is_ok());
        }
        assert!(matches!(
            turns.claim(session(), CancellationToken::new()),
            Err(SessionRefusal::Crowded)
        ));
        assert!(turns.claim(key(), CancellationToken::new()).is_ok());
    }

    #[test]
    fn each_turn_of_a_session_starts_at_another_time() {
        let mut turns = LiveTurns::default();
        let turn = key();
        let mut last = 0;
        for _ in 0..MAX_TURNS {
            let live = turns.claim(turn, CancellationToken::new()).unwrap().live;
            assert!(live.started_ms > last);
            last = live.started_ms;
            live.log.send_modify(|log| log.end(TurnStatus::Interrupted));
        }
    }

    #[test]
    fn a_call_the_owner_cannot_be_shown_is_denied() {
        let mut turns = LiveTurns::default();
        let live = turns.claim(key(), CancellationToken::new()).unwrap().live;
        let ask = |id: String| TurnEvent::Asked {
            ask: Ask {
                id,
                tool: "shell".into(),
                scopes: Vec::new(),
                input: "x".repeat(MAX_LOG_BYTES),
                cut: false,
            },
        };
        for number in 0..MAX_ASKS {
            live.observe(ask(number.to_string()));
        }
        assert!(live.approvals.try_recv().is_err());
        assert!(live.log.borrow().asks.iter().all(|ask| ask.cut));
        let deny = |id: String| Approval {
            id,
            answer: Answer::Deny,
        };
        for id in [DELTA.to_owned(), "x".repeat(MAX_LABEL_BYTES + 1)] {
            live.observe(ask(id.clone()));
            assert_eq!(live.approvals.try_recv().unwrap(), deny(id));
        }
        assert!(live.answer(deny("0".into())));
        assert!(!live.answer(deny("0".into())));
        assert_eq!(live.approvals.len(), 1);
    }
}
