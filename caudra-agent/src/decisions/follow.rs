//! Keeps running sessions on the decision endpoint the machine has active:
//! a choice any process on the state directory saves, the hub lending another
//! endpoint or key, and an edit of `providers.toml` each reach every session,
//! which builds a fresh engine only when what it would call changed.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use caudra_config::decisions::DecisionsConfig;
use caudra_config::providers::ProvidersConfig;
use caudra_storage::StateDir;
use caudra_storage::active_endpoint::endpoint_changes_dir;
use caudra_storage::id::SessionId;
use tracing::{info, warn};

use super::{Decisions, DecisionsError, resolve_active_decisions};
use crate::config_watch::{ConfigSource, ConfigWatcher, WatchRoots};
use crate::permissions::PermissionManager;

/// What a running engine compares against when there is none.
static UNCONFIGURED: LazyLock<DecisionsConfig> = LazyLock::new(DecisionsConfig::default);
static PROCESS: LazyLock<Arc<Dispatcher>> = LazyLock::new(Arc::default);
/// The one watch per state directory that every session following it shares.
static WATCHES: LazyLock<Mutex<HashMap<PathBuf, Weak<DecisionsWatch>>>> =
    LazyLock::new(Mutex::default);

type Listener = Arc<dyn Fn() + Send + Sync>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells each of its listeners of every change it hears of.
#[derive(Default)]
struct Dispatcher {
    listeners: Mutex<BTreeMap<u64, Listener>>,
    next: AtomicU64,
}

impl Dispatcher {
    fn listen(self: &Arc<Self>, on_change: impl Fn() + Send + Sync + 'static) -> EndpointsListener {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        locked(&self.listeners).insert(id, Arc::new(on_change));
        EndpointsListener {
            dispatcher: Arc::clone(self),
            id,
        }
    }

    fn announce(&self) {
        let listening: Vec<Listener> = locked(&self.listeners).values().cloned().collect();
        info!(listeners = listening.len(), "decision endpoints changed");
        for listener in listening {
            listener();
        }
    }
}

/// Stops the listener [`listen`] added once dropped.
#[must_use = "dropping the listener stops it"]
pub struct EndpointsListener {
    dispatcher: Arc<Dispatcher>,
    id: u64,
}

impl Drop for EndpointsListener {
    fn drop(&mut self) {
        locked(&self.dispatcher.listeners).remove(&self.id);
    }
}

/// Runs `on_change` each time the active decision endpoint may have changed,
/// on the thread that heard of it, until the returned listener drops.
pub fn listen(on_change: impl Fn() + Send + Sync + 'static) -> EndpointsListener {
    PROCESS.listen(on_change)
}

/// Tells every listener the endpoints may have changed, before this returns:
/// for a change only this process sees, such as what the hub lends it.
pub fn notify_endpoints_changed() {
    PROCESS.announce();
}

/// The watch on `providers.toml` and the marker every process on a state
/// directory rewrites when it changes an active endpoint or a key.
struct DecisionsWatch {
    _watcher: ConfigWatcher,
}

impl DecisionsWatch {
    /// The watch on `state_dir` that is running, else a new one.
    fn shared(state_dir: &StateDir) -> Option<Arc<Self>> {
        let marker = endpoint_changes_dir(state_dir);
        let mut watches = locked(&WATCHES);
        if let Some(watch) = watches.get(&marker).and_then(Weak::upgrade) {
            return Some(watch);
        }
        let watcher = ConfigWatcher::spawn(WatchRoots::endpoints(state_dir), |changed| {
            if changed.contains(&ConfigSource::Endpoints)
                || changed.contains(&ConfigSource::Providers)
            {
                PROCESS.announce();
            }
        })
        .inspect_err(
            |error| warn!(%error, "sessions take another decision endpoint only on a restart"),
        )
        .ok()?;
        let watch = Arc::new(Self { _watcher: watcher });
        watches.retain(|_, watch| watch.strong_count() > 0);
        watches.insert(marker, Arc::downgrade(&watch));
        Some(watch)
    }
}

