use std::env;
use std::net::{IpAddr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::tools::ToolRegistry;
use caudra_serve::{
    Claim, Instance, READY_LINE, RUNNING_LINE, Running, STOPPED_LINE, VERSION, pid_line, print_line,
};
use caudra_storage::{StateDir, hold_instance};
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cli::Cli;
use crate::setup;

/// Long enough for a server that is still starting to publish its address,
/// or one that is stopping to let go.
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const STOP_BUDGET: Duration = Duration::from_secs(5);
const VERSION_MISMATCH: u8 = 2;
const OTHER_VERSION: &str = "Pass --replace to serve this one instead.";

pub fn run(port: u16, bind: IpAddr, replace: bool, cli: &Cli) -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    let instance = match Instance::claim(&storage, CLAIM_BUDGET)? {
        Claim::Won(instance) => instance,
        Claim::Running(running) if replace => {
            Instance::replace(&storage, &running.record, STOP_BUDGET)?
        }
        Claim::Running(running) => return Ok(report_running(&running)),
    };
    let _hold = hold_instance(&storage).context("register this Caudra as running")?;

    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    let mut plugin_host = super::cli_plugin_host(cli, Arc::new(ToolRegistry::default()))?;
    let config = super::load_settings(&plugin_host, &cli.startup, &cwd, true)?
        .into_config(false)
        .context("invalid config")?;
    plugin_host.shutdown_checked()?;
    let _logging = setup::init_logging(&config.storage);
    cli.startup.upgrade.log();
    setup::init_telemetry(&config.telemetry);
    setup::install_panic_log_hook();
    setup::report_startup(setup::MODE_SERVE, None, &cwd);

    let server = instance.serve(SocketAddr::new(bind, port))?;
    print_line(format_args!("{READY_LINE}\n{}", server.login_url()?));
    server.wait();
    print_line(STOPPED_LINE);
    Ok(ExitCode::SUCCESS)
}

fn report_running(running: &Running) -> ExitCode {
    let record = &running.record;
    println!(
        "{RUNNING_LINE}\n{}\n{}",
        running.login_url,
        pid_line(record.pid)
    );
    if record.version == VERSION {
        return ExitCode::SUCCESS;
    }
    eprintln!(
        "It runs Caudra {}, and this is Caudra {VERSION}. {OTHER_VERSION}",
        record.version
    );
    ExitCode::from(VERSION_MISMATCH)
}
