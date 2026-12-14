use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use arc_swap::ArcSwapOption;
use caudra_acp::ListedModels;
use caudra_config::ModelPolicy;
use caudra_providers::provider::{ModelBatch, fetch_all_models};
use flume::{Receiver, Sender};

use super::ModelsListed;

/// Starts a discovery listing, whose batches arrive on the answer until it ends.
pub(super) type Discover = Box<dyn Fn() -> Receiver<ModelBatch> + Send + Sync>;

type Ended = Box<dyn FnOnce() + Send>;

/// Why a listing runs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Reason {
    /// The providers a hub lends changed: warnings an earlier listing gave
    /// are not shown again.
    HubChanged,
    /// A sign-in or the user asked, which shows every warning again.
    Asked,
}

/// The models the picker lists and the discovery listings that find them.
/// One listing runs at a time, and whatever is asked while it runs starts
/// one more once it ends. A listing adds what it finds as it lands, and
/// once it ends its models replace the earlier listing's, so the list never
/// goes empty in between and a withdrawn provider's models leave.
pub(super) struct ModelListings {
    available: Arc<ArcSwapOption<Vec<String>>>,
    listed: ModelsListed,
    warnings: Sender<String>,
    discover: Discover,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    queue: Queue,
    warned: HashSet<String>,
}

/// Whether a listing runs, and why the one after it runs.
#[derive(Default, Debug)]
struct Queue {
    running: bool,
    next: Option<Reason>,
}

impl Queue {
    /// Why a listing starts now, none while one runs.
    fn ask(&mut self, reason: Reason) -> Option<Reason> {
        if self.running {
            self.next = self.next.max(Some(reason));
            return None;
        }
        self.running = true;
        Some(reason)
    }

    /// Why the next listing starts as one ended, none when none was asked for.
    fn ended(&mut self) -> Option<Reason> {
        let next = self.next.take();
        self.running = next.is_some();
        next
    }
}

/// Lists the models over the wire within `policy`.
pub(super) fn discovery(policy: Arc<ModelPolicy>) -> Discover {
    Box::new(move || {
        let (found, batches) = flume::unbounded();
        let policy = Arc::clone(&policy);
        smol::spawn(async move {
            fetch_all_models(
                &policy,
                |batch| {
                    let _ = found.send(batch);
                },
                None,
            )
            .await;
        })
        .detach();
        batches
    })
}

impl ModelListings {
    pub(super) fn new(
        available: Arc<ArcSwapOption<Vec<String>>>,
        listed: ModelsListed,
        warnings: Sender<String>,
        discover: Discover,
    ) -> Arc<Self> {
        Arc::new(Self {
            available,
            listed,
            warnings,
            discover,
            state: Mutex::default(),
        })
    }

    /// Runs the first listing, then `ended`.
    pub(super) fn start(self: &Arc<Self>, ended: impl FnOnce() + Send + 'static) {
        self.ask_then(Reason::Asked, Some(Box::new(ended)));
    }

    pub(super) fn ask(self: &Arc<Self>, reason: Reason) {
        self.ask_then(reason, None);
    }

