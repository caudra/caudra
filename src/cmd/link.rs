use std::process::ExitCode;

use caudra_serve::{
    LimitsChange, LinkStore, NodeError, change_limits, hub_lines, hub_status, limit_lines,
    manage_hub, pair_hub, remove_hub,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cli::LinkAction;

/// `caudra link`: pairs with the hub `url` names, managed by it with
/// `manage` unless another hub manages this machine, or runs `action` on
/// the hubs this machine paired with, listing them without either.
pub fn run(
    action: Option<LinkAction>,
    url: Option<String>,
    label: Option<&str>,
    manage: bool,
) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let store = match LinkStore::open(storage.persistent_path()) {
        Ok(store) => store,
        Err(refused) => return Ok(failed(&refused.into())),
    };
    let printed = match (action, url) {
        (Some(LinkAction::List), _) | (None, None) => hub_lines(&store),
        (Some(LinkAction::Status { hub }), _) => hub_status(&store, hub.as_deref()),
        (Some(LinkAction::Remove { hub }), _) => remove_hub(&store, &hub),
        (Some(LinkAction::Manage { hub, .. }), _) => manage_hub(&store, hub.as_deref()),
        (
            Some(LinkAction::Limits {
                roots,
                allow_new_sessions,
                max_permission_mode,
                services,
                reset,
            }),
            _,
        ) => {
            let change = LimitsChange {
                reset,
                roots: (!roots.is_empty()).then_some(roots),
                allow_new_sessions,
                max_permission_mode,
                services: (!services.is_empty()).then(|| services.into_iter().collect()),
            };
            if change.changes_nothing() {
                limit_lines(&store)
            } else {
                change_limits(&store, change)
            }
        }
        (None, Some(url)) => pair_hub(&store, &url, label, manage),
    };
    Ok(match printed {
        Ok(printed) => {
            println!("{printed}");
            ExitCode::SUCCESS
        }
        Err(error) => failed(&error),
    })
}

/// Says why a link command could not run, and fails it.
pub(super) fn failed(error: &NodeError) -> ExitCode {
    eprintln!("{error}");
    ExitCode::FAILURE
}
