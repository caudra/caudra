//! `_caudra/btw/*`: a side question beside a session's conversation, as the
//! TUI's `/btw` asks it. It reads the conversation as it stands, answers with
//! read-only tools, and never enters the transcript or waits on a turn. The
//! session's owner runs it and tells every attached client.

use std::ops::Not;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId, SessionUpdate};
use caudra_agent::agent::aside::{
    AsideChange, AsideEvent, AsideQuestion, AsideStep, AsideStepKind, SuggestForm, SuggestQuestion,
};
use caudra_agent::command::CustomCommand;
use caudra_agent::incognito::{Steps, Update};
use caudra_agent::session::control::{
    AsideAdmission, AsideAsk, AsidePrompt, AsideRefusal, AsideRequest, ControlError, Controller,
    SessionCommand,
};
use caudra_agent::tools::ToolRegistry;
use caudra_agent::types::AgentEvent;
use caudra_config::spaces::SpaceContext;
use caudra_storage::paths;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::custom_question;
use crate::dispatch::ext_response;
use crate::errors::{control_error, invalid_params, invalid_request, parse_params};
use crate::outbound::{Caller, Outbound};
use crate::server::Server;
use crate::session::{Calls, interrupt, streamed};
use crate::translate::{self, MessageCursor};
use crate::{locked, structured};

pub(crate) const BTW_ASK: &str = "_caudra/btw/ask";
pub(crate) const BTW_CANCEL: &str = "_caudra/btw/cancel";
pub(crate) const BTW_STARTED: &str = "_caudra/btw/started";
pub(crate) const BTW_UPDATE: &str = "_caudra/btw/update";
pub(crate) const BTW_ENDED: &str = "_caudra/btw/ended";
pub(crate) const STILL_ANSWERING: &str = "a side question is still being answered";
pub(crate) const SEND_A_PROMPT_FIRST: &str =
    "this session has sent no request since it opened here: send a prompt first, then ask";
pub(crate) const NO_ASIDES: &str = "this session cannot answer side questions";
pub(crate) const NOTHING_TO_CATCH_UP: &str = "there is nothing to catch up on yet";
pub(crate) const EMPTY_QUESTION: &str = "the side question is empty";
pub(crate) const QUESTION_TOO_LARGE: &str = "the side question is over 64 KiB";
pub(crate) const CONTEXT_TOO_LARGE: &str = "the side question's form context is over 64 KiB";
pub(crate) const CONTEXT_EMPTY: &str = "the side question's form context is empty";
pub(crate) const CLARIFY_UNSUPPORTED: &str =
    "this session does not take side questions about a question form";
pub(crate) const CATCH_UP_WITH_QUESTION: &str =
    "a catch-up asks no question: send an empty `question` beside `catchUp`";
pub(crate) const CATCH_UP_FOCUS_TOO_LARGE: &str = "the catch-up's focus is over 64 KiB";
pub(crate) const CATCH_UP_ABOUT_A_FORM: &str = "a catch-up cannot be about a question form";
pub(crate) const SUMMARIZE_ALONE: &str = "a summary asks no question: send `summarize` without \
`question`, `catchUp`, `newThread`, `clarify`, or `suggest`";
pub(crate) const SUGGEST_ASKS_NOTHING: &str =
    "a suggestion asks no question: send `suggest` without `question` or `catchUp`";
pub(crate) const SUGGEST_WITHOUT_FORM: &str =
    "a suggestion needs the form: send `clarify` with its `questions` beside `suggest`";
pub(crate) const QUESTIONS_TOO_LARGE: &str =
    "the side question's form has over 64 questions, 64 options to one, or 64 KiB of labels";
const MAX_QUESTION_BYTES: usize = 64 * 1024;
/// Each question, and each option, grows the schema a suggestion's prompt carries.
const MAX_FORM_QUESTIONS: usize = 64;
const MAX_QUESTION_OPTIONS: usize = 64;
/// The `type` of a `_caudra/btw/update` that carries one of the run's `session/update`s.
const SESSION_STEP: &str = "session";
const EVENT_STEP: &str = "event";
const INCOGNITO_SESSION: &str = "incognito";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ask {
    session_id: SessionId,
    #[serde(default)]
    question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(default)]
    new_thread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clarify: Option<Clarify>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catch_up: Option<CatchUp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summarize: Option<Summarize>,
    #[serde(default, skip_serializing_if = "Not::not")]
    suggest: bool,
}

/// The question form waiting on an answer that a side question is about, as the client shows
/// it, and its questions in the order `context` numbers them, which a suggestion answers.
#[derive(Deserialize, Serialize)]
struct Clarify {
    context: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    questions: Vec<SuggestQuestion>,
}

