//! Where a session's requests go among a provider's accounts, and across
//! providers when their subscriptions run out: `/provider_accounts`, the row a switch
//! or a move leaves in the transcript, kept so a restore draws it again, and
//! the card and row a spent provider account raises so the user can move elsewhere.

use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::AgentEvent;
use caudra_agent::hooks::clock::{Clock, SystemClock};
use caudra_agent::notice::SessionNotice;
use caudra_agent::notice::provider_accounts::{
    provider_account_switch_record, provider_display_name,
};
use caudra_config::atomic_file::Locking;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::provider_accounts::{
    PoolStatus, ProviderAccountExhaustion, ProviderAccountStatus, RoutedProviderAccount,
    SelectionMode, fetch_provider_account_usage, forget_provider_account, move_provider_account,
    pool_status, provider_account_providers, rename_provider_account, select_provider_account,
    set_process_selection, set_provider_order, set_strategy, set_thresholds,
};
use caudra_providers::{AgentError, Timeouts};
use caudra_storage::provider_accounts::{ProviderAccountName, ProviderAccountSelection};
use crossterm::event::{KeyEvent, MouseEvent};
use tracing::warn;

use super::App;
use crate::components::producer::Producer;
use crate::components::providers_modal::{ProviderAccounts, ProvidersAction, ProvidersView};
use crate::components::status_bar::ProviderAccountChip;
use crate::components::{Action, DisplayMessage};
use crate::repaint::Dirty;

const NO_SUBSCRIPTION: &str = "No signed-in subscription to ask for its quota.";
const MIN_POOL_FOR_CHIP: usize = 2;
/// A reading this fresh is kept when `/provider_accounts` opens, so opening it again
/// and again stays clear of a provider's usage limit. Ctrl+R asks anyway.
/// How often the footer's provider account quota is asked for again while the session runs.
const FOOTER_QUOTA_REFRESH: Duration = Duration::from_secs(5 * 60);
const OPEN_REFRESH_AGE: Duration = Duration::from_secs(60);

impl App {
    /// Opens on the latest readings and asks the subscriptions whose reading
    /// is older than [`OPEN_REFRESH_AGE`] for a new one.
    pub(super) fn open_providers(&mut self) {
        let view = match self.providers_view() {
            Ok(view) => view,
            Err(error) => {
                self.flash(error.to_string());
                return;
            }
        };
        let stale = subscriptions(&view, |provider_account| {
            stale(provider_account, view.now_ms)
        });
        self.exhausted_task = None;
        self.providers_modal.open(view);
        if !stale.is_empty() {
            self.fetch_quotas(stale);
        }
    }

