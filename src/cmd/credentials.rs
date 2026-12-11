//! Provider credentials on the command line: where each provider's credentials
//! stand, which one it uses, the name a login lands under, and signing out.

use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};

use color_eyre::Result;
use color_eyre::eyre::{Context, bail};

use caudra_providers::Timeouts;
use caudra_providers::provider_accounts::login_flow::{
    LoginInput, LoginOptions, LoginRequest, begin,
};
use caudra_providers::provider_accounts::{
    LoginCredential, LoginTarget, PoolStatus, ProviderAccountKind, ProviderAccountStatus,
    ProviderAccountTier, SavedLogin, fetch_provider_account_usage, login_target, pool_status,
    rename_provider_account, save_login, select_provider_account, sign_out,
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
const MILLIS_PER_MINUTE: u64 = 60_000;
const MINUTES_PER_HOUR: u64 = 60;
const FULL_PERCENT: f32 = 100.0;
const INPUT_CLOSED: &str = "input closed before an answer was entered";
const MENU_ADD: &str = "Add a credential";
const MENU_SUBSCRIPTION: &str = "subscription";
const MENU_API_KEY: &str = "API key";
const MENU_SIGNED_OUT: &str = "signed out";
const HUB_SUBSCRIPTION: &str = "hub subscription";
const HUB_KEY: &str = "hub key";
const HUB_UNREACHABLE: &str = "hub unreachable";

/// A provider's header line and one line per credential, or `None` when it has
/// no credential to show: none at all, or only the one a keyless provider
/// stands up by itself.
pub(super) fn provider_status(slug: &str, display: &str, refresh: bool) -> Result<Option<String>> {
    if refresh {
        refresh_quotas(slug)?;
    }
    let pool = pool_status(slug, None)?;
    let listed = pool
        .provider_accounts
        .iter()
        .any(|credential| credential.kind != ProviderAccountKind::Keyless || credential.configured);
    Ok(listed.then(|| render_pool(slug, display, &pool, now_millis())))
}

/// Asks every subscription of the slug for its quota, so the listing shows
/// today's numbers rather than the last response's.
fn refresh_quotas(slug: &str) -> Result<()> {
    let pool = pool_status(slug, None)?;
    let subscriptions = pool
        .provider_accounts
        .iter()
        .filter(|credential| credential.reads_own_quota());
    for credential in subscriptions {
        let fetched = smol::block_on(fetch_provider_account_usage(
            slug,
            &credential.name,
            Timeouts::default(),
        ));
        if let Err(error) = fetched {
            eprintln!(
                "  {slug}:{}: quota refresh failed: {error}",
                credential.name
            );
        }
    }
    Ok(())
}

fn render_pool(slug: &str, display: &str, pool: &PoolStatus, now_ms: u64) -> String {
    let signed_in = pool
        .provider_accounts
        .iter()
        .any(|credential| credential.kind != ProviderAccountKind::SignedOut);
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
        .map(|credential| credential.name.len())
        .max()
        .unwrap_or_default();
    for credential in &pool.provider_accounts {
        let pinned = matches!(&pool.selection, ProviderAccountSelection::Pinned(name) if name.as_str() == credential.name);
        let marker = if pinned {
            PINNED_MARKER
        } else {
            UNPINNED_MARKER
        };
        let _ = writeln!(
            output,
            "    {marker} {:<width$}  {}",
            credential.name,
            credential_detail(slug, credential, now_ms)
        );
    }
    output
}

/// Auto with a single credential has nothing to choose between, so it goes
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

fn credential_detail(slug: &str, credential: &ProviderAccountStatus, now_ms: u64) -> String {
    let masked = credential.masked_key.as_deref().unwrap_or_default();
    let mut details = vec![match credential.kind {
        ProviderAccountKind::Subscription => "subscription".to_owned(),
        ProviderAccountKind::StoredKey => format!("key {masked}"),
        ProviderAccountKind::ConfigKey => format!("key {masked} from providers.toml"),
        ProviderAccountKind::EnvKey => {
            format!("via {}", credential.env_var.as_deref().unwrap_or_default())
        }
        ProviderAccountKind::Keyless => "no key needed".to_owned(),
        ProviderAccountKind::SignedOut => format!(
            "signed out (run: caudra auth login {slug} --name {})",
            credential.name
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
    } = &credential.identity;
    details.extend(email.as_ref().or(organization.as_ref()).cloned());
    details.extend(plan.clone());
    if credential.fallback {
        details.push("fallback".to_owned());
    }
    if credential.lend_only {
        details.push(LEND_ONLY.to_owned());
    }
    details.extend(credential.windows.iter().map(|window| {
        let left = (FULL_PERCENT - window.used_percent)
            .round()
            .clamp(0.0, FULL_PERCENT);
        format!("{} {left}% left", window.kind.label())
    }));
    match credential.blocked_until {
        Some(until_ms) => details.push(format!(
            "blocked for {}",
            format_wait(until_ms.saturating_sub(now_ms))
        )),
        None if credential.tier == ProviderAccountTier::Spent
            && credential.kind != ProviderAccountKind::SignedOut =>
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

/// `caudra auth use`: a pin must name a credential that is signed in, since
/// every request would fail on one that is not.
pub(super) fn use_credential(
    storage: &StateDir,
    slug: &str,
    selection: &ProviderAccountSelection,
) -> Result<()> {
    let pool = pool_status(slug, None)?;
    if let ProviderAccountSelection::Pinned(name) = selection {
        match pool
            .provider_accounts
            .iter()
            .find(|credential| credential.name == name.as_str())
        {
            None => bail!("{slug} has no credential named `{name}`; see caudra auth status"),
            Some(credential) if credential.kind == ProviderAccountKind::SignedOut => {
                bail!(
                    "{slug} credential `{name}` is signed out; run: caudra auth login {slug} --name {name}"
                )
            }
            Some(credential) if credential.kind == ProviderAccountKind::HubUnreachable => {
                bail!(
                    "{slug} credential `{name}` is lent by a hub this machine cannot reach, so it cannot be pinned"
                )
            }
            Some(_) => {}
        }
    }
    select_provider_account(storage, slug, selection)?;
    match selection {
        ProviderAccountSelection::Auto => {
            println!("{slug} now switches credentials automatically.")
        }
        ProviderAccountSelection::Pinned(name) => println!("{slug} now uses credential `{name}`."),
    }
    if pool.overridden {
        println!("--credential or CAUDRA_CREDENTIAL still decides for the run that sets it.");
    }
    Ok(())
}

pub(super) fn rename(
    storage: &StateDir,
    slug: &str,
    from: &ProviderAccountName,
    to: &ProviderAccountName,
) -> Result<()> {
    rename_provider_account(storage, slug, from, to)?;
    println!("Renamed {slug} credential `{from}` to `{to}`.");
    Ok(())
}

/// Signs out of the named credential, of every one with `all`, or of the only
/// one. A credential read from the environment cannot be signed out of here.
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
        .filter(|credential| {
            matches!(
                credential.kind,
                ProviderAccountKind::Subscription | ProviderAccountKind::StoredKey
            )
        })
        .collect();
    let targets: Vec<ProviderAccountName> = match name {
        Some(name) => {
            if let Some(credential) = pool.provider_accounts.iter().find(|credential| {
                credential.name == name.as_str() && credential.kind == ProviderAccountKind::EnvKey
            }) {
                bail!(
                    "{slug} credential `{name}` comes from {}; unset it instead",
                    credential.env_var.as_deref().unwrap_or_default()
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
                .map(|credential| credential.name.parse::<ProviderAccountName>())
                .collect::<Result<Vec<_>, _>>()?,
            many => {
                let names: Vec<&str> = many
                    .iter()
                    .map(|credential| credential.name.as_str())
                    .collect();
                bail!(
                    "{slug} has {} signed-in credentials ({}); name one or pass --all",
                    names.len(),
                    names.join(", ")
                );
            }
        },
    };
    for name in targets {
        let signed_out = sign_out(storage, slug, &name)?;
        if signed_out.had_credential {
            println!("Signed out of {slug} credential `{name}`.");
        } else {
            println!("{slug} credential `{name}` was not signed in.");
        }
        if signed_out.unpinned {
            println!("It was pinned, so {slug} switches credentials automatically again.");
        }
    }
    Ok(())
}

/// Stores a key a user entered as a credential of the slug.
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
/// which credential it landed in.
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
        "  {STATUS_SIGNED_IN} {verb} {} credential `{}`",
        saved.id.provider, saved.id.name
    );
    Ok(saved)
}

/// Which credential a login with no `--name` is for. A provider with credentials a
/// login can renew asks at a terminal; anywhere else, or with none, the
/// login lands as [`login_name`] decides.
pub(super) fn pick_credential(slug: &str) -> Result<Option<ProviderAccountName>> {
    if !io::stdin().is_terminal() {
        return Ok(None);
    }
    let credentials = pool_status(slug, None)
        .map(|pool| pool.provider_accounts)
        .unwrap_or_default();
    let mut menu = credential_menu(&credentials);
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

/// "Add a credential" and a way to sign in again to each credential a login can
/// renew, or nothing while there is none.
fn credential_menu(
    credentials: &[ProviderAccountStatus],
) -> Vec<(String, Option<ProviderAccountName>)> {
    let again: Vec<_> = credentials
        .iter()
        .filter_map(|credential| {
            let detail = match credential.kind {
                ProviderAccountKind::Subscription => credential
                    .identity
                    .email
                    .clone()
                    .unwrap_or_else(|| MENU_SUBSCRIPTION.into()),
                ProviderAccountKind::StoredKey => MENU_API_KEY.into(),
                ProviderAccountKind::SignedOut => MENU_SIGNED_OUT.into(),
                _ => return None,
            };
            let name = credential.name.parse().ok()?;
            Some((
                format!(
                    "Update credential {}{DETAIL_SEPARATOR}{detail}",
                    credential.name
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

/// A login that signs in as a credential already stored refreshes it. Any
/// other is new: it fills the first credential `providers.toml` lists as signed
/// out, or else takes a name drawn from who it signs in as. The user confirms
/// that name at a terminal once the provider has credentials to tell apart.
fn login_name(
    storage: &StateDir,
    slug: &str,
    login: &LoginCredential,
) -> Result<Option<ProviderAccountName>> {
    let LoginTarget::New(suggested) = login_target(storage, slug, login)? else {
        return Ok(None);
    };
    let credentials = pool_status(slug, None)
        .map(|pool| pool.provider_accounts)
        .unwrap_or_default();
    let default = credentials
        .iter()
        .find(|credential| credential.kind == ProviderAccountKind::SignedOut)
        .and_then(|credential| credential.name.parse().ok())
        .unwrap_or(suggested);
    if credentials.is_empty() || !io::stdin().is_terminal() {
        return Ok(Some(default));
    }
    print!("  Credential name [{default}]: ");
    io::stdout().flush()?;
    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        bail!(INPUT_CLOSED);
    }
    let typed = input.trim();
    if typed.is_empty() {
        return Ok(Some(default));
    }
    let name: ProviderAccountName = typed.parse().context("credential name")?;
    let taken = credentials.iter().any(|credential| {
        credential.name == name.as_str() && credential.kind != ProviderAccountKind::SignedOut
    });
    if taken {
        bail!("{slug} already has a credential named `{name}`; pass --name {name} to replace it");
    }
    Ok(Some(name))
}

/// Hidden at a terminal; read as a line otherwise, so a key can be piped in.
pub(super) fn read_key(prompt: &str) -> Result<String> {
    let key = if io::stdin().is_terminal() {
        rpassword::prompt_password(prompt).context("read hidden API key")?
    } else {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        line
    };
    Ok(key.trim().to_owned())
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

    fn credential(name: &str, kind: ProviderAccountKind) -> ProviderAccountStatus {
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

    fn pool(
        selection: ProviderAccountSelection,
        credentials: Vec<ProviderAccountStatus>,
    ) -> PoolStatus {
        PoolStatus {
            provider: SLUG.into(),
            selection,
            overridden: false,
            strategy: SwitchStrategy::Ordered,
            switch_below: 5,
            prefer_below: 20,
            windows: None,
            provider_accounts: credentials,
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
        credentials: usize,
        overridden: bool,
    ) -> Option<String> {
        let names = [PERSONAL, WORK];
        let mut pool = pool(
            selection,
            names[..credentials]
                .iter()
                .map(|name| credential(name, ProviderAccountKind::Subscription))
                .collect(),
        );
        pool.overridden = overridden;
        selection_label(&pool)
    }

    #[test_case(&[], &[] ; "no_credentials_asks_nothing")]
    #[test_case(&[(WORK, ProviderAccountKind::EnvKey)], &[] ; "an_env_key_cannot_be_renewed")]
    #[test_case(
        &[(WORK, ProviderAccountKind::Subscription)],
        &[MENU_ADD, "Update credential work · subscription"]
        ; "a_subscription_can_be_signed_in_again"
    )]
    #[test_case(
        &[(WORK, ProviderAccountKind::SignedOut), (PERSONAL, ProviderAccountKind::StoredKey), ("env", ProviderAccountKind::EnvKey)],
        &[MENU_ADD, "Update credential work · signed out", "Update credential personal · API key"]
        ; "signed_out_and_stored_keys_are_listed"
    )]
    fn the_credential_menu_offers_what_a_login_can_renew(
        credentials: &[(&str, ProviderAccountKind)],
        expected: &[&str],
    ) {
        let credentials: Vec<_> = credentials
            .iter()
            .map(|(name, kind)| credential(name, *kind))
            .collect();
        let labels: Vec<_> = credential_menu(&credentials)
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
            ..credential(PERSONAL, ProviderAccountKind::Subscription)
        }
    }

    fn blocked_key() -> ProviderAccountStatus {
        ProviderAccountStatus {
            masked_key: Some(MASKED.into()),
            fallback: true,
            blocked_until: Some(NOW_MS + 2 * HOUR_MS + 1),
            tier: ProviderAccountTier::Spent,
            ..credential(WORK, ProviderAccountKind::StoredKey)
        }
    }

    fn env_key() -> ProviderAccountStatus {
        ProviderAccountStatus {
            env_var: Some(ENV_VAR.into()),
            tier: ProviderAccountTier::Spent,
            ..credential(WORK, ProviderAccountKind::EnvKey)
        }
    }

    #[test_case(subscription_with_quota(), "subscription · me@example.com · Max · 5h 41% left · weekly 82% left" ; "a_subscription_shows_who_and_its_windows")]
    #[test_case(blocked_key(), "key sk-…a1b2 · fallback · blocked for 2h01m" ; "a_blocked_key_says_for_how_long")]
    #[test_case(env_key(), "via ANTHROPIC_API_KEY · spent" ; "a_spent_env_key")]
    #[test_case(ProviderAccountStatus { lend_only: true, ..credential(WORK, ProviderAccountKind::Subscription) }, "subscription · lend only" ; "a_lend_only_credential_says_so")]
    #[test_case(credential(WORK, ProviderAccountKind::SignedOut), "signed out (run: caudra auth login anthropic --name work)" ; "a_signed_out_entry_says_how_to_sign_in")]
    fn each_credential_says_where_it_stands(credential: ProviderAccountStatus, expected: &str) {
        assert_eq!(credential_detail(SLUG, &credential, NOW_MS), expected);
    }

    #[test]
    fn a_pool_lists_its_credentials_under_the_provider_and_marks_the_pin() {
        let pool = pool(
            pinned(WORK),
            vec![
                credential(PERSONAL, ProviderAccountKind::Subscription),
                credential(WORK, ProviderAccountKind::SignedOut),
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
