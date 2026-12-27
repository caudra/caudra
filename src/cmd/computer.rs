//! `caudra computer`: computers from the command line, for people and for debugging.

use std::process::ExitCode;

use caudra_serve::{NodeError, linked_labels, own_node_id};
use caudra_storage::StateDir;
use caudra_ui::KnownMachines;
use color_eyre::Result;
#[cfg(not(caudra_computers))]
use color_eyre::eyre::bail;

use crate::cli::{Cli, ComputerAction};

#[cfg(caudra_computers)]
pub(super) mod firewall;
#[cfg(caudra_computers)]
mod launches;
#[cfg(caudra_computers)]
mod linked;
#[cfg(caudra_computers)]
mod sessions;
#[cfg(caudra_computers)]
mod templates;
#[cfg(caudra_computers)]
mod transfer;
#[cfg(caudra_computers)]
mod update;

const INVALID_NODE_ID: &str = "this machine's link key names no valid node id";

/// The machines this one knows, as `/computers` names them. A machine without a link key has no
/// id, and so keeps no session of a computer.
pub(super) fn known_machines(state: &StateDir) -> Result<KnownMachines, String> {
    let own = match own_node_id(state) {
        Ok(id) => id.parse().map_err(|_| INVALID_NODE_ID.to_owned())?,
        Err(NodeError::NoKey) => return Ok(KnownMachines::default()),
        Err(error) => return Err(error.to_string()),
    };
    let labels = linked_labels(state)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter_map(|(id, label)| Some((id.parse().ok()?, label)))
        .collect();
    Ok(KnownMachines {
        own: Some(own),
        labels,
    })
}

#[cfg(not(caudra_computers))]
const UNSUPPORTED_HOST: &str =
    "computers require Linux with KVM or a native Apple Silicon build on macOS 14 or later";

#[cfg(not(caudra_computers))]
pub(super) fn run(_action: ComputerAction, _node: Option<String>, _cli: &Cli) -> Result<ExitCode> {
    bail!(UNSUPPORTED_HOST)
}

/// Acts on the computers of linked machine `node`, or of this machine without one.
#[cfg(caudra_computers)]
pub(super) fn run(action: ComputerAction, node: Option<String>, cli: &Cli) -> Result<ExitCode> {
    if let ComputerAction::Update {
        stage_node: Some(archive),
        for_computer: None,
        sha256,
        json,
        ..
    } = action
    {
        return update::stage_node(&archive, sha256, json, None);
    }
    if let Some(command) = transfer::Command::from_action(&action) {
        return command.run(node.as_deref());
    }
    if let ComputerAction::Sessions {
        computer,
        session,
        json,
    } = &action
    {
        return sessions::run(node.as_deref(), computer, *session, *json);
    }
    match node {
        Some(node) => linked::run(action, node),
        None => local::run(action, cli),
    }
}

#[cfg(caudra_computers)]
mod local {
    use std::cell::Cell;
    use std::env;
    use std::fmt::Display;
    use std::fs::{self, OpenOptions};
    use std::future::{self, Future};
    use std::io::{self, BufRead, IsTerminal, Read, Write};
    use std::iter;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{self, Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use caudra_agent::tools::ToolRegistry;
    use caudra_agent::tools::native::computer::wire::MAX_FILE_BYTES;
    use caudra_computer::archive::Archive;
    use caudra_computer::backend::{
        self, Command as GuestCommand, ComputerBackend, ExecEvent, ExecSpec, FileRead, LOGIN_SHELL,
        ProcessSpec, PtyAttachment, PtyEvent, PtySize, PtySpec, Resize, ResizeEffect, Size,
        SizeField,
    };
    use caudra_computer::catalog::{Catalog, memory_warning};
    use caudra_computer::machine::Machine;
    use caudra_computer::microsandbox::{MicrosandboxBackend, OpenError};
    use caudra_computer::name;
    use caudra_computer::progress::{Phase, Progress};
    use caudra_computer::registry::{
        AdminAccess, Computer, Computers, CreateRequest, DesktopState, LifecycleView,
        NetworkDevice, Opened, RegistryError, ResizePolicy, SizePlan, USER_CREATOR,
    };
    use caudra_computer::runtime::home;
    use caudra_computer::runtime::kernel::{self, KernelOffer, KernelStatus};
    use caudra_config::ComputersConfig;
    use caudra_config::computers::ComputerNetwork;
    use caudra_storage::StateDir;
    use caudra_storage::auth::now_millis;
    use caudra_storage::computers::{ComputerKind, ComputerStore};
    use caudra_storage::id::ComputerId;
    use caudra_storage::projects::local_project_id;
    use color_eyre::Result;
    use color_eyre::eyre::{Context, bail};
    use indicatif::{HumanBytes, HumanDuration, ProgressBar, ProgressDrawTarget};
    use libc::O_NONBLOCK;
    use rustix::termios::{self, OptionalActions, Termios};
    use serde::Serialize;
    use tokio::runtime::Runtime;
    use tokio::signal::unix::{SignalKind, signal};
    use tokio::sync::mpsc;
    use tokio::time;

    use super::update::{Update, download_node, stage_node};
    use super::{firewall, launches, templates};
    use crate::cli::{
        Cli, ComputerAction, ComputerAdminArg, ComputerImageAction, ComputerNetworkArg, CopyEnd,
    };
    use crate::progress::{BAR_REFRESH, style};

    const KERNEL_NOTICE: &str = "Computers boot a Linux kernel that Caudra downloads once: \
         libkrunfw (GPL-2.0, about 22 MB), from";
    const KERNEL_QUESTION: &str = "Download it now? [y/N] ";
    const NOTHING_TO_SET: &str =
        "nothing to change; pass --cpus, --memory-mib or --disk-gib with the new value";
    const RESTART_REQUIRED: &str = "this change needs a restart. Pass --restart to restart it now, \
        or --next-start to save the change for its next start";
    const CPUS_LABEL: &str = "CPUs";
    const MEMORY_LABEL: &str = "Memory";
    const DISK_LABEL: &str = "Disk";
    const NOW_LABEL: &str = "now";
    const AFTER_RESTART_LABEL: &str = "after a restart";
    const NEXT_START_LABEL: &str = "next start";
    const KERNEL_HINT: &str =
        "computers need their Linux kernel first; run `caudra computer install-kernel`";
    const KERNEL_DECLINED: &str = "the kernel was not downloaded";
    const SHELL_NEEDS_TERMINAL: &str =
        "`caudra computer shell` needs a terminal; use `caudra computer exec` in scripts";
    const TERM_VAR: &str = "TERM";
    const DEFAULT_TERM: &str = "xterm-256color";
    const YES_ANSWERS: [&str; 2] = ["y", "yes"];
    /// What a terminal that reports no size gets.
    const UNKNOWN_SIZE: PtySize = PtySize { rows: 24, cols: 80 };
    const STDIN_CHUNK: usize = 4096;
    const INPUT_QUEUE: usize = 64;
    /// A guest exit code that fits no process exit status.
    const UNREPRESENTABLE_EXIT: u8 = 1;
    /// How a shell reports a command that SIGINT ended: 128 plus the signal's number.
    pub(super) const INTERRUPTED_EXIT: u8 = 130;
    const MISSING_STATE: &str = "missing";
    const LIST_HEADINGS: [&str; 6] = ["NAME", "STATE", "IMAGE", "CPUS", "MEMORY", "SYSTEM"];
    const NO_COMPUTERS: &str = "No computers yet. Create one with `caudra computer create`.";
    pub(super) const NO_DESKTOP: &str = "no desktop";
    pub(super) const DESKTOP_UNKNOWN: &str = "unknown";
    const DESKTOP_STARTING: &str = "starting";
    const DESKTOP_READY: &str = "ready";
    const DESKTOP_FAILED: &str = "failed";
    const ONE_SIDE_IN_A_COMPUTER: &str = "one side of `caudra computer cp` is NAME:PATH in a computer, and the other a path on this machine";
    /// The shortest time between marks of a computer used while this process runs work in it.
    const MIN_IN_USE_EVERY: Duration = Duration::from_secs(5);
    /// A server's idle stop waits at least this many marks before it stops a computer in use.
    const MARKS_PER_IDLE_STOP: u32 = 3;
    const SECONDS_PER_MINUTE: u64 = 60;
    pub(super) const NOT_A_REGULAR_FILE: &str =
        "is not a regular file, so `caudra computer cp` does not copy it";
    pub(super) const TOO_LARGE_TO_COPY: &str = "the most a copy moves";
    /// Wide enough for the longest phase, `downloading`, so the bar never jumps sideways.
    const MEASURED_PROGRESS: &str =
        "  {spinner} {msg:<11} [{bar:24}] {bytes}/{total_bytes} {prefix}";
    const UNMEASURED_PROGRESS: &str = "  {spinner} {msg:<11} {prefix}";

    #[derive(Serialize)]
    pub(super) struct ListRow<'a> {
        id: ComputerId,
        name: &'a str,
        state: &'a str,
        image: &'a str,
        image_id: Option<&'a str>,
        image_digest: Option<&'a str>,
        cpus: u32,
        memory_mib: u32,
        disk_gib: u32,
        home_gib: Option<u32>,
        lifecycle: LifecycleView,
        network: NetworkDevice,
        admin: AdminAccess,
        desktop: bool,
        project: Option<&'a str>,
        created_by: &'a str,
        created_ms: u64,
        used_ms: u64,
    }

