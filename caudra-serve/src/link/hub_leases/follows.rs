//! The node's follow of the renames its managing hub makes of the providers
//! it defines and the model endpoints it lends, each of which carries an
//! origin that stays with it under any name. `link/hub-follows.json` keeps,
//! for the hub and the tenure it manages the node in, what the hub told
//! last, every name with its origin, and the name this machine keeps its
//! state of each origin under. One worker per process moves that state to
//! the name told, a step at a time, writing each step down before it makes
//! it and again once it is made, so a stop in the middle makes the same
//! step again on the next start, and a follow runs in the order the renames
//! were made, however the node heard them. An origin the hub stops telling
//! keeps its place, so it pairs again when it comes back. Where a name may
//! hold the state of another origin than the one the hub tells under it,
//! what chooses it is dropped, so one origin's choice never reaches
//! another.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use caudra_agent::named_endpoints::{
    DecisionEndpoints, EmbeddingEndpoints, drop_hub_endpoint_choice, follow_hub_endpoint_rename,
};
use caudra_link::LinkError;
use caudra_link::control::ModelClass;
use caudra_link::identity::Locator;
use caudra_providers::provider_rename::{
    ProviderRenameError, drop_hub_provider_pin, follow_hub_provider_rename_in,
};
use caudra_storage::StateDir;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};

use super::managing;
use crate::link::dial::when_unlocked;
use crate::manage::Managers;

/// The version of the file, which an older build refuses.
pub(crate) const HUB_FOLLOWS_VERSION: u32 = 1;
const HUB_FOLLOWS_FILE: &str = "link/hub-follows.json";
/// Leased while a process follows, apart from the file, which each write
/// leases alone.
const HUB_FOLLOWS_RUN: &str = "link/hub-follows.run";
const HUB_FOLLOWS_LIMIT: usize = 256 * 1024;
/// What a name the state of an origin waits under while it swaps places
/// with another's starts with.
const PARKED_PREFIX: &str = "hub-renaming-";
/// How long after a follow failed it is tried again, doubling with each
/// failure up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);
/// How many times a step is tried before it is given up.
const ATTEMPTS: u32 = 8;
const FOLLOW_THREAD: &str = "hub-follows";

/// Held while a run follows, so a process runs one at a time, whichever
/// [`Follows`] of the state it runs.
static RUNNING: Mutex<()> = Mutex::new(());

/// What a hub lends under a name that it renames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Providers,
    Decisions,
    Embeddings,
}

impl From<ModelClass> for Kind {
    fn from(class: ModelClass) -> Self {
        match class {
            ModelClass::Decisions => Self::Decisions,
            ModelClass::Embeddings => Self::Embeddings,
        }
    }
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Providers => "providers",
            Self::Decisions => "decisions",
            Self::Embeddings => "embeddings",
        }
    }
}

/// A name the hub told with the origin it told it under.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Named {
    pub(crate) name: String,
    pub(crate) origin: String,
}

/// What the hub told last of one kind, and the name this machine keeps its
/// state of each origin under now, by origin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Names {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    told: Vec<Named>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    applied: BTreeMap<String, String>,
    /// The step under way, which a stop may have cut short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Step>,
}

/// One change of this machine's state toward what the hub told, which
/// makes nothing more when made again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    /// The state of `origin` moves from `from` to `to`.
    Move {
        origin: String,
        from: String,
        to: String,
    },
    /// What chooses `name` goes, as it chose `origin`, which the hub no
    /// longer tells under that name, or under any one name alone.
    Drop { origin: String, name: String },
}

impl Names {
    /// What the hub told, taking its state as already under each name.
    pub(crate) fn new(told: Vec<Named>) -> Self {
        let mut names = Self {
            told,
            ..Self::default()
        };
        names.adopt();
        names
    }