    pub(super) fn providers_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let provider = self.providers_modal.provider().map(str::to_owned);
        let action = self.providers_modal.handle_key(key);
        self.handle_providers_action(provider, action)
    }

    pub(super) fn providers_mouse(&mut self, event: MouseEvent) -> Vec<Action> {
        let provider = self.providers_modal.provider().map(str::to_owned);
        let action = self.providers_modal.handle_mouse(event);
        self.handle_providers_action(provider, action)
    }

    /// `provider` is the one the modal showed before the key, since a choice
    /// on the card closes it.
    fn handle_providers_action(
        &mut self,
        provider: Option<String>,
        action: ProvidersAction,
    ) -> Vec<Action> {
        let Some(provider) = provider else {
            return Vec::new();
        };
        let display = provider_display_name(&provider);
        let mut keep = None;
        let result = match action {
            ProvidersAction::Consumed | ProvidersAction::Closed => return Vec::new(),
            ProvidersAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                return Vec::new();
            }
            ProvidersAction::SignIn(provider_account) => {
                self.providers_modal.close();
                let action = self.login_picker.open_provider(
                    self.storage.clone(),
                    &provider,
                    provider_account,
                );
                return self.handle_login_picker_action(action);
            }
            ProvidersAction::Refresh => {
                self.refresh_provider_accounts();
                return Vec::new();
            }
            ProvidersAction::PickModel => {
                return self.open_model_picker_for(self.exhausted_task.clone());
            }
            ProvidersAction::Select { selection, retry } => {
                select_provider_account(&self.storage, &provider, &selection).map(|()| {
                    self.flash(selected_message(&display, &selection));
                    if retry {
                        self.retry_now();
                    }
                })
            }
            ProvidersAction::UseForRun(name) => {
                self.flash(format!(
                    "{display} requests go to {name} until Caudra exits"
                ));
                set_process_selection(&provider, Some(ProviderAccountSelection::Pinned(name)));
                self.retry_now();
                Ok(())
            }
            ProvidersAction::Rename { from, to } => {
                keep = Some(to.to_string());
                rename_provider_account(
                    &self.storage,
                    &provider,
                    None,
                    Locking::BestEffort,
                    &from,
                    &to,
                )
                .map(|_| {
                    follow_rename(self.routed_provider_account.as_mut(), &provider, &from, &to);
                })
                .map_err(|error| AgentError::Config {
                    message: error.to_string(),
                })
            }
            ProvidersAction::Remove(name) => {
                forget_provider_account(&self.storage, &provider, &name).map(drop)
            }
            ProvidersAction::Move { name, offset } => {
                keep = Some(name.to_string());
                move_provider_account(&self.storage, &provider, &name, offset).map(drop)
            }
            ProvidersAction::Strategy(strategy) => set_strategy(&self.storage, &provider, strategy),
            ProvidersAction::Thresholds {
                switch_below,
                prefer_below,
            } => set_thresholds(&self.storage, &provider, switch_below, prefer_below),
            ProvidersAction::ProviderOrder(order) => set_provider_order(&self.storage, &order),
            ProvidersAction::Browse => Ok(()),
        };
        self.reload_provider_accounts(result.err().map(|error| error.to_string()));
        if let Some(name) = keep {
            self.providers_modal.select(&provider, &name);
        }
        Vec::new()
    }

    /// Asks every signed-in subscription for its quota off the UI thread;
    /// [`Self::poll_provider_accounts_refresh`] redraws the list once all have answered.
    fn refresh_provider_accounts(&mut self) {
        let provider_accounts = match self.providers_view() {
            Ok(view) => subscriptions(&view, |_| true),
            Err(error) => {
                self.providers_modal.show_error(error.to_string());
                return;
            }
        };
        if provider_accounts.is_empty() {
            self.providers_modal.show_error(NO_SUBSCRIPTION.into());
            return;
        }
        self.fetch_quotas(provider_accounts);
    }

    fn fetch_quotas(&mut self, provider_accounts: Vec<(String, String)>) {
        let slot = Arc::clone(&self.provider_accounts_refresh);
        smol::spawn(async move {
            let mut failures = Vec::new();
            for (provider, provider_account) in provider_accounts {
                if let Err(error) =
                    fetch_provider_account_usage(&provider, &provider_account, Timeouts::default())
                        .await
                {
                    failures.push(format!("{provider} {provider_account}: {error}"));
                }
            }
            slot.store(Some(Arc::new(failures)));
        })
        .detach();
    }

    pub(super) fn poll_provider_accounts_refresh(&mut self) -> Dirty {
        let Some(failures) = self.provider_accounts_refresh.swap(None) else {
            return Dirty::NO;
        };
        if !self.providers_modal.is_open() {
            self.reload_usage_provider_accounts();
            return Dirty::YES;
        }
        self.reload_usage_provider_accounts();
        self.reload_provider_accounts((!failures.is_empty()).then(|| failures.join("; ")));
        Dirty::YES
    }

    /// Asks the routed subscription for its quota once per
    /// [`FOOTER_QUOTA_REFRESH`], so the footer follows it between requests.
    pub(super) fn poll_footer_quota(&mut self) -> Dirty {
        let Some(routed) = self.routed_provider_account.as_ref() else {
            return Dirty::NO;
        };
        if self
            .last_footer_quota
            .is_some_and(|last| last.elapsed() < FOOTER_QUOTA_REFRESH)
        {
            return Dirty::NO;
        }
        let subscription = self.usage_provider_accounts.iter().any(|provider_account| {
            provider_account.name == routed.name && provider_account.reads_own_quota()
        });
        if subscription {
            let target = (routed.provider.clone(), routed.name.clone());
            self.last_footer_quota = Some(Instant::now());
            self.fetch_quotas(vec![target]);
        }
        Dirty::NO
    }

    fn reload_provider_accounts(&mut self, error: Option<String>) {
        match self.providers_view() {
            Ok(view) => self.providers_modal.refresh(view, error),
            Err(error) => self.providers_modal.show_error(error.to_string()),
        }
    }

    /// Every provider with a provider account, the model's first. Only the model's
    /// own pool failing to load fails the view; another's is left out.
    fn providers_view(&self) -> Result<ProvidersView, AgentError> {
        let model = &self.state.model;
        let home = model.provider.to_string();
        let mut providers = Vec::new();
        for provider in provider_account_providers(&home) {
            let model_id = (provider == home).then_some(model.id.as_str());
            let pool = match pool_status(&provider, model_id) {
                Ok(pool) => pool,
                Err(error) if provider == home => return Err(error),
                Err(error) => {
                    warn!(%provider, %error, "provider left out of /providers");
                    continue;
                }
            };
            providers.push(ProviderAccounts {
                display: provider_display_name(&provider),
                current: self
                    .routed_provider_account
                    .as_ref()
                    .filter(|provider_account| provider_account.provider == provider)
                    .map(|provider_account| provider_account.name.clone()),
                provider,
                pool,
            });
        }
        Ok(ProvidersView {
            providers,
            order: ProvidersConfig::load().provider_order().to_vec(),
            now_ms: now_ms(),
            clock: self.ui_config.clock_format,
        })
    }

    /// The model's provider's accounts for `/usage`, the one requests go to
    /// first. None when its pool cannot be read: the list is a footnote to
    /// the quota, which says what went wrong on its own.
    pub(super) fn reload_usage_provider_accounts(&mut self) {
        let model = &self.state.model;
        let current = self
            .routed_provider_account
            .as_ref()
            .filter(|provider_account| *provider_account.provider == *model.provider)
            .map(|provider_account| provider_account.name.as_str());
        self.usage_provider_accounts = pool_status(&model.provider, Some(&model.id))
            .map(|pool| current_first(pool, current))
            .unwrap_or_default();
        self.usage_providers = ProvidersConfig::load();
        self.sync_routed_quota();
    }

    fn sync_routed_quota(&mut self) {
        let Some(routed) = self.routed_provider_account.as_mut() else {
            return;
        };
        if let Some(provider_account) = self
            .usage_provider_accounts
            .iter()
            .find(|provider_account| provider_account.name == routed.name)
        {
            routed.left_percent = provider_account.left_percent;
            routed.tightest_window = provider_account.tightest_window.clone();
            routed.tier = provider_account.tier;
        }
    }

    /// Cuts the wait of the request a spent provider account holds up, as the status
    /// bar's "retry now" does, in the chat the card came up for.
    fn retry_now(&mut self) {
        let task_id = self.exhausted_task.clone();
        let chat = task_id
            .as_deref()
            .and_then(|task_id| self.chat_index.get(task_id).copied())
            .unwrap_or(0);
        self.chats[chat].clear_retry();
        self.retry_chat(task_id);
    }

    /// A switch is drawn in the chat that made it.
    pub(super) fn provider_account_routed(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        event: &AgentEvent,
        notice: Option<SessionNotice>,
    ) {
        if main_agent
            && let AgentEvent::ProviderAccountRouted {
                provider_account, ..
            } = event
        {
            self.routed_provider_account = Some(provider_account.clone());
            self.providers_modal.stop_waiting();
        }
        self.place_route_row(chat_idx, main_agent, event, notice);
    }

    /// Drawn and kept as a provider account switch is. The main agent's move also
    /// takes the model every session runs on along, so the next turn starts
    /// where this one ended.
    pub(super) fn model_rerouted(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        event: &AgentEvent,
        notice: Option<SessionNotice>,
    ) -> Vec<Action> {
        let AgentEvent::ModelRerouted(reroute) = event else {
            return Vec::new();
        };
        self.place_route_row(chat_idx, main_agent, event, notice);
        self.chats[chat_idx].set_producer(Some(Producer {
            model: reroute.to.clone(),
            thinking: None,
        }));
        if main_agent {
            vec![Action::FollowReroute(reroute.clone())]
        } else {
            Vec::new()
        }
    }

    /// A row in the chat that moved, kept for a restore only when it is the
    /// main agent's: a subagent starts on its parent's route, so its own
    /// moves are live detail. A runtime that writes the session keeps it itself.
    fn place_route_row(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        event: &AgentEvent,
        notice: Option<SessionNotice>,
    ) {
        let Some(notice) = notice else {
            return;
        };
        if main_agent {
            self.checkpoint_now();
            if let Some(writer) = self.record_writer.clone()
                && let Some(row) =
                    provider_account_switch_record(event, now_ms(), self.autopilot_history_len())
            {
                writer.record_provider_account_switch(self.state.session.id, row);
            }
        }
        let chat = &mut self.chats[chat_idx];
        chat.flush();
        chat.push(DisplayMessage::notice(notice));
    }

    /// The row goes in the chat whose request waits; the card comes up for
    /// the main agent's and for the task on screen, never over another overlay.
    pub(super) fn provider_account_exhausted(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        exhaustion: &ProviderAccountExhaustion,
        notice: Option<SessionNotice>,
    ) {
        let chat = &mut self.chats[chat_idx];
        chat.flush();
        if let Some(notice) = notice {
            chat.push(DisplayMessage::notice(notice));
        }
        let task_on_screen = !main_agent && chat_idx == self.active_chat;
        if !(main_agent || task_on_screen)
            || (self.any_overlay_open() && !self.providers_modal.is_open())
        {
            return;
        }
        match self.providers_view() {
            Ok(view) => {
                self.exhausted_task = task_on_screen
                    .then(|| self.active_subagent_id().map(str::to_owned))
                    .flatten();
                self.providers_modal
                    .show_exhaustion(view, exhaustion.clone());
            }
            Err(error) => warn!(%error, "spent account card unavailable"),
        }
    }
}

