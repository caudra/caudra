//! Provider accounts on the command line: where each provider's accounts
//! stand, which one it uses, the name a login lands under, and signing out.

use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Write};

use color_eyre::Result;
use color_eyre::eyre::{Context, bail};

use caudra_config::atomic_file::Locking;
use caudra_providers::Timeouts;
use caudra_providers::provider_accounts::login_flow::{
    LoginInput, LoginOptions, LoginRequest, begin,
};
use caudra_providers::provider_accounts::{
    LoginCredential, LoginEnd, LoginTarget, PoolStatus, ProviderAccountKind, ProviderAccountStatus,
    ProviderAccountTier, SavedLogin, fetch_provider_account_usage, listed_providers, login_target,
    pool_status, rename_provider_account, save_login, select_provider_account, sign_out,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountName, ProviderAccountSelection,
};

use super::subcmd::PROVIDER_SLUG_WIDTH;

const STATUS_SIGNED_IN: &str = "\x1b[32m✓\x1b[0m";
const STATUS_SIGNED_OUT: &str = "\x1b[31m✗\x1b[0m";
const PINNED_MARKER: &str = "●";
const UNPINNED_MARKER: &str = " ";
const DETAIL_SEPARATOR: &str = " · ";
const LEND_ONLY: &str = "lend only";
const LOGIN_SLASH_COMMAND: &str = "/login";
const MILLIS_PER_MINUTE: u64 = 60_000;
const MINUTES_PER_HOUR: u64 = 60;
const FULL_PERCENT: f32 = 100.0;
const INPUT_CLOSED: &str = "input closed before an answer was entered";
const MENU_ADD: &str = "Add an account";
const MENU_SUBSCRIPTION: &str = "subscription";
const MENU_API_KEY: &str = "API key";
const MENU_SIGNED_OUT: &str = "signed out";
const HUB_SUBSCRIPTION: &str = "hub subscription";
const HUB_KEY: &str = "hub key";
const HUB_UNREACHABLE: &str = "hub unreachable";

/// A provider's header line and one line per provider account, or `None` when it has
/// no provider account to show: none at all, or only the one a keyless provider
/// stands up by itself.
pub(super) fn provider_status(slug: &str, display: &str, refresh: bool) -> Result<Option<String>> {
    if refresh {
        refresh_quotas(slug)?;
    }
    let pool = pool_status(slug, None)?;
    let listed = pool.provider_accounts.iter().any(|provider_account| {
        provider_account.kind != ProviderAccountKind::Keyless || provider_account.configured
    });
    Ok(listed.then(|| render_pool(slug, display, &pool, now_millis())))
}

/// Every login that ended or ends soon, for the terminal UI to show as it
/// starts. One message, since each it shows replaces the last.
pub(super) fn login_end_notice() -> Option<String> {
    let now_ms = now_millis();
    let ends: Vec<_> = listed_providers()
        .iter()
        .filter_map(|slug| pool_status(slug, None).ok())
        .flat_map(|pool| login_ends(&pool, now_ms))
        .collect();
    (!ends.is_empty()).then(|| format!("{} ({LOGIN_SLASH_COMMAND})", ends.join(DETAIL_SEPARATOR)))
}

fn login_ends(pool: &PoolStatus, now_ms: u64) -> Vec<String> {
    pool.provider_accounts
        .iter()
        .filter_map(|provider_account| {
            let end = provider_account.login_end(now_ms)?;
            Some(format!(
                "{} account {}: {end}",
                pool.provider, provider_account.name
            ))
        })
        .collect()
}

/// Asks every subscription of the slug for its quota, so the listing shows
/// today's numbers rather than the last response's.
fn refresh_quotas(slug: &str) -> Result<()> {
    let pool = pool_status(slug, None)?;
    let subscriptions = pool
        .provider_accounts
        .iter()
        .filter(|provider_account| provider_account.reads_own_quota());
    for provider_account in subscriptions {
        let fetched = smol::block_on(fetch_provider_account_usage(
            slug,
            &provider_account.name,
            Timeouts::default(),
        ));
        if let Err(error) = fetched {
            eprintln!(
                "  {slug}:{}: quota refresh failed: {error}",
                provider_account.name
            );
        }
    }
    Ok(())
}

