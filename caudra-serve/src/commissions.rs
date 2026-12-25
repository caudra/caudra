//! `/api/commissions`: the commissions the hub's agents request of each
//! other, which the owner reads, approves or rejects while a request waits
//! for an approval, guides, and cancels, as the user and never as an agent.
//! Approval is not acceptance: the assignee still accepts an approved request. Also
//! the client `caudra commissions` reaches them with. Refusals answer
//! `{"reason"}` as the mail endpoints do.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_agent::peers::hub::OwnerRefusal;
use caudra_agent::peers::mail::SenderNode;
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentError, AgentRegistry};
use caudra_storage::id::CommissionId;
use caudra_storage::messages::{
    Commission, CommissionLive, CommissionNote, CommissionQuery, ListedCommission,
    MAX_GUIDANCE_BYTES,
};
use http::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::form_urlencoded;

use crate::agents::{REVISION_CONFLICT, named, refusal as agent_refusal};
use crate::client::Client;
use crate::inbox::Aliases;
use crate::link::{MAIL_OFF, local_hub};
use crate::mail_ingress::{MailError, MailIngress, service};
use crate::node::SELF_NODE;
use crate::routes::AppState;
use crate::{ServeError, ServeRecord};

pub(crate) const COMMISSIONS_PATH: &str = "/api/commissions";
pub(crate) const COMMISSION_PATH: &str = "/api/commissions/{id}";
pub(crate) const APPROVE_PATH: &str = "/api/commissions/{id}/approve";
pub(crate) const REJECT_PATH: &str = "/api/commissions/{id}/reject";
pub(crate) const CANCEL_PATH: &str = "/api/commissions/{id}/cancel";
pub(crate) const GUIDE_PATH: &str = "/api/commissions/{id}/guide";
pub(crate) const DISMISS_PATH: &str = "/api/commissions/{id}/dismiss";
const ID_PLACEHOLDER: &str = "{id}";
const QUERY_SEPARATOR: char = '?';
const DEFAULT_PAGE: usize = 50;
const COMMISSIONS_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const COMMISSION_NOT_FOUND: &str = "commission_not_found";
pub(crate) const WRONG_STATE: &str = "wrong_state";
pub(crate) const REASON_REQUIRED: &str = "reason_required";
pub(crate) const TEXT_REQUIRED: &str = "text_required";
pub(crate) const TOO_LARGE: &str = "too_large";
const INVALID_FILTER: &str = "invalid_filter";
const INVALID_REQUEST: &str = "invalid_request";
pub const NO_COMMISSION_HUB: &str = "Commissions live on the hub, and no Caudra server runs on this machine. Start caudra serve here, or run the command on the hub's machine";

/// A commission as the owner reads it: who asked whom, by the names they
/// answer to now, and what.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommissionView {
    #[serde(flatten)]
    pub commission: Commission,
    /// The request's text, until message retention drops it.
    pub text: Option<String>,
    pub requester_alias: Option<String>,
    pub assignee_alias: Option<String>,
    /// The assignee's latest reports, oldest first, when shown on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<CommissionNote>,
    /// Where the owner's live view of its latest attempt opens, once one was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchPlace>,
}

/// The node whose ACP host serves the session a commission's attempt runs in,
/// as the browser names it: `self` for the hub's own process, else the linked
/// node's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchPlace {
    pub node: String,
    /// The machine's name, where the hub is that machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

impl WatchPlace {
    fn of(live: &CommissionLive, hub: &SenderNode) -> Self {
        if live.node == hub.id {
            Self {
                node: SELF_NODE.to_owned(),
                machine: Some(hub.label.clone()),
            }
        } else {
            Self {
                node: live.node.clone(),
                machine: None,
            }
        }
    }
}

/// Newest request first. `next` continues after the last one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommissionList {
    pub items: Vec<CommissionView>,
    pub next: Option<CommissionId>,
}

/// Which commissions a list answers; every filter left unset matches all.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommissionFilter {
    pub state: Option<String>,
    pub approval: Option<String>,
    /// The id or messaging name of the agent that requested or is assigned it.
    pub agent: Option<String>,
    /// The id or messaging name of the agent that requested it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    /// The `next` of the page before.
    pub before: Option<String>,
    pub limit: Option<usize>,
}

/// The owner's decision on the commission at `revision`, refused once
/// another change landed first.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub revision: u32,
    /// Why, for a rejection or a cancel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The owner's guidance for the assignee of the commission at `revision`,
