// Vendored from microsandbox-cli 0.8.5 on crates.io (`lib/machine_cmd.rs`), published from
// https://github.com/superradcompany/microsandbox at commit 051eb600cca8c47147264ee5cb90a490ec14b395.
// Copyright Super Rad Company, licensed under the Apache License, Version 2.0. See
// THIRD_PARTY_LICENSES/Microsandbox.txt. Caudra removed the test module, made `run`
// record panics, and changed nothing else.
// Keep it in step with the microsandbox crates in the root Cargo.toml.

//! Handler for the `msb machine` subcommand.
//!
//! Parses CLI arguments, builds a [`microsandbox_runtime::vm::Config`], and delegates to
//! [`microsandbox_runtime::vm::enter()`]. This command **never returns**
//! — the VMM calls `_exit()` on guest shutdown.

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::mem::MaybeUninit;
use std::path::PathBuf;
#[cfg(unix)]
use std::{os::fd::FromRawFd, os::fd::OwnedFd};

use clap::Args;
use microsandbox_runtime::{
    launch::LaunchConfig,
    logging::LogLevel,
    vm::{
        AgentTransportProfile, Config, DiskMountSpec, UpperLayerSpec, UpperSpec, VmConfig,
        validate_disk_format,
    },
};

//--------------------------------------------------------------------------------------------------
// Types
//--------------------------------------------------------------------------------------------------

/// Arguments for the `msb machine` subcommand.
///
/// Only the operator-readable labels and the real inherited fds live on argv.
/// The bulk of the configuration — paths, env (incl. secrets), mounts, network
/// config — arrives as a JSON [`LaunchConfig`] over `--config-fd` (or
/// `--config-file` for manual invocation). See issue #997.
#[derive(Debug, Args)]
pub struct MachineArgs {
    /// Verify the selected guest reader before attaching detached recovery data.
    #[arg(long, hide = true)]
    pub require_storage_reader: bool,
    /// Set by legacy command routing, never inferred from a missing execution field.
    #[arg(skip)]
    pub legacy_launch: bool,
    /// Require captured execution; runtimes without this protocol reject the invocation.
    #[arg(long, hide = true)]
    pub restore: bool,
    /// Override automatic internal host/guest agent transport selection.
    #[arg(
        long = "agent-transport",
        hide = true,
        default_value = "auto",
        value_parser = parse_agent_transport_profile
    )]
    pub(crate) agent_transport: AgentTransportProfile,

    /// Name of the sandbox.
    #[arg(short = 'n', long = "name")]
    pub sandbox_name: String,

    /// Database ID of the sandbox.
    #[arg(long = "sandbox-id")]
    pub sandbox_id: i32,

    /// Log verbosity for the sandbox runtime (error, warn, info, debug, trace).
    #[arg(long = "log-level", value_name = "LOG_LEVEL", value_parser = parse_log_level)]
    pub log_level: Option<LogLevel>,

    /// Read end of the attached-parent watchdog pipe.
    #[cfg(unix)]
    #[arg(long = "parent-watch-fd", hide = true)]
    pub parent_watch_fd: Option<i32>,

    /// Write end of the startup JSON pipe.
    #[cfg(unix)]
    #[arg(long = "startup-fd", hide = true)]
    pub startup_fd: Option<i32>,

    /// Inherited descriptor owning this sandbox's lifecycle lock.
    #[cfg(unix)]
    #[arg(long = "lifecycle-lock-fd", hide = true)]
    pub lifecycle_lock_fd: Option<i32>,

    /// Windows named pipe used to write startup JSON.
    #[cfg(windows)]
    #[arg(long = "startup-pipe", hide = true)]
    pub startup_pipe: Option<String>,

    /// Adopt launcher-transferred disk locks from stdin before opening guest disks.
    #[cfg(windows)]
    #[arg(long = "disk-locks-stdin", hide = true)]
    pub disk_locks_stdin: bool,

    /// Forward VM console output to stdout.
    #[arg(long = "forward")]
    pub forward_output: bool,

    /// Number of virtual CPUs.
    #[arg(long, default_value_t = 1)]
    pub vcpus: u8,

    /// Memory in MiB.
    #[arg(long, default_value_t = 512)]
    pub memory_mib: u32,

    /// Maximum possible virtual CPUs (defaults to `--vcpus`).
    #[arg(long = "max-vcpus")]
    pub max_vcpus: Option<u8>,

    /// Maximum hotpluggable memory in MiB (defaults to `--memory-mib`).
    #[arg(long = "max-memory-mib")]
    pub max_memory_mib: Option<u32>,

    /// Inherited fd carrying the JSON [`LaunchConfig`] (set by the SDK).
    #[cfg(unix)]
    #[arg(long = "config-fd", hide = true)]
    pub config_fd: Option<i32>,

    /// Path to a JSON [`LaunchConfig`] file (manual invocation / debugging).
    #[arg(long = "config-file", hide = true)]
    pub config_file: Option<PathBuf>,
}