fn render_pool(slug: &str, display: &str, pool: &PoolStatus, now_ms: u64) -> String {
    let signed_in = pool.provider_accounts.iter().any(|provider_account| {
        provider_account.kind != ProviderAccountKind::SignedOut
            && provider_account.login_end(now_ms) != Some(LoginEnd::Ended)
    });
    let badge = if signed_in {
        STATUS_SIGNED_IN
    } else {
        STATUS_SIGNED_OUT
    };
    let mut output = format!("  {badge} {slug:<PROVIDER_SLUG_WIDTH$} {display}");
    if let Some(selection) = selection_label(pool) {
        let _ = write!(output, "{DETAIL_SEPARATOR}{selection}");
    }
    output.push('\n');
    let width = pool
        .provider_accounts
        .iter()
        .map(|provider_account| provider_account.name.len())
        .max()
        .unwrap_or_default();
    for provider_account in &pool.provider_accounts {
        let pinned = matches!(&pool.selection, ProviderAccountSelection::Pinned(name) if name.as_str() == provider_account.name);
        let marker = if pinned {
            PINNED_MARKER
        } else {
            UNPINNED_MARKER
        };
        let _ = writeln!(
            output,
            "    {marker} {:<width$}  {}",
            provider_account.name,
            provider_account_detail(slug, provider_account, now_ms)
        );
    }
    output
}

/// Auto with a single provider account has nothing to choose between, so it goes
/// unsaid.
fn selection_label(pool: &PoolStatus) -> Option<String> {
    let label = match &pool.selection {
        ProviderAccountSelection::Auto if pool.provider_accounts.len() < 2 => return None,
        ProviderAccountSelection::Auto => format!("auto, {}", pool.strategy.as_str()),
        ProviderAccountSelection::Pinned(name) => format!("pinned to {name}"),
    };
    Some(if pool.overridden {
        format!("{label} for this run")
    } else {
        label
    })
}

fn provider_account_detail(
    slug: &str,
    provider_account: &ProviderAccountStatus,
    now_ms: u64,
) -> String {
    let masked = provider_account.masked_key.as_deref().unwrap_or_default();
    let mut details = vec![match provider_account.kind {
        ProviderAccountKind::Subscription => "subscription".to_owned(),
        ProviderAccountKind::StoredKey => format!("key {masked}"),
        ProviderAccountKind::ConfigKey => format!("key {masked} from providers.toml"),
        ProviderAccountKind::EnvKey => {
            format!(
                "via {}",
                provider_account.env_var.as_deref().unwrap_or_default()
            )
        }
        ProviderAccountKind::Keyless => "no key needed".to_owned(),
        ProviderAccountKind::SignedOut => format!(
            "signed out (run: caudra auth login {slug} --name {})",
            provider_account.name
        ),
        ProviderAccountKind::HubSubscription => HUB_SUBSCRIPTION.to_owned(),
        ProviderAccountKind::HubKey => HUB_KEY.to_owned(),
        ProviderAccountKind::HubUnreachable => HUB_UNREACHABLE.to_owned(),
    }];
    let AccountIdentity {
        email,
        organization,
        plan,
        ..
    } = &provider_account.identity;
    details.extend(email.as_ref().or(organization.as_ref()).cloned());
    details.extend(plan.clone());
    let login_end = provider_account.login_end(now_ms);
    details.extend(login_end.map(|end| {
        format!(
            "{end} (run: caudra auth login {slug} --name {})",
            provider_account.name
        )
    }));
    if provider_account.fallback {
        details.push("fallback".to_owned());
    }
    if provider_account.lend_only {
        details.push(LEND_ONLY.to_owned());
    }
    details.extend(provider_account.windows.iter().map(|window| {
        let left = (FULL_PERCENT - window.used_percent)
            .round()
            .clamp(0.0, FULL_PERCENT);
        format!("{} {left}% left", window.kind.label())
    }));
    match provider_account.blocked_until {
        Some(until_ms) => details.push(format!(
            "blocked for {}",
            format_wait(until_ms.saturating_sub(now_ms))
        )),
        None if provider_account.tier == ProviderAccountTier::Spent
            && login_end != Some(LoginEnd::Ended)
            && provider_account.kind != ProviderAccountKind::SignedOut =>
        {
            details.push("spent".to_owned());
        }
        None => {}
    }
    details.join(DETAIL_SEPARATOR)
}

