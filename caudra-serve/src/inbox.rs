//! `/api/inbox`: what waits on the hub's owner. Held messages, mail the hub
//! could not deliver yet with why, mail it gave up on, the persistent agents
//! whose conversation waits for an approval, the spaces whose budget is spent
//! until the owner raises it or lets their work wait, the commissions whose
//! request waits for the owner's approval, those that failed or were declined
//! until the owner dismisses them, and the consumer groups' work paused for
//! the owner to retry or cancel. A kind the list caps says how many more wait
//! in `more`. The hub never decides a held message: its
//! review and the owner's decision go to the node holding it, whose inbound
//! policy stays the authority. `/api/events` tells each time the list may
//! have changed. Refusals answer `{"reason"}` as the mail endpoints do.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_agent::native::{WireHeldReview, WirePeerDecision, WirePeerDecisionResult};
use caudra_agent::peers::QueuedSummary;
use caudra_agent::peers::hub::{InboxRefusal, WorkReview};
use caudra_agent::peers::mail::SenderNode;
use caudra_agent::spaces::owner::Spent;
use caudra_config::limits::Refusal;
use caudra_config::spaces::{SpaceContext, SpentBudget};
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentError, AgentRegistry};
use caudra_storage::chains::{DAY_MS, day_of};
use caudra_storage::id::{AgentId, SessionId, SpaceId};
use caudra_storage::mail::{InboxCursor, InboxEntry, InboxKind, InboxQuery, MailQueue};
use caudra_storage::messages::{
    ListedCommission, MAX_COMMISSION_PAGE, MessageLog, MessageSender, NewMessage, WorkItem,
    WorkState,
};
use caudra_storage::spaces::limits::Budget;
use caudra_storage::spaces::{GENERAL, SpaceTree};
use caudra_terminal_host::status::{BlockKind, PaneState};
use http::StatusCode;
use jiff::civil::Date;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tokio::sync::watch;

use crate::commissions::{CommissionView, view};
use crate::link::{LinkHub, now_ms};
use crate::mail_ingress::{MailError, MailIngress, service};
use crate::routes::AppState;
use crate::spaces::Owner;

pub(crate) const INBOX_PATH: &str = "/api/inbox";
pub(crate) const INBOX_SUMMARY_PATH: &str = "/api/inbox/summary";
pub(crate) const REVIEW_PATH: &str = "/api/inbox/{row}/review";
pub(crate) const DECISION_PATH: &str = "/api/inbox/{row}/decision";
pub(crate) const WORK_REVIEW_PATH: &str = "/api/inbox/work/{work}";
pub(crate) const PUT_OFF_PATH: &str = "/api/inbox/budget/{space}/later";
const DEFAULT_PAGE: usize = 50;
/// The ledger returns totals alongside a page of at least one row.
const MIN_PAGE: usize = 1;
const BLOCKED: &str = "blocked";
/// The paused work items the first page lists.
pub(crate) const MAX_PAUSED_WORK: usize = 100;
/// The characters of a message's text the list shows.
const PREVIEW_CHARS: usize = 280;
const KINDS_SEPARATOR: char = ',';
pub(crate) const ITEM_NOT_FOUND: &str = "inbox_item_not_found";
pub(crate) const STALE_REVIEW: &str = "stale_review";
pub(crate) const HOLDER_UNREACHABLE: &str = "holder_unreachable";
pub(crate) const DECISION_REFUSED: &str = "decision_refused";
const INVALID_KIND: &str = "invalid_kind";

/// What an inbox item waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// The recipient's inbound policy holds it for the owner's approval.
    Held,
    /// The hub could not deliver it yet, and says why.
    QueueProblem,
    Expired,
    DeadLettered,
    /// A persistent agent's conversation waits for the owner.
    Approval,
    /// The budget of a space is spent, and work waits until it starts over
    /// or the owner raises it.
    Budget,
    /// A commission whose request waits for the owner's approval.
    Commission,
    /// A commission that failed or that its assignee declined, until the
    /// owner dismisses it.
    CommissionFailed,
    /// A consumer group's work paused for the owner to retry or cancel.
    WorkReview,
}

