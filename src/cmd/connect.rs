use std::env;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::Duration;

use caudra_config::connect::set_connect_enabled;
use caudra_config::global_config_path;
use caudra_lua::PluginHost;
use caudra_serve::{
    Claim, Instance, connect_disable, connect_enable, connect_forget, connect_status,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt};

use super::load_config;
use crate::cli::{Cli, ConnectAction};

/// Long enough for a server that is still starting to publish its address.
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const NO_GLOBAL_CONFIG: &str = "no global config directory to keep the connect setting in";
const ENABLED_FOR_NEXT: &str =
    "caudra connect is on. No Caudra server runs; caudra serve connects when it starts.";
const DISABLED_FOR_NEXT: &str = "caudra connect is off. No Caudra server runs.";
const NO_SERVER: &str = "No Caudra server runs. Start one with caudra serve.";

/// `caudra connect`: turns connect on in the global config and in the running
/// server, or runs `action` on it.
pub fn run(action: Option<ConnectAction>, cli: &Cli) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let claim = Instance::claim(&storage, CLAIM_BUDGET)?;
    if matches!(&claim, Claim::Won(_))
        && let Some(enabled) = match action {
            None => Some(true),
            Some(ConnectAction::Disable) => Some(false),
            Some(ConnectAction::Status | ConnectAction::Forget) => None,
        }
    {
        let path = global_config_path().ok_or_eyre(NO_GLOBAL_CONFIG)?;
        set_connect_enabled(&path, enabled).context("write the connect setting")?;
    }
    let printed = match (action, claim) {
        (None, Claim::Running(running)) => connect_enable(&running, io::stdout().is_terminal())?,
        (None, Claim::Won(_)) => ENABLED_FOR_NEXT.to_owned(),
        (Some(ConnectAction::Status), Claim::Running(running)) => connect_status(&running)?,
        (Some(ConnectAction::Status), Claim::Won(_)) => {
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
