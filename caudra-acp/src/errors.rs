use std::fmt::Display;
use std::path::Path;

use agent_client_protocol_schema::v1::{Error as AcpError, ErrorCode, SessionId};
use caudra_agent::session::control::ControlError;
use caudra_agent::spaces::EnterError;
use caudra_config::limits::Refusal;
use caudra_providers::UserFailure;
use caudra_providers::provider_accounts::RefusedProviderAccount;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(crate) const INITIALIZE_FIRST: &str = "initialize must be called first";
pub(crate) const PROMPT_ACTIVE: &str = "session already has an active prompt";
pub(crate) const STEER_COMPACT: &str = "a running turn cannot be steered with /compact";
pub(crate) const REQUEST_CANCELLED: &str = "request cancelled";
pub(crate) const UNKNOWN_SESSION: &str = "unknown session";
pub(crate) const NOT_SERVED: &str = "session is not served by this process";
pub(crate) const NOT_SERVED_KIND: &str = "not_served";
pub(crate) const PAUSED: &str = "Remote control is paused in this process";
pub(crate) const PAUSED_KIND: &str = "paused";
pub(crate) const POLICY_DENIED_KIND: &str = "policy_denied";
pub(crate) const SESSION_ENDED: &str = "session ended";
pub(crate) const SHUTTING_DOWN: &str = "the ACP server is shutting down";
pub(crate) const START_FAILED: &str = "session start failed unexpectedly";
pub(crate) const LINE_TOO_LONG: &str = "message exceeds the stdin line limit";
pub(crate) const STILL_REPLAYING: &str =
    "this connection is still receiving an earlier replay; try again once it has read it";
pub(crate) const REPLAY_CHANGED: &str = "the conversation changed beyond the replay buffer; load the session again once its current turn is saved";
pub(crate) const BUSY_STARTING: &str =
    "the server is busy starting other sessions; try again once one of them has started";
pub(crate) const SOURCE_SETTLING: &str =
    "the session to fork is still starting or closing; fork it again once it has";
pub(crate) const BEING_REMOVED: &str =
    "is being removed, so no session starts in it; open the session in another checkout";
pub(crate) const STILL_STOPPING: &str =
    "is still stopping since it closed; open it again once it has stopped";
/// A request refused for now, which changed nothing and may be sent again.
pub(crate) const TRY_AGAIN_ERROR_CODE: i32 = -32003;
pub(crate) const AUTH_REQUIRED_DETAILS: &str =
    "The provider rejected its credentials. Run `caudra auth login`, then send the prompt again.";
/// Where a failure's human text lives in `data`, beside `message`.
pub(crate) const DATA_DETAILS: &str = "details";
pub(crate) const DATA_KIND: &str = "kind";
pub(crate) const DATA_PROVIDER: &str = "provider";
pub(crate) const DATA_PROVIDER_ACCOUNT: &str = "providerAccount";
pub(crate) const DATA_HUB_PROVIDER_ACCOUNT: &str = "hubProviderAccount";
pub(crate) const DATA_RENEWABLE: &str = "renewable";
pub(crate) const DATA_REFUSAL: &str = "refusal";
pub(crate) const SIGN_IN_REFUSED_KIND: &str = "signInRefused";
pub(crate) const LIMIT_REFUSED_KIND: &str = "limitRefused";
pub(crate) const RATE_LIMIT_KIND: &str = "rate_limit";
pub(crate) const PLAN_CHOICE_NEEDED: &str = "the prompt would run in Plan behind work running outside Plan; send it again with _meta.caudra.planChoice \"queue\" to run it next or \"stop\" to stop that work";
pub(crate) const PLAN_CHOICE_KIND: &str = "planChoice";
pub(crate) const PLAN_STOP_FAILED: &str = "the work running outside Plan did not stop";
pub(crate) const SEND_AGAIN_TO_RETRY: &str = "send the prompt again to retry";
pub(crate) const STOP_FAILED_KIND: &str = "stopFailed";
pub(crate) const NO_PLAN: &str = "the session has no finished plan waiting to be implemented";
pub(crate) const NO_PLAN_KIND: &str = "noPlan";
pub const OBSERVING: &str = "this connection only observes the session, so it cannot prompt, queue, cancel, change settings or answer requests";
pub(crate) const OBSERVING_KIND: &str = "observing";
pub(crate) const PRIVATE_SESSION: &str =
    "the session is private on its host, so it cannot be observed";
