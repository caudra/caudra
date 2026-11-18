//! The terminal around Caudra: which host it runs in, the status its pane
//! shows and the todo list beside it, the alerts it raises, and the
//! worktrees and panes a host manages.
//!
//! A host is one adapter module plus one entry in [`detect_from`].

pub mod alert;
pub mod bounded_process;
pub mod error;
pub mod herdr;
pub mod host;
pub mod mux;
pub mod open_file;
pub mod orca;
pub mod osc7501;
pub mod reporter;
pub mod resume;
pub mod routing;
pub mod skill;
pub mod status;
pub mod terminal_detect;
pub mod todos;
pub mod workspaces;

use std::env;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

pub use error::HostError;
pub use host::TerminalHost;

const TERM_PROGRAM: &str = "TERM_PROGRAM";
const HERDR_PREFIX: &str = "HERDR_";
const ORCA_PREFIX: &str = "ORCA_";
const WEZTERM_PREFIX: &str = "WEZTERM_";
const ITERM_PREFIX: &str = "ITERM_";
const GHOSTTY_PREFIX: &str = "GHOSTTY_";
const KONSOLE_DBUS_PREFIX: &str = "KONSOLE_DBUS_";
const VSCODE_GIT_ASKPASS_PREFIX: &str = "VSCODE_GIT_ASKPASS_";
const VSCODE_GIT_EDITOR_PREFIX: &str = "VSCODE_GIT_EDITOR_";
/// Name prefixes of what a host, terminal app or editor exports to the
/// processes in its panes, secrets included: Herdr's and Orca's variables,
/// WezTerm's, iTerm2's, Ghostty's and Konsole's, VS Code's Git credential
/// helper and commit editor, and `TERM_PROGRAM` with its version.
const PANE_VARIABLE_PREFIXES: &[&str] = &[
    HERDR_PREFIX,
    ORCA_PREFIX,
    WEZTERM_PREFIX,
    ITERM_PREFIX,
    GHOSTTY_PREFIX,
    KONSOLE_DBUS_PREFIX,
    VSCODE_GIT_ASKPASS_PREFIX,
    VSCODE_GIT_EDITOR_PREFIX,
    TERM_PROGRAM,
];
/// The user's own settings under one of [`PANE_VARIABLE_PREFIXES`], as each
/// host and terminal app documents them, which a pane keeps.
const USER_SETTINGS: &[&str] = &[
    "HERDR_CONFIG_PATH",
    "HERDR_PROCESS_DETECTION",
    "HERDR_LOG",
    "HERDR_DISABLE_SOUND",
    "WEZTERM_CONFIG_FILE",
    "WEZTERM_CONFIG_DIR",
    "WEZTERM_LOG",
    "WEZTERM_HOSTNAME",
    "WEZTERM_SHELL_SKIP_ALL",
    "WEZTERM_SHELL_SKIP_SEMANTIC_ZONES",
    "WEZTERM_SHELL_SKIP_CWD",
    "WEZTERM_SHELL_SKIP_USER_VARS",
    "ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX",
];
/// What multiplexers, terminal apps and editors set for a pane by name: tmux's
/// and screen's, Zellij's session and pane, kitty's window, process and remote
/// control socket, Alacritty's, the terminal iTerm2 names over SSH,
/// Terminal.app's session, Windows Terminal's, VTE's, X11's window,
/// Terminator's, VS Code's, and Neovim's server under both its names.
const PANE_VARIABLES: &[&str] = &[
    mux::TMUX,
    mux::TMUX_PANE,
    mux::SCREEN,
    mux::ZELLIJ,
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_PANE_ID",
    "KITTY_WINDOW_ID",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "ALACRITTY_SOCKET",
    "ALACRITTY_WINDOW_ID",
    "LC_TERMINAL",
    "LC_TERMINAL_VERSION",
    "TERM_SESSION_ID",
    "WT_SESSION",
    "VTE_VERSION",
    "WINDOWID",
    "TERMINATOR_UUID",
    "VSCODE_IPC_HOOK_CLI",
    "VSCODE_GIT_IPC_HANDLE",
    "VSCODE_NONCE",
    "NVIM",
    "NVIM_LISTEN_ADDRESS",
];
const GIT_ASKPASS: &str = "GIT_ASKPASS";
const GIT_EDITOR: &str = "GIT_EDITOR";
/// Git's helpers VS Code points at its own, each with what VS Code sets
/// beside it then, so a user's own helper stays.
const VSCODE_GIT_HELPERS: &[(&str, &[&str])] = &[
    (
        GIT_ASKPASS,
        &["VSCODE_GIT_ASKPASS_MAIN", "VSCODE_GIT_ASKPASS_NODE"],
    ),
    (
        GIT_EDITOR,
        &["VSCODE_GIT_EDITOR_MAIN", "VSCODE_GIT_EDITOR_NODE"],
    ),
];

