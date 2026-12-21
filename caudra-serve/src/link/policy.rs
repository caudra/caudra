use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use caudra_config::LinkService;
use caudra_link::CloseCode;
use caudra_link::control::{Counter, Policy};
use tokio::sync::watch;
use tokio::task::{self, JoinHandle};

use super::headless::NodePolicy;
use crate::roots::Roots;

const FIRST_REVISION: Counter = Counter(1);
const REVISION_EXHAUSTED: &str = "linked policy revision is exhausted";
pub(crate) const PAUSED: &str = "Remote control is paused in this process";
pub(crate) const POLICY_CHANGED: &str = "policy changed";
const DIRECTORY_REMOVED: &str = "directory is outside the shared roots";

/// The folders the TUIs linked to this process lend it, by the link that
/// lends them. Never stored.
#[derive(Clone, Debug, Default)]
pub(crate) struct LentRoots(BTreeMap<u64, Vec<PathBuf>>);

impl LentRoots {
    /// Takes `roots` in place of what `lender` lent before. False when it
    /// lent them already.
    pub(crate) fn lend(&mut self, lender: u64, roots: Vec<PathBuf>) -> bool {
        let changed = self.0.get(&lender) != Some(&roots);
        self.0.insert(lender, roots);
        changed
    }

    /// False when `lender` lent nothing.
    pub(crate) fn withdraw(&mut self, lender: u64) -> bool {
        self.0.remove(&lender).is_some()
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.values().flatten()
    }
}

/// A linked worktree in this node's own checkout directory, with the main
/// checkout of its repository, both resolved.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CheckoutRoot {
    pub main: PathBuf,
    pub root: PathBuf,
}

/// The folders among `roots`, as a policy names them, that exist, resolved.
pub(crate) fn canonical_roots(roots: &[String]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| PathBuf::from(root).canonicalize().ok())
        .collect()
}

#[derive(Clone, Debug)]
pub struct PolicySnapshot {
    pub policy: NodePolicy,
    pub paused: bool,
    pub enabled: bool,
    lent_roots: LentRoots,
    checkout_roots: Vec<CheckoutRoot>,
    pub revision: Counter,
    disabled_at: Counter,
}

impl PolicySnapshot {
    /// The folders a hub's sessions may work in: the policy's roots, then
    /// the node's own worktrees of the repositories inside them.
    pub fn session_roots(&self) -> Vec<PathBuf> {
        let base = self.policy.roots.paths();
        let held = |path: &Path| base.iter().any(|root| path.starts_with(root));
        let mut roots = base.to_vec();
        for checkout in &self.checkout_roots {
            if held(&checkout.main) && !held(&checkout.root) {
                roots.push(checkout.root.clone());
            }
        }
        roots
    }

    /// The folders hubs reach: those of [`Self::session_roots`], then those
    /// lent to the node.
    pub(crate) fn roots(&self) -> Vec<PathBuf> {
        let mut roots = self.session_roots();
        for root in self.lent_roots.paths() {
            if !roots.contains(root) {
                roots.push(root.clone());
            }
        }
        roots
    }

    pub(crate) fn reaches(&self, path: &Path) -> bool {
        Roots::resolved(self.roots()).holds(path)
    }

    pub(crate) fn wire(&self) -> Policy {
        Policy {
            revision: self.revision,
            allow_new_sessions: self.policy.allow_new_sessions,
            roots: self
                .roots()
                .iter()
                .map(|root| root.display().to_string())
                .collect(),
            max_permission_mode: serde_json::to_value(&self.policy.max_permission_mode)
                .ok()
                .and_then(|mode| mode.as_str().map(str::to_owned))
                .unwrap_or_default(),
            services: self
                .policy
                .services
                .iter()
                .map(|service| service.name().to_owned())
                .collect(),
            scopes: BTreeSet::new(),
            paused: self.paused || !self.enabled,
        }
    }

