//! How a linked process holds its hubs to this machine's link limits. The
//! hub that manages the machine sets them, every other hub stays inside them,
//! and a machine no hub manages keeps its own, which `caudra link limits`
//! changes. A process builds its policy from the limits in force and its own
//! defaults, then follows the store, so a change from the hub, the command
//! line, or another process reaches it without a restart. Limits that do not
//! read leave hubs nothing to reach until they do, while management stays
//! open.

use std::collections::{BTreeSet, HashSet};
use std::future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_config::LinkService;
use caudra_config::link_limits::{
    ALLOW_NEW_SESSIONS_KEY, LimitsSource, LimitsStore, LinkLimits, MAX_PERMISSION_MODE_KEY,
    ROOTS_KEY, SERVICES_KEY, StoredLimits,
};
use caudra_files::fs::watch::{DirWatch, Heard};
use caudra_link::{Enrollment, HubTrust, LinkError};
use caudra_storage::sessions::PermissionMode;
use tokio::sync::Notify;
use tokio::task;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::dial::LinkStore;
use super::headless::{NodeError, NodePolicy};
use super::now_ms;
use super::policy::LiveNodePolicy;
use crate::manage::Managers;
use crate::roots::Roots;

/// How often a process reads the limits when it cannot watch their files.
const LIMITS_READ_EVERY: Duration = Duration::from_secs(1);
/// How often a process that watches the files reads them anyway, for a
/// filesystem that drops events.
const LIMITS_REREAD_EVERY: Duration = Duration::from_secs(30);
const OWN_LINE: &str = "No hub manages this machine, so its own link limits hold.";
const DEFAULT_ROOTS: &str = "the directory each process starts in";
const DEFAULT_NEW_SESSIONS: &str = "on for caudra node, off for the TUI";
const DEFAULT_SERVICES: &str = "every service";
const NO_SERVICES: &str = "none";
const LIST_SEPARATOR: &str = ", ";
const CHANGED_LINE: &str =
    "Saved this machine's link limits. Running processes apply them within a second.";

/// What a process's policy takes where the limits in force leave a key
/// unset.
#[derive(Clone, Debug)]
pub struct LimitDefaults {
    pub allow_new_sessions: bool,
    /// The directories hubs reach when the limits name none.
    pub roots: Vec<PathBuf>,
    /// Whether `roots` replace the ones the machine's own limits name, as
    /// `caudra node --root` does. The managing hub's roots still hold.
    pub replace_roots: bool,
}

/// What `caudra link limits` changes of this machine's own limits: each
/// key it names, after clearing every key first with `reset`.
#[derive(Clone, Debug, Default)]
pub struct LimitsChange {
    pub reset: bool,
    pub roots: Option<Vec<PathBuf>>,
    pub allow_new_sessions: Option<bool>,
    pub max_permission_mode: Option<PermissionMode>,
    pub services: Option<BTreeSet<LinkService>>,
}

/// The limits a linked process follows, and the live policy they set.
#[derive(Clone)]
pub(crate) struct NodeLimits {
    store: Arc<LimitsStore>,
    managers: Managers,
    defaults: Arc<LimitDefaults>,
    policy: LiveNodePolicy,
    /// The limits file and the pins, which together say what holds.
    files: Arc<[PathBuf]>,
    /// Numbers each read of the limits in the order it started.
    reads: Arc<AtomicU64>,
    /// The number of the read whose policy was published last. A read that
    /// started before it never replaces it.
    published: Arc<Mutex<u64>>,
}

/// What one read of the limits found, numbered in the order the reads
/// started.
pub(crate) struct Reading {
    number: u64,
    policy: Result<NodePolicy, NodeError>,
    /// When the managing hub's pin lapses, which changes the limits in
    /// force with no write.
    lapses_at: Option<u64>,
}

impl LimitsChange {
    /// Whether it names nothing to change, so the command only shows them.
    pub fn changes_nothing(&self) -> bool {
        !self.reset
            && self.roots.is_none()
            && self.allow_new_sessions.is_none()
            && self.max_permission_mode.is_none()
            && self.services.is_none()
    }
}

