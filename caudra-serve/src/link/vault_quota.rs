//! The hub's own quota readings of the subscriptions its vault stores,
//! which `/api/hub-provider-accounts` lists beside each node's reading and never adds
//! to them. A read of the list only shows what was read: `POST
//! /api/hub-provider accounts/refresh` asks the providers, and answers before they do.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Not;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_link::control::QuotaWindowReading;
use caudra_providers::provider_accounts::{QUOTA_STALE, QuotaWindow, ResolvedProviderAccount};
use caudra_providers::{AgentError, ProviderUsage, UsageLimit};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{ProviderAccountId, load_provider_account};
use serde::Serialize;

use super::hub_provider_accounts::Assignment;
use crate::Access;
use crate::manage::provider_accounts::{PoolSource, reading_due};

const FULL_PERCENT: f32 = 100.0;
const SIGN_IN_REFUSED_STATUSES: [u16; 2] = [401, 403];
pub(crate) const SIGN_IN_REFUSED: &str =
    "The provider refused the account's sign-in. Sign in to it again on this server.";
const UNREACHABLE: &str = "The provider could not be reached.";
const UNREADABLE: &str = "This server could not read the quota. See its log.";
const NOT_STORED: &str = "This server no longer stores the provider account.";
/// What the log says of a failed read, which never quotes the provider's
/// answer: it may echo a credential or a provider account's email.
const NO_READING: &str = "no quota reading of a hub provider account";
const ASK_WITHIN: Duration = Duration::from_secs(10);
const REPORT_WITHIN: Duration = Duration::from_secs(20);

/// How long a refresh waits on the nodes it asks.
#[derive(Debug, Clone)]
pub(crate) struct NodeDeadlines {
    /// For a node to start reading, after which the hub stops waiting.
    pub ask: Duration,
    /// From the request, for every node that started to report a reading,
    /// while the list says the refresh is under way.
    pub report: Duration,
}

impl Default for NodeDeadlines {
    fn default() -> Self {
        Self {
            ask: ASK_WITHIN,
            report: REPORT_WITHIN,
        }
    }
}

#[cfg(test)]
pub(crate) fn node_deadlines(access: &Access) -> NodeDeadlines {
    access.node_deadlines.clone().unwrap_or_default()
}

#[cfg(not(test))]
pub(crate) fn node_deadlines(_: &Access) -> NodeDeadlines {
    NodeDeadlines::default()
}

/// What the hub last read of one stored subscription's quota.
#[derive(Debug, Clone)]
enum Outcome {
    Read {
        observed_at_ms: u64,
        windows: Vec<QuotaWindow>,
        notes: Vec<QuotaNote>,
    },
    Unsupported,
    Failed(Failure),
}

/// Why a read brought no quota.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct Failure {
    /// In words that never quote the provider's answer.
    pub reason: String,
    /// Signing in to the provider account again is what mends it.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub sign_in_refused: bool,
}

impl Failure {
    fn because(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            sign_in_refused: false,
        }
    }
}

impl Outcome {
    /// What the provider reported at `observed_at_ms`: its refilling windows,
    /// and the lines beside them, such as a credit balance.
    fn of(usage: ProviderUsage, observed_at_ms: u64) -> Self {
        let windows: Vec<QuotaWindow> = usage
            .limits
            .iter()
            .filter_map(UsageLimit::quota_window)
            .collect();
        let notes: Vec<QuotaNote> = usage
            .limits
            .into_iter()
            .filter(|limit| limit.window.is_none())
            .filter_map(|limit| {
                Some(QuotaNote {
                    detail: limit.detail?,
                    label: limit.label,
                })
            })
            .collect();
        if windows.is_empty() && notes.is_empty() {
            Self::Unsupported
        } else {
            Self::Read {
                observed_at_ms,
                windows,
                notes,
            }
        }
    }
}

/// A line of a reading that is no refilling window, such as a credit
/// balance, which switching never reads.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct QuotaNote {
    pub label: String,
    pub detail: String,
}

#[derive(Default)]
struct Entry {
    reading: bool,
    last: Option<Outcome>,
}

impl Entry {
    /// When the provider last reported windows, in Unix milliseconds, 0 for
    /// never: a failure or a provider account with no quota leaves the next refresh
    /// free to ask again.
    fn read_at_ms(&self) -> u64 {
        match &self.last {
            Some(Outcome::Read { observed_at_ms, .. }) => *observed_at_ms,
            _ => 0,
        }
    }
}

/// The hub's readings, in memory only, and the refresh that renews them.
pub(crate) struct VaultQuota {
    source: Arc<dyn PoolSource>,
    entries: Mutex<BTreeMap<Assignment, Entry>>,
    refreshing: AtomicBool,
    pub deadlines: NodeDeadlines,
}

/// A stored subscription's hub reading, as the list shows it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
pub(crate) struct HubReading {
    /// A read is under way.
    pub reading: bool,
    #[serde(flatten)]
    pub last: LastReading,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, PartialEq))]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum LastReading {
    NotRead,
    Read {
        /// Unix milliseconds.
        observed_at_ms: u64,
        /// Older than the router lets a reading get before it asks again.
        stale: bool,
        windows: Vec<QuotaWindowReading>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<QuotaNote>,
    },
    /// The provider reports no quota for the provider account.
    Unsupported,
    Failed(Failure),
}

