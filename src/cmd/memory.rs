use std::env;
use std::process::ExitCode;

use caudra_lua::PluginHost;
use caudra_serve::{accept_collection, collection_lines, leave_collection, share_collection};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};

use super::load_config;
use crate::cli::{Cli, CollectionsAction, MemoryAction};

const KEPT_ELSEWHERE: &str = "This machine keeps its global memory in [memory] global_dir, which never syncs through a hub, so it neither shares nor accepts collections.";

/// `caudra memory collections`: lists the collections this machine shares,
/// accepted, or is offered, or runs `action` on one.
pub fn run(action: MemoryAction, cli: &Cli) -> Result<ExitCode> {
    let MemoryAction::Collections { action } = action;
    let state = StateDir::resolve().context("resolve data directory")?;
    if matches!(
        action,
        Some(CollectionsAction::Accept { .. } | CollectionsAction::Share { .. })
    ) {
        let cwd = env::current_dir().context("read the working directory")?;
        let config = load_config(&PluginHost::disabled(), cli, &cwd, false)?;
        if config.agent.memory.global_dir.is_some() {
            bail!(KEPT_ELSEWHERE);
        }
    }
    let printed = match action {
        None => collection_lines(&state),
        Some(CollectionsAction::Accept { collection, hub }) => {
            accept_collection(&state, &collection, hub.as_deref())
        }
        Some(CollectionsAction::Leave { collection }) => leave_collection(&state, &collection),
        Some(CollectionsAction::Share { collection, node }) => {
            share_collection(&state, &collection, &node, true)
        }
        Some(CollectionsAction::Unshare { collection, node }) => {
            share_collection(&state, &collection, &node, false)
        }
    };
    Ok(match printed {
        Ok(printed) => {
            println!("{printed}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    })
}
