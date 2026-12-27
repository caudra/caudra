use std::io::{self, ErrorKind, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::ComputerReach;
use caudra_agent::tools::native::computer::wire::{AgentReply, AgentRequest, MAX_FILE_BYTES};
use caudra_computer::backend::{Command, ComputerState, ExecEvent, FileRead};
use caudra_computer::firewall::Mode;
use caudra_computer::name;
use caudra_computer::registry::{
    AdminAccess, CloneRequest, Computer, Computers, DisposableRequest, DisposableSource,
    LifecycleView, RegistryError, USER_CREATOR,
};
use caudra_storage::computers::ComputerKind;
use caudra_storage::id::ComputerId;
use caudra_storage::spaces::GENERAL;
use color_eyre::eyre::{Context, bail, eyre};
use color_eyre::{Report, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::time::{MissedTickBehavior, interval};

use super::local::{INTERRUPTED_EXIT, exit_code, within_copy, write_all};
use super::{firewall, linked, templates};
use crate::cli::{DisposableArgs, LaunchCommand};

const PROTOCOL: u32 = 1;
const POLL: Duration = Duration::from_millis(250);
const UNREADABLE: &str = "the linked machine returned an invalid launch reply";
const BAD_SOURCE: &str = "choose --image with --digest or --template with --version";
const CONFIRM_NETWORK: &str = "Review the rules with `computer firewall review --policy …`, then pass --confirm-network to allow these destinations, including uploads.";
const NOT_DISPOSABLE: &str = "this command only applies to a disposable";
const ABSOLUTE: &str = "choose an absolute file path in the computer";
const TRUNCATED: &str = "The linked machine discarded some output before it could be read.";
const PRIVATE: &str = "The offline copy includes private files, credentials and installed software. It does not inherit running processes, desktop connections, published ports or agent permissions.";
const ABANDON: &str =
    "Abandoning the copy resets a linked system or deletes the source disposable.";
const USE_KEEP: &str = "use `computer keep` to copy a disposable and discard the original";
const EMPTY_COMMAND: &str = "choose a foreground program and its arguments";
const EXISTS: &str = "already exists. Use --overwrite to replace it";
const STOP_FIRST: &str = "pass --stop to stop the source and copy its current disks";
const FAILED_COPY: &str = "check `computer list` for a pending copy to retry or discard";

pub(super) enum Host<'a> {
    Local(&'a Computers),
    Linked(Remote<'a>),
}

pub(super) struct Remote<'a> {
    pub node: &'a str,
    pub reach: &'a dyn ComputerReach,
}

#[derive(Deserialize)]
struct Target {
    id: ComputerId,
    name: String,
    state: Option<ComputerState>,
    lifecycle: LifecycleView,
    disk_gib: u32,
    home_gib: Option<u32>,
}

impl From<&Computer> for Target {
    fn from(computer: &Computer) -> Self {
        Self {
            id: computer.record.id,
            name: computer.record.name.clone(),
            state: computer.state,
            lifecycle: LifecycleView::from(&computer.lifecycle),
            disk_gib: computer.size().disk_gib,
            home_gib: computer.settings.home_gib,
        }
    }
}

pub(super) fn system(id: ComputerId, lifecycle: &LifecycleView) -> String {
    let mut system = templates::system(id, lifecycle);
    if let Some(copy) = &lifecycle.pending_clone {
        system.push_str(&format!(
            ", copying to {}. Use retry-clone or discard-clone {id} --revision {} --confirm",
            copy.name, lifecycle.revision
        ));
    }
    system
}

impl TryFrom<DisposableArgs> for DisposableRequest {
    type Error = Report;

    fn try_from(args: DisposableArgs) -> Result<Self, Self::Error> {
        let source = match (args.image, args.digest, args.template, args.version) {
            (Some(image), Some(digest), None, None) => DisposableSource::Image {
                image,
                digest,
                admin: AdminAccess::restricted_if(args.restrict_admin),
            },
            (None, None, Some(template), Some(version)) => {
                DisposableSource::Template { template, version }
            }
            _ => bail!(BAD_SOURCE),
        };
        let firewall = firewall::parse_policy(&args.policy)?.normalize()?.policy;
        if !args.confirm_network && (firewall.mode == Mode::Internet || !firewall.rules.is_empty())
        {
            bail!(CONFIRM_NETWORK);
        }
        Ok(Self {
            source,
            size: (&args.size).into(),
            home_gib: args.size.home_gib,
            minutes: args.minutes,
            firewall,
        })
    }
}

impl Host<'_> {
    async fn get(&self, name: String) -> Result<Target> {
        match self {
            Self::Local(computers) => Ok(Target::from(&computers.get(&name).await?)),
            Self::Linked(remote) => {
                let answer = remote.send(AgentRequest::Get { name }, None).await?;
                serde_json::from_value(answer).context(UNREADABLE)
            }
        }
    }

    async fn disposable(&self, name: String) -> Result<Target> {
        let target = self.get(name).await?;
        if target.lifecycle.kind != ComputerKind::Disposable {
            bail!(NOT_DISPOSABLE);
        }
        Ok(target)
    }

    pub(super) async fn run(self, action: LaunchCommand) -> Result<ExitCode> {
        let created = match action {
            LaunchCommand::Clone {
                source, name, stop, ..
            } => {
                let target = self.get(source).await?;
                if target.lifecycle.kind == ComputerKind::Disposable {
                    bail!(USE_KEEP);
                }
                if stop && target.lifecycle.kind == ComputerKind::Linked {
                    eprintln!("{}", templates::RESET);
                }
                self.copy(target, name, stop).await?
            }
            LaunchCommand::Keep { source, name, .. } => {
                let target = self.disposable(source).await?;
                eprintln!("The original expires on schedule or after the copy succeeds.");
                self.copy(target, name, true).await?
            }
            LaunchCommand::RetryClone(recovery) => {
                eprintln!("{PRIVATE}");
                let source = recovery.source;
                let revision = recovery.revision;
                match self {
                    Self::Local(computers) => {
                        Target::from(&computers.retry_clone(source, revision).await?)
                    }
                    Self::Linked(remote) => {
                        remote
                            .create("retry_clone", json!({"source":source,"revision":revision}))
                            .await?
                    }
                }
            }
            LaunchCommand::DiscardClone(recovery) => {
                eprintln!("{ABANDON}");
                let source = recovery.source;
                let revision = recovery.revision;
                match self {
                    Self::Local(computers) => computers.discard_clone(source, revision).await?,
                    Self::Linked(remote) => {
                        remote
                            .launch(
                                "discard_clone",
                                json!({"source":source,"revision":revision}),
                            )
                            .await?;
                    }
                }
                println!("Released the source {source}.");
                return Ok(ExitCode::SUCCESS);
            }
            LaunchCommand::Disposable(args) => {
                let request = DisposableRequest::try_from(args)?;
                eprintln!(
                    "Network: {:?}. Discard or expiry deletes all files, including /home.",
                    request.firewall.mode
                );
                match self {
                    Self::Local(computers) => {
                        let made = computers
                            .new_disposable(request, USER_CREATOR, GENERAL)
                            .await?;
                        Target::from(&made)
                    }
                    Self::Linked(remote) => remote.create("start", json!(request)).await?,
                }
            }
            LaunchCommand::Run { launch, command } => {
                return self.foreground(launch.try_into()?, command).await;
            }
            LaunchCommand::Discard { name, .. } => {
                let target = self.disposable(name).await?;
                eprintln!("Discarding {} deletes its system and /home.", target.name);
                match self {
                    Self::Local(computers) => {
                        computers
                            .remove_at(
                                &target.name,
                                true,
                                Some(&target.id),
                                Some(target.lifecycle.boot),
                            )
                            .await?;
                    }
                    Self::Linked(remote) => {
                        remote
                            .send(
                                AgentRequest::Remove {
                                    name: target.name.clone(),
                                    stop: true,
                                },
                                Some(&target),
                            )
                            .await?;
                    }
                }
                println!("Discarded {}.", target.name);
                return Ok(ExitCode::SUCCESS);
            }
            LaunchCommand::Export {
                name,
                path,
                destination,
                overwrite,
            } => {
                if !path.starts_with('/') || path.contains('\0') {
                    bail!(ABSOLUTE);
                }
                let target = self.get(name).await?;
                let bytes = self.read(&target, &path).await?;
                save(&destination, &bytes, overwrite)?;
                println!("Saved {} bytes to {}.", bytes.len(), destination.display());
                return Ok(ExitCode::SUCCESS);
            }
        };
        eprintln!(
            "Started {}: {}.",
            created.name,
            system(created.id, &created.lifecycle)
        );
        println!("{}", created.name);
        Ok(ExitCode::SUCCESS)
    }

    async fn foreground(
        &self,
        request: DisposableRequest,
        command: Vec<String>,
    ) -> Result<ExitCode> {
        if command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            bail!(EMPTY_COMMAND);
        }
        let mut interrupt = signal(SignalKind::interrupt())?;
        eprintln!(
            "Network: {:?}. The disposable ends when the program exits or after {} minutes.",
            request.firewall.mode, request.minutes
        );
        match self {
            Self::Local(computers) => {
                let task = computers
                    .run_once(request, USER_CREATOR, Command::Argv(command))
                    .await?;
                eprintln!("Running on {}.", task.computer().record.name);
                let mut stdout = Output::new(io::stdout());
                let mut stderr = Output::new(io::stderr());
                let output = |event| {
                    match event {
                        ExecEvent::Stdout(bytes) => stdout.write(&bytes),
                        ExecEvent::Stderr(bytes) => stderr.write(&bytes),
                        ExecEvent::Exited(_) => Ok(()),
                    }
                    .map_err(|error| RegistryError::Invalid(error.to_string()))
                };
                let cancel = async {
                    interrupt.recv().await;
                };
                let result = task.wait(computers, output, cancel).await;
                stdout.finish()?;
                stderr.finish()?;
                match result {
                    Err(RegistryError::Cancelled(_)) => Ok(ExitCode::from(INTERRUPTED_EXIT)),
                    result => Ok(exit_code(result?)),
                }
            }
            Self::Linked(remote) => {
                let target = remote
                    .create("run", json!({"request":request, "command":command}))
                    .await?;
                eprintln!("Running on {}.", target.name);
                remote.wait(target.id, interrupt).await
            }
        }
    }

    async fn copy(&self, source: Target, name: String, stop: bool) -> Result<Target> {
        name::validate(&name)?;
        if !stop && source.state.is_some_and(ComputerState::is_up) {
            bail!(STOP_FIRST);
        }
        let size = u64::from(source.disk_gib) + u64::from(source.home_gib.unwrap_or_default());
        eprintln!(
            "Copying {} to {name} with {size} GiB of disk capacity. {PRIVATE}",
            source.name
        );
        let request = CloneRequest {
            source: source.id,
            boot: source.lifecycle.boot,
            revision: source.lifecycle.revision,
            name,
            stop,
        };
        match self {
            Self::Local(computers) => computers
                .clone_computer(request)
                .await
                .map(|copy| Target::from(&copy))
                .map_err(Into::into),
            Self::Linked(remote) => remote.create("clone", json!(request)).await,
        }
        .context(FAILED_COPY)
    }

    async fn read(&self, target: &Target, path: &str) -> Result<Vec<u8>> {
        let name = &target.name;
        let id = target.id;
        let boot = target.lifecycle.boot;
        match self {
            Self::Local(computers) => {
                let read = FileRead {
                    offset: 0,
                    length: MAX_FILE_BYTES + 1,
                    max_size: Some(MAX_FILE_BYTES as u64),
                };
                let slice = computers
                    .read_file_at(name, path, read, Some(&id), Some(boot))
                    .await?;
                within_copy(Vec::from(slice.bytes), &path)
            }
            Self::Linked(remote) => {
                let answer = remote
                    .launch(
                        "export",
                        json!({"id":id,"boot":boot,"name":name,"path":path}),
                    )
                    .await?;
                let data = answer["data"].as_str().ok_or_else(|| eyre!(UNREADABLE))?;
                linked::decoded(data, path)
            }
        }
    }
}

