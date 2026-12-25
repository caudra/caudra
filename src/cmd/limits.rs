//! Limits given to a command in a TOML file.

use std::fs;
use std::io;
use std::path::Path;

use caudra_agent::spaces::unknown_tools;
use caudra_config::limits::Level;
use caudra_storage::spaces::limits::Limits;
use color_eyre::Result;
use color_eyre::eyre::Context;

const STDIN: &str = "-";

/// The limits in `file`, or in standard input for `-`.
pub(super) fn read(file: &Path) -> Result<Limits> {
    let limits = toml::from_str(&read_text(file)?)?;
    check(&limits)?;
    Ok(limits)
}

/// Refuses limits no agent could be held to, and warns about tools that do not
/// exist.
pub(super) fn check(limits: &Limits) -> Result<()> {
    Level::check(limits)?;
    for tool in unknown_tools(limits) {
        eprintln!(
            "warning: Caudra has no tool named {tool:?}; naming it does nothing unless a plugin adds it"
        );
    }
    Ok(())
}

pub(super) fn read_text(file: &Path) -> Result<String> {
    if file == Path::new(STDIN) {
        return Ok(io::read_to_string(io::stdin())?);
    }
    fs::read_to_string(file).with_context(|| format!("read {}", file.display()))
}
