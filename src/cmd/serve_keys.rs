//! The keys that drive `caudra serve` from its terminal. The terminal reads
//! each key as it is typed, without echo, while Ctrl+C still interrupts, and
//! gets its own mode back once the server stops.

use std::io::{self, IsTerminal};
use std::os::fd::OwnedFd;
use std::thread::{self, JoinHandle};

use caudra_serve::{Controls, StopSignal, pair_block, print_line, print_warning};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex, Termios};

use super::browser_open;
use super::prompt::in_foreground;

const READER_THREAD: &str = "caudra-serve-keys";
/// How often a server whose terminal another job holds looks whether it got
/// it back.
const BACKGROUND_CHECK: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 500_000_000,
};
/// Enough for the bytes of one key, so a paste or an escape sequence reads
/// as more than one byte and does nothing.
const READ_BUFFER: usize = 32;
const KEEPS_SERVING: &str = "The server keeps running.";
const OPENED: &str = "Opened a fresh sign-in link in your browser.";
const SIGN_IN_LINK: &str = "A fresh sign-in link for a browser on this machine:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Open,
    Pair,
    Restart,
    Quit,
}

fn key_action(byte: u8) -> Option<KeyAction> {
    match byte {
        b'o' => Some(KeyAction::Open),
        b'p' => Some(KeyAction::Pair),
        b'r' => Some(KeyAction::Restart),
        b'q' => Some(KeyAction::Quit),
        _ => None,
    }
}

/// Reads the keys typed at the server's terminal while it lives, and puts
/// the terminal's mode back when dropped.
pub(super) struct Keys {
    original: Termios,
    /// Closing it ends the reader.
    wake: Option<OwnedFd>,
    reader: Option<JoinHandle<()>>,
}

impl Keys {
    /// Starts reading keys for `controls`, `None` unless stdin is the
    /// terminal this process holds the foreground of.
    pub(super) fn read(controls: Controls) -> Option<Self> {
        let stdin = io::stdin();
        if !stdin.is_terminal() || !in_foreground() {
            return None;
        }
        let original = termios::tcgetattr(&stdin)
            .inspect_err(|error| tracing::warn!(%error, "the terminal mode cannot be read"))
            .ok()?;
        let mut keys = original.clone();
        keys.local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO);
        keys.special_codes[SpecialCodeIndex::VMIN] = 1;
        keys.special_codes[SpecialCodeIndex::VTIME] = 0;
        termios::tcsetattr(&stdin, OptionalActions::Now, &keys)
            .inspect_err(|error| tracing::warn!(%error, "the terminal cannot read keys"))
            .ok()?;
        let mut held = Self {
            original,
            wake: None,
            reader: None,
        };
        let (woken, wake) = rustix::pipe::pipe()
            .inspect_err(|error| tracing::warn!(%error, "no pipe to stop reading keys with"))
            .ok()?;
        let reader = thread::Builder::new()
            .name(READER_THREAD.to_owned())
            .spawn(move || read_keys(&controls, &woken))
            .inspect_err(|error| tracing::warn!(%error, "no thread to read keys on"))
            .ok()?;
        held.wake = Some(wake);
        held.reader = Some(reader);
        Some(held)
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        drop(self.wake.take());
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            tracing::error!("the key reader panicked");
        }
        if !in_foreground() {
            return;
        }
        if let Err(error) = termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.original) {
            tracing::warn!(%error, "the terminal mode was not put back");
        }
    }
}

/// Acts on each key typed until `woken` closes or the terminal goes.
fn read_keys(controls: &Controls, woken: &OwnedFd) {
    let stdin = io::stdin();
    let mut buffer = [0; READ_BUFFER];
    loop {
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(woken, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => {
                tracing::warn!(%error, "stopped reading keys");
                return;
            }
        }
        let typed = fds[0].revents();
        if !fds[1].revents().is_empty() {
            return;
        }
        if typed.is_empty() {
            continue;
        }
        if !in_foreground() {
            let mut fds = [PollFd::new(woken, PollFlags::IN)];
            match poll(&mut fds, Some(&BACKGROUND_CHECK)) {
                Ok(0) | Err(Errno::INTR) => continue,
                _ => return,
            }
        }
        let read = match rustix::io::read(&stdin, &mut buffer[..]) {
            Ok(0) => return,
            Ok(read) => read,
            Err(Errno::INTR | Errno::AGAIN) => continue,
            Err(error) => {
                tracing::warn!(%error, "stopped reading keys");
                return;
            }
        };
        if let [byte] = buffer[..read]
            && let Some(action) = key_action(byte)
            && !controls.stopping()
        {
            act(controls, action);
        }
    }
}

fn act(controls: &Controls, action: KeyAction) {
    match action {
        KeyAction::Open => open_fresh(controls),
        KeyAction::Pair => match controls.pair_links() {
            Ok(Ok(links)) => print_line(pair_block(&links)),
            Ok(Err(unreachable)) => print_line(unreachable),
            Err(error) => print_warning(error),
        },
        KeyAction::Restart => {
            if let Err(reason) = controls.restart() {
                print_warning(format_args!("{reason} {KEEPS_SERVING}"));
            }
        }
        KeyAction::Quit => controls.stop(StopSignal::Interrupt),
    }
}

/// Opens a fresh sign-in link in this desktop's browser, or prints it
/// without one.
fn open_fresh(controls: &Controls) {
    let url = match controls.login_url() {
        Ok(url) => url,
        Err(error) => return print_warning(error),
    };
    if !browser_open::at_desktop() {
        return print_line(format_args!("{SIGN_IN_LINK}\n{url}"));
    }
    match browser_open::open(&url) {
        Ok(()) => print_line(OPENED),
        Err(error) => {
            print_warning(browser_open::not_opened(&error));
            print_line(url);
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(b'o', Some(KeyAction::Open) ; "o_opens")]
    #[test_case(b'p', Some(KeyAction::Pair) ; "p_pairs")]
    #[test_case(b'r', Some(KeyAction::Restart) ; "r_restarts")]
    #[test_case(b'q', Some(KeyAction::Quit) ; "q_quits")]
    #[test_case(b'O', None ; "capitals_do_nothing")]
    #[test_case(b'\n', None ; "enter_does_nothing")]
    #[test_case(0x1b, None ; "escape_does_nothing")]
    fn each_key_does_what_the_hint_says(byte: u8, action: Option<KeyAction>) {
        assert_eq!(key_action(byte), action);
    }
}