pub(crate) const PRIVATE_SESSION_KIND: &str = "private";
pub(crate) const CONFIRM_PROJECT_KIND: &str = "confirmProject";

pub(crate) fn json_str(e: &(impl Display + ?Sized)) -> Value {
    Value::String(e.to_string())
}

/// The text rides in `message` and in `data.details`, so a client reading
/// either shows what went wrong rather than a bare "Internal error".
fn described(code: ErrorCode, text: &str, data: Value) -> AcpError {
    AcpError::new(code.into(), text).data(data)
}

/// `error` as text for a person. Its own `Display` appends `data` even when
/// `data.details` only repeats the message.
pub fn error_text(error: &AcpError) -> String {
    match &error.data {
        Some(data) if data[DATA_DETAILS] == error.message => error.message.clone(),
        _ => error.to_string(),
    }
}

pub(crate) fn internal(e: &(impl Display + ?Sized)) -> AcpError {
    let text = e.to_string();
    described(
        ErrorCode::InternalError,
        &text,
        json!({ DATA_DETAILS: text }),
    )
}

pub(crate) fn auth_required(text: &str) -> AcpError {
    described(ErrorCode::AuthRequired, text, json!({ DATA_DETAILS: text }))
}

/// [`auth_required`] naming the provider account whose sign-in was refused,
/// so a client can offer to sign in to it again.
pub(crate) fn sign_in_refused(refused: Option<&RefusedProviderAccount>) -> AcpError {
    let Some(refused) = refused else {
        return auth_required(AUTH_REQUIRED_DETAILS);
    };
    let mut data = json!({
        DATA_DETAILS: AUTH_REQUIRED_DETAILS,
        DATA_KIND: SIGN_IN_REFUSED_KIND,
        DATA_PROVIDER: refused.provider,
        DATA_PROVIDER_ACCOUNT: refused.name,
        DATA_RENEWABLE: refused.renewable,
    });
    if let Some(hub_name) = &refused.hub_name {
        data[DATA_HUB_PROVIDER_ACCOUNT] = json!(hub_name);
    }
    described(ErrorCode::AuthRequired, AUTH_REQUIRED_DETAILS, data)
}

/// A turn that ended on a `refusal`, which a client can offer to lift.
pub(crate) fn limit_refused(text: &str, refusal: &Refusal) -> AcpError {
    described(
        ErrorCode::InternalError,
        text,
        json!({
            DATA_DETAILS: text,
            DATA_KIND: LIMIT_REFUSED_KIND,
            DATA_REFUSAL: refusal,
        }),
    )
}

/// A failure the agent or its provider reported, coded for what the client
/// can do about it: sign in again, wait out a rate limit, or neither.
pub(crate) fn agent_failure(text: &str) -> AcpError {
    match UserFailure::of(text) {
        Some(UserFailure::Auth) => auth_required(text),
        Some(UserFailure::RateLimit) => described(
            ErrorCode::InternalError,
            text,
            json!({ DATA_DETAILS: text, DATA_KIND: RATE_LIMIT_KIND }),
        ),
        None => internal(text),
    }
}

pub(crate) fn invalid_params(e: &(impl Display + ?Sized)) -> AcpError {
    AcpError::invalid_params().data(json_str(e))
}

/// Invalid params whose `message` says what was wrong, for a target the
/// client named that the session does not have, or a value it may not set.
pub(crate) fn invalid_target(text: &str) -> AcpError {
    described(
        ErrorCode::InvalidParams,
        text,
        json!({ DATA_DETAILS: text }),
    )
}