fn format_wait(millis: u64) -> String {
    let minutes = millis.div_ceil(MILLIS_PER_MINUTE);
    match (minutes / MINUTES_PER_HOUR, minutes % MINUTES_PER_HOUR) {
        (0, minutes) => format!("{minutes}m"),
        (hours, minutes) => format!("{hours}h{minutes:02}m"),
    }
}

/// `caudra auth use`: a pin must name a provider account that is signed in, since
/// every request would fail on one that is not.
pub(super) fn use_provider_account(
    storage: &StateDir,
    slug: &str,
    selection: &ProviderAccountSelection,
) -> Result<()> {
    let pool = pool_status(slug, None)?;
    if let ProviderAccountSelection::Pinned(name) = selection {
        match pool
            .provider_accounts
            .iter()
            .find(|provider_account| provider_account.name == name.as_str())
        {
            None => bail!("{slug} has no account named `{name}`; see caudra auth status"),
            Some(provider_account)
                if provider_account.kind == ProviderAccountKind::SignedOut
                    || provider_account.login_ended() =>
            {
                bail!(
                    "{slug} account `{name}` is signed out; run: caudra auth login {slug} --name {name}"
                )
            }
            Some(provider_account)
                if provider_account.kind == ProviderAccountKind::HubUnreachable =>
            {
                bail!(
                    "{slug} account `{name}` is lent by a hub this machine cannot reach, so it cannot be pinned"
                )
            }
            Some(_) => {}
        }
    }
    select_provider_account(storage, slug, selection)?;
    match selection {
        ProviderAccountSelection::Auto => {
            println!("{slug} now switches accounts automatically.")
        }
        ProviderAccountSelection::Pinned(name) => println!("{slug} now uses account `{name}`."),
    }
    if pool.overridden {
        println!("--account or CAUDRA_ACCOUNT still decides for the run that sets it.");
    }
    Ok(())
}

pub(super) fn rename(
    storage: &StateDir,
    slug: &str,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
) -> Result<()> {
    rename_provider_account(storage, slug, None, Locking::BestEffort, from, to)?;
    println!("Renamed {slug} account `{from}` to `{to}`.");
    Ok(())
}

/// Signs out of the named provider account, of every one with `all`, or of the only
/// one. A provider account read from the environment cannot be signed out of here.
pub(super) fn logout(
    storage: &StateDir,
    slug: &str,
    name: Option<ProviderAccountName>,
    all: bool,
) -> Result<()> {
    let pool = pool_status(slug, None)?;
    let stored: Vec<&ProviderAccountStatus> = pool
        .provider_accounts
        .iter()
        .filter(|provider_account| {
            matches!(
                provider_account.kind,
                ProviderAccountKind::Subscription | ProviderAccountKind::StoredKey
            )
        })
        .collect();
    let targets: Vec<ProviderAccountName> = match name {
        Some(name) => {
            if let Some(provider_account) = pool.provider_accounts.iter().find(|provider_account| {
                provider_account.name == name.as_str()
                    && provider_account.kind == ProviderAccountKind::EnvKey
            }) {
                bail!(
                    "{slug} account `{name}` comes from {}; unset it instead",
                    provider_account.env_var.as_deref().unwrap_or_default()
                );
            }
            vec![name]
        }
        None => match stored.as_slice() {
            [] => {
                println!("Not currently logged in to '{slug}'.");
                return Ok(());
            }
            [only] => vec![only.name.parse()?],
            _ if all => stored
                .iter()
                .map(|provider_account| provider_account.name.parse::<ProviderAccountName>())
                .collect::<Result<Vec<_>, _>>()?,
            many => {
                let names: Vec<&str> = many
                    .iter()
                    .map(|provider_account| provider_account.name.as_str())
                    .collect();
                bail!(
                    "{slug} has {} signed-in accounts ({}); name one or pass --all",
                    names.len(),
                    names.join(", ")
                );
            }
        },
    };
    for name in targets {
        let signed_out = sign_out(storage, slug, &name)?;
        if signed_out.had_credential {
            println!("Signed out of {slug} account `{name}`.");
        } else {
            println!("{slug} account `{name}` was not signed in.");
        }
        if signed_out.unpinned {
            println!("It was pinned, so {slug} switches accounts automatically again.");
        }
    }
    Ok(())
}

