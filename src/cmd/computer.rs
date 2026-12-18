//! `caudra computer`: computers from the command line, for people and for debugging.

use std::process::ExitCode;

use color_eyre::Result;
#[cfg(not(target_os = "linux"))]
use color_eyre::eyre::bail;

use crate::cli::{Cli, ComputerAction};

#[cfg(target_os = "linux")]
mod linked;

#[cfg(not(target_os = "linux"))]
const LINUX_ONLY: &str = "computers need Linux for now";

#[cfg(not(target_os = "linux"))]
pub(super) fn run(_action: ComputerAction, _node: Option<String>, _cli: &Cli) -> Result<ExitCode> {
    bail!(LINUX_ONLY)
}

/// Acts on the computers of linked machine `node`, or of this machine without one.
#[cfg(target_os = "linux")]
pub(super) fn run(action: ComputerAction, node: Option<String>, cli: &Cli) -> Result<ExitCode> {
    match node {
        Some(node) => linked::run(action, node),
        None => linux::run(action, cli),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::env;
    use std::fs;
    use std::future::Future;
    use std::io::{self, BufRead, IsTerminal, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use caudra_agent::tools::ToolRegistry;
    use caudra_agent::tools::native::computer::wire::MAX_FILE_BYTES;
    use caudra_computer::backend::{
        Command as GuestCommand, ExecEvent, ExecSpec, FileRead, LOGIN_SHELL, ProcessSpec,
        PtyAttachment, PtyEvent, PtySize, PtySpec,
    };
    use caudra_computer::microsandbox::{MicrosandboxBackend, OpenError};
    use caudra_computer::name;
    use caudra_computer::registry::{
        Computer, Computers, CreateRequest, DesktopState, Opened, RegistryError, USER_CREATOR,
    };
    use caudra_computer::runtime::home;
    use caudra_computer::runtime::kernel::{self, KernelOffer, KernelStatus};
    use caudra_config::ComputersConfig;
    use caudra_config::computers::ComputerNetwork;
    use caudra_storage::StateDir;
    use caudra_storage::computers::ComputerStore;
    use caudra_storage::projects::local_project_id;
    use color_eyre::Result;
    use color_eyre::eyre::{Context, bail};
    use rustix::termios::{self, OptionalActions, Termios};
    use serde::Serialize;
    use tokio::runtime::Runtime;
    use tokio::signal::unix::{SignalKind, signal};
    use tokio::sync::mpsc;
    use tokio::time;

    use crate::cli::{Cli, ComputerAction, ComputerNetworkArg, CopyEnd};

    const KERNEL_NOTICE: &str = "Computers boot a Linux kernel that Caudra downloads once: \
         libkrunfw (GPL-2.0, about 22 MB), from";
    const KERNEL_QUESTION: &str = "Download it now? [y/N] ";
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
    const MISSING_STATE: &str = "missing";
    const LIST_HEADINGS: [&str; 5] = ["NAME", "STATE", "IMAGE", "CPUS", "MEMORY"];
    const NO_COMPUTERS: &str = "No computers yet. Create one with `caudra computer create`.";
    pub(super) const NO_DESKTOP: &str = "no desktop";
    pub(super) const DESKTOP_UNKNOWN: &str = "unknown";
    const DESKTOP_STARTING: &str = "starting";
    const DESKTOP_READY: &str = "ready";
    const DESKTOP_FAILED: &str = "failed";
    const ONE_SIDE_IN_A_COMPUTER: &str = "one side of `caudra computer cp` is NAME:PATH in a computer, and the other a path on this machine";
    /// How often a command or shell this process runs in a computer marks it used, which keeps a
    /// server's idle stop off it.
    const IN_USE_EVERY: Duration = Duration::from_secs(60);

    #[derive(Serialize)]
    struct ListRow<'a> {
        name: &'a str,
        state: &'a str,
        image: &'a str,
        image_id: Option<&'a str>,
        cpus: u32,
        memory_mib: u32,
        disk_gib: u32,
        network: ComputerNetwork,
        desktop: bool,
        project: Option<&'a str>,
        created_by: &'a str,
        created_ms: u64,
        used_ms: u64,
    }

    impl<'a> From<&'a Computer> for ListRow<'a> {
        fn from(computer: &'a Computer) -> Self {
            Self {
                name: &computer.record.name,
                state: computer.state.map_or(MISSING_STATE, |state| state.as_str()),
                image: &computer.record.image_ref,
                image_id: computer.settings.image_id.as_deref(),
                cpus: computer.settings.cpus,
                memory_mib: computer.settings.memory_mib,
                disk_gib: computer.settings.disk_gib,
                network: computer.settings.network,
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
        if let ComputerAction::InstallKernel { yes } = action {
            runtime.block_on(install_kernel(yes))?;
            return Ok(ExitCode::SUCCESS);
        }
        let config = configuration(cli)?;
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
                    created_by: USER_CREATOR.to_owned(),
                };
                name::validate(&request.name)?;
                eprintln!(
                    "Creating {} from {}…",
                    request.name,
                    computers.catalog().resolve(&request.image).reference
                );
                let created = runtime.block_on(computers.create(request))?;
                println!("Created {}.", created.record.name);
            }
            ComputerAction::Start { name } => {
                let started = runtime.block_on(async {
                    computers.start(&name, None).await?;
                    computers.get(&name).await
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
                println!("{}", started_text(&name, vm, &desktop));
            }
            ComputerAction::Stop { name } => {
                runtime.block_on(computers.stop(&name, None))?;
                println!("Stopped {name}.");
            }
            ComputerAction::Rm { name, stop } => {
                match runtime.block_on(computers.remove(&name, stop, None)) {
                    Err(RegistryError::Running(_)) => bail!(running_hint(&name)),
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
                    write_download(&to, &path, &slice.bytes)?;
                }
            },
            ComputerAction::InstallKernel { yes } => runtime.block_on(install_kernel(yes))?,
        }
        Ok(ExitCode::SUCCESS)
    }

    /// What `caudra computer rm` says of a running computer it left alone.
    pub(super) fn running_hint(name: &str) -> String {
        format!(
            "computer `{name}` is running. Stop and remove it with `caudra computer rm --stop {name}`"
        )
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

    /// `work` on computer `name`, which it marks used each [`IN_USE_EVERY`] until `work` ends.
    async fn in_use<T>(computers: &Computers, name: &str, work: impl Future<Output = T>) -> T {
        let marking = async {
            loop {
                time::sleep(IN_USE_EVERY).await;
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

    /// The file at `from`, refused past [`MAX_FILE_BYTES`] before it is read.
    pub(super) fn read_upload(from: &Path) -> Result<Vec<u8>> {
        let size = fs::metadata(from)
            .with_context(|| format!("read {}", from.display()))?
            .len();
        if size > MAX_FILE_BYTES as u64 {
            bail!(
                "{} is {size} bytes, more than the {MAX_FILE_BYTES} a copy moves",
                from.display()
            );
        }
        fs::read(from).with_context(|| format!("read {}", from.display()))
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
    pub(super) fn write_download(to: &Path, path: &str, contents: &[u8]) -> Result<()> {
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

    async fn open(state: &StateDir, config: ComputersConfig) -> Result<Computers> {
        let backend = loop {
            match MicrosandboxBackend::open() {
                Ok(backend) => break backend,
                Err(OpenError::KernelMissing(offer)) => {
                    if !io::stdin().is_terminal() {
                        bail!(KERNEL_HINT);
                    }
                    download_kernel(offer, false).await?;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let store = ComputerStore::open(state).context("open the computer records")?;
        let Opened { computers, missing } =
            Computers::open(store, Arc::new(backend), config).await?;
        for name in missing {
            eprintln!(
                "warning: computer {name} has no VM anymore; remove it with `caudra computer rm {name}`"
            );
        }
        Ok(computers)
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
        if !yes && !confirm()? {
            bail!(KERNEL_DECLINED);
        }
        let path = offer.accept().await?;
        eprintln!("Installed the kernel at {}.", path.display());
        Ok(())
    }

    fn confirm() -> Result<bool> {
        eprint!("{KERNEL_QUESTION}");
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
        let rows: Vec<[String; 5]> = computers
            .iter()
            .map(|computer| {
                let row = ListRow::from(computer);
                list_row(
                    row.name,
                    row.state,
                    row.image_id.unwrap_or(row.image),
                    row.cpus,
                    row.memory_mib,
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
    ) -> [String; 5] {
        [
            name.to_owned(),
            state.to_owned(),
            image.to_owned(),
            cpus.to_string(),
            format!("{memory_mib} MiB"),
        ]
    }

    pub(super) fn print_table(rows: &[[String; 5]]) -> Result<()> {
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
        for row in std::iter::once(&headings).chain(rows) {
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
}
