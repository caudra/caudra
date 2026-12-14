//! What the decision and embedding endpoint commands share: where a key
//! comes from and the aligned list table.

use std::array;
use std::fmt::Write as _;

use caudra_agent::named_endpoints::{self, EndpointClass};
use caudra_config::api_key::ApiKeySetting;
use caudra_config::atomic_file::Locking;
use caudra_config::named_endpoint::{KeyOrigin, key_origin};
use caudra_storage::StateDir;
use caudra_storage::auth::ProviderCredentials;
use color_eyre::Result;

use super::subcmd::{
    AUTH_STATUS_EMPTY, AUTH_STATUS_ENV, AUTH_STATUS_KEY, AUTH_STATUS_TOKEN, PROVIDER_SLUG_WIDTH,
};

pub(super) const INVALID_HOST: &str = "(invalid)";
pub(super) const ENDPOINTS_OFF: &str = "off";
const KEY_SAVED: &str = "saved";
const KEY_WRITTEN: &str = "config";
const WRITTEN_SUMMARY: &str = "Key: in providers.toml";
const WRITTEN_DETAIL: &str = "key in providers.toml";
const KEY_ENV_PREFIX: &str = "env:";
const KEY_NONE: &str = "none";
const ACTIVE_COLUMN: &str = "active";
const LIST_COLUMN_GAP: &str = "  ";
pub(super) const ACTIVE_MARKER: &str = " \x1b[1m(active)\x1b[0m";
pub(super) const BADGE_SAVED: &str = "\x1b[32m✓\x1b[0m";
pub(super) const BADGE_ENV: &str = "\x1b[33m~\x1b[0m";
pub(super) const BADGE_CONFIGURED: &str = "\x1b[34m●\x1b[0m";

/// Where an endpoint's key comes from, as `auth status` and the list
/// commands show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EndpointKey {
    /// The masked stored key.
    Saved(String),
    /// Written in `providers.toml`, or read from the file it names.
    Written,
    /// The environment variable that holds it.
    Env(String),
    /// The account a Copilot endpoint signs in with.
    SignIn(String),
    Missing,
}

impl EndpointKey {
    /// The stored key, then `api_key`, then the `fallback` variable, as at
    /// runtime.
    pub(super) fn of(
        stored: Option<ProviderCredentials>,
        api_key: Option<&ApiKeySetting>,
        fallback: Option<&str>,
    ) -> Self {
        if let Some(credentials) = stored {
            return Self::Saved(credentials.masked_api_key());
        }
        match key_origin(api_key, fallback) {
            Some(KeyOrigin::Written) => Self::Written,
            Some(KeyOrigin::Variable(variable)) => Self::Env(variable.into()),
            None => Self::Missing,
        }
    }

    pub(super) fn column(&self) -> String {
        match self {
            Self::Saved(_) => KEY_SAVED.to_owned(),
            Self::Written => KEY_WRITTEN.to_owned(),
            Self::Env(variable) => format!("{KEY_ENV_PREFIX}{variable}"),
            Self::SignIn(account) => account.clone(),
            Self::Missing => KEY_NONE.to_owned(),
        }
    }

    /// The badge an `auth login` menu shows beside the endpoint.
    pub(super) fn badge(&self) -> &'static str {
        match self {
            Self::Saved(_) | Self::Written => AUTH_STATUS_KEY,
            Self::SignIn(_) => AUTH_STATUS_TOKEN,
            Self::Env(_) => AUTH_STATUS_ENV,
            Self::Missing => AUTH_STATUS_EMPTY,
        }
    }

    /// The line a saved endpoint's summary shows.
    pub(super) fn summary(&self) -> String {
        match self {
            Self::Saved(masked) => format!("Key: saved ({masked})"),
            Self::Written => WRITTEN_SUMMARY.to_owned(),
            Self::Env(variable) => format!("Key: via {variable}"),
            Self::SignIn(account) => format!("Signs in with: {account}"),
            Self::Missing => "Key: none".to_owned(),
        }
    }
}

/// One endpoint's line in an `auth status` block.
pub(super) struct StatusLine<'a> {
    pub name: &'a str,
    pub summary: String,
    pub key: &'a EndpointKey,
    pub active: bool,
}

/// An `auth status` block: each endpoint with where its key comes from and
/// the active one marked, or `login_hint` when there is none.
pub(super) fn render_status<'a>(
    heading: &str,
    login_hint: &str,
    lines: impl IntoIterator<Item = StatusLine<'a>>,
) -> String {
    let mut output = format!("  {heading}\n");
    let mut lines = lines.into_iter().peekable();
    if lines.peek().is_none() {
        let _ = writeln!(output, "  none configured, {login_hint}");
    }
    for line in lines {
        let (badge, detail) = match line.key {
            EndpointKey::Saved(masked) => (BADGE_SAVED, format!("key: {masked}")),
            EndpointKey::Written => (BADGE_SAVED, WRITTEN_DETAIL.to_owned()),
            EndpointKey::Env(variable) => (BADGE_ENV, format!("via {variable}")),
            EndpointKey::SignIn(account) => (BADGE_SAVED, format!("signs in with {account}")),
            EndpointKey::Missing => (BADGE_CONFIGURED, "configured".to_owned()),
        };
        let marker = if line.active { ACTIVE_MARKER } else { "" };
        let _ = writeln!(
            output,
            "  {badge} {:<PROVIDER_SLUG_WIDTH$} {} ({detail}){marker}",
            line.name, line.summary
        );
    }
    output.push('\n');
    output
}

/// Renames this machine's `C` endpoint `from` to `to` and says so.
pub(super) fn rename<C: EndpointClass>(storage: &StateDir, from: &str, to: &str) -> Result<()> {
    let renamed = named_endpoints::rename::<C>(storage, None, Locking::BestEffort, from, to)?.value;
    let active = if renamed.active {
        " It stays the active one."
    } else {
        ""
    };
    println!("Renamed {} endpoint `{from}` to `{to}`.{active}", C::CLASS);
    Ok(())
}

/// `None` for `off`, else the name as typed, lowercased.
pub(super) fn endpoint_choice(name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase();
    (name != ENDPOINTS_OFF).then_some(name)
}

pub(super) fn active_column(active: bool) -> String {
    if active { ACTIVE_COLUMN } else { "" }.to_owned()
}

/// `rows` under `headings`, each column as wide as its widest cell.
pub(super) fn render_table<const N: usize>(headings: [&str; N], rows: &[[String; N]]) -> String {
    let widths: [usize; N] = array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].len())
            .chain([headings[column].len()])
            .max()
            .unwrap_or_default()
    });
    let mut output = String::new();
    let headings = headings.map(str::to_owned);
    for row in [&headings].into_iter().chain(rows) {
        let line = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join(LIST_COLUMN_GAP);
        let _ = writeln!(output, "{}", line.trim_end());
    }
    output
}
