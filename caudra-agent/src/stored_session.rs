use caudra_providers::{
    HistoryItem, HistoryItemKind, Message, TokenUsage, UserOrigin, expand_message,
};
use caudra_storage::StateDir;
use caudra_storage::efficiency::{TurnEnd, TurnOrigin};
use caudra_storage::id::{MessageId, SessionId};
use caudra_storage::sessions::{
    Projected, ProjectedRows, Session, SessionActivity, SessionCursor, SessionDatabase,
    SessionError, SessionOpenEvent, SessionOpenRetry, ShownOutputs,
};

use crate::efficiency::{self, TurnMeter, TurnOwner, done_end, subagent_end};
use crate::session_fork::{StreamEdges, UnreadEdges};
use crate::types::{Abandonment, AgentEvent, Envelope, Provenance, TurnCompleteEvent};
use crate::{SubagentTaskSpec, ToolOutput};
use caudra_storage::tool_calls::ToolCallRecord;
use caudra_storage::turn_totals::TurnTotals;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

pub type StoredSession = Session<HistoryItem, TokenUsage, ToolOutput>;

/// A session a selective load read, its cursor, and the edges of the streams it left unread.
pub(crate) type Selective = Projected<HistoryItem, TokenUsage, ToolOutput, StreamEdges>;

/// A [`Selective`] read and what a reader shows of its calls.
pub(crate) type SelectiveShown = (Selective, ShownOutputs<ToolOutput>);

/// Keeps the complete messages already in this invocation's stream. Once a message
/// differs, every item after it needs a new parent chain too.
pub fn record_subagent_history(
    session: &mut StoredSession,
    task_id: &str,
    stream: &str,
    messages: &[Message],
    spec: Option<&SubagentTaskSpec>,
) {
    let mut stored = session
        .subagent_messages()
        .get(stream)
        .map(|items| items.chunk_by(|a, b| a.group_id == b.group_id));
    let mut items = Vec::<HistoryItem>::new();
    for message in messages {
        let next = expand_message(message, items.last().map(|item| item.id));
        if let Some(group) = stored.as_mut().and_then(Iterator::next)
            && group
                .iter()
                .map(|item| &item.kind)
                .eq(next.iter().map(|item| &item.kind))
        {
            items.extend_from_slice(group);
        } else {
            stored = None;
            items.extend(next);
        }
    }
    let stream_spec = if stream == task_id {
        spec.cloned()
    } else {
        keep_task_spec(session, task_id, spec, &items);
        Some(SubagentTaskSpec::version())
    };
    session.set_subagent_history(stream.to_owned(), items, stream_spec);
}

/// The task's own stream keeps its original items, or the first version's if it has none.
pub(crate) fn keep_task_spec(
    session: &mut StoredSession,
    task_id: &str,
    spec: Option<&SubagentTaskSpec>,
    fallback: &[HistoryItem],
) {
    let items = match session.subagent_messages().get(task_id) {
        Some(previous) => previous.as_ref().clone(),
        None => fallback.to_vec(),
    };
    session.set_subagent_history(task_id.to_owned(), items, spec.cloned());
}

/// Keeps what `event` says of how a call went beside the output the call
/// stores, so a reload draws its row as the live session did. A call written
/// again under the id of an abandoned one starts its record over. `session`
/// is asked for only by an event that says something of a call, since a host
/// may have to copy its session to hand it out.
pub fn record_tool_call<'a>(event: &AgentEvent, session: impl FnOnce() -> &'a mut StoredSession) {
    match event {
        AgentEvent::ToolStart(start) => session().amend_tool_record(&start.id, |record| {
            *record = ToolCallRecord {
                provenance: start.early.then_some(Provenance::Early),
                ..ToolCallRecord::default()
            };
        }),
        AgentEvent::ToolDone(done) => session().amend_tool_record(&done.id, |record| {
            record.duration_ms = done.timed_ms();
            record.outcome = Some(done.outcome());
            record.annotation.clone_from(&done.annotation);
            record.result_tokens = done.accounting.result_tokens;
        }),
        AgentEvent::ToolAdopted { id, revised } => {
            session().amend_tool_record(id, |record| record.adopt(*revised));
        }
        AgentEvent::ToolAbandoned {
            id,
            reason,
            finished,
        } => session().amend_tool_record(id, |record| {
            record.abandon(Abandonment {
                reason: *reason,
                finished: *finished,
            });
        }),
        _ => {}
    }
}

/// The user turn the main conversation is answering, and the turn each
/// subagent run is answering, by the run's invocation id: the prompt that
/// started it and what it spent since that prompt was admitted. Work no
/// prompt started, such as a wake for a delivered result, belongs to no turn.
#[derive(Debug, Default)]
pub struct OpenTurn {
    main: Option<(MessageId, TurnMeter)>,
    subagents: HashMap<String, (MessageId, TurnMeter)>,
}