    impl<'a> From<&'a Computer> for ListRow<'a> {
        fn from(computer: &'a Computer) -> Self {
            Self {
                id: computer.record.id,
                name: &computer.record.name,
                state: computer.state.map_or(MISSING_STATE, |state| state.as_str()),
                image: &computer.record.image_ref,
                image_id: computer.settings.image_id.as_deref(),
                image_digest: computer.record.image_digest.as_deref(),
                cpus: computer.size().cpus,
                memory_mib: computer.size().memory_mib,
                disk_gib: computer.size().disk_gib,
                home_gib: computer.settings.home_gib,
                lifecycle: LifecycleView::from(&computer.lifecycle),
                network: computer.network_device(),
                admin: computer.settings.admin,
                desktop: computer.settings.capabilities.has_desktop(),
                project: computer.record.project.as_deref(),
                created_by: &computer.record.created_by,
                created_ms: computer.record.created_ms,
                used_ms: computer.record.used_ms,
            }
        }
    }

    pub(super) fn run(action: ComputerAction, cli: &Cli) -> Result<ExitCode> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("start the computer runtime")?;
        let config = match action {
            ComputerAction::InstallKernel { yes } => {
                runtime.block_on(install_kernel(yes))?;
                return Ok(ExitCode::SUCCESS);
            }
            ComputerAction::Update {
                download_node: true,
                json,
                ..
            } => return runtime.block_on(download_node(json)),
            ComputerAction::Image { action } => {
                runtime.block_on(image(action, configuration(cli)?))?;
                return Ok(ExitCode::SUCCESS);
            }
            _ => configuration(cli)?,
        };
        let state = StateDir::resolve().context("resolve state directory")?;
        let computers = runtime.block_on(open(&state, config))?;
        dispatch(&runtime, &computers, action)
    }

    fn dispatch(
        runtime: &Runtime,
        computers: &Computers,
        action: ComputerAction,
    ) -> Result<ExitCode> {
        match action {
            ComputerAction::Launch(action) => {
                return runtime.block_on(launches::Host::Local(computers).run(action));
            }
            ComputerAction::Firewall { action, json } => {
                let request = firewall::request(&action)?;
                let answer = runtime.block_on(computers.firewall_action(request))?;
                return firewall::print(&action, &answer, json);
            }
            ComputerAction::Template { action, json } => {
                runtime.block_on(templates::local(computers, &action, json))?;
            }
            ComputerAction::Move(_)
            | ComputerAction::Copy { .. }
            | ComputerAction::Sessions { .. } => unreachable!(),
            ComputerAction::Update {
                stage_node: Some(archive),
                for_computer: Some(id),
                restart_node,
                sha256,
                json,
                ..
            } => {
                return stage_node(
                    &archive,
                    sha256,
                    json,
                    Some((runtime, computers, id, restart_node)),
                );
            }
            ComputerAction::Update {
                names,
                restart_followers,
                json,
                ..
            } => {
                let update = Update::new(names, restart_followers, json);
                return runtime.block_on(update.local(computers));
            }
            ComputerAction::List { json } => {
                let list = runtime.block_on(computers.list())?;
                print_list(&list, json)?;
            }
            ComputerAction::Create {
                name,
                image,
                cpus,
                memory_mib,
                disk_gib,
                network,
                restrict_admin,
            } => {
                let cwd = env::current_dir().context("resolve working directory")?;
                let request = CreateRequest {
                    name,
                    image,
                    cpus,
                    memory_mib,
                    disk_gib,
                    network: network.map(|network| match network {
                        ComputerNetworkArg::Public => ComputerNetwork::Public,
                        ComputerNetworkArg::None => ComputerNetwork::None,
                    }),
                    project: Some(local_project_id(&cwd)),
                    space: None,
                    firewall: None,
                    created_by: USER_CREATOR.to_owned(),
                    archive: None,
                    admin: AdminAccess::restricted_if(restrict_admin),
                };
                name::validate(&request.name)?;
                eprintln!(
                    "Creating {} from {}…",
                    request.name,
                    computers.catalog().resolve(&request.image).reference
                );
                let created = runtime.block_on(async {
                    let line = ProgressLine::start();
                    tokio::select! {
                        biased;
                        created = create_unless_interrupted(computers, request, interrupted()) => created,
                        () = show_creates(computers, &line) => unreachable!("showing a create's progress never ends"),
                    }
                });
                match created {
                    Err(RegistryError::Cancelled(name)) => {
                        eprintln!(
                            "Cancelled creating {name}. Creating it again resumes the download."
                        );
                        return Ok(ExitCode::from(INTERRUPTED_EXIT));
                    }
                    created => {
                        let created = created?;
                        println!("Created {}.", created.record.name);
                        warn_of_memory(created.memory_warning());
                    }
                }
            }
            ComputerAction::Start { ref name } => {
                let started = runtime.block_on(async {
                    let computer = computers.get(name).await?;
                    templates::warn(&action, computer.lifecycle.kind);
                    computers
                        .start_at(
                            name,
                            Some(&computer.record.id),
                            Some(computer.lifecycle.boot),
                        )
                        .await?;
                    computers.get(name).await
                })?;
                let vm = started.state.map_or(MISSING_STATE, |state| state.as_str());
                let desktop = match &started.desktop {
                    None if !started.settings.capabilities.has_desktop() => NO_DESKTOP.to_owned(),
                    None => desktop_text(DESKTOP_UNKNOWN, None),
                    Some(DesktopState::Starting) => desktop_text(DESKTOP_STARTING, None),
                    Some(DesktopState::Ready) => desktop_text(DESKTOP_READY, None),
                    Some(DesktopState::Failed(reason)) => {
                        desktop_text(DESKTOP_FAILED, Some(reason))
                    }
                };
                println!("{}", started_text(name, vm, &desktop));
            }
            ComputerAction::Stop { ref name } => {
                let computer = runtime.block_on(computers.get(name))?;
                templates::warn(&action, computer.lifecycle.kind);
                runtime.block_on(computers.stop_at(
                    name,
                    Some(&computer.record.id),
                    Some(computer.lifecycle.boot),
                ))?;
                println!("Stopped {name}.");
            }
            ComputerAction::Admin { name, access } => {
                let computer = runtime.block_on(async {
                    let id = computers.get(&name).await?.record.id;
                    computers.set_admin(&name, &id, admin_access(access)).await
                })?;
                println!("{}", admin_text(&name, computer.settings.admin));
            }
            ComputerAction::Set {
                name,
                cpus,
                memory_mib,
                disk_gib,
                restart,
                next_start,
                dry_run,
            } => {
                let resize = Resize {
                    cpus,
                    memory_mib,
                    disk_gib,
                };
                if resize.is_empty() {
                    bail!(NOTHING_TO_SET);
                }
                let plan = runtime.block_on(computers.plan_resize(&name, None, resize.clone()))?;
                if let Some(machine) = computers.machine() {
                    println!("{}", machine_text(&machine));
                }
                for line in plan_lines(&plan.size, &resize, &plan.effects) {
                    println!("{line}");
                }
                if let Some(memory_mib) = resize.memory_mib {
                    warn_of_memory(memory_warning(plan.recommended_memory_mib, memory_mib));
                }
                if let Some(conflict) = plan.conflicts.first() {
                    bail!(conflict.clone());
                }
                if plan.effects.is_empty() {
                    println!("{name} already has {}.", plan.size);
                    return Ok(ExitCode::SUCCESS);
                }
                if plan.running
                    && (restart
                        || plan
                            .effects
                            .iter()
                            .any(|(_, effect)| *effect != ResizeEffect::Now))
                    && runtime.block_on(computers.lifecycle(plan.id))?.kind == ComputerKind::Linked
                {
                    eprintln!("{}", templates::RESET);
                }
                if dry_run {
                    return Ok(ExitCode::SUCCESS);
                }
                let policy =
                    match choice(&name, &plan, restart, next_start, io::stdin().is_terminal())? {
                        Some(policy) => policy,
                        None => match confirm(&restart_question(&name))? {
                            true => ResizePolicy::Restart,
                            false => ResizePolicy::NextStart,
                        },
                    };
                let resized = runtime.block_on(computers.resize(
                    &name,
                    Some(&plan.id),
                    Some(plan.revision),
                    resize,
                    policy,
                ))?;
                println!("{}", resized_text(&name, policy, plan.running, &resized));
            }
            ComputerAction::Rm { ref name, stop } => {
                let computer = runtime.block_on(computers.get(name))?;
                templates::warn(&action, computer.lifecycle.kind);
                match runtime.block_on(computers.remove_at(
                    name,
                    stop,
                    Some(&computer.record.id),
                    Some(computer.lifecycle.boot),
                )) {
                    Err(RegistryError::Running(_)) => bail!(running_hint(name, None)),
                    removed => removed?,
                };
                println!("Removed {name}.");
            }
            ComputerAction::Exec { name, command } => {
                return runtime.block_on(in_use(computers, &name, exec(computers, &name, command)));
            }
            ComputerAction::Shell { name } => {
                return runtime.block_on(in_use(computers, &name, shell(computers, &name)));
            }
            ComputerAction::Cp {
                source,
                destination,
            } => match copy_ends(source, destination)? {
                Copy::Into { from, name, path } => {
                    let contents = read_upload(&from)?;
                    let path = guest_target(path, &from);
                    runtime.block_on(computers.write_file(&name, &path, &contents, None))?;
                }
                Copy::OutOf { name, path, to } => {
                    let read = FileRead {
                        offset: 0,
                        length: MAX_FILE_BYTES + 1,
                        max_size: Some(MAX_FILE_BYTES as u64),
                    };
                    let slice = runtime.block_on(computers.read_file(&name, &path, read, None))?;
                    write_download(&to, &path, Vec::from(slice.bytes))?;
                }
            },
            ComputerAction::InstallKernel { yes } => runtime.block_on(install_kernel(yes))?,
            ComputerAction::Image { action } => {
                runtime.block_on(image(action, computers.config().clone()))?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }

    pub(super) fn warn_of_memory(warning: Option<String>) {
        if let Some(warning) = warning {
            eprintln!("warning: {warning}");
        }
    }

    /// What `caudra computer rm` says of a running computer it left alone.
    pub(super) fn running_hint(name: &str, node: Option<&str>) -> String {
        let computer = computer_command(node);
        format!(
            "computer `{name}` is running. Stop and remove it with `{computer} rm --stop {name}`"
        )
    }

    pub(super) fn computer_command(node: Option<&str>) -> String {
        let mut command = vec!["caudra", "computer"];
        if let Some(node) = node {
            command.extend(["--node", node]);
        }
        shell_words::join(command)
    }

    /// How a desktop in `state` reads after a start, with why it failed.
    pub(super) fn desktop_text(state: &str, reason: Option<&str>) -> String {
        match reason {
            Some(reason) => format!("desktop {state}: {reason}"),
            None => format!("desktop {state}"),
        }
    }

    pub(super) fn started_text(name: &str, vm: &str, desktop: &str) -> String {
        format!("Started {name}: {vm}, {desktop}.")
    }

    pub(super) fn admin_access(access: ComputerAdminArg) -> AdminAccess {
        match access {
            ComputerAdminArg::Allowed => AdminAccess::Allowed,
            ComputerAdminArg::Restricted => AdminAccess::Restricted,
        }
    }

    pub(super) fn admin_text(name: &str, admin: AdminAccess) -> String {
        let access = match admin {
            AdminAccess::Allowed => "allowed",
            AdminAccess::Restricted => "restricted",
        };
        format!("Administrator access in {name}: {access}.")
    }

    fn machine_text(machine: &Machine) -> String {
        format!(
            "This machine has {} CPUs and {} of memory.",
            machine.cpus,
            backend::memory(machine.memory_mib)
        )
    }

    fn field_value(field: SizeField, size: &Size) -> String {
        match field {
            SizeField::Cpus => size.cpus.to_string(),
            SizeField::MemoryMib => backend::memory(size.memory_mib),
            SizeField::DiskGib => format!("{} GiB", size.disk_gib),
        }
    }

    /// One line per field `effects` changes, as "CPUs 4 → 8 · after a restart", the labels the
    /// web UI shows.
    fn plan_lines(
        size: &Size,
        resize: &Resize,
        effects: &[(SizeField, ResizeEffect)],
    ) -> Vec<String> {
        let wanted = resize.applied_to(size);
        effects
            .iter()
            .map(|(field, effect)| {
                let label = match field {
                    SizeField::Cpus => CPUS_LABEL,
                    SizeField::MemoryMib => MEMORY_LABEL,
                    SizeField::DiskGib => DISK_LABEL,
                };
                let when = match effect {
                    ResizeEffect::Now => NOW_LABEL,
                    ResizeEffect::AfterRestart => AFTER_RESTART_LABEL,
                    ResizeEffect::NextStart => NEXT_START_LABEL,
                };
                format!(
                    "{label} {} → {} · {when}",
                    field_value(*field, size),
                    field_value(*field, &wanted)
                )
            })
            .collect()
    }

    /// How a change `plan` describes reaches computer `name`: a stopped one or one that takes all
    /// of it while it runs at once, a running one as `--restart` or `--next-start` says, `None`
    /// to ask on a `terminal`, and refused without one.
    fn choice(
        name: &str,
        plan: &SizePlan,
        restart: bool,
        next_start: bool,
        terminal: bool,
    ) -> Result<Option<ResizePolicy>> {
        let live = plan
            .effects
            .iter()
            .all(|(_, effect)| *effect == ResizeEffect::Now);
        Ok(match (plan.running, restart, next_start) {
            (false, _, _) => Some(ResizePolicy::Now),
            (true, true, _) => Some(ResizePolicy::Restart),
            (true, _, true) => Some(ResizePolicy::NextStart),
            _ if live => Some(ResizePolicy::Now),
            _ if terminal => None,
            _ => bail!("computer `{name}`: {RESTART_REQUIRED}"),
        })
    }

    fn restart_question(name: &str) -> String {
        format!(
            "Restart {name} now? What runs in it stops. Otherwise it waits for the next start. [y/N] "
        )
    }

    fn resized_text(
        name: &str,
        policy: ResizePolicy,
        was_running: bool,
        computer: &Computer,
    ) -> String {
        match (policy, was_running) {
            (ResizePolicy::Restart, true) => format!("Restarted {name} with {}.", computer.size()),
            (ResizePolicy::NextStart, true) => format!(
                "{name} gets {} at its next start.",
                computer.settings.size()
            ),
            _ => format!("{name} now has {}.", computer.size()),
        }
    }

    /// `work` on computer `name`, which it marks used now and then [`MARKS_PER_IDLE_STOP`] times
    /// within each `[computers] idle_stop_minutes`, until `work` ends. A server's idle stop
    /// reads the marks, as this process runs its own registry.
    async fn in_use<T>(computers: &Computers, name: &str, work: impl Future<Output = T>) -> T {
        let mut every = time::interval(in_use_every(computers.config().idle_stop_minutes));
        let marking = async {
            loop {
                every.tick().await;
                if let Err(error) = computers.touch(name).await {
                    tracing::debug!(computer = %name, %error, "could not mark the computer used");
                }
            }
        };
        tokio::select! {
            biased;
            done = work => done,
            () = marking => unreachable!("marking a computer used never ends"),
        }
    }

    fn in_use_every(idle_stop_minutes: u32) -> Duration {
        let idle_stop = Duration::from_secs(u64::from(idle_stop_minutes) * SECONDS_PER_MINUTE);
        (idle_stop / MARKS_PER_IDLE_STOP).max(MIN_IN_USE_EVERY)
    }

    /// A copy into a computer or out of one.
    pub(super) enum Copy {
        Into {
            from: PathBuf,
            name: String,
            path: String,
        },
        OutOf {
            name: String,
            path: String,
            to: PathBuf,
        },
    }

    pub(super) fn copy_ends(source: CopyEnd, destination: CopyEnd) -> Result<Copy> {
        match (source, destination) {
            (CopyEnd::Here(from), CopyEnd::Computer { name, path }) => {
                Ok(Copy::Into { from, name, path })
            }
            (CopyEnd::Computer { name, path }, CopyEnd::Here(to)) => {
                Ok(Copy::OutOf { name, path, to })
            }
            _ => bail!(ONE_SIDE_IN_A_COMPUTER),
        }
    }

    /// The regular file at `from`, read through one handle and refused once it holds more than
    /// [`MAX_FILE_BYTES`], however its size changes while it is read.
    pub(super) fn read_upload(from: &Path) -> Result<Vec<u8>> {
        let reading = || format!("read {}", from.display());
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(O_NONBLOCK)
            .open(from)
            .with_context(reading)?;
        if !file.metadata().with_context(reading)?.is_file() {
            bail!("{} {NOT_A_REGULAR_FILE}", from.display());
        }
        let mut contents = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut contents)
            .with_context(reading)?;
        within_copy(contents, &from.display())
    }

    /// `contents`, refused past [`MAX_FILE_BYTES`] as the file `named`.
    pub(super) fn within_copy(contents: Vec<u8>, named: &dyn Display) -> Result<Vec<u8>> {
        if contents.len() > MAX_FILE_BYTES {
            bail!("{named} is larger than {MAX_FILE_BYTES} bytes, {TOO_LARGE_TO_COPY}");
        }
        Ok(contents)
    }

    /// Where a copy into a computer lands: in directory `path` when it ends in `/`, under the
    /// file's own name.
    pub(super) fn guest_target(path: String, from: &Path) -> String {
        match (path.ends_with('/'), from.file_name()) {
            (true, Some(file)) => format!("{path}{}", file.to_string_lossy()),
            _ => path,
        }
    }

    /// Writes a file copied out of a computer from `path` to `to`, or into directory `to` under
    /// the file's own name.
    pub(super) fn write_download(to: &Path, path: &str, contents: Vec<u8>) -> Result<()> {
        let contents = within_copy(contents, &path)?;
        let target = match Path::new(path).file_name() {
            Some(file) if to.is_dir() => to.join(file),
            _ => to.to_owned(),
        };
        fs::write(&target, contents).with_context(|| format!("write {}", target.display()))
    }

    fn configuration(cli: &Cli) -> Result<ComputersConfig> {
        let host = super::super::cli_plugin_host(cli, Arc::clone(ToolRegistry::global_arc()))?;
        let cwd = env::current_dir().context("resolve working directory")?;
        Ok(super::super::load_config(&host, cli, &cwd)?.agent.computers)
    }

    async fn backend() -> Result<MicrosandboxBackend> {
        loop {
            match MicrosandboxBackend::open() {
                Ok(backend) => return Ok(backend),
                Err(OpenError::KernelMissing(offer)) => {
                    if !io::stdin().is_terminal() {
                        bail!(KERNEL_HINT);
                    }
                    download_kernel(offer, false).await?;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    async fn open(state: &StateDir, config: ComputersConfig) -> Result<Computers> {
        let backend = backend().await?;
        let store = ComputerStore::open(state).context("open the computer records")?;
        let Opened { computers, missing } =
            Computers::open(store, Arc::new(backend), config).await?;
        for computer in computers.list().await? {
            if computer.lifecycle.kind == ComputerKind::Disposable
                && let Err(error) = computers.reconcile_private(&computer, now_millis()).await
            {
                eprintln!(
                    "warning: could not clean up {}: {error}",
                    computer.record.name
                );
            }
        }
        for name in missing {
            eprintln!(
                "warning: computer {name} has no VM anymore; remove it with `caudra computer rm {name}`"
            );
        }
        Ok(computers)
    }

    /// Runs `caudra computer image`, naming catalog images by their references.
    async fn image(action: ComputerImageAction, config: ComputersConfig) -> Result<()> {
        let ComputerImageAction::Load { archive, tags } = action;
        let catalog = Catalog::new(&config.images)?;
        let tags: Vec<String> = tags.iter().map(|tag| catalog.resolve(tag).tag).collect();
        let path = path::absolute(&archive).context("resolve the archive's path")?;
        let held = Archive::open(&path)?;
        let backend = backend().await?;
        eprintln!("Loading {}…", archive.display());
        let loaded = {
            let line = ProgressLine::start();
            let held_path = held.held_path().await?;
            backend
                .load_image(held_path.as_ref(), &tags, &|progress| line.show(&progress))
                .await?
        };
        for reference in loaded {
            println!("Loaded {reference}.");
        }
        Ok(())
    }

    /// Creates the computer `request` asks for, and cancels the create once `interrupted` ends,
    /// as soon as it can be: until its VM is made. A cancelled create forgets the computer but
    /// keeps what it downloaded.
    async fn create_unless_interrupted(
        computers: &Computers,
        request: CreateRequest,
        interrupted: impl Future<Output = ()>,
    ) -> Result<Computer, RegistryError> {
        let name = request.name.clone();
        let cancel = Cell::new(false);
        let creating = computers.create_then(
            request,
            |_| {
                if cancel.get() {
                    computers.cancel_create(&name);
                }
            },
            |_, _| {},
        );
        tokio::pin!(creating);
        tokio::select! {
            biased;
            created = &mut creating => return created,
            () = interrupted => {}
        }
        cancel.set(true);
        computers.cancel_create(&name);
        creating.await
    }

    /// Ends at the first Ctrl-C, and never when this process cannot listen for one.
    async fn interrupted() {
        if tokio::signal::ctrl_c().await.is_err() {
            future::pending::<()>().await;
        }
    }

    /// Shows the progress of the create this process runs, until it is dropped.
    async fn show_creates(computers: &Computers, line: &ProgressLine) {
        let mut creates = computers.creates();
        loop {
            if let Some(progress) = creates.borrow_and_update().values().next() {
                line.show(progress);
            }
            if creates.changed().await.is_err() {
                return future::pending().await;
            }
        }
    }

    /// A create's or a load's progress on stderr, drawn only when stderr is a terminal and
    /// cleared when dropped.
    pub(super) struct ProgressLine(Option<ProgressBar>);

    impl ProgressLine {
        pub(super) fn start() -> Self {
            Self(io::stderr().is_terminal().then(|| {
                let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr())
                    .with_style(style(UNMEASURED_PROGRESS));
                bar.enable_steady_tick(BAR_REFRESH);
                bar
            }))
        }

        pub(super) fn show(&self, progress: &Progress) {
            let Some(bar) = &self.0 else {
                return;
            };
            if bar.length().is_some() != progress.total_bytes.is_some() {
                bar.set_style(style(match progress.total_bytes {
                    Some(_) => MEASURED_PROGRESS,
                    None => UNMEASURED_PROGRESS,
                }));
            }
            match progress.total_bytes {
                Some(total) => bar.set_length(total),
                None => bar.unset_length(),
            }
            bar.set_position(progress.done_bytes);
            bar.set_message(phase_label(progress.phase));
            bar.set_prefix(pace(progress));
        }
    }

    impl Drop for ProgressLine {
        fn drop(&mut self) {
            if let Some(bar) = &self.0 {
                bar.finish_and_clear();
            }
        }
    }

    fn phase_label(phase: Phase) -> &'static str {
        match phase {
            Phase::Preparing => "preparing",
            Phase::Downloading => "downloading",
            Phase::Reading => "reading",
            Phase::Unpacking => "unpacking",
            Phase::Starting => "starting",
        }
    }

    /// The bytes moved when there is no total to draw them against, the rate, and the time left.
    fn pace(progress: &Progress) -> String {
        let moved = (progress.total_bytes.is_none() && progress.done_bytes > 0)
            .then(|| HumanBytes(progress.done_bytes).to_string());
        let rate = progress
            .bytes_per_second
            .map(|rate| format!("{}/s", HumanBytes(rate)));
        let left = progress
            .seconds_left
            .map(|seconds| format!("{} left", HumanDuration(Duration::from_secs(seconds))));
        [moved, rate, left]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ")
    }

    async fn install_kernel(yes: bool) -> Result<()> {
        match kernel::status(&home::resolve()?)? {
            KernelStatus::Installed(path) => {
                println!("The kernel is already installed at {}.", path.display());
                Ok(())
            }
            KernelStatus::Missing(offer) => download_kernel(offer, yes).await,
        }
    }

    async fn download_kernel(offer: KernelOffer, yes: bool) -> Result<()> {
        eprintln!("{KERNEL_NOTICE}\n{}", offer.url());
        if !yes && !confirm(KERNEL_QUESTION)? {
            bail!(KERNEL_DECLINED);
        }
        let path = {
            let line = ProgressLine::start();
            offer.accept(&|progress| line.show(&progress)).await?
        };
        eprintln!("Installed the kernel at {}.", path.display());
        Ok(())
    }

    pub(super) fn confirm(question: &str) -> Result<bool> {
        eprint!("{question}");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().lock().read_line(&mut answer)?;
        Ok(YES_ANSWERS.contains(&answer.trim().to_ascii_lowercase().as_str()))
    }

    fn print_list(computers: &[Computer], json: bool) -> Result<()> {
        if json {
            let mut out = io::stdout().lock();
            for computer in computers {
                writeln!(out, "{}", serde_json::to_string(&ListRow::from(computer))?)?;
            }
            return Ok(());
        }
        let rows: Vec<_> = computers
            .iter()
            .map(|computer| {
                let row = ListRow::from(computer);
                list_row(
                    row.name,
                    row.state,
                    row.image_id.unwrap_or(row.image),
                    row.cpus,
                    row.memory_mib,
                    launches::system(row.id, &row.lifecycle),
                )
            })
            .collect();
        print_table(&rows)
    }

    pub(super) fn list_row(
        name: &str,
        state: &str,
        image: &str,
        cpus: u32,
        memory_mib: u32,
        system: String,
    ) -> [String; 6] {
        [
            name.to_owned(),
            state.to_owned(),
            image.to_owned(),
            cpus.to_string(),
            format!("{memory_mib} MiB"),
            system,
        ]
    }

    pub(super) fn print_table(rows: &[[String; 6]]) -> Result<()> {
        let mut out = io::stdout().lock();
        if rows.is_empty() {
            writeln!(out, "{NO_COMPUTERS}")?;
            return Ok(());
        }
        let widths: Vec<usize> = (0..LIST_HEADINGS.len())
            .map(|column| {
                rows.iter()
                    .map(|row| row[column].chars().count())
                    .chain([LIST_HEADINGS[column].len()])
                    .max()
                    .unwrap_or_default()
            })
            .collect();
        let headings = LIST_HEADINGS.map(str::to_owned);
        for row in iter::once(&headings).chain(rows) {
            let line: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:width$}"))
                .collect();
            writeln!(out, "{}", line.join("  ").trim_end())?;
        }
        Ok(())
    }

    async fn exec(computers: &Computers, name: &str, command: Vec<String>) -> Result<ExitCode> {
        let spec = ExecSpec {
            command: GuestCommand::Argv(command),
            process: ProcessSpec::default(),
            timeout: None,
        };
        let mut run = computers.exec(name, spec, None).await?;
        let mut code = 0;
        while let Some(event) = run.next().await? {
            match event {
                ExecEvent::Stdout(chunk) => write_all(&mut io::stdout(), &chunk)?,
                ExecEvent::Stderr(chunk) => write_all(&mut io::stderr(), &chunk)?,
                ExecEvent::Exited(exit) => code = exit,
            }
        }
        Ok(exit_code(code))
    }

    async fn shell(computers: &Computers, name: &str) -> Result<ExitCode> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            bail!(SHELL_NEEDS_TERMINAL);
        }
        let term = env::var(TERM_VAR).unwrap_or_else(|_| DEFAULT_TERM.to_owned());
        let spec = PtySpec {
            command: GuestCommand::Shell(LOGIN_SHELL.to_owned()),
            process: ProcessSpec {
                env: vec![(TERM_VAR.to_owned(), term)],
                ..ProcessSpec::default()
            },
            size: terminal_size()?,
        };
        let job = computers.start_pty(name, spec, None).await?;
        let attachment: Arc<dyn PtyAttachment> = Arc::from(job.attachment);
        let _raw = RawMode::enter()?;
        let (input, mut typed) = mpsc::channel(INPUT_QUEUE);
        thread::Builder::new()
            .name("caudra-computer-stdin".to_owned())
            .spawn(move || forward_stdin(&input))?;
        let writer = Arc::clone(&attachment);
        let typing = tokio::spawn(async move {
            while let Some(keys) = typed.recv().await {
                if writer.write(&keys).await.is_err() {
                    return;
                }
            }
        });
        let resizer = Arc::clone(&attachment);
        let mut window_changes = signal(SignalKind::window_change())?;
        let resizing = tokio::spawn(async move {
            while window_changes.recv().await.is_some() {
                if let Ok(size) = terminal_size() {
                    let _ = resizer.resize(&size).await;
                }
            }
        });
        let ended = relay_output(attachment.as_ref()).await;
        typing.abort();
        resizing.abort();
        Ok(exit_code(ended?.unwrap_or_default()))
    }

    async fn relay_output(attachment: &dyn PtyAttachment) -> Result<Option<i32>> {
        let mut stdout = io::stdout();
        while let Some(event) = attachment.recv().await? {
            match event {
                PtyEvent::Output(chunk) => write_all(&mut stdout, &chunk)?,
                PtyEvent::Exited(code) => return Ok(code),
            }
        }
        Ok(None)
    }

    /// Hands each read of the terminal to the shell as typed. The thread ends with the process.
    fn forward_stdin(input: &mpsc::Sender<Vec<u8>>) {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0; STDIN_CHUNK];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => return,
                Ok(read) => {
                    if input.blocking_send(buffer[..read].to_vec()).is_err() {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    pub(super) fn write_all(out: &mut impl Write, chunk: &[u8]) -> io::Result<()> {
        out.write_all(chunk)?;
        out.flush()
    }

    fn terminal_size() -> Result<PtySize> {
        let size = termios::tcgetwinsize(io::stdout()).context("read the terminal size")?;
        if size.ws_row == 0 || size.ws_col == 0 {
            return Ok(UNKNOWN_SIZE);
        }
        Ok(PtySize {
            rows: size.ws_row,
            cols: size.ws_col,
        })
    }

    pub(super) fn exit_code(code: i32) -> ExitCode {
        ExitCode::from(u8::try_from(code).unwrap_or(UNREPRESENTABLE_EXIT))
    }

    /// Passes every key to the guest, and puts the terminal's mode back when dropped.
    struct RawMode {
        original: Termios,
    }

    impl RawMode {
        fn enter() -> Result<Self> {
            let stdin = io::stdin();
            let original = termios::tcgetattr(&stdin).context("read the terminal mode")?;
            let mut raw = original.clone();
            raw.make_raw();
            termios::tcsetattr(&stdin, OptionalActions::Now, &raw)
                .context("switch the terminal to raw mode")?;
            Ok(Self { original })
        }
    }

    impl Drop for RawMode {
        fn drop(&mut self) {
            if let Err(error) =
                termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.original)
            {
                tracing::warn!(%error, "the terminal mode was not put back");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::ffi::OsString;
        use std::fs::{self, File};
        use std::path::{Path, PathBuf};
        use std::process::{Command, ExitCode};
        use std::sync::Arc;
        use std::time::Duration;

        use caudra_agent::tools::native::computer::wire::MAX_FILE_BYTES;
        use caudra_computer::backend::{
            Command as GuestCommand, ComputerBackend, ImageInfo, Resize, ResizeEffect, Size,
            SizeField,
        };
        use caudra_computer::catalog::USER_LABEL;
        use caudra_computer::fake::{CannedExec, FakeBackend};
        use caudra_computer::progress::{Phase, Progress};
        use caudra_computer::registry::{
            AdminAccess, Computers, CreateRequest, RegistryError, ResizePolicy, SizePlan,
            USER_CREATOR,
        };
        use caudra_config::ComputersConfig;
        use caudra_storage::StateDir;
        use caudra_storage::computers::{ComputerKind, ComputerStore};
        use caudra_storage::id::ComputerId;
        use color_eyre::Result;
        use tempfile::TempDir;
        use test_case::test_case;
        use tokio::runtime::{Builder, Runtime};

        use super::{
            MIN_IN_USE_EVERY, NOT_A_REGULAR_FILE, TOO_LARGE_TO_COPY, choice,
            create_unless_interrupted, dispatch, in_use_every, pace, plan_lines, read_upload,
            write_download,
        };
        use crate::cli::{Cli, Command as CliCommand};

        const DEV_ZERO: &str = "/dev/zero";
        const MKFIFO: &str = "mkfifo";
        const FIFO: &str = "fifo";
        const FILE: &str = "notes.txt";
        const GUEST_PATH: &str = "/home/ubuntu/notes.txt";
        const MIB: u64 = 1 << 20;
        const NAME: &str = "interrupted";
        const IMAGE: &str = "ubuntu:24.04";
        const SIZE: Size = Size {
            cpus: 4,
            memory_mib: 8192,
            disk_gib: 64,
        };
        const NEEDS_A_FLAG: &str = "Pass --restart to restart it now";
        const BASE: &str = "dev-ubuntu";
        const DIGEST: &str =
            "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        const CHILD: &str = "linked";
        const NOT_COMPUTER: &str = "expected a local computer command";
        const SAVED: &str = "saved";
        const PROGRAM: &str = "test-job";
        const JOB_STATUS: u8 = 42;

        fn with_base(
            state: &TempDir,
            runtime: &Runtime,
            fake: &Arc<FakeBackend>,
        ) -> (Computers, String) {
            let store = ComputerStore::open(&StateDir::from_path(state.path().into())).unwrap();
            let computers = runtime
                .block_on(Computers::open(
                    store,
                    fake.clone(),
                    ComputersConfig::default(),
                ))
                .unwrap()
                .computers;
            let image = computers
                .catalog()
                .images()
                .iter()
                .find(|image| image.id == BASE)
                .unwrap();
            let digest = image.digest.as_deref().unwrap_or(DIGEST).to_owned();
            fake.add_image(
                &image.pull_reference(),
                ImageInfo {
                    digest: Some(digest.to_owned()),
                    labels: [(USER_LABEL.to_owned(), "ubuntu".to_owned())].into(),
                    ..ImageInfo::default()
                },
            );
            (computers, digest)
        }

        fn local(runtime: &Runtime, computers: &Computers, args: &[&str]) -> Result<ExitCode> {
            let args = ["caudra", "computer"]
                .into_iter()
                .chain(args.iter().copied())
                .map(OsString::from);
            let Some(CliCommand::Computer { node: None, action }) =
                Cli::parse_validated(args).unwrap().command
            else {
                panic!("{NOT_COMPUTER}");
            };
            dispatch(runtime, computers, action)
        }

        #[test]
        fn a_local_run_returns_the_guest_status_and_discards_the_computer() {
            let state = TempDir::new().unwrap();
            let fake = Arc::new(FakeBackend::new());
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            let (computers, digest) = with_base(&state, &runtime, &fake);
            fake.on_exec(
                GuestCommand::Argv(vec![PROGRAM.to_owned()]),
                CannedExec {
                    code: i32::from(JOB_STATUS),
                    ..CannedExec::default()
                },
            );
            let exit = local(
                &runtime,
                &computers,
                &["run", "--image", BASE, "--digest", &digest, "--", PROGRAM],
            )
            .unwrap();
            assert_eq!(exit, ExitCode::from(JOB_STATUS));
            assert!(runtime.block_on(computers.list()).unwrap().is_empty());
        }

        #[test_case(true; "keep")]
        #[test_case(false; "discard")]
        fn a_local_disposable_can_export_before_it_ends(keep: bool) {
            let state = TempDir::new().unwrap();
            let fake = Arc::new(FakeBackend::new());
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            let (computers, digest) = with_base(&state, &runtime, &fake);
            let run = |args: &[&str]| local(&runtime, &computers, args).map(|_| ());
            run(&["disposable", "--image", BASE, "--digest", &digest]).unwrap();
            let name = runtime
                .block_on(computers.list())
                .unwrap()
                .pop()
                .unwrap()
                .record
                .name;
            runtime
                .block_on(computers.write_file(&name, GUEST_PATH, FILE.as_bytes(), None))
                .unwrap();
            let destination = state.path().join(FILE);
            let path = destination.to_str().unwrap();
            run(&["export", &name, GUEST_PATH, path]).unwrap();
            assert_eq!(fs::read_to_string(path).unwrap(), FILE);
            if keep {
                run(&["keep", &name, SAVED, "--confirm"]).unwrap();
                assert!(run(&["discard", SAVED, "--confirm"]).is_err());
                assert_eq!(
                    runtime
                        .block_on(computers.get(SAVED))
                        .unwrap()
                        .lifecycle
                        .kind,
                    ComputerKind::Independent
                );
            } else {
                run(&["discard", &name, "--confirm"]).unwrap();
            }
            assert!(runtime.block_on(computers.get(&name)).is_err());
        }

        #[test]
        fn a_local_template_needs_a_preview_before_a_child_can_pin_it() {
            let state = TempDir::new().unwrap();
            let fake = Arc::new(FakeBackend::new());
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            let (computers, digest) = with_base(&state, &runtime, &fake);
            let run = |args: &[&str]| local(&runtime, &computers, args).map(|_| ());
            run(&[
                "template", "draft", NAME, "--image", BASE, "--digest", &digest,
            ])
            .unwrap();
            let id = runtime.block_on(computers.get(NAME)).unwrap().record.id;
            let template = id.to_string();
            let revision = || {
                runtime
                    .block_on(computers.template(id))
                    .unwrap()
                    .revision
                    .to_string()
            };
            run(&["stop", NAME]).unwrap();
            run(&["template", "seal", &template, "--revision", &revision()]).unwrap();
            let system = runtime.block_on(computers.systems(id)).unwrap()[0].id;
            let system_id = system.to_string();
            let publish = || {
                run(&[
                    "template",
                    "publish",
                    &template,
                    "--system",
                    &system_id,
                    "--revision",
                    &revision(),
                    "--notes",
                    "first",
                    "--confirm",
                ])
            };
            assert!(publish().is_err());
            run(&[
                "template",
                "preview",
                &template,
                "--system",
                &system_id,
                "--revision",
                &revision(),
            ])
            .unwrap();
            let preview = runtime
                .block_on(computers.list())
                .unwrap()
                .into_iter()
                .find(|computer| computer.lifecycle.kind == ComputerKind::Disposable)
                .unwrap();
            run(&["rm", "--stop", &preview.record.name]).unwrap();
            publish().unwrap();
            run(&[
                "template",
                "link",
                CHILD,
                "--template",
                &template,
                "--version",
                "1",
                "--pin",
                "--home-gib",
                "5",
            ])
            .unwrap();
            let child = runtime.block_on(computers.get(CHILD)).unwrap();
            assert_eq!(child.lifecycle.system, Some(system));
            assert_eq!(child.lifecycle.pinned, Some(1));
            assert_eq!(child.settings.home_gib, Some(5));
        }

        fn plan(running: bool, effects: &[ResizeEffect]) -> SizePlan {
            SizePlan {
                id: ComputerId::generate(),
                size: SIZE,
                revision: 0,
                running,
                effects: effects
                    .iter()
                    .map(|effect| (SizeField::Cpus, *effect))
                    .collect(),
                conflicts: Vec::new(),
                recommended_memory_mib: None,
            }
        }

        #[test]
        fn a_plan_prints_one_line_per_change_with_when_it_takes_effect() {
            let resize = Resize {
                cpus: Some(8),
                memory_mib: Some(1536),
                disk_gib: Some(128),
            };
            let effects = [
                (SizeField::Cpus, ResizeEffect::AfterRestart),
                (SizeField::MemoryMib, ResizeEffect::Now),
                (SizeField::DiskGib, ResizeEffect::NextStart),
            ];

            assert_eq!(
                plan_lines(&SIZE, &resize, &effects),
                [
                    "CPUs 4 → 8 · after a restart",
                    "Memory 8 GiB → 1536 MiB · now",
                    "Disk 64 GiB → 128 GiB · next start",
                ]
            );
        }

        #[test_case(false, &[ResizeEffect::NextStart], false, false, false, Some(ResizePolicy::Now) ; "a_stopped_computer_saves")]
        #[test_case(true, &[ResizeEffect::Now], false, false, false, Some(ResizePolicy::Now) ; "a_live_change_applies_now")]
        #[test_case(true, &[ResizeEffect::AfterRestart], true, false, false, Some(ResizePolicy::Restart) ; "restart_restarts")]
        #[test_case(true, &[ResizeEffect::AfterRestart], false, true, false, Some(ResizePolicy::NextStart) ; "next_start_waits")]
        #[test_case(true, &[ResizeEffect::AfterRestart], false, false, true, None ; "a_terminal_asks")]
        fn a_change_reaches_a_computer_as_asked(
            running: bool,
            effects: &[ResizeEffect],
            restart: bool,
            next_start: bool,
            terminal: bool,
            expected: Option<ResizePolicy>,
        ) {
            let chosen = choice(NAME, &plan(running, effects), restart, next_start, terminal);

            assert_eq!(chosen.unwrap(), expected);
        }

        #[test]
        fn a_change_that_needs_a_restart_is_refused_without_a_terminal_or_a_flag() {
            let refused = choice(
                NAME,
                &plan(true, &[ResizeEffect::AfterRestart]),
                false,
                false,
                false,
            )
            .unwrap_err()
            .to_string();

            assert!(refused.contains(NEEDS_A_FLAG), "{refused}");
        }

        /// What a copy finds instead of a regular file.
        enum Found {
            Fifo,
            Directory,
            Device(&'static str),
        }

        fn made(found: Found, dir: &Path) -> PathBuf {
            match found {
                Found::Fifo => {
                    let fifo = dir.join(FIFO);
                    assert!(Command::new(MKFIFO).arg(&fifo).status().unwrap().success());
                    fifo
                }
                Found::Directory => dir.to_owned(),
                Found::Device(path) => PathBuf::from(path),
            }
        }

        #[test_case(Found::Fifo ; "a_fifo")]
        #[test_case(Found::Device(DEV_ZERO) ; "an_endless_device")]
        #[test_case(Found::Directory ; "a_directory")]
        fn a_copy_refuses_what_is_not_a_regular_file(found: Found) {
            let dir = TempDir::new().unwrap();
            let from = made(found, dir.path());

            let refused = read_upload(&from).unwrap_err().to_string();

            assert!(refused.ends_with(NOT_A_REGULAR_FILE), "{refused}");
        }

        #[test_case(MAX_FILE_BYTES, true ; "at_the_bound")]
        #[test_case(MAX_FILE_BYTES + 1, false ; "past_the_bound")]
        fn a_copy_moves_a_file_only_up_to_the_bound(size: usize, copied: bool) {
            let dir = TempDir::new().unwrap();
            let from = dir.path().join(FILE);
            File::create(&from).unwrap().set_len(size as u64).unwrap();

            let read = read_upload(&from);
            let written = write_download(dir.path(), GUEST_PATH, vec![0; size]);

            assert_eq!(read.is_ok(), copied);
            assert_eq!(written.is_ok(), copied);
            for refusal in [read.err(), written.err()].into_iter().flatten() {
                assert!(refusal.to_string().contains(TOO_LARGE_TO_COPY), "{refusal}");
            }
            if copied {
                assert_eq!(
                    fs::metadata(dir.path().join(FILE)).unwrap().len(),
                    size as u64
                );
            }
        }

        #[test_case(0, MIN_IN_USE_EVERY ; "idle_stop_off")]
        #[test_case(1, Duration::from_secs(20) ; "one_minute")]
        #[test_case(60, Duration::from_secs(20 * 60) ; "an_hour")]
        fn work_marks_a_computer_used_three_times_per_idle_stop(minutes: u32, every: Duration) {
            assert_eq!(in_use_every(minutes), every);
        }

        #[test_case(Some(8 * MIB), None, None, "" ; "before_a_rate")]
        #[test_case(Some(8 * MIB), Some(MIB), Some(7), "1.00 MiB/s, 7 seconds left" ; "with_a_total")]
        #[test_case(None, Some(MIB), None, "1.00 MiB, 1.00 MiB/s" ; "without_a_total")]
        fn a_progress_line_tells_the_pace(
            total_bytes: Option<u64>,
            bytes_per_second: Option<u64>,
            seconds_left: Option<u64>,
            expected: &str,
        ) {
            let progress = Progress {
                done_bytes: MIB,
                total_bytes,
                bytes_per_second,
                seconds_left,
                ..Progress::of(Phase::Downloading)
            };

            assert_eq!(pace(&progress), expected);
        }

        /// When a person presses Ctrl-C during a create.
        enum Interrupt {
            AtOnce,
            WhileItDownloads,
        }

        #[test_case(Interrupt::AtOnce ; "at_once")]
        #[test_case(Interrupt::WhileItDownloads ; "while_it_downloads")]
        fn an_interrupted_create_is_cancelled_and_forgotten(interrupt: Interrupt) {
            let state = TempDir::new().unwrap();
            let fake = Arc::new(FakeBackend::new());
            let _held = fake.hold_next_create(Progress::of(Phase::Downloading));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let store = ComputerStore::open(&StateDir::from_path(state.path().into())).unwrap();
                let backend: Arc<dyn ComputerBackend> = fake.clone();
                let computers = Computers::open(store, backend, ComputersConfig::default())
                    .await
                    .unwrap()
                    .computers;
                let mut creates = computers.creates();
                let interrupted = async {
                    if let Interrupt::WhileItDownloads = interrupt {
                        creates
                            .wait_for(|creating| {
                                creating
                                    .values()
                                    .any(|progress| progress.phase == Phase::Downloading)
                            })
                            .await
                            .unwrap();
                    }
                };
                let request = CreateRequest {
                    name: NAME.to_owned(),
                    image: IMAGE.to_owned(),
                    cpus: None,
                    memory_mib: None,
                    disk_gib: None,
                    network: None,
                    firewall: None,
                    project: None,
                    space: None,
                    created_by: USER_CREATOR.to_owned(),
                    archive: None,
                    admin: AdminAccess::Allowed,
                };

                let created = create_unless_interrupted(&computers, request, interrupted).await;

                assert!(matches!(created, Err(RegistryError::Cancelled(name)) if name == NAME));
                assert!(computers.list().await.unwrap().is_empty());
                assert!(fake.list().await.unwrap().is_empty());
                assert!(fake.creates().is_empty());
                assert!(!computers.cancel_create(NAME));
            });
        }
    }
}
