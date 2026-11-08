use std::fmt::{self, Display, Formatter};

use crate::Location;

const GUEST_BODY: u32 = 0;
const GUEST_MODULE: u32 = 1;
const GUEST_FIELDS: usize = 3;
const GUEST_SEPARATOR: char = '\n';
const UNKNOWN_LINE: u32 = 0;
const LINE_BREAK: char = '\n';

/// How [`crate::Image::check_syntax`] compiles a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// An ES module, such as a workflow or automation file that exports its `meta`.
    Module,
    /// The body of an async function, as [`crate::Run::start`] runs it.
    Body,
}

impl SourceKind {
    pub(crate) const fn guest_flag(self) -> u32 {
        match self {
            Self::Module => GUEST_MODULE,
            Self::Body => GUEST_BODY,
        }
    }
}

/// An early error QuickJS reported while compiling, located in the source as the caller passed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    pub location: Option<Location>,
}

impl Display for SyntaxError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match &self.location {
            Some(location) => write!(formatter, "{location}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl SyntaxError {
    /// Reads the guest's `line\ncolumn\nmessage`, whose column counts bytes, against `source`.
    pub(crate) fn from_guest(output: &str, source: &str) -> Self {
        match guest_fields(output) {
            Some((line, byte_column, message)) => Self {
                message: message.to_owned(),
                location: locate(source, line, byte_column),
            },
            None => Self {
                message: output.to_owned(),
                location: None,
            },
        }
    }
}

fn guest_fields(output: &str) -> Option<(u32, u32, &str)> {
    let mut fields = output.splitn(GUEST_FIELDS, GUEST_SEPARATOR);
    let line = fields.next()?.parse().ok()?;
    let column = fields.next()?.parse().ok()?;
    Some((line, column, fields.next()?))
}

/// Converts a 1-based byte column to code points. A position past the end of the source, such as
/// an unclosed brace reported on the wrapper's closing line, moves to the end of the source.
fn locate(source: &str, line: u32, byte_column: u32) -> Option<Location> {
    if line == UNKNOWN_LINE {
        return None;
    }
    let lines: Vec<&str> = source.split(LINE_BREAK).collect();
    let (line, byte_offset) = match lines.get(line as usize - 1) {
        Some(_) => (line, byte_column.saturating_sub(1) as usize),
        None => (u32::try_from(lines.len()).ok()?, usize::MAX),
    };
    let text = lines.get(line as usize - 1)?;
    let characters = text
        .char_indices()
        .take_while(|(index, _)| *index < byte_offset)
        .count();
    Some(Location {
        line,
        column: u32::try_from(characters).ok()? + 1,
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("a\nbc", 2, 3 => Some((2, 3)); "ascii")]
    #[test_case("x\n\u{e9}\u{e9}z", 2, 5 => Some((2, 3)); "multibyte_prefix")]
    #[test_case("a\nbc", 9, 1 => Some((2, 3)); "past_the_last_line")]
    #[test_case("a", 0, 0 => None; "unknown")]
    fn columns_count_code_points(source: &str, line: u32, byte_column: u32) -> Option<(u32, u32)> {
        locate(source, line, byte_column).map(|location| (location.line, location.column))
    }
}