/// which may `interrupt` the step the assignee works on.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guidance {
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
    pub revision: u32,
}

/// The owner's guidance as the hub noted it, and the commission after it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guided {
    pub commission: CommissionView,
    pub note: CommissionNote,
    /// The interrupt went out as plain guidance: the commission was
    /// accepted, not in progress.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub downgraded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerAction {
    Approve,
    Reject,
    Cancel,
}

impl OwnerAction {
    fn path(self) -> &'static str {
        match self {
            Self::Approve => APPROVE_PATH,
            Self::Reject => REJECT_PATH,
            Self::Cancel => CANCEL_PATH,
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(COMMISSIONS_PATH, get(list))
        .route(COMMISSION_PATH, get(show))
        .route(APPROVE_PATH, post(approve))
        .route(REJECT_PATH, post(reject))
        .route(CANCEL_PATH, post(cancel))
        .route(GUIDE_PATH, post(guide))
        .route(DISMISS_PATH, post(dismiss))
}

async fn list(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<CommissionFilter>,
) -> Result<Json<CommissionList>, MailError> {
    let mail = service(&state)?;
    let mut query = CommissionQuery {
        state: filter.state.as_deref().map(parsed).transpose()?,
        approval: filter.approval.as_deref().map(parsed).transpose()?,
        agent: None,
        requester: None,
        before: filter
            .before
            .map(|before| before.parse())
            .transpose()
            .map_err(|_| MailError::bad(INVALID_FILTER))?,
        limit: filter.limit.unwrap_or(DEFAULT_PAGE),
    };
    if let Some(agent) = filter.agent {
        query.agent = Some(registry(&mail, move |registry| named(registry, &agent)).await?);
    }
    if let Some(requester) = filter.requester {
        query.requester = Some(registry(&mail, move |registry| named(registry, &requester)).await?);
    }
    let page = mail.router.commissions(query).await.map_err(refused)?;
    let items = viewed(&mail, page.commissions).await?;
    Ok(Json(CommissionList {
        items,
        next: page.next,
    }))
}

async fn show(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<CommissionView>, MailError> {
    let mail = service(&state)?;
    Ok(Json(shown(&mail, commission_id(&id)?).await?))
}

async fn approve(
    state: State<Arc<AppState>>,
    id: Path<String>,
    decision: Json<Decision>,
) -> Result<Json<CommissionView>, MailError> {
    decide(state, id, decision, OwnerAction::Approve).await
}

async fn reject(
    state: State<Arc<AppState>>,
    id: Path<String>,
    decision: Json<Decision>,
) -> Result<Json<CommissionView>, MailError> {
    decide(state, id, decision, OwnerAction::Reject).await
}

async fn cancel(
    state: State<Arc<AppState>>,
    id: Path<String>,
    decision: Json<Decision>,
) -> Result<Json<CommissionView>, MailError> {
    decide(state, id, decision, OwnerAction::Cancel).await
}

async fn decide(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(decision): Json<Decision>,
    action: OwnerAction,
) -> Result<Json<CommissionView>, MailError> {
    let mail = service(&state)?;
    let id = commission_id(&id)?;
    let router = &mail.router;
    match action {
        OwnerAction::Approve => router.approve_commission(id, decision.revision).await,
        OwnerAction::Reject => {
            router
                .reject_commission(id, decision.revision, given(decision.reason)?)
                .await
        }
        OwnerAction::Cancel => {
            router
                .cancel_commission(id, decision.revision, &given(decision.reason)?)
                .await
        }
    }
    .map_err(refused)?;
    Ok(Json(shown(&mail, id).await?))
}

async fn guide(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(guidance): Json<Guidance>,
) -> Result<Json<Guided>, MailError> {
    let mail = service(&state)?;
    let id = commission_id(&id)?;
    if guidance.text.trim().is_empty() {
        return Err(MailError::bad(TEXT_REQUIRED));
    }
    if guidance.text.len() > MAX_GUIDANCE_BYTES {
        return Err(MailError::bad(TOO_LARGE));
    }
    let (_, note) = mail
        .router
        .guide_commission(id, guidance.revision, guidance.text, guidance.interrupt)
        .await
        .map_err(refused)?;
    Ok(Json(Guided {
        commission: shown(&mail, id).await?,
        downgraded: guidance.interrupt && !note.interrupt,
        note,
    }))
}

/// Takes a failed or declined commission out of the owner's inbox.
async fn dismiss(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, MailError> {
    let mail = service(&state)?;
    let id = commission_id(&id)?;
    mail.router.dismiss_commission(id).await.map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

fn given(reason: Option<String>) -> Result<String, MailError> {
    reason
        .filter(|reason| !reason.trim().is_empty())
        .ok_or_else(|| MailError::bad(REASON_REQUIRED))
}

fn commission_id(id: &str) -> Result<CommissionId, MailError> {
    id.parse()
        .map_err(|_| MailError::new(StatusCode::NOT_FOUND, COMMISSION_NOT_FOUND))
}

fn parsed<T: DeserializeOwned>(name: &str) -> Result<T, MailError> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|_| MailError::bad(INVALID_FILTER))
}

async fn shown(mail: &Arc<MailIngress>, id: CommissionId) -> Result<CommissionView, MailError> {
    let listed = mail.router.commission(id).await.map_err(refused)?;
    let mut viewed = viewed(mail, vec![listed]).await?;
    viewed.pop().ok_or_else(MailError::unavailable)
}

/// `listed` with the names their agents answer to now.
pub(crate) async fn viewed(
    mail: &Arc<MailIngress>,
    listed: Vec<ListedCommission>,
) -> Result<Vec<CommissionView>, MailError> {
    let hub = mail.node.clone();
    registry(mail, move |registry| {
        let mut aliases = Aliases::new(registry)?;
        listed
            .into_iter()
            .map(|listed| {
                let mut viewed = view(listed, &mut aliases)?;
                viewed.watch = viewed
                    .commission
                    .live
                    .as_deref()
                    .map(|live| WatchPlace::of(live, &hub));
                Ok(viewed)
            })
            .collect()
    })
    .await
}

pub(crate) fn view(
    listed: ListedCommission,
    aliases: &mut Aliases,
) -> Result<CommissionView, AgentError> {
    let commission = listed.commission;
    Ok(CommissionView {
        requester_alias: aliases.of(commission.requester)?,
        assignee_alias: aliases.of(commission.assignee)?,
        text: listed.text,
        notes: listed.notes,
        commission,
        watch: None,
    })
}

async fn registry<T: Send + 'static>(
    mail: &Arc<MailIngress>,
    action: impl FnOnce(&AgentRegistry) -> Result<T, AgentError> + Send + 'static,
) -> Result<T, MailError> {
    let state = mail.state.clone();
    tokio::task::spawn_blocking(move || {
        AgentRegistry::open(&state).and_then(|registry| action(&registry))
    })
    .await
    .map_err(MailError::internal)?
    .map_err(agent_refusal)
}

fn refused(refusal: OwnerRefusal) -> MailError {
    match refusal {
        OwnerRefusal::Unknown(_) => MailError::new(StatusCode::NOT_FOUND, COMMISSION_NOT_FOUND),
        OwnerRefusal::Stale { .. } => MailError::new(StatusCode::CONFLICT, REVISION_CONFLICT),
        OwnerRefusal::WrongState(detail) => {
            MailError::new(StatusCode::CONFLICT, WRONG_STATE).with_detail(detail)
        }
        OwnerRefusal::Invalid(detail) => MailError::bad(INVALID_REQUEST).with_detail(detail),
        OwnerRefusal::Unavailable(_) => MailError::unavailable(),
    }
}

/// Why `caudra commissions` reached no hub, or what the hub refused.
#[derive(Debug, thiserror::Error)]
pub enum CommissionsError {
    #[error("{NO_COMMISSION_HUB}")]
    NotTheHub,
    #[error("{MAIL_OFF}")]
    MailOff,
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Serve(ServeError),
}

impl From<ServeError> for CommissionsError {
    fn from(error: ServeError) -> Self {
        #[derive(Deserialize)]
        struct Said {
            reason: String,
            detail: Option<String>,
        }
        match error {
            ServeError::Refused { status, .. } if status == StatusCode::SERVICE_UNAVAILABLE => {
                Self::MailOff
            }
            ServeError::Refused { pid, status, said } => {
                match serde_json::from_str::<Said>(&said) {
                    Ok(Said { reason, detail }) => Self::Refused(describe(&reason, detail)),
                    Err(_) => Self::Serve(ServeError::Refused { pid, status, said }),
                }
            }
            error => Self::Serve(error),
        }
    }
}

fn describe(reason: &str, detail: Option<String>) -> String {
    let text = match reason {
        COMMISSION_NOT_FOUND => "The hub has no commission with that id",
        REVISION_CONFLICT => "The commission changed since it was read; show it again and retry",
        WRONG_STATE => {
            "The commission is not in a state that allows this: only a request awaiting approval is approved or rejected, only an accepted or running commission is guided, and a finished commission is never cancelled"
        }
        REASON_REQUIRED => "Give a reason",
        TEXT_REQUIRED => "Give the guidance text",
        TOO_LARGE => "Guidance takes at most 4 KiB",
        INVALID_FILTER => "That is not a commission state, approval, or id",
        INVALID_REQUEST => "The hub refused the request as invalid; keep the reason short",
        other => return detail.unwrap_or_else(|| format!("The hub refused: {other}")),
    };
    text.to_owned()
}

/// The server of `state_dir`, whose hub keeps the commissions, while it runs.
fn commission_hub(state_dir: &StateDir) -> Result<ServeRecord, CommissionsError> {
    local_hub(state_dir)?.ok_or(CommissionsError::NotTheHub)
}

/// Whether the server of `state_dir` runs, so its user owns the commissions its hub keeps.
pub fn keeps_commissions(state_dir: &StateDir) -> bool {
    commission_hub(state_dir).is_ok()
}

fn call<T: DeserializeOwned, B: Serialize>(
    state_dir: &StateDir,
    method: Method,
    path: &str,
    body: Option<&B>,
) -> Result<T, CommissionsError> {
    let record = commission_hub(state_dir)?;
    Ok(Client::new()?.json(&record, method, path, body, COMMISSIONS_TIMEOUT)?)
}

fn at(template: &str, id: &CommissionId) -> String {
    template.replace(ID_PLACEHOLDER, &id.to_string())
}

/// The commissions `filter` matches, newest request first.
pub fn list_commissions(
    state_dir: &StateDir,
    filter: &CommissionFilter,
) -> Result<CommissionList, CommissionsError> {
    let mut query = form_urlencoded::Serializer::new(String::new());
    let fields = [
        ("state", filter.state.clone()),
        ("approval", filter.approval.clone()),
        ("agent", filter.agent.clone()),
        ("requester", filter.requester.clone()),
        ("before", filter.before.clone()),
        ("limit", filter.limit.map(|limit| limit.to_string())),
    ];
    for (name, value) in fields {
        if let Some(value) = value {
            query.append_pair(name, &value);
        }
    }
    let path = format!("{COMMISSIONS_PATH}{QUERY_SEPARATOR}{}", query.finish());
    call(state_dir, Method::GET, &path, None::<&()>)
}

pub fn show_commission(
    state_dir: &StateDir,
    id: &CommissionId,
) -> Result<CommissionView, CommissionsError> {
    call(
        state_dir,
        Method::GET,
        &at(COMMISSION_PATH, id),
        None::<&()>,
    )
}

/// The owner's `guidance` for the assignee of commission `id`.
pub fn guide_commission(
    state_dir: &StateDir,
    id: &CommissionId,
    guidance: &Guidance,
) -> Result<Guided, CommissionsError> {
    call(state_dir, Method::POST, &at(GUIDE_PATH, id), Some(guidance))
}

/// The owner's `action` on commission `id` under `decision`.
pub fn decide_commission(
    state_dir: &StateDir,
    id: &CommissionId,
    action: OwnerAction,
    decision: &Decision,
) -> Result<CommissionView, CommissionsError> {
    call(
        state_dir,
        Method::POST,
        &at(action.path(), id),
        Some(decision),
    )
}

#[cfg(test)]
mod tests {
    use caudra_agent::peers::mail::SenderNode;
    use caudra_storage::messages::CommissionLive;
    use test_case::test_case;

    use super::WatchPlace;
    use crate::node::SELF_NODE;

    const HUB: &str = "hub-node";
    const HUB_LABEL: &str = "studio";
    const LINKED: &str = "linked-node";

    #[test_case(HUB, SELF_NODE, Some(HUB_LABEL); "on_the_hub")]
    #[test_case(LINKED, LINKED, None; "on_a_linked_node")]
    fn a_commission_is_watched_where_its_attempt_runs(
        runs_on: &str,
        node: &str,
        machine: Option<&str>,
    ) {
        let live = CommissionLive {
            route: String::new(),
            session: String::new(),
            node: runs_on.into(),
            generation: String::new(),
            attempt: 1,
            claimed_ms: 0,
            finished_ms: None,
        };
        let hub = SenderNode {
            id: HUB.into(),
            label: HUB_LABEL.into(),
        };

        let place = WatchPlace::of(&live, &hub);

        assert_eq!(
            (place.node.as_str(), place.machine.as_deref()),
            (node, machine)
        );
    }
}