/// The canned summary of the thread, as a message for `target`.
#[derive(Deserialize, Serialize)]
struct Summarize {
    target: SummaryTarget,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum SummaryTarget {
    /// The main conversation.
    Chat,
    /// Revisions to the plan waiting for approval.
    Plan,
}

/// The canned catch-up on the conversation, narrowed to `focus` when it names one.
#[derive(Deserialize, Serialize)]
struct CatchUp {
    #[serde(default)]
    focus: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    aside_id: String,
    run_id: u64,
}

impl Asked {
    fn run(run_id: u64) -> Self {
        Self {
            aside_id: run_id.to_string(),
            run_id,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<u64>,
}

#[derive(Serialize)]
struct Cancelled {
    cancelled: bool,
}

/// Which thread a published side question asks in, beside its change.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Origin<'a> {
    run_id: u64,
    thread_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    controller: Option<&'a Controller>,
    #[serde(skip_serializing_if = "Not::not")]
    clarifying: bool,
}

#[derive(Serialize)]
struct Started<'a> {
    question: &'a str,
}

/// The side question this server last started in a session it runs, which a
/// cancel that names no run stops.
#[derive(Clone, Default)]
pub(crate) struct Btw(Arc<Mutex<Option<u64>>>);

/// What an ACP client asks: a summary, a catch-up, a question, a new thread, or a question
/// about the form `clarify` names, or a suggested answer to it, asked in the thread of its own a
/// clarification keeps. A question naming one of the `custom` commands asks the command's text,
/// headed by the line as typed, as the TUI's `/btw` asks it, unless a session of `space` in `cwd`
/// may not run the command.
fn asked(
    ask: Ask,
    custom: &[CustomCommand],
    space: &SpaceContext,
    cwd: &Path,
) -> Result<AsidePrompt, AcpError> {
    let Ask {
        question,
        new_thread,
        clarify,
        catch_up,
        summarize,
        suggest,
        ..
    } = ask;
    if let Some(Summarize { target }) = summarize {
        return Ok(AsidePrompt::Question(match target {
            SummaryTarget::Chat => AsideAsk::summary(),
            SummaryTarget::Plan => AsideAsk::refine_plan(),
        }));
    }
    if let Some(CatchUp { focus }) = catch_up {
        return Ok(AsidePrompt::CatchUp(AsideAsk::catch_up(focus.trim())));
    }
    if let Some(Clarify { context, questions }) = clarify {
        return Ok(match suggest {
            true => AsidePrompt::Suggest {
                context,
                form: SuggestForm { questions },
            },
            false => AsidePrompt::Clarify {
                ask: question.into(),
                context,
            },
        });
    }
    let text = custom_question(custom, &question, space, cwd)
        .map_err(|refusal| invalid_params(&refusal.to_string()))?;
    let ask = match text {
        Some(text) => AsideAsk {
            header: question,
            question: AsideQuestion::text(text),
        },
        None => question.into(),
    };
    Ok(if new_thread {
        AsidePrompt::NewThread(ask)
    } else {
        AsidePrompt::Question(ask)
    })
}

/// The run the owner started for a question, or why it started none.
fn admitted(admission: Result<AsideAdmission, ControlError>) -> Result<u64, AcpError> {
    match admission {
        Ok(AsideAdmission::Started { run_id, .. }) => Ok(run_id),
        Ok(AsideAdmission::Busy) => Err(invalid_request(STILL_ANSWERING)),
        Ok(AsideAdmission::Unready) => Err(invalid_request(SEND_A_PROMPT_FIRST)),
        Ok(AsideAdmission::Refused(AsideRefusal::NothingToCatchUp)) => {
            Err(invalid_request(NOTHING_TO_CATCH_UP))
        }
        Ok(AsideAdmission::Refused(_)) | Err(ControlError::Unsupported(_)) => {
            Err(invalid_request(NO_ASIDES))
        }
        Err(error) => Err(control_error(error)),
    }
}

fn validated(ask: &Ask) -> Result<(), AcpError> {
    let questioned = !ask.question.trim().is_empty();
    if ask.summarize.is_some() {
        let beside = questioned
            || ask.catch_up.is_some()
            || ask.new_thread
            || ask.clarify.is_some()
            || ask.suggest;
        return if beside {
            Err(invalid_params(SUMMARIZE_ALONE))
        } else {
            Ok(())
        };
    }
    if ask.suggest {
        return match &ask.clarify {
            _ if questioned || ask.catch_up.is_some() => Err(invalid_params(SUGGEST_ASKS_NOTHING)),
            Some(clarify) if !clarify.questions.is_empty() => form_checked(clarify),
            _ => Err(invalid_params(SUGGEST_WITHOUT_FORM)),
        };
    }
    if let Some(catch_up) = &ask.catch_up {
        return if questioned {
            Err(invalid_params(CATCH_UP_WITH_QUESTION))
        } else if ask.clarify.is_some() {
            Err(invalid_params(CATCH_UP_ABOUT_A_FORM))
        } else if catch_up.focus.len() > MAX_QUESTION_BYTES {
            Err(invalid_params(CATCH_UP_FOCUS_TOO_LARGE))
        } else {
            Ok(())
        };
    }
    if !questioned {
        return Err(invalid_params(EMPTY_QUESTION));
    }
    if ask.question.len() > MAX_QUESTION_BYTES {
        return Err(invalid_params(QUESTION_TOO_LARGE));
    }
    ask.clarify.as_ref().map_or(Ok(()), form_checked)
}

fn form_checked(clarify: &Clarify) -> Result<(), AcpError> {
    let label_bytes: usize = clarify
        .questions
        .iter()
        .flat_map(|question| &question.labels)
        .map(String::len)
        .sum();
    if clarify.context.trim().is_empty() {
        Err(invalid_params(CONTEXT_EMPTY))
    } else if clarify.context.len() > MAX_QUESTION_BYTES {
        Err(invalid_params(CONTEXT_TOO_LARGE))
    } else if label_bytes > MAX_QUESTION_BYTES
        || clarify.questions.len() > MAX_FORM_QUESTIONS
        || clarify
            .questions
            .iter()
            .any(|question| question.labels.len() > MAX_QUESTION_OPTIONS)
    {
        Err(invalid_params(QUESTIONS_TOO_LARGE))
    } else {
        Ok(())
    }
}

/// A notification's params for `aside_id`: `body`'s fields beside the ids.
pub(crate) fn notice(sid: &SessionId, aside_id: &str, body: &impl Serialize) -> Value {
    let mut params = json!({ "sessionId": sid, "asideId": aside_id });
    extend(&mut params, body);
    params
}

fn extend(params: &mut Value, body: &impl Serialize) {
    if let (Some(params), Ok(Value::Object(body))) =
        (params.as_object_mut(), serde_json::to_value(body))
    {
        params.extend(body);
    }
}

/// The notification every client of `sid` gets of `event`, a side question
/// the session's owner runs.
pub(crate) fn published(sid: &SessionId, event: &AsideEvent) -> (&'static str, Value) {
    let origin = Origin {
        run_id: event.aside_id,
        thread_id: event.thread_id,
        task_id: event.task_id.as_deref(),
        controller: event.controller.as_ref(),
        clarifying: event.clarifying,
    };
    let mut params = notice(sid, &origin.run_id.to_string(), &origin);
    let method = match &event.change {
        AsideChange::Started { question } => {
            extend(&mut params, &Started { question });
            BTW_STARTED
        }
        AsideChange::Update { delta } => {
            extend(&mut params, delta);
            BTW_UPDATE
        }
        AsideChange::Ended { end } => {
            extend(&mut params, end);
            BTW_ENDED
        }
    };
    (method, params)
}

/// What the pump lends a side question's run for one of its steps.
pub(crate) struct AsideProjection<'a> {
    pub(crate) sid: &'a SessionId,
    pub(crate) registry: &'a ToolRegistry,
    pub(crate) cwd: &'a Path,
    pub(crate) home: Option<&'a Path>,
    pub(crate) outbound: &'a Outbound,
}

/// The live side question's run, whose messages and calls every attached client hears as
/// `session` steps of `_caudra/btw/update`.
#[derive(Default)]
pub(crate) struct AsideStream(Option<(u64, AsideRun)>);

struct AsideRun {
    controller: Option<Controller>,
    calls: Calls,
    cards: structured::Stream,
    reply: Option<MessageCursor>,
}

impl AsideStream {
    /// Follows the runs `event` starts and ends, so each step names who asked.
    pub(crate) fn heard(&mut self, event: &AsideEvent, cwd: &Path) {
        match event.change {
            AsideChange::Started { .. } => {
                self.0 = Some((event.aside_id, AsideRun::new(cwd, event.controller.clone())));
            }
            AsideChange::Ended { .. }
                if self
                    .0
                    .as_ref()
                    .is_some_and(|(live, _)| *live == event.aside_id) =>
            {
                self.0 = None;
            }
            _ => {}
        }
    }

    pub(crate) fn observe(&mut self, projection: &AsideProjection, step: AsideStep) {
        for params in self.updates(projection, step) {
            projection.outbound.notify_ext(BTW_UPDATE, params);
        }
    }

