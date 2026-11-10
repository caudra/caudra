//! `caudra open`: asks the Caudra web terminal it runs in to open files in
//! the page that typed into it last.

use std::env;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, absolute};
use std::process::ExitCode;

use caudra_terminal_host::mux::TerminalMux;
use caudra_terminal_host::open_file::{OpenFile, TOKEN_VARIABLE};
use color_eyre::Result;
use color_eyre::eyre::Context;
use thiserror::Error;

const NOT_IN_A_WEB_TERMINAL: &str = "caudra open works only in a terminal of the Caudra web UI, which sets CAUDRA_WEB_TERMINAL_TOKEN";
#[cfg(unix)]
const TERMINAL_DEVICE: &str = "/dev/tty";
const POSITION_SEPARATOR: char = ':';

#[derive(Debug, Error, PartialEq, Eq)]
enum LocateError {
    #[error("no such file")]
    Missing,
    #[error("not a file")]
    NotAFile,
    #[error("the path is not UTF-8")]
    NotUtf8,
}

/// A file the user named, absolute, and where in it to look.
#[derive(Debug, PartialEq, Eq)]
struct Located {
    path: String,
    line: Option<u32>,
    column: Option<u32>,
}

/// Asks the page to open each of `targets`, each `path[:line[:column]]`
/// relative to the working directory. The page opens them on its own time,
/// and says there why one did not open.
pub fn run(targets: &[String]) -> Result<ExitCode> {
    let Some(token) = env::var(TOKEN_VARIABLE)
        .ok()
        .filter(|token| !token.is_empty())
    else {
        eprintln!("{NOT_IN_A_WEB_TERMINAL}");
        return Ok(ExitCode::FAILURE);
    };
    let cwd = env::current_dir().context("read the working directory")?;
    let mux = TerminalMux::detect();
    let mut failed = false;
    let mut sequences = String::new();
    for target in targets {
        match locate(&cwd, target) {
            Ok(Located { path, line, column }) => {
                let request = OpenFile {
                    token: token.clone(),
                    path,
                    line,
                    column,
                };
                sequences.push_str(&mux.wrap(request.sequence()));
            }
            Err(error) => {
                eprintln!("{target}: {error}");
                failed = true;
            }
        }
    }
    if !sequences.is_empty() {
        let mut terminal = terminal().context("open the terminal")?;
        terminal
            .write_all(sequences.as_bytes())
            .and_then(|()| terminal.flush())
            .context("write to the terminal")?;
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(unix)]
fn terminal() -> io::Result<Box<dyn Write>> {
    Ok(Box::new(
        OpenOptions::new().write(true).open(TERMINAL_DEVICE)?,
    ))
}

#[cfg(not(unix))]
fn terminal() -> io::Result<Box<dyn Write>> {
    Ok(Box::new(io::stdout()))
}

/// The file `target` names under `cwd`: the whole of it when that is a
/// file, else what comes before a `:line` or `:line:column` suffix.
fn locate(cwd: &Path, target: &str) -> Result<Located, LocateError> {
    let with_line = split_position(target);
    let with_column = with_line.and_then(|(rest, column)| {
        let (path, line) = split_position(rest)?;
        Some((path, Some(line), Some(column)))
    });
    let candidates = [
        Some((target, None, None)),
        with_column,
        with_line.map(|(path, line)| (path, Some(line), None)),
    ];
    for (path, line, column) in candidates.into_iter().flatten() {
        let path = absolute(cwd.join(path)).map_err(|_| LocateError::Missing)?;
        if path.exists() {
            if !path.is_file() {
                return Err(LocateError::NotAFile);
            }
            let path = path
                .into_os_string()
                .into_string()
                .map_err(|_| LocateError::NotUtf8)?;
            return Ok(Located { path, line, column });
        }
    }
    Err(LocateError::Missing)
}

/// `text` split before a `:N` suffix, N counted from one.
fn split_position(text: &str) -> Option<(&str, u32)> {
    let (rest, position) = text.rsplit_once(POSITION_SEPARATOR)?;
    Some((
        rest,
        position.parse().ok().filter(|&position| position > 0)?,
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const FILE: &str = "src/main.rs";
    const COLON_FILE: &str = "notes:12";
    const DIRECTORY: &str = "src";

    fn workspace() -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join(DIRECTORY)).unwrap();
        fs::write(dir.path().join(FILE), "").unwrap();
        fs::write(dir.path().join(COLON_FILE), "").unwrap();
        dir
    }

    #[test_case(FILE, FILE, None, None ; "path")]
    #[test_case("src/main.rs:42", FILE, Some(42), None ; "line")]
    #[test_case("src/main.rs:42:7", FILE, Some(42), Some(7) ; "line_and_column")]
    #[test_case(COLON_FILE, COLON_FILE, None, None ; "file_named_with_a_colon_wins")]
    #[test_case("notes:12:3", COLON_FILE, Some(3), None ; "file_named_with_a_colon_at_a_line")]
    fn a_target_names_a_file_and_where_in_it(
        target: &str,
        file: &str,
        line: Option<u32>,
        column: Option<u32>,
    ) {
        let dir = workspace();

        let located = locate(dir.path(), target);

        assert_eq!(
            located,
            Ok(Located {
                path: dir.path().join(file).to_string_lossy().into_owned(),
                line,
                column,
            })
        );
    }

    #[test_case("missing.rs", LocateError::Missing ; "missing")]
    #[test_case("missing.rs:4", LocateError::Missing ; "missing_at_a_line")]
    #[test_case("src/main.rs:0", LocateError::Missing ; "line_zero")]
    #[test_case(DIRECTORY, LocateError::NotAFile ; "directory")]
    fn a_target_that_names_no_file_is_refused(target: &str, error: LocateError) {
        let dir = workspace();

        assert_eq!(locate(dir.path(), target), Err(error));
    }
}
