//! A node's end of hub accounts. Each paired hub tells the node which of
//! its accounts it may use, which the node keeps in `link/hub-accounts.json`
//! with no secret, so they stay listed while the hub is unreachable. What a
//! hub lends lives in memory only, ends with the link it came over, and is
//! asked for again over the next one. [`HubLeases`] is the process's
//! [`HubCredentials`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use caudra_link::LinkError;
use caudra_link::control::{
    Control, HubAccount, HubAccountKind as WireKind, LeaseGrant, LeaseOutcome, LeasedSecret,
    Message, QuotaWindowReading,
};
use caudra_link::identity::random_id;
use caudra_providers::AgentError;
use caudra_providers::accounts::hub::{HubAccountKind, HubAssignment, HubCredentials, Lease};
use caudra_providers::accounts::invalidate;
use caudra_storage::accounts::{AccountName, StoredAccountHealth};
use caudra_storage::auth::OAuthTokens;
use caudra_storage::private_file::PrivateFile;
use serde::{Deserialize, Serialize};

/// The first version of the file.
pub(crate) const HUB_LEASES_VERSION: u32 = 1;
const HUB_LEASES_FILE: &str = "link/hub-accounts.json";
const HUB_LEASES_LIMIT: usize = 256 * 1024;
/// How long a request for a lease waits for the hub's answer.
const LEASE_TIMEOUT: Duration = Duration::from_secs(20);
const WINDOW_SCOPE_SEPARATOR: char = ' ';
const REFRESH_THREAD: &str = "hub-accounts";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    /// Each paired hub's accounts, by the hub's id.
    hubs: BTreeMap<String, Vec<HubAccount>>,
}

/// Who waits for the answer to one lease request.
struct Asked {
    hub: String,
    provider: String,
    account: String,
    waiter: Option<SyncSender<LeaseOutcome>>,
}

#[derive(Default)]
struct Leasing {
    assigned: BTreeMap<String, Vec<HubAccount>>,
    /// The link each hub is linked over now, by a token its end names.
    links: HashMap<String, (u64, Control)>,
    next_link: u64,
    asked: HashMap<String, Asked>,
    held: HashMap<(String, String, String), Lease>,
}

pub(crate) struct HubLeases {
    file: PrivateFile,
    leasing: Mutex<Leasing>,
}

/// Ends the node's use of a link once the code that heard it stops, however
/// it stops.
pub(super) struct LinkedHub<'a> {
    leases: &'a HubLeases,
    hub: String,
    token: u64,
}

impl Drop for LinkedHub<'_> {
    fn drop(&mut self) {
        self.leases.unlinked(&self.hub, self.token);
    }
}

impl HubLeases {
    /// Opens the list the node keeps under the state's persistent root, an
    /// empty one when it cannot be read.
    pub(crate) fn open(root: &Path) -> Result<Self, LinkError> {
        let file = PrivateFile::new(root.join(HUB_LEASES_FILE), HUB_LEASES_LIMIT)?;
        let assigned = match file.load() {
            Ok(snapshot) => snapshot
                .data
                .as_deref()
                .and_then(|data| serde_json::from_slice::<Stored>(data).ok())
                .filter(|stored| stored.version == HUB_LEASES_VERSION)
                .map(|stored| stored.hubs)
                .unwrap_or_default(),
            Err(error) => {
                tracing::warn!(%error, "could not read which hub accounts this node may use");
                BTreeMap::new()
            }
        };
        Ok(Self {
            file,
            leasing: Mutex::new(Leasing {
                assigned,
                ..Leasing::default()
            }),
        })
    }

