//! Starting Caudra again in place of this process: the binary an update
//! installed, or the one this process started from, on the sessions it ran
//! with the run-wide flags it was started with.

use std::env;
use std::ffi::OsString;
use std::fmt::Display;
use std::path::{self, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::Duration;

use caudra_serve::Restarts;
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::SessionDatabase;
use caudra_ui::SessionAddress;
use clap::CommandFactory;
use clap::parser::ValueSource;
use wait_timeout::ChildExt;

use crate::cli::Cli;

const CONTINUE: &str = "--continue";
const RESTART_FAILED: &str = "Could not start the updated Caudra";
const RESUME_HINT: &str = "Run `caudra --continue` to reopen your sessions.";
const RELAUNCH_FAILED: &str = "Could not start Caudra again";
const VERSION_FLAG: &str = "--version";
const PROBE: &str = "__session-migration";
const CURRENT: &[u8] = b"current\n";
const MIGRATE: &[u8] = b"migrate\n";
/// How long the binary a restart starts has to print its version.
const CHECK_BUDGET: Duration = Duration::from_secs(5);
const SERVE_RESTART_FAILED: &str = "Could not restart the Caudra server";
const SERVE_HINT: &str = "Run `caudra serve` to start it again.";
const NODE_RESTART_FAILED: &str = "Could not restart the Caudra node";
const NODE_HINT: &str = "Run `caudra node` to start it again.";
/// The binary this process runs from, even once replaced or removed on disk.
const OWN_BINARY: &str = "/proc/self/exe";

/// Flags that shape the whole run rather than its first session, which the
/// restarted process needs again.
const FORWARDED: &[&str] = &[
    "ephemeral",
    "no_snapshots",
    "provider_accounts",
    "no_commands",
    "no_rtk",
    "no_plugins",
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
    "incognito",
    "print",
    "prompt",
    "images",
    "model",
    "verbose",
    "continue_session",
    "space",
    "session",
    "output_format",
    "input_format",
    "exit_on_done",
    "name",
    "topics",
    "groups",
    "receive_broadcasts",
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
    "bare",
    "include_reasoning",
    "dry_run",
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

    /// This Caudra again from `binary` on its sessions, as [`restart_command`]
    /// starts it.
    pub(super) fn relaunching(
        binary: &Path,
        argv: impl IntoIterator<Item = OsString>,
        attached: &[SessionAddress],
        space: Option<SpaceId>,
    ) -> Result<Self, clap::Error> {
        Ok(Self {
            commands: falling_back(binary, &resumed_args(argv, attached, space)?),
            failed: RELAUNCH_FAILED,
            hint: RESUME_HINT,
        })
    }
}

/// How this `caudra serve` or `caudra node` started, to start it again for
/// a restart in place: the program as it was invoked, so a binary rebuilt
/// or updated at that path, or found first on `PATH`, runs, and its
/// arguments.
pub(super) struct Relaunch {
    binary: PathBuf,
    args: Vec<OsString>,
}

impl Relaunch {
    pub(super) fn of_this_process() -> Option<Self> {
        Some(Self {
            binary: invoked_binary()?,
            args: env::args_os().skip(1).collect(),
        })
    }

    /// Checks the binary before each restart.
    pub(super) fn restarts(
        &self,
        storage: Option<StateDir>,
        preflight: impl Fn(bool) -> Result<(), String> + Send + Sync + 'static,
    ) -> Restarts {
        let binary = self.binary.clone();
        Restarts {
            check: Arc::new(move |consent| {
                binary_runs(&binary)?;
                if let Some(storage) = &storage
                    && needs_migration(&binary, storage)?
                {
                    preflight(consent)?;
                }
                Ok(())
            }),
        }
    }

    /// `caudra serve` again.
    pub(super) fn serving(self) -> Restart {
        self.restart(SERVE_RESTART_FAILED, SERVE_HINT)
    }

    /// `caudra node` again.
    pub(super) fn node(self) -> Restart {
        self.restart(NODE_RESTART_FAILED, NODE_HINT)
    }

    fn restart(self, failed: &'static str, hint: &'static str) -> Restart {
        Restart {
            commands: falling_back(&self.binary, &self.args),
            failed,
            hint,
        }
    }
}

/// `binary` with `args`, then on Linux this process's own binary, which a
/// rebuild may have replaced on disk but which the kernel still holds, for
/// when `binary` does not start.
fn falling_back(binary: &Path, args: &[OsString]) -> Vec<Command> {
    let command = |program: &Path| {
        let mut command = Command::new(program);
        command.args(args);
        command
    };
    let mut commands = vec![command(binary)];
    if cfg!(target_os = "linux") {
        commands.push(command(Path::new(OWN_BINARY)));
    }
    commands
}

/// The program this process was started as: absolute when it was started by
/// a path, so a binary rebuilt or updated there runs, and the bare name when
/// it was found on `PATH`, which the restart searches again. Read it before
/// the process changes directory.
pub(super) fn invoked_binary() -> Option<PathBuf> {
    let invoked = PathBuf::from(env::args_os().next()?);
    if invoked.components().count() > 1 {
        path::absolute(&invoked).ok()
    } else {
        Some(invoked)
    }
}

pub fn migration_probe() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()? != PROBE {
        return None;
    }
    let Some(path) = args.next() else {
        return Some(ExitCode::FAILURE);
    };
    let storage = StateDir::from_path(path.into());
    match SessionDatabase::migration_required(&storage) {
        Ok(required) => {
            println!("{}", if required { "migrate" } else { "current" });
            Some(ExitCode::SUCCESS)
        }
        Err(error) => {
            eprintln!("{error}");
            Some(ExitCode::FAILURE)
        }
    }
}

