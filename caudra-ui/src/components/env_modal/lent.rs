//! What the hub's lending shows in `/env`: on a node, the entries the managing hub lends, read
//! only; on the hub, the `set` names its own shell commands take from another entry or go
//! without.

use caudra_agent::env_report::HubUse;
use caudra_agent::lent_env::{LentKind, LentRow, LentStatus, OwnSource};

use crate::components::escape_terminal_controls;

use super::rows::{EnvRow, RowAction};

pub(crate) const LENT_SECTION: &str = "Lent by hub";
pub(super) const LEND_ONLY_BADGE: &str = "lend only";
pub(super) const VARIABLE_BADGE: &str = "variable";
pub(super) const SECRET_BADGE: &str = "secret";
pub(super) const ACTIVE_STATE: &str = "active";
pub(super) const OVERRIDDEN_STATE: &str = "overridden";
pub(super) const UNAVAILABLE_STATE: &str = "unavailable";
pub(super) const REFUSED_STATE: &str = "refused";
pub(super) const LENT_READ_ONLY: &str =
    "The hub lends this entry. Change it on the hub's Env & secrets page.";
const LENDS_STILL: &str = "The hub can still lend it to nodes.";

pub(super) fn lent_rows(lent: &[LentRow]) -> Vec<EnvRow> {
    lent.iter().map(lent_row).collect()
}

fn lent_row(row: &LentRow) -> EnvRow {
    let name = &row.entry.name;
    let label = escape_terminal_controls(&row.entry.label);
    let (state, note) = match &row.status {
        LentStatus::Active => (
            ACTIVE_STATE,
            format!("Shell commands on this machine receive the hub's {label} as ${name}."),
        ),
        LentStatus::Overridden(source) => (
            OVERRIDDEN_STATE,
            format!(
                "This machine's {} wins over the hub's {label}.",
                own_source(*source)
            ),
        ),
        LentStatus::Unavailable => (
            UNAVAILABLE_STATE,
            format!("The hub's {label} has not arrived: the link to the hub is down."),
        ),
        LentStatus::Refused(reason) => (
            REFUSED_STATE,
            format!(
                "The hub's {label} gives shell commands nothing: {}.",
                escape_terminal_controls(reason)
            ),
        ),
    };
    let badge = match row.entry.kind {
        LentKind::Variable => VARIABLE_BADGE,
        LentKind::Secret => SECRET_BADGE,
    };
    EnvRow::entry(LENT_SECTION, name, label)
        .badge(badge)
        .state(state)
        .note(note)
        .action(RowAction::Lent)
}

fn own_source(source: OwnSource) -> &'static str {
    match source {
        OwnSource::Forwarded => "forwarded value",
        OwnSource::Set => "own set value",
        OwnSource::Secret => "own secret",
    }
}

/// Why the hub's own shell commands skip a `set` entry it still lends.
pub(super) fn lend_only_note(name: &str, hub_use: &HubUse) -> String {
    match hub_use {
        HubUse::Replaced(entry) => format!(
            "This hub's shell commands use the entry {} for {name} instead. {LENDS_STILL}",
            escape_terminal_controls(&entry.label)
        ),
        HubUse::Skipped => {
            format!("This hub's shell commands go without {name}. {LENDS_STILL}")
        }
    }
}