/// Every variable a host exports to the processes in its pane. Shell commands
/// receive them too, so a host's CLI sees the pane the way any process in it
/// would.
pub const PANE_ENVIRONMENT: &[&str] = &concat::<
    { herdr::PANE_ENVIRONMENT.len() + orca::PANE_ENVIRONMENT.len() },
>(herdr::PANE_ENVIRONMENT, orca::PANE_ENVIRONMENT);

/// How the platform compares variable names: Windows ignores ASCII case.
#[derive(Clone, Copy)]
enum NameCase {
    Exact,
    Ignored,
}

impl NameCase {
    const NATIVE: Self = if cfg!(windows) {
        Self::Ignored
    } else {
        Self::Exact
    };

    fn equal(self, name: &[u8], expected: &str) -> bool {
        match self {
            Self::Exact => name == expected.as_bytes(),
            Self::Ignored => name.eq_ignore_ascii_case(expected.as_bytes()),
        }
    }

    fn starts_with(self, name: &[u8], prefix: &str) -> bool {
        name.get(..prefix.len())
            .is_some_and(|start| self.equal(start, prefix))
    }
}

/// The variables of `environment` that a terminal the server's host did not
/// start must not inherit: what a host, multiplexer, terminal app or editor
/// sets for the processes in its panes, secrets included, and what Orca or VS
/// Code pointed at a helper of their own. The user's own settings stay.
pub fn host_pane_variables(environment: &[(OsString, OsString)]) -> Vec<OsString> {
    host_pane_variables_in(environment, NameCase::NATIVE)
}