impl LimitDefaults {
    /// The policy `limits`, set by `source`, set for a process with these
    /// defaults. A root the limits name holds only while it resolves to
    /// itself, so neither a missing directory nor a symlink put in its way
    /// later widens it; with none left, hubs reach no directory. A default
    /// root that does not resolve is left out.
    pub(crate) fn policy(
        &self,
        limits: &LinkLimits,
        source: LimitsSource,
    ) -> Result<NodePolicy, NodeError> {
        limits.check()?;
        let replaced = self.replace_roots && source == LimitsSource::Own;
        let roots = match &limits.roots {
            Some(roots) if !replaced && !roots.is_empty() => roots
                .iter()
                .filter(|root| {
                    let holds = root.canonicalize().is_ok_and(|resolved| resolved == **root);
                    if !holds {
                        tracing::warn!(root = %root.display(), "a link limits root no longer resolves to itself, so hubs do not reach it");
                    }
                    holds
                })
                .cloned()
                .collect(),
            _ => self
                .roots
                .iter()
                .filter_map(|root| root.canonicalize().ok())
                .collect(),
        };
        Ok(NodePolicy {
            roots: Arc::new(Roots::resolved(roots)),
            allow_new_sessions: limits.allow_new_sessions.unwrap_or(self.allow_new_sessions),
            max_permission_mode: limits.permission_mode(),
            services: limits.served(),
        })
    }
}

/// What a process lets hubs do while its limits do not read: nothing.
pub(crate) fn closed_policy() -> NodePolicy {
    NodePolicy {
        roots: Arc::new(Roots::resolved(Vec::new())),
        allow_new_sessions: false,
        max_permission_mode: PermissionMode::Ask,
        services: BTreeSet::new(),
    }
}

/// `stored` as the hub that `managing` names, with its enrollment, finds
/// it: that hub's limits in its tenure, else the machine's own.
pub(crate) fn limits_in_force<'a>(
    stored: &'a StoredLimits,
    managing: Option<&(String, Enrollment)>,
) -> (&'a LinkLimits, LimitsSource) {
    let tenure = managing.map(|(hub, enrollment)| (hub.as_str(), enrollment.tenure().to_string()));
    stored.in_force(tenure.as_ref().map(|(hub, tenure)| (*hub, tenure.as_str())))
}

impl NodeLimits {
    pub(crate) fn new(
        store: LimitsStore,
        managers: Managers,
        defaults: LimitDefaults,
        policy: LiveNodePolicy,
        pins: &Path,
    ) -> Self {
        let files = Arc::from([store.path().to_owned(), pins.to_owned()]);
        Self {
            store: Arc::new(store),
            managers,
            defaults: Arc::new(defaults),
            policy,
            files,
            reads: Arc::default(),
            published: Arc::default(),
        }
    }

    /// Brings the live policy to the limits in force, or closes it to
    /// workloads when they do not read. Reads the store and the pins, so
    /// async code calls it off the runtime's workers.
    pub(crate) fn apply(&self) -> Result<(), NodeError> {
        self.publish(self.read())
    }

    /// Reads the limits in force and the policy they set.
    pub(crate) fn read(&self) -> Reading {
        let number = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let mut lapses_at = None;
        let policy = self
            .store
            .load()
            .map_err(NodeError::from)
            .and_then(|stored| {
                let managing = self.managers.managing()?;
                lapses_at = managing
                    .as_ref()
                    .and_then(|(_, enrollment)| enrollment.lapses_at());
                let (limits, source) = limits_in_force(&stored, managing.as_ref());
                self.defaults.policy(limits, source)
            });
        Reading {
            number,
            policy,
            lapses_at,
        }
    }

    /// Makes what `reading` found the live policy, the closed one when it
    /// found limits that do not read, unless a read that started after it
    /// was published first. Fails with why the limits did not read.
    pub(crate) fn publish(&self, reading: Reading) -> Result<(), NodeError> {
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if reading.number < *published {
            return Ok(());
        }
        *published = reading.number;
        let (policy, unread) = match reading.policy {
            Ok(policy) => (policy, None),
            Err(error) => (closed_policy(), Some(error)),
        };
        if !same(&self.policy.snapshot().policy, &policy) {
            self.policy.set_policy(policy)?;
        }
        unread.map_or(Ok(()), Err)
    }

