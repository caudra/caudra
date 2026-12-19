//! Terminals inside a computer: a login shell on a pseudo terminal in the computer, which the
//! server attaches to and takes every page's input for, as it does for a shell of its own.
//! Closing the terminal types [`END_SHELL`] into the shell, then detaches. The backend has no
//! way to kill a terminal job, so a program that holds the terminal, such as an editor, reads
//! that as input, and the job runs on until it exits or the computer stops.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use caudra_computer::backend::{
    Command, END_SHELL, LOGIN_SHELL, ProcessSpec, PtyAttachment, PtyEvent, PtyJob,
    PtySize as ComputerSize, PtySpec,
};
use portable_pty::PtySize;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{self, JoinHandle};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::open::Opens;
use super::{
    Backend, COLORTERM_VALUE, COLORTERM_VARIABLE, Input, Inside, OUTPUT_THREAD, QUEUED_INPUT,
    START_SIZE, Shared, TERM_VALUE, TERM_VARIABLE, Terminal, TerminalId, TerminalRefusal,
};
use crate::node::NodeChanges;

/// How long each step of ending a terminal waits on the backend: typing the exit, the reader
/// stopping, and the detach.
const CLEANUP_BUDGET: Duration = Duration::from_secs(5);

/// The size pages last gave the terminal, which the task that writes its input sets, and the
/// close the task that supervises it waits on.
pub(super) struct InComputer {
    size: watch::Sender<ComputerSize>,
    closed: CancellationToken,
}

impl InComputer {
    pub(super) fn attached(&self) -> bool {
        !self.closed.is_cancelled()
    }

    pub(super) fn resize(&self, size: PtySize) {
        self.size.send_replace(computer_size(size));
    }

    pub(super) fn close(&self) {
        self.closed.cancel();
    }
}

pub(super) fn shell_spec(cwd: &str) -> PtySpec {
    PtySpec {
        command: Command::Shell(LOGIN_SHELL.to_owned()),
        process: ProcessSpec {
            cwd: Some(cwd.to_owned()),
            env: vec![
                (TERM_VARIABLE.to_owned(), TERM_VALUE.to_owned()),
                (COLORTERM_VARIABLE.to_owned(), COLORTERM_VALUE.to_owned()),
            ],
            ..ProcessSpec::default()
        },
        size: computer_size(START_SIZE),
    }
}

/// The terminal of `job`, a shell [`shell_spec`] started in `computer`. Its output is read on a
/// thread of its own, and its input written and its end supervised on the server's runtime.
pub(super) fn start(
    id: TerminalId,
    computer: Inside,
    cwd: PathBuf,
    job: PtyJob,
    node: NodeChanges,
) -> Result<Terminal, TerminalRefusal> {
    let attachment: Arc<dyn PtyAttachment> = Arc::from(job.attachment);
    let shared = Arc::new(Shared {
        node,
        ..Shared::new()
    });
    let stop_reading = CancellationToken::new();
    let (read, done_reading) = oneshot::channel::<()>();
    let reader = {
        let (attachment, shared) = (Arc::clone(&attachment), Arc::clone(&shared));
        let (stop_reading, runtime) = (stop_reading.clone(), Handle::current());
        thread::Builder::new()
            .name(OUTPUT_THREAD.to_owned())
            .spawn(move || {
                let _read = read;
                runtime.block_on(read_output(&*attachment, &shared, &stop_reading));
            })
    };
    if let Err(error) = reader {
        task::spawn(async move {
            end_shell(&*attachment).await;
            detach(&*attachment).await;
        });
        return Err(TerminalRefusal::start(error));
    }
    tracing::info!(terminal = id.0, computer = %computer.name, job = %job.id, "computer terminal started");
    let (size, sizes) = watch::channel(computer_size(START_SIZE));
    let closed = CancellationToken::new();
    let backend = Arc::new(Backend::Computer(InComputer {
        size,
        closed: closed.clone(),
    }));
    shared.attach(&backend);
    let (input, inputs) = mpsc::channel(QUEUED_INPUT);
    let writing = task::spawn(write_input(Arc::clone(&attachment), inputs, sizes));
    task::spawn(supervise(Reading {
        attachment,
        shared: Arc::clone(&shared),
        closed,
        writing,
        stop_reading,
        done_reading,
    }));
    Ok(Terminal {
        id,
        cwd,
        command: None,
        shared,
        backend,
        input: Mutex::new(Some(input)),
        sources: Arc::default(),
        opens: Arc::new(Opens::new()),
        asks: Mutex::new(None),
        closed: AtomicBool::new(false),
        computer: Some(computer),
    })
}

/// What the supervisor of a terminal in a computer ends.
struct Reading {
    attachment: Arc<dyn PtyAttachment>,
    shared: Arc<Shared>,
    closed: CancellationToken,
    writing: JoinHandle<()>,
    stop_reading: CancellationToken,
    done_reading: oneshot::Receiver<()>,
}

/// Waits for the shell's output to end or for the terminal to close, whichever comes first,
/// then ends the terminal, each step within [`CLEANUP_BUDGET`]: stops writing input, types the
/// exit when closing, stops reading, detaches and marks the terminal exited. Reading stops
/// before the detach, so no read is waiting while it detaches.
async fn supervise(mut reading: Reading) {
    let read_to_end = tokio::select! {
        _ = &mut reading.done_reading => true,
        () = reading.closed.cancelled() => false,
    };
    reading.writing.abort();
    let attachment = &*reading.attachment;
    if !read_to_end {
        end_shell(attachment).await;
        reading.stop_reading.cancel();
        if time::timeout(CLEANUP_BUDGET, reading.done_reading)
            .await
            .is_err()
        {
            tracing::warn!("a computer terminal's reader did not stop");
        }
    }
    detach(attachment).await;
    reading.shared.finish();
    reading.closed.cancel();
}