    fn refusal(&self, service: LinkService, host_cwd: Option<&Path>) -> Option<String> {
        if !self.enabled {
            Some(CloseCode::LinkDisabled.websocket_reason().to_owned())
        } else if self.paused {
            Some(PAUSED.to_owned())
        } else if !self.policy.services.contains(&service) {
            Some(format!("{} {}", crate::node::NOT_SERVED, service.name()))
        } else if host_cwd.is_some_and(|cwd| !self.reaches(cwd)) {
            Some(DIRECTORY_REMOVED.to_owned())
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
pub struct LiveNodePolicy(Arc<LivePolicy>);

#[derive(Debug)]
struct LivePolicy {
    snapshot: watch::Sender<Arc<PolicySnapshot>>,
    channels: Mutex<Vec<ChannelScope>>,
}

#[derive(Debug)]
struct ChannelScope {
    service: LinkService,
    host_cwd: Option<PathBuf>,
    refusal: Weak<watch::Sender<Option<String>>>,
}

pub(crate) struct ChannelPolicy(Arc<watch::Sender<Option<String>>>);

#[derive(Clone)]
pub(crate) struct PolicyAdmission(pub Counter);

tokio::task_local! {
    static ADMITTED: Admitted;
}

/// The policy one HTTP request was admitted under. Every check the request
/// makes reads it, so a change while the request runs never splits it
/// between two policies; channels it upgrades to follow the live policy.
#[derive(Clone)]
pub(crate) struct Admitted {
    source: Weak<LivePolicy>,
    snapshot: Arc<PolicySnapshot>,
}

impl Admitted {
    pub(crate) fn snapshot(&self) -> &Arc<PolicySnapshot> {
        &self.snapshot
    }

    /// Runs `request` with this snapshot in effect.
    pub(crate) async fn scope<F: Future>(self, request: F) -> F::Output {
        ADMITTED.scope(self, request).await
    }
}

/// [`task::spawn_blocking`] that keeps the calling request's admitted policy
/// in effect for `work`.
pub(crate) fn spawn_blocking<R: Send + 'static>(
    work: impl FnOnce() -> R + Send + 'static,
) -> JoinHandle<R> {
    let admitted = ADMITTED.try_with(Admitted::clone).ok();
    task::spawn_blocking(move || match admitted {
        Some(admitted) => ADMITTED.sync_scope(admitted, work),
        None => work(),
    })
}

/// [`task::spawn`] that keeps the calling request's admitted policy in effect for `work`, which
/// runs to its end even when the request is dropped.
pub(crate) fn spawn<F>(work: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let admitted = ADMITTED.try_with(Admitted::clone).ok();
    task::spawn(async move {
        match admitted {
            Some(admitted) => ADMITTED.scope(admitted, work).await,
            None => work.await,
        }
    })
}

impl ChannelPolicy {
    pub(crate) async fn revoked(&self) -> String {
        let mut changes = self.0.subscribe();
        loop {
            if let Some(reason) = changes.borrow_and_update().clone() {
                return reason;
            }
            if changes.changed().await.is_err() {
                return format!("{POLICY_CHANGED}: {PAUSED}");
            }
        }
    }
}

impl LiveNodePolicy {
    pub fn new(policy: NodePolicy) -> Self {
        let policy = NodePolicy {
            roots: Arc::new(policy.roots.snapshot()),
            ..policy
        };
        Self(Arc::new(LivePolicy {
            snapshot: watch::channel(Arc::new(PolicySnapshot {
                policy,
                paused: false,
                enabled: true,
                lent_roots: LentRoots::default(),
                checkout_roots: Vec::new(),
                revision: FIRST_REVISION,
                disabled_at: Counter(0),
            }))
            .0,
            channels: Mutex::default(),
        }))
    }

    /// The latest policy.
    pub fn snapshot(&self) -> Arc<PolicySnapshot> {
        Arc::clone(&self.0.snapshot.borrow())
    }

    /// The policy the running HTTP request was admitted under, else the
    /// latest.
    pub fn in_effect(&self) -> Arc<PolicySnapshot> {
        ADMITTED
            .try_with(|admitted| {
                ptr::eq(admitted.source.as_ptr(), Arc::as_ptr(&self.0))
                    .then(|| Arc::clone(&admitted.snapshot))
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| self.snapshot())
    }

    pub(crate) fn admit(&self) -> Admitted {
        Admitted {
            source: Arc::downgrade(&self.0),
            snapshot: self.snapshot(),
        }
    }

    pub fn update(&self, policy: NodePolicy, paused: bool) -> io::Result<()> {
        let policy = NodePolicy {
            roots: Arc::new(Roots::new(&policy.roots.paths())?),
            ..policy
        };
        self.change(|current| PolicySnapshot {
            policy,
            paused,
            ..current.clone()
        })
    }

    /// Replaces what the policy lets hubs do, keeping whether it is paused
    /// or off.
    pub(crate) fn set_policy(&self, policy: NodePolicy) -> io::Result<()> {
        let policy = NodePolicy {
            roots: Arc::new(policy.roots.snapshot()),
            ..policy
        };
        self.change(|current| PolicySnapshot {
            policy,
            ..current.clone()
        })
    }

    pub fn set_paused(&self, paused: bool) -> io::Result<()> {
        self.change(|current| PolicySnapshot {
            paused,
            ..current.clone()
        })
    }

    pub fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        self.change(|current| PolicySnapshot {
            enabled,
            ..current.clone()
        })
    }

    /// Lets hubs reach `roots` too, in place of what `lender` lent before.
    #[cfg(unix)]
    pub(crate) fn lend_roots(&self, lender: u64, roots: Vec<PathBuf>) -> io::Result<()> {
        self.relend(|lent| {
            lent.lend(lender, roots);
        })
    }

    /// Takes back what `lender` lent. Channels hubs opened under it stay
    /// open: its folders were never the user's narrowing.
    #[cfg(unix)]
    pub(crate) fn withdraw_roots(&self, lender: u64) -> io::Result<()> {
        self.relend(|lent| {
            lent.withdraw(lender);
        })
    }

    #[cfg(unix)]
    fn relend(&self, edit: impl FnOnce(&mut LentRoots)) -> io::Result<()> {
        self.publish(
            |current| {
                let mut edited = current.clone();
                edit(&mut edited.lent_roots);
                edited
            },
            false,
        )
    }

    /// Lets hubs reach `checkouts`, the node's own worktrees, in place of
    /// those before, each while the policy's roots hold its main checkout.
    /// False when they were the same. A channel in a worktree that left
    /// closes.
    pub(crate) fn set_checkout_roots(&self, mut checkouts: Vec<CheckoutRoot>) -> io::Result<bool> {
        checkouts.sort();
        checkouts.dedup();
        if self.snapshot().checkout_roots == checkouts {
            return Ok(false);
        }
        self.change(|current| PolicySnapshot {
            checkout_roots: checkouts,
            ..current.clone()
        })
        .map(|()| true)
    }

    fn change(&self, edit: impl FnOnce(&PolicySnapshot) -> PolicySnapshot) -> io::Result<()> {
        self.publish(edit, true)
    }

    /// Raises the revision with `edit` applied, and with `recheck` closes
    /// each open channel the edited policy refuses.
    fn publish(
        &self,
        edit: impl FnOnce(&PolicySnapshot) -> PolicySnapshot,
        recheck: bool,
    ) -> io::Result<()> {
        let mut result = Ok(());
        let mut channels = self
            .0
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.0.snapshot.send_if_modified(|current| {
            let Some(revision) = current.revision.0.checked_add(1) else {
                result = Err(io::Error::other(REVISION_EXHAUSTED));
                return false;
            };
            let edited = edit(current);
            let disabled_at = if current.enabled && !edited.enabled {
                Counter(revision)
            } else {
                current.disabled_at
            };
            *current = Arc::new(PolicySnapshot {
                revision: Counter(revision),
                disabled_at,
                ..edited
            });
            if !recheck {
                return true;
            }
            channels.retain(|scope| {
                let Some(refusal) = scope.refusal.upgrade() else {
                    return false;
                };
                if let Some(reason) = current.refusal(scope.service, scope.host_cwd.as_deref()) {
                    let reason = if current.enabled {
                        format!("{POLICY_CHANGED}: {reason}")
                    } else {
                        reason
                    };
                    refusal.send_replace(Some(reason));
                    return false;
                }
                true
            });
            true
        });
        result
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Arc<PolicySnapshot>> {
        self.0.snapshot.subscribe()
    }

    pub(crate) async fn enabled(&self) {
        let _ = self.subscribe().wait_for(|snapshot| snapshot.enabled).await;
    }

    #[cfg(unix)]
    pub(crate) async fn disabled(&self) {
        let _ = self
            .subscribe()
            .wait_for(|snapshot| !snapshot.enabled)
            .await;
    }

    pub(crate) async fn disabled_since(&self, admitted: Counter) {
        let _ = self
            .subscribe()
            .wait_for(|snapshot| !snapshot.enabled || snapshot.disabled_at.0 > admitted.0)
            .await;
    }

    pub(crate) fn channel(
        &self,
        service: LinkService,
        host_cwd: Option<&Path>,
        admitted: PolicyAdmission,
    ) -> ChannelPolicy {
        let mut channels = self
            .0
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = self.snapshot();
        let reason = current.refusal(service, host_cwd).map(|reason| {
            if current.enabled {
                format!("{POLICY_CHANGED}: {reason}")
            } else {
                reason
            }
        });
        if current.revision != admitted.0 && reason.is_some() {
            tracing::debug!(
                admitted_revision = admitted.0.0,
                current_revision = current.revision.0,
                service = service.name(),
                "a policy change refused an in-flight channel upgrade"
            );
        }
        let refused = reason.is_some();
        let refusal = Arc::new(watch::channel(reason).0);
        if !refused {
            channels.retain(|scope| scope.refusal.strong_count() > 0);
            channels.push(ChannelScope {
                service,
                host_cwd: host_cwd.map(Path::to_owned),
                refusal: Arc::downgrade(&refusal),
            });
        }
        ChannelPolicy(refusal)
    }
}

impl From<NodePolicy> for LiveNodePolicy {
    fn from(policy: NodePolicy) -> Self {
        Self::new(policy)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use caudra_config::LinkService;
    use caudra_link::control::Counter;
    use caudra_storage::sessions::PermissionMode;
    use futures_util::FutureExt;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ChannelPolicy, CheckoutRoot, DIRECTORY_REMOVED, LiveNodePolicy, PAUSED, POLICY_CHANGED,
        PolicyAdmission,
    };
    use crate::link::NodePolicy;
    use crate::node::NOT_SERVED;
    use crate::roots::Roots;

    const INSIDE: &str = "inside";
    const OUTSIDE: &str = "outside";
    const WORKTREE: &str = "worktree";
    #[cfg(unix)]
    const LENDER: u64 = 7;

    /// A root holding a main checkout's folder, a worktree's folder and
    /// another folder, each resolved, as `(root, main, worktree, other)`.
    fn checkout_tree() -> (TempDir, PathBuf, PathBuf, PathBuf) {
        let root = TempDir::new().unwrap();
        let [main, worktree, other] = [INSIDE, WORKTREE, OUTSIDE].map(|name| {
            let path = root.path().join(name);
            fs::create_dir(&path).unwrap();
            path.canonicalize().unwrap()
        });
        (root, main, worktree, other)
    }

    fn open_channel(source: &LiveNodePolicy, service: LinkService, cwd: &Path) -> ChannelPolicy {
        source.channel(
            service,
            Some(cwd),
            PolicyAdmission(source.snapshot().revision),
        )
    }

    fn policy(root: &Path) -> NodePolicy {
        NodePolicy {
            roots: Arc::new(Roots::new(&[root.to_owned()]).unwrap()),
            services: [LinkService::Terminal, LinkService::Browser].into(),
            max_permission_mode: PermissionMode::Auto,
            allow_new_sessions: false,
        }
    }

    #[test]
    fn a_policy_update_replaces_the_local_snapshot_and_live_roots_together() {
        let root = TempDir::new().unwrap();
        let inside = root.path().join(INSIDE);
        fs::create_dir(&inside).unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        let roots = Roots::live(source.clone());
        let before = source.snapshot();
        let mut changes = source.subscribe();
        let mut next = policy(&inside);
        next.allow_new_sessions = true;
        next.max_permission_mode = PermissionMode::Ask;
        next.services = [LinkService::Browser].into();

        source.update(next, true).unwrap();

        let current = changes.borrow_and_update().clone();
        assert_eq!(current.revision, Counter(before.revision.0 + 1));
        assert!(current.paused);
        assert_eq!(
            current.wire().services,
            [LinkService::Browser.name().to_owned()].into()
        );
        assert!(current.wire().allow_new_sessions);
        assert_eq!(current.policy.max_permission_mode, PermissionMode::Ask);
        assert!(roots.holds(&inside));
        assert!(!roots.holds(root.path()));
        assert!(before.policy.roots.holds(root.path()));
    }

    #[test_case(LinkService::Terminal; "terminal")]
    #[test_case(LinkService::Browser; "browser")]
    fn widening_and_unrelated_changes_preserve_upgraded_channels(service: LinkService) {
        let root = TempDir::new().unwrap();
        let inside = root.path().join(INSIDE);
        fs::create_dir(&inside).unwrap();
        let source = LiveNodePolicy::from(policy(&inside));
        let channel = open_channel(&source, service, &inside);
        let mut wider = policy(root.path());
        wider.allow_new_sessions = true;
        wider.max_permission_mode = PermissionMode::Ask;
        wider.services = [service].into();

        source.update(wider, false).unwrap();

        assert!(channel.revoked().now_or_never().is_none());
    }

    #[test_case(LinkService::Terminal; "terminal")]
    #[test_case(LinkService::Browser; "browser")]
    fn removing_a_channels_service_latches_its_refusal_even_after_restoring_it(
        service: LinkService,
    ) {
        let root = TempDir::new().unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        let channel = open_channel(&source, service, root.path());
        let mut narrowed = policy(root.path());
        narrowed.services.retain(|offered| offered != &service);

        source.update(narrowed, false).unwrap();
        source.update(policy(root.path()), false).unwrap();

        assert_eq!(
            channel.revoked().now_or_never(),
            Some(format!("{POLICY_CHANGED}: {NOT_SERVED} {}", service.name()))
        );
        assert!(
            open_channel(&source, service, root.path())
                .revoked()
                .now_or_never()
                .is_none()
        );
    }

    #[test_case(LinkService::Terminal; "terminal")]
    #[test_case(LinkService::Browser; "browser")]
    fn a_channel_outside_new_roots_closes_but_one_still_inside_stays_open(service: LinkService) {
        let root = TempDir::new().unwrap();
        let inside = root.path().join(INSIDE);
        let outside = root.path().join(OUTSIDE);
        fs::create_dir(&inside).unwrap();
        fs::create_dir(&outside).unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        let retained = open_channel(&source, service, &inside);
        let removed = open_channel(&source, service, &outside);

        source.update(policy(&inside), false).unwrap();

        assert!(retained.revoked().now_or_never().is_none());
        assert_eq!(
            removed.revoked().now_or_never(),
            Some(format!("{POLICY_CHANGED}: {DIRECTORY_REMOVED}"))
        );
    }

    #[test]
    fn a_guest_channel_survives_root_changes_but_not_terminal_revocation() {
        let root = TempDir::new().unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        let guest = source.channel(
            LinkService::Terminal,
            None,
            PolicyAdmission(source.snapshot().revision),
        );
        let mut next = policy(root.path());
        next.roots = Arc::new(Roots::new(&[]).unwrap());
        source.update(next.clone(), false).unwrap();
        assert!(guest.revoked().now_or_never().is_none());

        next.services.remove(&LinkService::Terminal);
        source.update(next, false).unwrap();
        assert_eq!(
            guest.revoked().now_or_never(),
            Some(format!(
                "{POLICY_CHANGED}: {NOT_SERVED} {}",
                LinkService::Terminal.name()
            ))
        );
    }

    #[test]
    fn pause_then_resume_cannot_keep_an_old_channel_alive() {
        let root = TempDir::new().unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        let channel = open_channel(&source, LinkService::Terminal, root.path());

        source.set_paused(true).unwrap();
        let refused = open_channel(&source, LinkService::Browser, root.path());
        source.set_paused(false).unwrap();

        for channel in [channel, refused] {
            assert_eq!(
                channel.revoked().now_or_never(),
                Some(format!("{POLICY_CHANGED}: {PAUSED}"))
            );
        }
    }

    #[test]
    fn closed_channels_leave_no_registry_entries_on_the_next_open() {
        let root = TempDir::new().unwrap();
        let source = LiveNodePolicy::from(policy(root.path()));
        drop(open_channel(&source, LinkService::Terminal, root.path()));
        let _open = open_channel(&source, LinkService::Browser, root.path());
        assert_eq!(source.0.channels.lock().unwrap().len(), 1);
    }

    #[test_case(LinkService::Terminal; "terminal")]
    #[test_case(LinkService::Browser; "browser")]
    fn an_upgrade_registered_after_retirement_rechecks_its_admission_revision(
        service: LinkService,
    ) {
        let root = TempDir::new().unwrap();
        for (roots, services, paused, reason) in [
            (
                Roots::new(&[]).unwrap(),
                LinkService::ALL.into(),
                false,
                DIRECTORY_REMOVED.to_owned(),
            ),
            (
                Roots::new(&[root.path().to_owned()]).unwrap(),
                Default::default(),
                false,
                format!("{NOT_SERVED} {}", service.name()),
            ),
            (
                Roots::new(&[root.path().to_owned()]).unwrap(),
                LinkService::ALL.into(),
                true,
                PAUSED.to_owned(),
            ),
        ] {
            let source = LiveNodePolicy::from(policy(root.path()));
            let admitted = PolicyAdmission(source.snapshot().revision);

            source
                .update(
                    NodePolicy {
                        roots: Arc::new(roots),
                        services,
                        ..policy(root.path())
                    },
                    paused,
                )
                .unwrap();
            let late = source.channel(service, Some(root.path()), admitted);

            assert_eq!(
                late.revoked().now_or_never(),
                Some(format!("{POLICY_CHANGED}: {reason}"))
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lent_roots_reach_hubs_until_withdrawn_and_leave_open_channels_open() {
        let root = TempDir::new().unwrap();
        let own = root.path().join(INSIDE);
        let lent = root.path().join(OUTSIDE);
        fs::create_dir(&own).unwrap();
        fs::create_dir(&lent).unwrap();
        let lent = lent.canonicalize().unwrap();
        let source = LiveNodePolicy::from(policy(&own));

        source.lend_roots(LENDER, vec![lent.clone()]).unwrap();
        let widened = source.snapshot();
        let channel = open_channel(&source, LinkService::Terminal, &lent);
        source.withdraw_roots(LENDER).unwrap();
        let withdrawn = source.snapshot();

        assert!(widened.wire().roots.contains(&lent.display().to_string()));
        assert_eq!(widened.refusal(LinkService::Terminal, Some(&lent)), None);
        assert!(
            withdrawn
                .wire()
                .roots
                .iter()
                .all(|root| *root != lent.display().to_string())
        );
        assert_eq!(
            withdrawn.refusal(LinkService::Terminal, Some(&lent)),
            Some(DIRECTORY_REMOVED.to_owned())
        );
        assert!(withdrawn.revision.0 > widened.revision.0);
        assert!(channel.revoked().now_or_never().is_none());
    }

    #[test]
    fn an_own_worktree_of_a_repository_in_the_roots_reaches_hubs_until_it_goes() {
        let (_root, main, worktree, _) = checkout_tree();
        let source = LiveNodePolicy::from(policy(&main));
        let checkout = CheckoutRoot {
            main,
            root: worktree.clone(),
        };

        let admitted = source.set_checkout_roots(vec![checkout.clone()]).unwrap();
        let widened = source.snapshot();
        let readmitted = source.set_checkout_roots(vec![checkout]).unwrap();
        let channel = open_channel(&source, LinkService::Terminal, &worktree);
        source.set_checkout_roots(Vec::new()).unwrap();

        assert!(admitted);
        assert!(!readmitted);
        assert_eq!(source.snapshot().revision.0, widened.revision.0 + 1);
        assert!(widened.session_roots().contains(&worktree));
        assert!(
            widened
                .wire()
                .roots
                .contains(&worktree.display().to_string())
        );
        assert_eq!(
            widened.refusal(LinkService::Terminal, Some(&worktree)),
            None
        );
        assert_eq!(
            channel.revoked().now_or_never(),
            Some(format!("{POLICY_CHANGED}: {DIRECTORY_REMOVED}"))
        );
    }

    #[test]
    fn an_own_worktree_of_a_repository_the_roots_leave_out_reaches_no_hub() {
        let (_root, main, worktree, other) = checkout_tree();
        let source = LiveNodePolicy::from(policy(&main));
        source
            .set_checkout_roots(vec![CheckoutRoot {
                main,
                root: worktree.clone(),
            }])
            .unwrap();
        let channel = open_channel(&source, LinkService::Terminal, &worktree);

        source.update(policy(&other), false).unwrap();

        let narrowed = source.snapshot();
        assert!(!narrowed.session_roots().contains(&worktree));
        assert!(!narrowed.reaches(&worktree));
        assert_eq!(
            channel.revoked().now_or_never(),
            Some(format!("{POLICY_CHANGED}: {DIRECTORY_REMOVED}"))
        );
    }
}
