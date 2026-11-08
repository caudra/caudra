//! Where a session's requests go among a provider's accounts, and across
//! providers when their subscriptions run out: `/accounts`, the row a switch
//! or a move leaves in the transcript, kept so a restore draws it again, and
//! the card and row a spent account raises so the user can move elsewhere.

use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::automation::clock::{Clock, SystemClock};
use caudra_config::providers::{ProvidersConfig, resolve_display_name};
use caudra_providers::accounts::{
    AccountAlternative, AccountExhaustion, AccountKind, AccountStatus, AccountSwitch, PoolStatus,
    Reroute, RerouteReason, RoutedAccount, SelectionMode, SwitchReason, WindowKind,
    account_providers, fetch_account_usage, forget_account, move_account, pool_status,
    rename_account, select_account, set_process_selection, set_provider_order, set_strategy,
    set_thresholds,
};
use caudra_providers::{AgentError, Billing, Timeouts};
use caudra_storage::account_switches::StoredAccountSwitch;
use caudra_storage::accounts::{AccountName, AccountSelection};
use caudra_storage::sessions::SessionDatabase;
use crossterm::event::{KeyEvent, MouseEvent};
use tracing::warn;

use super::App;
use super::goal::LogPlace;
use crate::components::accounts_modal::{AccountsAction, AccountsView, ProviderAccounts};
use crate::components::producer::Producer;
use crate::components::status_bar::AccountChip;
use crate::components::{Action, DisplayMessage, DisplayRole, format_compact, format_elapsed};
use crate::repaint::Dirty;

const ACCOUNT_SWITCH_LOG: &str = "account switches";
const SWITCH_HINT: &str = "Ctrl+X i chooses another account";
const MILLIS_PER_SECOND: u64 = 1_000;
const NO_SUBSCRIPTION: &str = "No signed-in subscription to ask for its quota.";
const MIN_POOL_FOR_CHIP: usize = 2;
/// A reading this fresh is kept when `/accounts` opens, so opening it again
/// and again stays clear of a provider's usage limit. Ctrl+R asks anyway.
/// How often the footer's account quota is asked for again while the session runs.
const FOOTER_QUOTA_REFRESH: Duration = Duration::from_secs(5 * 60);
const OPEN_REFRESH_AGE: Duration = Duration::from_secs(60);

impl App {
    /// Opens on the latest readings and asks the subscriptions whose reading
    /// is older than [`OPEN_REFRESH_AGE`] for a new one.
    pub(super) fn open_accounts(&mut self) {
        let view = match self.accounts_view() {
            Ok(view) => view,
            Err(error) => {
                self.flash(error.to_string());
                return;
            }
        };
        let stale = subscriptions(&view, |account| stale(account, view.now_ms));
        self.exhausted_task = None;
        self.accounts_modal.open(view);
        if !stale.is_empty() {
            self.fetch_quotas(stale);
        }
    }

