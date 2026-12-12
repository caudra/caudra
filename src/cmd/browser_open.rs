//! Opening a link in the browser of the desktop Caudra runs at.

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};

#[cfg(unix)]
use caudra_serve::{print_line, print_warning};

/// Set in a session that came in over SSH, whose browser is elsewhere.
const SSH_VARIABLES: [&str; 2] = ["SSH_CONNECTION", "SSH_TTY"];
/// Set where an X or Wayland desktop shows windows.
const DISPLAY_VARIABLES: [&str; 2] = ["DISPLAY", "WAYLAND_DISPLAY"];

/// Whether this process likely runs at a desktop with a browser to open a
/// link in, as `env` describes it: never over SSH, and on Unix other than
/// macOS, only with an X or Wayland display.
pub(super) fn desktop(env: impl Fn(&str) -> Option<OsString>) -> bool {
    let set = |name: &&str| env(name).is_some_and(|value| !value.is_empty());
    if SSH_VARIABLES.iter().any(set) {
        return false;
    }
    cfg!(any(target_os = "macos", windows)) || DISPLAY_VARIABLES.iter().any(set)
}

/// Whether someone at this terminal's desktop sees a link opened for them:
/// stdin and stdout are a terminal, and [`desktop`] says there is one.
pub(super) fn at_desktop() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal() && desktop(|name| env::var_os(name))
}

/// Hands `url` to the desktop's browser, without waiting for it.
pub(super) fn open(url: &str) -> io::Result<()> {
    open::that_detached(url).inspect_err(|error| {
        tracing::warn!(%error, "the browser did not open");
    })
}

/// What a terminal says when [`open`] failed with `error`.
pub(super) fn not_opened(error: &io::Error) -> String {
    format!("Could not open your browser ({error}). Open the link yourself.")
}

/// Opens `url` in this desktop's browser for a key typed at a server's or
/// node's terminal, saying `opened` once it did. Without a desktop, prints
/// it under `heading`.
#[cfg(unix)]
pub(super) fn open_from_terminal(url: &str, opened: &str, heading: &str) {
    if !at_desktop() {
        return print_line(format_args!("{heading}\n{url}"));
    }
    match open(url) {
        Ok(()) => print_line(opened),
        Err(error) => {
            print_warning(not_opened(&error));
            print_line(url);
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn env(set: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name: &str| {
            set.iter()
                .find(|(set, _)| *set == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test_case(&[("DISPLAY", ":0"), ("SSH_CONNECTION", "10.0.0.2 50000 10.0.0.1 22")] ; "ssh_connection")]
    #[test_case(&[("WAYLAND_DISPLAY", "wayland-0"), ("SSH_TTY", "/dev/pts/3")] ; "ssh_tty")]
    fn a_session_over_ssh_has_no_desktop(set: &[(&str, &str)]) {
        assert!(!desktop(env(set)));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test_case(&[("DISPLAY", ":0")], true ; "x11")]
    #[test_case(&[("WAYLAND_DISPLAY", "wayland-0")], true ; "wayland")]
    #[test_case(&[("DISPLAY", "")], false ; "empty_display")]
    #[test_case(&[("SSH_TTY", "")], false ; "no_display")]
    #[test_case(&[("DISPLAY", ":0"), ("SSH_TTY", "")], true ; "empty_ssh_variable")]
    fn a_unix_desktop_needs_a_display(set: &[(&str, &str)], shown: bool) {
        assert_eq!(desktop(env(set)), shown);
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn macos_and_windows_need_no_display() {
        assert!(desktop(env(&[])));
    }
}
