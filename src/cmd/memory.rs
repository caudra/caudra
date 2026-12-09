use std::process::ExitCode;

use caudra_serve::collection_lines;
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cli::MemoryAction;

/// `caudra memory collections`: lists the collections this machine shares
/// with its nodes and those it mirrors from hubs.
pub fn run(action: MemoryAction) -> Result<ExitCode> {
    let MemoryAction::Collections = action;
    let state = StateDir::resolve().context("resolve data directory")?;
    Ok(match collection_lines(&state) {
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
