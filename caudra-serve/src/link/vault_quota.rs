//! The hub's own quota readings of the subscriptions its vault stores,
//! which `/api/hub-accounts` lists beside each node's reading and never adds
//! to them. A read of the list only shows what was read: `POST
//! /api/hub-accounts/refresh` asks the providers, and answers before they do.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_link::control::QuotaWindowReading;
use caudra_providers::AgentError;
use caudra_providers::accounts::{QUOTA_STALE, QuotaWindow};
use caudra_storage::auth::now_millis;
use serde::Serialize;
use tokio::task;

use super::hub_accounts::Assignment;
use crate::manage::accounts::AccountSource;

const FULL_PERCENT: f32 = 100.0;
const SIGN_IN_REFUSED_STATUSES: [u16; 2] = [401, 403];
pub(crate) const SIGN_IN_REFUSED: &str =
    "The provider refused the account's sign-in. Sign in to it again on this server.";
const UNREACHABLE: &str = "The provider could not be reached.";
const UNREADABLE: &str = "This server could not read the quota. See its log.";
/// What the log says of a failed read, which never quotes the provider's
/// answer: it may echo a credential or an account's email.
const NO_READING: &str = "no quota reading of a hub account";

/// What the hub last read of one stored subscription's quota.
#[derive(Debug, Clone)]
enum Outcome {
    Read {
        observed_at_ms: u64,
        windows: Vec<QuotaWindow>,
    },
    Unsupported,
    Failed {
        reason: String,
    },
}

#[derive(Default)]
struct Entry {
    reading: bool,
    last: Option<Outcome>,
}

/// The hub's readings, in memory only, and the refresh that renews them.
pub(crate) struct VaultQuota {
    source: Arc<dyn AccountSource>,
    entries: Mutex<BTreeMap<Assignment, Entry>>,
    refreshing: AtomicBool,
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
    },
    /// The provider reports no quota for the account.
    Unsupported,
    Failed {
        reason: String,
    },
}

impl VaultQuota {
    pub(crate) fn new(source: Arc<dyn AccountSource>) -> Self {
        Self {
            source,
            entries: Mutex::default(),
            refreshing: AtomicBool::new(false),
        }
    }

    /// The hub's reading of `account`, as it stands at `now_ms`.
    pub(crate) fn reading(&self, account: &Assignment, now_ms: u64) -> HubReading {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.get(account);
        HubReading {
            reading: entry.is_some_and(|entry| entry.reading),
            last: match entry.and_then(|entry| entry.last.as_ref()) {
                None => LastReading::NotRead,
                Some(Outcome::Read {
                    observed_at_ms,
                    windows,
                }) => LastReading::Read {
                    observed_at_ms: *observed_at_ms,
                    stale: Duration::from_millis(now_ms.saturating_sub(*observed_at_ms))
                        >= QUOTA_STALE,
                    windows: windows
                        .iter()
                        .map(|window| QuotaWindowReading {
                            label: window.kind.label(),
                            used_percent: FULL_PERCENT - window.left_percent(now_ms),
                            resets_at_ms: window.resets_at,
                        })
                        .collect(),
                },
                Some(Outcome::Unsupported) => LastReading::Unsupported,
                Some(Outcome::Failed { reason }) => LastReading::Failed {
                    reason: reason.clone(),
                },
            },
        }
    }

    /// Reads each of `subscriptions` off the workers, one after another,
    /// unless a refresh is still under way, and forgets the readings of
    /// accounts the vault no longer stores.
    pub(crate) fn refresh(self: Arc<Self>, subscriptions: Vec<Assignment>) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            entries.retain(|account, _| subscriptions.contains(account));
            for account in &subscriptions {
                entries.entry(account.clone()).or_default().reading = true;
            }
        }
        let refreshing = Refreshing(self);
        task::spawn_blocking(move || {
            for account in subscriptions {
                let outcome = refreshing.0.read(&account);
                let mut entries = refreshing
                    .0
                    .entries
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let entry = entries.entry(account).or_default();
                entry.reading = false;
                entry.last = Some(outcome);
            }
        });
    }

    fn read(&self, account: &Assignment) -> Outcome {
        match self
            .source
            .read_stored_quota(&account.provider, &account.account)
        {
            Ok(Some(windows)) if !windows.is_empty() => Outcome::Read {
                observed_at_ms: now_millis(),
                windows,
            },
            Ok(_) => Outcome::Unsupported,
            Err(error) => {
                tracing::warn!(
                    provider = %account.provider,
                    account = %account.account,
                    kind = error.kind(),
                    status = error.status(),
                    "{NO_READING}"
                );
                Outcome::Failed {
                    reason: failure_reason(&error),
                }
            }
        }
    }
}

/// Lets the next refresh start once this one ends, however it ends, and
/// clears what a refresh that ended early left marked as reading.
struct Refreshing(Arc<VaultQuota>);

impl Drop for Refreshing {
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

/// Why a read failed, in words that never quote the provider's answer.
fn failure_reason(error: &AgentError) -> String {
    match (error.status(), error) {
        (Some(status), _) if SIGN_IN_REFUSED_STATUSES.contains(&status) => {
            SIGN_IN_REFUSED.to_owned()
        }
        (Some(status), _) => format!("The provider answered with HTTP status {status}."),
        (
            None,
            AgentError::Timeout { .. }
            | AgentError::Http(_)
            | AgentError::HttpRequest(_)
            | AgentError::Io(_),
        ) => UNREACHABLE.to_owned(),
        (None, _) => UNREADABLE.to_owned(),
    }
}
