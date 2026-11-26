//! Starting the binary an update installed on the sessions this process ran,
//! with the run-wide flags it was started with.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

use caudra_ui::SessionAddress;
use clap::CommandFactory;
use clap::parser::ValueSource;

use crate::cli::Cli;

const CONTINUE: &str = "--continue";
const RESTART_FAILED: &str = "Could not start the updated Caudra";
const RESUME_HINT: &str = "Run `caudra --continue` to reopen your sessions.";
const SERVE_RESTART_FAILED: &str = "Could not restart the Caudra server";
const SERVE_HINT: &str = "Run `caudra serve` to start it again.";
/// The binary this process runs from, even once replaced or removed on disk.
const OWN_BINARY: &str = "/proc/self/exe";

/// Flags that shape the whole run rather than its first session, which the
/// restarted process needs again.
const FORWARDED: &[&str] = &[
    "sandbox",
    "sandbox_resume",
    "profile",
    "endpoint",
    "cwd",
    "link",
    "credential_ref",
    "ephemeral",
    "no_snapshots",
    "accounts",
    "no_commands",
    "no_rtk",
    "no_plugins",
    "no_jit",
    "yolo",
    "auto",
    "allowed_tools",
    "disallowed_tools",
    "system_prompt",
    "system_prompt_profile",
    "append_system_prompt",
    "permission_mode",
];

/// Flags for the first session, for print mode, or that the sessions
/// already keep, which a restart onto saved sessions must not repeat.
#[cfg(test)]
const DROPPED: &[&str] = &[
    "print",
    "prompt",
    "images",
    "model",
    "verbose",
    "continue_session",
    "session",
    "output_format",
    "input_format",
    "exit_on_done",
    "name",
    "topics",
    "groups",
    "receive_broadcasts",
    "automations",
    "autopilot",
    "session_id",
    "fork_session",
    "attach",
    "max_turns",
    "include_partial_messages",
    "permission_prompt_tool",
    "fallback_model",
    "settings",
    "setting_sources",
    "add_dir",
    "strict_mcp_config",
    "include_hook_events",
    "mcp_config",
    "tools",
    "betas",
    "max_thinking_tokens",
    "effort",
    "json_schema",
    "max_budget_usd",
    "thinking",
    "thinking_display",
];

/// How the process ends once every guard of the command has dropped.
pub enum Finish {
    Exit(ExitCode),
    /// Replaces this process with another run of Caudra.
    Restart(Restart),
}

/// The run of Caudra that replaces this process.
pub struct Restart {
    /// Tried in order until one starts.
    commands: Vec<Command>,
    failed: &'static str,
    hint: &'static str,
}

impl Restart {
    /// The run an update prepared, which resumes this process's sessions.
    pub(super) fn resuming(command: Command) -> Self {
        Self {
            commands: vec![command],
            failed: RESTART_FAILED,
            hint: RESUME_HINT,
        }
    }

    /// `caudra serve` again from `binary` with `args`. On Linux, when that
    /// binary does not start, this process's own binary, which a rebuild
    /// may have replaced on disk but which the kernel still holds.
    pub(super) fn serving(binary: &Path, args: &[OsString]) -> Self {
        let command = |program: &Path| {
            let mut command = Command::new(program);
            command.args(args);
            command
        };
        let mut commands = vec![command(binary)];
        if cfg!(target_os = "linux") {
            commands.push(command(Path::new(OWN_BINARY)));
        }
        Self {
            commands,
            failed: SERVE_RESTART_FAILED,
            hint: SERVE_HINT,
        }
    }
}

impl From<ExitCode> for Finish {
    fn from(code: ExitCode) -> Self {
        Self::Exit(code)
    }
}

/// `binary` resumes this directory's tabs with the forwarded flags of `argv`,
/// the arguments this process was started with.
pub(super) fn restart_command(
    binary: &Path,
    argv: impl IntoIterator<Item = OsString>,
    attached: &[SessionAddress],
) -> Result<Command, clap::Error> {
    let mut command = Command::new(binary);
    command.args(forwarded_args(argv)?);
    command.args(attached.iter().map(|address| format!("--attach={address}")));
    Ok(command)
}

