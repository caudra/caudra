//! `_caudra/session/observe`: a read-only view of a session, running or stored. The observer is
//! replayed the conversation, then follows it live while the session runs here, but it is asked
//! nothing, counts as no controller, and is refused whatever would change the session. It never
//! starts the session, wakes its model or takes its lease. Scoped to a commission, it is shown
//! only the updates tagged with that commission and its markers.

use agent_client_protocol_schema::v1::{
    AgentResponse, CloseSessionResponse, SessionId, SessionUpdate,
};
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::SessionRef;
use caudra_storage::sessions::private_sessions;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch::{SESSION_CLOSE, SESSION_LOAD, Target, ext_response, session_scope, target};
use crate::errors::{internal, observing, parse_params, private_session, still_replaying};
use crate::outbound::{Caller, ConnectionId, Observer, span_notice};
use crate::restore::observe_stored;
use crate::server::{Queued, Server, SessionSlot};
use crate::structured;
use crate::transcript::ReplayExtent;

pub(crate) const SESSION_OBSERVE: &str = "_caudra/session/observe";
pub(crate) const OBSERVE_FEATURE: &str = "session/observe";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObserveRequest {
    session_id: SessionId,
    /// The commission whose work alone is shown. Without one, the whole conversation is.
    commission: Option<String>,
}

/// What an observe answers once the conversation was replayed.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Observed {
    session_id: SessionId,
    /// Whether updates follow as the session runs, rather than the stored conversation alone.
    live: bool,
    commission: Option<String>,
    /// The commission markers within the scope, oldest first, as their live notices tell them.
    spans: Vec<Value>,
}

/// The answer to an observe of session `sid` as `observer` watches it.
pub(crate) fn observed(
    sid: &SessionId,
    observer: &Observer,
    spans: &[CommissionSpan],
    live: bool,
) -> Observed {
    Observed {
        session_id: sid.clone(),
        live,
        commission: observer.commission().map(str::to_owned),
        spans: spans.iter().map(|span| span_notice(sid, span)).collect(),
    }
}

/// Keeps of `updates` and `spans` what `observer` covers: those of its commission when it is
/// scoped to one, which leaves out every update no commission was tagged on.
pub(crate) fn scope(
    observer: &Observer,
    updates: &mut Vec<SessionUpdate>,
    spans: &mut Vec<CommissionSpan>,
) {
    if let Some(commission) = observer.commission() {
        updates.retain(|update| structured::commission_of(update) == Some(commission));
        spans.retain(|span| span.commission.to_string() == commission);
    }
}

impl Server {
    pub(crate) fn observe_session(&mut self, caller: Caller, raw: Value) {
        let request: ObserveRequest = match parse_params(&raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let sid = request.session_id;
        let observer = request
            .commission
            .map_or(Observer::Whole, Observer::Commission);
        if let Some(SessionSlot::Active(state)) = self.sessions.get(&sid)
            && state.private
        {
            return self.respond(caller, Err(private_session()));
        }
        if let Err(error) = self.require_served(&sid) {
            return self.respond(caller, Err(error));
        }
        let queued = Queued {
            from: caller.connection,
            message: raw,
        };
        match target(&mut self.sessions, &self.failed, &sid, queued) {
            Ok(Target::Queued) => {}
            Ok(Target::Active(state)) => {
                let cwd = state.cwd.clone();
                self.replay_active(caller, sid, cwd, Some(observer), ReplayExtent::Active);
            }
            Ok(Target::Stored(session)) => self.observe_stored(caller, session, observer),
            Err(error) => self.respond(caller, Err(error)),
        }
    }

    /// Replays the stored `session` to the caller as `observer` watches it, read without
    /// starting the session, then answers that nothing follows.
    fn observe_stored(&mut self, caller: Caller, session: SessionRef, observer: Observer) {
        let Some(connection) = self.reach(caller.connection).cloned() else {
            return;
        };
        let Some(mut reserved) = connection.reserve_load() else {
            return connection.respond(caller.request, Err(still_replaying()));
        };
        let storage = self.storage.clone();
        smol::spawn(async move {
            let sid = SessionId::from(session.to_string());
            let read = smol::unblock(move || {
                if private_sessions(&storage)
                    .map_err(|error| internal(&error))?
                    .contains(&session.id())
                {
                    return Err(private_session());
                }
                let (mut updates, mut spans) = observe_stored(&storage, session.id())?;
                scope(&observer, &mut updates, &mut spans);
                let answer = observed(&sid, &observer, &spans, false);
                reserved.hold(&sid, updates);
                Ok((reserved, answer))
            })
            .await;
            let answer = read.and_then(|(reserved, answer)| {
                reserved.send();
                ext_response(&answer)
            });
            connection.respond(caller.request, answer);
        })
        .detach();
    }

    /// The session a request or notification `raw` of `method` from `from` names, when `from`
    /// only observes it and `method` would change it rather than read it. A load goes through:
    /// it attaches the connection as any other, which ends its observing.
    pub(crate) fn observed_by(
        &self,
        from: ConnectionId,
        method: &str,
        raw: &Value,
    ) -> Option<SessionId> {
        if [SESSION_OBSERVE, SESSION_LOAD].contains(&method) || self.read_only_request(method, raw)
        {
            return None;
        }
        let sid = session_scope(raw).ok()?;
        match self.sessions.get(&sid) {
            Some(SessionSlot::Active(state)) if state.outbound.observes(from) => Some(sid),
            _ => None,
        }
    }

    /// Answers `caller`'s `method` request of session `sid`, which it only observes: a close
    /// stops it observing, and anything else is refused.
    pub(crate) fn answer_observer(&mut self, caller: Caller, method: &str, sid: &SessionId) {
        if method != SESSION_CLOSE {
            return self.respond(caller, Err(observing()));
        }
        if let Some(SessionSlot::Active(state)) = self.sessions.get(sid) {
            state.detach(caller.connection);
        }
        self.respond(
            caller,
            Ok(AgentResponse::CloseSessionResponse(
                CloseSessionResponse::new(),
            )),
        );
    }

    /// Refuses the answer `raw` an observing `from` sent to a request a session it observes
    /// asked, telling it why. False when `raw` answers nothing `from` observes.
    pub(crate) fn refuse_observer_answer(&self, from: ConnectionId, raw: &Value) -> bool {
        let Some(id) = raw.get("id").and_then(Value::as_i64) else {
            return false;
        };
        self.sessions.values().any(|slot| {
            matches!(slot, SessionSlot::Active(state)
                if state.outbound.refuse_observer_answer(&state.id(), id, from))
        })
    }
}
