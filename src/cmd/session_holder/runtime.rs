use std::env;
use std::fs::File;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{self, ExitCode};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use caudra_acp::native::{LinkControllers, NativeLink};
use caudra_acp::{AcpHost, ActivityChange, Open, TabParams, error_text};
use caudra_serve::VERSION;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{OpenSession, SessionDatabase};
use caudra_storage::{StateDir, hold_instance};
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, ensure};
use futures_lite::future;
use smol::io::{AsyncWriteExt, BufReader};
use smol::{Async, Timer};
use tokio::sync::watch;
use uuid::Uuid;

use crate::cli::Cli;
use crate::cmd::{SESSION_HOLDER_ENV, acp};
use crate::setup;

use super::wire::{self, Request, Status};
use super::{Record, State, transport};

const STARTUP: Duration = Duration::from_secs(60);
const EXPIRY_CHECK: Duration = Duration::from_secs(15);
const BUSY: &str = "Session is busy. Wait for its work to finish or cancel it first.";

struct Owner {
    dir: PathBuf,
    generation: String,
    session: OnceLock<SessionId>,
    lease: OnceLock<File>,
}

impl Owner {
    fn publish(&self, opened: OpenSession) -> Result<()> {
        let mut guards = Vec::new();
        if let Some(cwd) = opened.cwd.as_ref() {
            for path in cwd.canonicalize()?.ancestors() {
                let guard = super::tree_lock(&self.dir, path)?;
                guard
                    .try_lock_shared()
                    .wrap_err("The worktree is being removed")?;
                guards.push(guard);
            }
        }
        let lease = super::owner_lock(&self.dir, opened.id)?
            .ok_or_eyre("A host still owns this session")?;
        self.lease
            .set(lease)
            .ok()
            .ok_or_eyre("Session host already in use")?;
        self.save(opened.id, State::Running, opened.cwd)?;
        self.session
            .set(opened.id)
            .ok()
            .ok_or_eyre("Session host already in use")
    }

    fn save(&self, session: SessionId, state: State, cwd: Option<PathBuf>) -> Result<()> {
        Record {
            session,
            generation: self.generation.clone(),
            state,
            cwd,
        }
        .write(&self.dir)
    }
}

struct Runtime {
    owner: Arc<Owner>,
    storage: StateDir,
    host: AcpHost,
    controllers: Arc<LinkControllers>,
    activity: watch::Receiver<Option<ActivityChange>>,
}

pub(in crate::cmd) fn run(cli: &Cli) -> Result<ExitCode> {
    transport::detach()?;
    let generation = env::var(SESSION_HOLDER_ENV)?;
    ensure!(
        Uuid::parse_str(&generation)?.to_string() == generation,
        "Invalid session host generation"
    );
    let storage = StateDir::resolve()?;
    let _hold = hold_instance(&storage)?;
    let dir = transport::dir(&storage);
    transport::setup(&dir)?;
    let _ = transport::build();
    let served = acp::prepare(
        None,
        cli,
        storage.clone(),
        setup::MODE_SERVE,
        Instant::now(),
    )?;
    ensure!(
        served.guards.ephemeral_root.is_none(),
        "Session hosts require persistent state"
    );
    let _mail_link = super::services::bind(&served)?;
    let _ = served
        .forks
        .set(Arc::new(super::handoff::ServeForks::new(dir.clone())));
    let owner = Arc::new(Owner {
        dir,
        generation,
        session: OnceLock::new(),
        lease: OnceLock::new(),
    });
    let publish = owner.clone();
    let (activity, receiver) = watch::channel(None);
    let host = caudra_acp::session_holder(
        served.params,
        storage.clone(),
        Some(Arc::new(move |change| {
            activity.send_replace(Some(change));
        })),
        Arc::new(move |opened| publish.publish(opened).map_err(|error| error.to_string())),
    );
    let listener = transport::listen(&owner.dir, &owner.generation)?;
    let socket_dir = owner.dir.clone();
    let socket_generation = owner.generation.clone();
    let runtime = Runtime {
        owner,
        storage,
        host,
        controllers: Arc::default(),
        activity: receiver,
    };
    let result = runtime.serve(listener);
    transport::remove(&socket_dir, &socket_generation);
    result?;
    Ok(ExitCode::SUCCESS)
}

