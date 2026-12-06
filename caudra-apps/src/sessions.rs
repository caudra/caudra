//! `ctx.sessions` for trigger handlers. [`check`] reads the guest's commission and holds it to
//! `meta.uses.sessions` and the run's limit before anything opens; [`perform`] asks the host to
//! open the session and answers the guest with its id. A commission that may have opened a
//! session before it gave up halts the run: its outcome is unknown, and the run must not go on
//! as though no session opened.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{Effect, ErrorKind, Outcome, ToolError};
use crate::host::{AppHost, CommissionRequest, FailureKind, Redactor};
use crate::http::{Performed, Refusal, failed};
use crate::meta::{Uses, is_plain_absolute};

/// The most sessions one run may open.
pub const MAX_COMMISSIONS: u32 = 3;
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;
pub const NOT_A_HANDLER: &str = "ctx.sessions is available to trigger handlers only";
pub const UNDECLARED_SESSIONS: &str = "ctx.sessions needs `sessions: { cwd: [...] }` in meta.uses";
pub const TOO_MANY_COMMISSIONS: &str = "a run opens at most";
pub const BLANK_PROMPT: &str = "the prompt must not be blank";
pub const PROMPT_TOO_LARGE: &str = "the prompt is over its limit of";
pub const RELATIVE_CWD: &str = "cwd must be an absolute path with no `.` or `..` in it";
pub const OUTSIDE_ROOTS: &str = "cwd is under none of the directories meta.uses.sessions.cwd names";
pub const COMMISSION_UNKNOWN: &str =
    "the session may have opened before the commission gave up; the run stops here";
pub const BLANK_MODEL: &str = "model must not be blank";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestCommission {
    prompt: String,
    cwd: Option<String>,
    model: Option<String>,
}

/// The commission the guest asked for, refused when the call may not open a session or its
/// fields do not hold.
pub(crate) fn check(
    args: Value,
    uses: &Uses,
    handler: bool,
    opened: u32,
) -> Result<CommissionRequest, Refusal> {
    if !handler {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            NOT_A_HANDLER.to_owned(),
        ));
    }
    let Some(sessions) = &uses.sessions else {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            UNDECLARED_SESSIONS.to_owned(),
        ));
    };
    if opened >= MAX_COMMISSIONS {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("{TOO_MANY_COMMISSIONS} {MAX_COMMISSIONS} sessions"),
        ));
    }
    let guest: GuestCommission =
        serde_json::from_value(args).map_err(|error| Refusal::Invalid(error.to_string()))?;
    if guest.prompt.trim().is_empty() {
        return Err(Refusal::Invalid(BLANK_PROMPT.to_owned()));
    }
    if guest.prompt.len() > MAX_PROMPT_BYTES {
        return Err(Refusal::Invalid(format!(
            "{PROMPT_TOO_LARGE} {MAX_PROMPT_BYTES} bytes"
        )));
    }
    let cwd = guest
        .cwd
        .filter(|cwd| is_plain_absolute(cwd))
        .ok_or_else(|| Refusal::Invalid(RELATIVE_CWD.to_owned()))?;
    if !sessions
        .cwd
        .iter()
        .any(|root| Path::new(&cwd).starts_with(root))
    {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            format!("{OUTSIDE_ROOTS}: {cwd}"),
        ));
    }
    if guest
        .model
        .as_ref()
        .is_some_and(|model| model.trim().is_empty())
    {
        return Err(Refusal::Invalid(BLANK_MODEL.to_owned()));
    }
    Ok(CommissionRequest {
        prompt: guest.prompt,
        cwd,
        model: guest.model,
        roots: sessions.cwd.clone(),
        timeout: Duration::ZERO,
    })
}

/// Asks the host for the session within `time_left`; the guest gets `{ session }` or the host's
/// refusal, and a commission whose outcome is unknown halts the run.
pub(crate) fn perform(
    request: CommissionRequest,
    host: &dyn AppHost,
    time_left: Duration,
    redactor: &Redactor,
) -> Performed {
    let (cwd, model) = (request.cwd.clone(), request.model.clone());
    let answer = host.commission(CommissionRequest {
        timeout: time_left,
        ..request
    });
    let (session, error) = match &answer {
        Ok(session) => (Some(session.clone()), None),
        Err(refused) => (refused.session.clone(), Some(refused.failure.kind)),
    };
    let unknown = error == Some(FailureKind::UnknownOutcome);
    Performed {
        effect: Effect::Commission {
            cwd,
            model,
            session,
            error,
            outcome: unknown.then_some(Outcome::Unknown),
        },
        settlement: match &answer {
            Ok(session) => Ok(json!({ "session": session }).to_string()),
            Err(refused) => Err(failed(&refused.failure, redactor)),
        },
        halt: unknown.then(|| ToolError::new(ErrorKind::UnknownOutcome, COMMISSION_UNKNOWN)),
    }
}