    pub(super) fn accounts_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let provider = self.accounts_modal.provider().map(str::to_owned);
        let action = self.accounts_modal.handle_key(key);
        self.handle_accounts_action(provider, action)
    }

    pub(super) fn accounts_mouse(&mut self, event: MouseEvent) -> Vec<Action> {
        let provider = self.accounts_modal.provider().map(str::to_owned);
        let action = self.accounts_modal.handle_mouse(event);
        self.handle_accounts_action(provider, action)
    }

    /// `provider` is the one the modal showed before the key, since a choice
    /// on the card closes it.
    fn handle_accounts_action(
        &mut self,
        provider: Option<String>,
        action: AccountsAction,
    ) -> Vec<Action> {
        let Some(provider) = provider else {
            return Vec::new();
        };
        let display = display_name(&provider);
        let mut keep = None;
        let result = match action {
            AccountsAction::Consumed | AccountsAction::Closed => return Vec::new(),
            AccountsAction::Copy(text) => {
                self.copy_to_clipboard(&text);
                return Vec::new();
            }
            AccountsAction::SignIn(account) => {
                self.accounts_modal.close();
                let action =
                    self.login_picker
                        .open_provider(self.storage.clone(), &provider, account);
                return self.handle_login_picker_action(action);
            }
            AccountsAction::Refresh => {
                self.refresh_accounts();
                return Vec::new();
            }
            AccountsAction::PickModel => {
                return self.open_model_picker_for(self.exhausted_task.clone());
            }
            AccountsAction::Select { selection, retry } => {
                select_account(&self.storage, &provider, &selection).map(|()| {
                    self.flash(selected_message(&display, &selection));
                    if retry {
                        self.retry_now();
                    }
                })
            }
            AccountsAction::UseForRun(name) => {
                self.flash(format!(
                    "{display} requests go to {name} until Caudra exits"
                ));
                set_process_selection(&provider, Some(AccountSelection::Pinned(name)));
                self.retry_now();
                Ok(())
            }
            AccountsAction::Rename { from, to } => {
                keep = Some(to.to_string());
                rename_account(&self.storage, &provider, &from, &to).map(|()| {
                    follow_rename(self.routed_account.as_mut(), &provider, &from, &to);
                })
            }
            AccountsAction::Remove(name) => {
                forget_account(&self.storage, &provider, &name).map(drop)
            }
            AccountsAction::Move { name, offset } => {
                keep = Some(name.to_string());
                move_account(&provider, &name, offset).map(drop)
            }
            AccountsAction::Strategy(strategy) => set_strategy(&provider, strategy),
            AccountsAction::Thresholds {
                switch_below,
                prefer_below,
            } => set_thresholds(&provider, switch_below, prefer_below),
            AccountsAction::ProviderOrder(order) => set_provider_order(&order),
            AccountsAction::Browse => Ok(()),
        };
        self.reload_accounts(result.err().map(|error| error.to_string()));
        if let Some(name) = keep {
            self.accounts_modal.select(&provider, &name);
        }
        Vec::new()
    }

    /// Asks every signed-in subscription for its quota off the UI thread;
    /// [`Self::poll_accounts_refresh`] redraws the list once all have answered.
    fn refresh_accounts(&mut self) {
        let accounts = match self.accounts_view() {
            Ok(view) => subscriptions(&view, |_| true),
            Err(error) => {
                self.accounts_modal.show_error(error.to_string());
                return;
            }
        };
        if accounts.is_empty() {
            self.accounts_modal.show_error(NO_SUBSCRIPTION.into());
            return;
        }
        self.fetch_quotas(accounts);
    }

    fn fetch_quotas(&mut self, accounts: Vec<(String, String)>) {
        let slot = Arc::clone(&self.accounts_refresh);
        smol::spawn(async move {
            let mut failures = Vec::new();
            for (provider, account) in accounts {
                if let Err(error) =
                    fetch_account_usage(&provider, &account, Timeouts::default()).await
                {
                    failures.push(format!("{provider} {account}: {error}"));
                }
            }
            slot.store(Some(Arc::new(failures)));
        })
        .detach();
    }

    pub(super) fn poll_accounts_refresh(&mut self) -> Dirty {
        let Some(failures) = self.accounts_refresh.swap(None) else {
            return Dirty::NO;
        };
        if !self.accounts_modal.is_open() {
            self.reload_usage_accounts();
            return Dirty::YES;
        }
        self.reload_usage_accounts();
        self.reload_accounts((!failures.is_empty()).then(|| failures.join("; ")));
        Dirty::YES
    }

    /// Asks the routed subscription for its quota once per
    /// [`FOOTER_QUOTA_REFRESH`], so the footer follows it between requests.
    pub(super) fn poll_footer_quota(&mut self) -> Dirty {
        let Some(routed) = self.routed_account.as_ref() else {
            return Dirty::NO;
        };
        if self
            .last_footer_quota
            .is_some_and(|last| last.elapsed() < FOOTER_QUOTA_REFRESH)
        {
            return Dirty::NO;
        }
        let subscription = self.usage_accounts.iter().any(|account| {
            account.name == routed.name && account.kind == AccountKind::Subscription
        });
        if subscription {
            let target = (routed.provider.clone(), routed.name.clone());
            self.last_footer_quota = Some(Instant::now());
            self.fetch_quotas(vec![target]);
        }
        Dirty::NO
    }

    fn reload_accounts(&mut self, error: Option<String>) {
        match self.accounts_view() {
            Ok(view) => self.accounts_modal.refresh(view, error),
            Err(error) => self.accounts_modal.show_error(error.to_string()),
        }
    }

    /// Every provider with an account, the model's first. Only the model's
    /// own pool failing to load fails the view; another's is left out.
    fn accounts_view(&self) -> Result<AccountsView, AgentError> {
        let model = &self.state.model;
        let home = model.provider.to_string();
        let mut providers = Vec::new();
        for provider in account_providers(&home) {
            let model_id = (provider == home).then_some(model.id.as_str());
            let pool = match pool_status(&provider, model_id) {
                Ok(pool) => pool,
                Err(error) if provider == home => return Err(error),
                Err(error) => {
                    warn!(%provider, %error, "provider left out of /accounts");
                    continue;
                }
            };
            providers.push(ProviderAccounts {
                display: display_name(&provider),
                current: self
                    .routed_account
                    .as_ref()
                    .filter(|account| account.provider == provider)
                    .map(|account| account.name.clone()),
                provider,
                pool,
            });
        }
        Ok(AccountsView {
            providers,
            order: ProvidersConfig::load().provider_order().to_vec(),
            now_ms: now_ms(),
            clock: self.ui_config.clock_format,
        })
    }

    /// The model's provider's accounts for `/usage`, the one requests go to
    /// first. None when its pool cannot be read: the list is a footnote to
    /// the quota, which says what went wrong on its own.
    pub(super) fn reload_usage_accounts(&mut self) {
        let model = &self.state.model;
        let current = self
            .routed_account
            .as_ref()
            .filter(|account| *account.provider == *model.provider)
            .map(|account| account.name.as_str());
        self.usage_accounts = pool_status(&model.provider, Some(&model.id))
            .map(|pool| current_first(pool, current))
            .unwrap_or_default();
        self.sync_routed_quota();
    }

    fn sync_routed_quota(&mut self) {
        let Some(routed) = self.routed_account.as_mut() else {
            return;
        };
        if let Some(account) = self
            .usage_accounts
            .iter()
            .find(|account| account.name == routed.name)
        {
            routed.left_percent = account.left_percent;
            routed.tightest_window = account.tightest_window.clone();
            routed.tier = account.tier;
        }
    }

    /// Cuts the wait of the request a spent account holds up, as the status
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
    pub(super) fn account_routed(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        account: &RoutedAccount,
        switch: Option<AccountSwitch>,
    ) {
        if main_agent {
            self.routed_account = Some(account.clone());
            self.accounts_modal.stop_waiting();
        }
        let Some(switch) = switch else {
            return;
        };
        let summary = switch_row(
            &display_name(&account.provider),
            &switch,
            &account.name,
            now_ms(),
        );
        self.place_route_row(
            chat_idx,
            main_agent,
            StoredAccountSwitch {
                seq: 0,
                at_ms: now_ms(),
                history_len: self.autopilot_history_len(),
                provider: account.provider.clone(),
                from_account: switch.from,
                to_account: account.name.clone(),
                summary,
            },
        );
    }

    /// Drawn and kept as an account switch is. The main agent's move also
    /// takes the model every session runs on along, so the next turn starts
    /// where this one ended.
    pub(super) fn model_rerouted(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        reroute: Reroute,
    ) -> Vec<Action> {
        let from = display_name(spec_provider(&reroute.from));
        let to_provider = spec_provider(&reroute.to);
        let summary = reroute_row(&from, &display_name(to_provider), &reroute);
        self.place_route_row(
            chat_idx,
            main_agent,
            StoredAccountSwitch {
                seq: 0,
                at_ms: now_ms(),
                history_len: self.autopilot_history_len(),
                provider: to_provider.to_owned(),
                from_account: reroute.from.clone(),
                to_account: reroute.to.clone(),
                summary,
            },
        );
        self.chats[chat_idx].set_producer(Some(Producer {
            model: reroute.to.clone(),
            thinking: None,
        }));
        if main_agent {
            vec![Action::FollowReroute(Box::new(reroute))]
        } else {
            Vec::new()
        }
    }

    /// A row in the chat that moved, kept for a restore only when it is the
    /// main agent's: a subagent starts on its parent's route, so its own
    /// moves are live detail.
    fn place_route_row(&mut self, chat_idx: usize, main_agent: bool, row: StoredAccountSwitch) {
        let summary = row.summary.clone();
        if main_agent {
            self.checkpoint_now();
            self.storage_writer
                .record_account_switch(self.state.session.id, row);
        }
        let chat = &mut self.chats[chat_idx];
        chat.flush();
        chat.push(DisplayMessage::new(DisplayRole::Notice, summary));
    }

    /// The row goes in the chat whose request waits; the card comes up for
    /// the main agent's and for the task on screen, never over another overlay.
    pub(super) fn account_exhausted(
        &mut self,
        chat_idx: usize,
        main_agent: bool,
        exhaustion: AccountExhaustion,
    ) {
        let chat = &mut self.chats[chat_idx];
        chat.flush();
        chat.push(DisplayMessage::new(
            DisplayRole::Error,
            exhausted_row(&display_name(&exhaustion.provider), &exhaustion, now_ms()),
        ));
        let task_on_screen = !main_agent && chat_idx == self.active_chat;
        if !(main_agent || task_on_screen)
            || (self.any_overlay_open() && !self.accounts_modal.is_open())
        {
            return;
        }
        match self.accounts_view() {
            Ok(view) => {
                self.exhausted_task = task_on_screen
                    .then(|| self.active_subagent_id().map(str::to_owned))
                    .flatten();
                self.accounts_modal.show_exhaustion(view, exhaustion);
            }
            Err(error) => warn!(%error, "spent account card unavailable"),
        }
    }

    pub(super) fn account_switch_rows(&self) -> Vec<(LogPlace, DisplayMessage)> {
        self.read_session_log(ACCOUNT_SWITCH_LOG, SessionDatabase::load_account_switches)
            .into_iter()
            .map(|switch| {
                (
                    (switch.history_len, switch.at_ms),
                    DisplayMessage::new(DisplayRole::Notice, switch.summary),
                )
            })
            .collect()
    }
}