/// Stores a key a user entered as a provider account of the slug.
pub(super) fn save_key(
    storage: &StateDir,
    slug: &str,
    api_key: String,
    name: Option<ProviderAccountName>,
) -> Result<SavedLogin> {
    let request = LoginRequest::ApiKey {
        provider: slug.to_owned(),
    };
    let finished = begin(request, &LoginOptions::default())?.finish(LoginInput::ApiKey(api_key))?;
    save(storage, slug, finished.credential, name)
}

/// Stores `login` under `name`, or where [`login_name`] puts it, and says
/// which provider account it landed in.
pub(super) fn save(
    storage: &StateDir,
    slug: &str,
    login: LoginCredential,
    name: Option<ProviderAccountName>,
) -> Result<SavedLogin> {
    let name = match name {
        Some(name) => Some(name),
        None => login_name(storage, slug, &login)?,
    };
    let saved = save_login(storage, slug, login, name.as_ref())?;
    let verb = if saved.refreshed { "Updated" } else { "Added" };
    println!(
        "  {STATUS_SIGNED_IN} {verb} {} account `{}`",
        saved.id.provider, saved.id.name
    );
    Ok(saved)
}

/// Which provider account a login with no `--name` is for. A provider with provider accounts a
/// login can renew asks at a terminal; anywhere else, or with none, the
/// login lands as [`login_name`] decides.
pub(super) fn pick_provider_account(slug: &str) -> Result<Option<ProviderAccountName>> {
    if !io::stdin().is_terminal() {
        return Ok(None);
    }
    let provider_accounts = pool_status(slug, None)
        .map(|pool| pool.provider_accounts)
        .unwrap_or_default();
    let mut menu = provider_account_menu(&provider_accounts);
    if menu.is_empty() {
        return Ok(None);
    }
    println!();
    for (number, (label, _)) in menu.iter().enumerate() {
        println!("  {}. {label}", number + 1);
    }
    print!("  Select [1-{}] (Enter adds): ", menu.len());
    io::stdout().flush()?;
    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        bail!(INPUT_CLOSED);
    }
    let typed = input.trim();
    if typed.is_empty() {
        return Ok(None);
    }
    let number: usize = typed.parse().context("enter a number")?;
    if number == 0 || number > menu.len() {
        bail!("invalid selection");
    }
    Ok(menu.swap_remove(number - 1).1)
}

/// "Add an account" and a way to sign in again to each provider account a login can
/// renew, or nothing while there is none.
fn provider_account_menu(
    provider_accounts: &[ProviderAccountStatus],
) -> Vec<(String, Option<ProviderAccountName>)> {
    let again: Vec<_> = provider_accounts
        .iter()
        .filter_map(|provider_account| {
            let detail = match provider_account.kind {
                ProviderAccountKind::Subscription => provider_account
                    .identity
                    .email
                    .clone()
                    .unwrap_or_else(|| MENU_SUBSCRIPTION.into()),
                ProviderAccountKind::StoredKey => MENU_API_KEY.into(),
                ProviderAccountKind::SignedOut => MENU_SIGNED_OUT.into(),
                _ => return None,
            };
            let name = provider_account.name.parse().ok()?;
            Some((
                format!(
                    "Update account {}{DETAIL_SEPARATOR}{detail}",
                    provider_account.name
                ),
                Some(name),
            ))
        })
        .collect();
    if again.is_empty() {
        return again;
    }
    std::iter::once((MENU_ADD.into(), None))
        .chain(again)
        .collect()
}