    fn ask_then(self: &Arc<Self>, reason: Reason, ended: Option<Ended>) {
        if let Some(reason) = self.lock().queue.ask(reason) {
            smol::spawn(run(Arc::downgrade(self), reason, ended)).detach();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, reason: Reason) -> Receiver<ModelBatch> {
        if reason == Reason::Asked {
            self.lock().warned.clear();
        }
        (self.listed)(ListedModels::Started);
        (self.discover)()
    }

    /// Shows `batch`'s warnings not shown yet, and lists its models beside
    /// what is listed until the listing ends.
    fn take(&self, batch: ModelBatch, found: &mut Vec<String>) {
        {
            let mut state = self.lock();
            for warning in batch.warnings {
                if state.warned.insert(warning.clone()) {
                    let _ = self.warnings.try_send(warning);
                }
            }
        }
        if batch.models.is_empty() {
            return;
        }
        merge(found, &batch.models);
        let mut shown = self
            .available
            .load()
            .as_deref()
            .cloned()
            .unwrap_or_default();
        merge(&mut shown, &batch.models);
        self.available.store(Some(Arc::new(shown)));
        (self.listed)(ListedModels::Found(batch.models));
    }
}

/// Runs listings, the first for `reason`, until none is asked for, while
/// `listings` lives.
async fn run(listings: Weak<ModelListings>, mut reason: Reason, mut ended: Option<Ended>) {
    loop {
        let Some(batches) = listings.upgrade().map(|listings| listings.begin(reason)) else {
            return;
        };
        let mut found = Vec::new();
        while let Ok(batch) = batches.recv_async().await {
            let Some(listings) = listings.upgrade() else {
                return;
            };
            listings.take(batch, &mut found);
        }
        let Some(listings) = listings.upgrade() else {
            return;
        };
        listings.available.store(Some(Arc::new(found)));
        if let Some(ended) = ended.take() {
            ended();
        }
        match listings.lock().queue.ended() {
            Some(next) => reason = next,
            None => return,
        }
    }
}

fn merge(specs: &mut Vec<String>, batch: &[String]) {
    for spec in batch {
        if !specs.contains(spec) {
            specs.push(spec.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const KEPT: &str = "kept/model";
    const WITHDRAWN: &str = "withdrawn/model";
    const ADDED: &str = "added/model";
    const WARNING: &str = "a provider failed to list its models";
    const HEARD_WITHIN: Duration = Duration::from_secs(10);

    struct Harness {
        listings: Arc<ModelListings>,
        available: Arc<ArcSwapOption<Vec<String>>>,
        heard: Receiver<ListedModels>,
        warnings: Receiver<String>,
        /// Each listing's batches, in the order the listings start.
        batches: Sender<Receiver<ModelBatch>>,
    }

    impl Harness {
        /// Listings over `shown`, as an earlier listing left it.
        fn over(shown: &[&str]) -> Self {
            let (heard_tx, heard) = flume::unbounded();
            let (warnings_tx, warnings) = flume::unbounded();
            let (batches, queued) = flume::unbounded::<Receiver<ModelBatch>>();
            let available = Arc::new(ArcSwapOption::from_pointee(specs(shown)));
            let listings = ModelListings::new(
                Arc::clone(&available),
                Arc::new(move |listed| {
                    let _ = heard_tx.send(listed);
                }),
                warnings_tx,
                Box::new(move || queued.try_recv().unwrap()),
            );
            Self {
                listings,
                available,
                heard,
                warnings,
                batches,
            }
        }

        /// Starts the first listing, whose end the answer hears.
        fn start(&self) -> Receiver<()> {
            let (ended, heard) = flume::unbounded();
            self.listings.start(move || {
                let _ = ended.send(());
            });
            heard
        }

        /// The sender of the batches of the listing after those queued.
        fn queue_listing(&self) -> Sender<ModelBatch> {
            let (found, batches) = flume::unbounded();
            self.batches.send(batches).unwrap();
            found
        }

        fn shown(&self) -> Vec<String> {
            self.available
                .load()
                .as_deref()
                .cloned()
                .unwrap_or_default()
        }

        fn hear_start(&self) {
            assert!(matches!(self.heard(), ListedModels::Started));
        }

        fn hear_found(&self, models: &[&str]) {
            assert!(matches!(self.heard(), ListedModels::Found(found) if found == models));
        }

        fn heard(&self) -> ListedModels {
            self.heard.recv_timeout(HEARD_WITHIN).unwrap()
        }
    }

    fn specs(specs: &[&str]) -> Vec<String> {
        specs.iter().map(|spec| (*spec).to_owned()).collect()
    }

    fn batch(models: &[&str], warnings: &[&str]) -> ModelBatch {
        ModelBatch {
            models: specs(models),
            warnings: specs(warnings),
        }
    }

    #[test]
    fn asks_while_a_listing_runs_start_one_listing_after_it() {
        let mut queue = Queue::default();

        assert_eq!(queue.ask(Reason::HubChanged), Some(Reason::HubChanged));
        assert_eq!(queue.ask(Reason::HubChanged), None);
        assert_eq!(queue.ask(Reason::Asked), None);
        assert_eq!(queue.ask(Reason::HubChanged), None);
        assert_eq!(queue.ended(), Some(Reason::Asked));
        assert_eq!(queue.ended(), None);
        assert_eq!(queue.ask(Reason::HubChanged), Some(Reason::HubChanged));
    }

    /// What the earlier listing listed stands beside what a new one finds
    /// until that ends, then leaves unless it was found again.
    #[test]
    fn a_listing_replaces_the_earlier_list_once_it_ends() {
        let harness = Harness::over(&[KEPT, WITHDRAWN]);
        let found = harness.queue_listing();
        let ended = harness.start();
        harness.hear_start();

        found.send(batch(&[ADDED], &[])).unwrap();
        harness.hear_found(&[ADDED]);
        assert_eq!(harness.shown(), [KEPT, WITHDRAWN, ADDED]);
        found.send(batch(&[KEPT], &[])).unwrap();
        harness.hear_found(&[KEPT]);
        drop(found);
        ended.recv_timeout(HEARD_WITHIN).unwrap();

        assert_eq!(harness.shown(), [ADDED, KEPT]);
    }

    /// A listing that a hub's change started shows no warning an earlier
    /// one showed, and one the user asked for shows them all again.
    #[test]
    fn a_hub_change_repeats_no_warning() {
        let harness = Harness::over(&[]);
        let first = harness.queue_listing();
        let followed = harness.queue_listing();
        let asked = harness.queue_listing();
        harness.start();
        harness.hear_start();
        first.send(batch(&[KEPT], &[WARNING])).unwrap();
        harness.hear_found(&[KEPT]);

        harness.listings.ask(Reason::HubChanged);
        drop(first);
        harness.hear_start();
        followed.send(batch(&[KEPT], &[WARNING])).unwrap();
        harness.hear_found(&[KEPT]);
        harness.listings.ask(Reason::Asked);
        drop(followed);
        harness.hear_start();
        asked.send(batch(&[KEPT], &[WARNING])).unwrap();
        harness.hear_found(&[KEPT]);

        assert_eq!(
            harness.warnings.drain().collect::<Vec<_>>(),
            [WARNING, WARNING]
        );
    }
}