fn now_ms() -> u64 {
    u64::try_from(SystemClock::new().now_ms()).unwrap_or_default()
}

/// Only while `provider`, the model's, has another account to move to, and
/// only once a request has said which one it went to.
pub(super) fn account_chip<'a>(
    routed: Option<&'a RoutedAccount>,
    provider: &str,
) -> Option<AccountChip<'a>> {
    routed
        .filter(|account| account.pool_size >= MIN_POOL_FOR_CHIP && account.provider == provider)
        .map(|account| AccountChip {
            name: &account.name,
            auto: account.mode == SelectionMode::Auto,
            left_percent: account.left_percent,
            window: account.tightest_window.as_ref(),
            tier: account.tier,
        })
}

/// The chip names a renamed account by its new name before the next request.
fn follow_rename(
    routed: Option<&mut RoutedAccount>,
    provider: &str,
    from: &AccountName,
    to: &AccountName,
) {
    if let Some(account) =
        routed.filter(|account| account.provider == provider && account.name == from.as_str())
    {
        account.name = to.to_string();
    }
}

/// Whether the quota reading, if any, is older than [`OPEN_REFRESH_AGE`].
fn stale(account: &AccountStatus, now_ms: u64) -> bool {
    account.observed_at < now_ms.saturating_sub(OPEN_REFRESH_AGE.as_millis() as u64)
}