fn host_pane_variables_in(environment: &[(OsString, OsString)], case: NameCase) -> Vec<OsString> {
    let holds = |marks: &[&str], value: Option<&OsStr>| {
        environment.iter().any(|(name, held)| {
            marks
                .iter()
                .any(|mark| case.equal(name.as_encoded_bytes(), mark))
                && !held.is_empty()
                && value.is_none_or(|value| held.as_os_str() == value)
        })
    };
    environment
        .iter()
        .filter(|(name, value)| {
            let name = name.as_encoded_bytes();
            names_a_host_pane(name, case)
                || VSCODE_GIT_HELPERS
                    .iter()
                    .any(|(helper, marks)| case.equal(name, helper) && holds(marks, None))
                || orca::OVERLAYS.iter().any(|(overlay, marks)| {
                    case.equal(name, overlay) && holds(marks, Some(value.as_os_str()))
                })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

fn names_a_host_pane(name: &[u8], case: NameCase) -> bool {
    (PANE_VARIABLE_PREFIXES
        .iter()
        .any(|prefix| case.starts_with(name, prefix))
        && !USER_SETTINGS
            .iter()
            .any(|setting| case.equal(name, setting)))
        || PANE_VARIABLES
            .iter()
            .any(|variable| case.equal(name, variable))
}

/// The host this process runs in, from its own environment.
pub fn detect() -> Option<Arc<dyn TerminalHost>> {
    detect_from(|name| env::var_os(name))
}

/// Herdr first: Herdr running in an Orca terminal owns the pane Caudra is in.
/// Both leave their variables to everything they start, so a pane Orca opened
/// from inside Herdr still carries Herdr's; there `TERM_PROGRAM`, which the
/// innermost terminal sets last, names Orca and Orca wins.
pub fn detect_from(get: impl Fn(&str) -> Option<OsString>) -> Option<Arc<dyn TerminalHost>> {
    let orca = orca::OrcaHost::detect(&get).map(|orca| Arc::new(orca) as Arc<dyn TerminalHost>);
    let innermost_is_orca =
        get(TERM_PROGRAM).is_some_and(|program| program == orca::TERM_PROGRAM_NAME);
    if orca.is_some() && innermost_is_orca {
        return orca;
    }
    herdr::HerdrHost::detect(&get)
        .map(|herdr| Arc::new(herdr) as Arc<dyn TerminalHost>)
        .or(orca)
}

const fn concat<const N: usize>(
    first: &[&'static str],
    second: &[&'static str],
) -> [&'static str; N] {
    let mut joined = [""; N];
    let mut index = 0;
    while index < first.len() {
        joined[index] = first[index];
        index += 1;
    }
    while index < N {
        joined[index] = second[index - first.len()];
        index += 1;
    }
    joined
}

#[cfg(test)]
mod tests {
    use caudra_storage::paths::RESOLVER_VARIABLES;
    use test_case::test_case;

    use super::*;

    const HERDR_VARIABLES: &[(&str, &str)] = &[
        ("HERDR_ENV", "1"),
        ("HERDR_PANE_ID", "w1:p1"),
        ("HERDR_SOCKET_PATH", "/tmp/herdr.sock"),
    ];
    const ORCA_VARIABLES: &[(&str, &str)] = &[("ORCA_PANE_KEY", "tab:leaf")];
    const ORCA_HANDLE_VARIABLES: &[(&str, &str)] = &[("ORCA_TERMINAL_HANDLE", "term_1")];
    const ORCA_TERM_PROGRAM: &[(&str, &str)] = &[(TERM_PROGRAM, orca::TERM_PROGRAM_NAME)];
    const HERDR_TERM_PROGRAM: &[(&str, &str)] = &[(TERM_PROGRAM, "herdr")];
    const HOST_VALUE: &str = "from-the-servers-terminal";
    const OVERLAY: &str = "/orca/overlay";
    const OTHER_OVERLAY: &str = "/orca/other-overlay";
    const OPENCODE_DATABASE: &str = "opencode.db";
    const USERS_OWN: &str = "/home/user/own";

    /// What makes a variable beside it Orca's or VS Code's own rather than the
    /// user's: Orca's records of its overlays and VS Code's marks of its Git
    /// helpers.
    fn host_marks() -> impl Iterator<Item = &'static str> {
        orca::OVERLAYS
            .iter()
            .chain(VSCODE_GIT_HELPERS)
            .flat_map(|(_, marks)| marks.iter().copied())
    }

    fn stripped<'a>(environment: &[(&'a str, &str)], case: NameCase) -> Vec<&'a str> {
        let owned: Vec<(OsString, OsString)> = environment
            .iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        let named = host_pane_variables_in(&owned, case);
        environment
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| named.iter().any(|named| named == OsStr::new(name)))
            .collect()
    }

    fn detected(sets: &[&[(&str, &str)]]) -> Option<&'static str> {
        detect_from(|name| {
            sets.iter()
                .flat_map(|set| set.iter())
                .find_map(|(key, value)| (*key == name).then(|| OsString::from(value)))
        })
        .map(|host| host.name())
    }

    #[test_case(&[HERDR_VARIABLES], Some(herdr::HOST) ; "herdr")]
    #[test_case(&[ORCA_VARIABLES], Some(orca::HOST) ; "orca")]
    #[test_case(&[ORCA_VARIABLES, HERDR_VARIABLES], Some(herdr::HOST) ; "herdr_inside_orca")]
    #[test_case(&[HERDR_TERM_PROGRAM, ORCA_VARIABLES, HERDR_VARIABLES], Some(herdr::HOST) ; "herdr_inside_orca_named_by_term_program")]
    #[test_case(&[ORCA_TERM_PROGRAM, ORCA_HANDLE_VARIABLES, HERDR_VARIABLES], Some(orca::HOST) ; "orca_started_from_herdr")]
    #[test_case(&[ORCA_TERM_PROGRAM, HERDR_VARIABLES], Some(herdr::HOST) ; "orca_term_program_without_orca_pane")]
    #[test_case(&[], None ; "neither")]
    fn hosts_are_detected_in_order(sets: &[&[(&str, &str)]], expected: Option<&str>) {
        assert_eq!(detected(sets), expected);
    }

    #[test_case("ORCA_AGENT_HOOK_TOKEN" ; "orca_secret")]
    #[test_case("ORCA_OPENCODE_CONFIG_DIR" ; "orca_overlay_record")]
    #[test_case("ORCA_CONFIG_TOKEN" ; "orca_secret_named_config")]
    #[test_case("HERDR_SOCKET_PATH" ; "herdr")]
    #[test_case("ZELLIJ" ; "zellij")]
    #[test_case("ZELLIJ_SESSION_NAME" ; "zellij_session")]
    #[test_case("TMUX" ; "tmux")]
    #[test_case("TMUX_PANE" ; "tmux_pane")]
    #[test_case("STY" ; "screen")]
    #[test_case("TERM_PROGRAM_VERSION" ; "term_program_version")]
    #[test_case("ZELLIJ_PANE_ID" ; "zellij_pane")]
    #[test_case("WEZTERM_PANE" ; "wezterm_pane")]
    #[test_case("WEZTERM_UNIX_SOCKET" ; "wezterm_socket")]
    #[test_case("ITERM_SESSION_ID" ; "iterm_session")]
    #[test_case("KITTY_WINDOW_ID" ; "kitty_window")]
    #[test_case("KITTY_LISTEN_ON" ; "kitty_socket")]
    #[test_case("KITTY_PID" ; "kitty_process")]
    #[test_case("ALACRITTY_SOCKET" ; "alacritty_socket")]
    #[test_case("ALACRITTY_WINDOW_ID" ; "alacritty_window")]
    #[test_case("KONSOLE_DBUS_SESSION" ; "konsole_session")]
    #[test_case("VTE_VERSION" ; "vte")]
    #[test_case("WINDOWID" ; "x11_window")]
    #[test_case("GHOSTTY_RESOURCES_DIR" ; "ghostty")]
    #[test_case("TERMINATOR_UUID" ; "terminator")]
    #[test_case("LC_TERMINAL" ; "lc_terminal")]
    #[test_case("LC_TERMINAL_VERSION" ; "lc_terminal_version")]
    #[test_case("TERM_SESSION_ID" ; "terminal_app_session")]
    #[test_case("WT_SESSION" ; "windows_terminal_session")]
    #[test_case("VSCODE_IPC_HOOK_CLI" ; "vscode_socket")]
    #[test_case("VSCODE_GIT_IPC_HANDLE" ; "vscode_git_socket")]
    #[test_case("VSCODE_GIT_ASKPASS_MAIN" ; "vscode_askpass")]
    #[test_case("VSCODE_GIT_EDITOR_MAIN" ; "vscode_commit_editor")]
    #[test_case("VSCODE_NONCE" ; "vscode_nonce")]
    #[test_case("NVIM" ; "neovim_server")]
    #[test_case("NVIM_LISTEN_ADDRESS" ; "neovim_server_by_its_old_name")]
    fn variable_a_host_sets_for_its_panes_is_named(name: &str) {
        assert_eq!(stripped(&[(name, HOST_VALUE)], NameCase::Exact), [name]);
    }

    #[test_case("TERM" ; "term")]
    #[test_case("COLORTERM" ; "colorterm")]
    #[test_case("TMUX_TMPDIR" ; "tmux_setting")]
    #[test_case("ORCA" ; "no_orca_prefix")]
    #[test_case("PATH" ; "path")]
    #[test_case("ZELLIJ_CONFIG_DIR" ; "zellij_config_dir")]
    #[test_case("ZELLIJ_CONFIG_FILE" ; "zellij_config_file")]
    #[test_case("WEZTERM_CONFIG_FILE" ; "wezterm_config_file")]
    #[test_case("WEZTERM_CONFIG_DIR" ; "wezterm_config_dir")]
    #[test_case("WEZTERM_SHELL_SKIP_ALL" ; "wezterm_shell_setting")]
    #[test_case("HERDR_CONFIG_PATH" ; "herdr_config_path")]
    #[test_case("HERDR_LOG" ; "herdr_log")]
    #[test_case("ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX" ; "iterm_setting")]
    #[test_case("KITTY_CONFIG_DIRECTORY" ; "kitty_config")]
    #[test_case("NVIM_APPNAME" ; "neovim_config_name")]
    #[test_case("OPENCODE_CONFIG_DIR" ; "opencode_config")]
    #[test_case("CODEX_HOME" ; "codex_home")]
    #[test_case("GIT_ASKPASS" ; "git_askpass")]
    #[test_case("GIT_EDITOR" ; "git_editor")]
    #[test_case("XDG_STATE_HOME" ; "state_home")]
    #[test_case("LC_ALL" ; "locale")]
    fn variable_of_the_users_own_is_not_named(name: &str) {
        assert!(stripped(&[(name, HOST_VALUE)], NameCase::Exact).is_empty());
    }

    #[test_case(&[("Orca_Agent_Hook_Token", HOST_VALUE)] ; "secret")]
    #[test_case(&[("tmux_pane", HOST_VALUE)] ; "identity")]
    #[test_case(&[("Wezterm_Pane", HOST_VALUE)] ; "prefixed_identity")]
    #[test_case(&[("Opencode_Config_Dir", OVERLAY), ("orca_opencode_config_dir", OVERLAY)] ; "overlay")]
    #[test_case(&[("Git_AskPass", HOST_VALUE), ("vscode_git_askpass_node", HOST_VALUE)] ; "askpass")]
    fn mixed_case_names_are_named_only_where_case_is_ignored(environment: &[(&str, &str)]) {
        let names: Vec<&str> = environment.iter().map(|(name, _)| *name).collect();
        assert_eq!(stripped(environment, NameCase::Ignored), names);
        assert!(stripped(environment, NameCase::Exact).is_empty());
    }

    #[test]
    fn mixed_case_setting_is_kept_where_case_is_ignored() {
        assert!(stripped(&[("Wezterm_Config_File", HOST_VALUE)], NameCase::Ignored).is_empty());
    }

    #[test_case("OPENCODE_CONFIG_DIR", "ORCA_OPENCODE_CONFIG_DIR" ; "opencode")]
    #[test_case("PI_CODING_AGENT_DIR", "ORCA_PI_CODING_AGENT_DIR" ; "pi")]
    #[test_case("PI_CODING_AGENT_DIR", "ORCA_OMP_CODING_AGENT_DIR" ; "omp")]
    #[test_case("CODEX_HOME", "ORCA_CODEX_HOME" ; "codex")]
    #[test_case("CLAUDE_CONFIG_DIR", "ORCA_CLAUDE_INJECTED_CONFIG_DIR" ; "claude")]
    fn orcas_overlay_is_named_beside_its_record(overlay: &str, record: &str) {
        assert_eq!(
            stripped(&[(overlay, OVERLAY), (record, OVERLAY)], NameCase::Exact),
            [overlay, record]
        );
    }

    #[test_case(&[("OPENCODE_CONFIG_DIR", USERS_OWN)] ; "without_a_record")]
    #[test_case(&[("OPENCODE_CONFIG_DIR", USERS_OWN), ("ORCA_OPENCODE_CONFIG_DIR", OVERLAY)] ; "beside_another_record")]
    #[test_case(&[("CODEX_HOME", OVERLAY), ("ORCA_OPENCODE_CONFIG_DIR", OVERLAY)] ; "beside_another_overlays_record")]
    #[test_case(&[("CODEX_HOME", ""), ("ORCA_CODEX_HOME", "")] ; "beside_an_empty_record")]
    fn users_own_directory_is_kept(environment: &[(&str, &str)]) {
        let named = stripped(environment, NameCase::Exact);
        assert!(
            named.iter().all(|name| name.starts_with(ORCA_PREFIX)),
            "{named:?}"
        );
    }

    #[test_case(GIT_ASKPASS, "VSCODE_GIT_ASKPASS_MAIN" ; "askpass_main")]
    #[test_case(GIT_ASKPASS, "VSCODE_GIT_ASKPASS_NODE" ; "askpass_node")]
    #[test_case(GIT_EDITOR, "VSCODE_GIT_EDITOR_MAIN" ; "editor_main")]
    #[test_case(GIT_EDITOR, "VSCODE_GIT_EDITOR_NODE" ; "editor_node")]
    fn vscodes_git_helper_is_named(helper: &str, mark: &str) {
        assert_eq!(
            stripped(&[(helper, HOST_VALUE), (mark, HOST_VALUE)], NameCase::Exact),
            [helper, mark]
        );
    }

    /// Orca's data account keeps its homes and OpenCode's database and
    /// credentials in step, so a pane sees all of it or none of it.
    #[test]
    fn orcas_data_account_is_kept_whole() {
        let environment = [
            ("XDG_DATA_HOME", OVERLAY),
            ("XDG_STATE_HOME", OTHER_OVERLAY),
            ("OPENCODE_AUTH_CONTENT", ""),
            ("OPENCODE_DB", OPENCODE_DATABASE),
            ("ORCA_DATA_ACCOUNT_DATA_HOME", OVERLAY),
            ("ORCA_DATA_ACCOUNT_STATE_HOME", OTHER_OVERLAY),
        ];

        assert_eq!(
            stripped(&environment, NameCase::Exact),
            [
                "ORCA_DATA_ACCOUNT_DATA_HOME",
                "ORCA_DATA_ACCOUNT_STATE_HOME"
            ]
        );
    }

    /// A page's `caudra` finds the server's sessions, configuration and
    /// scratch: nothing it resolves them by is named, whatever Orca or VS Code
    /// marks sit beside it, under Windows' case rule as well as Unix's.
    #[test_case(NameCase::Exact ; "exact")]
    #[test_case(NameCase::Ignored ; "ignored")]
    fn variable_caudra_resolves_its_directories_by_is_never_named(case: NameCase) {
        let environment: Vec<(&str, &str)> = RESOLVER_VARIABLES
            .iter()
            .copied()
            .chain(host_marks())
            .map(|name| (name, OVERLAY))
            .collect();

        let resolver_variables_named: Vec<&str> = stripped(&environment, case)
            .into_iter()
            .filter(|name| RESOLVER_VARIABLES.contains(name))
            .collect();

        assert!(
            resolver_variables_named.is_empty(),
            "{resolver_variables_named:?}"
        );
    }

    #[test]
    fn every_variable_a_host_forwards_is_named() {
        let unnamed: Vec<&str> = PANE_ENVIRONMENT
            .iter()
            .copied()
            .filter(|name| !names_a_host_pane(name.as_bytes(), NameCase::NATIVE))
            .collect();
        assert!(unnamed.is_empty(), "{unnamed:?}");
    }

    #[test]
    fn the_pane_environment_holds_every_host() {
        assert_eq!(
            PANE_ENVIRONMENT,
            [herdr::PANE_ENVIRONMENT, orca::PANE_ENVIRONMENT].concat()
        );
    }
}
