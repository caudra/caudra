//! A node's end of hub accounts. The hub that manages the node tells it
//! which of its accounts it may use, which the node keeps in
//! `link/hub-accounts.json` with no secret and bound to that hub's tenure,
//! so they stay listed while the hub is unreachable and go once another hub
//! manages the node. What a hub lends lives in memory only, for at most
//! [`LEASE_TERM`], ends with the link it came over, and is asked for again
//! over the next one. [`HubLeases`] is the process's [`HubCredentials`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use caudra_config::providers::Protocol;
use caudra_link::LinkError;
use caudra_link::control::{
    Control, HubAccount, HubAccountKind as WireKind, HubProvider, LeaseGrant, LeaseOutcome,
    LeasedSecret, MAX_HUB_PROVIDERS, Message, QuotaWindowReading, REFUSED_PROTOCOL, REFUSED_TAKEN,
    REFUSED_TOO_MANY, RefusedProvider,
};
use caudra_link::identity::{Locator, random_id};
use caudra_providers::AgentError;
use caudra_providers::accounts::hub::{
    CustomProvider, HubAccountKind, HubAssignment, HubCredentials, Lease, define_hub_providers,
    names_own_provider,
};
use caudra_providers::accounts::invalidate;
use caudra_storage::accounts::{AccountName, StoredAccountHealth};
use caudra_storage::auth::{OAuthTokens, now_millis};
use caudra_storage::private_file::PrivateFile;
use serde::{Deserialize, Serialize};

use super::hub_accounts::LEASE_BUSY;
use crate::manage::Managers;

/// The first version of the file.
pub(crate) const HUB_LEASES_VERSION: u32 = 1;
const HUB_LEASES_FILE: &str = "link/hub-accounts.json";
const HUB_LEASES_LIMIT: usize = 256 * 1024;
/// How long a request for a lease waits for the hub's answer.
const LEASE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a node holds what a hub lent before it must ask again, however
/// long the provider would take the credential.
pub(super) const LEASE_TERM: Duration = Duration::from_secs(15 * 60);
/// How long before its term ends a held lease is asked for again.
const RENEW_BEFORE: Duration = Duration::from_secs(5 * 60);
/// How often a link checks the terms of what its hub lent.
pub(super) const TERMS_CHECKED_EVERY: Duration = Duration::from_secs(30);
/// The code a request gets once what it asked for was withdrawn, or its
/// link ended, before the hub answered.
pub(crate) const LEASE_WITHDRAWN: &str = "withdrawn";
/// What a request the hub was too busy to answer fails with, which a
/// provider retries.
const BUSY_STATUS: u16 = 503;
const WINDOW_SCOPE_SEPARATOR: char = ' ';
const REFRESH_THREAD: &str = "hub-accounts";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    /// The managing hub's accounts, by the hub's id.
    hubs: BTreeMap<String, Told>,
}

/// What a hub told while it managed this node in the tenure `tenure`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Told {
    tenure: Locator,
    accounts: Vec<HubAccount>,
}

type Key = (String, String, String);

/// Who waits for the answer to one lease request, and what it was asked
/// under: the link it went over and the hub's withdrawals so far.
struct Asked {
    hub: String,
    provider: String,
    account: String,
    link: u64,
    generation: u64,
    waiter: Option<SyncSender<LeaseOutcome>>,
}

struct Held {
    lease: Lease,
    /// Unix milliseconds, when the node stops using it.
    until_ms: u64,
}

#[derive(Default)]
struct Leasing {
    assigned: BTreeMap<String, Told>,
    /// The link each hub is linked over now, by a token its end names.
    links: HashMap<String, (u64, Control)>,
    next_link: u64,
    /// Moves for a hub each time it withdraws an account, so no answer to
    /// a request asked before reaches a caller or the pool.
    generations: HashMap<String, u64>,
    asked: HashMap<String, Asked>,
    held: HashMap<Key, Held>,
    /// The hub whose provider definitions this process holds, in memory
    /// only, while it lists accounts of theirs, and their slugs, whose
    /// accounts the file never keeps either.
    defined: Option<(String, HashSet<String>)>,
}

impl Leasing {
    fn generation(&self, hub: &str) -> u64 {
        self.generations.get(hub).copied().unwrap_or_default()
    }

    fn allows(&self, hub: &str, provider: &str, account: &str) -> bool {
        self.assigned.get(hub).is_some_and(|told| {
            told.accounts
                .iter()
                .any(|held| held.provider == provider && held.account == account)
        })
    }

