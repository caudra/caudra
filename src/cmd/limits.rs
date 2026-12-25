//! Limits given to a command in a TOML file.

use std::fs;
use std::io;
use std::path::Path;

use caudra_agent::spaces::tool_warnings;
use caudra_config::limits::Level;
use caudra_storage::spaces::limits::Limits;
use color_eyre::Result;
use color_eyre::eyre::{Context, ensure};

const STDIN: &str = "-";
pub(super) const NO_LIMITS: &str = "These limits are empty. To remove the limits of an agent, use --no-limits. To remove those of a space, use --limits none.";

/// The limits in `file`, or in standard input for `-`.
pub(super) fn read(file: &Path) -> Result<Limits> {
    let limits = parse(&read_text(file)?)?;
    check(&limits)?;
    Ok(limits)
}

/// The limits in `text`, which must hold some: a pipe from a file that is
/// missing reads as an empty text.
pub(super) fn parse(text: &str) -> Result<Limits> {
    let limits: Limits = toml::from_str(text)?;
    ensure!(!limits.is_empty(), NO_LIMITS);
    Ok(limits)
}

/// Refuses limits no agent could be held to, and warns about tools they name in
/// vain.
pub(super) fn check(limits: &Limits) -> Result<()> {
    Level::check(limits)?;
    for warning in tool_warnings(limits) {
        eprintln!("warning: {warning}");
    }
    Ok(())
}

pub(super) fn read_text(file: &Path) -> Result<String> {
    if file == Path::new(STDIN) {
        return Ok(io::read_to_string(io::stdin())?);
    }
    fs::read_to_string(file).with_context(|| format!("read {}", file.display()))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{NO_LIMITS, parse};

    #[test_case(""; "nothing")]
    #[test_case("# effort = \"high\"\n"; "only_a_comment")]
    fn a_text_without_limits_is_refused(text: &str) {
        assert_eq!(parse(text).unwrap_err().to_string(), NO_LIMITS);
    }
}