    /// The params of each update `step` makes of its run. Its events never reach the session's
    /// chat as notices, and what a running call printed reaches it only as its tail.
    fn updates(&mut self, projection: &AsideProjection, step: AsideStep) -> Vec<Value> {
        let AsideStep {
            aside_id,
            thread_id,
            task_id,
            clarifying,
            step,
        } = step;
        let AsideStepKind::Event(event) = step else {
            return Vec::new();
        };
        let run = match &mut self.0 {
            Some((live, run)) if *live == aside_id => run,
            slot => {
                &mut slot
                    .insert((aside_id, AsideRun::new(projection.cwd, None)))
                    .1
            }
        };
        let (notification, updates) = run.step(projection, &event, Some(aside_id));
        let origin = Origin {
            run_id: aside_id,
            thread_id,
            task_id: task_id.as_deref(),
            controller: run.controller.as_ref(),
            clarifying,
        };
        let aside = aside_id.to_string();
        let step = |kind: &str, field: &str, value| {
            let mut params = notice(projection.sid, &aside, &origin);
            params["type"] = kind.into();
            params[field] = value;
            params
        };
        notification
            .into_iter()
            .map(|event| step(EVENT_STEP, "notification", event))
            .chain(
                updates
                    .iter()
                    .map(|update| step(SESSION_STEP, "update", json!(update))),
            )
            .collect()
    }
}

impl AsideRun {
    fn new(cwd: &Path, controller: Option<Controller>) -> Self {
        Self {
            controller,
            calls: Calls::default(),
            cards: structured::Stream::new(cwd),
            reply: None,
        }
    }

    /// The notice and the updates `event` makes, the notice naming `run`.
    fn step(
        &mut self,
        projection: &AsideProjection,
        event: &AgentEvent,
        run: Option<u64>,
    ) -> (Option<Value>, Vec<SessionUpdate>) {
        let notification = match event {
            AgentEvent::BatchProgress(_)
            | AgentEvent::CodeProgress(_)
            | AgentEvent::Decision(_)
            | AgentEvent::DecisionPending(_)
            | AgentEvent::DecisionSettled(_)
            | AgentEvent::PromptProgress { .. }
            | AgentEvent::RequestWait { .. }
            | AgentEvent::ProviderStall(_)
            | AgentEvent::Retry { .. }
            | AgentEvent::ToolAnnotation { .. }
            | AgentEvent::ToolOutput { .. } => {
                self.cards
                    .event_notice(event, projection.outbound, projection.sid, run)
            }
            _ => None,
        };
        let updates = match (event, &notification) {
            (AgentEvent::ToolOutput { .. }, Some(_)) => Vec::new(),
            _ => self.updates(projection, event),
        };
        (notification, updates)
    }

    /// What `event` tells a client, as the session's own turn and a child session tell theirs.
    fn updates(&mut self, projection: &AsideProjection, event: &AgentEvent) -> Vec<SessionUpdate> {
        let fields = self
            .cards
            .fields(event, projection.registry, projection.outbound);
        match event {
            AgentEvent::MessageStarted {
                id,
                model,
                thinking,
            } => {
                self.reply = Some(MessageCursor::stamped(
                    id.to_string(),
                    model,
                    thinking.as_deref(),
                ));
                Vec::new()
            }
            AgentEvent::TextDelta { text } => vec![streamed(&mut self.reply).text(text)],
            AgentEvent::ThinkingDelta { text } => vec![streamed(&mut self.reply).thought(text)],
            AgentEvent::ThinkingProgress { estimated_tokens } => {
                vec![streamed(&mut self.reply).thinking_progress(*estimated_tokens)]
            }
            AgentEvent::ThinkingBoundary => self
                .reply
                .as_mut()
                .and_then(MessageCursor::thinking_boundary)
                .into_iter()
                .collect(),
            AgentEvent::PermissionRequest(request) => {
                self.calls.asked(&request.id).into_iter().collect()
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                self.calls.answered(request_id).into_iter().collect()
            }
            event => {
                let Some(updates) = self.calls.project(
                    projection.registry,
                    projection.cwd,
                    projection.home,
                    event,
                    &fields,
                ) else {
                    return Vec::new();
                };
                if matches!(
                    event,
                    AgentEvent::ToolStart(_)
                        | AgentEvent::ToolInputDelta {
                            preview: Some(_),
                            ..
                        }
                ) {
                    interrupt(&mut self.reply);
                }
                updates
                    .into_iter()
                    .map(|mut update| {
                        structured::extend(&mut update, fields.clone());
                        if matches!(update, SessionUpdate::ToolCall(_))
                            && let Some(reply) = &self.reply
                        {
                            structured::extend(
                                &mut update,
                                json!({ translate::MESSAGE_ID: reply.id() }),
                            );
                        }
                        update
                    })
                    .collect()
            }
        }
    }
}

/// An incognito chat's run, told as the steps a side question's run makes. Nothing attaches to
/// it, so its notices name no session or run of their own.
pub struct IncognitoSteps {
    sid: SessionId,
    registry: Arc<ToolRegistry>,
    cwd: PathBuf,
    home: Option<PathBuf>,
    outbound: Outbound,
    run: AsideRun,
}

impl IncognitoSteps {
    pub fn new(registry: Arc<ToolRegistry>, cwd: &Path) -> Self {
        Self {
            sid: SessionId::new(INCOGNITO_SESSION),
            registry,
            cwd: cwd.to_path_buf(),
            home: paths::home(),
            outbound: Outbound::unattached(),
            run: AsideRun {
                cards: structured::Stream::unstored(cwd),
                ..AsideRun::new(cwd, None)
            },
        }
    }
}

impl Steps for IncognitoSteps {
    fn steps(&mut self, event: &AgentEvent) -> Vec<Update> {
        // The chat asks for permission in its own card, which no session's attention seat
        // holds, so a call never shows it waits for one.
        if matches!(
            event,
            AgentEvent::PermissionRequest(_) | AgentEvent::PermissionRequestResolved { .. }
        ) {
            return Vec::new();
        }
        let projection = AsideProjection {
            sid: &self.sid,
            registry: &self.registry,
            cwd: &self.cwd,
            home: self.home.as_deref(),
            outbound: &self.outbound,
        };
        let (notification, updates) = self.run.step(&projection, event, None);
        notification
            .map(|notification| Update::Event { notification })
            .into_iter()
            .chain(updates.iter().map(|update| Update::Session {
                update: json!(update),
            }))
            .collect()
    }
}