    /// Withdraws whatever `hub` lent or was asked for that `drops` picks,
    /// failing each request still waiting, and answers the providers whose
    /// pools change.
    fn withdraw(&mut self, hub: &str, drops: impl Fn(&str, &str) -> bool) -> HashSet<String> {
        *self.generations.entry(hub.to_owned()).or_default() += 1;
        self.asked.retain(|_, asked| {
            let dropped = asked.hub == hub && drops(&asked.provider, &asked.account);
            if dropped && let Some(waiter) = &asked.waiter {
                let _ = waiter.try_send(withdrawn());
            }
            !dropped
        });
        take_held(self, |(lender, provider, account)| {
            lender == hub && drops(provider, account)
        })
    }

    /// Withdraws whatever any hub lent or was asked for.
    fn withdraw_all(&mut self) -> HashSet<String> {
        let hubs: HashSet<String> = self
            .held
            .keys()
            .map(|(hub, _, _)| hub.clone())
            .chain(self.asked.values().map(|asked| asked.hub.clone()))
            .collect();
        hubs.iter()
            .flat_map(|hub| self.withdraw(hub, |_, _| true))
            .collect()
    }

    fn defined_by(&self, hub: &str) -> bool {
        self.defined
            .as_ref()
            .is_some_and(|(defining, _)| defining == hub)
    }

    /// Whether `hub` told its accounts in `tenure`.
    fn told_in(&self, hub: &str, tenure: &Locator) -> bool {
        self.assigned
            .get(hub)
            .is_some_and(|told| told.tenure == *tenure)
    }
}

pub(crate) struct HubLeases {
    file: PrivateFile,
    managers: Managers,
    leasing: Mutex<Leasing>,
}

/// Ends the node's use of a link once the code that heard it stops, however
/// it stops, and takes the hub's answers over that link only.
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

impl LinkedHub<'_> {
    /// Takes the hub's answer to request `request`.
    pub(super) fn answered(&self, request: &str, outcome: LeaseOutcome) {
        self.leases
            .answered(&self.hub, self.token, request, outcome, now_millis());
    }

    /// Asks again for each lease whose term ends soon, and drops each whose
    /// term ended.
    pub(super) fn renew(&self) {
        self.leases.renew(&self.hub, now_millis());
    }
}

