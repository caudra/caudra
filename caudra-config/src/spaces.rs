//! The space an agent works in, as it stands now. Every session holds one
//! [`SpaceContext`] and hands it to everything it starts. Before it acts, a
//! caller asks for the [`current`](SpaceContext::current) view, which rereads
//! the tree once a revision passed, so a tightened limit, a withdrawn share or
//! a pause reaches work that is already running.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::iter;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock, Weak};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use url::Url;

use caudra_storage::auth::now_millis;
use caudra_storage::chains::day_of;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::{Budget, ItemSet, Limits, date_of};
use caudra_storage::spaces::{Access, GENERAL, ItemKind, SpaceSpend, SpaceTree, Spaces};
use caudra_storage::{StateClass, StateDir};

use crate::limits::{EffectiveLimits, Level, LevelOwner, LimitPart, ModelUse, Refusal};

/// How many refusals a context remembers.
const MOST_REFUSALS: usize = 32;

static TREES: LazyLock<Mutex<HashMap<PathBuf, Weak<LiveTree>>>> = LazyLock::new(Mutex::default);

/// Whether anyone knows what a request to a model costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Price {
    /// It costs nothing, as on the user's own hardware.
    Free,
    Known,
    Unknown,
}

/// A budget that is used up until its next period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpentBudget {
    pub space: SpaceId,
    /// Its whole path, as a space inside another may have the same name.
    pub name: String,
    pub budget: Budget,
    pub spent: SpaceSpend,
    /// The UTC date the next period starts on.
    pub next: Date,
}

impl SpentBudget {
    /// What a request that costs money is refused with meanwhile.
    pub fn refusal(&self) -> Refusal {
        Refusal::Spent {
            by: LevelOwner::Space {
                id: self.space,
                name: self.name.clone(),
            },
            budget: self.budget.clone(),
            next: self.next,
        }
    }
}

/// The tree with what is stored for one session.
struct Reading {
    tree: Arc<SpaceTree>,
    space: Option<SpaceId>,
    /// The limits of the persistent agent whose conversation the session is.
    agent: Option<Arc<Level>>,
}

/// The tree of one state directory, read again when its revision moved.
struct LiveTree {
    state: StateDir,
    /// Readers never wait for a writer here, so an agent may ask on its
    /// executor's thread.
    database: Mutex<SessionDatabase>,
    /// Where spending is written, which may wait for other writers.
    ledger: Mutex<SessionDatabase>,
    tree: RwLock<Arc<SpaceTree>>,
}

impl LiveTree {
    fn of(state: &StateDir) -> Result<Arc<Self>, Refusal> {
        let state = state.for_class(StateClass::Persistent);
        let path = state.path().to_path_buf();
        let mut trees = held(&TREES);
        if let Some(live) = trees.get(&path).and_then(Weak::upgrade) {
            return Ok(live);
        }
        let open = || SessionDatabase::open_state(&state).map_err(Refusal::unreadable);
        let database = open()?;
        let tree = database.spaces().tree().map_err(Refusal::unreadable)?;
        let live = Arc::new(Self {
            database: Mutex::new(database),
            ledger: Mutex::new(open()?),
            tree: RwLock::new(Arc::new(tree)),
            state,
        });
        trees.retain(|_, live| live.strong_count() > 0);
        trees.insert(path, Arc::downgrade(&live));
        Ok(live)
    }

    /// What holds now, or `None` while the tree is still at the revision a
    /// reader `known`s.
    fn read(
        &self,
        session: Option<SessionId>,
        known: Option<u64>,
    ) -> Result<Option<Reading>, Refusal> {
        let database = held(&self.database);
        let spaces = database.spaces();
        let revision = spaces.revision().map_err(Refusal::unreadable)?;
        if known == Some(revision) {
            return Ok(None);
        }
        let last = Arc::clone(&self.tree.read().unwrap_or_else(PoisonError::into_inner));
        let (tree, space, agent) = spaces
            .at_once(|spaces| {
                let tree = if last.revision() == spaces.revision()? {
                    last
                } else {
                    Arc::new(spaces.tree()?)
                };
                let space = session.map(|session| spaces.session_space(session));
                let agent = session.map(|session| spaces.agent_limits(session));
                Ok((
                    tree,
                    space.transpose()?.flatten(),
                    agent.transpose()?.flatten(),
                ))
            })
            .map_err(Refusal::unreadable)?;
        *self.tree.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&tree);
        let level = |(name, limits)| Level::new(LevelOwner::Agent(name), limits).map(Arc::new);
        Ok(Some(Reading {
            tree,
            space,
            agent: agent.map(level).transpose().map_err(Refusal::unreadable)?,
        }))
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What holds for an agent as of one revision of the tree.
#[derive(Debug, Clone)]
pub struct SpaceView {
    space: SpaceId,
    tree: Arc<SpaceTree>,
    limits: EffectiveLimits,
    paused_by: Option<LevelOwner>,
}

impl SpaceView {
    /// What `tree` lets every agent of `space` do.
    pub fn of(space: SpaceId, tree: Arc<SpaceTree>) -> Result<Self, Refusal> {
        Self::new(space, tree, None, &[], &[])
    }

