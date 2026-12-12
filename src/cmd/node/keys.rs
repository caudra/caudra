//! The keys that drive `caudra node` from its terminal.

use caudra_serve::{NodeControls, StopSignal, print_line, print_warning};

use crate::cmd::browser_open;
use crate::cmd::keys::Keys;

const KEEPS_RUNNING: &str = "The node keeps running.";
const OPENED: &str = "Opened this node's page on its hub in your browser.";
const NODE_PAGE: &str = "This node's page on its hub:";
const NO_PAIRED_HUB: &str = "No paired hub shows a page for this node.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyAction {
    Restart,
    Pause,
    Open,
    Status,
    Quit,
}

fn key_action(byte: u8) -> Option<KeyAction> {
    match byte {
        b'r' => Some(KeyAction::Restart),
        b'p' => Some(KeyAction::Pause),
        b'o' => Some(KeyAction::Open),
        b's' => Some(KeyAction::Status),
        b'q' => Some(KeyAction::Quit),
        _ => None,
    }
}

/// Reads the keys that drive the node through `controls` while the
/// returned reader lives, `None` unless stdin is the terminal this process
/// holds the foreground of.
pub(super) fn read(controls: NodeControls) -> Option<Keys> {
    Keys::read(move |byte| {
        if let Some(action) = key_action(byte)
            && !controls.stopping()
        {
            act(&controls, action);
        }
    })
}

fn act(controls: &NodeControls, action: KeyAction) {
    match action {
        KeyAction::Restart => {
            if let Err(reason) = controls.restart() {
                print_warning(format_args!("{reason} {KEEPS_RUNNING}"));
            }
        }
        KeyAction::Pause => {
            if let Err(error) = controls.toggle_pause() {
                print_warning(error);
            }
        }
        KeyAction::Open => match controls.node_page() {
            Ok(Some(page)) => browser_open::open_from_terminal(&page, OPENED, NODE_PAGE),
            Ok(None) => print_line(NO_PAIRED_HUB),
            Err(error) => print_warning(error),
        },
        KeyAction::Status => match controls.status() {
            Ok(status) => print_line(status),
            Err(error) => print_warning(error),
        },
        KeyAction::Quit => controls.stop(StopSignal::Interrupt),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(b'r', Some(KeyAction::Restart) ; "r_restarts")]
    #[test_case(b'p', Some(KeyAction::Pause) ; "p_pauses_or_resumes")]
    #[test_case(b'o', Some(KeyAction::Open) ; "o_opens")]
    #[test_case(b's', Some(KeyAction::Status) ; "s_shows_the_status")]
    #[test_case(b'q', Some(KeyAction::Quit) ; "q_quits")]
    #[test_case(b'R', None ; "capitals_do_nothing")]
    #[test_case(b'\n', None ; "enter_does_nothing")]
    #[test_case(0x1b, None ; "escape_does_nothing")]
    fn each_key_does_what_the_hint_says(byte: u8, action: Option<KeyAction>) {
        assert_eq!(key_action(byte), action);
    }
}