/// Why a session cannot work in its space, with what to ask the user where Caudra only guessed
/// the project of its folder.
pub(crate) fn not_entered(error: &EnterError) -> AcpError {
    let EnterError::Unconfirmed(guess) = error else {
        return invalid_params(error);
    };
    let text = guess.commands();
    let (otherwise, otherwise_path) = &guess.otherwise;
    described(
        ErrorCode::InvalidParams,
        &text,
        json!({
            DATA_DETAILS: text,
            DATA_KIND: CONFIRM_PROJECT_KIND,
            "folder": guess.folder.to_string_lossy(),
            "localId": guess.local_id,
            "project": { "id": guess.project, "name": guess.name },
            "space": { "id": guess.space, "path": guess.home },
            "otherwise": { "id": otherwise, "path": otherwise_path },
        }),
    )
}

pub(crate) fn request_cancelled() -> AcpError {
    AcpError::new(ErrorCode::RequestCancelled.into(), REQUEST_CANCELLED)
}

pub(crate) fn invalid_request(message: &str) -> AcpError {
    AcpError::new(ErrorCode::InvalidRequest.into(), message)
}

/// A request the target's current state rules out, `kind` naming that state.
pub(crate) fn conflict(text: &str, kind: &str) -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        text,
        json!({ DATA_DETAILS: text, DATA_KIND: kind }),
    )
}

pub(crate) fn control_paused() -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        PAUSED,
        json!({ DATA_DETAILS: PAUSED, DATA_KIND: PAUSED_KIND }),
    )
}

/// A request an observing connection may not make of the session it observes.
pub(crate) fn observing() -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        OBSERVING,
        json!({ DATA_DETAILS: OBSERVING, DATA_KIND: OBSERVING_KIND }),
    )
}

pub(crate) fn private_session() -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        PRIVATE_SESSION,
        json!({ DATA_DETAILS: PRIVATE_SESSION, DATA_KIND: PRIVATE_SESSION_KIND }),
    )
}

pub(crate) fn policy_denied(message: &str) -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        message,
        json!({ DATA_DETAILS: message, DATA_KIND: POLICY_DENIED_KIND }),
    )
}

/// A prompt refused until its sender says, as the TUI's dialog asks a person, whether it waits
/// for the work in hand or stops it.
pub(crate) fn plan_choice_needed() -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        PLAN_CHOICE_NEEDED,
        json!({ DATA_DETAILS: PLAN_CHOICE_NEEDED, DATA_KIND: PLAN_CHOICE_KIND }),
    )
}

/// An implementation asked of a session whose main agent finished no plan it still waits on.
pub(crate) fn no_plan() -> AcpError {
    described(
        ErrorCode::InvalidRequest,
        NO_PLAN,
        json!({ DATA_DETAILS: NO_PLAN, DATA_KIND: NO_PLAN_KIND }),
    )
}

/// A Plan prompt the session took and ran nothing for, since the work its start stops did not
/// stop for `reason`.
pub(crate) fn stop_failed(reason: &str) -> AcpError {
    described(
        ErrorCode::InternalError,
        &format!("{PLAN_STOP_FAILED}: {reason}; {SEND_AGAIN_TO_RETRY}"),
        json!({ DATA_DETAILS: reason, DATA_KIND: STOP_FAILED_KIND }),
    )
}

pub(crate) fn unknown_session(id: &SessionId) -> AcpError {
    AcpError::new(
        ErrorCode::ResourceNotFound.into(),
        format!("{UNKNOWN_SESSION}: {id}"),
    )
}

pub(crate) fn not_served() -> AcpError {
    described(
        ErrorCode::ResourceNotFound,
        NOT_SERVED,
        json!({ DATA_DETAILS: NOT_SERVED, DATA_KIND: NOT_SERVED_KIND }),
    )
}