/// Every provider's signed-in subscriptions that `wanted` keeps, as
/// `(provider, account)`. Keys report no quota to ask for.
fn subscriptions(
    view: &AccountsView,
    wanted: impl Fn(&AccountStatus) -> bool,
) -> Vec<(String, String)> {
    view.providers
        .iter()
        .flat_map(|pool| {
            pool.pool
                .accounts
                .iter()
                .filter(|account| account.kind == AccountKind::Subscription && wanted(account))
                .map(|account| (pool.provider.clone(), account.name.clone()))
        })
        .collect()
}

/// `current`, else the pinned account, moved to the front.
fn current_first(pool: PoolStatus, current: Option<&str>) -> Vec<AccountStatus> {
    let pinned = match &pool.selection {
        AccountSelection::Pinned(name) => Some(name.as_str()),
        AccountSelection::Auto => None,
    };
    let lead = current.or(pinned).map(str::to_owned);
    let mut accounts = pool.accounts;
    if let Some(index) =
        lead.and_then(|lead| accounts.iter().position(|account| account.name == lead))
    {
        let account = accounts.remove(index);
        accounts.insert(0, account);
    }
    accounts
}

fn selected_message(display: &str, selection: &AccountSelection) -> String {
    match selection {
        AccountSelection::Pinned(name) => format!("{display} requests go to {name}"),
        AccountSelection::Auto => format!("{display} accounts switch automatically"),
    }
}