impl From<InboxKind> for ItemKind {
    fn from(kind: InboxKind) -> Self {
        match kind {
            InboxKind::Held => Self::Held,
            InboxKind::QueueProblem => Self::QueueProblem,
            InboxKind::Expired => Self::Expired,
            InboxKind::DeadLettered => Self::DeadLettered,
        }
    }
}

impl ItemKind {
    fn stored(self) -> Option<InboxKind> {
        match self {
            Self::Held => Some(InboxKind::Held),
            Self::QueueProblem => Some(InboxKind::QueueProblem),
            Self::Expired => Some(InboxKind::Expired),
            Self::DeadLettered => Some(InboxKind::DeadLettered),
            Self::Approval
            | Self::Budget
            | Self::Commission
            | Self::CommissionFailed
            | Self::WorkReview => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    /// The `next` of the page before.
    before: Option<i64>,
    limit: Option<usize>,
    /// Comma-separated kinds; every kind when absent.
    kinds: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct InboxItem {
    pub kind: ItemKind,
    /// The mail's row, which a review and a decision name; none for an approval.
    pub row: Option<i64>,
    /// The agent it waits for; none for a budget and for group work, which
    /// any member takes.
    pub agent: Option<AgentId>,
    /// The messaging name the agent answers to now.
    pub alias: Option<String>,
    /// Who sent the mail or published the work, and the start of its text.
    pub sender: Option<QueuedSummary>,
    pub reason: Option<String>,
    /// When the mail was sent, the conversation bound, or the period of the
    /// budget began.
    pub created_ms: u64,
    pub expires_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub attempts: u32,
    /// The conversation an approval waits in, and its node.
    pub session: Option<SessionId>,
    pub node: Option<String>,
    pub block: Option<BlockKind>,
    /// The commission that waits, which its own endpoints decide.
    pub commission: Option<Box<CommissionView>>,
    /// The paused work item that waits.
    pub work: Option<Box<PausedWork>>,
    /// The spent budget that waits.
    pub budget: Option<Box<BudgetItem>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct PausedWork {
    pub group: String,
    pub name: String,
    /// Names the item's state the owner read, which a review sends back.
    pub revision: u64,
}

/// The spent budget of a space, and what the space spent of it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct BudgetItem {
    pub space: SpaceId,
    pub name: String,
    #[serde(flatten)]
    pub budget: Budget,
    pub spent: Spent,
    /// The UTC date it starts over on.
    pub next: Date,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkReviewRequest {
    pub action: WorkReview,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct WorkReviewReply {
    pub state: WorkState,
}

/// Approvals first, then spent budgets, then commissions and paused work
/// newest first, then the mail newest first. `next` continues the mail.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct InboxList {
    pub items: Vec<InboxItem>,
    pub next: Option<i64>,
    /// The owner paused mail, so the hub wakes and delivers none of it.
    pub paused: bool,
    /// What waits beyond the items of each kind the list stops at a cap.
    pub more: Unlisted,
}

#[derive(Serialize)]
struct InboxSummary {
    held: usize,
    budget: usize,
    commission: usize,
    commission_failed: usize,
    work_review: usize,
    approvals: Vec<Approval>,
}

#[derive(Serialize)]
struct Approval {
    node: String,
    session: SessionId,
    #[serde(serialize_with = "block_name")]
    block: Option<BlockKind>,
}

fn block_name<S: Serializer>(block: &Option<BlockKind>, serializer: S) -> Result<S::Ok, S::Error> {
    match block {
        Some(kind) => kind.serialize(serializer),
        None => serializer.serialize_str(BLOCKED),
    }
}

/// How many items of each capped kind wait beyond those the list holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct Unlisted {
    pub commission: usize,
    pub commission_failed: usize,
    pub work_review: usize,
}

/// Up to a cap of one kind, and how many there are in all.
type Capped<T> = (Vec<T>, usize);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct ReviewReply {
    /// Names the admission reviewed, which a decision sends back.
    pub revision: String,
    #[serde(flatten)]
    pub review: WireHeldReview,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRequest {
    pub decision: WirePeerDecision,
    /// The review's token and revision, as the review answered them.
    pub token: u64,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub struct DecisionReply {
    pub result: WirePeerDecisionResult,
}

/// The spent budgets the owner is asked about. The question about one goes
/// once the owner raises it, or lets its work wait until it starts over.
pub(crate) struct SpentBudgets {
    state: StateDir,
    spaces: OnceLock<SpaceContext>,
    /// The spaces whose work the owner lets wait, each with the date its
    /// budget starts over on. A restart asks again.
    put_off: Mutex<HashMap<SpaceId, Date>>,
    /// What the inbox was last told of.
    told: Mutex<Vec<Refusal>>,
    inbox: watch::Sender<u64>,
}

/// Every call blocks on storage.
impl SpentBudgets {
    /// Those of the spaces in `state`, which move `inbox` as they change.
    pub(crate) fn new(state: StateDir, inbox: watch::Sender<u64>) -> Self {
        Self {
            state,
            spaces: OnceLock::new(),
            put_off: Mutex::default(),
            told: Mutex::default(),
            inbox,
        }
    }

    /// The spaces, from General.
    pub(crate) fn spaces(&self) -> Result<&SpaceContext, Refusal> {
        if let Some(spaces) = self.spaces.get() {
            return Ok(spaces);
        }
        let spaces = SpaceContext::enter(&self.state, None, GENERAL)?;
        Ok(self.spaces.get_or_init(|| spaces))
    }

    /// Those the owner is asked about now.
    pub(crate) fn waiting(&self) -> Result<Vec<SpentBudget>, Refusal> {
        let mut spent = self.spaces()?.spent_budgets()?;
        let mut put_off = self.put_off.lock().unwrap_or_else(PoisonError::into_inner);
        put_off.retain(|space, next| {
            (spent.iter()).any(|spent| spent.space == *space && spent.next == *next)
        });
        spent.retain(|spent| !put_off.contains_key(&spent.space));
        Ok(spent)
    }

    /// Moves the inbox when what waits changed since it was last told.
    pub(crate) fn tell(&self) -> Result<(), Refusal> {
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        let waiting: Vec<Refusal> = self.waiting()?.iter().map(SpentBudget::refusal).collect();
        if *told != waiting {
            *told = waiting;
            self.inbox.send_modify(|version| *version += 1);
        }
        Ok(())
    }

    /// Lets the work of `space` wait until its budget starts over, and
    /// answers whether there is such a space.
    fn put_off(&self, space: SpaceId) -> Result<bool, Refusal> {
        let spaces = self.spaces()?;
        let spent = spaces.spent_budgets()?;
        let Some(spent) = spent.iter().find(|spent| spent.space == space) else {
            return Ok(spaces.current()?.tree().get(space).is_some());
        };
        self.put_off
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(space, spent.next);
        self.tell()?;
        Ok(true)
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(INBOX_PATH, get(list))
        .route(INBOX_SUMMARY_PATH, get(summary))
        .route(REVIEW_PATH, get(review))
        .route(DECISION_PATH, post(decide))
        .route(WORK_REVIEW_PATH, post(review_work))
        .route(PUT_OFF_PATH, post(put_off))
}

async fn summary(State(state): State<Arc<AppState>>) -> Result<Json<InboxSummary>, MailError> {
    let mail = service(&state)?;
    let links = linked(&state)?;
    let awaiting = mail.router.awaiting_approval(MIN_PAGE).await;
    let (_, commission) = awaiting.map_err(MailError::internal)?;
    let failed = mail.router.failed_commissions(MIN_PAGE).await;
    let (_, commission_failed) = failed.map_err(MailError::internal)?;
    let paused = mail.router.paused_work(MIN_PAGE).await;
    let (_, work_review) = paused.map_err(MailError::internal)?;
    tokio::task::spawn_blocking(move || {
        let held = MailQueue::open(&mail.state)
            .and_then(|queue| queue.held())
            .map_err(MailError::internal)?;
        let registry = AgentRegistry::open(&mail.state).map_err(MailError::internal)?;
        let approvals = waiting(&registry, &links, |_, _, approval| Ok(approval))
            .map_err(MailError::internal)?;
        let budgets = mail.budgets.waiting().map_err(MailError::internal)?;
        Ok(Json(InboxSummary {
            held,
            budget: budgets.len(),
            commission,
            commission_failed,
            work_review,
            approvals,
        }))
    })
    .await
    .map_err(MailError::internal)?
}

async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<InboxList>, MailError> {
    let mail = service(&state)?;
    let links = linked(&state)?;
    let kinds = kinds(query.kinds.as_deref())?;
    let stored: Vec<InboxKind> = kinds.iter().filter_map(|kind| kind.stored()).collect();
    let first = query.before.is_none();
    let approvals = first && kinds.contains(&ItemKind::Approval);
    let budgets = first && kinds.contains(&ItemKind::Budget);
    let awaiting = if first && kinds.contains(&ItemKind::Commission) {
        let awaiting = mail.router.awaiting_approval(MAX_COMMISSION_PAGE).await;
        awaiting.map_err(MailError::internal)?
    } else {
        Capped::default()
    };
    let failed = if first && kinds.contains(&ItemKind::CommissionFailed) {
        let failed = mail.router.failed_commissions(MAX_COMMISSION_PAGE).await;
        failed.map_err(MailError::internal)?
    } else {
        Capped::default()
    };
    let paused = if first && kinds.contains(&ItemKind::WorkReview) {
        let paused = mail.router.paused_work(MAX_PAUSED_WORK).await;
        paused.map_err(MailError::internal)?
    } else {
        Capped::default()
    };
    let query = (!stored.is_empty()).then(|| InboxQuery {
        kinds: stored,
        agent: None,
        before: query.before.map(InboxCursor),
        limit: query.limit.unwrap_or(DEFAULT_PAGE),
    });
    let listed = tokio::task::spawn_blocking(move || {
        let commissions = (awaiting, failed);
        listed(
            &mail,
            &links,
            query,
            approvals,
            budgets,
            commissions,
            paused,
        )
    })
    .await
    .map_err(MailError::internal)??;
    Ok(Json(listed))
}

fn listed(
    mail: &MailIngress,
    links: &LinkHub,
    query: Option<InboxQuery>,
    approvals: bool,
    budgets: bool,
    ((awaiting, awaiting_total), (failed, failed_total)): (
        Capped<ListedCommission>,
        Capped<ListedCommission>,
    ),
    (paused, paused_total): Capped<WorkItem>,
) -> Result<InboxList, MailError> {
    let registry = AgentRegistry::open(&mail.state).map_err(MailError::internal)?;
    let mut aliases = Aliases::new(&registry).map_err(MailError::internal)?;
    let mut items = if approvals {
        waiting(&registry, links, |agent, created_ms, approval| {
            Ok(InboxItem {
                kind: ItemKind::Approval,
                row: None,
                alias: aliases.of(agent)?,
                agent: Some(agent),
                sender: None,
                reason: None,
                created_ms,
                expires_ms: None,
                finished_ms: None,
                attempts: 0,
                session: Some(approval.session),
                node: Some(approval.node),
                block: approval.block,
                commission: None,
                work: None,
                budget: None,
            })
        })
        .map_err(MailError::internal)?
    } else {
        Vec::new()
    };
    if budgets {
        let spent = mail.budgets.waiting().map_err(MailError::internal)?;
        items.extend(spent.into_iter().map(budget_item));
    }
    let more = Unlisted {
        commission: awaiting_total.saturating_sub(awaiting.len()),
        commission_failed: failed_total.saturating_sub(failed.len()),
        work_review: paused_total.saturating_sub(paused.len()),
    };
    for (kind, listed) in [
        (ItemKind::Commission, awaiting),
        (ItemKind::CommissionFailed, failed),
    ] {
        for listed in listed {
            let commission = view(listed, &mut aliases).map_err(MailError::internal)?;
            items.push(commission_item(kind, commission));
        }
    }
    items.extend(
        paused
            .into_iter()
            .map(|item| paused_item(item, &mail.node.id)),
    );
    let mut next = None;
    if let Some(query) = query {
        let page = mail.router.inbox(&query).map_err(MailError::internal)?;
        next = page.next.map(|cursor| cursor.0);
        for entry in page.entries {
            items.push(mailed(entry, mail, &mut aliases)?);
        }
    }
    Ok(InboxList {
        items,
        next,
        paused: mail.router.paused(),
        more,
    })
}

/// The commission that waits for the owner as `kind`: one awaiting
/// approval until its deadline, or one that ended without its result.
fn commission_item(kind: ItemKind, commission: CommissionView) -> InboxItem {
    let shown = &commission.commission;
    let ended = kind == ItemKind::CommissionFailed;
    InboxItem {
        kind,
        row: None,
        agent: Some(shown.assignee),
        alias: commission.assignee_alias.clone(),
        sender: None,
        reason: ended.then(|| shown.reason.clone()).flatten(),
        created_ms: shown.created_ms,
        expires_ms: (!ended).then_some(shown.deadline_ms).flatten(),
        finished_ms: ended.then_some(shown.updated_ms),
        attempts: 0,
        session: None,
        node: None,
        block: None,
        commission: Some(Box::new(commission)),
        work: None,
        budget: None,
    }
}

/// The spent budget of a space as the list shows it.
fn budget_item(spent: SpentBudget) -> InboxItem {
    let per = spent.budget.per;
    InboxItem {
        kind: ItemKind::Budget,
        row: None,
        agent: None,
        alias: None,
        sender: None,
        reason: Some(spent.refusal().to_string()),
        created_ms: per.around(day_of(now_ms())).start * DAY_MS,
        expires_ms: None,
        finished_ms: None,
        attempts: 0,
        session: None,
        node: None,
        block: None,
        commission: None,
        work: None,
        budget: Some(Box::new(BudgetItem {
            space: spent.space,
            name: spent.name,
            spent: Spent {
                amount: spent.spent,
                per,
            },
            budget: spent.budget,
            next: spent.next,
        })),
    }
}

/// The live alias of each agent as its owner writes it, read once per list.
pub(crate) struct Aliases<'a> {
    registry: &'a AgentRegistry,
    tree: SpaceTree,
    known: HashMap<AgentId, Option<String>>,
}

impl<'a> Aliases<'a> {
    pub(crate) fn new(registry: &'a AgentRegistry) -> Result<Self, AgentError> {
        Ok(Self {
            registry,
            tree: registry.spaces().tree()?,
            known: HashMap::new(),
        })
    }

    pub(crate) fn of(&mut self, agent: AgentId) -> Result<Option<String>, AgentError> {
        if let Some(alias) = self.known.get(&agent) {
            return Ok(alias.clone());
        }
        let alias = self
            .registry
            .alias_of(&agent)?
            .map(|binding| self.tree.name(&binding.alias));
        self.known.insert(agent, alias.clone());
        Ok(alias)
    }
}

/// The persistent agents whose conversation waits for the owner.
fn waiting<T>(
    registry: &AgentRegistry,
    links: &LinkHub,
    mut project: impl FnMut(AgentId, u64, Approval) -> Result<T, AgentError>,
) -> Result<Vec<T>, AgentError> {
    let mut items = Vec::new();
    for agent in registry.persistent_agents()? {
        let Some(conversation) = registry.conversation(&agent.id)? else {
            continue;
        };
        let Some(PaneState::Blocked(block)) =
            links.session_state(&agent.node, conversation.session)
        else {
            continue;
        };
        let approval = Approval {
            node: agent.node,
            session: conversation.session,
            block,
        };
        items.push(project(agent.id, conversation.bound_ms, approval)?);
    }
    Ok(items)
}

/// `sender` as the list shows it: the start of the text, and the sender's
/// machine only when it is not the hub's own, `hub`.
fn previewed(mut sender: QueuedSummary, hub: &str) -> QueuedSummary {
    sender.text = sender.text.chars().take(PREVIEW_CHARS).collect();
    sender.sender_machine = sender.sender_machine.filter(|machine| machine.id != hub);
    sender
}

/// `entry` as the list shows it. The copy queued for an agent does not name a
/// sender of another space, so the owner reads that one from the history.
fn mailed(
    entry: InboxEntry,
    mail: &MailIngress,
    aliases: &mut Aliases,
) -> Result<InboxItem, MailError> {
    let hub = &mail.node.id;
    let mut sender = QueuedSummary::of(&entry.delivery).map(|sender| previewed(sender, hub));
    if let Some(queued) = &mut sender
        && let Some(machine) = &queued.sender_machine
        && machine.id.is_empty()
    {
        let message = MessageLog::open_existing(&mail.state)
            .and_then(|history| history.message(&entry.sender_route, &entry.message_id))
            .map_err(MailError::internal)?;
        match message {
            Some(message) => {
                *queued = QueuedSummary {
                    thread_topic: queued.thread_topic.take(),
                    ..recorded(message.message, hub)
                }
            }
            None => queued.sender_machine = None,
        }
    }
    Ok(InboxItem {
        kind: entry.kind.into(),
        row: Some(entry.id),
        alias: aliases.of(entry.agent).map_err(MailError::internal)?,
        agent: Some(entry.agent),
        sender,
        reason: entry.reason,
        created_ms: entry.created_ms,
        expires_ms: entry.expires_ms,
        finished_ms: entry.finished_ms,
        attempts: entry.attempts,
        session: None,
        node: None,
        block: None,
        commission: None,
        work: None,
        budget: None,
    })
}

/// Who sent `message` and the start of its text, as the list shows them.
fn recorded(message: NewMessage, hub: &str) -> QueuedSummary {
    let MessageSender {
        name,
        handle,
        external,
        node,
        node_label,
        token,
        ..
    } = message.sender;
    let sender = QueuedSummary {
        sender_name: name,
        sender_handle: handle,
        sender_machine: node.map(|id| SenderNode {
            label: node_label.unwrap_or_else(|| id.clone()),
            id,
        }),
        external,
        webhook: token.is_some(),
        text: message.text,
        thread_topic: None,
    };
    previewed(sender, hub)
}

/// The paused work `item` as the list shows it, with who published it.
fn paused_item(item: WorkItem, hub: &str) -> InboxItem {
    InboxItem {
        kind: ItemKind::WorkReview,
        row: None,
        agent: None,
        alias: None,
        sender: Some(recorded(item.message.message, hub)),
        reason: item.reason,
        created_ms: item.created_ms,
        expires_ms: None,
        finished_ms: None,
        attempts: item.attempts,
        session: None,
        node: None,
        block: None,
        commission: None,
        work: Some(Box::new(PausedWork {
            group: item.group,
            name: item.name,
            revision: item.changed,
        })),
        budget: None,
    }
}

fn kinds(names: Option<&str>) -> Result<Vec<ItemKind>, MailError> {
    let Some(names) = names else {
        return Ok(vec![
            ItemKind::Approval,
            ItemKind::Budget,
            ItemKind::Commission,
            ItemKind::CommissionFailed,
            ItemKind::WorkReview,
            ItemKind::Held,
            ItemKind::QueueProblem,
            ItemKind::Expired,
            ItemKind::DeadLettered,
        ]);
    };
    names
        .split(KINDS_SEPARATOR)
        .map(|name| {
            serde_json::from_value(Value::String(name.trim().to_owned()))
                .map_err(|_| MailError::bad(INVALID_KIND))
        })
        .collect()
}

/// `GET /api/inbox/{row}/review`: the node holding the message reviews it.
async fn review(
    State(state): State<Arc<AppState>>,
    Path(row): Path<i64>,
) -> Result<Json<ReviewReply>, MailError> {
    let mail = service(&state)?;
    let reviewed = mail.router.review_held(row).await.map_err(refused)?;
    Ok(Json(ReviewReply {
        revision: reviewed.revision,
        review: reviewed.review,
    }))
}

/// `POST /api/inbox/{row}/decision`: hands the owner's decision to the node
/// holding the message, under the review it answered.
async fn decide(
    State(state): State<Arc<AppState>>,
    Path(row): Path<i64>,
    Json(request): Json<DecisionRequest>,
) -> Result<Json<DecisionReply>, MailError> {
    let mail = service(&state)?;
    let result = mail
        .router
        .decide_held(row, &request.revision, request.token, request.decision)
        .await
        .map_err(refused)?;
    Ok(Json(DecisionReply { result }))
}

/// `POST /api/inbox/work/{work}`: the owner retries or cancels paused work,
/// as it stood when the owner read it.
async fn review_work(
    State(state): State<Arc<AppState>>,
    Path(work): Path<String>,
    Json(request): Json<WorkReviewRequest>,
) -> Result<Json<WorkReviewReply>, MailError> {
    let mail = service(&state)?;
    let item = mail
        .router
        .review_work(work, request.revision, request.action)
        .await
        .map_err(refused)?;
    Ok(Json(WorkReviewReply { state: item.state }))
}

/// `POST /api/inbox/budget/{space}/later`: the owner lets the work of `space`
/// wait until its budget starts over, so the inbox asks no more until then.
async fn put_off(
    State(state): State<Arc<AppState>>,
    _: Owner,
    Path(space): Path<SpaceId>,
) -> Result<StatusCode, MailError> {
    let mail = service(&state)?;
    let known = tokio::task::spawn_blocking(move || mail.budgets.put_off(space))
        .await
        .map_err(MailError::internal)?
        .map_err(MailError::internal)?;
    if known {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(MailError::new(StatusCode::NOT_FOUND, ITEM_NOT_FOUND))
    }
}

fn refused(refusal: InboxRefusal) -> MailError {
    match refusal {
        InboxRefusal::NotHeld => MailError::new(StatusCode::NOT_FOUND, ITEM_NOT_FOUND),
        InboxRefusal::Stale => MailError::new(StatusCode::CONFLICT, STALE_REVIEW),
        InboxRefusal::Unreachable => MailError::new(StatusCode::CONFLICT, HOLDER_UNREACHABLE),
        InboxRefusal::Refused(detail) => {
            MailError::new(StatusCode::CONFLICT, DECISION_REFUSED).with_detail(detail)
        }
        InboxRefusal::Store(error) => MailError::internal(error),
    }
}

fn linked(state: &AppState) -> Result<Arc<LinkHub>, MailError> {
    state
        .nodes
        .links()
        .cloned()
        .map_err(|_| MailError::unavailable())
}

#[cfg(test)]
mod tests {
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::{BudgetPeriod, Limits};
    use caudra_storage::spaces::{ALL_SPACES, NewSpace, SpaceSpend};
    use tempfile::TempDir;

    use super::*;

    const TESTER: &str = "tester";
    const SPACE: &str = "Release";
    const DAILY_USD: f64 = 1.0;

    /// The date moved back a day stands in for a period that is over.
    #[test]
    fn later_hides_the_entry_until_the_next_period() {
        let directory = TempDir::new().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let budget = Budget {
            usd: Some(DAILY_USD),
            tokens: None,
            per: BudgetPeriod::Day,
        };
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits {
                budget: Some(budget),
                ..Limits::default()
            },
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&state).unwrap();
        let space = database.spaces().create(space, TESTER).unwrap().id;
        let spent = SpaceSpend::new(DAILY_USD, 0);
        database.spaces().charge(space, spent).unwrap();
        let budgets = SpentBudgets::new(state, watch::Sender::new(0));

        assert!(budgets.put_off(space).unwrap());
        assert_eq!(budgets.waiting().unwrap(), []);

        let next = budgets.put_off.lock().unwrap()[&space];
        let last = next.yesterday().unwrap();
        budgets.put_off.lock().unwrap().insert(space, last);
        assert_eq!(budgets.waiting().unwrap().len(), 1);
    }
}