/// A load or resume refused for now, which the client may send again once
/// it has read the replays it asked for before.
pub(crate) fn still_replaying() -> AcpError {
    try_again(STILL_REPLAYING)
}

pub(crate) fn replay_changed() -> AcpError {
    try_again(REPLAY_CHANGED)
}

/// A start refused for now, which the client may send again once one of
/// the starts ahead of it has settled.
pub(crate) fn busy_starting() -> AcpError {
    try_again(BUSY_STARTING)
}

/// A fork of a session that is still starting or closing, which the client may ask for again
/// once it has.
pub(crate) fn source_settling() -> AcpError {
    try_again(SOURCE_SETTLING)
}

/// A start inside the worktree at `root`, which the host's owner is
/// removing.
pub(crate) fn being_removed(root: &Path) -> AcpError {
    let text = format!("{} {BEING_REMOVED}", root.display());
    described(
        ErrorCode::InvalidRequest,
        &text,
        json!({ DATA_DETAILS: text }),
    )
}

/// Why `session` cannot open again yet: the runtime it ran on has not stopped.
pub fn still_stopping_notice(session: impl Display) -> String {
    format!("session {session} {STILL_STOPPING}")
}

/// A session the server closed whose stop outlasted its time, so it runs
/// on until it has stopped, and nothing opens it meanwhile.
pub(crate) fn still_stopping(id: &SessionId) -> AcpError {
    let text = still_stopping_notice(id);
    described(
        ErrorCode::InvalidRequest,
        &text,
        json!({ DATA_DETAILS: text }),
    )
}

fn try_again(text: &str) -> AcpError {
    described(
        ErrorCode::Other(TRY_AGAIN_ERROR_CODE),
        text,
        json!({ DATA_DETAILS: text }),
    )
}

pub(crate) fn session_ended() -> AcpError {
    AcpError::new(ErrorCode::InternalError.into(), SESSION_ENDED)
}

pub(crate) fn control_error(error: ControlError) -> AcpError {
    match error {
        ControlError::Title(error) => crate::rename::refusal(&error),
        ControlError::Guide(error) => crate::tasks::refusal(error),
        ControlError::Rewind(error) => crate::rewind::refusal(&error),
        ControlError::Closed => session_ended(),
        ControlError::Unsupported(_)
        | ControlError::Reentrant
        | ControlError::Busy { .. }
        | ControlError::BeingRemoved
        | ControlError::StaleTask
        | ControlError::QueueEditing { .. }
        | ControlError::QueueRefused(_)
        | ControlError::StaleQueue { .. } => invalid_request(&error.to_string()),
        ControlError::OutcomeUnknown { .. } | ControlError::Failed(_) | ControlError::Hook(_) => {
            internal(&error)
        }
    }
}

pub(crate) fn params(raw: &Value) -> &Value {
    raw.get("params").unwrap_or(&Value::Null)
}

pub(crate) fn parse_params<T: DeserializeOwned>(raw: &Value) -> Result<T, AcpError> {
    T::deserialize(params(raw)).map_err(|e| invalid_params(&e))
}

#[cfg(test)]
mod tests {
    use std::iter;

    use caudra_agent::headless::RewindError;
    use caudra_agent::session::anchor::AnchorError;
    use caudra_config::limits::{Blocked, LevelOwner, LimitPart, ModelUse};
    use caudra_providers::HistoryProjectionError;
    use caudra_storage::id::{MessageId, SpaceId};
    use caudra_storage::spaces::limits::{BlockedCall, Budget, BudgetPeriod};
    use caudra_storage::spaces::{ALL_SPACES, GENERAL};
    use jiff::civil::date;
    use test_case::test_case;

    use super::*;
    use crate::native::WireControlError;
    use crate::test_support::{OFFLINE_SPEC, spaces_fixture};