/// What keeps a session on the active decision endpoint while it lives.
pub struct DecisionsFollow {
    _watch: Option<Arc<DecisionsWatch>>,
    _listener: EndpointsListener,
}

/// Has `on_change` hear each change that may move the active decision
/// endpoint of `state_dir` until the returned follow drops.
pub fn follow(
    state_dir: &StateDir,
    on_change: impl Fn() + Send + Sync + 'static,
) -> DecisionsFollow {
    DecisionsFollow {
        _watch: DecisionsWatch::shared(state_dir),
        _listener: listen(on_change),
    }
}

/// [`follow`] for `session`, which screens through `permissions`: each
/// change that moves what the engine calls switches it to a fresh one.
pub fn follow_session(
    permissions: &Arc<PermissionManager>,
    session: SessionId,
    state_dir: &StateDir,
) -> DecisionsFollow {
    let permissions = Arc::downgrade(permissions);
    let dir = state_dir.clone();
    follow(state_dir, move || {
        let Some(permissions) = permissions.upgrade() else {
            return;
        };
        match refresh(
            permissions.decisions().as_ref(),
            &dir,
            ProvidersConfig::load,
        ) {
            None => {}
            Some(Ok(decisions)) => {
                info!(
                    %session,
                    endpoint = decisions.endpoint().map(|endpoint| endpoint.name.as_str()),
                    "session switched decision engines"
                );
                decisions.adopt_into(&permissions, session);
            }
            Some(Err(error)) => {
                warn!(%session, %error, "session kept its decision engine");
            }
        }
    })
}

/// A fresh engine for `config`, or `None` when `current` already runs it with
/// the key it reads now and nothing asks to `reread` what the engine loads on
/// its own, such as the permission question override.
pub fn rebuilt_decisions(
    current: Option<&Decisions>,
    config: DecisionsConfig,
    reread: bool,
    state_dir: &StateDir,
) -> Option<Result<Decisions, DecisionsError>> {
    let running = current.map_or(&*UNCONFIGURED, Decisions::config);
    (reread || *running != config || current.is_some_and(Decisions::key_changed))
        .then(|| Decisions::new(config, state_dir))
}

