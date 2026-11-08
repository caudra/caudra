use std::process::ExitCode;

use caudra_serve::{LinkStore, NodeError, hub_lines, hub_status, pair_hub, remove_hub};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cli::LinkAction;

/// `caudra link`: pairs with the hub `url` names, or runs `action` on the
/// hubs this machine paired with, listing them without either.
pub fn run(
    action: Option<LinkAction>,
    url: Option<String>,
    label: Option<&str>,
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
        (None, Some(url)) => pair_hub(&store, &url, label),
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