impl Server {
    /// Puts the question to the session's owner, which answers at admission
    /// and tells every attached client of the run on the session's stream.
    pub(crate) fn ask_btw(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Ask>(raw).and_then(|ask| {
            validated(&ask)?;
            let state = self.attached(&ask.session_id, caller.connection)?;
            if ask.clarify.is_some() && !state.asks_natively() {
                return Err(invalid_params(CLARIFY_UNSUPPORTED));
            }
            Ok((state, ask))
        });
        let (state, mut ask) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let controller = state.outbound.controller(caller.connection);
        let task_id = ask.task_id.take();
        // A catch-up in a new thread drops the old one first, as the TUI's `/new` before
        // `/catchup` does; the owner takes the two in the order they are sent.
        let forgetting = (ask.new_thread && ask.catch_up.is_some()).then(|| {
            let task_id = task_id.clone();
            state.owner.command(|reply| {
                SessionCommand::Aside(AsideRequest::Forget {
                    task_id,
                    clarifying: false,
                    reply,
                })
            })
        });
        let custom = &state.runtime.custom_commands;
        let prompt = match asked(ask, custom, &state.space, &state.cwd) {
            Ok(prompt) => prompt,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let starting = state.owner.command(|reply| {
            SessionCommand::Aside(AsideRequest::Start {
                task_id,
                prompt,
                controller: Some(controller),
                reply,
            })
        });
        let (outbound, last) = (state.outbound.clone(), state.btw.clone());
        state.owner.dispatch(async move {
            let admission = async {
                if let Some(forgetting) = forgetting {
                    forgetting.await?;
                }
                starting.await
            };
            let result = admitted(admission.await).and_then(|run_id| {
                *locked(&last.0) = Some(run_id);
                ext_response(&Asked::run(run_id))
            });
            outbound.reply(caller, result);
        });
    }

    pub(crate) fn cancel_btw(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Target>(raw).and_then(|target| {
            Ok((
                self.attached(&target.session_id, caller.connection)?,
                target,
            ))
        });
        let (state, target) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let run_id = match target.run_id.or(*locked(&state.btw.0)) {
            Some(run_id) => run_id,
            None => return self.respond(caller, ext_response(&Cancelled { cancelled: false })),
        };
        let stopping = state
            .owner
            .command(move |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }));
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let result = stopping
                .await
                .map_err(control_error)
                .and_then(|cancelled| ext_response(&Cancelled { cancelled }));
            outbound.reply(caller, result);
        });
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::agent::aside::{
        AsideDelta, AsideEnd, AsideOutcome, AsideToolStatus, SuggestedAnswer, Suggestion,
    };
    use caudra_agent::code::output::CodeProgressEvent;
    use caudra_agent::decisions::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome};
    use caudra_agent::session::SessionEvents;
    use caudra_agent::session::control::UnsupportedControl;
    use caudra_agent::tools::ToolEffect;
    use caudra_agent::types::{HOST_EVENT_RUN_ID, ToolAccounting, ToolDoneEvent, ToolStartEvent};
    use caudra_agent::{BatchProgressEvent, Envelope, ToolOutput};
    use caudra_config::decisions::FeatureMode;
    use caudra_providers::{ImageMediaType, ImageSource};
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::outbound::Frame;
    use crate::session::EventPump;
    use crate::structured::{OutputRequest, Stream};
    use crate::test_support::{
        CUSTOM_ARGS, CUSTOM_COMMAND_NAME, CUSTOM_RENDERED, FIXTURE_MESSAGE_ID, PROMPT_ID,
        THOUGHT_CHUNK, TestServer, chat_fixture, custom_command, no_server, settled,
    };

    const SID: &str = "ses_0vkjvr2phecyyz4a0pmkzqbyq8";
    const QUESTION: &str = "what does the retry loop back off to?";
    const ANSWER: &str = "Thirty seconds, doubling from one.";
    const TOOL_CALL_ID: &str = "toolu_01";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/retry.rs";
    const PROVIDER_DOWN: &str = "the provider is unavailable";
    const TASK_ID: &str = "native-task";
    const RUN_ID: u64 = 17;
    const THREAD_ID: u64 = 3;
    const ASKER: &str = "Firefox on macOS";
    const CONTROLLER_ID: &str = "ctl_01j3st3cp3fn78z6gb3gpkwktg";
    const BTW_FRAME: &str = "a side question notification";
    const FORM: &str = "About: 1/1 · Region\nWhich region?\n(single answer)\n- eu\n- us";
    const FOCUS: &str = "the retry loop";
    const QUESTION_KIND: &str = "question";
    const NEW_THREAD_KIND: &str = "new thread";
    const CATCH_UP_KIND: &str = "catch-up";
    const CLARIFY_KIND: &str = "clarification";
    const SUGGEST_KIND: &str = "suggestion";
    const REGIONS: [&str; 2] = ["eu", "us"];
    const WHY: &str = "The deploy already runs in eu.";
    const MODEL: &str = "anthropic/claude-sonnet-5";
    const THOUGHT: &str = "Looking for the loop";
    const READ: &str = "const MAX_BACKOFF: Duration = Duration::from_secs(30);\n";
    const REPLY_MESSAGE_ID: &str = "msg_01k8zpx2scfn79y451pb1x9sfq";
    const TOOL_CALL: &str = "tool_call";
    const TOOL_CALL_UPDATE: &str = "tool_call_update";
    const MESSAGE_CHUNK: &str = "agent_message_chunk";
    const COMPLETED: &str = "completed";
    /// Where the fixture's side question runs, so its call's location reads the same anywhere.
    const FIXTURE_CWD: &str = "/project";

    fn running(summary: Option<&str>) -> AsideDelta {
        AsideDelta::Tool {
            tool_call_id: TOOL_CALL_ID.into(),
            tool: TOOL.into(),
            status: AsideToolStatus::Running,
            summary: summary.map(Into::into),
        }
    }

    fn answered() -> AsideEnd {
        AsideEnd {
            outcome: AsideOutcome::Answered,
            answer: Some(ANSWER.into()),
            error: None,
            suggestion: None,
        }
    }

    fn questions() -> Value {
        json!([{"labels": REGIONS, "multiple": false, "typed": false}])
    }

    fn asker() -> Controller {
        Controller {
            id: CONTROLLER_ID.parse().unwrap(),
            label: ASKER.into(),
        }
    }

    fn shared(change: AsideChange, controller: Option<Controller>) -> AsideEvent {
        AsideEvent {
            aside_id: RUN_ID,
            thread_id: THREAD_ID,
            task_id: Some(TASK_ID.into()),
            controller,
            clarifying: false,
            change,
        }
    }

    async fn btw_frame(frames: &Receiver<Frame>) -> Value {
        loop {
            let frame = settled(BTW_FRAME, frames.recv_async())
                .await
                .unwrap()
                .message();
            if frame["method"]
                .as_str()
                .is_some_and(|method| method.starts_with("_caudra/btw/"))
            {
                return frame;
            }
        }
    }

    /// A side question the owner runs reaches every client attached to the
    /// session, whoever asked it, under the run, thread, task and asker.
    #[test_case(Some(asker()); "asked_remotely")]
    #[test_case(None; "asked_on_the_owner")]
    fn an_owner_aside_reaches_every_attached_client(controller: Option<Controller>) {
        smol::block_on(Box::pin(async {
            let mut test = Box::new(TestServer::with_session());
            let (other, other_frames) = test.connect();
            assert!(
                test.session()
                    .outbound
                    .join(&test.server.connections[&other].outbound)
                    .is_empty()
            );
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let changes = [
                AsideChange::Started {
                    question: QUESTION.into(),
                },
                AsideChange::Update {
                    delta: AsideDelta::Text {
                        text: ANSWER.into(),
                    },
                },
                AsideChange::Ended { end: answered() },
            ];
            for change in changes.clone() {
                publisher
                    .send(shared(change, controller.clone()).envelope())
                    .unwrap();
            }
            for frames in [&test.frames, &other_frames] {
                for change in &changes {
                    let frame = btw_frame(frames).await;
                    let (method, params) =
                        published(&test.sid, &shared(change.clone(), controller.clone()));
                    assert_eq!(frame["method"], method);
                    assert_eq!(frame["params"], params);
                    assert_eq!(frame["params"]["runId"], RUN_ID);
                    assert_eq!(frame["params"]["threadId"], THREAD_ID);
                    assert_eq!(frame["params"]["taskId"], TASK_ID);
                    assert_eq!(
                        frame["params"]["controller"]["label"].as_str(),
                        controller
                            .as_ref()
                            .map(|controller| controller.label.as_str())
                    );
                }
            }
        }));
    }

    fn ask_in(mut test: TestServer, mut params: Value) -> Value {
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_ASK, "params": params,
        }));
        test.awaited_message()
    }

    fn ask(params: Value) -> Value {
        ask_in(TestServer::with_session(), params)
    }

    #[test_case(json!({"question": "  \n"}), EMPTY_QUESTION ; "empty")]
    #[test_case(json!({}), EMPTY_QUESTION ; "no_question")]
    #[test_case(json!({"question": QUESTION, "catchUp": {}}), CATCH_UP_WITH_QUESTION ; "catch_up_with_a_question")]
    #[test_case(json!({"catchUp": {}, "clarify": {"context": FORM}}), CATCH_UP_ABOUT_A_FORM ; "catch_up_about_a_form")]
    #[test_case(json!({"catchUp": {"focus": "x".repeat(MAX_QUESTION_BYTES + 1)}}), CATCH_UP_FOCUS_TOO_LARGE ; "catch_up_focus_too_large")]
    #[test_case(json!({"question": "x".repeat(MAX_QUESTION_BYTES + 1)}), QUESTION_TOO_LARGE ; "too_large")]
    #[test_case(json!({"question": QUESTION, "clarify": {"context": "x".repeat(MAX_QUESTION_BYTES + 1)}}), CONTEXT_TOO_LARGE ; "form_too_large")]
    #[test_case(json!({"question": QUESTION, "clarify": {"context": " \n"}}), CONTEXT_EMPTY ; "empty_form")]
    #[test_case(json!({"summarize": {"target": "chat"}, "question": QUESTION}), SUMMARIZE_ALONE ; "summary_with_a_question")]
    #[test_case(json!({"summarize": {"target": "chat"}, "catchUp": {}}), SUMMARIZE_ALONE ; "summary_with_a_catch_up")]
    #[test_case(json!({"summarize": {"target": "plan"}, "newThread": true}), SUMMARIZE_ALONE ; "summary_in_a_new_thread")]
    #[test_case(json!({"summarize": {"target": "chat"}, "clarify": {"context": FORM}}), SUMMARIZE_ALONE ; "summary_about_a_form")]
    #[test_case(json!({"suggest": true}), SUGGEST_WITHOUT_FORM ; "suggestion_without_a_form")]
    #[test_case(json!({"suggest": true, "clarify": {"context": FORM}}), SUGGEST_WITHOUT_FORM ; "suggestion_without_questions")]
    #[test_case(json!({"suggest": true, "question": QUESTION, "clarify": {"context": FORM, "questions": questions()}}), SUGGEST_ASKS_NOTHING ; "suggestion_with_a_question")]
    #[test_case(json!({"suggest": true, "clarify": {"context": FORM, "questions": [{"labels": ["x".repeat(MAX_QUESTION_BYTES + 1)]}]}}), QUESTIONS_TOO_LARGE ; "suggestion_with_oversized_labels")]
    #[test_case(json!({"suggest": true, "clarify": {"context": FORM, "questions": vec![json!({}); MAX_FORM_QUESTIONS + 1]}}), QUESTIONS_TOO_LARGE ; "suggestion_with_too_many_questions")]
    #[test_case(json!({"suggest": true, "clarify": {"context": FORM, "questions": [{"labels": vec![""; MAX_QUESTION_OPTIONS + 1]}]}}), QUESTIONS_TOO_LARGE ; "suggestion_with_too_many_options")]
    fn a_question_the_server_cannot_put_is_refused(params: Value, reason: &str) {
        assert_eq!(ask(params)["error"]["data"], json!(reason));
    }

    /// Only a session that asks its questions as `_caudra/question` takes a side question about
    /// one of its forms; the other goes on to the owner, which here keeps no side conversation.
    #[test_case(false, CLARIFY_UNSUPPORTED ; "a_session_asking_through_client_forms")]
    #[test_case(true, NO_ASIDES ; "a_session_whose_client_answers_native_questions")]
    fn a_side_question_about_a_form_needs_a_session_that_asks_natively(
        native_questions: bool,
        refusal: &str,
    ) {
        let mut test = TestServer::with_session();
        test.session_mut().native_questions = native_questions;
        let error = &ask_in(
            test,
            json!({"question": QUESTION, "clarify": {"context": FORM}}),
        )["error"];
        assert!(
            [&error["message"], &error["data"]].contains(&&json!(refusal)),
            "{error}"
        );
    }

    /// Only `clarify` makes a question a clarification, whatever else it names; the form it
    /// names keeps it in the clarification's thread even when it asks for a new one.
    #[test_case(json!({}), None ; "question")]
    #[test_case(json!({"newThread": true}), None ; "new_thread")]
    #[test_case(json!({"context": FORM, "kind": "clarify"}), None ; "stray_form_fields")]
    #[test_case(json!({"clarify": {"context": FORM}}), Some(FORM) ; "clarification")]
    #[test_case(json!({"clarify": {"context": FORM}, "newThread": true}), Some(FORM) ; "clarification_over_new_thread")]
    fn an_acp_question_clarifies_only_the_form_it_names(extra: Value, clarifies: Option<&str>) {
        let mut params = json!({"sessionId": SID, "question": QUESTION});
        extend(&mut params, &extra);
        let ask: Ask = serde_json::from_value(params).unwrap();
        let new_thread = ask.new_thread;
        let asked = asked(ask, &[], &SpaceContext::detached(), Path::new(""));
        match (asked.unwrap(), clarifies) {
            (AsidePrompt::Clarify { ask, context }, Some(form)) => {
                assert_eq!(context, form);
                assert_eq!(ask.question.text, QUESTION);
            }
            (AsidePrompt::NewThread(_), None) => assert!(new_thread),
            (AsidePrompt::Question(_), None) => assert!(!new_thread),
            (_, clarifies) => panic!("the wrong kind of side question for {clarifies:?}"),
        }
    }

    /// The kind of prompt `prompt` is, with the line that heads it and the text asked.
    fn shown(prompt: AsidePrompt) -> (&'static str, String, String) {
        let (kind, ask) = match prompt {
            AsidePrompt::Question(ask) => (QUESTION_KIND, ask),
            AsidePrompt::NewThread(ask) => (NEW_THREAD_KIND, ask),
            AsidePrompt::CatchUp(ask) => (CATCH_UP_KIND, ask),
            AsidePrompt::Clarify { ask, .. } => (CLARIFY_KIND, ask),
            AsidePrompt::Suggest { context, form } => {
                let labels = form
                    .questions
                    .iter()
                    .flat_map(|question| question.labels.iter().map(String::as_str))
                    .collect();
                return (SUGGEST_KIND, context, labels);
            }
        };
        (kind, ask.header, ask.question.text)
    }

    fn canned(ask: AsideAsk) -> (&'static str, String, String) {
        shown(AsidePrompt::Question(ask))
    }

    fn catch_up(focus: &str) -> (&'static str, String, String) {
        shown(AsidePrompt::CatchUp(AsideAsk::catch_up(focus)))
    }

    fn typed(kind: &'static str, header: &str, text: &str) -> (&'static str, String, String) {
        (kind, header.into(), text.into())
    }

    fn custom_line() -> String {
        format!("/{CUSTOM_COMMAND_NAME} {CUSTOM_ARGS}")
    }

    /// A catch-up asks the canned prompt whatever thread it asks in; a line naming a custom
    /// command asks the command's text under the line, except about a form, where it is asked
    /// as typed.
    #[test_case(json!({"question": QUESTION}) => typed(QUESTION_KIND, QUESTION, QUESTION) ; "plain")]
    #[test_case(json!({"catchUp": {"focus": FOCUS}}) => catch_up(FOCUS) ; "catch_up")]
    #[test_case(json!({"catchUp": {"focus": format!(" {FOCUS}\n")}}) => catch_up(FOCUS) ; "catch_up_trims_its_focus")]
    #[test_case(json!({"catchUp": {}, "newThread": true}) => catch_up("") ; "catch_up_in_a_new_thread")]
    #[test_case(json!({"question": custom_line()}) => typed(QUESTION_KIND, &custom_line(), CUSTOM_RENDERED) ; "custom_command")]
    #[test_case(json!({"question": custom_line(), "newThread": true}) => typed(NEW_THREAD_KIND, &custom_line(), CUSTOM_RENDERED) ; "custom_command_in_a_new_thread")]
    #[test_case(json!({"question": custom_line(), "clarify": {"context": FORM}}) => typed(CLARIFY_KIND, &custom_line(), &custom_line()) ; "custom_command_about_a_form")]
    #[test_case(json!({"summarize": {"target": "chat"}}) => canned(AsideAsk::summary()) ; "summary_for_the_chat")]
    #[test_case(json!({"summarize": {"target": "plan"}}) => canned(AsideAsk::refine_plan()) ; "plan_revisions")]
    #[test_case(json!({"suggest": true, "clarify": {"context": FORM, "questions": questions()}}) => typed(SUGGEST_KIND, FORM, &REGIONS.concat()) ; "suggestion")]
    fn an_acp_ask_asks_what_it_names(extra: Value) -> (&'static str, String, String) {
        let mut params = json!({"sessionId": SID});
        extend(&mut params, &extra);
        let ask: Ask = serde_json::from_value(params).unwrap();
        let space = SpaceContext::detached();
        shown(asked(ask, &[custom_command()], &space, Path::new("")).unwrap())
    }

    #[test_case(Ok(AsideAdmission::Refused(AsideRefusal::NothingToCatchUp)), NOTHING_TO_CATCH_UP ; "nothing_to_catch_up")]
    #[test_case(Ok(AsideAdmission::Refused(AsideRefusal::NoConversation)), NO_ASIDES ; "no_conversation")]
    #[test_case(Ok(AsideAdmission::Busy), STILL_ANSWERING ; "busy")]
    #[test_case(Ok(AsideAdmission::Unready), SEND_A_PROMPT_FIRST ; "unready")]
    #[test_case(Err(ControlError::Unsupported(UnsupportedControl::AsideThreads)), NO_ASIDES ; "unsupported")]
    fn a_question_the_owner_refuses_says_why(
        admission: Result<AsideAdmission, ControlError>,
        refusal: &str,
    ) {
        assert_eq!(json!(admitted(admission).unwrap_err())["message"], refusal);
    }

    /// A catch-up in a new thread asks the owner to drop the old thread first, which a session
    /// without side conversations refuses as it refuses the question.
    #[test]
    fn a_catch_up_reaches_the_owner() {
        assert_eq!(
            ask(json!({"catchUp": {"focus": FOCUS}, "newThread": true}))["error"]["message"],
            json!(NO_ASIDES)
        );
    }

    fn aside_envelope(step: AsideStep) -> Envelope {
        Envelope {
            event: AgentEvent::AsideStep(step),
            subagent: None,
            run_id: HOST_EVENT_RUN_ID,
            task: None,
        }
    }

    fn aside_step(event: AgentEvent) -> AsideStep {
        AsideStep {
            aside_id: RUN_ID,
            thread_id: THREAD_ID,
            task_id: None,
            clarifying: false,
            step: AsideStepKind::Event(Box::new(event)),
        }
    }

    fn message(id: &str) -> AgentEvent {
        AgentEvent::MessageStarted {
            id: id.parse().unwrap(),
            model: MODEL.into(),
            thinking: None,
        }
    }

    fn read_start() -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: TOOL_CALL_ID.into(),
            tool: Arc::from(TOOL),
            effect: ToolEffect::ReadOnly,
            summary: SUMMARY.into(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: Some(json!({"path": SUMMARY})),
            output: None,
            early: false,
        }))
    }

    fn read_done(output: &str) -> AgentEvent {
        AgentEvent::ToolDone(Box::new(ToolDoneEvent {
            id: TOOL_CALL_ID.into(),
            tool: Arc::from(TOOL),
            output: ToolOutput::Plain(output.into()),
            is_error: false,
            annotation: None,
            written_path: None,
            written_paths: Vec::new(),
            output_ref: None,
            output_limits: None,
            model_suffix: None,
            model_output: None,
            model_output_from_ref: false,
            documents: Vec::new(),
            accounting: ToolAccounting::default(),
        }))
    }

    /// A thought, a `file_read` with live output, and the reply in a message of its own.
    fn answer(read: &str) -> Vec<AgentEvent> {
        vec![
            message(FIXTURE_MESSAGE_ID),
            AgentEvent::ThinkingDelta {
                text: THOUGHT.into(),
            },
            read_start(),
            AgentEvent::ToolOutput {
                id: TOOL_CALL_ID.into(),
                content: READ.into(),
            },
            read_done(read),
            message(REPLY_MESSAGE_ID),
            AgentEvent::TextDelta {
                text: ANSWER.into(),
            },
        ]
    }

    /// An aside's call event reaches its readers as the main session's notice does, and
    /// nothing else: what a running call printed comes as its tail alone, never its content.
    #[test_case(AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
        id: TOOL_CALL_ID.into(), index: 0, entry: serde_json::from_value(json!({
            "tool": TOOL, "summary": SUMMARY, "effect": "read_only", "status": "Running"
        })).unwrap(),
    })); "batch_progress")]
    #[test_case(AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
        id: TOOL_CALL_ID.into(), index: 0, call: serde_json::from_value(json!({
            "server": "files", "tool": TOOL, "input": {}, "status": "running"
        })).unwrap(),
    })); "code_progress")]
    #[test_case(AgentEvent::from(DecisionNote::new(
        DecisionFeature::ShellEffect, FeatureMode::Enforce, NoteOutcome::Acted,
        SUMMARY, Vec::new(), NoteAnchor::Tool(TOOL_CALL_ID.into()),
    )); "tool_decision")]
    #[test_case(AgentEvent::ToolOutput { id: TOOL_CALL_ID.into(), content: READ.into() }; "tool_output")]
    #[test_case(AgentEvent::ToolAnnotation { id: TOOL_CALL_ID.into(), annotation: SUMMARY.into() }; "tool_annotation")]
    #[test_case(AgentEvent::PromptProgress { processed: 1_000, total: 4_000, cache: 500 }; "prompt_progress")]
    #[test_case(AgentEvent::RequestWait { wait: None }; "request_wait")]
    #[test_case(AgentEvent::Retry { attempt: 1, message: String::new(), delay_ms: 1 }; "retry")]
    fn an_aside_wraps_the_main_tool_notice_without_publishing_it_to_chat(event: AgentEvent) {
        let (outbound, frames) = Outbound::channel();
        outbound.structured(true);
        let projection = AsideProjection {
            sid: &SessionId::new(SID),
            registry: &ToolRegistry::default(),
            cwd: Path::new(FIXTURE_CWD),
            home: None,
            outbound: &outbound,
        };
        Stream::new(projection.cwd).observe(
            &event,
            projection.registry,
            &outbound,
            projection.sid,
            Some(RUN_ID),
        );
        let main = frames.try_recv().unwrap().message();
        assert_eq!(main["method"], structured::EVENT_METHOD);
        AsideStream::default().observe(&projection, aside_step(event));
        let side = frames.try_recv().unwrap().message();
        assert_eq!(side["method"], BTW_UPDATE);
        let params = &side["params"];
        assert_eq!(params["asideId"], RUN_ID.to_string());
        assert_eq!(params["type"], EVENT_STEP);
        let notice = &params["notification"];
        assert!(notice["eventId"].is_string());
        assert_eq!(notice["sessionId"], SID);
        assert_eq!(notice["runId"], RUN_ID);
        assert_eq!(notice["event"], main["params"]["event"]);
        assert!(frames.is_empty());
    }

    /// Every frame `frames` reads up to the end of the side question.
    async fn until_ended(frames: &Receiver<Frame>) -> Vec<Value> {
        let mut read = Vec::new();
        loop {
            let frame = settled(BTW_FRAME, frames.recv_async())
                .await
                .unwrap()
                .message();
            let ended = frame["method"] == BTW_ENDED;
            read.push(frame);
            if ended {
                return read;
            }
        }
    }

    /// A side question's run reaches every attached client as the session's own turn would:
    /// its call as `tool_call` then `tool_call_update` with its structured fields, its output
    /// paged on the session, and its chunks under their messages. None of it is a notice in the
    /// session's chat.
    #[test]
    fn an_aside_run_reaches_every_client_as_session_updates() {
        smol::block_on(Box::pin(async {
            let mut test = Box::new(TestServer::with_session());
            let (other, other_frames) = test.connect();
            assert!(
                test.session()
                    .outbound
                    .join(&test.server.connections[&other].outbound)
                    .is_empty()
            );
            test.session().outbound.structured(true);
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let read = READ.repeat(structured::INLINE_BYTES / READ.len() + 1);
            let started = AsideChange::Started {
                question: QUESTION.into(),
            };
            publisher
                .send(shared(started, Some(asker())).envelope())
                .unwrap();
            for event in answer(&read) {
                publisher.send(aside_envelope(aside_step(event))).unwrap();
            }
            publisher
                .send(shared(AsideChange::Ended { end: answered() }, None).envelope())
                .unwrap();
            let mut handles = Vec::new();
            for frames in [&test.frames, &other_frames] {
                let sent = until_ended(frames).await;
                assert!(
                    !sent
                        .iter()
                        .any(|frame| frame["method"] == structured::EVENT_METHOD),
                    "{sent:?}"
                );
                let steps: Vec<&Value> = sent
                    .iter()
                    .filter(|frame| {
                        frame["method"] == BTW_UPDATE && frame["params"]["type"] == SESSION_STEP
                    })
                    .map(|frame| &frame["params"])
                    .collect();
                let kinds: Vec<&Value> = steps
                    .iter()
                    .map(|step| &step["update"]["sessionUpdate"])
                    .collect();
                assert_eq!(
                    kinds,
                    [THOUGHT_CHUNK, TOOL_CALL, TOOL_CALL_UPDATE, MESSAGE_CHUNK]
                );
                for step in &steps {
                    assert_eq!(step["runId"], RUN_ID);
                    assert_eq!(step["asideId"], RUN_ID.to_string());
                    assert_eq!(step["threadId"], THREAD_ID);
                    assert_eq!(step["controller"]["label"], ASKER);
                }
                let [thought, call, done, reply] = steps[..] else {
                    unreachable!("four steps were sent")
                };
                assert!(
                    thought["update"]["messageId"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(FIXTURE_MESSAGE_ID))
                );
                let caudra = &call["update"]["_meta"][translate::META_NAMESPACE];
                assert_eq!(caudra[translate::MESSAGE_ID], FIXTURE_MESSAGE_ID);
                assert!(caudra[structured::CARD].is_object(), "{call}");
                assert_eq!(done["update"]["status"], COMPLETED);
                let output = &done["update"]["_meta"][translate::META_NAMESPACE]["output"];
                assert_eq!(output["deferred"], true);
                assert_eq!(reply["update"]["messageId"], REPLY_MESSAGE_ID);
                handles.push(output["handle"].clone());
            }
            assert_eq!(handles[0], handles[1]);
            let page: OutputRequest = serde_json::from_value(json!({
                "sessionId": test.sid, "toolCallId": TOOL_CALL_ID, "handle": handles[0],
                "offset": 0, "limit": structured::PAGE_BYTES,
            }))
            .unwrap();
            let (_, kept) = structured::bounded(&ToolOutput::Plain(read.into())).unwrap();
            assert_eq!(test.session().outbound.output(&page), kept);
        }));
    }

    /// An incognito run is told in the steps an aside's run is, its notices naming no session
    /// a client could attach to and no run.
    #[test]
    fn an_incognito_run_steps_as_an_aside_run_does() {
        let mut steps = IncognitoSteps::new(Arc::default(), Path::new(FIXTURE_CWD));
        let told: Vec<Update> = answer(READ)
            .iter()
            .flat_map(|event| steps.steps(event))
            .collect();
        let kinds: Vec<&Value> = told
            .iter()
            .filter_map(|update| match update {
                Update::Session { update } => Some(&update["sessionUpdate"]),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            [THOUGHT_CHUNK, TOOL_CALL, TOOL_CALL_UPDATE, MESSAGE_CHUNK]
        );
        let notices: Vec<&Value> = told
            .iter()
            .filter_map(|update| match update {
                Update::Event { notification } => Some(notification),
                _ => None,
            })
            .collect();
        let [notice] = notices[..] else {
            panic!("one notice, for the call's output: {notices:?}")
        };
        assert_eq!(notice["sessionId"], INCOGNITO_SESSION);
        assert!(notice["runId"].is_null());
    }

    /// Nothing keeps an incognito chat's outputs, so an image its client could not read back
    /// later goes out whole.
    #[test]
    fn an_incognito_run_sends_a_large_image_whole() {
        let data: Arc<str> = "A".repeat(structured::INLINE_BYTES + 4).into();
        let output = ToolOutput::Image {
            source: ImageSource::new(ImageMediaType::Png, Arc::clone(&data)),
            text: SUMMARY.into(),
        };
        let mut done = read_done(READ);
        if let AgentEvent::ToolDone(done) = &mut done {
            done.output = output;
        }
        let mut steps = IncognitoSteps::new(Arc::default(), Path::new(FIXTURE_CWD));
        let told = steps.steps(&done);
        let [Update::Session { update }] = &told[..] else {
            panic!("expected the finished call")
        };
        let image = &update["_meta"][translate::META_NAMESPACE]["output"]["Image"];
        assert_eq!(image["source"]["data"], *data);
    }

    #[test]
    fn an_incognito_run_tells_how_much_of_the_prompt_was_read() {
        let mut steps = IncognitoSteps::new(Arc::default(), Path::new(FIXTURE_CWD));
        let told = steps.steps(&AgentEvent::PromptProgress {
            processed: 1_000,
            total: 4_000,
            cache: 500,
        });
        let [Update::Event { notification }] = &told[..] else {
            panic!("expected one notice of the progress")
        };
        assert_eq!(
            notification["event"],
            json!({"type": "prompt_progress", "processed": 1_000, "total": 4_000, "cache": 500})
        );
    }

    #[test]
    fn an_incognito_call_never_shows_it_waits_for_permission() {
        let mut steps = IncognitoSteps::new(Arc::default(), Path::new(FIXTURE_CWD));
        steps.steps(&read_start());
        let asked = crate::test_support::permission_request();
        let answered = AgentEvent::PermissionRequestResolved {
            request_id: asked.id.clone(),
            source_request_id: asked.id.clone(),
            by: None,
        };
        assert!(
            steps
                .steps(&AgentEvent::PermissionRequest(Box::new(asked)))
                .is_empty()
        );
        assert!(steps.steps(&answered).is_empty());
    }

    #[test]
    fn a_session_without_a_side_conversation_refuses_a_question() {
        assert_eq!(
            ask(json!({"question": QUESTION}))["error"]["message"],
            json!(NO_ASIDES)
        );
    }

    #[test]
    fn a_cancel_with_nothing_running_cancels_nothing() {
        let mut test = TestServer::with_session();
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_CANCEL,
            "params": {"sessionId": test.sid},
        }));
        assert_eq!(test.next_message()["result"], json!({"cancelled": false}));
    }

    /// What a client hears of a server-held session's side question, which
    /// takes no task target.
    fn spawned_params(sid: &SessionId, change: AsideChange) -> Value {
        let event = AsideEvent {
            task_id: None,
            ..shared(change, Some(asker()))
        };
        published(sid, &event).1
    }

    #[test]
    fn the_payloads_match_the_web_fixtures() {
        let sid = SessionId::new(SID);
        let ask = |question: &str| Ask {
            session_id: sid.clone(),
            question: question.into(),
            task_id: None,
            new_thread: false,
            clarify: None,
            catch_up: None,
            summarize: None,
            suggest: false,
        };
        let clarify = |questions| {
            Some(Clarify {
                context: FORM.into(),
                questions,
            })
        };
        let summarize = |target| Some(Summarize { target });
        let region = SuggestQuestion {
            labels: REGIONS.map(str::to_owned).to_vec(),
            multiple: false,
            typed: false,
        };
        let updates = [
            AsideDelta::Thinking {
                text: THOUGHT.into(),
            },
            running(Some(SUMMARY)),
            AsideDelta::Tool {
                tool_call_id: TOOL_CALL_ID.into(),
                tool: TOOL.into(),
                status: AsideToolStatus::Completed,
                summary: None,
            },
            AsideDelta::Text {
                text: ANSWER.into(),
            },
        ]
        .map(|delta| spawned_params(&sid, AsideChange::Update { delta }));
        let endings = [
            answered(),
            AsideEnd::cancelled(),
            AsideEnd {
                outcome: AsideOutcome::Failed,
                answer: None,
                error: Some(PROVIDER_DOWN.into()),
                suggestion: None,
            },
            AsideEnd {
                suggestion: Some(Suggestion {
                    answers: vec![SuggestedAnswer {
                        question: 1,
                        pick: vec![REGIONS[0].into()],
                        custom: None,
                        why: Some(WHY.into()),
                    }],
                }),
                ..answered()
            },
        ]
        .map(|end| spawned_params(&sid, AsideChange::Ended { end }));
        let clarifying = AsideEvent {
            task_id: None,
            controller: None,
            clarifying: true,
            ..shared(
                AsideChange::Started {
                    question: QUESTION.into(),
                },
                None,
            )
        };
        let asked = shared(
            AsideChange::Started {
                question: QUESTION.into(),
            },
            Some(asker()),
        );
        let shared = [
            asked.clone(),
            shared(
                AsideChange::Update {
                    delta: running(Some(SUMMARY)),
                },
                Some(asker()),
            ),
            shared(AsideChange::Ended { end: answered() }, Some(asker())),
            clarifying,
        ]
        .map(|event| {
            let (method, params) = published(&sid, &event);
            json!({"method": method, "params": params})
        });

        let (outbound, _frames) = Outbound::channel();
        let registry = ToolRegistry::default();
        let projection = AsideProjection {
            sid: &sid,
            registry: &registry,
            cwd: Path::new(FIXTURE_CWD),
            home: None,
            outbound: &outbound,
        };
        let mut stream = AsideStream::default();
        stream.heard(&asked, projection.cwd);
        let steps: Vec<Value> = answer(READ)
            .into_iter()
            .flat_map(|event| stream.updates(&projection, aside_step(event)))
            .map(|mut step| {
                if let Some(id) = step.pointer_mut("/notification/eventId") {
                    *id = "aside-event".into();
                }
                step
            })
            .collect();

        chat_fixture("btw-ask", &json!(ask(QUESTION)));
        chat_fixture(
            "btw-clarify",
            &json!(Ask {
                clarify: clarify(Vec::new()),
                ..ask(QUESTION)
            }),
        );
        chat_fixture(
            "btw-catchup",
            &json!(Ask {
                catch_up: Some(CatchUp {
                    focus: FOCUS.into(),
                }),
                ..ask("")
            }),
        );
        chat_fixture(
            "btw-summarize",
            &json!(Ask {
                summarize: summarize(SummaryTarget::Chat),
                ..ask("")
            }),
        );
        chat_fixture(
            "btw-refine",
            &json!(Ask {
                summarize: summarize(SummaryTarget::Plan),
                ..ask("")
            }),
        );
        chat_fixture(
            "btw-suggest",
            &json!(Ask {
                clarify: clarify(vec![region]),
                suggest: true,
                ..ask("")
            }),
        );
        chat_fixture("btw-session", &json!(steps));
        chat_fixture(
            "btw-asked",
            &serde_json::to_value(Asked::run(RUN_ID)).unwrap(),
        );
        chat_fixture(
            "btw-started",
            &spawned_params(
                &sid,
                AsideChange::Started {
                    question: QUESTION.into(),
                },
            ),
        );
        chat_fixture("btw-update", &json!(updates));
        chat_fixture("btw-ended", &json!(endings));
        chat_fixture("btw-shared", &json!(shared));
    }
}
