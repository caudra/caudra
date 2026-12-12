//! The keys that drive `caudra serve` from its terminal.

use caudra_serve::{Controls, StopSignal, pair_block, print_line, print_warning};

use super::browser_open;
use super::keys::Keys;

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

/// Reads the keys that drive the server through `controls` while the
/// returned reader lives, `None` unless stdin is the terminal this process
/// holds the foreground of.
pub(super) fn read(controls: Controls) -> Option<Keys> {
    Keys::read(move |byte| {
        if let Some(action) = key_action(byte)
            && !controls.stopping()
        {
            act(&controls, action);
        }
    })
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
    match controls.login_url() {
        Ok(url) => browser_open::open_from_terminal(&url, OPENED, SIGN_IN_LINK),
        Err(error) => print_warning(error),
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