fn save(destination: &Path, contents: &[u8], overwrite: bool) -> Result<()> {
    let dir = destination
        .parent()
        .ok_or_else(|| eyre!("choose a destination file"))?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(contents)?;
    let saved = if overwrite {
        temp.persist(destination)
    } else {
        temp.persist_noclobber(destination)
    };
    if let Err(error) = &saved
        && !overwrite
        && error.error.kind() == ErrorKind::AlreadyExists
    {
        bail!("{} {EXISTS}", destination.display());
    }
    saved.with_context(|| format!("save {}", destination.display()))?;
    Ok(())
}

#[derive(Deserialize)]
struct Job {
    offset: u64,
    data: String,
    finished: bool,
    code: Option<i32>,
    error: Option<String>,
}

impl Remote<'_> {
    async fn send(&self, request: AgentRequest, target: Option<&Target>) -> Result<Value> {
        let mut call = linked::call(self.node.to_owned(), request);
        if let Some(target) = target {
            call.computer = Some(target.id.to_string());
            call.boot = Some(target.lifecycle.boot);
        }
        match self.reach.call(call).await {
            AgentReply::Ok(value) => Ok(value),
            AgentReply::Error(error) => bail!(error),
        }
    }

    async fn launch(&self, action: &str, mut request: Value) -> Result<Value> {
        request["action"] = action.into();
        request["protocol"] = PROTOCOL.into();
        self.send(AgentRequest::Launches { request }, None).await
    }

    async fn create(&self, action: &str, request: Value) -> Result<Target> {
        let answer = self.launch(action, request).await?;
        Target::deserialize(&answer["computer"]).context(UNREADABLE)
    }

    async fn wait(&self, id: ComputerId, mut interrupt: Signal) -> Result<ExitCode> {
        let mut output = Output::new(io::stdout());
        let mut cursor = 0_u64;
        let mut cancelled = false;
        let mut timer = interval(POLL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let status = async {
                timer.tick().await;
                self.launch("job", json!({"id":id})).await
            };
            let answer = tokio::select! {
                biased;
                _ = interrupt.recv(), if !cancelled => {
                    cancelled = true;
                    self.launch("cancel", json!({"id":id})).await?
                }
                result = status => result?,
            };
            let job: Job = serde_json::from_value(answer).context(UNREADABLE)?;
            if cursor < job.offset {
                output.finish()?;
                eprintln!("{TRUNCATED}");
            }
            if let Err(error) = job.append(&mut cursor, &mut output) {
                if !job.finished {
                    self.launch("cancel", json!({"id":id})).await?;
                }
                return Err(error);
            }
            if job.finished {
                output.finish()?;
                if let Some(code) = job.code {
                    return Ok(exit_code(code));
                }
                if cancelled {
                    if let Some(error) = job.error {
                        eprintln!("{error}");
                    }
                    return Ok(ExitCode::from(INTERRUPTED_EXIT));
                }
                bail!(job.error.unwrap_or_else(|| UNREADABLE.to_owned()));
            }
        }
    }
}