    /// Each origin the hub told under one name alone, under no name it told
    /// another under, with that name, and every other name it told.
    fn told(&self) -> (BTreeMap<&str, &str>, BTreeSet<&str>) {
        let pairs: BTreeSet<(&str, &str)> = self
            .told
            .iter()
            .map(|named| (named.origin.as_str(), named.name.as_str()))
            .collect();
        let mut clean = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for (origin, name) in &pairs {
            let names = pairs.iter().filter(|(other, _)| other == origin).count();
            let origins = pairs.iter().filter(|(_, other)| other == name).count();
            if names == 1 && origins == 1 {
                clean.insert(*origin, *name);
            } else {
                ambiguous.insert(*name);
            }
        }
        (clean, ambiguous)
    }

    fn held_by(&self, name: &str) -> Option<&str> {
        self.applied
            .iter()
            .find(|(_, held)| *held == name)
            .map(|(origin, _)| origin.as_str())
    }

    /// The step under way, else the next step toward what the hub told,
    /// `None` once each origin it told under one name alone has its state
    /// there or has none.
    pub(crate) fn next_step(&self) -> Option<Step> {
        if let Some(pending) = &self.pending {
            return Some(pending.clone());
        }
        let (told, ambiguous) = self.told();
        let claimed = |name: &str| ambiguous.contains(name) || told.values().any(|to| *to == name);
        if let Some((origin, name)) = self
            .applied
            .iter()
            .find(|(origin, name)| !told.contains_key(origin.as_str()) && claimed(name))
        {
            return Some(Step::Drop {
                origin: origin.clone(),
                name: name.clone(),
            });
        }
        let moving: BTreeMap<&str, (&str, &str)> = told
            .iter()
            .filter_map(|(origin, to)| {
                let from = self.applied.get(*origin)?;
                (from != to).then_some((*origin, (from.as_str(), *to)))
            })
            .collect();
        let step = |origin: &str, from: &str, to: &str| Step::Move {
            origin: origin.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
        };
        if let Some((origin, (from, to))) = moving
            .iter()
            .find(|(_, (_, to))| self.held_by(to).is_none())
        {
            return Some(step(origin, from, to));
        }
        let mut seen = BTreeSet::new();
        let mut origin = *moving.keys().next()?;
        while seen.insert(origin) {
            let (_, to) = moving.get(origin)?;
            origin = self.held_by(to)?;
        }
        let (from, _) = moving.get(origin)?;
        let parked = (1_u64..)
            .map(|number| format!("{PARKED_PREFIX}{number}"))
            .find(|name| !claimed(name) && self.held_by(name).is_none())?;
        Some(step(origin, from, &parked))
    }

    /// Takes `step` as made.
    pub(crate) fn made(&mut self, step: &Step) {
        self.pending = None;
        match step {
            Step::Move { origin, to, .. } => {
                self.applied.insert(origin.clone(), to.clone());
            }
            Step::Drop { origin, .. } => {
                self.applied.remove(origin);
            }
        }
    }

    /// Takes the state of `origin` as left where it is, with nothing
    /// choosing it, so the origin takes the name told once it is free.
    pub(crate) fn given_up(&mut self, origin: &str) {
        self.pending = None;
        self.applied.remove(origin);
    }

    /// Takes the state under each name told alone to an origin this machine
    /// keeps none of as that origin's, while no other origin's is there.
    /// Answers whether any was.
    pub(crate) fn adopt(&mut self) -> bool {
        let (told, _) = self.told();
        let adopted: Vec<(String, String)> = told
            .into_iter()
            .filter(|(origin, name)| {
                !self.applied.contains_key(*origin) && self.held_by(name).is_none()
            })
            .map(|(origin, name)| (origin.to_owned(), name.to_owned()))
            .collect();
        let any = !adopted.is_empty();
        self.applied.extend(adopted);
        any
    }
}

/// What a hub told while it managed the node in `tenure`, by kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Followed {
    tenure: Locator,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    kinds: BTreeMap<Kind, Names>,
}