fn needs_migration(binary: &Path, storage: &StateDir) -> Result<bool, String> {
    let refused = |why: &dyn Display| {
        format!(
            "Not restarting: {} could not check the session database ({why}).",
            binary.display()
        )
    };
    let mut child = Command::new(binary)
        .arg(PROBE)
        .arg(storage.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| refused(&error))?;
    if !matches!(child.wait_timeout(CHECK_BUDGET), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(refused(&"no answer in time"));
    }
    let output = child.wait_with_output().map_err(|error| refused(&error))?;
    if !output.status.success() {
        return Err(refused(&String::from_utf8_lossy(&output.stderr).trim()));
    }
    match output.stdout.as_slice() {
        CURRENT => Ok(false),
        MIGRATE => Ok(true),
        _ => Err(refused(&"unknown migration check response")),
    }
}

/// Whether `binary` prints its version within [`CHECK_BUDGET`], and if not,
/// why Caudra does not restart on it.
pub(super) fn binary_runs(binary: &Path) -> Result<(), String> {
    let refused = |why: &dyn Display| {
        format!(
            "Not restarting: {} {VERSION_FLAG} failed ({why}).",
            binary.display()
        )
    };
    let mut child = Command::new(binary)
        .arg(VERSION_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| refused(&error))?;
    match child.wait_timeout(CHECK_BUDGET) {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => Err(refused(&status)),
        Ok(None) => {
            child.kill().ok();
            child.wait().ok();
            Err(refused(&format_args!("no answer within {CHECK_BUDGET:?}")))
        }
        Err(error) => Err(refused(&error)),
    }
}

impl From<ExitCode> for Finish {
    fn from(code: ExitCode) -> Self {
        Self::Exit(code)
    }
}

/// `binary` resumes this directory's tabs with the forwarded flags of `argv`,
/// the arguments this process was started with. `space` is the one to work in
/// when none of the tabs was saved.
pub(super) fn restart_command(
    binary: &Path,
    argv: impl IntoIterator<Item = OsString>,
    attached: &[SessionAddress],
    space: Option<SpaceId>,
) -> Result<Command, clap::Error> {
    let mut command = Command::new(binary);
    command.args(resumed_args(argv, attached, space)?);
    Ok(command)
}

fn resumed_args(
    argv: impl IntoIterator<Item = OsString>,
    attached: &[SessionAddress],
    space: Option<SpaceId>,
) -> Result<Vec<OsString>, clap::Error> {
    let mut args = forwarded_args(argv)?;
    args.extend(space.map(|space| format!("--space={space}").into()));
    args.extend(
        attached
            .iter()
            .map(|address| format!("--attach={address}").into()),
    );
    Ok(args)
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

#[cfg(windows)]
type RestartCode = i32;
#[cfg(not(windows))]
type RestartCode = ExitCode;

/// Windows waits for the child and passes its full status back to main.
pub fn restart(restart: Restart) -> RestartCode {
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
            #[cfg(windows)]
            Ok(status) => return status.code().unwrap_or(1),
            #[cfg(not(windows))]
            Ok(status) => {
                return ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1));
            }
            Err(error) => error,
        };
        eprintln!("{failed} ({}): {error}", command.get_program().display());
    }
    eprintln!("{hint}");
    #[cfg(windows)]
    return 1;
    #[cfg(not(windows))]
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::Path;
    #[cfg(windows)]
    use std::process::Command;

    use caudra_storage::id::SpaceId;
    use clap::CommandFactory;
    use clap::builder::ArgAction;
    use test_case::test_case;

    use super::{CONTINUE, DROPPED, FORWARDED, binary_runs, forwarded_args, resumed_args};
    use crate::cli::Cli;

    const UNCLASSIFIED: &str = "every flag is either forwarded on restart or dropped";
    const NO_LONG: &str = "a forwarded flag needs a long name to be repeated";
    const UNSUPPORTED_ACTION: &str = "a forwarded flag is a switch or takes values";
    #[cfg(not(windows))]
    const RUNS: &str = "true";
    #[cfg(windows)]
    const RUNS: &str = "cmd.exe";
    const MISSING: &str = "/nonexistent/caudra";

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
    #[test_case(&["--append-system-prompt=-be brief"], &[CONTINUE, "--append-system-prompt=-be brief"]; "hyphen_values_stay_values")]
    #[test_case(&["--dangerously-skip-permissions"], &[CONTINUE, "--yolo"]; "aliases_forward_by_their_name")]
    fn restart_keeps_run_wide_flags(argv: &[&str], expected: &[&str]) {
        assert_eq!(args(argv), expected);
    }

    #[test]
    fn a_restart_works_in_the_space_it_names() {
        let space = SpaceId::generate();
        let argv = ["caudra", "--space", "Acme"].map(OsString::from);

        let resumed = resumed_args(argv, &[], Some(space)).unwrap();

        let named = format!("--space={space}");
        assert_eq!(resumed, [CONTINUE, &named].map(OsString::from));
    }

    #[cfg(windows)]
    #[test_case(789; "above_a_byte")]
    #[test_case(-42; "high_bit_set")]
    fn restart_reports_the_full_child_status(code: i32) {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/c", "exit", &code.to_string()]);
        assert_eq!(super::restart(super::Restart::resuming(command)), code);
    }

    #[test_case(RUNS, true ; "a_binary_that_runs")]
    #[test_case(MISSING, false ; "a_missing_binary")]
    fn only_a_binary_that_runs_is_restarted_on(binary: &str, runs: bool) {
        assert_eq!(binary_runs(Path::new(binary)).is_ok(), runs);
    }
}