async fn end_shell(attachment: &dyn PtyAttachment) {
    match time::timeout(CLEANUP_BUDGET, attachment.write(END_SHELL)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(%error, "a computer terminal's shell was not told to exit")
        }
        Err(_) => tracing::debug!("telling a computer terminal's shell to exit timed out"),
    }
}

async fn detach(attachment: &dyn PtyAttachment) {
    match time::timeout(CLEANUP_BUDGET, attachment.detach()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::debug!(%error, "a computer terminal did not detach"),
        Err(_) => tracing::warn!("a computer terminal's detach timed out"),
    }
}

/// Copies the shell's output into the ring until it exits or `stop` is cancelled.
async fn read_output(attachment: &dyn PtyAttachment, shared: &Shared, stop: &CancellationToken) {
    loop {
        let event = tokio::select! {
            event = attachment.recv() => event,
            () = stop.cancelled() => return,
        };
        match event {
            Ok(Some(PtyEvent::Output(chunk))) => shared.push(&chunk),
            Ok(Some(PtyEvent::Exited(code))) => {
                tracing::debug!(?code, "a computer terminal's shell exited");
                return;
            }
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(%error, "a computer terminal's output ended");
                return;
            }
        }
    }
}

/// Writes each input to the shell and sets each size, until the supervisor stops it.
async fn write_input(
    attachment: Arc<dyn PtyAttachment>,
    mut inputs: mpsc::Receiver<Input>,
    mut sizes: watch::Receiver<ComputerSize>,
) {
    loop {
        tokio::select! {
            input = inputs.recv() => {
                let Some(input) = input else { return };
                match attachment.write(&input.bytes).await {
                    Ok(()) => input.source.wrote(input.seq),
                    Err(error) => tracing::debug!(%error, "a computer terminal dropped input"),
                }
            }
            Ok(()) = sizes.changed() => {
                let size = sizes.borrow_and_update().clone();
                if let Err(error) = attachment.resize(&size).await {
                    tracing::debug!(%error, "a computer terminal did not resize");
                }
            }
        }
    }
}

fn computer_size(size: PtySize) -> ComputerSize {
    ComputerSize {
        rows: size.rows,
        cols: size.cols,
    }
}

#[cfg(test)]
mod tests {
    use caudra_computer::backend::{Cancel, ComputerBackend, CreateSpec};
    use caudra_computer::fake::FakeBackend;
    use caudra_config::computers::ComputerNetwork;
    use caudra_storage::id::ComputerId;
    use tokio::runtime::Builder;

    use super::*;

    const NAME: &str = "dev";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const CWD: &str = "/";
    const CPUS: u8 = 1;
    const MEMORY_MIB: u32 = 512;
    const DISK_GIB: u32 = 1;
    const SHELL_EXIT: Option<i32> = Some(0);
    const WAIT: Duration = Duration::from_secs(30);

    #[test]
    fn closing_a_terminal_ends_its_shell_and_marks_it_exited() {
        let runtime = Builder::new_multi_thread().enable_all().build().unwrap();
        let (exit, jobs, exited, attached) = runtime.block_on(async {
            let backend = FakeBackend::new();
            let spec = CreateSpec {
                name: NAME.to_owned(),
                image: IMAGE.to_owned(),
                cpus: CPUS,
                memory_mib: MEMORY_MIB,
                disk_gib: DISK_GIB,
                network: ComputerNetwork::None,
                ports: Vec::new(),
                env: Vec::new(),
                files: Vec::new(),
            };
            backend
                .create(&spec, &|_| {}, &Cancel::never())
                .await
                .unwrap();
            let job = backend.start_pty(NAME, &shell_spec(CWD)).await.unwrap();
            let watcher = backend.attach_pty(NAME, &job.id, 0).await.unwrap();
            let node = NodeChanges::default();
            let mut terminals = node.subscribe();
            let inside = Inside {
                name: NAME.to_owned(),
                id: ComputerId::generate(),
                boot: 0,
                opener: None,
            };
            let terminal = start(TerminalId(1), inside, CWD.into(), job, node).unwrap();
            let Backend::Computer(computer) = &*terminal.backend else {
                unreachable!("a computer terminal runs in a computer");
            };

            computer.close();

            let exit = time::timeout(WAIT, async {
                loop {
                    match watcher.recv().await.unwrap() {
                        Some(PtyEvent::Exited(code)) => return code,
                        Some(PtyEvent::Output(_)) => {}
                        None => return None,
                    }
                }
            })
            .await
            .unwrap();
            time::timeout(WAIT, terminals.wait_for(|_| terminal.shared.exited()))
                .await
                .unwrap()
                .unwrap();
            let jobs = backend.jobs(NAME).await.unwrap();
            (exit, jobs, terminal.shared.exited(), computer.attached())
        });

        assert_eq!(exit, SHELL_EXIT);
        assert!(jobs.is_empty());
        assert!(exited);
        assert!(!attached);
    }
}