impl VaultQuota {
    pub(crate) fn new(source: Arc<dyn PoolSource>, deadlines: NodeDeadlines) -> Self {
        Self {
            source,
            entries: Mutex::default(),
            refreshing: AtomicBool::new(false),
            deadlines,
        }
    }

    /// The hub's reading of `provider_account`, as it stands at `now_ms`.
    pub(crate) fn reading(&self, provider_account: &Assignment, now_ms: u64) -> HubReading {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.get(provider_account);
        HubReading {
            reading: entry.is_some_and(|entry| entry.reading),
            last: match entry.and_then(|entry| entry.last.as_ref()) {
                None => LastReading::NotRead,
                Some(Outcome::Read {
                    observed_at_ms,
                    windows,
                    notes,
                }) => LastReading::Read {
                    observed_at_ms: *observed_at_ms,
                    stale: Duration::from_millis(now_ms.saturating_sub(*observed_at_ms))
                        >= QUOTA_STALE,
                    windows: windows
                        .iter()
                        .map(|window| QuotaWindowReading {
                            config_name: window.kind.config_name().map(str::to_owned),
                            model_scope: window.kind.model_scope().map(str::to_owned),
                            label: window.kind.label(),
                            used_percent: FULL_PERCENT - window.left_percent(now_ms),
                            resets_at_ms: window.resets_at,
                        })
                        .collect(),
                    notes: notes.clone(),
                },
                Some(Outcome::Unsupported) => LastReading::Unsupported,
                Some(Outcome::Failed(failure)) => LastReading::Failed(failure.clone()),
            },
        }
    }

    /// Whether a refresh holds the claim, from before it lists the vault
    /// until its last read ends and the last node it asked answered.
    pub(crate) fn refreshing(&self) -> bool {
        self.refreshing.load(Ordering::Acquire)
    }

    /// The one refresh that may run, or `None` while another holds it.
    pub(crate) fn claim(self: &Arc<Self>) -> Option<Refresh> {
        (!self.refreshing.swap(true, Ordering::AcqRel)).then(|| Refresh(Arc::clone(self)))
    }

    fn read(&self, store: &StateDir, assignment: &Assignment) -> Outcome {
        let id = ProviderAccountId::new(&assignment.provider, assignment.provider_account.clone());
        let provider_account = match load_provider_account(store, &id) {
            Ok(Some(stored)) => ResolvedProviderAccount::stored_at(store.clone(), id, stored),
            Ok(None) => {
                return Outcome::Failed(Failure::because(NOT_STORED));
            }
            Err(error) => {
                tracing::warn!(
                    provider = %assignment.provider,
                    provider_account = %assignment.provider_account,
                    %error,
                    "{NO_READING}"
                );
                return Outcome::Failed(Failure::because(UNREADABLE));
            }
        };
        match self.source.read_vault_quota(&provider_account) {
            Ok(Some(usage)) => Outcome::of(usage, now_millis()),
            Ok(None) => Outcome::Unsupported,
            Err(error) => {
                tracing::warn!(
                    provider = %assignment.provider,
                    provider_account = %assignment.provider_account,
                    kind = error.kind(),
                    status = error.status(),
                    "{NO_READING}"
                );
                Outcome::Failed(Failure::from(&error))
            }
        }
    }
}

/// The claim of the one refresh under way, which its read of the vault and
/// its asks of the nodes share. Dropping it, however the refresh ends, lets
/// the next one start and clears what it left marked as reading.
pub(crate) struct Refresh(Arc<VaultQuota>);

impl Refresh {
    /// Reads each of `subscriptions` whose reading is [`reading_due`] as the
    /// provider account store at `store` holds it, one after another, and forgets the
    /// readings of provider accounts it no longer stores. Blocks until the providers
    /// answer.
    pub(crate) fn run(&self, store: &StateDir, subscriptions: Vec<Assignment>) {
        let due: Vec<Assignment> = {
            let kept: BTreeSet<&Assignment> = subscriptions.iter().collect();
            let mut entries = self
                .0
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            entries.retain(|provider_account, _| kept.contains(provider_account));
            let now_ms = now_millis();
            subscriptions
                .into_iter()
                .filter(|provider_account| {
                    let entry = entries.entry(provider_account.clone()).or_default();
                    entry.reading = reading_due(entry.read_at_ms(), now_ms);
                    entry.reading
                })
                .collect()
        };
        for provider_account in due {
            let outcome = self.0.read(store, &provider_account);
            let mut entries = self
                .0
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = entries.entry(provider_account).or_default();
            entry.reading = false;
            entry.last = Some(outcome);
        }
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        for entry in self
            .0
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values_mut()
        {
            entry.reading = false;
        }
        self.0.refreshing.store(false, Ordering::Release);
    }
}

impl From<&AgentError> for Failure {
    fn from(error: &AgentError) -> Self {
        match (error.status(), error) {
            (Some(status), _) if SIGN_IN_REFUSED_STATUSES.contains(&status) => Self {
                reason: SIGN_IN_REFUSED.to_owned(),
                sign_in_refused: true,
            },
            (Some(status), _) => {
                Self::because(format!("The provider answered with HTTP status {status}."))
            }
            (
                None,
                AgentError::Timeout { .. }
                | AgentError::Http(_)
                | AgentError::HttpRequest(_)
                | AgentError::Io(_),
            ) => Self::because(UNREACHABLE),
            (None, _) => Self::because(UNREADABLE),
        }
    }
}