impl Runtime {
    fn serve(self, listener: UnixListener) -> Result<()> {
        let listener = Async::new(listener)?;
        let started = Instant::now();
        let mut next = started + EXPIRY_CHECK;
        let stopping = loop {
            if Instant::now() >= next {
                let session = self.owner.session.get().copied();
                next = Instant::now() + EXPIRY_CHECK;
                if session.is_none() && started.elapsed() >= STARTUP {
                    break None;
                }
                if let Some(id) = session {
                    let gate = smol::block_on(self.host.holder_status(true, true));
                    let unattached = gate.as_ref().is_none_or(|gate| gate.connections == 0);
                    if gate.is_some_and(|gate| gate.stopped)
                        || (unattached && smol::block_on(self.host.sessions()).is_empty())
                    {
                        break Some((id, State::Sleeping, None));
                    }
                }
            }
            let connection =
                smol::block_on(future::or(async { Some(listener.accept().await) }, async {
                    Timer::at(next).await;
                    None
                }));
            let Some(connection) = connection else {
                continue;
            };
            let stream = connection?.0.into_inner()?;
            stream.set_nonblocking(false)?;
            let Ok(request) = wire::accept(&stream, &self.owner.generation) else {
                continue;
            };
            if let Request::Stop { force, sleep } = request {
                if let Some(&id) = self.owner.session.get()
                    && (force
                        || smol::block_on(self.host.holder_status(true, false))
                            .is_some_and(|gate| gate.stopped))
                {
                    let state = if sleep {
                        State::Sleeping
                    } else {
                        State::Stopped
                    };
                    break Some((id, state, Some(stream)));
                }
                let _ = wire::reply(&stream, Err(BUSY.to_owned()));
                continue;
            }
            if let Err(error) = self.respond(&stream, request) {
                let _ = wire::reply(&stream, Err(error.to_string()));
            }
        };
        let status = self.status(false);
        let shutdown = smol::block_on(self.host.shutdown());
        if let Some((id, state, stream)) = stopping {
            let result = shutdown.and_then(|()| self.owner.save(id, state, None));
            drop(self.owner);
            if let Some(stream) = stream {
                let _ = wire::reply(
                    &stream,
                    result.as_ref().map(|_| status).map_err(ToString::to_string),
                );
            }
            result
        } else {
            shutdown
        }
    }

    fn status(&self, busy: bool) -> Status {
        Status {
            session: self.owner.session.get().copied(),
            busy,
            pid: process::id(),
            build: transport::build(),
            version: VERSION.to_string(),
        }
    }

    fn respond(&self, stream: &UnixStream, request: Request) -> Result<()> {
        match request {
            Request::Handoff(handoff) => {
                super::handoff::open_fresh(&self.host, handoff)?;
                wire::reply(stream, Ok(self.status(false)))
            }
            Request::Live(session, query) => super::live::respond(
                stream,
                self.status(false),
                &self.host,
                &self.storage,
                session,
                query,
            ),
            Request::Status => {
                let gate = smol::block_on(self.host.holder_status(false, false))
                    .ok_or_eyre("Session host is stopping")?;
                wire::reply(stream, Ok(self.status(gate.busy)))
            }
            Request::Load(session) => {
                ensure!(
                    self.owner.session.get().is_none(),
                    "Session host already in use"
                );
                let cwd = SessionDatabase::open(&self.storage)?
                    .local_session_cwd(session)?
                    .ok_or_eyre("No saved local session with that ID")?
                    .into();
                smol::block_on(
                    self.host
                        .open_native(Open::Load { session, cwd }, TabParams::default()),
                )
                .map_err(|error| color_eyre::Report::msg(error_text(&error)))?;
                wire::reply(stream, Ok(self.status(false)))
            }
            Request::Chat {
                max_line,
                controller,
            } => {
                wire::reply(stream, Ok(self.status(false)))?;
                let input = BufReader::new(Async::new(stream.try_clone()?)?);
                let output = Async::new(stream.try_clone()?)?;
                self.host
                    .connect_for(input, output, max_line, controller, None);
                Ok(())
            }
            Request::Native {
                session,
                controller,
                read_only,
            } => {
                let attached = smol::block_on(
                    self.host
                        .open_native(Open::Running { session }, TabParams::default()),
                )
                .map_err(|error| color_eyre::Report::msg(error_text(&error)))?;
                let link = NativeLink::admit(attached, None, read_only)
                    .map_err(color_eyre::Report::msg)?;
                wire::reply(stream, Ok(self.status(false)))?;
                let input = Box::new(BufReader::new(Async::new(stream.try_clone()?)?));
                let output = Box::new(Async::new(stream.try_clone()?)?);
                let controllers = self.controllers.clone();
                smol::spawn(
                    async move { link.serve(&controllers, controller, input, output).await },
                )
                .detach();
                Ok(())
            }
            Request::Watch => {
                wire::reply(stream, Ok(self.status(false)))?;
                let mut activity = self.activity.clone();
                let mut writer = Async::new(stream.try_clone()?)?;
                let reader = Async::new(stream.try_clone()?)?;
                smol::spawn(async move {
                    let send = async {
                        loop {
                            let message = activity.borrow_and_update().clone();
                            if let Some(message) = message {
                                writer.write_all(&wire::frame(&message)?).await?;
                            }
                            activity.changed().await.context("Activity ended")?;
                        }
                    };
                    let closed = async {
                        let _ = reader.readable().await;
                        Ok::<_, color_eyre::Report>(())
                    };
                    let _ = future::or(send, closed).await;
                })
                .detach();
                Ok(())
            }
            Request::Stop { .. } => unreachable!(),
        }
    }
}
