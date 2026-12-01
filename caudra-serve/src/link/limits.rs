//! How a linked process holds its hubs to this machine's link limits. The
//! hub that manages the machine sets them, every other hub stays inside them,
//! and a machine no hub manages keeps its own, which `caudra link limits`
//! changes. A process builds its policy from the limits in force and its own
//! defaults, then follows the store, so a change from the hub, the command
//! line, or another process reaches it without a restart.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
/// How often a process that watches the files reads them anyway, for a pin
/// that lapses with no write and a filesystem that drops events.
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
    /// defaults. Fails on a root that does not resolve.
    pub(crate) fn policy(
        &self,
        limits: &LinkLimits,
        source: LimitsSource,
    ) -> Result<NodePolicy, NodeError> {
        limits.check()?;
        let replaced = self.replace_roots && source == LimitsSource::Own;
        let roots = match &limits.roots {
            Some(roots) if !replaced && !roots.is_empty() => roots,
            _ => &self.roots,
        };
        Ok(NodePolicy {
            roots: Arc::new(Roots::new(roots)?),
            allow_new_sessions: limits.allow_new_sessions.unwrap_or(self.allow_new_sessions),
            max_permission_mode: limits.permission_mode(),
            services: limits.served(),
        })
    }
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
        }
    }

    /// Brings the live policy to the limits in force, when it holds others.
    /// Reads the store and the pins, so async code calls it off the
    /// runtime's workers.
    pub(crate) fn apply(&self) -> Result<(), NodeError> {
        let stored = self.store.load()?;
        let managing = self.managers.managing()?;
        let (limits, source) = stored.in_force(managing.as_ref().map(|(hub, _)| hub.as_str()));
        let policy = self.defaults.policy(limits, source)?;
        if !same(&self.policy.snapshot().policy, &policy) {
            self.policy.set_policy(policy)?;
        }
        Ok(())
    }

    /// Applies the limits in force each time they may have changed, until
    /// `stop`: when the limits file or the pins change, or every second
    /// where neither can be watched. A change that does not apply leaves the
    /// policy as it was.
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
        let mut last_error = None;
        loop {
            tokio::select! {
                _ = reads.tick() => {}
                () = changed.notified() => {}
                () = stop.cancelled() => return,
            }
            if let Some(watch) = &mut watch {
                watch.sync(&directories);
            }
            let limits = self.clone();
            let error = match task::spawn_blocking(move || limits.apply()).await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(error) => Some(error.to_string()),
            };
            if error.is_some() && error != last_error {
                tracing::warn!(
                    error = error.as_deref(),
                    "the link limits did not apply, so the policy stays"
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
        let (limits, source) = stored.in_force(managing.as_ref().map(|(hub, _)| hub.as_str()));
        defaults.policy(limits, source)
    }
}

/// The services the limits in force let hubs reach on the machine whose
/// state's persistent root is `persistent`.
pub fn services_in_force(persistent: &Path) -> Result<BTreeSet<LinkService>, NodeError> {
    let root = persistent.canonicalize()?;
    let stored = LimitsStore::open(&root)?.load()?;
    let managing = HubTrust::open(&root)?.managing_hub(now_ms())?;
    Ok(stored
        .in_force(managing.as_ref().map(|(hub, _)| hub.as_str()))
        .0
        .served())
}

/// What `caudra link limits` prints: whose limits hold here, and each key.
pub fn limit_lines(store: &LinkStore) -> Result<String, NodeError> {
    let stored = store.limits()?.load()?;
    let managing = store.managers().managing()?;
    describe(store, &stored, managing.as_ref())
}

/// Changes this machine's own limits as `change` says, and answers what
/// `caudra link limits` prints. Refused while a hub manages the machine,
/// since that hub's limits hold.
pub fn change_limits(store: &LinkStore, change: LimitsChange) -> Result<String, NodeError> {
    if let Some((hub, _)) = store.managers().managing()? {
        return Err(NodeError::ManagedLimits(hub_label(store, &hub)?));
    }
    let limits = store.limits()?;
    let current = limits.load()?;
    let base = if change.reset {
        LinkLimits::default()
    } else {
        current.own.clone()
    };
    let roots = change
        .roots
        .map(|roots| {
            roots
                .iter()
                .map(|root| root.canonicalize())
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let own = LinkLimits {
        roots: roots.or(base.roots),
        allow_new_sessions: change.allow_new_sessions.or(base.allow_new_sessions),
        max_permission_mode: change.max_permission_mode.or(base.max_permission_mode),
        services: change.services.or(base.services),
    };
    let saved = limits.set_own(Some(current.revision), own)?;
    Ok(format!(
        "{CHANGED_LINE}\n{}",
        describe(store, &saved, None)?
    ))
}

fn describe(
    store: &LinkStore,
    stored: &StoredLimits,
    managing: Option<&(String, Enrollment)>,
) -> Result<String, NodeError> {
    let (limits, source) = stored.in_force(managing.map(|(hub, _)| hub.as_str()));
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
    use caudra_config::LinkService;
    use caudra_config::link_limits::{LimitsSource, LinkLimits};
    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::LimitDefaults;

    const LAUNCH: &str = "launch";
    const CONFIGURED: &str = "configured";
    const MISSING: &str = "missing";

    fn tree() -> TempDir {
        let temp = TempDir::new().unwrap();
        for directory in [LAUNCH, CONFIGURED] {
            std::fs::create_dir(temp.path().join(directory)).unwrap();
        }
        temp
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
            allow_new_sessions: false,
            roots: vec![at(LAUNCH)],
            replace_roots,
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
        let defaults = LimitDefaults {
            allow_new_sessions: true,
            roots: vec![temp.path().join(LAUNCH)],
            replace_roots: false,
        };

        let policy = defaults.policy(&limits, LimitsSource::Own).unwrap();

        assert_eq!(policy.allow_new_sessions, allow_new_sessions);
        assert_eq!(policy.max_permission_mode, mode);
        assert_eq!(policy.services.len(), services);
    }

    #[test]
    fn a_stored_root_that_does_not_resolve_is_refused() {
        let temp = tree();
        let defaults = LimitDefaults {
            allow_new_sessions: true,
            roots: vec![temp.path().join(LAUNCH)],
            replace_roots: false,
        };
        let limits = LinkLimits {
            roots: Some(vec![temp.path().join(MISSING)]),
            ..LinkLimits::default()
        };

        assert!(defaults.policy(&limits, LimitsSource::Own).is_err());
    }
}