pub(super) fn now_ms() -> u64 {
    u64::try_from(SystemClock::new().now_ms()).unwrap_or_default()
}

/// Only while `provider`, the model's, has another provider account to move to, and
/// only once a request has said which one it went to.
pub(super) fn provider_account_chip<'a>(
    routed: Option<&'a RoutedProviderAccount>,
    provider: &str,
) -> Option<ProviderAccountChip<'a>> {
    routed
        .filter(|provider_account| {
            provider_account.pool_size >= MIN_POOL_FOR_CHIP && provider_account.provider == provider
        })
        .map(|provider_account| ProviderAccountChip {
            name: &provider_account.name,
            auto: provider_account.mode == SelectionMode::Auto,
            left_percent: provider_account.left_percent,
            window: provider_account.tightest_window.as_ref(),
            tier: provider_account.tier,
        })
}

/// The chip names a renamed provider account by its new name before the next request.
fn follow_rename(
    routed: Option<&mut RoutedProviderAccount>,
    provider: &str,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
) {
    if let Some(provider_account) = routed.filter(|provider_account| {
        provider_account.provider == provider && provider_account.name == from.as_str()
    }) {
        provider_account.name = to.to_string();
    }
}

/// Whether the quota reading, if any, is older than [`OPEN_REFRESH_AGE`].
fn stale(provider_account: &ProviderAccountStatus, now_ms: u64) -> bool {
    provider_account.observed_at < now_ms.saturating_sub(OPEN_REFRESH_AGE.as_millis() as u64)
}

