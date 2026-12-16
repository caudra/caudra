//! The built `caudra` binary as microsandbox's runtime, driven through Caudra's own backend and
//! registry: boot, commands, a terminal that outlives its viewer, a stop and start that keep the
//! disk, and a reopened registry that finds the computer again. Needs `/dev/kvm`, access to Docker
//! Hub and GitHub, and `CAUDRA_COMPUTER_KVM=1`; skipped otherwise.

#![cfg(target_os = "linux")]

use std::env;
use std::future::Future;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_computer::backend::{
    BackendError, Command, ComputerState, ExecEvent, ExecOutput, ExecSpec, FileRead, ProcessSpec,
    PtyAttachment, PtyEvent, PtySize, PtySpec, collect,
};
use caudra_computer::microsandbox::MicrosandboxBackend;
use caudra_computer::registry::{Computers, CreateRequest, Opened, USER_CREATOR};
use caudra_computer::runtime::home::MAX_HOME_BYTES;
use caudra_computer::runtime::kernel::{self, KernelStatus};
use caudra_config::ComputersConfig;
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use color_eyre::Result;
use color_eyre::eyre::{ensure, eyre};
use microsandbox::config::set_sdk_msb_path;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const GATE_ENV: &str = "CAUDRA_COMPUTER_KVM";
const GATE_ON: &str = "1";
const KVM_DEVICE: &str = "/dev/kvm";
/// The temp directory nextest picks is too deep for the sockets a home holds.
const SHORT_TEMP_ROOT: &str = "/tmp";
const HOME_PREFIX: &str = "caudra-msb";
/// Where microsandbox keeps each VM inside its home.
const SANDBOXES_DIR: &str = "sandboxes";
const NAME_PREFIX: &str = "kvm-it";
const IMAGE: &str = "ubuntu:24.04";
const CPUS: u32 = 1;
const MEMORY_MIB: u32 = 512;
const DISK_GIB: u32 = 2;
const EXIT_SCRIPT: &str = "echo out; echo err >&2; exit 3";
const EXIT_CODE: i32 = 3;
const STDOUT: &[u8] = b"out\n";
const STDERR: &[u8] = b"err\n";
const PTY_SHELL: &str = "exec sh";
const PTY_SIZE: PtySize = PtySize { rows: 24, cols: 80 };
const FIRST_INPUT: &[u8] = b"echo first-$((6*7))\n";
const FIRST_OUTPUT: &str = "first-42";
const SECOND_INPUT: &[u8] = b"echo second-$((7*7))\n";
const SECOND_OUTPUT: &str = "second-49";
const EXIT_INPUT: &[u8] = b"exit\n";
const REPLAY_BYTES: usize = 4096;
const OUTPUT_WAIT: Duration = Duration::from_secs(30);
const KEPT_FILE: &str = "/root/kept.txt";
const KEPT: &[u8] = b"kept across a stop";
const SUCCESS: &str = "true";
/// A file that never ends, which a read must refuse before reading.
const ENDLESS_FILE: &str = "/dev/zero";
const HANGING_SCRIPT: &str = "sleep 600";
const KILL_WAIT: Duration = Duration::from_secs(30);
const WHOLE_FILE: FileRead = FileRead {
    offset: 0,
    length: KEPT.len(),
    max_size: Some(KEPT.len() as u64),
};

#[test]
fn caudra_runs_computers_as_its_own_runtime() {
    if env::var(GATE_ENV).as_deref() != Ok(GATE_ON) || !Path::new(KVM_DEVICE).exists() {
        eprintln!("skipped: needs {KVM_DEVICE} and {GATE_ENV}={GATE_ON}");
        return;
    }
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    assert!(home.path().as_os_str().as_bytes().len() <= MAX_HOME_BYTES);
    let state_dir = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(state_dir.path().to_owned());
    set_sdk_msb_path(BINARY);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(home.path(), &state));
}

async fn run(home: &Path, state: &StateDir) {
    if let KernelStatus::Missing(offer) = kernel::status(home).unwrap() {
        timed("downloaded the kernel", offer.accept())
            .await
            .unwrap();
    }
    let name = format!("{NAME_PREFIX}-{}", std::process::id());
    let exercised = exercise(home, state, &name).await;
    let removed = match open(home, state).await {
        Ok(opened) => timed("removed", opened.computers.remove(&name, true, None))
            .await
            .map_err(Into::into),
        Err(error) => Err(error),
    };
    exercised.unwrap();
    removed.unwrap();
}

/// Starts a command that would run for ten minutes and kills it.
async fn killed(computers: &Computers, name: &str) -> Result<()> {
    let mut run = computers
        .exec(
            name,
            ExecSpec {
                command: Command::Shell(HANGING_SCRIPT.to_owned()),
                process: ProcessSpec::default(),
                timeout: None,
            },
            None,
        )
        .await?;
    run.kill().await?;
    loop {
        match tokio::time::timeout(KILL_WAIT, run.next()).await {
            Ok(Ok(Some(ExecEvent::Exited(_)) | None)) => return Ok(()),
            Ok(Ok(Some(_))) => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(eyre!("the killed command kept running")),
        }
    }
}