    /// Applies the limits in force each time they may have changed, until
    /// `stop`: when the limits file or the pins change, when the managing
    /// hub's pin lapses, or every second where neither file can be watched.
    pub(crate) async fn follow(self, stop: CancellationToken) {
        let changed = Arc::new(Notify::new());
        let directories: HashSet<PathBuf> = self
            .files
            .iter()
            .filter_map(|file| file.parent().map(Path::to_path_buf))
            .collect();
        let mut watch = self.watch(Arc::clone(&changed), &directories);
        let mut reads = time::interval(match watch {
            Some(_) => LIMITS_REREAD_EVERY,
            None => LIMITS_READ_EVERY,
        });
        let mut lapses_at = None;
        let mut last_error = None;
        loop {
            tokio::select! {
                _ = reads.tick() => {}
                () = changed.notified() => {}
                () = until(lapses_at) => {}
                () = stop.cancelled() => return,
            }
            if let Some(watch) = &mut watch {
                watch.sync(&directories);
            }
            let limits = self.clone();
            let applied = task::spawn_blocking(move || {
                let reading = limits.read();
                let lapses_at = reading.lapses_at;
                (lapses_at, limits.publish(reading))
            })
            .await;
            let error = match applied {
                Ok((lapse, applied)) => {
                    lapses_at = lapse;
                    applied.err().map(|error| error.to_string())
                }
                Err(error) => Some(error.to_string()),
            };
            if error.is_some() && error != last_error {
                tracing::warn!(
                    error = error.as_deref(),
                    "the link limits did not read, so hubs reach nothing here until they do"
                );
            }
            last_error = error;
        }
    }

    /// Watches `directories` and wakes `changed` when one of the limits'
    /// files in them changes, or `None` when no watch places.
    fn watch(&self, changed: Arc<Notify>, directories: &HashSet<PathBuf>) -> Option<DirWatch> {
        let files = Arc::clone(&self.files);
        let mut watch = DirWatch::start(move |heard| match heard {
            Heard::Changed(path) if !files.iter().any(|file| file == path) => {}
            Heard::Changed(_) | Heard::Lost => changed.notify_one(),
        });
        let placed = watch.as_mut().is_some_and(|watch| watch.sync(directories));
        if !placed {
            tracing::warn!(
                files = ?self.files,
                "could not watch the link limits, so this process reads them every second"
            );
        }
        watch.filter(|_| placed)
    }
}

/// Returns at `at`, in milliseconds since the epoch, or never without it.
async fn until(at: Option<u64>) {
    match at {
        Some(at) => time::sleep(Duration::from_millis(at.saturating_sub(now_ms()))).await,
        None => future::pending().await,
    }
}

fn same(left: &NodePolicy, right: &NodePolicy) -> bool {
    left.allow_new_sessions == right.allow_new_sessions
        && left.max_permission_mode == right.max_permission_mode
        && left.services == right.services
        && left.roots.paths() == right.roots.paths()
}

impl LinkStore {
    /// The policy the limits in force set for a process with `defaults`.
    pub fn node_policy(&self, defaults: &LimitDefaults) -> Result<NodePolicy, NodeError> {
        let stored = self.limits()?.load()?;
        let managing = self.managers().managing()?;
        let (limits, source) = limits_in_force(&stored, managing.as_ref());
        defaults.policy(limits, source)
    }
}

/// The services the limits in force let hubs reach on the machine whose
/// state's persistent root is `persistent`.
pub fn services_in_force(persistent: &Path) -> Result<BTreeSet<LinkService>, NodeError> {
    let root = persistent.canonicalize()?;
    let stored = LimitsStore::open(&root)?.load()?;
    let managing = HubTrust::open(&root)?.managing_hub(now_ms())?;
    Ok(limits_in_force(&stored, managing.as_ref()).0.served())
}

/// What `caudra link limits` prints: whose limits hold here, and each key.
pub fn limit_lines(store: &LinkStore) -> Result<String, NodeError> {
    let stored = store.limits()?.load()?;
    let managing = store.managers().managing()?;
    describe(store, &stored, managing.as_ref())
}