/// Every provider's signed-in subscriptions that `wanted` keeps, as
/// `(provider, provider_account)`. Keys report no quota to ask for.
fn subscriptions(
    view: &ProvidersView,
    wanted: impl Fn(&ProviderAccountStatus) -> bool,
) -> Vec<(String, String)> {
    view.providers
        .iter()
        .flat_map(|pool| {
            pool.pool
                .provider_accounts
                .iter()
                .filter(|provider_account| {
                    provider_account.reads_own_quota() && wanted(provider_account)
                })
                .map(|provider_account| (pool.provider.clone(), provider_account.name.clone()))
        })
        .collect()
}

/// `current`, else the pinned provider account, moved to the front.
fn current_first(pool: PoolStatus, current: Option<&str>) -> Vec<ProviderAccountStatus> {
    let pinned = match &pool.selection {
        ProviderAccountSelection::Pinned(name) => Some(name.as_str()),
        ProviderAccountSelection::Auto => None,
    };
    let lead = current.or(pinned).map(str::to_owned);
    let mut provider_accounts = pool.provider_accounts;
    if let Some(index) = lead.and_then(|lead| {
        provider_accounts
            .iter()
            .position(|provider_account| provider_account.name == lead)
    }) {
        let provider_account = provider_accounts.remove(index);
        provider_accounts.insert(0, provider_account);
    }
    provider_accounts
}