    /// What holds in `space`, with the spaces the items in `through` belong to,
    /// with the level of the persistent `agent` that works there and with the
    /// `own` levels of a task.
    fn new(
        space: SpaceId,
        tree: Arc<SpaceTree>,
        agent: Option<Arc<Level>>,
        through: &[(ItemKind, String)],
        own: &[OwnLevel],
    ) -> Result<Self, Refusal> {
        let homes = through.iter().map(|(kind, item)| tree.home(*kind, item));
        let mut held = BTreeSet::new();
        let mut levels = Vec::new();
        let mut paused_by = None;
        for space in iter::once(space).chain(homes) {
            for level in tree.chain(space).ok_or(Refusal::Gone)? {
                if !held.insert(level.id) {
                    continue;
                }
                let owner = LevelOwner::Space {
                    id: level.id,
                    name: level.name.clone(),
                };
                if level.paused {
                    paused_by.get_or_insert_with(|| owner.clone());
                }
                let level = Level::new(owner, level.limits.clone()).map_err(Refusal::unreadable)?;
                levels.push(Arc::new(level));
            }
        }
        levels.extend(agent);
        levels.extend(own.iter().map(|own| Arc::clone(&own.level)));
        Ok(Self {
            space,
            limits: EffectiveLimits::new(levels),
            paused_by,
            tree,
        })
    }

    pub fn space(&self) -> SpaceId {
        self.space
    }

    pub fn tree(&self) -> &SpaceTree {
        &self.tree
    }

    pub fn limits(&self) -> &EffectiveLimits {
        &self.limits
    }

    fn agent(&self) -> Option<&Arc<Level>> {
        self.limits.levels().iter().find(|level| is_agents(level))
    }

    /// Whether the agent may know of `item` and use it.
    pub fn access(&self, kind: ItemKind, item: &str) -> Option<Access> {
        self.tree.access(self.space, kind, item)
    }

    pub fn sees(&self, kind: ItemKind, item: &str) -> bool {
        self.access(kind, item).is_some()
    }

    /// Refuses while the space, or one above it, is paused.
    pub fn check_running(&self) -> Result<(), Refusal> {
        match &self.paused_by {
            Some(by) => Err(Refusal::Paused { by: by.clone() }),
            None => Ok(()),
        }
    }

    /// Refuses `model`, which costs `price`, once a budget of the space or of
    /// one above it is spent.
    pub fn check_budgets(
        &self,
        spaces: &Spaces<'_>,
        model: &str,
        price: Price,
    ) -> Result<(), Refusal> {
        let today = day_of(now_millis());
        for (owner, budget) in self.limits.budgets() {
            if let LevelOwner::Space { id, .. } = owner {
                let period = budget.per.around(today);
                let next = date_of(period.end);
                let spent = spaces
                    .spend(&self.tree.within(*id), period)
                    .map_err(Refusal::unreadable)?;
                check_budget(owner, budget, spent, model, price, next)?;
            }
        }
        Ok(())
    }
}

fn is_agents(level: &Level) -> bool {
    matches!(level.owner(), LevelOwner::Agent(_))
}

/// Limits given to one agent alone, with what it and its children spent
/// under them.
#[derive(Clone)]
struct OwnLevel {
    level: Arc<Level>,
    /// Counted since the day beside it, when the current period of the budget
    /// began.
    spent: Arc<Mutex<(u64, SpaceSpend)>>,
}

impl OwnLevel {
    /// What was spent in the period that began on day `start`.
    fn spent(&self, start: u64) -> MutexGuard<'_, (u64, SpaceSpend)> {
        let mut spent = held(&self.spent);
        if spent.0 != start {
            *spent = (start, SpaceSpend::default());
        }
        spent
    }
}

/// The space an agent works in, as its call to another Caudra process says it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallerSpace {
    pub space: SpaceId,
    /// The lists of websites that hold for the agent and that the other process
    /// cannot read from the tree by `space`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub websites: Vec<(LevelOwner, ItemSet)>,
}

/// A caller that says nothing works in General.
impl Default for CallerSpace {
    fn default() -> Self {
        Self {
            space: GENERAL,
            websites: Vec::new(),
        }
    }
}

/// The space an agent works in, with the limits given to it alone.
#[derive(Clone)]
pub struct SpaceContext {
    /// `None` for a context nothing limits, see [`Self::detached`].
    live: Option<Arc<LiveTree>>,
    session: Option<SessionId>,
    /// What the agent acts through, see [`Self::through`].
    through: Vec<(ItemKind, String)>,
    own: Vec<OwnLevel>,
    view: Arc<RwLock<Arc<SpaceView>>>,
    /// The newest first, shared with every context made from this one.
    refusals: Arc<Mutex<VecDeque<Refusal>>>,
}

impl fmt::Debug for SpaceContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SpaceContext")
            .field("session", &self.session)
            .field("space", &self.held().space)
            .finish_non_exhaustive()
    }
}

/// Clones are equal, and nothing else is: two contexts of one space may still
/// be held to different limits.
impl PartialEq for SpaceContext {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.view, &other.view)
    }
}

impl Eq for SpaceContext {}

impl SpaceContext {
    /// Enters `space` for `session`. A session stored under another space
    /// works in that one.
    pub fn enter(
        state: &StateDir,
        session: Option<SessionId>,
        space: SpaceId,
    ) -> Result<Self, Refusal> {
        let live = LiveTree::of(state)?;
        let stored = live.read(session, None)?.ok_or(Refusal::Gone)?;
        let space = stored.space.unwrap_or(space);
        let view = SpaceView::new(space, stored.tree, stored.agent, &[], &[])?;
        Ok(Self::holding(Some(live), session, view))
    }

    /// Enters the space a call of `session` came from, with what `caller` says
    /// holds for its agent.
    pub fn enter_caller(
        state: &StateDir,
        session: Option<SessionId>,
        caller: CallerSpace,
    ) -> Result<Self, Refusal> {
        let context = Self::enter(state, session, caller.space)?;
        caller
            .websites
            .into_iter()
            .try_fold(context, |context, (owner, websites)| {
                let limits = Limits {
                    websites: Some(websites),
                    ..Limits::default()
                };
                context.with_level(owner, limits)
            })
    }