/// Changes this machine's own limits as `change` says, and answers what
/// `caudra link limits` prints. Refused while a hub manages the machine,
/// since that hub's limits hold, and no hub starts managing it until the
/// change is saved.
pub fn change_limits(store: &LinkStore, change: LimitsChange) -> Result<String, NodeError> {
    let roots = change
        .roots
        .as_ref()
        .map(|roots| {
            roots
                .iter()
                .map(|root| root.canonicalize())
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let limits = store.limits()?;
    let managers = store.managers();
    let mut saved = None;
    let unmanaged = managers.while_unmanaged(&mut || {
        saved = Some(limits.load().and_then(|current| {
            let base = if change.reset {
                LinkLimits::default()
            } else {
                current.own
            };
            let own = LinkLimits {
                roots: roots.clone().or(base.roots),
                allow_new_sessions: change.allow_new_sessions.or(base.allow_new_sessions),
                max_permission_mode: change
                    .max_permission_mode
                    .clone()
                    .or(base.max_permission_mode),
                services: change.services.clone().or(base.services),
            };
            limits.set_own(Some(current.revision), own)
        }));
    })?;
    let Some(saved) = saved.filter(|_| unmanaged) else {
        let hub = managers.managing()?.map(|(hub, _)| hub).unwrap_or_default();
        return Err(NodeError::ManagedLimits(hub_label(store, &hub)?));
    };
    Ok(format!(
        "{CHANGED_LINE}\n{}",
        describe(store, &saved?, None)?
    ))
}

fn describe(
    store: &LinkStore,
    stored: &StoredLimits,
    managing: Option<&(String, Enrollment)>,
) -> Result<String, NodeError> {
    let (limits, source) = limits_in_force(stored, managing);
    let whose = match (source, managing) {
        (_, None) => OWN_LINE.to_owned(),
        (LimitsSource::Managed, Some((hub, _))) => format!(
            "Hub {} manages this machine and set its link limits.",
            hub_label(store, hub)?
        ),
        (LimitsSource::Own, Some((hub, _))) => format!(
            "Hub {} manages this machine and has not set its link limits, so this machine's own hold.",
            hub_label(store, hub)?
        ),
    };
    let listed = |items: Vec<String>| match items.is_empty() {
        true => NO_SERVICES.to_owned(),
        false => items.join(LIST_SEPARATOR),
    };
    let roots = limits
        .roots
        .as_ref()
        .filter(|roots| !roots.is_empty())
        .map_or_else(
            || DEFAULT_ROOTS.to_owned(),
            |roots| {
                listed(
                    roots
                        .iter()
                        .map(|root| root.display().to_string())
                        .collect(),
                )
            },
        );
    let new_sessions = limits.allow_new_sessions.map_or_else(
        || DEFAULT_NEW_SESSIONS.to_owned(),
        |allowed| allowed.to_string(),
    );
    let services = limits.services.as_ref().map_or_else(
        || DEFAULT_SERVICES.to_owned(),
        |services| {
            listed(
                services
                    .iter()
                    .map(|service| service.name().to_owned())
                    .collect(),
            )
        },
    );
    let mode = serde_json::to_value(limits.permission_mode())
        .ok()
        .and_then(|mode| mode.as_str().map(str::to_owned))
        .unwrap_or_default();
    Ok(format!(
        "{whose}\n{ROOTS_KEY}: {roots}\n{ALLOW_NEW_SESSIONS_KEY}: {new_sessions}\n\
         {MAX_PERMISSION_MODE_KEY}: {mode}\n{SERVICES_KEY}: {services}"
    ))
}

/// How `caudra link list` names the hub whose key has the fingerprint `hub`.
fn hub_label(store: &LinkStore, hub: &str) -> Result<String, LinkError> {
    Ok(store
        .pins()?
        .into_iter()
        .find(|pin| pin.identity.fingerprint().to_string() == hub)
        .map_or_else(
            || hub.to_owned(),
            |pin| format!("{} ({})", pin.label, pin.id),
        ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_config::LinkService;
    use caudra_config::link_limits::{
        HubLimits, LIMITS_FILE, LimitsSource, LimitsStore, LinkLimits,
    };
    use caudra_link::{AddressKind, HubPin, HubTrust, Management, NodeIdentity, TrustState};
    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{LimitDefaults, NodeLimits, closed_policy, limits_in_force};
    use crate::link::now_ms;
    use crate::link::policy::LiveNodePolicy;
    use crate::test_server::private_dir;

    const LAUNCH: &str = "launch";
    const CONFIGURED: &str = "configured";
    const MISSING: &str = "missing";
    const HUB: &str = "hub";
    const HUB_ADDRESS: &str = "https://localhost/link";
    const NOT_LIMITS: &str = "not link limits";

    fn tree() -> TempDir {
        let temp = TempDir::new().unwrap();
        for directory in [LAUNCH, CONFIGURED] {
            fs::create_dir(temp.path().join(directory)).unwrap();
        }
        temp
    }

    fn defaults(temp: &TempDir) -> LimitDefaults {
        LimitDefaults {
            allow_new_sessions: true,
            roots: vec![temp.path().join(LAUNCH)],
            replace_roots: false,
        }
    }

    fn rooted(roots: Vec<PathBuf>) -> LinkLimits {
        LinkLimits {
            roots: Some(roots),
            ..LinkLimits::default()
        }
    }

    #[test_case(None, false, LimitsSource::Own, LAUNCH ; "unset_roots_are_the_default")]
    #[test_case(Some(CONFIGURED), false, LimitsSource::Own, CONFIGURED ; "stored_roots_hold")]
    #[test_case(Some(CONFIGURED), true, LimitsSource::Own, LAUNCH ; "roots_from_the_command_line_replace_the_machines_own")]
    #[test_case(Some(CONFIGURED), true, LimitsSource::Managed, CONFIGURED ; "the_managing_hubs_roots_hold_over_the_command_line")]
    fn a_process_shares_the_stored_roots_or_its_own(
        stored: Option<&str>,
        replace_roots: bool,
        source: LimitsSource,
        shared: &str,
    ) {
        let temp = tree();
        let at = |name: &str| temp.path().join(name).canonicalize().unwrap();
        let defaults = LimitDefaults {
            replace_roots,
            ..defaults(&temp)
        };
        let limits = LinkLimits {
            roots: stored.map(|name| vec![at(name)]),
            ..LinkLimits::default()
        };

        let policy = defaults.policy(&limits, source).unwrap();

        assert_eq!(policy.roots.paths().into_owned(), vec![at(shared)]);
    }

    #[test_case(LinkLimits::default(), true, PermissionMode::Auto, LinkService::ALL.len() ; "defaults")]
    #[test_case(LinkLimits { allow_new_sessions: Some(false), max_permission_mode: Some(PermissionMode::Ask), services: Some([LinkService::Terminal].into()), ..LinkLimits::default() }, false, PermissionMode::Ask, 1 ; "set")]
    fn unset_keys_take_the_process_defaults(
        limits: LinkLimits,
        allow_new_sessions: bool,
        mode: PermissionMode,
        services: usize,
    ) {
        let temp = tree();

        let policy = defaults(&temp).policy(&limits, LimitsSource::Own).unwrap();

        assert_eq!(policy.allow_new_sessions, allow_new_sessions);
        assert_eq!(policy.max_permission_mode, mode);
        assert_eq!(policy.services.len(), services);
    }

    #[test]
    fn stored_roots_that_do_not_resolve_hold_nothing() {
        let temp = tree();
        let configured = temp.path().join(CONFIGURED).canonicalize().unwrap();

        let policy = defaults(&temp)
            .policy(
                &rooted(vec![temp.path().join(MISSING), configured.clone()]),
                LimitsSource::Own,
            )
            .unwrap();
        let none = defaults(&temp)
            .policy(&rooted(vec![temp.path().join(MISSING)]), LimitsSource::Own)
            .unwrap();

        assert_eq!(policy.roots.paths().into_owned(), vec![configured]);
        assert!(none.roots.paths().is_empty());
        assert!(!none.roots.holds(&temp.path().join(LAUNCH)));
    }

    #[cfg(unix)]
    #[test]
    fn a_root_a_symlink_replaced_never_widens() {
        let temp = tree();
        let configured = temp.path().join(CONFIGURED).canonicalize().unwrap();
        let limits = rooted(vec![configured.clone()]);
        fs::remove_dir(&configured).unwrap();
        symlink(temp.path(), &configured).unwrap();

        let policy = defaults(&temp).policy(&limits, LimitsSource::Own).unwrap();

        assert!(policy.roots.paths().is_empty());
        assert!(!policy.roots.holds(&temp.path().join(LAUNCH)));
    }

    /// A process's limits over a state directory, which `HubTrust` pins.
    struct Followed {
        state: TempDir,
        trust: Arc<HubTrust>,
        launch: TempDir,
        limits: NodeLimits,
        policy: LiveNodePolicy,
    }

    impl Followed {
        fn new() -> Self {
            let state = private_dir();
            let root = state.path().canonicalize().unwrap();
            let trust = Arc::new(HubTrust::open(&root).unwrap());
            let launch = tree();
            let defaults = defaults(&launch);
            let policy = LiveNodePolicy::new(closed_policy());
            let limits = NodeLimits::new(
                LimitsStore::open(&root).unwrap(),
                Arc::clone(&trust) as _,
                defaults,
                policy.clone(),
                trust.path(),
            );
            Self {
                state,
                trust,
                launch,
                limits,
                policy,
            }
        }

        fn store(&self) -> LimitsStore {
            LimitsStore::open(&self.state.path().canonicalize().unwrap()).unwrap()
        }

        fn services(&self) -> BTreeSet<LinkService> {
            self.policy.snapshot().policy.services.clone()
        }
    }

    fn serving(services: &[LinkService]) -> LinkLimits {
        LinkLimits {
            services: Some(services.iter().copied().collect()),
            ..LinkLimits::default()
        }
    }

    fn managing_pin() -> HubPin {
        HubPin {
            id: HUB.to_owned(),
            url: HUB_ADDRESS.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: HUB.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Management::Managing,
        }
    }

    #[test]
    fn a_read_that_started_first_never_replaces_a_later_one() {
        let followed = Followed::new();
        followed
            .store()
            .set_own(None, serving(&LinkService::ALL))
            .unwrap();
        let stalled = followed.limits.read();
        followed
            .store()
            .set_own(None, serving(&[LinkService::Workbench]))
            .unwrap();
        followed.limits.apply().unwrap();

        followed.limits.publish(stalled).unwrap();

        assert_eq!(followed.services(), [LinkService::Workbench].into());
    }

    #[test]
    fn limits_that_do_not_read_close_the_policy_to_workloads() {
        let followed = Followed::new();
        followed.limits.apply().unwrap();
        assert_eq!(followed.services().len(), LinkService::ALL.len());
        fs::write(followed.state.path().join(LIMITS_FILE), NOT_LIMITS).unwrap();

        assert!(followed.limits.apply().is_err());

        let policy = followed.policy.snapshot().policy.clone();
        assert!(policy.services.is_empty());
        assert!(!policy.allow_new_sessions);
        assert!(!policy.roots.holds(&followed.launch.path().join(LAUNCH)));
    }

    #[test]
    fn pairing_the_managing_hub_again_never_brings_back_its_limits() {
        let followed = Followed::new();
        let pin = managing_pin();
        followed.trust.save(&pin).unwrap();
        let (hub, enrollment) = followed.trust.managing_hub(now_ms()).unwrap().unwrap();
        let store = followed.store();
        store
            .set_managed(
                None,
                HubLimits {
                    hub,
                    tenure: enrollment.tenure().to_string(),
                    limits: serving(&[LinkService::Workbench]),
                },
            )
            .unwrap();
        followed.limits.apply().unwrap();
        assert_eq!(followed.services(), [LinkService::Workbench].into());

        followed.trust.remove(HUB).unwrap();
        followed.trust.save(&pin).unwrap();
        followed.limits.apply().unwrap();

        let managing = followed.trust.managing_hub(now_ms()).unwrap();
        assert_eq!(
            limits_in_force(&store.load().unwrap(), managing.as_ref()).1,
            LimitsSource::Own
        );
        assert_eq!(followed.services().len(), LinkService::ALL.len());
    }
}
