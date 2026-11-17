use std::env;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use caudra_config::connect::{LocationChoice, set_connect_enabled, set_connect_location};
use caudra_config::global_config_path;
use caudra_lua::PluginHost;
use caudra_serve::{
    Claim, ConnectPreview, Instance, STALE_CONNECT, connect_disable, connect_enable,
    connect_forget, connect_location_change, connect_rotate, connect_rotation_preview,
    connect_status,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail};

use super::load_config;
use crate::cli::{Cli, ConnectAction};

/// Long enough for a server that is still starting to publish its address.
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const NO_GLOBAL_CONFIG: &str = "no global config directory to keep the connect setting in";
const ENABLED_FOR_NEXT: &str =
    "caudra connect is on. No Caudra server runs; caudra serve connects when it starts.";
const DISABLED_FOR_NEXT: &str = "caudra connect is off. No Caudra server runs.";
const NO_SERVER: &str = "No Caudra server runs. Start one with caudra serve.";
const CONFIRM_LOCATION: &str = "Changing location gives this device a new address. Run with --yes to confirm without a terminal.";
const CONFIRM_ROTATION: &str =
    "Rotating gives this device a new address. Run with --yes to confirm without a terminal.";
const CONTINUE_PROMPT: &str = "Continue? [y/N] ";

/// `caudra connect`: turns connect on in the global config and in the running
/// server, or runs `action` on it.
pub fn run(
    action: Option<ConnectAction>,
    location: Option<LocationChoice>,
    yes: bool,
    cli: &Cli,
) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let mut claim = Instance::claim(&storage, CLAIM_BUDGET)?;
    let mut expected_device_id = None;
    if action.is_none() {
        let preview = enable_preview(&claim, &storage, cli, location.as_ref())?;
        if let Some(message) = &preview.message {
            drop(claim);
            eprintln!("{message}");
            if !confirm(
                yes,
                io::stdin().is_terminal(),
                CONFIRM_LOCATION,
                read_answer,
            )? {
                return Ok(ExitCode::FAILURE);
            }
            claim = Instance::claim(&storage, CLAIM_BUDGET)?;
            if enable_preview(&claim, &storage, cli, location.as_ref())? != preview {
                bail!(STALE_CONNECT);
            }
            expected_device_id = preview.device_id;
        }
        if matches!(claim, Claim::Won(_))
            && let Some(location) = &location
        {
            let path = global_config_path().ok_or_eyre(NO_GLOBAL_CONFIG)?;
            set_connect_location(&path, location.clone()).context("write the connect location")?;
        }
    }
    if matches!(&claim, Claim::Won(_))
        && let Some(enabled) = match action {
            None => Some(true),
            Some(ConnectAction::Disable) => Some(false),
            Some(ConnectAction::Status | ConnectAction::Forget | ConnectAction::Rotate { .. }) => {
                None
            }
        }
    {
        let path = global_config_path().ok_or_eyre(NO_GLOBAL_CONFIG)?;
        set_connect_enabled(&path, enabled).context("write the connect setting")?;
    }
    let printed = match (action, claim) {
        (None, Claim::Running(running)) => connect_enable(
            &running,
            io::stdout().is_terminal(),
            location,
            expected_device_id,
        )?,
        (None, Claim::Won(_)) => ENABLED_FOR_NEXT.to_owned(),
        (Some(ConnectAction::Status), Claim::Running(running)) => connect_status(&running)?,
        (Some(ConnectAction::Rotate { yes }), Claim::Running(running)) => {
            eprintln!("{}", connect_rotation_preview(&running)?);
            if !confirm(
                yes,
                io::stdin().is_terminal(),
                CONFIRM_ROTATION,
                read_answer,
            )? {
                return Ok(ExitCode::FAILURE);
            }
            connect_rotate(&running)?
        }
        (Some(ConnectAction::Status | ConnectAction::Rotate { .. }), Claim::Won(_)) => {
            eprintln!("{NO_SERVER}");
            return Ok(ExitCode::FAILURE);
        }
        (Some(ConnectAction::Disable), Claim::Running(running)) => connect_disable(&running)?,
        (Some(ConnectAction::Disable), Claim::Won(_)) => DISABLED_FOR_NEXT.to_owned(),
        (Some(ConnectAction::Forget), claim) => {
            let cwd = env::current_dir().context("read the working directory")?;
            let config = load_config(&PluginHost::disabled(), cli, &cwd, false)?.connect;
            match claim {
                Claim::Running(running) => {
                    connect_forget(Some(&running), storage.persistent_path(), config)?
                }
                Claim::Won(_held) => connect_forget(None, storage.persistent_path(), config)?,
            }
        }
    };
    println!("{printed}");
    Ok(ExitCode::SUCCESS)
}

fn enable_preview(
    claim: &Claim,
    storage: &StateDir,
    cli: &Cli,
    location: Option<&LocationChoice>,
) -> Result<ConnectPreview> {
    let cwd = env::current_dir().context("read the working directory")?;
    let config = load_config(&PluginHost::disabled(), cli, &cwd, false)?.connect;
    let running = match claim {
        Claim::Running(running) => Some(running),
        Claim::Won(_) => None,
    };
    Ok(connect_location_change(
        running,
        storage.persistent_path(),
        config,
        location,
    )?)
}

/// Whether the user confirmed an address change: `yes`, or an answer read
/// on a terminal. Without one, it fails with `without_terminal`.
fn confirm(
    yes: bool,
    terminal: bool,
    without_terminal: &'static str,
    read_answer: impl FnOnce() -> io::Result<String>,
) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !terminal {
        bail!(without_terminal);
    }
    Ok(matches!(
        read_answer()?.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn read_answer() -> io::Result<String> {
    eprint!("{CONTINUE_PROMPT}");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{CONFIRM_LOCATION, CONFIRM_ROTATION, confirm};

    #[test_case(true, false, CONFIRM_LOCATION; "yes_without_terminal")]
    #[test_case(true, true, CONFIRM_LOCATION; "yes_with_terminal")]
    #[test_case(false, false, CONFIRM_LOCATION; "non_interactive_refusal")]
    #[test_case(false, false, CONFIRM_ROTATION; "non_interactive_rotation_refusal")]
    fn confirmation_without_input(yes: bool, terminal: bool, without_terminal: &'static str) {
        let result = confirm(yes, terminal, without_terminal, || {
            panic!("must not read input")
        });
        if yes {
            assert!(result.unwrap());
        } else {
            assert_eq!(result.unwrap_err().to_string(), without_terminal);
        }
    }

    #[test_case("y\n", true; "short_yes")]
    #[test_case(" YES \n", true; "case_and_whitespace")]
    #[test_case("n\n", false; "no")]
    #[test_case("\n", false; "default_no")]
    #[test_case("", false; "end_of_input")]
    fn interactive_confirmation(answer: &str, confirmed: bool) {
        assert_eq!(
            confirm(false, true, CONFIRM_LOCATION, || Ok(answer.into())).unwrap(),
            confirmed
        );
    }
}