impl Job {
    fn append(&self, cursor: &mut u64, output: &mut Output<impl Write>) -> Result<()> {
        let bytes = STANDARD.decode(&self.data)?;
        let skip = usize::try_from(cursor.saturating_sub(self.offset))?;
        let new = bytes.get(skip..).ok_or_else(|| eyre!(UNREADABLE))?;
        *cursor = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| eyre!(UNREADABLE))?;
        output.write(new)?;
        Ok(())
    }
}

struct Output<W> {
    out: W,
    terminal: bool,
    pending: Vec<u8>,
}

impl<W: Write> Output<W> {
    fn new(out: W) -> Self
    where
        W: IsTerminal,
    {
        Self {
            terminal: out.is_terminal(),
            out,
            pending: Vec::new(),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !self.terminal {
            return write_all(&mut self.out, bytes);
        }
        self.pending.extend_from_slice(bytes);
        let mut text = String::with_capacity(self.pending.len());
        let mut incomplete = 0;
        let mut chunks = self.pending.utf8_chunks().peekable();
        while let Some(chunk) = chunks.next() {
            text.extend(
                chunk
                    .valid()
                    .chars()
                    .filter(|&c| !c.is_control() || matches!(c, '\n' | '\t')),
            );
            if let Err(error) = str::from_utf8(chunk.invalid()) {
                if chunks.peek().is_none() && error.error_len().is_none() {
                    incomplete = chunk.invalid().len();
                } else {
                    text.push(char::REPLACEMENT_CHARACTER);
                }
            }
        }
        self.pending.drain(..self.pending.len() - incomplete);
        write_all(&mut self.out, text.as_bytes())
    }

    fn finish(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.pending.clear();
            write_all(&mut self.out, "\u{fffd}".as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::ExitCode;
    use std::sync::Mutex;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_agent::tools::native::computer::wire::{AgentCall, AgentReply, AgentRequest};
    use caudra_agent::tools::native::computer::{Answer, ComputerReach};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::{
        CONFIRM_NETWORK, DisposableRequest, EXISTS, Host, Job, Output, PROTOCOL, Remote, save,
    };
    use crate::cli::{Cli, Command, ComputerAction, LaunchCommand};

    const NODE: &str = "4b1d-9c2e";
    const ID: &str = "pc_01m232df0he19brhpvqh0g0vnj";
    const NAME: &str = "work";
    const COPY: &str = "copy";
    const FILE: &str = "export";
    const ORIGINAL: &[u8] = b"original";
    const REPLACEMENT: &[u8] = b"replacement";
    const EXPECTED: &str = "expected a launch command";
    const STATUS: u8 = 42;

    #[test_case(&["clone", NAME, COPY, "--stop"]; "private_clone")]
    #[test_case(&["keep", NAME, COPY]; "private_keep")]
    #[test_case(&["discard", NAME]; "destructive_discard")]
    #[test_case(&["discard-clone", ID, "--revision", "4"]; "destructive_abandon")]
    #[test_case(&["retry-clone", ID, "--revision", "4"]; "private_retry")]
    #[test_case(&["disposable", "--image", NAME]; "missing_digest")]
    #[test_case(&["disposable", "--template", ID]; "missing_version")]
    #[test_case(&["disposable", "--template", ID, "--version", "1", "--image", NAME, "--digest", NAME]; "ambiguous")]
    #[test_case(&["run", "--template", ID, "--version", "1"]; "missing_command")]
    fn refuses_unreviewed_launches(args: &[&str]) {
        let args = ["caudra", "computer"]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from);
        assert!(Cli::parse_validated(args).is_err());
    }

    #[test_case("internet")]
    #[test_case("github@1+development@1")]
    fn refuses_wider_launch_without_confirmation(policy: &str) {
        let args = [
            "caudra",
            "computer",
            "disposable",
            "--template",
            ID,
            "--version",
            "1",
            "--policy",
            policy,
        ]
        .into_iter()
        .map(OsString::from);
        let Some(Command::Computer {
            action: ComputerAction::Launch(LaunchCommand::Disposable(args)),
            ..
        }) = Cli::parse_validated(args).unwrap().command
        else {
            panic!("{EXPECTED}")
        };
        let error = DisposableRequest::try_from(args).unwrap_err();
        assert_eq!(error.to_string(), CONFIRM_NETWORK);
    }

    struct Node(Mutex<VecDeque<(AgentRequest, Value)>>);

    impl ComputerReach for Node {
        fn call(&self, call: AgentCall) -> Answer {
            assert!(call.user);
            assert!(call.session.is_none());
            assert_eq!(call.node.as_deref(), Some(NODE));
            let (request, answer) = self.0.lock().unwrap().pop_front().unwrap();
            assert_eq!(call.request, request);
            Box::pin(async move { AgentReply::Ok(answer) })
        }

        fn unavailable(&self) -> Option<String> {
            None
        }
    }

    #[test_case(&["clone", NAME, COPY, "--stop", "--confirm"], json!({"action":"clone","source":ID,"name":COPY,"boot":3,"revision":7,"stop":true}); "fenced_clone")]
    #[test_case(&["retry-clone", ID, "--revision", "7", "--confirm"], json!({"action":"retry_clone","source":ID,"revision":7}); "retry")]
    #[test_case(&["discard-clone", ID, "--revision", "7", "--confirm"], json!({"action":"discard_clone","source":ID,"revision":7}); "abandon")]
    #[test_case(&["run", "--template", ID, "--version", "1", "--cpus", "2", "--memory-mib", "2048", "--disk-gib", "32", "--home-gib", "4", "--minutes", "10", "--policy", "internet", "--confirm-network", "--", "echo", "a b"], json!({"action":"run","command":["echo","a b"],"request":{"source":{"kind":"template","template":ID,"version":1},"minutes":10,"firewall":{"version":1,"mode":"internet","rules":[]},"size":{"cpus":2,"memory_mib":2048,"disk_gib":32},"home_gib":4}}); "argv_and_exit_code")]
    fn a_linked_launch_is_versioned_and_user_only(args: &[&str], mut expected: Value) {
        let argv = ["caudra", "computer", "--node", NODE]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from);
        let Some(Command::Computer {
            node: Some(node),
            action: ComputerAction::Launch(command),
        }) = Cli::parse_validated(argv).unwrap().command
        else {
            panic!("{EXPECTED}");
        };
        let computer = json!({"name":NAME,"id":ID,"state":"running","disk_gib":32,"lifecycle":{"kind":"independent","boot":3,"revision":7}});
        let mut calls = VecDeque::new();
        if expected["action"] == "clone" {
            calls.push_back((
                AgentRequest::Get {
                    name: NAME.to_owned(),
                },
                computer.clone(),
            ));
        }
        expected["protocol"] = PROTOCOL.into();
        let is_job = expected["action"] == "run";
        calls.push_back((
            AgentRequest::Launches { request: expected },
            json!({"computer":computer}),
        ));
        if is_job {
            calls.push_back((
                AgentRequest::Launches {
                    request: json!({"action":"job","protocol":PROTOCOL,"id":ID}),
                },
                json!({"offset":0,"data":"","finished":true,"code":STATUS}),
            ));
        }
        let reach = Node(Mutex::new(calls));
        let host = Host::Linked(Remote {
            node: &node,
            reach: &reach,
        });
        let status = Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(host.run(command))
            .unwrap();
        assert_eq!(status, ExitCode::from(if is_job { STATUS } else { 0 }));
        assert!(reach.0.lock().unwrap().is_empty());
    }

    #[test_case(true; "terminal")]
    #[test_case(false; "pipe")]
    fn overlapping_snapshots_print_once_and_keep_split_utf8(terminal: bool) {
        let mut output = Output {
            out: Vec::new(),
            terminal,
            pending: Vec::new(),
        };
        let mut cursor = 0;
        let stream = "aé\u{1b}\u{7}\n".as_bytes();
        for (offset, end) in [(0, 2), (0, 2), (1, 3), (2, stream.len())] {
            let job = Job {
                offset: offset as u64,
                data: STANDARD.encode(&stream[offset..end]),
                finished: false,
                code: None,
                error: None,
            };
            job.append(&mut cursor, &mut output).unwrap();
        }
        output.finish().unwrap();
        assert_eq!(
            output.out,
            if terminal { "aé\n".as_bytes() } else { stream }
        );
    }

    #[test]
    fn an_export_never_follows_the_destination_symlink() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join(NAME);
        let dest = dir.path().join(FILE);
        fs::write(&target, ORIGINAL).unwrap();
        symlink(&target, &dest).unwrap();
        let error = save(&dest, REPLACEMENT, false).unwrap_err();
        assert!(error.to_string().ends_with(EXISTS));
        assert_eq!(fs::read(&dest).unwrap(), ORIGINAL);
        save(&dest, REPLACEMENT, true).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), REPLACEMENT);
        assert_eq!(fs::read(&target).unwrap(), ORIGINAL);
    }
}
