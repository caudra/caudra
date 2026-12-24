//! The space an agent works in, as it stands now. Every session holds one
//! [`SpaceContext`] and hands it to everything it starts. Before it acts, a
//! caller asks for the [`current`](SpaceContext::current) view, which rereads
//! the tree once a revision passed, so a tightened limit, a withdrawn share or
//! a pause reaches work that is already running.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock, Weak};

use jiff::civil::Date;

use caudra_storage::auth::now_millis;
use caudra_storage::chains::day_of;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::limits::{Budget, Limits, date_of};
use caudra_storage::spaces::{Access, GENERAL, ItemKind, SpaceSpend, SpaceTree};
use caudra_storage::{StateClass, StateDir};

use crate::limits::{EffectiveLimits, Level, LevelOwner, LimitPart, Refusal};

static TREES: LazyLock<Mutex<HashMap<PathBuf, Weak<LiveTree>>>> = LazyLock::new(Mutex::default);

/// What a request to a model will cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Price<'a> {
    /// Nothing, as a model on the user's own hardware.
    Free,
    Known,
    /// Nobody knows for the model this spec names.
    Unknown(&'a str),
}

/// The tree, and the space a session is stored under.
type Reading = (Arc<SpaceTree>, Option<SpaceId>);

/// The tree of one state directory, read again when its revision moved.
struct LiveTree {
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
        let tree = if last.revision() == revision {
            last
        } else {
            let tree = Arc::new(spaces.tree().map_err(Refusal::unreadable)?);
            *self.tree.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&tree);
            tree
        };
        let stored = session
            .map(|session| spaces.session_space(session))
            .transpose()
            .map_err(Refusal::unreadable)?
            .flatten();
        Ok(Some((tree, stored)))
    }

    fn spent(&self, spaces: &BTreeSet<SpaceId>, from_day: u64) -> Result<SpaceSpend, Refusal> {
        held(&self.database)
            .spaces()
            .spend(spaces, from_day)
            .map_err(Refusal::unreadable)
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What holds for an agent as of one revision of the tree.
#[derive(Debug)]
pub struct SpaceView {
    space: SpaceId,
    tree: Arc<SpaceTree>,
    limits: EffectiveLimits,
    paused_by: Option<LevelOwner>,
}

impl SpaceView {
    fn new(space: SpaceId, tree: Arc<SpaceTree>, own: &[OwnLevel]) -> Result<Self, Refusal> {
        let chain = tree.chain(space).ok_or(Refusal::Gone)?;
        let mut levels = Vec::with_capacity(chain.len() + own.len());
        let mut paused_by = None;
        for level in chain {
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
}

/// Limits given to one agent alone, with what it and its children spent
/// under them.
#[derive(Clone)]
struct OwnLevel {
    level: Arc<Level>,
    spent: Arc<Mutex<SpaceSpend>>,
}

/// The space an agent works in, with the limits given to it alone.
#[derive(Clone)]
pub struct SpaceContext {
    /// `None` for a context nothing limits, see [`Self::detached`].
    live: Option<Arc<LiveTree>>,
    session: Option<SessionId>,
    own: Vec<OwnLevel>,
    view: Arc<RwLock<Arc<SpaceView>>>,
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
        let (tree, stored) = live.read(session, None)?.ok_or(Refusal::Gone)?;
        let view = SpaceView::new(stored.unwrap_or(space), tree, &[])?;
        Ok(Self::holding(Some(live), session, Vec::new(), view))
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
        Self::holding(None, None, Vec::new(), view)
    }

    fn holding(
        live: Option<Arc<LiveTree>>,
        session: Option<SessionId>,
        own: Vec<OwnLevel>,
        view: SpaceView,
    ) -> Self {
        Self {
            live,
            session,
            own,
            view: Arc::new(RwLock::new(Arc::new(view))),
        }
    }

    /// This context for a child that `name`s limits of its own, which only add
    /// to the ones that already hold.
    pub fn with_limits(&self, name: &str, limits: Limits) -> Result<Self, Refusal> {
        if limits.is_empty() {
            return Ok(self.clone());
        }
        let level =
            Level::new(LevelOwner::Task(name.to_owned()), limits).map_err(Refusal::unreadable)?;
        let mut own = self.own.clone();
        own.push(OwnLevel {
            level: Arc::new(level),
            spent: Arc::default(),
        });
        let current = self.current()?;
        let view = SpaceView::new(current.space, Arc::clone(&current.tree), &own)?;
        Ok(Self::holding(self.live.clone(), self.session, own, view))
    }

    /// What holds now. Fails rather than answer from an outdated view.
    pub fn current(&self) -> Result<Arc<SpaceView>, Refusal> {
        let last = self.held();
        let Some(live) = &self.live else {
            return Ok(last);
        };
        let Some((tree, stored)) = live.read(self.session, Some(last.tree.revision()))? else {
            return Ok(last);
        };
        let view = SpaceView::new(stored.unwrap_or(last.space), tree, &self.own)?;
        let view = Arc::new(view);
        *self.view.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&view);
        Ok(view)
    }

    /// The view last read, for showing. Decisions use [`Self::current`].
    pub fn held(&self) -> Arc<SpaceView> {
        Arc::clone(&self.view.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether the agent may use `item` now.
    pub fn check(&self, part: LimitPart, item: &str) -> Result<(), Refusal> {
        Ok(self.current()?.limits.check(part, item)?)
    }

    /// Whether the agent may send a request that costs `price` now: neither
    /// is its space paused nor any budget above it spent. Several requests
    /// may pass at once and overshoot a budget together.
    pub fn check_spending(&self, price: Price<'_>) -> Result<(), Refusal> {
        let view = self.current()?;
        view.check_running()?;
        for OwnLevel { level, spent } in &self.own {
            if let Some(budget) = &level.limits().budget {
                check_budget(level.owner(), budget, *held(spent), price, None)?;
            }
        }
        let Some(live) = &self.live else {
            return Ok(());
        };
        let today = day_of(now_millis());
        for (owner, budget) in view.limits.budgets() {
            if let LevelOwner::Space { id, .. } = owner {
                let period = budget.per.around(today);
                let spent = live.spent(&view.tree.within(*id), period.start)?;
                check_budget(owner, budget, spent, price, Some(date_of(period.end)))?;
            }
        }
        Ok(())
    }

    /// Charges what a request spent to the space and to every agent on the
    /// way to this one that has limits of its own. Blocks on storage.
    pub fn charge(&self, spend: SpaceSpend) -> Result<(), Refusal> {
        if spend == SpaceSpend::default() {
            return Ok(());
        }
        for OwnLevel { spent, .. } in &self.own {
            let mut spent = held(spent);
            spent.micros = spent.micros.saturating_add(spend.micros);
            spent.tokens = spent.tokens.saturating_add(spend.tokens);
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
    price: Price<'_>,
    next: Option<Date>,
) -> Result<(), Refusal> {
    let dollars_spent = match (budget.micros(), price) {
        (None, _) | (_, Price::Free) => false,
        (Some(_), Price::Unknown(model)) => {
            return Err(Refusal::Unpriced {
                by: by.clone(),
                model: model.to_owned(),
            });
        }
        (Some(most), Price::Known) => spent.micros >= most,
    };
    if dollars_spent || budget.tokens.is_some_and(|most| spent.tokens >= most) {
        return Err(Refusal::Spent {
            by: by.clone(),
            budget: budget.clone(),
            next,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::MessageId;
    use caudra_storage::sessions::{Session, TitleSource};
    use caudra_storage::spaces::{ALL_SPACES, NewSpace, Space};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;

    const ACTOR: &str = "test";
    const SHELL: &str = "shell";
    const NO_SHELL: &str = r#"{"tools":{"except":["shell"]}}"#;
    const ONE_DOLLAR: &str = r#"{"budget":{"usd":1.0,"per":"day"}}"#;
    const TEN_TOKENS: &str = r#"{"budget":{"tokens":10,"per":"day"}}"#;
    const HALF_DOLLAR: SpaceSpend = SpaceSpend {
        micros: 500_000,
        tokens: 10,
    };
    const UNPRICED: &str = "lab/unlisted";
    const TOPIC: &str = "ship";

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
        SessionDatabase::open_state(state)
            .unwrap()
            .spaces()
            .create(
                NewSpace {
                    name: name.into(),
                    parent,
                    limits: Limits::default(),
                    default_mode: None,
                },
                ACTOR,
            )
            .unwrap()
            .id
    }

    fn edit(state: &StateDir, id: SpaceId, edit: impl FnOnce(&mut Space)) {
        SessionDatabase::open_state(state)
            .unwrap()
            .spaces()
            .update(id, None, ACTOR, edit)
            .unwrap();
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
    fn withdrawing_a_share_hides_the_thing_from_running_work() {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        spaces
            .set_home(ItemKind::Topic, TOPIC, outer, ACTOR)
            .unwrap();
        spaces
            .share(ItemKind::Topic, TOPIC, inner, Some(Access::Use), ACTOR)
            .unwrap();
        let session = SpaceContext::enter(&state, None, inner).unwrap();
        assert!(session.current().unwrap().sees(ItemKind::Topic, TOPIC));

        spaces
            .share(ItemKind::Topic, TOPIC, inner, None, ACTOR)
            .unwrap();

        assert!(!session.current().unwrap().sees(ItemKind::Topic, TOPIC));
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
            inside.current().unwrap().check_running(),
            Err(Refusal::Paused { by: LevelOwner::Space { name, .. } }) if name == "Caudra"
        ));
        beside.current().unwrap().check_running().unwrap();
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
    fn a_spent_budget_stops_what_costs_money(price: Price<'static>, stopped: bool) {
        let (_directory, state) = state();
        let outer = create(&state, "Caudra", ALL_SPACES);
        let inner = create(&state, "Release", outer);
        edit(&state, outer, |space| space.limits = limits(ONE_DOLLAR));
        let inside = SpaceContext::enter(&state, None, inner).unwrap();
        let beside = SpaceContext::enter(&state, None, GENERAL).unwrap();
        inside.charge(HALF_DOLLAR).unwrap();
        inside.check_spending(price).unwrap();
        inside.charge(HALF_DOLLAR).unwrap();

        let refused = inside.check_spending(price);
        assert_eq!(matches!(refused, Err(Refusal::Spent { .. })), stopped);
        beside.check_spending(Price::Known).unwrap();

        edit(&state, outer, |space| space.limits = Limits::default());
        inside.check_spending(price).unwrap();
    }

    #[test]
    fn a_dollar_budget_refuses_a_model_nobody_can_price() {
        let (_directory, state) = state();
        let space = create(&state, "Caudra", ALL_SPACES);
        edit(&state, space, |space| space.limits = limits(ONE_DOLLAR));
        let session = SpaceContext::enter(&state, None, space).unwrap();
        assert!(matches!(
            session.check_spending(Price::Unknown(UNPRICED)),
            Err(Refusal::Unpriced { model, .. }) if model == UNPRICED
        ));
        edit(&state, space, |space| space.limits = limits(TEN_TOKENS));
        session.check_spending(Price::Unknown(UNPRICED)).unwrap();
        session.charge(HALF_DOLLAR).unwrap();
        assert!(matches!(
            session.check_spending(Price::Unknown(UNPRICED)),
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
        child.check_spending(Price::Known).unwrap();
        grandchild.charge(HALF_DOLLAR).unwrap();
        assert!(child.check_spending(Price::Known).is_err());
        session.check_spending(Price::Known).unwrap();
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
            .move_session(session.id, to, ACTOR)
            .unwrap();
        assert_eq!(context.current().unwrap().space(), to);
    }
}
