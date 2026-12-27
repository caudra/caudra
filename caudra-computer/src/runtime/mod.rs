//! Caudra as its own microsandbox runtime. The SDK starts every VM by executing its runtime
//! with a hidden command, as the `msb` CLI does with itself, and that runtime is `caudra`.

mod crash;
pub mod home;
pub mod kernel;
pub mod kvm;
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod machine_cmd;
#[cfg(all(target_os = "linux", any(test, target_env = "musl")))]
mod static_kernel;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use microsandbox::config::set_sdk_msb_path;
use microsandbox::runtime::register_own_runtime;
use microsandbox_filesystem::agentd::{
    EMBEDDED_STORAGE_READER, initialize_agentd_payload, initialize_embedded_reader,
};
use microsandbox_runtime::launch::LaunchCapabilities;
use microsandbox_runtime::logging::LogLevel;
use microsandbox_runtime::nested_virt_supported;
use microsandbox_runtime::vm::enter_snapshot_editor;
use tracing_subscriber::EnvFilter;

use machine_cmd::MachineArgs;

/// The microsandbox release Caudra links. The SDK refuses a runtime that reports another.
pub const MSB_VERSION: &str = microsandbox_utils::PREBUILT_VERSION;
const RUNTIME_COMMANDS: [&str; 3] = ["machine", "__launch-protocol", "__snapshot-editor"];
const DEFAULT_LOG_LEVEL: LogLevel = LogLevel::Info;
/// oci-client logs registry tokens at debug level.
const OCI_CLIENT_LOG_DIRECTIVE: &str = "oci_client=info";
const LAUNCH_PROTOCOLS: [u32; 2] = [2, 1];
const FAILURE_EXIT: u8 = 1;
const STORAGE_READER_EXIT: u8 = 2;

/// The SDK reads its runtime's version from this section before it falls back to running
/// `--version`.
#[allow(unsafe_code)]
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".msbver"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__TEXT,__msbver"))]
static MSB_VERSION_SECTION: [u8; MSB_VERSION.len()] = match MSB_VERSION.as_bytes().first_chunk() {
    Some(bytes) => *bytes,
    None => unreachable!(),
};

#[derive(Parser)]
enum RuntimeCommand {
    Machine(Box<MachineArgs>),
    #[command(name = "__launch-protocol")]
    LaunchProtocol,
    #[command(name = "__snapshot-editor")]
    SnapshotEditor {
        firmware: PathBuf,
        scratch: PathBuf,
        chain: PathBuf,
        lower: Option<PathBuf>,
    },
}

/// Makes this executable the SDK's runtime, and runs a VM, a capability probe, or a snapshot
/// editor when the SDK started this process for one. Call it first in `main`, before any thread
/// starts: the VMM forks, and the runtime registration captures this executable's identity.
///
/// The SDK learns the runtime path through its process-level setting rather than `MSB_PATH`, so
/// shells and terminals that Caudra starts never inherit it. A `MSB_PATH` the user set still wins.
pub fn dispatch_runtime() -> Option<ExitCode> {
    std::hint::black_box(&MSB_VERSION_SECTION);
    #[cfg(target_env = "musl")]
    std::hint::black_box(static_kernel::krunfw_get_kernel as *const ());
    if let Ok(executable) = env::current_exe() {
        set_sdk_msb_path(executable);
    }
    if let Err(error) = register_own_runtime(own_launch_capabilities) {
        tracing::debug!(%error, "launch checks of this executable will probe it as a child");
    }
    let command = env::args().nth(1)?;
    if !RUNTIME_COMMANDS.contains(&command.as_str()) {
        return None;
    }
    Some(match RuntimeCommand::parse() {
        RuntimeCommand::LaunchProtocol => print_launch_protocol(),
        RuntimeCommand::SnapshotEditor {
            firmware,
            scratch,
            chain,
            lower,
        } => match enter_snapshot_editor(&firmware, &scratch, &chain, lower.as_deref()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("snapshot editor: {error}");
                ExitCode::from(FAILURE_EXIT)
            }
        },
        RuntimeCommand::Machine(args) => run_machine(*args),
    })
}

fn print_launch_protocol() -> ExitCode {
    match serde_json::to_string(&own_launch_capabilities()) {
        Ok(capabilities) => {
            println!("{capabilities}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("launch protocol: {error}");
            ExitCode::from(FAILURE_EXIT)
        }
    }
}

/// The VMM. Its stderr is the sandbox's runtime log, so it logs without colour.
fn run_machine(mut args: MachineArgs) -> ExitCode {
    let level = args.log_level.unwrap_or(DEFAULT_LOG_LEVEL);
    args.log_level = Some(level);
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::new(format!(
            "{},{OCI_CLIENT_LOG_DIRECTIVE}",
            level.as_str()
        )))
        .with_ansi(false)
        .init();
    if args.require_storage_reader {
        if !EMBEDDED_STORAGE_READER || initialize_embedded_reader().is_err() {
            eprintln!("this caudra build has no embedded storage recovery reader");
            return ExitCode::from(STORAGE_READER_EXIT);
        }
    } else if let Err(error) = initialize_agentd_payload() {
        eprintln!("failed to select the guest agent: {error}");
        return ExitCode::from(FAILURE_EXIT);
    }
    machine_cmd::run(args)
}

/// What this runtime supports, matching the `msb` 0.8.5 CLI built with its `net` feature.
fn own_launch_capabilities() -> LaunchCapabilities {
    LaunchCapabilities {
        storage_reader: EMBEDDED_STORAGE_READER,
        protected_guest_state: true,
        header_fields: Some(true),
        protocols: LAUNCH_PROTOCOLS.to_vec(),
        required_restore_backing: true,
        tcp_accept_queue_size: true,
        tcp_nagle: true,
        max_inbound_tcp_connections: true,
        http_deny_message: true,
        http_deny_json: true,
        http_connect_proxy: true,
        http_connect_proxy_auth: true,
        guest_clock: true,
        fs_state_limit: true,
        configuration_retention: true,
        nested_virt: Some(nested_virt_supported().unwrap_or(false)),
        exec_limits: true,
        multi_tenant: true,
        deferred_command_bindings: true,
        restored_exec_limits: true,
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    const LOAD_EXTENSION: &str = "SELECT load_extension('x')";
    const LOADER_DISABLED: &str = "not authorized";

    /// The bundled SQLite keeps its extension loader compiled in for sqlx, which microsandbox
    /// links; `.cargo/config.toml` says why that is safe while this holds.
    #[test]
    fn sqlite_refuses_to_load_extensions() {
        let connection = Connection::open_in_memory().unwrap();
        let error = connection
            .query_row(LOAD_EXTENSION, [], |_| Ok(()))
            .unwrap_err();
        assert_eq!(error.to_string(), LOADER_DISABLED);
    }
}