/// A login that signs in as a provider account already stored refreshes it. Any
/// other is new: it fills the first provider account `providers.toml` lists as signed
/// out, or else takes a name drawn from who it signs in as. The user confirms
/// that name at a terminal once the provider has provider accounts to tell apart.
fn login_name(
    storage: &StateDir,
    slug: &str,
    login: &LoginCredential,
) -> Result<Option<ProviderAccountName>> {
    let LoginTarget::New(suggested) = login_target(storage, slug, login)? else {
        return Ok(None);
    };
    let provider_accounts = pool_status(slug, None)
        .map(|pool| pool.provider_accounts)
        .unwrap_or_default();
    let default = provider_accounts
        .iter()
        .find(|provider_account| provider_account.kind == ProviderAccountKind::SignedOut)
        .and_then(|provider_account| provider_account.name.parse().ok())
        .unwrap_or(suggested);
    if provider_accounts.is_empty() || !io::stdin().is_terminal() {
        return Ok(Some(default));
    }
    print!("  Account name [{default}]: ");
    io::stdout().flush()?;
    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        bail!(INPUT_CLOSED);
    }
    let typed = input.trim();
    if typed.is_empty() {
        return Ok(Some(default));
    }
    let name: ProviderAccountName = typed.parse().context("account name")?;
    let taken = provider_accounts.iter().any(|provider_account| {
        provider_account.name == name.as_str()
            && provider_account.kind != ProviderAccountKind::SignedOut
    });
    if taken {
        bail!("{slug} already has an account named `{name}`; pass --name {name} to replace it");
    }
    Ok(Some(name))
}

/// Hidden at a terminal; read as a line otherwise, so a key can be piped in.
pub(super) fn read_key(prompt: &str) -> Result<String> {
    if io::stdin().is_terminal() {
        let key = rpassword::prompt_password(prompt).context("read hidden API key")?;
        return Ok(key.trim().to_owned());
    }
    print!("{prompt}");
    io::stdout().flush()?;
    Ok(read_key_line(&mut io::stdin().lock())?)
}