fn forwarded_args(argv: impl IntoIterator<Item = OsString>) -> Result<Vec<OsString>, clap::Error> {
    let cli = Cli::command();
    let matches = cli.clone().try_get_matches_from(argv)?;
    let mut args = vec![OsString::from(CONTINUE)];
    for arg in cli
        .get_arguments()
        .filter(|arg| FORWARDED.contains(&arg.get_id().as_str()))
    {
        let id = arg.get_id().as_str();
        let Some(long) = arg.get_long() else {
            continue;
        };
        if matches.value_source(id) != Some(ValueSource::CommandLine) {
            continue;
        }
        if !arg.get_action().takes_values() {
            args.push(format!("--{long}").into());
            continue;
        }
        for value in matches.get_raw(id).into_iter().flatten() {
            let mut flag = OsString::from(format!("--{long}="));
            flag.push(value);
            args.push(flag);
        }
    }
    Ok(args)
}

/// Only returns when the restart failed, saying how to finish it by hand.
pub fn restart(restart: Restart) -> ExitCode {
    let Restart {
        commands,
        failed,
        hint,
    } = restart;
    for mut command in commands {
        #[cfg(unix)]
        let error = {
            use std::os::unix::process::CommandExt;
            command.exec()
        };
        #[cfg(not(unix))]
        let error = match command.status() {
            Ok(status) => {
                return ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1));
            }
            Err(error) => error,
        };
        eprintln!("{failed} ({}): {error}", command.get_program().display());
    }
    eprintln!("{hint}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ffi::OsString;

    use clap::CommandFactory;
    use clap::builder::ArgAction;
    use test_case::test_case;

    use super::{CONTINUE, DROPPED, FORWARDED, forwarded_args};
    use crate::cli::Cli;

    const UNCLASSIFIED: &str = "every flag is either forwarded on restart or dropped";
    const NO_LONG: &str = "a forwarded flag needs a long name to be repeated";
    const UNSUPPORTED_ACTION: &str = "a forwarded flag is a switch or takes values";

    fn args(argv: &[&str]) -> Vec<String> {
        forwarded_args(
            std::iter::once("caudra")
                .chain(argv.iter().copied())
                .map(OsString::from),
        )
        .unwrap()
        .into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect()
    }

    #[test]
    fn every_flag_is_classified_once() {
        let forwarded: HashSet<_> = FORWARDED.iter().copied().collect();
        let dropped: HashSet<_> = DROPPED.iter().copied().collect();
        assert!(forwarded.is_disjoint(&dropped), "{UNCLASSIFIED}");
        let cli = Cli::command();
        let ids: HashSet<_> = cli
            .get_arguments()
            .map(|arg| arg.get_id().as_str())
            .collect();
        let classified: HashSet<_> = forwarded.union(&dropped).copied().collect();
        assert_eq!(ids, classified, "{UNCLASSIFIED}");
        for arg in cli
            .get_arguments()
            .filter(|arg| forwarded.contains(arg.get_id().as_str()))
        {
            assert!(arg.get_long().is_some(), "{NO_LONG}: {}", arg.get_id());
            assert!(
                matches!(arg.get_action(), ArgAction::SetTrue) || arg.get_action().takes_values(),
                "{UNSUPPORTED_ACTION}: {}",
                arg.get_id()
            );
        }
    }

    #[test_case(&[], &[CONTINUE]; "bare_start_continues")]
    #[test_case(&["--continue"], &[CONTINUE]; "continue_is_not_repeated")]
    #[test_case(&["--yolo", "--prompt", "x", "-m", "a/b"], &[CONTINUE, "--yolo"]; "first_session_flags_drop")]
    #[test_case(&["--session", "abc"], &[CONTINUE]; "a_resumed_session_reopens_with_its_tabs")]
    #[test_case(&["--account", "a:b", "--account", "c:d"], &[CONTINUE, "--account=a:b", "--account=c:d"]; "repeated_values_repeat")]
    #[test_case(&["--link", "home", "--link", "work"], &[CONTINUE, "--link=home", "--link=work"]; "hub_selection_follows_the_process")]
    #[test_case(&["--append-system-prompt=-be brief"], &[CONTINUE, "--append-system-prompt=-be brief"]; "hyphen_values_stay_values")]
    #[test_case(&["--sandbox", "box", "--sandbox-resume"], &[CONTINUE, "--sandbox=box", "--sandbox-resume"]; "the_sandbox_follows")]
    #[test_case(&["--dangerously-skip-permissions"], &[CONTINUE, "--yolo"]; "aliases_forward_by_their_name")]
    fn restart_keeps_run_wide_flags(argv: &[&str], expected: &[&str]) {
        assert_eq!(args(argv), expected);
    }
}