//--------------------------------------------------------------------------------------------------
// Functions
//--------------------------------------------------------------------------------------------------

/// Parse a sandbox runtime log level.
fn parse_log_level(s: &str) -> Result<LogLevel, String> {
    match s {
        "error" => Ok(LogLevel::Error),
        "warn" => Ok(LogLevel::Warn),
        "info" => Ok(LogLevel::Info),
        "debug" => Ok(LogLevel::Debug),
        "trace" => Ok(LogLevel::Trace),
        _ => Err(format!(
            "invalid log level: {s} (expected: error, warn, info, debug, trace)"
        )),
    }
}

/// Parse the hidden internal agent transport policy override.
fn parse_agent_transport_profile(s: &str) -> Result<AgentTransportProfile, String> {
    match s {
        "auto" => Ok(AgentTransportProfile::Auto),
        "combined" => Ok(AgentTransportProfile::Combined),
        "dual-port-v1" => Ok(AgentTransportProfile::DualPortV1),
        _ => Err(format!(
            "invalid agent transport: {s} (expected: auto, combined, dual-port-v1)"
        )),
    }
}

/// Run the sandbox process. This function **never returns**.
pub fn run(args: MachineArgs) -> ! {
    microsandbox::register_runtime_secret_cleaner();
    // Keep these sidecar handles on this never-returning stack until process teardown. They
    // are non-inheritable, so unrelated descendants cannot extend the sandbox's ownership.
    #[cfg(windows)]
    let _disk_locks = if args.disk_locks_stdin {
        // SAFETY: the private startup pipe carries handles duplicated exclusively into this
        // process by the launcher. No other runtime code has adopted them.
        unsafe { microsandbox_runtime::disk_lock_handoff::receive(std::io::stdin().lock()) }
            .unwrap_or_else(|error| {
                eprintln!("failed to receive disk ownership: {error}");
                std::process::exit(2);
            })
    } else {
        Vec::new()
    };
    let launch = match load_launch_config(&args) {
        Ok(launch) => launch,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    super::crash::record_panics(launch.log_dir.clone());
    #[cfg(unix)]
    let parent_watchdog = match args
        .parent_watch_fd
        .map(parent_watchdog_from_fd)
        .transpose()
    {
        Ok(fd) => fd,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    #[cfg(unix)]
    let startup_fd = match args.startup_fd.map(startup_from_fd).transpose() {
        Ok(fd) => fd,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let run_dir = launch_run_dir(&launch);
    #[cfg(unix)]
    let lifecycle_guard = match args.lifecycle_lock_fd {
        Some(fd) => match lifecycle_guard_from_fd(fd) {
            Ok(guard) => guard,
            Err(err) => {
                eprintln!("{err}");
                std::process::exit(2);
            }
        },
        None => {
            match microsandbox_runtime::ipc::acquire_lifecycle_guard(&run_dir, &args.sandbox_name) {
                Ok(guard) => guard,
                Err(err) => {
                    eprintln!("failed to acquire sandbox lifecycle ownership: {err}");
                    std::process::exit(2);
                }
            }
        }
    };
    #[cfg(not(unix))]
    let lifecycle_guard =
        microsandbox_runtime::ipc::acquire_lifecycle_guard(&run_dir, &args.sandbox_name)
            .unwrap_or_else(|err| {
                eprintln!("failed to acquire sandbox lifecycle ownership: {err}");
                std::process::exit(2);
            });
    let nested_virt = launch.resolve_nested_virt();
    let is_vmdk = launch.rootfs.disk_format.as_deref() == Some("vmdk");
    let disks = match parse_disk_args(&launch.disks) {
        Ok(disks) => disks,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    // Restored managed chains and user-supplied disk-image roots ride the typed UpperSpec. The
    // ordinary managed ext4 fast path stays on rootfs_upper. Exactly one representation is used.
    let rootfs_upper_spec = if !launch.rootfs.upper_layers.is_empty() {
        if launch.rootfs.upper.is_some() || launch.rootfs.upper_format.is_some() {
            eprintln!("upper_layers cannot be combined with upper or upper_format");
            std::process::exit(2);
        }
        let layers = launch
            .rootfs
            .upper_layers
            .iter()
            .map(|layer| {
                let format = validate_disk_format(Some(&layer.format)).unwrap_or_else(|err| {
                    eprintln!("upper layer format: {err}");
                    std::process::exit(2);
                });
                UpperLayerSpec {
                    path: layer.path.clone(),
                    format,
                }
            })
            .collect();
        Some(UpperSpec {
            layers,
            read_only: false,
        })
    } else {
        match (&launch.rootfs.upper, &launch.rootfs.upper_format) {
            (Some(upper), Some(format)) => {
                let format = match validate_disk_format(Some(format)) {
                    Ok(format) => format,
                    Err(err) => {
                        eprintln!("upper disk format: {err}");
                        std::process::exit(2);
                    }
                };
                Some(UpperSpec {
                    layers: vec![UpperLayerSpec {
                        path: upper.clone(),
                        format,
                    }],
                    read_only: false,
                })
            }
            _ => None,
        }
    };
    let rootfs_upper =
        if launch.rootfs.upper_format.is_none() && launch.rootfs.upper_layers.is_empty() {
            launch.rootfs.upper
        } else {
            None
        };
    let rootfs_disk_spec = if launch.rootfs.disk_layers.is_empty() {
        None
    } else {
        if launch.rootfs.disk.is_some() {
            eprintln!("disk_layers cannot be combined with disk");
            std::process::exit(2);
        }
        let layers = launch
            .rootfs
            .disk_layers
            .iter()
            .map(|layer| {
                let format = validate_disk_format(Some(&layer.format)).unwrap_or_else(|err| {
                    eprintln!("root disk layer format: {err}");
                    std::process::exit(2);
                });
                UpperLayerSpec {
                    path: layer.path.clone(),
                    format,
                }
            })
            .collect();
        Some(UpperSpec {
            layers,
            read_only: false,
        })
    };
    if let Some(profile_name) = &launch.placement_profile_name
        && launch.placement_profile.is_none()
    {
        eprintln!(
            "placement profile `{profile_name}` is not defined in runtime.placement_profiles"
        );
        std::process::exit(2);
    }
    if let Err(err) = VmConfig::validate_fs_state_limit(launch.fs_state_limit_bytes) {
        eprintln!("{err}");
        std::process::exit(2);
    }
    let vm_config = VmConfig {
        libkrunfw_path: launch.libkrunfw_path,
        thp: launch.thp,
        nested_virt,
        guest_clock: launch.guest_clock,
        memory_cache_dir: launch.memory_cache_dir,
        vcpus: args.vcpus,
        memory_mib: args.memory_mib,
        max_cpus: args.max_vcpus.unwrap_or(args.vcpus).max(args.vcpus),
        max_memory_mib: args
            .max_memory_mib
            .unwrap_or(args.memory_mib)
            .max(args.memory_mib),
        cpu_placement: launch.cpu_placement,
        placement_profile_name: launch.placement_profile_name,
        placement_profile: launch.placement_profile,
        fs_state_limit_bytes: launch.fs_state_limit_bytes,
        block_writeback_limit_bytes: launch.block_writeback_limit_bytes,
        rootfs_path: launch.rootfs.path,
        rootfs_follow_root_symlinks: launch.rootfs.follow_root_symlinks,
        rootfs_vmdk: if is_vmdk {
            launch.rootfs.disk.clone()
        } else {
            None
        },
        rootfs_upper,
        rootfs_upper_spec,
        rootfs_disk: if is_vmdk { None } else { launch.rootfs.disk },
        rootfs_disk_format: if is_vmdk {
            None
        } else {
            launch.rootfs.disk_format
        },
        rootfs_disk_readonly: launch.rootfs.disk_readonly,
        rootfs_disk_spec,
        rootfs_disk_runtime_owned: launch.rootfs.disk_runtime_owned,
        mounts: launch.mounts,
        owned_volumes: launch.owned_volumes,
        file_mounts: launch.file_mounts,
        disks,
        vsock: launch.vsock,
        backends: vec![],
        init_path: launch.init_path,
        bootstrap: launch.bootstrap,
        exec_path: launch.exec_path,
        exec_args: launch.exec_args,
        #[cfg(feature = "net")]
        network: launch.network.unwrap_or_default(),
        #[cfg(feature = "net")]
        deployment_profile: launch.deployment_profile,
        #[cfg(feature = "net")]
        multi_tenant: launch.multi_tenant,
        #[cfg(feature = "net")]
        sandbox_slot: launch.sandbox_slot,
        checkpoint_restore: launch.checkpoint_restore,
    };

    let config = Config {
        retention_source: launch.retention_source,
        agent_transport: args.agent_transport,
        sandbox_name: args.sandbox_name,
        sandbox_id: args.sandbox_id,
        log_level: args.log_level,
        sandbox_db_path: launch.db_path,
        sandbox_db_connect_timeout_secs: launch.db_connect_timeout_secs,
        log_dir: launch.log_dir,
        runtime_dir: launch.runtime_dir,
        sandboxes_dir: launch.sandboxes_dir,
        run_dir,
        lifecycle_guard,
        cpu_lease_dir: launch.cpu_lease_dir,
        writeback_lease_dir: launch.writeback_lease_dir,
        block_writeback_pool_bytes: launch.block_writeback_pool_bytes,
        agent_sock_path: launch.agent_sock,
        startup_command: launch.startup,
        #[cfg(unix)]
        startup_fd,
        #[cfg(windows)]
        startup_pipe: args.startup_pipe,
        #[cfg(unix)]
        parent_watchdog,
        forward_output: args.forward_output,
        idle_timeout_secs: launch.lifecycle.idle_timeout_secs,
        max_duration_secs: launch.lifecycle.max_duration_secs,
        metrics_sample_interval_ms: if launch.metrics.disabled {
            None
        } else {
            std::num::NonZero::new(launch.metrics.sample_interval_ms)
        },
        metrics_slot: launch.metrics.slot,
        vm: vm_config,
    };

    microsandbox_runtime::vm::enter(config)
}

/// Resolve the runtime artifact root across launch-config generations.
fn launch_run_dir(launch: &LaunchConfig) -> PathBuf {
    if !launch.run_dir.as_os_str().is_empty() {
        return launch.run_dir.clone();
    }

    // Older launchers bind `<run>/agent/<hash>.sock` and do not serialize a
    // run root. Recover it from that stable legacy endpoint when possible.
    if let Some(agent_dir) = launch.agent_sock.parent()
        && agent_dir.file_name().is_some_and(|name| name == "agent")
        && let Some(run_dir) = agent_dir.parent()
    {
        return run_dir.to_path_buf();
    }

    // The pre-hash deep-path fallback lives below the sandbox root, so it
    // carries no run-root information. Existing homes colocate `run` beside
    // `sandboxes`; this inference is only used for old launch payloads.
    launch
        .sandboxes_dir
        .parent()
        .map(|home| home.join(microsandbox_utils::RUN_SUBDIR))
        .unwrap_or_default()
}

/// Load the JSON [`LaunchConfig`] for this sandbox from the inherited config
/// fd, or from `--config-file <path>` for manual invocation.
///
/// The launcher keeps only operator-readable labels on the real argv and
/// serializes the rest — network config, env (including secrets), mounts, and
/// paths — to an inherited fd, so they no longer appear in `ps` or
/// `/proc/<pid>/cmdline`. See issue #997.
fn load_launch_config(args: &MachineArgs) -> Result<LaunchConfig, String> {
    #[cfg(unix)]
    let bytes = match (args.config_fd, &args.config_file) {
        (Some(fd), _) => read_config_fd(fd)?,
        (None, Some(path)) => std::fs::read(path)
            .map_err(|e| format!("failed to read --config-file {}: {e}", path.display()))?,
        (None, None) => {
            return Err("missing --config-fd or --config-file for `msb machine`".to_string());
        }
    };
    #[cfg(windows)]
    let bytes = match &args.config_file {
        Some(path) => std::fs::read(path)
            .map_err(|e| format!("failed to read --config-file {}: {e}", path.display()))?,
        None => return Err("missing --config-file for `msb machine`".to_string()),
    };
    let config = if args.legacy_launch {
        microsandbox_runtime::compat::launch::decode_legacy(&bytes)?
    } else {
        LaunchConfig::decode(&bytes)?
    };
    if !config.protected_guest_state {
        return Err("upgrade required: this runtime requires a patched SDK or CLI that prepares protected sandbox state; update the launching application and retry".into());
    }
    if args.restore != (config.execution == microsandbox_runtime::launch::ExecutionIntent::Restore)
    {
        return Err("--restore and launch execution intent disagree".into());
    }
    Ok(config)
}

/// Read the full contents of the inherited config fd, taking ownership so it
/// is closed once consumed.
#[cfg(unix)]
fn read_config_fd(fd: i32) -> Result<Vec<u8>, String> {
    if fd < 0 {
        return Err(format!(
            "invalid --config-fd: must be non-negative, got {fd}"
        ));
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read --config-fd {fd}: {e}"))?;
    Ok(bytes)
}

#[cfg(unix)]
fn parent_watchdog_from_fd(fd: i32) -> Result<OwnedFd, String> {
    validate_pipe_fd(
        fd,
        microsandbox_runtime::vm::PARENT_WATCH_FD,
        "parent-watch-fd",
    )?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(unix)]
fn startup_from_fd(fd: i32) -> Result<OwnedFd, String> {
    validate_pipe_fd(fd, microsandbox_runtime::vm::STARTUP_FD, "startup-fd")?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(unix)]
fn lifecycle_guard_from_fd(
    fd: i32,
) -> Result<microsandbox_runtime::ipc::SandboxLifecycleGuard, String> {
    validate_open_fd(
        fd,
        microsandbox_runtime::vm::LIFECYCLE_LOCK_FD,
        "lifecycle-lock-fd",
    )?;
    let file = unsafe { File::from_raw_fd(fd) };
    Ok(microsandbox_runtime::ipc::SandboxLifecycleGuard::from_inherited_file(file))
}

#[cfg(unix)]
fn validate_pipe_fd(fd: i32, expected_fd: i32, arg_name: &str) -> Result<(), String> {
    validate_open_fd(fd, expected_fd, arg_name)?;

    let mut stat = MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(format!(
            "invalid --{arg_name} {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let stat = unsafe { stat.assume_init() };
    let file_type = stat.st_mode & libc::S_IFMT as libc::mode_t;
    if file_type != libc::S_IFIFO as libc::mode_t {
        return Err(format!("invalid --{arg_name} {fd}: fd is not a pipe"));
    }

    Ok(())
}

#[cfg(unix)]
fn validate_open_fd(fd: i32, expected_fd: i32, arg_name: &str) -> Result<(), String> {
    if fd < 0 {
        return Err(format!(
            "invalid --{arg_name}: fd must be non-negative, got {fd}"
        ));
    }
    if fd != expected_fd {
        return Err(format!(
            "invalid --{arg_name}: expected {expected_fd}, got {fd}",
        ));
    }

    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(format!(
            "invalid --{arg_name} {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }

    Ok(())
}

/// Parse `--disk id:host_path:format[:ro][:snapshot-owned]` entries into typed specs.
///
/// `guest` and `fstype` are not in this arg. They travel in the typed guest
/// bootstrap consumed by agentd, so the runtime only needs what `DiskBuilder`
/// will set.
///
/// Malformed entries are hard errors so bootstrap cannot mention a disk that
/// the runtime silently failed to attach.
fn parse_disk_args(entries: &[String]) -> Result<Vec<DiskMountSpec>, String> {
    entries
        .iter()
        .map(|entry| parse_one_disk_arg(entry))
        .collect()
}

fn parse_one_disk_arg(entry: &str) -> Result<DiskMountSpec, String> {
    let (id, rest) = entry.split_once(':').ok_or_else(|| {
        format!("invalid --disk entry, expected id:host:format[:ro], got: {entry:?}")
    })?;
    if id.is_empty() {
        return Err(format!("invalid --disk entry with empty id: {entry:?}"));
    }

    // This must-understand suffix is emitted only by the trusted launcher after ownership
    // resolution. Older runtimes reject it as an unknown format instead of assuming ownership.
    let (rest, lifecycle_owned) = match rest.strip_suffix(":lifecycle-owned") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let (rest, snapshot_owned) = match rest.strip_suffix(":snapshot-owned") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    if lifecycle_owned && !snapshot_owned {
        return Err("lifecycle-owned disks must also be snapshot-owned".into());
    }
    let (rest, readonly) = match rest.strip_suffix(":ro") {
        Some(rest) => (rest, true),
        None => (rest, false),
    };
    let (host, fmt_str) = rest.rsplit_once(':').ok_or_else(|| {
        format!("invalid --disk entry, expected id:host:format[:ro], got: {entry:?}")
    })?;
    if host.is_empty() {
        return Err(format!(
            "invalid --disk entry with empty host path: {entry:?}"
        ));
    }
    let format = match microsandbox_runtime::vm::validate_disk_format(Some(fmt_str)) {
        Ok(f) => f,
        Err(_) => {
            return Err(format!(
                "invalid --disk entry with unknown format {fmt_str:?}: {entry:?}"
            ));
        }
    };

    Ok(DiskMountSpec {
        id: id.to_string(),
        host: PathBuf::from(host),
        layers: Vec::new(),
        guest: String::new(), // consumed only by agentd via env
        format,
        fstype: None, // ditto
        readonly,
        snapshot_owned,
        lifecycle_owned,
    })
}
