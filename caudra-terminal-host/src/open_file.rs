//! OSC 7520, how `caudra open` asks the Caudra web terminal it runs in to
//! open a file in the page. The server that runs the terminal reads the
//! request from the terminal's output and acts only on one that carries the
//! token it gave the terminal in [`TOKEN_VARIABLE`], so a file that merely
//! holds the sequence opens nothing when a program prints it.
//!
//! `ESC ] 7520 ; open : token=<token> : path=<base64 path> [: line=N] [: column=N] ST`

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The variable a web terminal's programs find their token in.
pub const TOKEN_VARIABLE: &str = "CAUDRA_WEB_TERMINAL_TOKEN";
/// Everything before the request's fields.
pub const PREFIX: &[u8] = b"\x1b]7520;open";
const STRING_TERMINATOR: &str = "\u{1b}\\";
const FIELD_SEPARATOR: char = ':';
const VALUE_SEPARATOR: char = '=';
const TOKEN_FIELD: &str = "token";
const PATH_FIELD: &str = "path";
const LINE_FIELD: &str = "line";
const COLUMN_FIELD: &str = "column";

/// A file a program asks the page to open, at a line and column counted
/// from one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    pub token: String,
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl OpenFile {
    pub fn sequence(&self) -> String {
        let prefix = String::from_utf8_lossy(PREFIX);
        let path = STANDARD.encode(&self.path);
        let mut sequence = format!(
            "{prefix}{FIELD_SEPARATOR}{TOKEN_FIELD}{VALUE_SEPARATOR}{}{FIELD_SEPARATOR}{PATH_FIELD}{VALUE_SEPARATOR}{path}",
            self.token
        );
        for (field, value) in [(LINE_FIELD, self.line), (COLUMN_FIELD, self.column)] {
            if let Some(value) = value {
                sequence.push_str(&format!("{FIELD_SEPARATOR}{field}{VALUE_SEPARATOR}{value}"));
            }
        }
        sequence.push_str(STRING_TERMINATOR);
        sequence
    }

    /// The request `body`, the bytes between [`PREFIX`] and the terminator,
    /// makes, or `None` when it lacks the token or the path, or a field is
    /// malformed. Fields it does not know are left for later versions.
    pub fn parse(body: &[u8]) -> Option<Self> {
        let fields = str::from_utf8(body).ok()?.strip_prefix(FIELD_SEPARATOR)?;
        let (mut token, mut path, mut line, mut column) = (None, None, None, None);
        for field in fields.split(FIELD_SEPARATOR) {
            let (name, value) = field.split_once(VALUE_SEPARATOR)?;
            match name {
                TOKEN_FIELD => token = Some(value.to_owned()),
                PATH_FIELD => path = Some(String::from_utf8(STANDARD.decode(value).ok()?).ok()?),
                LINE_FIELD => line = Some(position(value)?),
                COLUMN_FIELD => column = Some(position(value)?),
                _ => {}
            }
        }
        Some(Self {
            token: token.filter(|token| !token.is_empty())?,
            path: path.filter(|path| !path.is_empty())?,
            line,
            column,
        })
    }
}

fn position(value: &str) -> Option<u32> {
    value.parse().ok().filter(|&position| position > 0)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const TOKEN: &str = "c2VjcmV0";
    const PATH: &str = "/home/me/src/main: notes.rs";

    fn request(line: Option<u32>, column: Option<u32>) -> OpenFile {
        OpenFile {
            token: TOKEN.to_owned(),
            path: PATH.to_owned(),
            line,
            column,
        }
    }

    fn body(sequence: &str) -> &[u8] {
        let bytes = sequence.as_bytes();
        &bytes[PREFIX.len()..bytes.len() - STRING_TERMINATOR.len()]
    }

    #[test_case(None, None ; "path_only")]
    #[test_case(Some(42), None ; "line")]
    #[test_case(Some(42), Some(7) ; "line_and_column")]
    fn a_request_reads_back_as_written(line: Option<u32>, column: Option<u32>) {
        let sent = request(line, column);

        let sequence = sent.sequence();

        assert!(sequence.as_bytes().starts_with(PREFIX));
        assert_eq!(OpenFile::parse(body(&sequence)), Some(sent));
    }

    #[test_case(b":path=L2E=" ; "no_token")]
    #[test_case(b":token=t" ; "no_path")]
    #[test_case(b":token=:path=L2E=" ; "empty_token")]
    #[test_case(b":token=t:path=!!" ; "path_not_base64")]
    #[test_case(b":token=t:path=L2E=:line=0" ; "line_zero")]
    #[test_case(b":token=t:path=L2E=:line=x" ; "line_not_a_number")]
    #[test_case(b":token=t:path=L2E=:junk" ; "field_without_value")]
    #[test_case(b"token=t:path=L2E=" ; "no_leading_separator")]
    #[test_case(b":token=t:path=/w==" ; "path_not_utf8")]
    fn a_malformed_request_reads_as_none(body: &[u8]) {
        assert_eq!(OpenFile::parse(body), None);
    }

    #[test]
    fn fields_a_later_version_adds_are_skipped() {
        let parsed = OpenFile::parse(b":token=t:wait=1:path=L2E=");

        assert_eq!(parsed.map(|open| open.path), Some("/a".to_owned()));
    }
}