fn switch_row(provider: &str, switch: &AccountSwitch, to: &str, now_ms: u64) -> String {
    let from = &switch.from;
    let reason = match &switch.reason {
        SwitchReason::Spent {
            window,
            used_percent,
        } => format!("{from} {} {used_percent}% used", window.label()),
        SwitchReason::Low {
            window,
            used_percent,
        } => format!(
            "{from} {} {used_percent}% used while the cache was cold",
            window.label()
        ),
        SwitchReason::RateLimited {
            until_ms: Some(until_ms),
        } if *until_ms > now_ms => format!(
            "{from} rate limited for {}",
            format_elapsed((until_ms - now_ms) / MILLIS_PER_SECOND)
        ),
        SwitchReason::RateLimited { .. } => format!("{from} rate limited"),
        SwitchReason::AuthFailed => format!("{from} refused the sign-in"),
        SwitchReason::ModelUnsupported => format!("{from} does not offer the model"),
        SwitchReason::Rebalanced => format!("{to} had more room while the cache was cold"),
        SwitchReason::Selected => format!("you selected {to}"),
    };
    let row = format!("Switched {provider} account {from} → {to}: {reason}.");
    with_cache_cost(row, switch.cached_tokens)
}

/// `from` and `to` are the providers' display names.
fn reroute_row(from: &str, to: &str, reroute: &Reroute) -> String {
    let model = spec_model(&reroute.to);
    let row = match &reroute.reason {
        RerouteReason::Spent {
            window,
            used_percent,
        } => format!(
            "Switched to {to} {model}: every {from} subscription is spent{}.",
            standing(window.as_ref(), *used_percent)
        ),
        RerouteReason::Low {
            window,
            used_percent,
        } => format!(
            "Switched to {to} {model}: every {from} subscription runs low{} and the cache was cold.",
            standing(window.as_ref(), *used_percent)
        ),
        RerouteReason::Home => {
            format!("Switched back to {to} {model}: its subscriptions have room again.")
        }
        RerouteReason::Rebalanced => format!(
            "Switched to {to} {model}: it comes before {from} in your order and has room again."
        ),
    };
    with_cache_cost(row, reroute.cached_tokens)
}

fn standing(window: Option<&WindowKind>, used_percent: Option<u8>) -> String {
    match (window, used_percent) {
        (Some(window), Some(used_percent)) => format!(" ({} {used_percent}% used)", window.label()),
        _ => String::new(),
    }
}

fn with_cache_cost(mut row: String, cached_tokens: u32) -> String {
    if cached_tokens > 0 {
        row.push_str(&format!(
            " Prompt cache rebuilds (~{} tokens).",
            format_compact(u64::from(cached_tokens))
        ));
    }
    row
}

fn spec_provider(spec: &str) -> &str {
    spec.split_once('/').map_or(spec, |(provider, _)| provider)
}

fn spec_model(spec: &str) -> &str {
    spec.split_once('/').map_or(spec, |(_, model)| model)
}

fn exhausted_row(provider: &str, exhaustion: &AccountExhaustion, now_ms: u64) -> String {
    let mut row = match exhaustion.mode {
        SelectionMode::Pinned => format!("{provider} account {} is spent", exhaustion.account),
        SelectionMode::Auto => format!("Every {provider} account is spent"),
    };
    if let Some(until_ms) = exhaustion.until_ms.filter(|until_ms| *until_ms > now_ms) {
        row.push_str(&format!(
            ", refills in {}",
            format_elapsed((until_ms - now_ms) / MILLIS_PER_SECOND)
        ));
    }
    row.push('.');
    if !exhaustion.alternatives.is_empty() {
        let alternatives: Vec<String> = exhaustion.alternatives.iter().map(alternative).collect();
        row.push_str(&format!(" Others: {}.", alternatives.join(", ")));
    }
    row.push_str(&format!(" {SWITCH_HINT}."));
    row
}

fn alternative(alternative: &AccountAlternative) -> String {
    let name = &alternative.name;
    let standing = match (alternative.billing, alternative.left_percent) {
        (Billing::Api, _) => "pay per token".to_owned(),
        (Billing::Subscription, Some(left)) => format!("{left}% left"),
        (Billing::Subscription, None) => "quota unknown".to_owned(),
    };
    if alternative.fallback {
        format!("{name} {standing} (fallback)")
    } else {
        format!("{name} {standing}")
    }
}

