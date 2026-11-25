use std::process::ExitCode;

use caudra_serve::{accept_collection, collection_lines, leave_collection, share_collection};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cli::{CollectionsAction, MemoryAction};

/// `caudra memory collections`: lists the collections this machine shares,
/// accepted, or is offered, or runs `action` on one.
pub fn run(action: MemoryAction) -> Result<ExitCode> {
    let MemoryAction::Collections { action } = action;
    let state = StateDir::resolve().context("resolve data directory")?;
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