impl Followed {
    pub(crate) fn new(tenure: Locator, told: BTreeMap<Kind, Vec<Named>>) -> Self {
        Self {
            tenure,
            kinds: told
                .into_iter()
                .map(|(kind, told)| (kind, Names::new(told)))
                .collect(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    /// By the hub's id.
    #[serde(default)]
    hubs: BTreeMap<String, Followed>,
}

/// The version a file of any version names.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// Why a follow did not happen.
pub(crate) enum Failed {
    /// Nothing moved, and the same follow again would move nothing.
    Refused(String),
    /// Worth trying again.
    Retry(String),
}

/// What a follow changes of this machine's state.
pub(crate) trait Follow: Send + Sync {
    /// Moves what this machine keeps of the hub's `kind` named `from` to `to`.
    fn rename(&self, hub: &str, kind: Kind, from: &str, to: &str) -> Result<(), Failed>;

    /// Drops what chooses the hub's `kind` named `name`.
    fn drop_choice(&self, hub: &str, kind: Kind, name: &str) -> Result<(), Failed>;
}

/// Follows in the state directory `state`.
pub(crate) struct InState(pub(crate) StateDir);

impl Follow for InState {
    fn rename(&self, hub: &str, kind: Kind, from: &str, to: &str) -> Result<(), Failed> {
        let state = &self.0;
        match kind {
            Kind::Providers => {
                follow_hub_provider_rename_in(state, from, to).map_err(|error| match error {
                    ProviderRenameError::HubRenameCollides { .. } => {
                        Failed::Refused(error.to_string())
                    }
                    error => Failed::Retry(error.to_string()),
                })
            }
            Kind::Decisions => {
                follow_hub_endpoint_rename::<DecisionEndpoints>(state, hub, from, to)
                    .map(drop)
                    .map_err(|error| Failed::Retry(error.to_string()))
            }
            Kind::Embeddings => {
                follow_hub_endpoint_rename::<EmbeddingEndpoints>(state, hub, from, to)
                    .map(drop)
                    .map_err(|error| Failed::Retry(error.to_string()))
            }
        }
    }

    fn drop_choice(&self, hub: &str, kind: Kind, name: &str) -> Result<(), Failed> {
        let state = &self.0;
        let dropped = match kind {
            Kind::Providers => {
                drop_hub_provider_pin(state, hub, name).map_err(|error| error.to_string())
            }
            Kind::Decisions => drop_hub_endpoint_choice::<DecisionEndpoints>(state, hub, name)
                .map_err(|error| error.to_string()),
            Kind::Embeddings => drop_hub_endpoint_choice::<EmbeddingEndpoints>(state, hub, name)
                .map_err(|error| error.to_string()),
        };
        dropped.map(drop).map_err(Failed::Retry)
    }
}

/// A step that failed, and how many times in a row.
struct Failing {
    kind: Kind,
    step: Step,
    failures: u32,
}

/// The file, and the worker that follows what it keeps.
pub(crate) struct Follows {
    file: PrivateFile,
    run: PrivateFile,
    managers: Managers,
    follow: Arc<dyn Follow>,
    failing: Mutex<Option<Failing>>,
    wake: SyncSender<()>,
}

/// Refuses `data` of a version newer than this build knows, which it must
/// neither read as empty nor write over.
fn known(data: &[u8]) -> Result<(), LinkError> {
    match serde_json::from_slice::<Versioned>(data) {
        Ok(Versioned { version }) if version > HUB_FOLLOWS_VERSION => {
            Err(LinkError::StoreVersion {
                file: HUB_FOLLOWS_FILE,
                version,
            })
        }
        _ => Ok(()),
    }
}

impl Follows {
    /// Opens the file under the state's persistent root, refusing one a
    /// newer build wrote, and starts the worker, which follows what the
    /// file keeps at once. Without a file, `seed` gives what each hub told
    /// before, its state taken as already under each name.
    pub(crate) fn open(
        root: &Path,
        managers: Managers,
        follow: Arc<dyn Follow>,
        seed: impl FnOnce() -> BTreeMap<String, Followed>,
    ) -> Result<Arc<Self>, LinkError> {
        let file = PrivateFile::new(root.join(HUB_FOLLOWS_FILE), HUB_FOLLOWS_LIMIT)?;
        let run = PrivateFile::new(root.join(HUB_FOLLOWS_RUN), HUB_FOLLOWS_LIMIT)?;
        let snapshot = file.load()?;
        match snapshot.data.as_deref() {
            Some(data) => known(data)?,
            None => {
                let hubs = seed();
                if !hubs.is_empty() {
                    let stored = serde_json::to_vec(&Stored {
                        version: HUB_FOLLOWS_VERSION,
                        hubs,
                    })?;
                    let seeded = when_unlocked(|| {
                        Ok(file
                            .compare_exchange(&snapshot.revision, Some(&stored))
                            .map(drop)?)
                    });
                    match seeded {
                        Ok(()) | Err(LinkError::Storage(PrivateFileError::Conflict)) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        let (wake, woken) = mpsc::sync_channel(1);
        let follows = Arc::new(Self {
            file,
            run,
            managers,
            follow,
            failing: Mutex::new(None),
            wake,
        });
        let worker = Arc::downgrade(&follows);
        let spawned = thread::Builder::new()
            .name(FOLLOW_THREAD.to_owned())
            .spawn(move || work(&worker, &woken));
        match spawned {
            Ok(_) => follows.wake(),
            Err(error) => {
                tracing::warn!(%error, "could not start following the managing hub's renames");
            }
        }
        Ok(follows)
    }

    fn wake(&self) {
        let _ = self.wake.try_send(());
    }

    /// Keeps `told`, what `hub` tells it lends now in `tenure`, as what to
    /// follow, in place of what any hub told before, and wakes the worker.
    /// What it told in another tenure goes, its state taken as already
    /// under each name told now.
    pub(crate) fn told(&self, hub: &str, tenure: &Locator, told: BTreeMap<Kind, Vec<Named>>) {
        let kept = self.change(|stored| {
            stored.hubs.retain(|kept, _| kept == hub);
            match stored
                .hubs
                .get_mut(hub)
                .filter(|kept| kept.tenure == *tenure)
            {
                Some(kept) => {
                    let mut told = told.clone();
                    for (kind, names) in &mut kept.kinds {
                        names.told = told.remove(kind).unwrap_or_default();
                    }
                    for (kind, told) in told {
                        kept.kinds.insert(kind, Names::new(told));
                    }
                    kept.kinds.retain(|_, names| *names != Names::default());
                }
                None => {
                    stored
                        .hubs
                        .insert(hub.to_owned(), Followed::new(tenure.clone(), told.clone()));
                }
            }
        });
        if let Err(error) = kept {
            tracing::warn!(%hub, %error, "could not keep what the hub lends to follow its renames");
        }
        self.wake();
    }

    /// Changes what the file keeps by `change`, read again on each conflict
    /// with another writer, and tried again while another holds the file.
    fn change(&self, mut change: impl FnMut(&mut Stored)) -> Result<(), LinkError> {
        when_unlocked(|| self.change_once(&mut change))
    }

    fn change_once(&self, change: &mut impl FnMut(&mut Stored)) -> Result<(), LinkError> {
        loop {
            let snapshot = self.file.load()?;
            let mut stored = match snapshot.data.as_deref() {
                Some(data) => {
                    known(data)?;
                    serde_json::from_slice(data).unwrap_or_default()
                }
                None => Stored::default(),
            };
            change(&mut stored);
            stored.version = HUB_FOLLOWS_VERSION;
            match self
                .file
                .compare_exchange(&snapshot.revision, Some(&serde_json::to_vec(&stored)?))
            {
                Err(PrivateFileError::Conflict) => continue,
                saved => return saved.map(drop).map_err(LinkError::from),
            }
        }
    }

    /// What the file keeps for the hub that manages the node now, in the
    /// tenure it does, with that hub's id.
    fn current(&self) -> Result<Option<(String, Followed)>, LinkError> {
        let Some((hub, tenure)) = managing(&self.managers)? else {
            return Ok(None);
        };
        let Some(data) = self.file.load()?.data else {
            return Ok(None);
        };
        known(&data)?;
        let stored: Stored = serde_json::from_slice(&data)?;
        Ok(stored
            .hubs
            .into_iter()
            .find(|(kept, followed)| *kept == hub && followed.tenure == tenure))
    }

    /// Changes what the file keeps of `kind` for `hub` in `tenure` by
    /// `change`, unless it keeps nothing for them now.
    fn change_names(
        &self,
        hub: &str,
        tenure: &Locator,
        kind: Kind,
        mut change: impl FnMut(&mut Names),
    ) -> Result<(), LinkError> {
        self.change(|stored| {
            if let Some(names) = stored
                .hubs
                .get_mut(hub)
                .filter(|followed| followed.tenure == *tenure)
                .and_then(|followed| followed.kinds.get_mut(&kind))
            {
                change(names);
            }
        })
    }

    /// Makes every step it can toward what the managing hub told, while no
    /// other process does, and answers how long to wait before trying
    /// again, `None` once nothing is left or the steps left wait on a new
    /// list.
    pub(crate) fn run(&self) -> Option<Duration> {
        let _running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut failing = self.failing.lock().unwrap_or_else(PoisonError::into_inner);
        let _alone = match self.run.try_lease(true) {
            Ok(lease) => lease,
            Err(PrivateFileError::Busy) => return Some(RETRY_FIRST),
            Err(error) => {
                tracing::warn!(%error, "could not follow the managing hub's renames");
                return Some(RETRY_FIRST);
            }
        };
        loop {
            match self.step(&mut failing) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(retry) => return Some(retry),
            }
        }
    }

    /// Makes the next step, answering whether there was one, or how long to
    /// wait before trying it again.
    fn step(&self, failing: &mut Option<Failing>) -> Result<bool, Duration> {
        let unreadable = |error: LinkError| {
            tracing::warn!(%error, "could not read what to follow of the managing hub's renames");
            RETRY_FIRST
        };
        let Some((hub, followed)) = self.current().map_err(unreadable)? else {
            return Ok(false);
        };
        let tenure = followed.tenure;
        let next = followed
            .kinds
            .iter()
            .find_map(|(kind, names)| Some((*kind, names.next_step()?)));
        let Some((kind, step)) = next else {
            let adopted = followed.kinds.values().any(|names| names.clone().adopt());
            if adopted {
                self.change(|stored| {
                    if let Some(followed) = stored
                        .hubs
                        .get_mut(&hub)
                        .filter(|followed| followed.tenure == tenure)
                    {
                        for names in followed.kinds.values_mut() {
                            names.adopt();
                        }
                    }
                })
                .map_err(unreadable)?;
            }
            return Ok(false);
        };
        let planned = followed
            .kinds
            .get(&kind)
            .is_some_and(|names| names.pending.as_ref() == Some(&step));
        if !planned {
            let mut still_next = false;
            self.change_names(&hub, &tenure, kind, |names| {
                still_next = names.next_step().as_ref() == Some(&step);
                if still_next {
                    names.pending = Some(step.clone());
                }
            })
            .map_err(unreadable)?;
            if !still_next {
                return Ok(true);
            }
        }
        let failures = failing
            .as_ref()
            .filter(|failing| failing.kind == kind && failing.step == step)
            .map_or(0, |failing| failing.failures);
        let made = match &step {
            Step::Move { origin, from, to } => match self.follow.rename(&hub, kind, from, to) {
                Ok(()) => {
                    tracing::info!(%hub, kind = kind.as_str(), %from, %to, "followed the managing hub's rename");
                    Ok(())
                }
                Err(Failed::Retry(reason)) if failures + 1 < ATTEMPTS => Err(reason),
                Err(Failed::Refused(reason) | Failed::Retry(reason)) => {
                    tracing::warn!(%hub, kind = kind.as_str(), %from, %to, %reason, "gave up following the managing hub's rename");
                    match self.follow.drop_choice(&hub, kind, from) {
                        Ok(()) => {
                            let origin = origin.clone();
                            self.change_names(&hub, &tenure, kind, |names| {
                                names.given_up(&origin);
                            })
                            .map_err(unreadable)?;
                            *failing = None;
                            return Ok(true);
                        }
                        Err(Failed::Refused(reason) | Failed::Retry(reason)) => Err(reason),
                    }
                }
            },
            Step::Drop { name, .. } => match self.follow.drop_choice(&hub, kind, name) {
                Ok(()) => Ok(()),
                Err(Failed::Retry(reason) | Failed::Refused(reason)) if failures + 1 < ATTEMPTS => {
                    Err(reason)
                }
                Err(Failed::Retry(reason) | Failed::Refused(reason)) => {
                    tracing::warn!(%hub, kind = kind.as_str(), %name, %reason, "gave up dropping what chose a name the managing hub gave another");
                    Ok(())
                }
            },
        };
        match made {
            Ok(()) => {
                self.change_names(&hub, &tenure, kind, |names| names.made(&step))
                    .map_err(unreadable)?;
                *failing = None;
                Ok(true)
            }
            Err(reason) => {
                let failures = failures + 1;
                tracing::warn!(%hub, kind = kind.as_str(), ?step, failures, %reason, "could not follow the managing hub's rename yet");
                *failing = Some(Failing {
                    kind,
                    step,
                    failures,
                });
                Err(RETRY_FIRST
                    .saturating_mul(1 << (failures - 1).min(u32::BITS - 1))
                    .min(RETRY_MAX))
            }
        }
    }
}

/// Runs `follows` each time it is woken, and again once a failed step is
/// due, until it is gone.
fn work(follows: &Weak<Follows>, woken: &Receiver<()>) {
    let mut retry = None;
    loop {
        let waited = match retry {
            Some(after) => woken.recv_timeout(after),
            None => woken.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if waited == Err(RecvTimeoutError::Disconnected) {
            return;
        }
        let Some(follows) = follows.upgrade() else {
            return;
        };
        retry = follows.run();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use caudra_link::identity::Locator;
    use caudra_link::{HubTrust, LinkError, Management};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::tests::pin;
    use super::{
        ATTEMPTS, Failed, Follow, Followed, Follows, HUB_FOLLOWS_FILE, HUB_FOLLOWS_LIMIT,
        HUB_FOLLOWS_VERSION, Kind, Named, Names, PrivateFile, Step, managing,
    };
    use crate::manage::Managers;
    use crate::test_server::private_dir;

    const MANAGING: &str = "managing";
    const DOWN: &str = "storage is down";
    const TAKEN: &str = "the name is taken";
    const A: &str = "origin-a";
    const B: &str = "origin-b";
    const C: &str = "origin-c";

    type Pairs<'a> = &'a [(&'a str, &'a str)];

    /// This machine's state of each origin by the name it keeps it under,
    /// which follows as a store does: a rename of a name that holds nothing
    /// moves nothing, one onto a name in use is refused, and a down store
    /// fails every rename.
    #[derive(Default)]
    struct Machine {
        state: Mutex<BTreeMap<String, String>>,
        down: AtomicBool,
    }

    impl Machine {
        fn holding(pairs: Pairs<'_>) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(by_name(pairs)),
                down: AtomicBool::new(false),
            })
        }

        fn state(&self) -> BTreeMap<String, String> {
            self.state.lock().unwrap().clone()
        }
    }

    impl Follow for Machine {
        fn rename(&self, _: &str, _: Kind, from: &str, to: &str) -> Result<(), Failed> {
            if self.down.load(Ordering::SeqCst) {
                return Err(Failed::Retry(DOWN.to_owned()));
            }
            let mut state = self.state.lock().unwrap();
            if !state.contains_key(from) {
                return Ok(());
            }
            if state.contains_key(to) {
                return Err(Failed::Refused(TAKEN.to_owned()));
            }
            if let Some(origin) = state.remove(from) {
                state.insert(to.to_owned(), origin);
            }
            Ok(())
        }

        fn drop_choice(&self, _: &str, _: Kind, name: &str) -> Result<(), Failed> {
            self.state.lock().unwrap().remove(name);
            Ok(())
        }
    }

    fn by_name(pairs: Pairs<'_>) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, origin)| ((*name).to_owned(), (*origin).to_owned()))
            .collect()
    }

    fn named(pairs: Pairs<'_>) -> BTreeMap<Kind, Vec<Named>> {
        let named = pairs
            .iter()
            .map(|(name, origin)| Named {
                name: (*name).to_owned(),
                origin: (*origin).to_owned(),
            })
            .collect();
        BTreeMap::from([(Kind::Providers, named)])
    }

    /// A node a hub manages, which told `before` as it last heard the hub.
    struct Rig {
        _state: TempDir,
        root: PathBuf,
        managers: Managers,
        hub: String,
        tenure: Locator,
        before: BTreeMap<Kind, Names>,
    }

    impl Rig {
        fn told_before(before: Pairs<'_>) -> Self {
            let state = private_dir();
            let root = state.path().canonicalize().unwrap();
            let trust = Arc::new(HubTrust::open(&root).unwrap());
            trust.save(&pin(MANAGING)).unwrap();
            trust
                .set_management(MANAGING, Management::Managing)
                .unwrap();
            let managers = trust as Managers;
            let (hub, tenure) = managing(&managers).unwrap().unwrap();
            Self {
                _state: state,
                root,
                managers,
                hub,
                tenure,
                before: named(before)
                    .into_iter()
                    .map(|(kind, told)| (kind, Names::new(told)))
                    .collect(),
            }
        }

        fn open(&self, machine: &Arc<Machine>) -> Result<Arc<Follows>, LinkError> {
            Follows::open(
                &self.root,
                Arc::clone(&self.managers),
                Arc::clone(machine) as Arc<dyn Follow>,
                || {
                    let followed = Followed {
                        tenure: self.tenure.clone(),
                        kinds: self.before.clone(),
                    };
                    BTreeMap::from([(self.hub.clone(), followed)])
                },
            )
        }

        fn tell(&self, follows: &Follows, told: Pairs<'_>) {
            follows.told(&self.hub, &self.tenure, named(told));
        }
    }

    /// However the node hears the hub's renames, one list at a time or
    /// all at once, each origin's state ends under the name the hub tells
    /// it by last, and a name the hub may give another origin keeps none.
    #[test_case(&[("x", A)], &[&[("y", A)]], &[("y", A)] ; "renamed")]
    #[test_case(&[("x", A)], &[&[("y", A)], &[("z", A)]], &[("z", A)] ; "renamed_twice")]
    #[test_case(&[("x", A), ("w", B)], &[&[("y", A), ("w", B)], &[("y", A), ("x", B)]], &[("y", A), ("x", B)] ; "one_takes_the_name_another_left")]
    #[test_case(&[("x", A)], &[&[("y", A)], &[("x", A)]], &[("x", A)] ; "renamed_and_back")]
    #[test_case(&[("x", A), ("y", B)], &[&[("y", A), ("x", B)]], &[("y", A), ("x", B)] ; "swapped")]
    #[test_case(&[("x", A), ("y", B), ("z", C)], &[&[("y", A), ("z", B), ("x", C)]], &[("y", A), ("z", B), ("x", C)] ; "rotated")]
    #[test_case(&[("x", A)], &[&[("y", A), ("x", C)]], &[("y", A)] ; "a_new_one_takes_the_old_name")]
    #[test_case(&[("x", A)], &[&[("x", C)]], &[] ; "replaced_under_the_same_name")]
    #[test_case(&[("x", A)], &[&[("x", A), ("x", B)]], &[] ; "a_name_told_for_two_origins")]
    #[test_case(&[("x", A)], &[&[("y", A), ("z", A)]], &[("x", A)] ; "an_origin_told_under_two_names")]
    #[test_case(&[("x", A)], &[&[], &[("y", A)]], &[("y", A)] ; "gone_and_back_renamed")]
    #[test_case(&[("x", A), ("w", B)], &[&[("y", A), ("x", B)], &[("y", A), ("w", B)]], &[("y", A), ("w", B)] ; "the_later_list_heard_first")]
    fn a_follow_ends_where_the_hub_told(before: Pairs<'_>, lists: &[Pairs<'_>], after: Pairs<'_>) {
        for one_at_a_time in [false, true] {
            let rig = Rig::told_before(before);
            let machine = Machine::holding(before);
            let follows = rig.open(&machine).unwrap();

            for told in lists {
                rig.tell(&follows, told);
                if one_at_a_time {
                    assert_eq!(follows.run(), None);
                }
            }

            assert_eq!(follows.run(), None);
            assert_eq!(
                machine.state(),
                by_name(after),
                "one at a time: {one_at_a_time}"
            );
        }
    }

    /// What the hub told outlasts a process that stopped before it
    /// followed, so the next start follows it without hearing it again.
    #[test]
    fn a_follow_a_stop_cut_short_finishes_on_the_next_start() {
        let rig = Rig::told_before(&[("x", A), ("y", B)]);
        let machine = Machine::holding(&[("x", A), ("y", B)]);
        machine.down.store(true, Ordering::SeqCst);
        let follows = rig.open(&machine).unwrap();
        rig.tell(&follows, &[("y", A), ("x", B)]);
        assert!(follows.run().is_some());
        drop(follows);

        machine.down.store(false, Ordering::SeqCst);
        let restarted = rig.open(&machine).unwrap();

        assert_eq!(restarted.run(), None);
        assert_eq!(machine.state(), by_name(&[("y", A), ("x", B)]));
    }

    /// A stop after a step was made but before it was written down makes
    /// the same step again, though the hub told another name since, so the
    /// state moves on from where the step left it.
    #[test]
    fn a_step_a_stop_cut_short_is_made_again_before_the_next() {
        let mut rig = Rig::told_before(&[("x", A)]);
        let names = rig.before.get_mut(&Kind::Providers).unwrap();
        names.told = named(&[("z", A)]).remove(&Kind::Providers).unwrap();
        names.pending = Some(Step::Move {
            origin: A.to_owned(),
            from: "x".to_owned(),
            to: "y".to_owned(),
        });
        let machine = Machine::holding(&[("y", A)]);

        let follows = rig.open(&machine).unwrap();

        assert_eq!(follows.run(), None);
        assert_eq!(machine.state(), by_name(&[("z", A)]));
    }

    /// A follow that fails each time it is tried drops what chose the old
    /// name and leaves the new one free for the next.
    #[test]
    fn a_follow_that_keeps_failing_drops_its_choice() {
        let rig = Rig::told_before(&[("x", A)]);
        let machine = Machine::holding(&[("x", A)]);
        machine.down.store(true, Ordering::SeqCst);
        let follows = rig.open(&machine).unwrap();
        rig.tell(&follows, &[("y", A)]);

        let settled = (0..=ATTEMPTS).any(|_| follows.run().is_none());

        assert!(settled);
        assert!(machine.state().is_empty());
    }

    /// A file a newer build wrote is neither read nor written over.
    #[test]
    fn a_newer_file_is_refused_and_kept() {
        let rig = Rig::told_before(&[]);
        let newer = format!(r#"{{"version":{}}}"#, HUB_FOLLOWS_VERSION + 1);
        let file = PrivateFile::new(rig.root.join(HUB_FOLLOWS_FILE), HUB_FOLLOWS_LIMIT).unwrap();
        file.compare_exchange(&file.load().unwrap().revision, Some(newer.as_bytes()))
            .unwrap();

        let opened = rig.open(&Machine::holding(&[]));

        assert!(matches!(opened, Err(LinkError::StoreVersion { .. })));
        assert_eq!(file.load().unwrap().data, Some(newer.into_bytes()));
    }
}