    /// What a call to another process says of this context.
    pub fn caller(&self) -> CallerSpace {
        let view = self.shown();
        let chain = view.tree.chain(view.space).unwrap_or_default();
        let in_chain = |owner: &LevelOwner| {
            matches!(owner, LevelOwner::Space { id, .. }
                if chain.iter().any(|space| space.id == *id))
        };
        let levels = view.limits.levels().iter();
        CallerSpace {
            space: view.space,
            websites: levels
                .filter(|level| !in_chain(level.owner()))
                .filter_map(|level| {
                    let websites = level.limits().websites.clone()?;
                    Some((level.owner().clone(), websites))
                })
                .collect(),
        }
    }

    /// Enters the space `item` belongs to.
    pub fn enter_home(state: &StateDir, kind: ItemKind, item: &str) -> Result<Self, Refusal> {
        let live = LiveTree::of(state)?;
        let tree = live.read(None, None)?.ok_or(Refusal::Gone)?.tree;
        let view = SpaceView::of(tree.home(kind, item), tree)?;
        Ok(Self::holding(Some(live), None, view))
    }

    /// A context in General that nothing limits, now or later, for calls the
    /// user makes by hand and for tests. An agent's work enters a space.
    pub fn detached() -> Self {
        let view = SpaceView {
            space: GENERAL,
            tree: Arc::default(),
            limits: EffectiveLimits::default(),
            paused_by: None,
        };
        Self::holding(None, None, view)
    }

    fn holding(live: Option<Arc<LiveTree>>, session: Option<SessionId>, view: SpaceView) -> Self {
        Self {
            live,
            session,
            through: Vec::new(),
            own: Vec::new(),
            view: Arc::new(RwLock::new(Arc::new(view))),
            refusals: Arc::default(),
        }
    }

    /// This context for a child that `name`s limits of its own, which only add
    /// to the ones that already hold.
    pub fn with_limits(&self, name: &str, limits: Limits) -> Result<Self, Refusal> {
        self.with_level(LevelOwner::Task(name.to_owned()), limits)
    }

    /// This context with the `limits` of `owner` as another process told them.
    pub fn with_level(&self, owner: LevelOwner, limits: Limits) -> Result<Self, Refusal> {
        if limits.is_empty() {
            return Ok(self.clone());
        }
        let level = Level::new(owner, limits).map_err(Refusal::unreadable)?;
        let mut own = self.own.clone();
        own.push(OwnLevel {
            level: Arc::new(level),
            spent: Arc::default(),
        });
        self.under(self.through.clone(), own)
    }

    /// This context for what `item` does on the agent's behalf: the limits of
    /// both their spaces hold, and the agent's space pays.
    pub fn through(&self, kind: ItemKind, item: &str) -> Result<Self, Refusal> {
        let mut through = self.through.clone();
        through.push((kind, item.to_owned()));
        let context = self.under(through, self.own.clone())?;
        context
            .held()
            .check_running()
            .map_err(|refusal| self.refuse(refusal))?;
        Ok(context)
    }

    fn under(&self, through: Vec<(ItemKind, String)>, own: Vec<OwnLevel>) -> Result<Self, Refusal> {
        let current = self.current()?;
        let tree = Arc::clone(&current.tree);
        let agent = current.agent().cloned();
        let view = SpaceView::new(current.space, tree, agent, &through, &own)?;
        Ok(Self {
            through,
            own,
            refusals: Arc::clone(&self.refusals),
            ..Self::holding(self.live.clone(), self.session, view)
        })
    }

    /// This context for what several agents of the space share. It stays in the
    /// space when the session moves to another, and the limits of a persistent
    /// agent do not hold there.
    pub fn without_session(&self) -> Self {
        let view = self.held();
        let levels = view
            .limits
            .levels()
            .iter()
            .filter(|level| !is_agents(level));
        let view = SpaceView {
            limits: EffectiveLimits::new(levels.cloned().collect()),
            ..(*view).clone()
        };
        Self {
            session: None,
            view: Arc::new(RwLock::new(Arc::new(view))),
            ..self.clone()
        }
    }

    /// Where the space is stored, `None` for a context nothing limits.
    pub fn state_dir(&self) -> Option<&StateDir> {
        self.live.as_deref().map(|live| &live.state)
    }

    /// What holds now. Fails rather than answer from an outdated view.
    pub fn current(&self) -> Result<Arc<SpaceView>, Refusal> {
        let last = self.held();
        let Some(live) = &self.live else {
            return Ok(last);
        };
        let Some(stored) = live.read(self.session, Some(last.tree.revision()))? else {
            return Ok(last);
        };
        let view = Arc::new(SpaceView::new(
            stored.space.unwrap_or(last.space),
            stored.tree,
            stored.agent,
            &self.through,
            &self.own,
        )?);
        let mut held = self.view.write().unwrap_or_else(PoisonError::into_inner);
        if held.tree.revision() < view.tree.revision() {
            *held = Arc::clone(&view);
        }
        Ok(view)
    }