    const LOGIN_MISSING: &str = "no saved credentials for 'xai' — run `caudra auth login xai`";
    const REJECTED: &str =
        "authentication failed: invalid x-api-key, run `caudra auth login` or check your API key";
    const RATE_LIMITED: &str = "rate limited: rate_limit_error: slow down (retry after 2m)";
    const BROKEN: &str = "server error (500): upstream exploded";
    const AUTH_REQUIRED_WIRE_CODE: i32 = -32000;
    const UNKNOWN_CALL: &str = "call-missing";
    const DOLLARS: f64 = 2.5;
    const TOKENS: u64 = 200_000;

    #[test]
    fn error_text_says_repeated_details_once() {
        assert_eq!(error_text(&internal(BROKEN)), BROKEN);
    }

    #[test_case(stop_failed(BROKEN) ; "details_that_differ")]
    #[test_case(AcpError::resource_not_found(None).data(json_str(BROKEN)) ; "the_reason_is_only_in_data")]
    #[test_case(session_ended() ; "no_data")]
    fn error_text_keeps_what_the_message_leaves_out(error: AcpError) {
        assert_eq!(error_text(&error), error.to_string());
    }

    #[test_case(LOGIN_MISSING, ErrorCode::AuthRequired, None ; "missing_credentials_ask_for_sign_in")]
    #[test_case(REJECTED, ErrorCode::AuthRequired, None ; "rejected_credentials_ask_for_sign_in")]
    #[test_case(RATE_LIMITED, ErrorCode::InternalError, Some(RATE_LIMIT_KIND) ; "rate_limit_is_marked")]
    #[test_case(BROKEN, ErrorCode::InternalError, None ; "other_failures_stay_internal")]
    fn an_agent_failure_carries_its_text_and_code(text: &str, code: ErrorCode, kind: Option<&str>) {
        let error = agent_failure(text);

        assert_eq!(error.code, code);
        assert_eq!(error.message, text);
        let data = error.data.expect("a failure carries data");
        assert_eq!(data[DATA_DETAILS], text);
        assert_eq!(data.get(DATA_KIND).and_then(Value::as_str), kind);
    }

    /// An anchor the conversation lacks is the client's mistake, and a conversation the owner
    /// could not read is not, whether the owner answers in process or across the native wire.
    #[test_case(AnchorError::NoToolCall(UNKNOWN_CALL.into()), ErrorCode::InvalidParams ; "an_anchor_the_conversation_lacks")]
    #[test_case(AnchorError::UnresolvedToolCall(UNKNOWN_CALL.into()), ErrorCode::InvalidParams ; "a_call_without_its_result")]
    #[test_case(AnchorError::History(HistoryProjectionError::NoncontiguousGroup { group_id: MessageId::generate() }), ErrorCode::InternalError ; "a_conversation_it_could_not_read")]
    fn an_anchor_refusal_keeps_its_code_across_the_native_wire(
        error: AnchorError,
        code: ErrorCode,
    ) {
        let refused = || ControlError::Rewind(RewindError::from(error.clone()));
        let in_process = control_error(refused());
        let across = control_error(ControlError::from(WireControlError::from(refused())));

        assert_eq!((in_process.code, across.code), (code, code));
        assert_eq!(across.message, in_process.message);
    }

    fn space(id: SpaceId, name: &str) -> LevelOwner {
        LevelOwner::Space {
            id,
            name: name.to_owned(),
        }
    }

    fn general() -> LevelOwner {
        space(GENERAL, "General")
    }

    fn blocked(part: LimitPart, item: &str) -> Refusal {
        Refusal::Blocked(Blocked {
            part,
            item: item.to_owned(),
            by: general(),
            reads: part == LimitPart::Tool,
        })
    }

    fn blocked_model(model_use: ModelUse) -> Refusal {
        blocked(LimitPart::Model(model_use), OFFLINE_SPEC)
    }

    fn spent(usd: Option<f64>, tokens: Option<u64>) -> Refusal {
        Refusal::Spent {
            by: LevelOwner::Task("scout".to_owned()),
            budget: Budget {
                usd,
                tokens,
                per: BudgetPeriod::Week,
            },
            next: date(2026, 11, 2),
        }
    }