    fn leasing(&self) -> MutexGuard<'_, Leasing> {
        self.leasing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `control` as the way to `hub` until the returned guard drops.
    pub(super) fn linked(&self, hub: &str, control: Control) -> LinkedHub<'_> {
        let mut leasing = self.leasing();
        leasing.next_link += 1;
        let token = leasing.next_link;
        leasing.links.insert(hub.to_owned(), (token, control));
        LinkedHub {
            leases: self,
            hub: hub.to_owned(),
            token,
        }
    }

    /// Drops what `hub` lent once the link `token` names ended, unless
    /// another link took its place, and fails every request still waiting.
    fn unlinked(&self, hub: &str, token: u64) {
        let providers = {
            let mut leasing = self.leasing();
            if leasing
                .links
                .get(hub)
                .is_none_or(|(held, _)| *held != token)
            {
                return;
            }
            leasing.links.remove(hub);
            leasing.asked.retain(|_, asked| asked.hub != hub);
            take_held(&mut leasing, |(lender, ..)| lender == hub)
        };
        refresh_pools(providers);
    }

    /// Keeps the accounts `hub` lets the node use, and drops what it lent
    /// for any other, then asks for a lease of each.
    pub(super) fn told(&self, hub: &str, accounts: Vec<HubAccount>) {
        let (providers, control) = {
            let mut leasing = self.leasing();
            let mut providers = take_held(&mut leasing, |(lender, provider, account)| {
                lender == hub
                    && !accounts
                        .iter()
                        .any(|kept| &kept.provider == provider && &kept.account == account)
            });
            providers.extend(accounts.iter().map(|account| account.provider.clone()));
            providers.extend(
                leasing
                    .assigned
                    .get(hub)
                    .into_iter()
                    .flatten()
                    .map(|account| account.provider.clone()),
            );
            if accounts.is_empty() {
                leasing.assigned.remove(hub);
            } else {
                leasing.assigned.insert(hub.to_owned(), accounts.clone());
            }
            let stored = Stored {
                version: HUB_LEASES_VERSION,
                hubs: leasing.assigned.clone(),
            };
            if let Err(error) = self.save(&stored) {
                tracing::warn!(%hub, %error, "could not keep which hub accounts this node may use");
            }
            (
                providers,
                leasing.links.get(hub).map(|(_, control)| control.clone()),
            )
        };
        refresh_pools(providers);
        let Some(control) = control else {
            return;
        };
        for account in accounts {
            if let Err(error) = self.ask(
                hub,
                &control,
                &account.provider,
                &account.account,
                None,
                None,
            ) {
                tracing::debug!(%hub, %error, "could not ask a hub for a lease");
            }
        }
    }

    fn save(&self, stored: &Stored) -> Result<(), LinkError> {
        let bytes = serde_json::to_vec(stored)?;
        let snapshot = self.file.load()?;
        self.file
            .compare_exchange(&snapshot.revision, Some(&bytes))?;
        Ok(())
    }

    /// Takes the hub's answer to request `request`, keeping a lease only
    /// for an account the node may still use.
    pub(super) fn answered(&self, request: &str, outcome: LeaseOutcome) {
        let provider = {
            let mut leasing = self.leasing();
            let Some(asked) = leasing.asked.remove(request) else {
                return;
            };
            let still_assigned = leasing.assigned.get(&asked.hub).is_some_and(|accounts| {
                accounts
                    .iter()
                    .any(|held| held.provider == asked.provider && held.account == asked.account)
            });
            if let (LeaseOutcome::Granted { grant }, true) = (&outcome, still_assigned) {
                leasing.held.insert(
                    (
                        asked.hub.clone(),
                        asked.provider.clone(),
                        asked.account.clone(),
                    ),
                    lease(grant.clone()),
                );
            }
            if let Some(waiter) = asked.waiter {
                let _ = waiter.try_send(outcome);
            }
            asked.provider
        };
        refresh_pools(HashSet::from([provider]));
    }

    /// Drops what `hub` lent for `provider`'s `account`.
    pub(super) fn revoked(&self, hub: &str, provider: &str, account: &str) {
        let providers = take_held(&mut self.leasing(), |held| {
            held == &(hub.to_owned(), provider.to_owned(), account.to_owned())
        });
        refresh_pools(providers);
    }

    /// Sends a lease request over `control`, answered through `waiter`
    /// when one waits.
    fn ask(
        &self,
        hub: &str,
        control: &Control,
        provider: &str,
        account: &str,
        rejected: Option<&str>,
        waiter: Option<SyncSender<LeaseOutcome>>,
    ) -> Result<String, LinkError> {
        let request = random_id()?;
        let key = request.to_string();
        self.leasing().asked.insert(
            key.clone(),
            Asked {
                hub: hub.to_owned(),
                provider: provider.to_owned(),
                account: account.to_owned(),
                waiter,
            },
        );
        let sent = control.send(Message::LeaseRequest {
            request,
            provider: provider.to_owned(),
            account: account.to_owned(),
            rejected: rejected.map(LeasedSecret::new),
        });
        if let Err(error) = sent {
            self.leasing().asked.remove(&key);
            return Err(error);
        }
        Ok(key)
    }

    fn control(&self, hub: &str) -> Option<Control> {
        self.leasing()
            .links
            .get(hub)
            .map(|(_, control)| control.clone())
    }
}

