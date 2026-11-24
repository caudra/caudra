use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use crate::error::SpecError;

const SOCKET_FLAG: &str = "--socket";
const ID_FLAG: &str = "--id";
const CWD_FLAG: &str = "--cwd";
const COLS_FLAG: &str = "--cols";
const ROWS_FLAG: &str = "--rows";
const COMMAND_FLAG: &str = "--command";
const ARGV_SEPARATOR: &str = "--";

/// What a holder starts and where it listens. The token travels in the
/// environment, never in the holder's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub id: u64,
    pub socket: PathBuf,
    pub cwd: PathBuf,
    /// What the terminal runs, as its owner shows it.
    pub command: Option<String>,
    pub token: String,
    pub cols: u16,
    pub rows: u16,
    /// The program and its arguments; empty for the user's login shell.
    pub argv: Vec<OsString>,
}

impl Spec {
    pub(crate) fn to_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            SOCKET_FLAG.into(),
            self.socket.clone().into(),
            ID_FLAG.into(),
            self.id.to_string().into(),
            CWD_FLAG.into(),
            self.cwd.clone().into(),
            COLS_FLAG.into(),
            self.cols.to_string().into(),
            ROWS_FLAG.into(),
            self.rows.to_string().into(),
        ];
        if let Some(command) = &self.command {
            args.extend([COMMAND_FLAG.into(), command.into()]);
        }
        args.push(ARGV_SEPARATOR.into());
        args.extend(self.argv.iter().cloned());
        args
    }

    pub(crate) fn from_args(
        args: impl IntoIterator<Item = OsString>,
        token: String,
    ) -> Result<Self, SpecError> {
        let mut args = args.into_iter();
        let (mut socket, mut cwd, mut command) = (None, None, None);
        let (mut id, mut cols, mut rows) = (None, None, None);
        let mut argv = Vec::new();
        while let Some(flag) = args.next() {
            if flag == ARGV_SEPARATOR {
                argv = args.collect();
                break;
            }
            let value = args
                .next()
                .ok_or_else(|| SpecError::MissingValue(flag.to_string_lossy().into_owned()))?;
            match flag.to_str() {
                Some(SOCKET_FLAG) => socket = Some(PathBuf::from(value)),
                Some(CWD_FLAG) => cwd = Some(PathBuf::from(value)),
                Some(COMMAND_FLAG) => command = Some(text(COMMAND_FLAG, value)?),
                Some(ID_FLAG) => id = Some(number(ID_FLAG, value)?),
                Some(COLS_FLAG) => cols = Some(number(COLS_FLAG, value)?),
                Some(ROWS_FLAG) => rows = Some(number(ROWS_FLAG, value)?),
                _ => return Err(SpecError::UnknownFlag(flag.to_string_lossy().into_owned())),
            }
        }
        Ok(Self {
            id: id.ok_or(SpecError::Missing(ID_FLAG))?,
            socket: socket.ok_or(SpecError::Missing(SOCKET_FLAG))?,
            cwd: cwd.ok_or(SpecError::Missing(CWD_FLAG))?,
            command,
            token,
            cols: cols.ok_or(SpecError::Missing(COLS_FLAG))?,
            rows: rows.ok_or(SpecError::Missing(ROWS_FLAG))?,
            argv,
        })
    }
}

fn text(flag: &'static str, value: OsString) -> Result<String, SpecError> {
    value.into_string().map_err(|_| SpecError::NotUtf8(flag))
}

fn number<T: FromStr>(flag: &'static str, value: OsString) -> Result<T, SpecError> {
    let value = text(flag, value)?;
    value
        .parse()
        .map_err(|_| SpecError::NotANumber { flag, value })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use test_case::test_case;

    use super::{COLS_FLAG, ID_FLAG, Spec};
    use crate::error::SpecError;

    const TOKEN: &str = "secret";

    fn spec(command: Option<&str>, argv: &[&str]) -> Spec {
        Spec {
            id: 12,
            socket: PathBuf::from("/run/user/1000/caudra/terminals/12.sock"),
            cwd: PathBuf::from(OsString::from_vec(b"/home/someone/odd \xff dir".to_vec())),
            command: command.map(str::to_owned),
            token: TOKEN.into(),
            cols: 132,
            rows: 43,
            argv: argv.iter().map(OsString::from).collect(),
        }
    }

    #[test_case(spec(None, &[]) ; "login_shell")]
    #[test_case(spec(Some("npm run dev"), &["/bin/sh", "-c", "npm run dev"]) ; "command")]
    #[test_case(spec(None, &["prog", "--", "--socket"]) ; "argv_that_looks_like_flags")]
    fn spec_round_trips_through_its_args(spec: Spec) {
        assert_eq!(Spec::from_args(spec.to_args(), TOKEN.into()), Ok(spec));
    }

    #[test_case(&[ID_FLAG], SpecError::MissingValue(ID_FLAG.into()) ; "missing_value")]
    #[test_case(&[COLS_FLAG, "wide"], SpecError::NotANumber { flag: COLS_FLAG, value: "wide".into() } ; "not_a_number")]
    #[test_case(&["--colour", "1"], SpecError::UnknownFlag("--colour".into()) ; "unknown_flag")]
    #[test_case(&["--", "sh"], SpecError::Missing(ID_FLAG) ; "missing_flag")]
    fn bad_args_are_refused(args: &[&str], expected: SpecError) {
        let args = args.iter().map(OsString::from);
        assert_eq!(Spec::from_args(args, TOKEN.into()), Err(expected));
    }
}