impl OpenTurn {
    /// Keeps in `session` what `envelope` adds to the open turn: each model
    /// request's spend as it completes, so a crash loses at most the request
    /// in flight, and the turn's length once it ends. A later prompt ends the
    /// turn before it, as the turn it starts is drawn apart from it. The end
    /// of a turn also forgets the records of calls that stored no output, and
    /// hands the turn to the efficiency recorder.
    pub fn record<'a>(
        &mut self,
        envelope: &Envelope,
        session: impl FnOnce() -> &'a mut StoredSession,
    ) {
        if let Some(subagent) = &envelope.subagent {
            if let Some(task) = envelope
                .task
                .as_ref()
                .filter(|task| task.task_id == subagent.task_id)
            {
                self.record_subagent(&task.invocation_id, &envelope.event, session);
            }
            return;
        }
        if let Some((_, meter)) = &mut self.main
            && efficiency::recording()
        {
            meter.observe(&envelope.event);
        }
        match &envelope.event {
            AgentEvent::UserExchangeAdmitted { group_id } => {
                if self
                    .main
                    .as_ref()
                    .is_some_and(|(prompt, _)| prompt == group_id)
                {
                    return;
                }
                let origin = match self.main {
                    Some(_) => TurnOrigin::Steer,
                    None => TurnOrigin::User,
                };
                if let Some((prompt, meter)) =
                    self.main.replace((*group_id, TurnMeter::new(origin, None)))
                {
                    end_main_turn(session(), prompt, meter, TurnEnd::Steered);
                }
            }
            AgentEvent::TurnComplete(turn) => {
                if let Some((prompt, _)) = &self.main {
                    session().add_turn_request(*prompt, request_totals(turn));
                }
            }
            AgentEvent::Done { reason, .. } => self.end_main(session(), done_end(reason)),
            AgentEvent::Error { .. } => self.end_main(session(), TurnEnd::Error),
            _ => {}
        }
    }

    fn end_main(&mut self, session: &mut StoredSession, end: TurnEnd) {
        if let Some((prompt, meter)) = self.main.take() {
            end_main_turn(session, prompt, meter, end);
        }
        session.drop_unstored_tool_records();
    }

    /// The same for a turn of the subagent run `invocation`, which a prompt
    /// it is told starts and the end of the run's prompt ends: a subagent's
    /// own turn end never reaches its parent.
    fn record_subagent<'a>(
        &mut self,
        invocation: &str,
        event: &AgentEvent,
        session: impl FnOnce() -> &'a mut StoredSession,
    ) {
        if let Some((_, meter)) = self.subagents.get_mut(invocation)
            && efficiency::recording()
        {
            meter.observe(event);
        }
        match event {
            AgentEvent::ChildUserMessage { id, .. } => {
                let open = self.subagents.get(invocation);
                if open.is_some_and(|(prompt, _)| prompt == id) {
                    return;
                }
                let origin = match open {
                    Some(_) => TurnOrigin::Steer,
                    None => TurnOrigin::User,
                };
                let parent = self.main.as_ref().map(|(prompt, _)| *prompt);
                if let Some((prompt, meter)) = self
                    .subagents
                    .insert(invocation.to_owned(), (*id, TurnMeter::new(origin, parent)))
                {
                    end_subagent_turn(session(), invocation, prompt, meter, TurnEnd::Steered);
                }
            }
            AgentEvent::TurnComplete(turn) => {
                if let Some((prompt, _)) = self.subagents.get(invocation) {
                    session().add_subagent_turn_request(invocation, *prompt, request_totals(turn));
                }
            }
            AgentEvent::SubagentFinished { end } => {
                if let Some((prompt, meter)) = self.subagents.remove(invocation) {
                    end_subagent_turn(session(), invocation, prompt, meter, subagent_end(end));
                }
            }
            _ => {}
        }
    }
}

fn end_main_turn(session: &mut StoredSession, prompt: MessageId, meter: TurnMeter, end: TurnEnd) {
    session.end_turn(prompt, elapsed_ms(meter.admitted()));
    if efficiency::recording() {
        let automatic = prompt_is_automatic(session, prompt);
        efficiency::record(meter.finish(
            TurnOwner {
                session_id: session.id,
                prompt_id: prompt,
                invocation_id: None,
                cwd: &session.cwd,
            },
            end,
            automatic,
        ));
    }
}

fn end_subagent_turn(
    session: &mut StoredSession,
    invocation: &str,
    prompt: MessageId,
    meter: TurnMeter,
    end: TurnEnd,
) {
    session.end_subagent_turn(invocation, prompt, elapsed_ms(meter.admitted()));
    if efficiency::recording() {
        efficiency::record(meter.finish(
            TurnOwner {
                session_id: session.id,
                prompt_id: prompt,
                invocation_id: Some(invocation),
                cwd: &session.cwd,
            },
            end,
            false,
        ));
    }
}

/// A prompt whose item says the session, not a person, wrote it.
fn prompt_is_automatic(session: &StoredSession, prompt: MessageId) -> bool {
    session
        .messages()
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            HistoryItemKind::User { origin, .. } if item.group_id == prompt => Some(*origin),
            _ => None,
        })
        .is_some_and(|origin| origin != UserOrigin::Turn)
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// What one model request adds to its turn, as the live `turnUsage` event
/// built from the same `turn` reports it.
fn request_totals(turn: &TurnCompleteEvent) -> TurnTotals {
    TurnTotals {
        input_tokens: turn.usage.input,
        output_tokens: turn.usage.output,
        cache_creation_input_tokens: turn.usage.cache_creation,
        cache_read_input_tokens: turn.usage.cache_read,
        cost_usd: turn.cost,
        model: turn.model.clone(),
        provider: turn.provider.clone(),
        duration_ms: None,
    }
}

pub fn recover_session_activity(session: &StoredSession) -> SessionActivity {
    if let Some(activity) = &session.meta.activity {
        return activity.clone();
    }
    let mut users = HashSet::new();
    for item in session.messages() {
        if item.stands_for.is_none()
            && matches!(
                item.kind,
                HistoryItemKind::User {
                    origin: UserOrigin::Turn,
                    ..
                }
            )
        {
            users.insert(item.group_id);
        }
    }
    SessionActivity {
        user_exchanges: users.len() as u64,
        ..SessionActivity::default()
    }
}

pub fn load_stored_session(
    id: SessionId,
    storage: &StateDir,
) -> Result<StoredSession, SessionError> {
    StoredSession::load(id, storage)
}

/// [`load_stored_session`] keeping the cursor the load produced, as
/// [`open_stored_session_with_cursor`] does for an open.
pub fn load_stored_session_with_cursor(
    id: SessionId,
    storage: &StateDir,
) -> Result<(StoredSession, SessionCursor), SessionError> {
    read_stored_session_with_cursor(id, storage, &|_| {}, false)
}

/// The same open, keeping the cursor the load produced. A caller that will
/// write the session back should hand this to its writer: without it the first
/// save has no cursor to diff against and rewrites every payload.
pub fn open_stored_session_with_cursor(
    id: SessionId,
    storage: &StateDir,
) -> Result<(StoredSession, SessionCursor), SessionError> {
    open_stored_session_with_cursor_observed(id, storage, &|_| {})
}