/// A fresh engine for the endpoint active now over the settings `current`
/// runs with, or `None` when `current` already calls it.
pub fn refresh(
    current: Option<&Decisions>,
    state_dir: &StateDir,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Option<Result<Decisions, DecisionsError>> {
    let running = current.map_or(&*UNCONFIGURED, Decisions::config);
    match resolve_active_decisions(running, state_dir, providers) {
        Ok(config) => rebuilt_decisions(current, config, false, state_dir),
        Err(error) => Some(Err(error)),
    }
}

impl Decisions {
    /// Has `permissions` screen `session` with this engine from now on. What
    /// the session already flagged or could not screen still tightens it, so
    /// a rebuilt engine never loosens what the session may do.
    pub fn adopt_into(&self, permissions: &PermissionManager, session: SessionId) {
        let adopted = self.for_session(session);
        if let Some(current) = permissions.decisions() {
            adopted.inherit_taint(&current.taint());
        }
        permissions.set_decisions(Some(adopted));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use caudra_config::PermissionsConfig;
    use caudra_config::decisions::{DECISION_PRESETS, DecisionsConfig};
    use caudra_config::providers::ProvidersConfig;
    use caudra_storage::StateDir;
    use caudra_storage::auth::save_decision_credentials;
    use caudra_storage::decisions::persist_active_decision_endpoint;
    use caudra_storage::id::SessionId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Decisions, Dispatcher, EndpointsListener, refresh};
    use crate::decisions::Taint;
    use crate::permissions::PermissionManager;

    const FIRST_KEY: &str = "first-decision-key";
    const SECOND_KEY: &str = "second-decision-key";
    const CWD: &str = "/tmp";
    const DELIVERY_COUNT: &str = "a listener heard a change other than once";
    const NOT_SWITCHED: &str = "the engine must follow the endpoint and key active now";
    const REBUILT_ANYWAY: &str = "an engine already calling what is active must be kept";
    const TAINT_LOST: &str = "a switched engine must keep what the session was flagged for";

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        let preset = &DECISION_PRESETS[0];
        providers.decisions.insert(preset.name.into(), preset.def());
        providers
    }

    /// The engine calling the first preset with `key`, as a session runs it.
    fn active(dir: &StateDir, key: &str) -> Decisions {
        save_decision_credentials(dir, DECISION_PRESETS[0].name, key).unwrap();
        persist_active_decision_endpoint(dir, Some(DECISION_PRESETS[0].name)).unwrap();
        refresh(None, dir, providers).unwrap().unwrap()
    }

    fn counting(dispatcher: &Arc<Dispatcher>) -> (Arc<AtomicUsize>, EndpointsListener) {
        let heard = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&heard);
        let listener = dispatcher.listen(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        (heard, listener)
    }

    #[test]
    fn a_notice_reaches_each_listener_once_until_it_drops() {
        let dispatcher = Arc::new(Dispatcher::default());
        let (kept_heard, _kept) = counting(&dispatcher);
        let (dropped_heard, dropped) = counting(&dispatcher);

        dispatcher.announce();
        drop(dropped);
        dispatcher.announce();

        assert_eq!(kept_heard.load(Ordering::SeqCst), 2, "{DELIVERY_COUNT}");
        assert_eq!(dropped_heard.load(Ordering::SeqCst), 1, "{DELIVERY_COUNT}");
    }

    #[test]
    fn an_engine_off_with_nothing_active_is_kept() {
        let (_tmp, dir) = state_dir();
        let off = Decisions::new(DecisionsConfig::default(), &dir).unwrap();
        assert!(
            refresh(Some(&off), &dir, providers).is_none(),
            "{REBUILT_ANYWAY}"
        );
    }

    #[test]
    fn an_engine_on_the_active_endpoint_and_key_is_kept() {
        let (_tmp, dir) = state_dir();
        let running = active(&dir, FIRST_KEY);
        assert!(
            refresh(Some(&running), &dir, providers).is_none(),
            "{REBUILT_ANYWAY}"
        );
    }

    #[test_case(|dir| save_decision_credentials(dir, DECISION_PRESETS[0].name, SECOND_KEY).unwrap(), true; "a_new_key")]
    #[test_case(|dir| persist_active_decision_endpoint(dir, None).unwrap(), false; "decisions_turned_off")]
    fn a_change_of_what_is_active_switches_the_engine(change: fn(&StateDir), on: bool) {
        let (_tmp, dir) = state_dir();
        let running = active(&dir, FIRST_KEY);
        change(&dir);
        let switched = refresh(Some(&running), &dir, providers)
            .expect(NOT_SWITCHED)
            .unwrap();
        assert_eq!(switched.endpoint().is_some(), on, "{NOT_SWITCHED}");
        assert!(
            refresh(Some(&switched), &dir, providers).is_none(),
            "{REBUILT_ANYWAY}"
        );
    }

    #[test]
    fn an_adopted_engine_keeps_the_sessions_taint() {
        let (_tmp, dir) = state_dir();
        let session = SessionId::generate();
        let permissions = PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            PathBuf::from(CWD),
            Arc::default(),
        );
        let first = active(&dir, FIRST_KEY);
        first.adopt_into(&permissions, session);
        permissions.decisions().unwrap().mark_flagged();

        let off = Decisions::new(DecisionsConfig::default(), &dir).unwrap();
        off.adopt_into(&permissions, session);

        let adopted = permissions.decisions().unwrap();
        assert_eq!(adopted.session(), Some(session));
        assert_eq!(
            adopted.taint(),
            Taint {
                flagged: true,
                unscreened: false
            },
            "{TAINT_LOST}"
        );
    }
}