    /// The view last read, for showing. Decisions use [`Self::current`].
    pub fn held(&self) -> Arc<SpaceView> {
        Arc::clone(&self.view.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// What holds now, or the view last read when that fails, for showing.
    pub fn shown(&self) -> Arc<SpaceView> {
        self.current().unwrap_or_else(|_| self.held())
    }

    /// The mode sessions of the space start in, when the space sets one.
    pub fn default_mode(&self) -> Option<PermissionMode> {
        let view = self.shown();
        view.tree.get(view.space)?.default_mode.clone()
    }

    /// Notes `refusal`, so [`Self::refusal_in`] finds it. The checks below note
    /// their own; whoever refuses by the limits of a view notes it here.
    pub fn refuse(&self, refusal: Refusal) -> Refusal {
        let mut refusals = held(&self.refusals);
        refusals.retain(|known| *known != refusal);
        refusals.push_front(refusal.clone());
        refusals.truncate(MOST_REFUSALS);
        refusal
    }

    /// The noted refusal `text` quotes. One sentence may be the start of
    /// another, so the longest wins, and among equals the newest.
    pub fn refusal_in(&self, text: &str) -> Option<Refusal> {
        held(&self.refusals)
            .iter()
            .rev()
            .map(|refusal| (refusal, refusal.to_string()))
            .filter(|(_, sentence)| text.contains(sentence))
            .max_by_key(|(_, sentence)| sentence.len())
            .map(|(refusal, _)| refusal.clone())
    }

    /// Refuses while the space, or one above it, is paused.
    pub fn check_running(&self) -> Result<(), Refusal> {
        self.running().map(drop)
    }

    fn running(&self) -> Result<Arc<SpaceView>, Refusal> {
        self.current()
            .and_then(|view| view.check_running().map(|()| view))
            .map_err(|refusal| self.refuse(refusal))
    }

    /// Whether the agent may use `item` now: its space runs, and every level
    /// allows the item.
    pub fn check(&self, part: LimitPart, item: &str) -> Result<(), Refusal> {
        self.running()?
            .limits
            .check(part, item)
            .map_err(|blocked| self.refuse(blocked.into()))
    }

    /// Whether every level allows `item`, paused or not. A run asks this as it
    /// starts and leaves a pause to its first request, when it is on record.
    pub fn check_listed(&self, part: LimitPart, item: &str) -> Result<(), Refusal> {
        self.current()
            .and_then(|view| Ok(view.limits.check(part, item)?))
            .map_err(|refusal| self.refuse(refusal))
    }

    /// Whether the agent may reach the website of `url` now.
    pub fn check_url(&self, url: &Url) -> Result<(), Refusal> {
        self.running()?
            .limits
            .check_url(url)
            .map_err(|blocked| self.refuse(blocked.into()))
    }

    /// Whether the agent may send `model` a request now, as a model of `kind`
    /// that costs `price`: its space runs, every level allows the model, and
    /// no budget is spent. Several requests may pass at once and overshoot a
    /// budget together.
    pub fn check_request(
        &self,
        kind: ModelUse,
        model: &str,
        price: Price,
    ) -> Result<Arc<SpaceView>, Refusal> {
        self.may_send(kind, model, price)
            .map_err(|refusal| self.refuse(refusal))
    }

    fn may_send(
        &self,
        kind: ModelUse,
        model: &str,
        price: Price,
    ) -> Result<Arc<SpaceView>, Refusal> {
        let view = self.current()?;
        view.check_running()?;
        view.limits.check(LimitPart::Model(kind), model)?;
        let today = day_of(now_millis());
        for own in &self.own {
            if let Some(budget) = &own.level.limits().budget {
                let period = budget.per.around(today);
                let (_, spent) = *own.spent(period.start);
                let next = date_of(period.end);
                check_budget(own.level.owner(), budget, spent, model, price, next)?;
            }
        }
        if let Some(live) = &self.live {
            view.check_budgets(&held(&live.database).spaces(), model, price)?;
        }
        Ok(view)
    }

    /// The budgets of the whole tree that spending used up, whichever space
    /// this context is in. Only spaces with a budget are summed.
    pub fn spent_budgets(&self) -> Result<Vec<SpentBudget>, Refusal> {
        let view = self.current()?;
        let Some(live) = &self.live else {
            return Ok(Vec::new());
        };
        let today = day_of(now_millis());
        let mut spent_budgets = Vec::new();
        for space in view.tree.spaces() {
            let Some(budget) = &space.limits.budget else {
                continue;
            };
            let period = budget.per.around(today);
            let next = date_of(period.end);
            let within = view.tree.within(space.id);
            // Held for one sum at a time, because every agent's check waits
            // for this connection.
            let spent = held(&live.database)
                .spaces()
                .spend(&within, period)
                .map_err(Refusal::unreadable)?;
            if is_used_up(budget, spent) {
                spent_budgets.push(SpentBudget {
                    space: space.id,
                    name: view.tree.path(space.id),
                    budget: budget.clone(),
                    spent,
                    next,
                });
            }
        }
        Ok(spent_budgets)
    }

    /// Charges what a request spent to the space and to every agent on the
    /// way to this one that has limits of its own. Blocks on storage.
    pub fn charge(&self, spend: SpaceSpend) -> Result<(), Refusal> {
        if spend == SpaceSpend::default() {
            return Ok(());
        }
        let today = day_of(now_millis());
        for own in &self.own {
            if let Some(budget) = &own.level.limits().budget {
                let mut spent = own.spent(budget.per.around(today).start);
                spent.1.micros = spent.1.micros.saturating_add(spend.micros);
                spent.1.tokens = spent.1.tokens.saturating_add(spend.tokens);
            }
        }
        let Some(live) = &self.live else {
            return Ok(());
        };
        let space = self
            .current()
            .map_or_else(|_| self.held().space, |view| view.space);
        held(&live.ledger)
            .spaces()
            .charge(space, spend)
            .map_err(Refusal::unreadable)
    }
}

fn check_budget(
    by: &LevelOwner,
    budget: &Budget,
    spent: SpaceSpend,
    model: &str,
    price: Price,
    next: Date,
) -> Result<(), Refusal> {
    if price == Price::Unknown && budget.usd.is_some() {
        return Err(Refusal::Unpriced {
            by: by.clone(),
            model: model.to_owned(),
        });
    }
    if is_spent(budget, spent, price) {
        return Err(Refusal::Spent {
            by: by.clone(),
            budget: budget.clone(),
            next,
        });
    }
    Ok(())
}

/// Whether `spent` leaves nothing of `budget` for a request that costs `price`.
fn is_spent(budget: &Budget, spent: SpaceSpend, price: Price) -> bool {
    let reached = |spent, most: Option<u64>| most.is_some_and(|most| spent >= most);
    (price != Price::Free && reached(spent.micros, budget.micros()))
        || reached(spent.tokens, budget.tokens)
}

/// Whether spending used up `budget`. One of 0 allows no spending, so nothing
/// uses it up.
fn is_used_up(budget: &Budget, spent: SpaceSpend) -> bool {
    let used_up = |spent, most: Option<u64>| most.is_some_and(|most| most > 0 && spent >= most);
    used_up(spent.micros, budget.micros()) || used_up(spent.tokens, budget.tokens)
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::{AgentId, MessageId};
    use caudra_storage::mail_journal::{MailJournal, WokenAgent};
    use caudra_storage::sessions::{Session, TitleSource};
    use caudra_storage::spaces::limits::BudgetPeriod;
    use caudra_storage::spaces::{ALL_SPACES, DaySpend, NewSpace, Space};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::ModelPolicy;

    const ACTOR: &str = "test";
    const SHELL: &str = "shell";
    const NO_SHELL: &str = r#"{"tools":{"except":["shell"]}}"#;
    const ONE_DOLLAR: &str = r#"{"budget":{"usd":1.0,"per":"day"}}"#;
    const TEN_TOKENS: &str = r#"{"budget":{"tokens":10,"per":"day"}}"#;
    const TEN_TOKENS_A_MONTH: &str = r#"{"budget":{"tokens":10,"per":"month"}}"#;
    const NO_DOLLARS: &str = r#"{"budget":{"usd":0.0,"per":"day"}}"#;
    const NO_TOKENS: &str = r#"{"budget":{"tokens":0,"per":"day"}}"#;
    const HALF_DOLLAR: SpaceSpend = SpaceSpend {
        micros: 500_000,
        tokens: 10,
    };
    const MODEL: &str = "lab/large";
    const APP: &str = "ship";
    const MACHINE: &str = "node_machine";

    #[derive(Clone, Serialize, Deserialize)]
    struct Text;

    impl TitleSource for Text {
        fn first_user_text(&self) -> Option<&str> {
            None
        }

        fn turn(&self) -> Option<MessageId> {
            None
        }
    }

    fn state() -> (TempDir, StateDir) {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        (directory, state)
    }

    fn limits(text: &str) -> Limits {
        serde_json::from_str(text).unwrap()
    }

    fn create(state: &StateDir, name: &str, parent: SpaceId) -> SpaceId {
        let space = NewSpace {
            name: name.into(),
            parent,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(state).unwrap();
        database.spaces().create(space, ACTOR).unwrap().id
    }

    fn edit(state: &StateDir, id: SpaceId, edit: impl FnOnce(&mut Space)) {
        let database = SessionDatabase::open_state(state).unwrap();
        database.spaces().changed(id, edit);
    }

    fn ask(context: &SpaceContext, price: Price) -> Result<(), Refusal> {
        context
            .check_request(ModelUse::Chat, MODEL, price)
            .map(|_| ())
    }

    fn may_shell(context: &SpaceContext) -> bool {
        context
            .current()
            .unwrap()
            .limits()
            .allows(LimitPart::Tool, SHELL)
    }

    #[test]
    fn tightening_an_outer_space_reaches_running_children() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        let session = SpaceContext::enter(&state, None, inner).unwrap();
        let child = session
            .with_limits("scout", limits(r#"{"effort":"low"}"#))
            .unwrap();
        assert!(may_shell(&session) && may_shell(&child));

        edit(&state, outer, |space| space.limits = limits(NO_SHELL));

        assert!(!may_shell(&session) && !may_shell(&child));
        assert_eq!(child.current().unwrap().limits().max_effort(), Some("low"));
    }

    #[test]
    fn a_child_only_adds_limits() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        edit(&state, space, |space| space.limits = limits(NO_SHELL));
        let session = SpaceContext::enter(&state, None, space).unwrap();
        let child = session
            .with_limits("scout", limits(r#"{"tools":{"only":["shell","read"]}}"#))
            .unwrap();
        assert!(!may_shell(&child));
        assert!(
            !child
                .current()
                .unwrap()
                .limits()
                .allows(LimitPart::Tool, "write")
        );
        assert!(
            session
                .current()
                .unwrap()
                .limits()
                .allows(LimitPart::Tool, "write")
        );
    }

    #[test]
    fn the_limits_of_an_agent_hold_wherever_its_conversation_runs() {
        let (_directory, state) = state();
        let (agent, session) = (AgentId::generate(), SessionId::generate());
        let wake = |generation, text| {
            let woken = WokenAgent {
                id: &agent,
                generation,
                name: "release",
                space: GENERAL,
                limits: &limits(text),
            };
            MailJournal::open(&state)
                .unwrap()
                .bind_session(&woken, &session, 0)
                .unwrap();
        };
        let enter = |session| SpaceContext::enter(&state, Some(session), GENERAL).unwrap();
        let child = |of: &SpaceContext| {
            let own = limits(r#"{"effort":"low"}"#);
            of.with_limits("scout", own).unwrap()
        };
        let running = enter(session);
        let task = child(&running);
        assert!(may_shell(&running) && may_shell(&task));

        wake(1, NO_SHELL);

        for held in [&running, &task, &child(&running), &enter(session)] {
            assert!(!may_shell(held));
        }
        for free in [running.without_session(), enter(SessionId::generate())] {
            assert!(may_shell(&free));
        }

        wake(2, "{}");

        assert!(may_shell(&running) && may_shell(&task));
    }

    #[test]
    fn withdrawing_a_share_hides_the_thing_from_running_work() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        spaces.set_home(ItemKind::App, APP, outer, ACTOR).unwrap();
        spaces
            .share(ItemKind::App, APP, inner, Some(Access::Use), ACTOR)
            .unwrap();
        let session = SpaceContext::enter(&state, None, inner).unwrap();
        assert!(session.current().unwrap().sees(ItemKind::App, APP));

        spaces
            .share(ItemKind::App, APP, inner, None, ACTOR)
            .unwrap();

        assert!(!session.current().unwrap().sees(ItemKind::App, APP));
    }

    /// A space that holds the app, one the app is lent to, and a session there.
    fn lent_app(state: &StateDir) -> (SpaceId, SpaceId, SpaceContext) {
        let [home, caller] = ["Caudra", "Client"].map(|name| create(state, name, ALL_SPACES));
        let database = SessionDatabase::open_state(state).unwrap();
        let spaces = database.spaces();
        spaces.set_home(ItemKind::App, APP, home, ACTOR).unwrap();
        spaces
            .share(ItemKind::App, APP, caller, Some(Access::Use), ACTOR)
            .unwrap();
        let session = SpaceContext::enter(state, None, caller).unwrap();
        (home, caller, session)
    }

    #[test]
    fn through_applies_both_spaces_limits() {
        let (_directory, state) = state();
        let (home, caller, session) = lent_app(&state);
        let app = session.through(ItemKind::App, APP).unwrap();
        assert!(may_shell(&app));
        edit(&state, home, |space| space.limits = limits(NO_SHELL));
        assert!(may_shell(&session) && !may_shell(&app));
        assert_eq!(app.current().unwrap().space(), caller);

        edit(&state, caller, |space| {
            space.limits = limits(r#"{"tools":{"except":["write"]}}"#);
        });
        let blocked = app.current().unwrap();
        assert!(!blocked.limits().allows(LimitPart::Tool, "write"));
        assert!(!blocked.limits().allows(LimitPart::Tool, SHELL));
    }

    /// The other process reads the lists of the caller's space and the ones above
    /// it from the tree, so a call carries only the rest.
    #[test]
    fn a_call_carries_the_lists_of_websites_the_tree_does_not_hold() {
        let (_directory, state) = state();
        let (home, caller, session) = lent_app(&state);
        for (space, blocked) in [(home, "home.test"), (caller, "caller.test")] {
            let list = format!(r#"{{"websites":{{"except":["{blocked}"]}}}}"#);
            edit(&state, space, |space| space.limits = limits(&list));
        }
        let agent = session
            .through(ItemKind::App, APP)
            .unwrap()
            .with_limits("scout", limits(r#"{"websites":{"except":["task.test"]}}"#))
            .unwrap();

        let sent = serde_json::to_string(&agent.caller()).unwrap();
        let received: CallerSpace = serde_json::from_str(&sent).unwrap();
        assert_eq!((received.space, received.websites.len()), (caller, 2));
        let entered = SpaceContext::enter_caller(&state, None, received).unwrap();

        let view = entered.current().unwrap();
        let allows = |host| view.limits().allows(LimitPart::Website, host);
        assert_eq!(
            ["home.test", "caller.test", "task.test", "other.test"].map(allows),
            [false, false, false, true]
        );
    }

    #[test]
    fn through_checks_the_homes_budget_but_charges_the_caller() {
        let (_directory, state) = state();
        let (home, caller, session) = lent_app(&state);
        edit(&state, home, |space| space.limits = limits(TEN_TOKENS));
        let app = session.through(ItemKind::App, APP).unwrap();

        app.charge(HALF_DOLLAR).unwrap();
        ask(&app, Price::Known).unwrap();
        let spent = |space: SpaceId| {
            SessionDatabase::open_state(&state)
                .unwrap()
                .spaces()
                .spend(&[space].into(), 0..u32::MAX.into())
                .unwrap()
        };
        assert_eq!(spent(caller), HALF_DOLLAR);
        assert_eq!(spent(home), SpaceSpend::default());

        SpaceContext::enter(&state, None, home)
            .unwrap()
            .charge(HALF_DOLLAR)
            .unwrap();
        assert!(matches!(
            ask(&app, Price::Known),
            Err(Refusal::Spent { by: LevelOwner::Space { id, .. }, .. }) if id == home
        ));
        ask(&session, Price::Known).unwrap();
    }

    /// A machine whose clock is ahead reports days that have not begun here.
    #[test]
    fn a_later_day_leaves_todays_budget() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        edit(&state, space, |space| space.limits = limits(TEN_TOKENS));
        let session = SpaceContext::enter(&state, None, space).unwrap();
        let later = DaySpend {
            space,
            day: day_of(now_millis()) + 2,
            micros: 0,
            tokens: 10,
        };
        SessionDatabase::open_state(&state)
            .unwrap()
            .spaces()
            .take_spend(MACHINE, &[later])
            .unwrap();
        ask(&session, Price::Known).unwrap();
    }

    #[test]
    fn through_refuses_a_paused_home() {
        let (_directory, state) = state();
        let (home, _, session) = lent_app(&state);
        let app = session.through(ItemKind::App, APP).unwrap();
        app.check_running().unwrap();
        edit(&state, home, |space| space.paused = true);
        for refused in [
            app.check_running(),
            session.through(ItemKind::App, APP).map(drop),
        ] {
            assert!(matches!(refused, Err(Refusal::Paused { .. })));
        }
        session.check_running().unwrap();
    }

    #[test]
    fn every_check_notes_what_it_refuses() {
        let (_directory, state) = state();
        let (home, caller, session) = lent_app(&state);
        let app = session.through(ItemKind::App, APP).unwrap();
        edit(&state, home, |space| space.paused = true);
        edit(&state, caller, |space| {
            space.limits = limits(
                r#"{"tools":{"except":["shell"]},"websites":{"except":["example.com"]},"models":{"chat":{"except":["lab/*"]}}}"#,
            );
        });
        let website = Url::parse("https://example.com/").unwrap();
        let checks: [&dyn Fn() -> Result<(), Refusal>; 5] = [
            &|| app.check_running(),
            &|| session.through(ItemKind::App, APP).map(drop),
            &|| session.check(LimitPart::Tool, SHELL),
            &|| session.check_url(&website),
            &|| ask(&session, Price::Known),
        ];
        for check in checks {
            let refusal = check().unwrap_err();
            assert_eq!(held(&session.refusals).pop_front(), Some(refusal));
        }
        assert!(held(&session.refusals).is_empty());
    }

    #[test]
    fn a_context_finds_the_refusal_a_text_is_about() {
        let (_directory, state) = state();
        let outer = create(&state, "Release", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        edit(&state, outer, |space| {
            space.limits = limits(r#"{"tools":{"only":["read"]}}"#);
        });
        let session = SpaceContext::enter(&state, None, inner).unwrap();
        let child = session
            .with_limits("scout", limits(r#"{"skills":{"except":["deploy"]}}"#))
            .unwrap();
        let refused = |context: &SpaceContext, part, item| context.check(part, item).unwrap_err();
        let refusals = [
            refused(&session, LimitPart::Tool, "browser:open"),
            refused(&session, LimitPart::Tool, "browser"),
            refused(&child, LimitPart::Skill, "deploy"),
        ];
        for refusal in &refusals {
            let text = format!("Error: {refusal}\nNothing ran.");
            for context in [&session, &child, &session.without_session()] {
                assert_eq!(context.refusal_in(&text).as_ref(), Some(refusal));
            }
        }
        assert_eq!(session.refusal_in("Error: no such file"), None);

        let by_outer = refused(&session, LimitPart::Tool, SHELL);
        edit(&state, outer, |space| space.limits = Limits::default());
        edit(&state, inner, |space| space.limits = limits(NO_SHELL));
        let by_inner = refused(&session, LimitPart::Tool, SHELL);
        let sentence = by_inner.to_string();
        assert_eq!(by_outer.to_string(), sentence);
        assert_eq!(session.refusal_in(&sentence), Some(by_inner));

        for number in 1..MOST_REFUSALS {
            session.refuse(Refusal::unreadable(number));
            session.refuse(Refusal::unreadable(number));
        }
        assert!(session.refusal_in(&sentence).is_some());
        session.refuse(Refusal::unreadable(MOST_REFUSALS));
        assert_eq!(session.refusal_in(&sentence), None);
    }

    #[test]
    fn pausing_a_space_pauses_everything_inside_it() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        let inside = SpaceContext::enter(&state, None, inner).unwrap();
        let beside = SpaceContext::enter(&state, None, GENERAL).unwrap();

        edit(&state, outer, |space| space.paused = true);

        assert!(matches!(
            inside.check(LimitPart::Tool, SHELL),
            Err(Refusal::Paused { by: LevelOwner::Space { name, .. } }) if name == "Caudra"
        ));
        beside.check(LimitPart::Tool, SHELL).unwrap();
    }

    #[test]
    fn a_session_whose_space_is_gone_stops() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        let session = SpaceContext::enter(&state, None, space).unwrap();
        SessionDatabase::open_state(&state)
            .unwrap()
            .spaces()
            .delete(space, GENERAL, ACTOR)
            .unwrap();
        assert!(matches!(session.current(), Err(Refusal::Gone)));
    }

    #[test_case(Price::Known, true; "priced")]
    #[test_case(Price::Free, false; "free")]
    fn a_spent_budget_stops_what_costs_money(price: Price, stopped: bool) {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        edit(&state, outer, |space| space.limits = limits(ONE_DOLLAR));
        let inside = SpaceContext::enter(&state, None, inner).unwrap();
        let beside = SpaceContext::enter(&state, None, GENERAL).unwrap();
        inside.charge(HALF_DOLLAR).unwrap();
        ask(&inside, price).unwrap();
        inside.charge(HALF_DOLLAR).unwrap();

        let refused = ask(&inside, price);
        assert_eq!(matches!(refused, Err(Refusal::Spent { .. })), stopped);
        ask(&beside, Price::Known).unwrap();

        edit(&state, outer, |space| space.limits = Limits::default());
        ask(&inside, price).unwrap();
    }

    #[test]
    fn every_spent_budget_is_listed_with_its_period() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        let beside = create(&state, "Client", ALL_SPACES);
        for (space, budget) in [
            (ALL_SPACES, TEN_TOKENS_A_MONTH),
            (outer, ONE_DOLLAR),
            (beside, TEN_TOKENS),
        ] {
            edit(&state, space, |space| space.limits = limits(budget));
        }
        let inside = SpaceContext::enter(&state, None, inner).unwrap();
        let elsewhere = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let next = |per: BudgetPeriod| date_of(per.around(day_of(now_millis())).end);
        let listed = || {
            let spent = elsewhere.spent_budgets().unwrap();
            spent
                .iter()
                .map(|found| (found.space, found.spent, found.next))
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(), []);

        inside.charge(HALF_DOLLAR).unwrap();
        assert_eq!(
            listed(),
            [(ALL_SPACES, HALF_DOLLAR, next(BudgetPeriod::Month))]
        );
        assert_eq!(
            ask(&inside, Price::Known),
            Err(elsewhere.spent_budgets().unwrap()[0].refusal())
        );

        inside.charge(HALF_DOLLAR).unwrap();
        let both = SpaceSpend {
            micros: 2 * HALF_DOLLAR.micros,
            tokens: 2 * HALF_DOLLAR.tokens,
        };
        assert_eq!(
            listed(),
            [
                (ALL_SPACES, both, next(BudgetPeriod::Month)),
                (outer, both, next(BudgetPeriod::Day)),
            ]
        );
    }

    #[test]
    fn a_spent_budget_names_its_space_by_the_whole_path() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        edit(&state, inner, |space| space.limits = limits(ONE_DOLLAR));
        let inside = SpaceContext::enter(&state, None, inner).unwrap();
        for _ in 0..2 {
            inside.charge(HALF_DOLLAR).unwrap();
        }

        assert_eq!(inside.spent_budgets().unwrap()[0].name, "Caudra/Release");
    }

    #[test_case(NO_DOLLARS; "dollars")]
    #[test_case(NO_TOKENS; "tokens")]
    fn a_budget_of_0_holds_every_request_and_is_never_used_up(budget: &str) {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        edit(&state, space, |space| space.limits = limits(budget));
        let inside = SpaceContext::enter(&state, None, space).unwrap();
        inside.charge(HALF_DOLLAR).unwrap();

        assert!(matches!(
            ask(&inside, Price::Known),
            Err(Refusal::Spent { .. })
        ));
        assert_eq!(inside.spent_budgets(), Ok(Vec::new()));
    }

    #[test]
    fn a_blocked_model_is_refused_by_name() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        let session = SpaceContext::enter(&state, None, space).unwrap();
        ask(&session, Price::Known).unwrap();
        edit(&state, space, |space| {
            space.limits = limits(r#"{"models":{"chat":{"except":["lab/*"]}}}"#);
        });
        assert!(matches!(
            ask(&session, Price::Known),
            Err(Refusal::Blocked(blocked)) if blocked.item == MODEL
        ));
    }

    #[test]
    fn a_model_policy_offers_only_what_the_space_allows() {
        let (_directory, state) = state();
        edit(&state, GENERAL, |space| {
            space.limits = limits(r#"{"models":{"chat":{"only":["lab/*"]}}}"#);
        });
        let session = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let policy = ModelPolicy::new(&[], &[MODEL.to_owned()]).unwrap();
        assert!(policy.allows("other/small"));
        let within = policy.within(&session);
        assert!(within.is_restrictive());
        assert!(within.allows("lab/small"));
        assert!(!within.allows("other/small") && !within.allows(MODEL));
        assert!(held(&session.refusals).is_empty());
        let refused = within.check("other/small").unwrap_err().to_string();
        assert!(session.refusal_in(&refused).is_some());
    }

    #[test]
    fn a_model_policy_tells_a_block_of_the_space_from_one_of_the_settings() {
        let (_directory, state) = state();
        edit(&state, GENERAL, |space| {
            let listed = r#"{"models":{"chat":{"only":["lab/*","lab/small","other/small"]}}}"#;
            space.limits = limits(listed);
        });
        let session = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let policy = ModelPolicy::new(&[], &["other/*".to_owned()]).unwrap();
        assert!(!policy.space_blocks("third/small") && policy.named_models().is_empty());
        let within = policy.within(&session);
        assert!(within.space_blocks("third/small"));
        assert!(!within.space_blocks("lab/small") && !within.space_blocks("other/small"));
        assert_eq!(within.named_models(), ["lab/small"]);
        assert!(held(&session.refusals).is_empty());
    }

    #[test]
    fn a_dollar_budget_refuses_a_model_nobody_can_price() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        edit(&state, space, |space| space.limits = limits(ONE_DOLLAR));
        let session = SpaceContext::enter(&state, None, space).unwrap();
        assert!(matches!(
            ask(&session, Price::Unknown),
            Err(Refusal::Unpriced { model, .. }) if model == MODEL
        ));
        edit(&state, space, |space| space.limits = limits(TEN_TOKENS));
        ask(&session, Price::Unknown).unwrap();
        session.charge(HALF_DOLLAR).unwrap();
        assert!(matches!(
            ask(&session, Price::Unknown),
            Err(Refusal::Spent { .. })
        ));
    }

    #[test]
    fn a_childs_own_budget_counts_what_its_children_spend_and_nothing_else() {
        let (_directory, state) = state();
        let session = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let child = session.with_limits("scout", limits(TEN_TOKENS)).unwrap();
        let grandchild = child
            .with_limits("reader", limits(r#"{"effort":"low"}"#))
            .unwrap();
        session.charge(HALF_DOLLAR).unwrap();
        ask(&child, Price::Known).unwrap();
        grandchild.charge(HALF_DOLLAR).unwrap();
        assert!(ask(&child, Price::Known).is_err());
        ask(&session, Price::Known).unwrap();
    }

    #[test]
    fn a_childs_own_budget_starts_over_with_its_period() {
        let level = OwnLevel {
            level: Arc::new(
                Level::new(LevelOwner::Task("scout".into()), limits(TEN_TOKENS)).unwrap(),
            ),
            spent: Arc::default(),
        };
        level.spent(1).1 = HALF_DOLLAR;
        assert_eq!(level.spent(1).1, HALF_DOLLAR);
        assert_eq!(level.spent(2).1, SpaceSpend::default());
    }

    #[test]
    fn a_moved_session_follows_its_space_while_it_runs() {
        let (_directory, state) = state();
        let from = create(&state, "Caudra", ALL_SPACES);
        let to = create(&state, "Client", ALL_SPACES);
        let mut session = Session::<Text, Value, Value>::new("test/model", "/project");
        session.set_space(Some(from));
        let mut database = SessionDatabase::open_state(&state).unwrap();
        database.save(&session, None).unwrap();
        let context = SpaceContext::enter(&state, Some(session.id), GENERAL).unwrap();
        assert_eq!(context.current().unwrap().space(), from);
        database
            .spaces()
            .move_sessions(&[session.id], to, ACTOR)
            .unwrap();
        assert_eq!(context.current().unwrap().space(), to);
    }
}
