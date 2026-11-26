//! Questions put on the terminal Caudra runs in. One thread reads stdin for
//! all of them, so a question cut short leaves no reader behind to take the
//! answer to the next one.

use std::io::{self, IsTerminal, Write};
use std::sync::OnceLock;
use std::thread;

use smol::channel::{self, Receiver};

const READER_THREAD: &str = "caudra-stdin";
const NO: &str = "no";
const SHORT_NO: &str = "n";

static LINES: OnceLock<Receiver<String>> = OnceLock::new();

/// Whether a question can be put: stdin and stderr are a terminal, and on
/// Unix one whose foreground this process group holds, so the answer is not
/// read by a shell that job control stopped this process for.
pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal() && in_foreground()
}

#[cfg(unix)]
fn in_foreground() -> bool {
    // SAFETY: both only read the calling process's and its controlling
    // terminal's process group, and take no pointer.
    unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp() }
}

#[cfg(not(unix))]
fn in_foreground() -> bool {
    true
}

/// Prints `question` on stderr, then waits for the next line typed, `None`
/// at the end of input. Lines typed before the question are dropped.
pub(super) async fn ask(question: &str) -> Option<String> {
    let lines = LINES.get_or_init(read_lines);
    while lines.try_recv().is_ok() {}
    eprint!("{question}");
    io::stderr().flush().ok()?;
    lines.recv().await.ok()
}

fn read_lines() -> Receiver<String> {
    let (typed, lines) = channel::unbounded();
    let reading = thread::Builder::new()
        .name(READER_THREAD.to_owned())
        .spawn(move || {
            let mut line = String::new();
            while matches!(io::stdin().read_line(&mut line), Ok(read) if read > 0)
                && typed.send_blocking(line.clone()).is_ok()
            {
                line.clear();
            }
        });
    if let Err(error) = reading {
        tracing::warn!(%error, "stdin cannot be read, so every question gets no answer");
    }
    lines
}

/// Whether `answer` says no, in any case and with any whitespace around it.
pub(super) fn says_no(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), SHORT_NO | NO)
}


#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::says_no;

    #[test_case("\n", false ; "enter_takes_the_default")]
    #[test_case("y\n", false ; "yes")]
    #[test_case("n\n", true ; "short_no")]
    #[test_case("  No \n", true ; "no_in_any_case_with_whitespace")]
    #[test_case("nope\n", false ; "only_n_and_no_say_no")]
    fn only_n_or_no_declines(answer: &str, declined: bool) {
        assert_eq!(says_no(answer), declined);
    }
}
