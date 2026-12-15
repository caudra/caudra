//! Terminals inside a computer: a login shell on a pseudo terminal in the computer, which the
//! server attaches to and takes every page's input for, as it does for a shell of its own.
//! Closing the terminal detaches from the shell, which runs on in the computer until it exits or
//! the computer stops: the backend has no way to end a terminal job.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use caudra_computer::backend::{
    Command, LOGIN_SHELL, ProcessSpec, PtyAttachment, PtyEvent, PtyJob, PtySize as ComputerSize,
    PtySpec,
};
use portable_pty::PtySize;
use tokio::sync::{mpsc, watch};
use tokio::task::{self, JoinHandle};

use super::open::Opens;
use super::{
    Backend, COLORTERM_VALUE, COLORTERM_VARIABLE, Input, QUEUED_INPUT, START_SIZE, Shared,
    TERM_VALUE, TERM_VARIABLE, Terminal, TerminalId,
};
use crate::node::NodeChanges;

/// The size pages last gave the terminal, which the task that writes its input sets.
pub(super) struct InComputer {
    size: watch::Sender<ComputerSize>,
}

impl InComputer {
    /// Whether the task that sets the size still runs.
    pub(super) fn attached(&self) -> bool {
        !self.size.is_closed()
    }

    pub(super) fn resize(&self, size: PtySize) {
        self.size.send_replace(computer_size(size));
    }
}

pub(super) fn shell_spec() -> PtySpec {
    PtySpec {
        command: Command::Shell(LOGIN_SHELL.to_owned()),
        process: ProcessSpec {
            env: vec![
                (TERM_VARIABLE.to_owned(), TERM_VALUE.to_owned()),
                (COLORTERM_VARIABLE.to_owned(), COLORTERM_VALUE.to_owned()),
            ],
            ..ProcessSpec::default()
        },
        size: computer_size(START_SIZE),
    }
}

/// The terminal of `job`, a shell [`shell_spec`] started in `computer`, whose output and input
/// tasks run on the server's runtime.
pub(super) fn start(
    id: TerminalId,
    computer: String,
    cwd: PathBuf,
    job: PtyJob,
    node: NodeChanges,
) -> Terminal {
    tracing::info!(terminal = id.0, %computer, job = %job.id, "computer terminal started");
    let attachment: Arc<dyn PtyAttachment> = Arc::from(job.attachment);
    let shared = Arc::new(Shared {
        node,
        ..Shared::new()
    });
    let (size, sizes) = watch::channel(computer_size(START_SIZE));
    let backend = Arc::new(Backend::Computer(InComputer { size }));
    shared.attach(&backend);
    let (input, inputs) = mpsc::channel(QUEUED_INPUT);
    let reading = task::spawn(read_output(Arc::clone(&attachment), Arc::clone(&shared)));
    task::spawn(write_input(attachment, inputs, sizes, reading));
    Terminal {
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
    }
}

/// Copies the shell's output into the ring until it exits, then marks the terminal exited.
async fn read_output(attachment: Arc<dyn PtyAttachment>, shared: Arc<Shared>) {
    loop {
        match attachment.recv().await {
            Ok(Some(PtyEvent::Output(chunk))) => shared.push(&chunk),
            Ok(Some(PtyEvent::Exited(code))) => {
                tracing::debug!(?code, "a computer terminal's shell exited");
                break;
            }
            Ok(None) => break,
            Err(error) => {
                tracing::debug!(%error, "a computer terminal's output ended");
                break;
            }
        }
    }
    shared.finish();
}

/// Writes each input to the shell and sets each size until the terminal closes, then stops
/// reading and detaches. Reading stops first, so no read is waiting while it detaches.
async fn write_input(
    attachment: Arc<dyn PtyAttachment>,
    mut inputs: mpsc::Receiver<Input>,
    mut sizes: watch::Receiver<ComputerSize>,
    reading: JoinHandle<()>,
) {
    loop {
        tokio::select! {
            input = inputs.recv() => {
                let Some(input) = input else { break };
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
    reading.abort();
    let _ = reading.await;
    if let Err(error) = attachment.detach().await {
        tracing::debug!(%error, "a computer terminal did not detach");
    }
}

fn computer_size(size: PtySize) -> ComputerSize {
    ComputerSize {
        rows: size.rows,
        cols: size.cols,
    }
}