impl HubLeases {
    /// Opens the list the node keeps under the state's persistent root, an
    /// empty one when it cannot be read, keeping only what the hub that
    /// manages the node now told in its current tenure.
    pub(crate) fn open(root: &Path, managers: Managers) -> Result<Self, LinkError> {
        let file = PrivateFile::new(root.join(HUB_LEASES_FILE), HUB_LEASES_LIMIT)?;
        let mut assigned = match file.load() {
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
        let current = managing(&managers).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read which hub manages this node");
            None
        });
        assigned.retain(|hub, told| current.as_ref() == Some(&(hub.clone(), told.tenure.clone())));
        Ok(Self {
            file,
            managers,
            leasing: Mutex::new(Leasing {
                assigned,
                ..Leasing::default()
            }),
        })
    }

    fn leasing(&self) -> MutexGuard<'_, Leasing> {
        self.leasing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tenure in which `hub` manages this node now, `None` when it
    /// does not or the pins cannot be read, which confirms no tenure.
    fn tenure(&self, hub: &str) -> Option<Locator> {
        match managing(&self.managers) {
            Ok(managing) => managing
                .filter(|(managing, _)| managing == hub)
                .map(|(_, tenure)| tenure),
            Err(error) => {
                tracing::warn!(%hub, %error, "could not read which hub manages this node");
                None
            }
        }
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
            leasing.withdraw(hub, |_, _| true)
        };
        refresh_pools(providers);
    }

    /// Keeps the accounts `hub` lets the node use while it manages the
    /// node in `told_in`, the tenure it told them for, and the definitions
    /// of the hub's providers those accounts belong to, and drops what it
    /// lent for any other, then asks for a lease of each it does not hold.
    /// A hub that does not manage the node in that tenure, as far as the
    /// node can confirm under the same lock that publishes the list, is
    /// heard as listing none.
    pub(super) fn told(
        &self,
        hub: &str,
        told_in: Option<Locator>,
        accounts: Vec<HubAccount>,
        defined: Vec<HubProvider>,
    ) {
        let told_definitions = !defined.is_empty();
        let (taken, refused) = screen(defined);
        let (providers, control, asking, answer) = {
            let mut leasing = self.leasing();
            let tenure = self
                .tenure(hub)
                .filter(|tenure| told_in.as_ref() == Some(tenure));
            let (accounts, mut taken, refused) = if tenure.is_some() {
                (accounts, taken, refused)
            } else {
                if !accounts.is_empty() || told_definitions {
                    tracing::warn!(%hub, "ignored hub accounts told outside the hub's current management of this node");
                }
                (Vec::new(), Vec::new(), Vec::new())
            };
            for refusal in &refused {
                tracing::warn!(%hub, provider = %refusal.slug, code = %refusal.code, "refused a provider the hub defined");
            }
            let accounts: Vec<HubAccount> = accounts
                .into_iter()
                .filter(|account| {
                    let defined = taken
                        .iter()
                        .any(|provider| provider.slug == account.provider);
                    let refused = refused
                        .iter()
                        .any(|refusal| refusal.slug == account.provider);
                    !refused && (defined || account.kind != WireKind::Keyless)
                })
                .collect();
            taken.retain(|provider| {
                accounts
                    .iter()
                    .any(|account| account.provider == provider.slug)
            });
            let mut providers = HashSet::new();
            if !taken.is_empty() || leasing.defined_by(hub) {
                leasing.defined = (!taken.is_empty()).then(|| {
                    let slugs = taken.iter().map(|provider| provider.slug.clone());
                    (hub.to_owned(), slugs.collect())
                });
                providers.extend(define_hub_providers(taken));
            }
            let kept = |provider: &str, account: &str| {
                accounts
                    .iter()
                    .any(|kept| kept.provider == provider && kept.account == account)
            };
            providers.extend(leasing.withdraw(hub, |provider, account| !kept(provider, account)));
            providers.extend(accounts.iter().map(|account| account.provider.clone()));
            providers.extend(
                leasing
                    .assigned
                    .get(hub)
                    .into_iter()
                    .flat_map(|told| &told.accounts)
                    .map(|account| account.provider.clone()),
            );
            let answer = (tenure.is_some() && told_definitions).then_some(refused);
            match tenure {
                Some(tenure) if !accounts.is_empty() => {
                    leasing.assigned.insert(
                        hub.to_owned(),
                        Told {
                            tenure,
                            accounts: accounts.clone(),
                        },
                    );
                }
                _ => {
                    leasing.assigned.remove(hub);
                }
            }
            self.keep(&leasing);
            let asking: Vec<HubAccount> = accounts
                .into_iter()
                .filter(|account| {
                    account.kind != WireKind::Keyless
                        && !leasing.held.contains_key(&(
                            hub.to_owned(),
                            account.provider.clone(),
                            account.account.clone(),
                        ))
                })
                .collect();
            (
                providers,
                leasing.links.get(hub).map(|(_, control)| control.clone()),
                asking,
                answer,
            )
        };
        refresh_pools(providers);
        let Some(control) = control else {
            return;
        };
        if let Some(refused) = answer
            && let Err(error) = control.send(Message::HubProvidersRefused { refused })
        {
            tracing::debug!(%hub, %error, "could not tell a hub which providers this node refused");
        }
        for account in asking {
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

    /// Drops every hub's accounts, leases, and definitions unless that hub
    /// manages the node now in the tenure it told them in, as after a
    /// hand-over. While the pins cannot be read, which confirms no tenure,
    /// withdraws every lease and every provider a hub defined, with the
    /// accounts of those, which need no lease, and keeps the rest listed.
    pub(super) fn recheck_management(&self) {
        let providers = {
            let mut leasing = self.leasing();
            match managing(&self.managers) {
                Ok(current) => self.drop_ended(&mut leasing, current.as_ref()),
                Err(error) => {
                    tracing::warn!(%error, "withdrew hub leases and providers as this node could not read which hub manages it");
                    let mut providers = leasing.withdraw_all();
                    if let Some((hub, slugs)) = leasing.defined.take() {
                        if let Some(told) = leasing.assigned.get_mut(&hub) {
                            told.accounts
                                .retain(|account| !slugs.contains(&account.provider));
                        }
                        providers.extend(define_hub_providers(Vec::new()));
                    }
                    providers
                }
            }
        };
        refresh_pools(providers);
    }

    /// Drops what each hub told, lent, and defined unless it is `current`,
    /// the hub that manages the node now and its tenure, and told it in
    /// that tenure, and answers the providers whose pools change.
    fn drop_ended(
        &self,
        leasing: &mut Leasing,
        current: Option<&(String, Locator)>,
    ) -> HashSet<String> {
        let ended: HashSet<String> = leasing
            .assigned
            .keys()
            .chain(leasing.defined.as_ref().map(|(hub, _)| hub))
            .filter(|hub| {
                current.is_none_or(|(managing, tenure)| {
                    *hub != managing || !leasing.told_in(hub, tenure)
                })
            })
            .cloned()
            .collect();
        let mut providers = HashSet::new();
        for hub in ended {
            tracing::info!(%hub, "dropped a hub's accounts as it no longer manages this node");
            if leasing.defined_by(&hub) {
                leasing.defined = None;
                providers.extend(define_hub_providers(Vec::new()));
            }
            if let Some(told) = leasing.assigned.remove(&hub) {
                providers.extend(told.accounts.into_iter().map(|account| account.provider));
            }
            providers.extend(leasing.withdraw(&hub, |_, _| true));
        }
        if !providers.is_empty() {
            self.keep(leasing);
        }
        providers
    }

    /// Whether the node keeps any hub's accounts.
    pub(super) fn keeps_any(&self) -> bool {
        !self.leasing().assigned.is_empty()
    }

    /// Writes what each hub told, but for the accounts of a provider a hub
    /// defined, which last only as long as this process holds the
    /// definition.
    fn keep(&self, leasing: &Leasing) {
        let mut hubs = leasing.assigned.clone();
        if let Some((hub, slugs)) = &leasing.defined
            && let Some(told) = hubs.get_mut(hub)
        {
            told.accounts
                .retain(|account| !slugs.contains(&account.provider));
        }
        let stored = Stored {
            version: HUB_LEASES_VERSION,
            hubs,
        };
        if let Err(error) = self.save(&stored) {
            tracing::warn!(%error, "could not keep which hub accounts this node may use");
        }
    }

    fn save(&self, stored: &Stored) -> Result<(), LinkError> {
        let bytes = serde_json::to_vec(stored)?;
        let snapshot = self.file.load()?;
        self.file
            .compare_exchange(&snapshot.revision, Some(&bytes))?;
        Ok(())
    }

    /// Takes `hub`'s answer, over the link `link`, to request `request`:
    /// a lease is kept, and reaches whoever waits, only while the request
    /// is current, the link the same, the account still the node's, and
    /// the hub lent it in the tenure it manages the node in now and told
    /// the account in. A refusal drops what the node held of the account,
    /// unless the hub was only busy.
    fn answered(&self, hub: &str, link: u64, request: &str, outcome: LeaseOutcome, now_ms: u64) {
        let tenure = match &outcome {
            LeaseOutcome::Granted { tenure, .. } => {
                self.tenure(hub).filter(|current| current == tenure)
            }
            LeaseOutcome::Refused { .. } => None,
        };
        let provider = {
            let mut leasing = self.leasing();
            let Some(asked) = leasing.asked.remove(request) else {
                return;
            };
            let key = (
                asked.hub.clone(),
                asked.provider.clone(),
                asked.account.clone(),
            );
            let current = asked.hub == hub
                && asked.link == link
                && asked.generation == leasing.generation(hub)
                && leasing.allows(hub, &asked.provider, &asked.account);
            let outcome = match outcome {
                LeaseOutcome::Granted {
                    grant,
                    tenure: lent_in,
                } if current
                    && tenure
                        .as_ref()
                        .is_some_and(|tenure| leasing.told_in(hub, tenure)) =>
                {
                    leasing.held.insert(
                        key,
                        Held {
                            lease: lease(grant.clone()),
                            until_ms: now_ms.saturating_add(millis(LEASE_TERM)),
                        },
                    );
                    LeaseOutcome::Granted {
                        grant,
                        tenure: lent_in,
                    }
                }
                LeaseOutcome::Granted { .. } => {
                    tracing::info!(%hub, provider = %asked.provider, "dropped a lease that came after its account was withdrawn");
                    withdrawn()
                }
                LeaseOutcome::Refused { code } => {
                    if code != LEASE_BUSY {
                        leasing.held.remove(&key);
                    }
                    LeaseOutcome::Refused { code }
                }
            };
            if let Some(waiter) = asked.waiter {
                let _ = waiter.try_send(outcome);
            }
            asked.provider
        };
        refresh_pools(HashSet::from([provider]));
    }

    /// Drops what `hub` lent for `provider`'s `account`, and asks again
    /// while the account is still the node's, as after the hub replaced
    /// its key.
    pub(super) fn revoked(&self, hub: &str, provider: &str, account: &str) {
        let (providers, control) = {
            let mut leasing = self.leasing();
            let mut providers = leasing.withdraw(hub, |held_provider, held_account| {
                held_provider == provider && held_account == account
            });
            providers.insert(provider.to_owned());
            let control = leasing
                .links
                .get(hub)
                .filter(|_| leasing.allows(hub, provider, account))
                .map(|(_, control)| control.clone());
            (providers, control)
        };
        refresh_pools(providers);
        if let Some(control) = control
            && let Err(error) = self.ask(hub, &control, provider, account, None, None)
        {
            tracing::debug!(%hub, %error, "could not ask a hub for a lease again");
        }
    }

    /// Asks `hub` again for each lease whose term ends within
    /// [`RENEW_BEFORE`] of `now_ms`, and drops each whose term ended.
    fn renew(&self, hub: &str, now_ms: u64) {
        let renew_from = now_ms.saturating_add(millis(RENEW_BEFORE));
        let (expired, due, control) = {
            let mut leasing = self.leasing();
            let mut expired = HashSet::new();
            leasing.held.retain(|(lender, provider, _), held| {
                let ended = lender == hub && held.until_ms <= now_ms;
                if ended {
                    expired.insert(provider.clone());
                }
                !ended
            });
            let asking: HashSet<(&str, &str)> = leasing
                .asked
                .values()
                .filter(|asked| asked.hub == hub)
                .map(|asked| (asked.provider.as_str(), asked.account.as_str()))
                .collect();
            let due: Vec<(String, String)> = leasing
                .held
                .iter()
                .filter(|((lender, provider, account), held)| {
                    lender == hub
                        && held.until_ms <= renew_from
                        && !asking.contains(&(provider.as_str(), account.as_str()))
                })
                .map(|((_, provider, account), _)| (provider.clone(), account.clone()))
                .collect();
            (
                expired,
                due,
                leasing.links.get(hub).map(|(_, control)| control.clone()),
            )
        };
        if !expired.is_empty() {
            tracing::info!(%hub, "dropped hub leases whose term ended");
        }
        refresh_pools(expired);
        let Some(control) = control else {
            return;
        };
        for (provider, account) in due {
            if let Err(error) = self.ask(hub, &control, &provider, &account, None, None) {
                tracing::debug!(%hub, %error, "could not ask a hub to renew a lease");
            }
        }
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
        {
            let mut leasing = self.leasing();
            let link = leasing.links.get(hub).map_or(0, |(token, _)| *token);
            let generation = leasing.generation(hub);
            leasing.asked.insert(
                key.clone(),
                Asked {
                    hub: hub.to_owned(),
                    provider: provider.to_owned(),
                    account: account.to_owned(),
                    link,
                    generation,
                    waiter,
                },
            );
        }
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

    /// What `key`'s hub lent, while its term lasts at `now_ms` and the hub
    /// still manages the node in the tenure it told the account in.
    fn held_at(&self, key: &Key, now_ms: u64) -> Option<Lease> {
        let tenure = self.tenure(&key.0)?;
        let leasing = self.leasing();
        leasing
            .held
            .get(key)
            .filter(|held| held.until_ms > now_ms && leasing.told_in(&key.0, &tenure))
            .map(|held| held.lease.clone())
    }
}

/// The hub that manages the node `managers` reads the pins of now, and
/// its tenure, `None` when no hub does.
fn managing(managers: &Managers) -> Result<Option<(String, Locator)>, LinkError> {
    Ok(managers
        .managing()?
        .map(|(hub, enrollment)| (hub, enrollment.tenure().clone())))
}

/// Drops each lease `drops` picks, answering the providers they were for.
fn take_held(leasing: &mut Leasing, drops: impl Fn(&Key) -> bool) -> HashSet<String> {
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

fn withdrawn() -> LeaseOutcome {
    LeaseOutcome::Refused {
        code: LEASE_WITHDRAWN.to_owned(),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Makes each provider's pool read the hub accounts again, which drops the
/// provider instances built with what was withdrawn, off the caller's
/// thread since it reads storage, and with or without a runtime, as a
/// link's end may come while the runtime stops.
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

/// The providers among `defined` this node takes from its managing hub,
/// and why it refuses each other: over the bounds, out of shape, or under a
/// slug a provider of its own already answers to.
fn screen(defined: Vec<HubProvider>) -> (Vec<CustomProvider>, Vec<RefusedProvider>) {
    let mut taken: Vec<CustomProvider> = Vec::new();
    let mut refused = Vec::new();
    for (position, provider) in defined.into_iter().enumerate() {
        let code = if position >= MAX_HUB_PROVIDERS {
            Some(REFUSED_TOO_MANY)
        } else if let Some(code) = provider.problem() {
            Some(code)
        } else if names_own_provider(&provider.slug)
            || taken.iter().any(|kept| kept.slug == provider.slug)
        {
            Some(REFUSED_TAKEN)
        } else {
            None
        };
        match (code, Protocol::from_str(&provider.protocol)) {
            (None, Ok(protocol)) => taken.push(CustomProvider {
                slug: provider.slug,
                name: provider.name,
                protocol,
                base_url: provider.base_url,
                models: provider.models,
            }),
            (code, _) => refused.push(RefusedProvider {
                slug: provider.slug,
                code: code.unwrap_or(REFUSED_PROTOCOL).to_owned(),
            }),
        }
    }
    (taken, refused)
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
            .flat_map(|(hub, told)| {
                told.accounts.iter().filter_map(|account| {
                    Some(HubAssignment {
                        hub: hub.clone(),
                        provider: account.provider.clone(),
                        account: AccountName::new(account.account.as_str()).ok()?,
                        kind: match account.kind {
                            WireKind::Subscription => HubAccountKind::Subscription,
                            WireKind::ApiKey => HubAccountKind::ApiKey,
                            WireKind::Keyless => HubAccountKind::Keyless,
                        },
                    })
                })
            })
            .collect()
    }

    fn held(&self, hub: &str, provider: &str, account: &AccountName) -> Option<Lease> {
        self.held_at(
            &(hub.to_owned(), provider.to_owned(), account.to_string()),
            now_millis(),
        )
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
            LeaseOutcome::Granted { grant, .. } => Ok(lease(grant)),
            LeaseOutcome::Refused { code } if code == LEASE_BUSY => Err(AgentError::api(
                BUSY_STATUS,
                format!("hub {hub} is busy lending accounts, try again"),
            )),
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, ErrorKind};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};

    use caudra_config::providers::ProvidersConfig;
    use caudra_link::control::{
        HUB_PROVIDER_VERSION, HubAccount, HubAccountKind as WireKind, HubProvider, LeaseGrant,
        LeaseOutcome, LeasedSecret, MAX_HUB_PROVIDERS, REFUSED_BASE_URL, REFUSED_TAKEN,
        REFUSED_TOO_MANY,
    };
    use caudra_link::identity::{Locator, random_id};
    use caudra_link::{AddressKind, HubPin, HubTrust, Management, NodeIdentity, TrustState};
    use caudra_providers::accounts::hub::HubCredentials;
    use caudra_storage::accounts::AccountName;
    use caudra_storage::paths::config_dir_path;
    use tempfile::TempDir;

    use super::{
        Asked, HubLeases, LEASE_BUSY, LEASE_TERM, LEASE_WITHDRAWN, millis, screen, withdrawn,
    };
    use crate::manage::Managers;
    use crate::test_server::private_dir;

    const MANAGING: &str = "managing";
    const OTHER: &str = "other";
    const HUB_ADDRESS: &str = "https://localhost/link";
    const PINS_FILE: &str = "link/hubs.json";
    const UNREADABLE_PINS: &[u8] = b"not pins";
    const PROVIDER: &str = "openrouter";
    const WORK: &str = "work";
    const SPARE: &str = "spare";
    const KEY: &str = "sk-canary-key";
    const REQUEST: &str = "request-one";
    const NOW_MS: u64 = 1_800_000_000_000;
    const DEFINED: &str = "ninfer";
    const DEFINED_URL: &str = "https://ninfer.example.com/v1";
    const DEFINED_PROTOCOL: &str = "openai";
    const OWN_PROVIDER: &str = "anthropic";
    const UNSAFE_URL: &str = "https://ninfer.example.com/v1?key=sk";

    /// A node whose pins name a managing hub and another, and its leases.
    struct Node {
        state: TempDir,
        trust: Arc<HubTrust>,
        leases: HubLeases,
        hub: String,
    }

    impl Node {
        fn managed_by(management: Management) -> Self {
            let state = private_dir();
            let root = state.path().canonicalize().unwrap();
            let trust = Arc::new(HubTrust::open(&root).unwrap());
            let managing = pin(MANAGING);
            trust.save(&managing).unwrap();
            trust.save(&pin(OTHER)).unwrap();
            trust.set_management(MANAGING, management).unwrap();
            let leases = HubLeases::open(&root, Arc::clone(&trust) as Managers).unwrap();
            Self {
                state,
                trust,
                leases,
                hub: managing.identity.fingerprint().to_string(),
            }
        }

        fn managed() -> Self {
            Self::managed_by(Management::Managing)
        }

        fn tenure(&self) -> Locator {
            self.leases.tenure(&self.hub).unwrap()
        }

        /// Hands management to the other hub and back, which starts a new
        /// tenure.
        fn hand_over_and_back(&self) {
            self.trust
                .set_management(OTHER, Management::Managing)
                .unwrap();
            self.trust
                .set_management(MANAGING, Management::Managing)
                .unwrap();
        }

        fn told(&self, accounts: Vec<HubAccount>) {
            self.leases
                .told(&self.hub, Some(self.tenure()), accounts, Vec::new());
        }

        fn told_defined(&self, accounts: Vec<HubAccount>, providers: Vec<HubProvider>) {
            self.leases
                .told(&self.hub, Some(self.tenure()), accounts, providers);
        }

        /// Waits for a lease of `account` as asked before anything changed.
        fn asking(&self, account: &str) -> Receiver<LeaseOutcome> {
            let (waiter, answer) = mpsc::sync_channel(1);
            let mut leasing = self.leases.leasing();
            let generation = leasing.generation(&self.hub);
            leasing.asked.insert(
                REQUEST.to_owned(),
                Asked {
                    hub: self.hub.clone(),
                    provider: PROVIDER.to_owned(),
                    account: account.to_owned(),
                    link: 0,
                    generation,
                    waiter: Some(waiter),
                },
            );
            answer
        }

        fn answered(&self, link: u64, outcome: LeaseOutcome) {
            self.leases
                .answered(&self.hub, link, REQUEST, outcome, NOW_MS);
        }

        fn granted(&self) -> LeaseOutcome {
            granted_in(self.tenure())
        }

        fn held(&self) -> bool {
            self.leases.held(&self.hub, PROVIDER, &work()).is_some()
        }

        /// Holds a lease of [`WORK`].
        fn leased() -> Self {
            let node = Self::managed();
            node.told(vec![account(WORK)]);
            let answer = node.asking(WORK);
            node.answered(0, node.granted());
            assert!(answer.try_recv().is_ok());
            assert!(node.held());
            node
        }
    }

    fn pin(id: &str) -> HubPin {
        HubPin {
            id: id.to_owned(),
            url: HUB_ADDRESS.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: id.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            management: Management::Operational,
        }
    }

    fn account(name: &str) -> HubAccount {
        HubAccount {
            provider: PROVIDER.to_owned(),
            account: name.to_owned(),
            kind: WireKind::ApiKey,
        }
    }

    fn defined(slug: &str) -> HubProvider {
        HubProvider {
            version: HUB_PROVIDER_VERSION,
            slug: slug.to_owned(),
            name: slug.to_owned(),
            protocol: DEFINED_PROTOCOL.to_owned(),
            base_url: DEFINED_URL.to_owned(),
            models: Vec::new(),
        }
    }

    fn keyless(provider: &str) -> HubAccount {
        HubAccount {
            provider: provider.to_owned(),
            account: WORK.to_owned(),
            kind: WireKind::Keyless,
        }
    }

    /// Whether any file under `dir` holds `text`. A path gone before it
    /// was read holds nothing, and any other read error fails the check.
    fn written_under(dir: &Path, text: &str) -> io::Result<bool> {
        let entries = match fs::read_dir(dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            let holds = if path.is_dir() {
                written_under(&path, text)?
            } else {
                match fs::read(&path) {
                    Err(error) if error.kind() == ErrorKind::NotFound => false,
                    read => String::from_utf8_lossy(&read?).contains(text),
                }
            };
            if holds {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn granted_in(tenure: Locator) -> LeaseOutcome {
        LeaseOutcome::Granted {
            grant: LeaseGrant::ApiKey {
                key: LeasedSecret::new(KEY),
                host: None,
            },
            tenure,
        }
    }

    fn work() -> AccountName {
        AccountName::new(WORK).unwrap()
    }

    #[test]
    fn a_node_keeps_no_accounts_from_a_hub_that_does_not_manage_it() {
        let node = Node::managed_by(Management::Operational);

        node.leases.told(
            &node.hub,
            Some(random_id().unwrap()),
            vec![account(WORK)],
            Vec::new(),
        );

        assert!(node.leases.assigned().is_empty());
    }

    /// A list the hub told for another tenure, as one it kept from before
    /// management went away and came back, is taken as empty.
    #[test]
    fn a_list_told_for_another_tenure_is_taken_as_empty() {
        let node = Node::managed();

        node.leases.told(
            &node.hub,
            Some(random_id().unwrap()),
            vec![account(WORK)],
            Vec::new(),
        );

        assert!(node.leases.assigned().is_empty());
    }

    /// Once another hub manages the node, or none does, what the old hub
    /// told and lent goes, on the node's own reading of its pins.
    #[test]
    fn a_hand_over_drops_the_old_hubs_accounts_and_leases() {
        let node = Node::leased();

        node.hand_over_and_back();
        assert!(!node.held());
        node.leases.recheck_management();

        assert!(node.leases.assigned().is_empty());
        assert!(node.leases.leasing().held.is_empty());
    }

    /// Pins the node cannot read confirm no tenure: every lease goes, and
    /// the accounts stay listed for when they read again.
    #[test]
    fn unreadable_pins_withdraw_every_lease() {
        let node = Node::leased();
        fs::write(node.state.path().join(PINS_FILE), UNREADABLE_PINS).unwrap();

        node.leases.recheck_management();

        assert!(node.leases.leasing().held.is_empty());
        assert_eq!(node.leases.assigned().len(), 1);
    }

    #[test]
    fn a_grant_lent_in_another_tenure_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![account(WORK)]);
        let answer = node.asking(WORK);

        node.answered(0, granted_in(random_id().unwrap()));

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    /// A grant that arrives after its account was withdrawn reaches neither
    /// the caller nor the pool.
    #[test]
    fn a_grant_after_its_account_was_withdrawn_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![account(WORK), account(SPARE)]);
        let answer = node.asking(WORK);

        node.told(vec![account(SPARE)]);
        node.answered(0, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    /// A request asked before the hub withdrew anything of the node's gets
    /// no lease, even of an account the node keeps, and is asked again.
    #[test]
    fn a_grant_asked_before_a_withdrawal_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![account(WORK), account(SPARE)]);
        let answer = node.asking(WORK);

        node.leases.revoked(&node.hub, PROVIDER, SPARE);
        node.answered(0, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
        assert!(!node.held());
    }

    #[test]
    fn a_grant_over_another_link_is_never_delivered() {
        let node = Node::managed();
        node.told(vec![account(WORK)]);
        let answer = node.asking(WORK);

        node.answered(1, node.granted());

        assert_eq!(answer.try_recv().unwrap(), withdrawn());
    }

    /// A key is held for [`LEASE_TERM`] at most, however long the provider
    /// would take it, and a term that ended drops it.
    #[test]
    fn a_lease_ends_with_its_term() {
        let node = Node::leased();
        let key = (node.hub.clone(), PROVIDER.to_owned(), WORK.to_owned());
        let ended = NOW_MS + millis(LEASE_TERM);

        assert!(node.leases.held_at(&key, ended - 1).is_some());
        assert!(node.leases.held_at(&key, ended).is_none());
        node.leases.renew(&node.hub, ended);
        assert!(node.leases.leasing().held.is_empty());
    }

    /// What the managing hub defines lives in this process only, never in
    /// the node's files or its `providers.toml`, and goes once the hub's
    /// management ends.
    #[test]
    fn a_hub_provider_lives_in_memory_only_until_the_tenure_ends() {
        let node = Node::managed();

        node.told_defined(vec![keyless(DEFINED)], vec![defined(DEFINED)]);

        assert!(ProvidersConfig::load().is_hub_defined(DEFINED));
        assert_eq!(node.leases.assigned().len(), 1);
        assert!(!written_under(node.state.path(), DEFINED).unwrap());
        assert!(!written_under(&config_dir_path().unwrap(), DEFINED_URL).unwrap());
        node.hand_over_and_back();
        node.leases.recheck_management();
        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        assert!(node.leases.assigned().is_empty());
    }

    /// A definition that none of the accounts told with it belongs to is
    /// never held.
    #[test]
    fn a_hub_provider_with_no_account_is_never_defined() {
        let node = Node::managed();

        node.told_defined(vec![account(WORK)], vec![defined(DEFINED)]);

        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        assert_eq!(node.leases.assigned().len(), 1);
    }

    /// Pins the node cannot read confirm no tenure, so a keyless account
    /// of a hub's provider, which needs no lease, goes with the definition.
    #[test]
    fn unreadable_pins_drop_every_hub_provider_and_its_keyless_access() {
        let node = Node::managed();
        node.told_defined(
            vec![keyless(DEFINED), account(WORK)],
            vec![defined(DEFINED)],
        );
        fs::write(node.state.path().join(PINS_FILE), UNREADABLE_PINS).unwrap();

        node.leases.recheck_management();

        assert!(ProvidersConfig::load().get(DEFINED).is_none());
        let assigned = node.leases.assigned();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].provider, PROVIDER);
    }

    /// A definition under a slug the node's own provider answers to is
    /// refused, and the hub's accounts under it never join that provider.
    #[test]
    fn a_hub_provider_never_takes_the_slug_of_one_of_the_nodes_own() {
        let node = Node::managed();

        node.told_defined(
            vec![keyless(OWN_PROVIDER), account(WORK)],
            vec![defined(OWN_PROVIDER)],
        );

        assert!(!ProvidersConfig::load().is_hub_defined(OWN_PROVIDER));
        let assigned = node.leases.assigned();
        assert_eq!(assigned.len(), 1);
        assert_eq!(assigned[0].provider, PROVIDER);
    }

    #[test]
    fn a_node_refuses_each_provider_past_the_bounds() {
        let mut providers: Vec<HubProvider> = (0..=MAX_HUB_PROVIDERS)
            .map(|position| defined(&format!("{DEFINED}-{position}")))
            .collect();
        providers[0].base_url = UNSAFE_URL.to_owned();
        providers.push(defined(OWN_PROVIDER));

        let (taken, refused) = screen(providers);

        assert_eq!(taken.len(), MAX_HUB_PROVIDERS - 1);
        let codes: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.code.as_str())
            .collect();
        assert_eq!(
            codes,
            [REFUSED_BASE_URL, REFUSED_TOO_MANY, REFUSED_TOO_MANY]
        );
        let (_, refused) = screen(vec![defined(OWN_PROVIDER)]);
        assert_eq!(refused[0].code, REFUSED_TAKEN);
    }

    #[test]
    fn a_busy_hub_leaves_the_held_lease() {
        let node = Node::leased();
        node.asking(WORK);

        node.answered(
            0,
            LeaseOutcome::Refused {
                code: LEASE_BUSY.to_owned(),
            },
        );

        assert!(node.held());
    }

    #[test]
    fn a_refused_renewal_drops_the_lease() {
        let node = Node::leased();
        node.asking(WORK);

        node.answered(
            0,
            LeaseOutcome::Refused {
                code: LEASE_WITHDRAWN.to_owned(),
            },
        );

        assert!(node.leases.leasing().held.is_empty());
    }
}