/// Drops each lease `drops` picks, answering the providers they were for.
fn take_held(
    leasing: &mut Leasing,
    drops: impl Fn(&(String, String, String)) -> bool,
) -> HashSet<String> {
    let mut providers = HashSet::new();
    leasing.held.retain(|key, _| {
        let dropped = drops(key);
        if dropped {
            providers.insert(key.1.clone());
        }
        !dropped
    });
    providers
}

/// Makes each provider's pool read the hub accounts again, off the
/// caller's thread since it reads storage, and with or without a runtime,
/// as a link's end may come while the runtime stops.
fn refresh_pools(providers: HashSet<String>) {
    if providers.is_empty() {
        return;
    }
    let spawned = thread::Builder::new()
        .name(REFRESH_THREAD.to_owned())
        .spawn(move || {
            for provider in providers {
                invalidate(Some(&provider));
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not refresh the account pools after a hub account changed");
    }
}

fn lease(grant: LeaseGrant) -> Lease {
    match grant {
        LeaseGrant::Access {
            access,
            expires_ms,
            account_id,
        } => Lease::Access(OAuthTokens {
            access: access.expose().to_owned(),
            refresh: String::new(),
            expires: expires_ms,
            account_id,
        }),
        LeaseGrant::ApiKey { key, host } => Lease::ApiKey {
            key: key.expose().to_owned(),
            host,
        },
    }
}

fn unreachable(hub: &str) -> AgentError {
    AgentError::Config {
        message: format!("hub {hub} is unreachable"),
    }
}

impl HubCredentials for HubLeases {
    fn assigned(&self) -> Vec<HubAssignment> {
        self.leasing()
            .assigned
            .iter()
            .flat_map(|(hub, accounts)| {
                accounts.iter().filter_map(|account| {
                    Some(HubAssignment {
                        hub: hub.clone(),
                        provider: account.provider.clone(),
                        account: AccountName::new(account.account.as_str()).ok()?,
                        kind: match account.kind {
                            WireKind::Subscription => HubAccountKind::Subscription,
                            WireKind::ApiKey => HubAccountKind::ApiKey,
                        },
                    })
                })
            })
            .collect()
    }

    fn held(&self, hub: &str, provider: &str, account: &AccountName) -> Option<Lease> {
        self.leasing()
            .held
            .get(&(hub.to_owned(), provider.to_owned(), account.to_string()))
            .cloned()
    }

    fn lease(
        &self,
        hub: &str,
        provider: &str,
        account: &AccountName,
        rejected: Option<&str>,
    ) -> Result<Lease, AgentError> {
        let control = self.control(hub).ok_or_else(|| unreachable(hub))?;
        let (waiter, answer) = mpsc::sync_channel(1);
        let request = self
            .ask(
                hub,
                &control,
                provider,
                account.as_str(),
                rejected,
                Some(waiter),
            )
            .map_err(|_| unreachable(hub))?;
        let outcome = answer.recv_timeout(LEASE_TIMEOUT).map_err(|_| {
            self.leasing().asked.remove(&request);
            unreachable(hub)
        })?;
        match outcome {
            LeaseOutcome::Granted { grant } => Ok(lease(grant)),
            LeaseOutcome::Refused { code } => Err(AgentError::api(
                401,
                format!("hub {hub} refused to lend {provider} account {account}: {code}"),
            )),
        }
    }

    fn report_quota(
        &self,
        hub: &str,
        provider: &str,
        account: &AccountName,
        reading: &StoredAccountHealth,
    ) {
        let Some(control) = self.control(hub) else {
            return;
        };
        let windows = reading
            .windows
            .iter()
            .map(|window| QuotaWindowReading {
                label: match &window.scope {
                    Some(scope) => format!("{}{WINDOW_SCOPE_SEPARATOR}{scope}", window.kind),
                    None => window.kind.clone(),
                },
                used_percent: window.used_percent,
                resets_at_ms: window.resets_at,
            })
            .collect();
        let sent = control.send(Message::QuotaReading {
            provider: provider.to_owned(),
            account: account.to_string(),
            observed_at_ms: reading.observed_at,
            windows,
        });
        if let Err(error) = sent {
            tracing::debug!(%hub, %error, "could not tell a hub a quota reading");
        }
    }
}