/// Checks with `ensure!` rather than asserts, so the VM is removed whatever fails.
async fn exercise(home: &Path, state: &StateDir, name: &str) -> Result<()> {
    let Opened { computers, .. } = open(home, state).await?;
    let created = timed("created", computers.create(request(name))).await?;
    ensure!(created.state == Some(ComputerState::Running));
    ensure!(
        home.join(SANDBOXES_DIR).join(name).is_dir(),
        "the VM lives outside the computers home"
    );

    let output = timed("ran a command", run_script(&computers, name, EXIT_SCRIPT)).await?;
    ensure!(output.code == EXIT_CODE, "{output:?}");
    ensure!(
        output.stdout == STDOUT && output.stderr == STDERR,
        "{output:?}"
    );

    timed("reattached a terminal", terminal(&computers, name)).await?;

    computers
        .backend()
        .write_file(name, KEPT_FILE, KEPT)
        .await?;
    timed("stopped", computers.stop(name, None)).await?;
    ensure!(computers.get(name).await?.state == Some(ComputerState::Stopped));
    timed("started", computers.start(name, None)).await?;
    let kept = computers
        .backend()
        .read_file(name, KEPT_FILE, WHOLE_FILE)
        .await?;
    ensure!(kept.bytes.as_ref() == KEPT, "the disk lost {KEPT_FILE}");
    let endless = computers
        .backend()
        .read_file(name, ENDLESS_FILE, WHOLE_FILE)
        .await;
    ensure!(
        matches!(endless, Err(BackendError::NotAFile(_))),
        "{endless:?}"
    );
    timed("killed a command", killed(&computers, name)).await?;
    drop(computers);

    let reopened = timed("reopened", open(home, state)).await?;
    ensure!(reopened.missing.is_empty(), "{:?}", reopened.missing);
    let listed = reopened.computers.list().await?;
    ensure!(
        listed.iter().any(|computer| computer.record.name == name
            && computer.state == Some(ComputerState::Running)),
        "the reopened registry lost the computer"
    );
    let output = run_script(&reopened.computers, name, SUCCESS).await?;
    ensure!(output.code == 0, "{output:?}");
    Ok(())
}

async fn terminal(computers: &Computers, name: &str) -> Result<()> {
    let spec = PtySpec {
        command: Command::Shell(PTY_SHELL.to_owned()),
        process: ProcessSpec::default(),
        size: PTY_SIZE,
    };
    let job = computers.start_pty(name, spec, None).await?;
    job.attachment.write(FIRST_INPUT).await?;
    read_until(job.attachment.as_ref(), FIRST_OUTPUT).await?;
    job.attachment.detach().await?;

    let again = computers
        .backend()
        .attach_pty(name, &job.id, REPLAY_BYTES)
        .await?;
    read_until(again.as_ref(), FIRST_OUTPUT).await?;
    again.write(SECOND_INPUT).await?;
    read_until(again.as_ref(), SECOND_OUTPUT).await?;
    again.write(EXIT_INPUT).await?;
    let exited = tokio::time::timeout(OUTPUT_WAIT, async {
        loop {
            match again.recv().await? {
                Some(PtyEvent::Exited(code)) => return Ok(code),
                Some(PtyEvent::Output(_)) => {}
                None => return Err(eyre!("the terminal closed without an exit")),
            }
        }
    })
    .await??;
    ensure!(exited == Some(0), "the shell exited with {exited:?}");
    Ok(())
}

/// Reads the terminal until `expected` shows up in its output.
async fn read_until(attachment: &dyn PtyAttachment, expected: &str) -> Result<()> {
    let mut seen = String::new();
    tokio::time::timeout(OUTPUT_WAIT, async {
        while let Some(event) = attachment.recv().await? {
            if let PtyEvent::Output(chunk) = event {
                seen.push_str(&String::from_utf8_lossy(&chunk));
                if seen.contains(expected) {
                    return Ok(());
                }
            }
        }
        Err(eyre!("the terminal ended before {expected}"))
    })
    .await
    .map_err(|_| eyre!("no {expected} in {seen:?}"))?
}

async fn run_script(computers: &Computers, name: &str, script: &str) -> Result<ExecOutput> {
    let spec = ExecSpec {
        command: Command::Shell(script.to_owned()),
        process: ProcessSpec::default(),
        timeout: None,
    };
    let mut run = computers.exec(name, spec, None).await?;
    Ok(collect(run.as_mut()).await?)
}

async fn open(home: &Path, state: &StateDir) -> Result<Opened> {
    let backend = MicrosandboxBackend::open_in(home.to_owned())?;
    let store = ComputerStore::open(state)?;
    let config = ComputersConfig {
        cpus: CPUS,
        memory_mib: MEMORY_MIB,
        disk_gib: DISK_GIB,
        ..ComputersConfig::default()
    };
    Ok(Computers::open(store, Arc::new(backend), config).await?)
}

fn request(name: &str) -> CreateRequest {
    CreateRequest {
        name: name.to_owned(),
        image: IMAGE.to_owned(),
        created_by: USER_CREATOR.to_owned(),
        ..CreateRequest::default()
    }
}

async fn timed<T>(what: &str, work: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let result = work.await;
    eprintln!("{what} in {:?}", started.elapsed());
    result
}