pub fn open_stored_session_with_cursor_observed(
    id: SessionId,
    storage: &StateDir,
    progress: &dyn Fn(SessionOpenEvent),
) -> Result<(StoredSession, SessionCursor), SessionError> {
    read_stored_session_with_cursor(id, storage, progress, true)
}

pub fn load_stored_session_observed(
    id: SessionId,
    storage: &StateDir,
    progress: &dyn Fn(SessionOpenEvent),
) -> Result<StoredSession, SessionError> {
    read_stored_session_with_cursor(id, storage, progress, false).map(|(session, _)| session)
}

fn read_stored_session_with_cursor(
    id: SessionId,
    storage: &StateDir,
    progress: &dyn Fn(SessionOpenEvent),
    record_open: bool,
) -> Result<(StoredSession, SessionCursor), SessionError> {
    let retry = SessionOpenRetry::new(id, progress, &|| false);
    let result = (|| {
        let database = SessionDatabase::open_for_session(storage, &retry)?;
        let loaded = database.load_with_cursor_for_session(id, &retry)?;
        if record_open {
            database.mark_opened_for_session(id, &retry)?;
        }
        Ok(loaded)
    })();
    progress(SessionOpenEvent::Finished);
    result
}

/// [`open_stored_session_with_cursor`] reading in only the tool outputs and
/// subagent histories `wanted` names, and reading only the reachability edges
/// of the unread streams it projects, asked again after each read. The rest
/// stays stored: saves keep it, and [`SessionDatabase::hydrate`] reads it in.
pub(crate) fn open_stored_session_selective_with_cursor(
    id: SessionId,
    storage: &StateDir,
    wanted: impl Fn(&StoredSession, &UnreadEdges) -> ProjectedRows,
) -> Result<Selective, SessionError> {
    opened_by_user(id, storage, |database, retry| {
        database.load_projecting_for_session::<_, _, _, StreamEdges>(id, retry, wanted)
    })
}

/// [`open_stored_session_selective_with_cursor`] that also answers, from the same read, the
/// outputs and records [`open_stored_session_shown`] reads of the calls `shown` names.
pub(crate) fn open_stored_session_selective_shown(
    id: SessionId,
    storage: &StateDir,
    wanted: impl Fn(&StoredSession, &UnreadEdges) -> ProjectedRows,
    shown: impl Fn(&StoredSession) -> Vec<String>,
) -> Result<SelectiveShown, SessionError> {
    opened_by_user(id, storage, |database, retry| {
        database.load_projecting_shown_for_session::<_, _, _, StreamEdges>(id, retry, wanted, shown)
    })
}

/// The user opening the session to read it, as [`open_stored_session`]
/// records, with the outputs of only the calls `shown` names and without its
/// subagents' conversations. It is never saved back.
pub fn open_stored_session_shown(
    id: SessionId,
    storage: &StateDir,
    shown: impl Fn(&StoredSession) -> Vec<String>,
) -> Result<StoredSession, SessionError> {
    opened_by_user(id, storage, |database, retry| {
        database.load_shown_for_session(id, retry, shown)
    })
}