fn selected_message(display: &str, selection: &ProviderAccountSelection) -> String {
    match selection {
        ProviderAccountSelection::Pinned(name) => format!("{display} requests go to {name}"),
        ProviderAccountSelection::Auto => format!("{display} accounts switch automatically"),
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::Billing;
    use caudra_providers::provider_accounts::{ProviderAccountKind, ProviderAccountTier};
    use test_case::test_case;

    use super::*;

    const NOW_MS: u64 = 1_767_225_600_000;
    const MINUTE_MS: u64 = 60_000;
    const PROVIDER: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const OPENAI: &str = "openai";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const API: &str = "api";

    #[test_case(PROVIDER, PERSONAL, WORK ; "the_routed_provider_account_takes_its_new_name")]
    #[test_case(OPENAI, PERSONAL, PERSONAL ; "another_providers_provider_account_is_left_alone")]
    #[test_case(PROVIDER, API, API ; "another_provider_account_is_left_alone")]
    fn a_rename_moves_the_chip(provider: &str, routed_name: &str, expected: &str) {
        let mut routed = RoutedProviderAccount {
            provider: PROVIDER.into(),
            name: routed_name.into(),
            billing: Billing::Subscription,
            mode: SelectionMode::Auto,
            left_percent: None,
            tightest_window: None,
            tier: ProviderAccountTier::Healthy,
            pool_size: 2,
        };
        let from = ProviderAccountName::new(PERSONAL).unwrap();
        let to = ProviderAccountName::new(WORK).unwrap();

        follow_rename(Some(&mut routed), provider, &from, &to);

        assert_eq!(routed.name, expected);
    }

    fn status(
        name: &str,
        kind: ProviderAccountKind,
        billing: Billing,
        observed_at: u64,
    ) -> ProviderAccountStatus {
        ProviderAccountStatus {
            name: name.into(),
            hub_provider_account: None,
            hub: None,
            kind,
            billing,
            fallback: false,
            lend_only: false,
            configured: false,
            identity: Default::default(),
            login_ends_at: None,
            masked_key: None,
            env_var: None,
            windows: Vec::new(),
            observed_at,
            read_at: observed_at,
            blocked_until: None,
            tier: ProviderAccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    #[test_case(ProviderAccountKind::Subscription, Billing::Subscription, 0, true ; "never_read")]
    #[test_case(ProviderAccountKind::Subscription, Billing::Subscription, NOW_MS - 2 * MINUTE_MS, true ; "read_before_the_age")]
    #[test_case(ProviderAccountKind::Subscription, Billing::Subscription, NOW_MS - MINUTE_MS / 2, false ; "read_just_now")]
    #[test_case(ProviderAccountKind::StoredKey, Billing::Api, 0, false ; "a_key_reports_no_quota")]
    #[test_case(ProviderAccountKind::StoredKey, Billing::Subscription, 0, true ; "a_copilot_token_is_a_subscription")]
    #[test_case(ProviderAccountKind::HubSubscription, Billing::Subscription, 0, false ; "the_hub_reads_what_it_lends")]
    #[test_case(ProviderAccountKind::SignedOut, Billing::Api, 0, false ; "signed_out_cannot_be_asked")]
    fn opening_asks_only_stale_subscriptions(
        kind: ProviderAccountKind,
        billing: Billing,
        observed_at: u64,
        asked: bool,
    ) {
        let view = ProvidersView {
            providers: vec![ProviderAccounts {
                provider: PROVIDER.into(),
                display: DISPLAY.into(),
                pool: PoolStatus {
                    provider: PROVIDER.into(),
                    selection: ProviderAccountSelection::Auto,
                    overridden: false,
                    strategy: Default::default(),
                    switch_below: 5,
                    prefer_below: 20,
                    windows: None,
                    provider_accounts: vec![status(PERSONAL, kind, billing, observed_at)],
                    next: None,
                },
                current: None,
            }],
            order: Vec::new(),
            now_ms: NOW_MS,
            clock: Default::default(),
        };
        let expected = [(PROVIDER.to_owned(), PERSONAL.to_owned())];

        assert_eq!(
            subscriptions(&view, |provider_account| stale(provider_account, NOW_MS)) == expected,
            asked
        );
    }
}