/// The name the user knows the provider by, as `/login` lists it.
fn display_name(provider: &str) -> String {
    resolve_display_name(provider, ProvidersConfig::load().get(provider))
}

#[cfg(test)]
mod tests {
    use caudra_providers::accounts::AccountTier;
    use test_case::test_case;

    use super::*;

    const NOW_MS: u64 = 1_767_225_600_000;
    const HOUR_MS: u64 = 3_600_000;
    const MINUTE_MS: u64 = 60_000;
    const PROVIDER: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const OPENAI: &str = "openai";
    const OPENAI_DISPLAY: &str = "OpenAI";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const API: &str = "api";

    fn switch(reason: SwitchReason, cached_tokens: u32) -> AccountSwitch {
        AccountSwitch {
            from: PERSONAL.into(),
            reason,
            cached_tokens,
        }
    }

    fn exhaustion(
        mode: SelectionMode,
        until_ms: Option<u64>,
        alternatives: Vec<AccountAlternative>,
    ) -> AccountExhaustion {
        AccountExhaustion {
            provider: PROVIDER.into(),
            account: PERSONAL.into(),
            mode,
            until_ms,
            alternatives,
        }
    }

    fn subscription(name: &str, left_percent: Option<u8>) -> AccountAlternative {
        AccountAlternative {
            name: name.into(),
            billing: Billing::Subscription,
            left_percent,
            fallback: false,
        }
    }

    fn metered(name: &str, fallback: bool) -> AccountAlternative {
        AccountAlternative {
            name: name.into(),
            billing: Billing::Api,
            left_percent: None,
            fallback,
        }
    }