    /// The refusal the fixture tells after `told`. It matches without a wildcard, so a new kind or
    /// part of refusal does not compile until it has its place in the row.
    fn after(told: &Refusal) -> Option<Refusal> {
        Some(match told {
            Refusal::Blocked(Blocked { part, .. }) => match part {
                LimitPart::Tool => blocked(LimitPart::Website, "example.com"),
                LimitPart::Website => blocked_model(ModelUse::Chat),
                LimitPart::Model(ModelUse::Chat) => blocked_model(ModelUse::Decision),
                LimitPart::Model(ModelUse::Decision) => blocked_model(ModelUse::Embedding),
                LimitPart::Model(ModelUse::Embedding) => blocked_model(ModelUse::Image),
                LimitPart::Model(ModelUse::Image) => {
                    blocked(LimitPart::ProviderAccount, "openai:work")
                }
                LimitPart::ProviderAccount => blocked(LimitPart::Profile, "reviewer"),
                LimitPart::Profile => blocked(LimitPart::Skill, "deploy"),
                LimitPart::Skill => blocked(LimitPart::McpServer, "github"),
                LimitPart::McpServer => blocked(LimitPart::Connection, "jira:alice"),
                LimitPart::Connection => blocked(LimitPart::Repository, "caudra/caudra"),
                LimitPart::Repository => Refusal::BlockedCall {
                    call: BlockedCall {
                        tool: "shell".to_owned(),
                        scope: "git push *".to_owned(),
                    },
                    by: space(ALL_SPACES, "All spaces"),
                },
            },
            Refusal::BlockedCall { .. } => Refusal::NotReadOnly { by: general() },
            Refusal::NotReadOnly { .. } => Refusal::OutsideProjects { by: general() },
            Refusal::OutsideProjects { .. } => Refusal::Unnamed {
                part: LimitPart::Repository,
                by: LevelOwner::Agent("reviewer".to_owned()),
            },
            Refusal::Unnamed { .. } => Refusal::Paused { by: general() },
            Refusal::Paused { .. } => spent(Some(DOLLARS), Some(TOKENS)),
            Refusal::Spent { budget, .. } => match (budget.usd, budget.tokens) {
                (Some(_), Some(_)) => spent(Some(DOLLARS), None),
                (Some(_), None) => spent(None, Some(TOKENS)),
                (None, _) => Refusal::Unpriced {
                    by: general(),
                    model: OFFLINE_SPEC.to_owned(),
                },
            },
            Refusal::Unpriced { .. } => Refusal::Gone,
            Refusal::Gone => Refusal::Unreadable {
                error: "database is locked".to_owned(),
            },
            Refusal::Unreadable { .. } => return None,
        })
    }

    /// What the web client parses: each kind of refusal, every part of the limits, every owner of
    /// a limit, a command that only reads, and a budget with both amounts or either one.
    #[test]
    fn a_refused_turn_speaks_what_the_web_client_reads() {
        let told = iter::successors(Some(blocked(LimitPart::Tool, "shell")), after)
            .map(|refusal| {
                let sentence = refusal.to_string();
                let error = limit_refused(&sentence, &refusal);
                assert_eq!(error.message, sentence);
                let mut data = error.data.unwrap();
                assert_eq!(data[DATA_DETAILS], sentence);
                assert_eq!(data[DATA_KIND], LIMIT_REFUSED_KIND);
                data[DATA_REFUSAL].take()
            })
            .collect();
        spaces_fixture("refusals", &Value::Array(told));
    }

    /// Clients read the number, not the name: -32000 is what starts sign-in.
    #[test]
    fn an_auth_failure_reaches_the_wire_as_auth_required() {
        let wire = serde_json::to_value(agent_failure(REJECTED)).unwrap();
        assert_eq!(wire["code"], AUTH_REQUIRED_WIRE_CODE);
    }
}