/// What `load` reads of session `id`, recorded as the user opening it.
fn opened_by_user<T>(
    id: SessionId,
    storage: &StateDir,
    load: impl FnOnce(&SessionDatabase, &SessionOpenRetry<'_>) -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    let retry = SessionOpenRetry::new(id, &|_| {}, &|| false);
    let database = SessionDatabase::open_for_session(storage, &retry)?;
    let loaded = load(&database, &retry)?;
    database.mark_opened_for_session(id, &retry)?;
    Ok(loaded)
}

/// A load that is the user opening the session: resume, `--continue`, the
/// picker, an ACP `session/load`. Records the activity retention keys on.
pub fn open_stored_session(
    id: SessionId,
    storage: &StateDir,
) -> Result<StoredSession, SessionError> {
    open_stored_session_with_cursor(id, storage).map(|(session, _)| session)
}

pub fn latest_stored_session(
    cwd: &str,
    storage: &StateDir,
) -> Result<Option<StoredSession>, SessionError> {
    StoredSession::latest(cwd, storage)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::DoneReason;
    use crate::mcp::kind::McpServerKind;
    use crate::tools::{ToolEffect, ToolFailure};
    use crate::types::{
        AbandonReason, Answer, AnswerSheet, Answerer, QuestionOption, SubagentEnd, SubagentInfo,
        TaskProvenance, ToolDoneEvent, ToolStartEvent,
    };
    use crate::{
        IndexDirectoryEntry, IndexDirectoryEntryKind, IndexLine, IndexLineSemantic, IndexOutput,
        IndexSourceRange, ShellFilterInfo, ShellOutput,
    };
    use crate::{McpBlock, McpOutput};
    use caudra_providers::{Billing, ContentBlock, Message, Role};
    use caudra_storage::efficiency::{TurnRecord, UsagePurpose};
    use caudra_storage::id::ItemId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::sessions::StoredSubagentTaskSpec;
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;

    const CWD: &str = "/repo";
    const MODEL: &str = "anthropic/test";
    const LOAD_IS_NOT_ACTIVITY: &str = "a recovery scan or retitle must not count as opening";
    const OPEN_IS_ACTIVITY: &str = "opening a session must record last_opened_at";
    const ANSWER_CALL: &str = "question-call";
    const ANSWER_HEADER: &str = "Transfer channel";
    const ANSWER_QUESTION: &str = "How should bytes move?";
    const ANSWER_LABEL: &str = "Signed URLs";
    const ANSWER_DESCRIPTION: &str = "Mint short-lived URLs instead of returning bytes";
    const ANSWERS_EXPECTED: &str = "the transcript keeps the structured answers";
    const FORM_NOT_PERSISTED: &str = "the form lives in the tool call input, not the result";
    const FORM_COMES_FROM_INPUT: &str = "a bare answer is filled in from the input on restore";
    const ANSWER_NOTE: &str = "Keep the bucket private";
    const NOTE_PERSISTED: &str = "the note the user wrote is stored with the picks";
    const RECORDED_CALL: &str = "recorded-call";
    const RECORDED_TOOL: &str = "shell";
    const RECORDED_DURATION_MS: u64 = 42;
    const RECORDED_ANNOTATION: &str = "2 files · ~9 tokens";
    const RECORDED_TOKENS: u32 = 9;
    const STORED_CALL: &str = "stored-call";
    const REQUEST_TOKENS: u64 = 10;
    const REQUEST_COST: f64 = 0.5;
    const REQUEST_PROVIDER: &str = "anthropic";
    const LAST_REQUEST_MODEL: &str = "anthropic/last";
    const CHILD_TASK: &str = "child-task";
    const CHILD_INVOCATION: &str = "child-invocation";
    const OTHER_TASK: &str = "other-task";
    const HIGH_EFFORT: &str = "high";

    fn call_started(early: bool) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: RECORDED_CALL.into(),
            tool: RECORDED_TOOL.into(),
            effect: ToolEffect::Unknown,
            summary: RECORDED_TOOL.into(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            early,
        }))
    }

    fn call_done(failure: Option<ToolFailure>) -> AgentEvent {
        let mut done = ToolDoneEvent::error(RECORDED_CALL.into(), "");
        done.is_error = false;
        done.accounting.source = Some(RECORDED_TOOL.into());
        done.accounting.outcome = Some(ToolOutcome::Ok);
        done.accounting.duration_ms = RECORDED_DURATION_MS;
        if let Some(failure) = failure {
            done = done.with_failure(failure);
        }
        AgentEvent::ToolDone(Box::new(done))
    }

    fn call_annotated() -> AgentEvent {
        let AgentEvent::ToolDone(mut done) = call_done(None) else {
            unreachable!("call_done is a ToolDone");
        };
        done.annotation = Some(RECORDED_ANNOTATION.into());
        done.accounting.result_tokens = Some(RECORDED_TOKENS);
        AgentEvent::ToolDone(done)
    }

    fn call_abandoned(finished: bool) -> AgentEvent {
        AgentEvent::ToolAbandoned {
            id: RECORDED_CALL.into(),
            reason: AbandonReason::StreamReset,
            finished,
        }
    }

    fn finished(outcome: ToolOutcome) -> ToolCallRecord {
        ToolCallRecord {
            duration_ms: Some(RECORDED_DURATION_MS),
            outcome: Some(outcome),
            ..ToolCallRecord::default()
        }
    }

    fn adopted(revised: bool) -> ToolCallRecord {
        let mut record = finished(ToolOutcome::Ok);
        record.adopt(revised);
        record
    }

    fn abandoned(mut record: ToolCallRecord, finished: bool) -> ToolCallRecord {
        record.abandon(Abandonment {
            reason: AbandonReason::StreamReset,
            finished,
        });
        record
    }

    #[test_case(vec![call_started(false), call_done(None)], finished(ToolOutcome::Ok) ; "an_ordinary_call")]
    #[test_case(
        vec![call_started(false), call_annotated()],
        ToolCallRecord {
            annotation: Some(RECORDED_ANNOTATION.into()),
            result_tokens: Some(RECORDED_TOKENS),
            ..finished(ToolOutcome::Ok)
        }
        ; "a_call_whose_card_quoted_an_estimate"
    )]
    #[test_case(
        vec![call_started(false), call_done(Some(ToolFailure::Cancelled))],
        finished(ToolOutcome::Cancelled)
        ; "a_cancelled_call"
    )]
    #[test_case(
        vec![call_started(true), call_done(None)],
        ToolCallRecord { provenance: Some(Provenance::Early), ..finished(ToolOutcome::Ok) }
        ; "an_early_call_nothing_took_yet"
    )]
    #[test_case(
        vec![
            call_started(true),
            call_done(None),
            AgentEvent::ToolAdopted { id: RECORDED_CALL.into(), revised: true },
        ],
        adopted(true)
        ; "an_early_call_adopted_with_revised_arguments"
    )]
    #[test_case(
        vec![call_started(true), call_done(None), call_abandoned(true)],
        abandoned(finished(ToolOutcome::Ok), true)
        ; "an_early_call_abandoned_once_finished"
    )]
    #[test_case(
        vec![call_started(true), call_abandoned(false)],
        abandoned(ToolCallRecord::default(), false)
        ; "an_early_call_abandoned_mid_flight"
    )]
    #[test_case(
        vec![call_started(true), call_abandoned(false), call_started(false), call_done(None)],
        finished(ToolOutcome::Ok)
        ; "a_call_written_again_under_an_abandoned_id"
    )]
    fn the_events_of_a_call_are_kept_as_its_record(events: Vec<AgentEvent>, kept: ToolCallRecord) {
        let mut session = StoredSession::new(MODEL, CWD);

        for event in &events {
            record_tool_call(event, || &mut session);
        }

        assert_eq!(session.tool_records()[RECORDED_CALL], kept);
    }

    fn main_run(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: 0,
            task: None,
        }
    }

    fn admitted(prompt: MessageId) -> AgentEvent {
        AgentEvent::UserExchangeAdmitted { group_id: prompt }
    }

    fn request(cost: Option<f64>, model: &str) -> AgentEvent {
        AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: Message::default(),
            usage: TokenUsage {
                input: REQUEST_TOKENS,
                output: REQUEST_TOKENS,
                cache_creation: REQUEST_TOKENS,
                cache_read: REQUEST_TOKENS,
                reasoning: 0,
            },
            model: model.into(),
            provider: REQUEST_PROVIDER.into(),
            purpose: LedgerPurpose::Chat,
            interrupted: false,
            cost,
            billing: Billing::Api,
            provider_account: None,
            context_size: None,
            context_window: 0,
        }))
    }

    fn turn_done() -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    /// `requests` model requests of one turn, summed, each costing
    /// [`REQUEST_COST`] when `priced`.
    fn spent(requests: u32, priced: bool, ended: bool) -> TurnTotals {
        let requests_made = u64::from(requests);
        TurnTotals {
            input_tokens: requests_made * REQUEST_TOKENS,
            output_tokens: requests_made * REQUEST_TOKENS,
            cache_creation_input_tokens: requests_made * REQUEST_TOKENS,
            cache_read_input_tokens: requests_made * REQUEST_TOKENS,
            cost_usd: priced.then(|| f64::from(requests) * REQUEST_COST),
            model: LAST_REQUEST_MODEL.into(),
            provider: REQUEST_PROVIDER.into(),
            duration_ms: ended.then_some(0),
        }
    }

    #[test_case(
        |first, _| vec![admitted(first), request(Some(REQUEST_COST), MODEL), request(Some(REQUEST_COST), LAST_REQUEST_MODEL), turn_done()],
        |first, _| vec![(first, spent(2, true, true))]
        ; "a_turn_that_ended"
    )]
    #[test_case(
        |first, _| vec![admitted(first), request(None, LAST_REQUEST_MODEL)],
        |first, _| vec![(first, spent(1, false, false))]
        ; "a_turn_still_running"
    )]
    #[test_case(
        |first, later| vec![admitted(first), request(Some(REQUEST_COST), LAST_REQUEST_MODEL), admitted(later), request(None, LAST_REQUEST_MODEL)],
        |first, later| vec![(first, spent(1, true, true)), (later, spent(1, false, false))]
        ; "a_turn_a_later_prompt_ended"
    )]
    #[test_case(
        |first, _| vec![admitted(first), request(Some(REQUEST_COST), LAST_REQUEST_MODEL), turn_done(), request(Some(REQUEST_COST), MODEL)],
        |first, _| vec![(first, spent(1, true, true))]
        ; "a_request_after_the_turn_ended"
    )]
    #[test_case(
        |first, _| vec![admitted(first), turn_done()],
        |_, _| vec![]
        ; "a_turn_that_made_no_request"
    )]
    fn a_turn_keeps_what_its_requests_spent_and_how_long_it_ran(
        events: fn(MessageId, MessageId) -> Vec<AgentEvent>,
        kept: fn(MessageId, MessageId) -> Vec<(MessageId, TurnTotals)>,
    ) {
        let (first, later) = (MessageId::generate(), MessageId::generate());
        let mut session = StoredSession::new(MODEL, CWD);
        let mut turn = OpenTurn::default();

        for event in events(first, later) {
            turn.record(&main_run(event), || &mut session);
        }

        let mut stored = session.turn_totals().clone();
        for totals in stored.values_mut() {
            totals.duration_ms = totals.duration_ms.map(|_| 0);
        }
        assert_eq!(stored, kept(first, later).into_iter().collect());
    }

    /// An event of the subagent run [`CHILD_INVOCATION`], relayed under the
    /// identity of the subagent `task_id`.
    fn subagent_run(event: AgentEvent, task_id: &str) -> Envelope {
        Envelope {
            event,
            subagent: Some(SubagentInfo {
                parent_tool_use_id: ANSWER_CALL.into(),
                task_id: task_id.into(),
                name: CHILD_TASK.into(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: None,
                control: None,
            }),
            run_id: 0,
            task: Some(Arc::new(TaskProvenance {
                session_id: SessionId::generate(),
                task_id: CHILD_TASK.into(),
                invocation_id: CHILD_INVOCATION.into(),
            })),
        }
    }

    fn told(prompt: MessageId) -> AgentEvent {
        AgentEvent::ChildUserMessage {
            id: prompt,
            text: ANSWER_QUESTION.into(),
        }
    }

    fn finished_prompt() -> AgentEvent {
        AgentEvent::SubagentFinished {
            end: SubagentEnd::Completed {
                output: ANSWER_NOTE.into(),
            },
        }
    }

    #[test_case(CHILD_TASK => true ; "its_own_run")]
    #[test_case(OTHER_TASK => false ; "a_nested_subagent_under_its_run")]
    fn a_subagent_turn_is_kept_under_its_run_apart_from_the_main_conversation(
        task_id: &str,
    ) -> bool {
        let (main, first, later) = (
            MessageId::generate(),
            MessageId::generate(),
            MessageId::generate(),
        );
        let mut session = StoredSession::new(MODEL, CWD);
        let mut turn = OpenTurn::default();

        turn.record(&main_run(admitted(main)), || &mut session);
        for event in [
            told(first),
            request(Some(REQUEST_COST), LAST_REQUEST_MODEL),
            told(later),
            request(None, LAST_REQUEST_MODEL),
            finished_prompt(),
        ] {
            turn.record(&subagent_run(event, task_id), || &mut session);
        }
        turn.record(
            &main_run(request(Some(REQUEST_COST), LAST_REQUEST_MODEL)),
            || &mut session,
        );
        turn.record(&main_run(turn_done()), || &mut session);

        let ended = |turns: &HashMap<MessageId, TurnTotals>| -> HashMap<MessageId, TurnTotals> {
            turns
                .iter()
                .map(|(prompt, totals)| {
                    let duration_ms = totals.duration_ms.map(|_| 0);
                    (
                        *prompt,
                        TurnTotals {
                            duration_ms,
                            ..totals.clone()
                        },
                    )
                })
                .collect()
        };
        assert_eq!(
            ended(session.turn_totals()),
            HashMap::from([(main, spent(1, true, true))])
        );
        let kept = session.subagent_turn_totals().get(CHILD_INVOCATION);
        if let Some(turns) = kept {
            assert_eq!(
                ended(turns),
                HashMap::from([
                    (first, spent(1, true, true)),
                    (later, spent(1, false, true))
                ])
            );
        }
        kept.is_some()
    }

    fn started(thinking: Option<&str>) -> AgentEvent {
        AgentEvent::MessageStarted {
            id: MessageId::generate(),
            model: MODEL.into(),
            thinking: thinking.map(str::to_owned),
        }
    }

    fn compaction() -> AgentEvent {
        let AgentEvent::TurnComplete(mut turn) = request(None, MODEL) else {
            unreachable!("request is a TurnComplete");
        };
        turn.purpose = LedgerPurpose::Compaction;
        AgentEvent::TurnComplete(turn)
    }

    fn call_failed() -> AgentEvent {
        AgentEvent::ToolDone(Box::new(ToolDoneEvent::error(RECORDED_CALL.into(), "")))
    }

    fn ended(reason: DoneReason) -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason,
        }
    }

    /// What the recorder got of each finished turn: its prompt, how it came
    /// and how it ended, its calls and failed calls, and per model use its
    /// purpose, effort, steps and unpriced requests.
    type Metered = (
        MessageId,
        TurnOrigin,
        TurnEnd,
        u32,
        u32,
        Vec<(UsagePurpose, String, u32, u32)>,
    );

    fn metered(turn: &TurnRecord) -> Metered {
        (
            turn.prompt_id,
            turn.origin,
            turn.end,
            turn.tool_calls,
            turn.tool_errors,
            turn.models
                .iter()
                .map(|used| (used.purpose, used.effort.clone(), used.steps, used.unpriced))
                .collect(),
        )
    }

    fn chat(effort: &str, steps: u32, unpriced: u32) -> (UsagePurpose, String, u32, u32) {
        (UsagePurpose::Chat, effort.into(), steps, unpriced)
    }

    #[test_case(
        |first, _| vec![admitted(first), started(Some(HIGH_EFFORT)), call_started(false), call_failed(), request(Some(REQUEST_COST), MODEL), compaction(), started(None), request(None, MODEL), ended(DoneReason::EndTurn)],
        |first, _| vec![(first, TurnOrigin::User, TurnEnd::Finished, 1, 1, vec![chat(HIGH_EFFORT, 1, 0), (UsagePurpose::Compaction, HIGH_EFFORT.into(), 1, 1), chat("", 1, 1)])]
        ; "a_finished_turn_with_compaction_and_a_failed_call"
    )]
    #[test_case(
        |first, later| vec![admitted(first), request(Some(REQUEST_COST), MODEL), admitted(later), request(Some(REQUEST_COST), MODEL), ended(DoneReason::Cancelled)],
        |first, later| vec![(first, TurnOrigin::User, TurnEnd::Steered, 0, 0, vec![chat("", 1, 0)]), (later, TurnOrigin::Steer, TurnEnd::Cancelled, 0, 0, vec![chat("", 1, 0)])]
        ; "a_turn_a_message_steered"
    )]
    #[test_case(
        |first, _| vec![admitted(first), request(Some(REQUEST_COST), MODEL), request(Some(REQUEST_COST), MODEL), ended(DoneReason::MaxTurns)],
        |first, _| vec![(first, TurnOrigin::User, TurnEnd::MaxSteps, 0, 0, vec![chat("", 2, 0)])]
        ; "a_turn_out_of_steps"
    )]
    #[test_case(
        |first, _| vec![admitted(first), AgentEvent::Error { message: ANSWER_NOTE.into() }],
        |first, _| vec![(first, TurnOrigin::User, TurnEnd::Error, 0, 0, vec![])]
        ; "a_turn_that_failed"
    )]
    #[test_case(
        |_, _| vec![request(Some(REQUEST_COST), MODEL), ended(DoneReason::EndTurn)],
        |_, _| vec![]
        ; "work_no_prompt_started"
    )]
    fn a_finished_turn_is_metered_for_the_efficiency_view(
        events: fn(MessageId, MessageId) -> Vec<AgentEvent>,
        kept: fn(MessageId, MessageId) -> Vec<Metered>,
    ) {
        let (first, later) = (MessageId::generate(), MessageId::generate());
        let mut session = StoredSession::new(MODEL, CWD);
        let mut turn = OpenTurn::default();

        for event in events(first, later) {
            turn.record(&main_run(event), || &mut session);
        }

        let recorded = efficiency::take_recorded();
        assert_eq!(
            recorded.iter().map(metered).collect::<Vec<_>>(),
            kept(first, later)
        );
        assert!(
            recorded
                .iter()
                .all(|turn| turn.session_id == session.id && turn.cwd == CWD)
        );
    }

    #[test]
    fn a_subagent_turn_is_metered_under_the_main_prompt_it_began_in() {
        let (main, first, later) = (
            MessageId::generate(),
            MessageId::generate(),
            MessageId::generate(),
        );
        let mut session = StoredSession::new(MODEL, CWD);
        let mut turn = OpenTurn::default();

        turn.record(&main_run(admitted(main)), || &mut session);
        for event in [
            told(first),
            request(Some(REQUEST_COST), MODEL),
            told(later),
            finished_prompt(),
        ] {
            turn.record(&subagent_run(event, CHILD_TASK), || &mut session);
        }
        turn.record(&main_run(turn_done()), || &mut session);

        let recorded: Vec<_> = efficiency::take_recorded()
            .into_iter()
            .map(|turn| {
                (
                    turn.prompt_id,
                    turn.invocation_id,
                    turn.parent_prompt,
                    turn.origin,
                    turn.end,
                )
            })
            .collect();
        let child = Some(CHILD_INVOCATION.to_owned());
        assert_eq!(
            recorded,
            [
                (
                    first,
                    child.clone(),
                    Some(main),
                    TurnOrigin::User,
                    TurnEnd::Steered
                ),
                (
                    later,
                    child,
                    Some(main),
                    TurnOrigin::Steer,
                    TurnEnd::Finished
                ),
                (main, None, None, TurnOrigin::User, TurnEnd::Finished),
            ]
        );
    }

    #[test]
    fn the_end_of_a_turn_forgets_the_records_of_calls_that_stored_no_output() {
        let mut session = StoredSession::new(MODEL, CWD);
        let mut turn = OpenTurn::default();
        session.insert_tool_output(STORED_CALL.into(), ToolOutput::Plain(RECORDED_TOOL.into()));
        session.amend_tool_record(STORED_CALL, |record| *record = finished(ToolOutcome::Ok));

        for event in [
            admitted(MessageId::generate()),
            call_started(true),
            turn_done(),
        ] {
            record_tool_call(&event, || &mut session);
            turn.record(&main_run(event), || &mut session);
        }

        assert_eq!(
            session.tool_records().keys().collect::<Vec<_>>(),
            [STORED_CALL]
        );
    }

    #[test_case(0; "legacy_zero")]
    #[test_case(29; "legacy_nonzero")]
    fn session_activity_recovery_deduplicates_groups_and_versions(legacy_turns: u64) {
        let mut session = StoredSession::new(MODEL, CWD);
        session.meta.activity = None;
        session.meta.turns = legacy_turns;
        let response = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER_NOTE.into(),
            }],
            ..Message::default()
        };
        let mut history = crate::History::new(vec![
            Message::user(ANSWER_QUESTION.into()),
            response.clone(),
            Message::synthetic(ANSWER_NOTE.into()),
        ])
        .into_items();
        let mut copy = history[0].clone();
        copy.id = ItemId::generate();
        history.push(copy.clone());
        copy.id = ItemId::generate();
        copy.group_id = MessageId::generate();
        copy.stands_for = Some(history[0].id);
        history.push(copy);
        session.replace_messages(history);
        let child = crate::History::new(vec![response]).into_items();
        session.set_subagent_history(ANSWER_CALL.into(), child.clone(), None);
        session.set_subagent_history(
            ANSWER_LABEL.into(),
            child,
            Some(StoredSubagentTaskSpec::version()),
        );
        let activity = recover_session_activity(&session);
        assert_eq!(activity.user_exchanges, 1);
        assert_eq!(activity.main_model_turns, 0);
        assert_eq!(activity.subagent_model_turns, 0);
        assert!(!activity.complete);
        session.meta.activity = Some(activity.clone());
        session.replace_messages(Vec::new());
        assert_eq!(recover_session_activity(&session), activity);
    }

    #[test]
    fn session_activity_recovery_keeps_new_zero_exact() {
        let session = StoredSession::new(MODEL, CWD);
        assert_eq!(recover_session_activity(&session), SessionActivity::new());
    }

    #[test]
    fn only_opening_a_session_counts_as_activity() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        session.save(&storage).unwrap();
        let last_opened_at = || {
            SessionDatabase::open(&storage)
                .unwrap()
                .session_facts(None)
                .unwrap()[0]
                .last_opened_at
        };

        load_stored_session(id, &storage).unwrap();
        assert_eq!(last_opened_at(), None, "{LOAD_IS_NOT_ACTIVITY}");

        load_stored_session_observed(id, &storage, &|_| {}).unwrap();
        assert_eq!(last_opened_at(), None, "{LOAD_IS_NOT_ACTIVITY}");

        open_stored_session(id, &storage).unwrap();
        assert!(last_opened_at().is_some(), "{OPEN_IS_ACTIVITY}");
    }

    #[test_case(true; "opened")]
    #[test_case(false; "missing")]
    fn observed_open_finishes_progress_on_either_result(saved: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        if saved {
            session.save(&storage).unwrap();
        }
        let events = Mutex::new(Vec::new());
        let opened = open_stored_session_with_cursor_observed(session.id, &storage, &|event| {
            events.lock().unwrap().push(event);
        });
        if saved {
            let (loaded, cursor) = opened.unwrap();
            assert_eq!(loaded.id, session.id);
            assert_eq!(cursor.session_id(), session.id);
            assert_eq!(loaded.updated_at, session.updated_at);
            assert_eq!(
                loaded.persisted_write_version(),
                session.persisted_write_version()
            );
        } else {
            assert!(opened.is_err());
        }
        assert_eq!(*events.lock().unwrap(), [SessionOpenEvent::Finished]);
    }

    fn native_file_index() -> ToolOutput {
        ToolOutput::Index(IndexOutput::File {
            path: "/repo/src/lib.rs".into(),
            relative_path: "src/lib.rs".into(),
            language: "rust".into(),
            skeleton: "fns:\n  pub run() [2]".into(),
            lines: vec![IndexLine {
                output_line: 2,
                text: "  pub run() [2]".into(),
                semantic: IndexLineSemantic::Item,
                body: Some("  pub run()".into()),
                source_range: Some(IndexSourceRange {
                    start_line: 2,
                    end_line: 2,
                }),
            }],
            source_line_count: 2,
            parse_error: false,
            truncated: false,
            instructions: None,
            state: Some(serde_json::json!({"kind": "file", "language": "rust"})),
        })
    }

    fn native_directory_index() -> ToolOutput {
        ToolOutput::Index(IndexOutput::Directory {
            path: "/repo".into(),
            relative_path: ".".into(),
            entries: vec![IndexDirectoryEntry {
                name: "src".into(),
                kind: IndexDirectoryEntryKind::Directory,
            }],
            total_count: 2,
            truncated: true,
            listing: "src/\n[truncated]".into(),
            instructions: None,
            state: Some(serde_json::json!({
                "kind": "directory",
                "listing": "src/",
                "truncated": true
            })),
        })
    }

    #[test_case(native_file_index() ; "file")]
    #[test_case(native_directory_index() ; "directory")]
    fn native_index_output_survives_persisted_session_roundtrip(output: ToolOutput) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let expected = serde_json::to_value(&output).unwrap();
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        session.insert_tool_output("index-call".into(), output);
        session.save(&storage).unwrap();

        let loaded = load_stored_session(id, &storage).unwrap();
        let actual = loaded.tool_outputs().get("index-call").unwrap();

        assert_eq!(serde_json::to_value(actual.as_ref()).unwrap(), expected);
        assert!(matches!(actual.as_ref(), ToolOutput::Index(_)));
    }

    #[test]
    fn mcp_output_survives_persisted_session_roundtrip() {
        let output = ToolOutput::Mcp(McpOutput {
            blocks: vec![
                McpBlock::Text {
                    text: "{\"a\":1}".into(),
                },
                McpBlock::Image {
                    mime_type: Some("image/png".into()),
                    bytes: 12,
                },
                McpBlock::Structured {
                    value: serde_json::json!({"k": [1, 2]}),
                },
            ],
            kind: Some(McpServerKind::Executor),
            is_error: true,
            ..McpOutput::default()
        });
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let expected = serde_json::to_value(&output).unwrap();
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        session.insert_tool_output("mcp-call".into(), output);
        session.save(&storage).unwrap();

        let loaded = load_stored_session(id, &storage).unwrap();
        let actual = loaded.tool_outputs().get("mcp-call").unwrap();

        assert_eq!(serde_json::to_value(actual.as_ref()).unwrap(), expected);
        assert!(matches!(actual.as_ref(), ToolOutput::Mcp(_)));
    }

    #[test]
    fn native_shell_output_survives_persisted_session_roundtrip() {
        let output = ToolOutput::Shell(ShellOutput {
            model_text: "filtered\n\n[shell status: exit code 0]".into(),
            relative_workdir: ".".into(),
            timeout_ms: 120_000,
            duration_ms: 10,
            exit_code: Some(0),
            signal: None,
            timed_out: false,
            output_limit_exceeded: false,
            final_sequence: 1,
            stdout_utf8_bytes: 3,
            stderr_utf8_bytes: 0,
            stdout: "raw".into(),
            stderr: String::new(),
            stdout_capture_truncated: false,
            stderr_capture_truncated: false,
            stdout_preview_truncated: false,
            stderr_preview_truncated: false,
            stdout_redraws_collapsed: 190,
            stderr_redraws_collapsed: 0,
            filter: Some(ShellFilterInfo {
                stages: vec!["make".into(), "progress".into()],
                unfiltered_utf8_bytes: 100,
                filtered_utf8_bytes: 20,
            }),
        });
        let expected = serde_json::to_value(&output).unwrap();
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        session.insert_tool_output("shell-call".into(), output);

        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        session.save(&storage).unwrap();
        let loaded = load_stored_session(id, &storage).unwrap();
        let actual = loaded.tool_outputs().get("shell-call").unwrap();

        assert_eq!(serde_json::to_value(actual.as_ref()).unwrap(), expected);
        assert_eq!(actual.as_text(), "filtered\n\n[shell status: exit code 0]");
    }

    fn answered_call(storage: &StateDir, output: ToolOutput) -> Arc<ToolOutput> {
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        session.insert_tool_output(ANSWER_CALL.into(), output);
        session.save(storage).unwrap();
        load_stored_session(id, storage)
            .unwrap()
            .tool_outputs()
            .get(ANSWER_CALL)
            .unwrap()
            .clone()
    }

    /// The form is the tool call's input, and an answer is restored against it.
    /// Persisting it a second time under the result would only let the two
    /// disagree, so the stored payload stays the picks alone.
    #[test]
    fn a_stored_answer_keeps_the_picks_and_not_the_form() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let output = ToolOutput::Answers(vec![formed_answer()].into());

        let actual = answered_call(&storage, output);

        let ToolOutput::Answers(AnswerSheet { answers, .. }) = actual.as_ref() else {
            panic!("{ANSWERS_EXPECTED}");
        };
        assert_eq!(answers[0].header, ANSWER_HEADER);
        assert_eq!(answers[0].labels, [ANSWER_LABEL]);
        assert!(answers[0].question.is_empty(), "{FORM_NOT_PERSISTED}");
        assert!(answers[0].options.is_empty(), "{FORM_NOT_PERSISTED}");
        assert_eq!(
            serde_json::to_value(actual.as_ref()).unwrap(),
            serde_json::json!({ "Answers": [{ "header": ANSWER_HEADER, "labels": [ANSWER_LABEL] }] }),
            "{FORM_NOT_PERSISTED}"
        );
    }

    /// Every answer written before the card drew the form is stored this way,
    /// so the bare shape has to keep loading.
    #[test]
    fn an_answer_stored_without_its_form_still_loads() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let bare: ToolOutput = serde_json::from_value(
            serde_json::json!({ "Answers": [{ "header": ANSWER_HEADER, "labels": [ANSWER_LABEL] }] }),
        )
        .unwrap();

        let actual = answered_call(&storage, bare);

        let ToolOutput::Answers(AnswerSheet { answers, .. }) = actual.as_ref() else {
            panic!("{ANSWERS_EXPECTED}");
        };
        assert_eq!(answers[0].labels, [ANSWER_LABEL]);
        assert!(answers[0].question.is_empty(), "{FORM_COMES_FROM_INPUT}");
        assert!(answers[0].options.is_empty(), "{FORM_COMES_FROM_INPUT}");
    }

    #[test]
    fn a_stored_answer_keeps_the_users_note() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let output = ToolOutput::Answers(AnswerSheet {
            answers: vec![formed_answer()],
            note: ANSWER_NOTE.into(),
        });

        let actual = answered_call(&storage, output);

        let ToolOutput::Answers(sheet) = actual.as_ref() else {
            panic!("{ANSWERS_EXPECTED}");
        };
        assert_eq!(sheet.answers[0].labels, [ANSWER_LABEL]);
        assert_eq!(sheet.note, ANSWER_NOTE, "{NOTE_PERSISTED}");
        assert_eq!(
            serde_json::to_value(actual.as_ref()).unwrap(),
            serde_json::json!({ "Answers": {
                "answers": [{ "header": ANSWER_HEADER, "labels": [ANSWER_LABEL] }],
                "note": ANSWER_NOTE,
            } }),
            "{FORM_NOT_PERSISTED}"
        );
    }

    fn formed_answer() -> Answer {
        Answer {
            header: ANSWER_HEADER.into(),
            labels: vec![ANSWER_LABEL.into()],
            question: ANSWER_QUESTION.into(),
            options: vec![QuestionOption {
                label: ANSWER_LABEL.into(),
                description: ANSWER_DESCRIPTION.into(),
            }],
            by: Answerer::User,
        }
    }
}