    #[test_case(
        switch(SwitchReason::Spent { window: WindowKind::Weekly, used_percent: 96 }, 84_000),
        "Switched Anthropic account personal → work: personal weekly 96% used. Prompt cache rebuilds (~84k tokens)."
        ; "spent_names_the_window_and_the_cache_cost"
    )]
    #[test_case(
        switch(SwitchReason::Low { window: WindowKind::FiveHour, used_percent: 85 }, 0),
        "Switched Anthropic account personal → work: personal 5h 85% used while the cache was cold."
        ; "low_at_a_cold_point_costs_no_cache"
    )]
    #[test_case(
        switch(SwitchReason::RateLimited { until_ms: Some(NOW_MS + 2 * HOUR_MS) }, 0),
        "Switched Anthropic account personal → work: personal rate limited for 2h00m."
        ; "rate_limited_says_for_how_long"
    )]
    #[test_case(
        switch(SwitchReason::RateLimited { until_ms: None }, 0),
        "Switched Anthropic account personal → work: personal rate limited."
        ; "rate_limited_without_a_reset"
    )]
    #[test_case(
        switch(SwitchReason::Selected, 12_000),
        "Switched Anthropic account personal → work: you selected work. Prompt cache rebuilds (~12k tokens)."
        ; "a_selection_names_the_new_account"
    )]
    fn a_switch_row_says_why_and_what_it_cost(switch: AccountSwitch, expected: &str) {
        assert_eq!(switch_row(DISPLAY, &switch, WORK, NOW_MS), expected);
    }

    fn reroute(reason: RerouteReason, cached_tokens: u32) -> Reroute {
        Reroute {
            from: format!("{PROVIDER}/claude-opus-5-5"),
            to: "openai/gpt-6-astra".into(),
            reason,
            cached_tokens,
        }
    }

    #[test_case(
        reroute(RerouteReason::Spent { window: Some(WindowKind::FiveHour), used_percent: Some(97) }, 84_000),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent (5h 97% used). Prompt cache rebuilds (~84k tokens)."
        ; "spent_names_the_window_and_the_cache_cost"
    )]
    #[test_case(
        reroute(RerouteReason::Spent { window: None, used_percent: None }, 0),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent."
        ; "spent_without_a_reading"
    )]
    #[test_case(
        reroute(RerouteReason::Low { window: Some(WindowKind::Weekly), used_percent: Some(91) }, 0),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription runs low (weekly 91% used) and the cache was cold."
        ; "low_moves_at_a_cold_point"
    )]
    #[test_case(
        reroute(RerouteReason::Home, 0),
        "Switched back to OpenAI gpt-6-astra: its subscriptions have room again."
        ; "home_says_back"
    )]
    #[test_case(
        reroute(RerouteReason::Rebalanced, 0),
        "Switched to OpenAI gpt-6-astra: it comes before Anthropic in your order and has room again."
        ; "rebalanced_names_the_order"
    )]
    fn a_reroute_row_names_the_model_and_why(reroute: Reroute, expected: &str) {
        assert_eq!(reroute_row(DISPLAY, OPENAI_DISPLAY, &reroute), expected);
    }

    #[test_case(
        exhaustion(SelectionMode::Pinned, Some(NOW_MS + HOUR_MS), vec![subscription(WORK, Some(62)), metered(API, true)]),
        "Anthropic account personal is spent, refills in 1h00m. Others: work 62% left, api pay per token (fallback). Ctrl+X i chooses another account."
        ; "pinned_lists_where_else_to_go"
    )]
    #[test_case(
        exhaustion(SelectionMode::Auto, None, vec![metered(API, false)]),
        "Every Anthropic account is spent. Others: api pay per token. Ctrl+X i chooses another account."
        ; "auto_offers_the_key_it_will_not_use"
    )]
    #[test_case(
        exhaustion(SelectionMode::Pinned, Some(NOW_MS - HOUR_MS), vec![subscription(WORK, None)]),
        "Anthropic account personal is spent. Others: work quota unknown. Ctrl+X i chooses another account."
        ; "a_past_reset_is_not_shown"
    )]
    fn an_exhausted_row_offers_the_alternatives(exhaustion: AccountExhaustion, expected: &str) {
        assert_eq!(exhausted_row(DISPLAY, &exhaustion, NOW_MS), expected);
    }

    #[test_case(PROVIDER, PERSONAL, WORK ; "the_routed_account_takes_its_new_name")]
    #[test_case(OPENAI, PERSONAL, PERSONAL ; "another_providers_account_is_left_alone")]
    #[test_case(PROVIDER, API, API ; "another_account_is_left_alone")]
    fn a_rename_moves_the_chip(provider: &str, routed_name: &str, expected: &str) {
        let mut routed = RoutedAccount {
            provider: PROVIDER.into(),
            name: routed_name.into(),
            billing: Billing::Subscription,
            mode: SelectionMode::Auto,
            left_percent: None,
            tightest_window: None,
            tier: AccountTier::Healthy,
            pool_size: 2,
        };
        let from = AccountName::new(PERSONAL).unwrap();
        let to = AccountName::new(WORK).unwrap();

        follow_rename(Some(&mut routed), provider, &from, &to);

        assert_eq!(routed.name, expected);
    }

    fn status(name: &str, kind: AccountKind, observed_at: u64) -> AccountStatus {
        AccountStatus {
            name: name.into(),
            kind,
            billing: Billing::from_oauth(kind == AccountKind::Subscription),
            fallback: false,
            configured: false,
            identity: Default::default(),
            masked_key: None,
            env_var: None,
            windows: Vec::new(),
            observed_at,
            blocked_until: None,
            tier: AccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    #[test_case(AccountKind::Subscription, 0, true ; "never_read")]
    #[test_case(AccountKind::Subscription, NOW_MS - 2 * MINUTE_MS, true ; "read_before_the_age")]
    #[test_case(AccountKind::Subscription, NOW_MS - MINUTE_MS / 2, false ; "read_just_now")]
    #[test_case(AccountKind::StoredKey, 0, false ; "a_key_reports_no_quota")]
    #[test_case(AccountKind::SignedOut, 0, false ; "signed_out_cannot_be_asked")]
    fn opening_asks_only_stale_subscriptions(kind: AccountKind, observed_at: u64, asked: bool) {
        let view = AccountsView {
            providers: vec![ProviderAccounts {
                provider: PROVIDER.into(),
                display: DISPLAY.into(),
                pool: PoolStatus {
                    provider: PROVIDER.into(),
                    selection: AccountSelection::Auto,
                    overridden: false,
                    strategy: Default::default(),
                    switch_below: 5,
                    prefer_below: 20,
                    accounts: vec![status(PERSONAL, kind, observed_at)],
                },
                current: None,
            }],
            order: Vec::new(),
            now_ms: NOW_MS,
            clock: Default::default(),
        };
        let expected = [(PROVIDER.to_owned(), PERSONAL.to_owned())];

        assert_eq!(
            subscriptions(&view, |account| stale(account, NOW_MS)) == expected,
            asked
        );
    }
}