/// One trimmed line, where input that has ended reads as an empty line,
/// the same as Enter.
fn read_key_line(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use caudra_config::providers::SwitchStrategy;
    use caudra_providers::Billing;
    use caudra_providers::provider_accounts::{QuotaWindow, WindowKind};
    use test_case::test_case;

    use super::*;

    const NOW_MS: u64 = 1_767_225_600_000;
    const HOUR_MS: u64 = 3_600_000;
    const SLUG: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const EMAIL: &str = "me@example.com";
    const MASKED: &str = "sk-…a1b2";
    const ENV_VAR: &str = "ANTHROPIC_API_KEY";
    const KEY_LINE: &str = "sk-key";

    fn provider_account(name: &str, kind: ProviderAccountKind) -> ProviderAccountStatus {
        ProviderAccountStatus {
            name: name.into(),
            hub_provider_account: None,
            hub: None,
            kind,
            billing: Billing::from_oauth(kind == ProviderAccountKind::Subscription),
            fallback: false,
            lend_only: false,
            configured: false,
            identity: AccountIdentity::default(),
            login_ends_at: None,
            masked_key: None,
            env_var: None,
            windows: Vec::new(),
            observed_at: 0,
            read_at: 0,
            blocked_until: None,
            tier: ProviderAccountTier::Healthy,
            left_percent: None,
            tightest_window: None,
        }
    }

    #[test_case(b"" ; "input_that_has_ended")]
    #[test_case(b"\n" ; "an_empty_line")]
    #[test_case(b"  \n" ; "a_blank_line")]
    fn a_missing_key_reads_as_enter(input: &[u8]) {
        assert_eq!(read_key_line(&mut &input[..]).unwrap(), "");
    }

    #[test]
    fn a_key_line_reads_trimmed() {
        assert_eq!(
            read_key_line(&mut &b"  sk-key  \nmore\n"[..]).unwrap(),
            KEY_LINE
        );
    }

    fn pool(
        selection: ProviderAccountSelection,
        provider_accounts: Vec<ProviderAccountStatus>,
    ) -> PoolStatus {
        PoolStatus {
            provider: SLUG.into(),
            selection,
            overridden: false,
            strategy: SwitchStrategy::Ordered,
            switch_below: 5,
            prefer_below: 20,
            windows: None,
            provider_accounts,
            next: None,
        }
    }

    fn pinned(name: &str) -> ProviderAccountSelection {
        ProviderAccountSelection::Pinned(name.parse().unwrap())
    }

    #[test_case(ProviderAccountSelection::Auto, 1, false => None ; "auto_alone_goes_unsaid")]
    #[test_case(ProviderAccountSelection::Auto, 2, false => Some("auto, ordered".to_owned()) ; "auto_names_the_strategy")]
    #[test_case(pinned(PERSONAL), 1, false => Some("pinned to personal".to_owned()) ; "a_pin_is_always_said")]
    #[test_case(pinned(PERSONAL), 2, true => Some("pinned to personal for this run".to_owned()) ; "an_override_says_it_is_for_this_run")]
    fn the_selection_is_said_when_it_matters(
        selection: ProviderAccountSelection,
        provider_accounts: usize,
        overridden: bool,
    ) -> Option<String> {
        let names = [PERSONAL, WORK];
        let mut pool = pool(
            selection,
            names[..provider_accounts]
                .iter()
                .map(|name| provider_account(name, ProviderAccountKind::Subscription))
                .collect(),
        );
        pool.overridden = overridden;
        selection_label(&pool)
    }

    #[test_case(&[], &[] ; "no_provider_accounts_asks_nothing")]
    #[test_case(&[(WORK, ProviderAccountKind::EnvKey)], &[] ; "an_env_key_cannot_be_renewed")]
    #[test_case(
        &[(WORK, ProviderAccountKind::Subscription)],
        &[MENU_ADD, "Update account work · subscription"]
        ; "a_subscription_can_be_signed_in_again"
    )]
    #[test_case(
        &[(WORK, ProviderAccountKind::SignedOut), (PERSONAL, ProviderAccountKind::StoredKey), ("env", ProviderAccountKind::EnvKey)],
        &[MENU_ADD, "Update account work · signed out", "Update account personal · API key"]
        ; "signed_out_and_stored_keys_are_listed"
    )]
    fn the_provider_account_menu_offers_what_a_login_can_renew(
        provider_accounts: &[(&str, ProviderAccountKind)],
        expected: &[&str],
    ) {
        let provider_accounts: Vec<_> = provider_accounts
            .iter()
            .map(|(name, kind)| provider_account(name, *kind))
            .collect();
        let labels: Vec<_> = provider_account_menu(&provider_accounts)
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        assert_eq!(labels, expected);
    }

    fn subscription_with_quota() -> ProviderAccountStatus {
        ProviderAccountStatus {
            identity: AccountIdentity {
                email: Some(EMAIL.into()),
                plan: Some("Max".into()),
                ..AccountIdentity::default()
            },
            windows: vec![
                QuotaWindow::new(WindowKind::FiveHour, 59.4, None),
                QuotaWindow::new(WindowKind::Weekly, 18.0, None),
            ],
            ..provider_account(PERSONAL, ProviderAccountKind::Subscription)
        }
    }

    fn blocked_key() -> ProviderAccountStatus {
        ProviderAccountStatus {
            masked_key: Some(MASKED.into()),
            fallback: true,
            blocked_until: Some(NOW_MS + 2 * HOUR_MS + 1),
            tier: ProviderAccountTier::Spent,
            ..provider_account(WORK, ProviderAccountKind::StoredKey)
        }
    }

    fn login_ending(at: u64) -> ProviderAccountStatus {
        ProviderAccountStatus {
            login_ends_at: Some(at),
            tier: ProviderAccountTier::Healthy,
            ..provider_account(WORK, ProviderAccountKind::Subscription)
        }
    }

    #[test]
    fn startup_names_only_the_logins_that_need_a_sign_in() {
        let pool = pool(
            ProviderAccountSelection::Auto,
            vec![
                provider_account(PERSONAL, ProviderAccountKind::Subscription),
                login_ending(NOW_MS + 5 * HOUR_MS),
            ],
        );

        assert_eq!(
            login_ends(&pool, NOW_MS),
            ["anthropic account work: sign in again within 5h"]
        );
    }

    fn env_key() -> ProviderAccountStatus {
        ProviderAccountStatus {
            env_var: Some(ENV_VAR.into()),
            tier: ProviderAccountTier::Spent,
            ..provider_account(WORK, ProviderAccountKind::EnvKey)
        }
    }

    #[test_case(subscription_with_quota(), "subscription · me@example.com · Max · 5h 41% left · weekly 82% left" ; "a_subscription_shows_who_and_its_windows")]
    #[test_case(blocked_key(), "key sk-…a1b2 · fallback · blocked for 2h01m" ; "a_blocked_key_says_for_how_long")]
    #[test_case(env_key(), "via ANTHROPIC_API_KEY · spent" ; "a_spent_env_key")]
    #[test_case(ProviderAccountStatus { lend_only: true, ..provider_account(WORK, ProviderAccountKind::Subscription) }, "subscription · lend only" ; "a_lend_only_provider_account_says_so")]
    #[test_case(login_ending(NOW_MS + 50 * HOUR_MS), "subscription · sign in again within 2d (run: caudra auth login anthropic --name work)" ; "a_login_that_ends_soon")]
    #[test_case(login_ending(NOW_MS), "subscription · login ended (run: caudra auth login anthropic --name work)" ; "a_login_that_ended")]
    #[test_case(login_ending(NOW_MS + 73 * HOUR_MS), "subscription" ; "a_login_that_ends_later")]
    #[test_case(provider_account(WORK, ProviderAccountKind::SignedOut), "signed out (run: caudra auth login anthropic --name work)" ; "a_signed_out_entry_says_how_to_sign_in")]
    fn each_provider_account_says_where_it_stands(
        provider_account: ProviderAccountStatus,
        expected: &str,
    ) {
        assert_eq!(
            provider_account_detail(SLUG, &provider_account, NOW_MS),
            expected
        );
    }

    #[test]
    fn a_pool_lists_its_provider_accounts_under_the_provider_and_marks_the_pin() {
        let pool = pool(
            pinned(WORK),
            vec![
                provider_account(PERSONAL, ProviderAccountKind::Subscription),
                provider_account(WORK, ProviderAccountKind::SignedOut),
            ],
        );

        let rendered = render_pool(SLUG, DISPLAY, &pool, NOW_MS);

        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains(STATUS_SIGNED_IN));
        assert!(lines[0].ends_with("Anthropic · pinned to work"));
        assert_eq!(lines[1], "      personal  subscription");
        assert!(lines[2].starts_with(&format!("    {PINNED_MARKER} work      signed out")));
    }

    #[test_case(0 => "0m" ; "nothing")]
    #[test_case(1 => "1m" ; "rounds_up_to_a_minute")]
    #[test_case(59 * 60_000 => "59m" ; "under_an_hour")]
    #[test_case(HOUR_MS + 5 * 60_000 => "1h05m" ; "hours_and_minutes")]
    fn waits_read_in_hours_and_minutes(millis: u64) -> String {
        format_wait(millis)
    }
}
