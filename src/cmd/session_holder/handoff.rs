//! The forks and fresh plan sessions a session host's session starts. A host runs only the
//! session it opened, so it hands each new one to the running Serve, which starts it in a host
//! of its own with Serve's executable and arguments.

use std::fs;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;

use caudra_acp::AcpHost;
use caudra_acp::native::{HostPlanHandoff, Resolving};
use caudra_agent::session::control::{ForkedSession, HostImplemented, PlanImplementation};
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::{AgentInput, AgentMode};
use caudra_providers::ThinkingConfig;
use caudra_storage::atomic_write_permissions;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::PermissionMode;
use color_eyre::Result;
use color_eyre::eyre::{OptionExt, Report, WrapErr, bail};
use serde::{Deserialize, Serialize};

use super::wire::{self, Request, Status, ask};
use super::{Holders, operation, transport};
use crate::cmd::acp::ForkHost;

/// Names the socket of the running Serve's handoffs, in the session hosts' directory.
const SERVE_FILE: &str = "handoffs";
const PRIVATE_FILE: u32 = 0o600;
const NO_HOST: &str = "Caudra Serve did not start a host for the new session. Is it running?";
const NOT_A_HANDOFF: &str = "Serve takes only new sessions a session host hands off";
const NOT_FRESH: &str = "A session host opens only the fresh plan session Serve hands it";
const NO_SESSION: &str = "The new session host opened no session";

/// A new session a session host hands to Serve, which starts it in a host of its own.
#[derive(Serialize, Deserialize)]
pub(super) enum Handoff {
    /// A saved fork whose lease the host that wrote it let go of.
    Fork(SessionId),
    /// A fresh session that implements a plan, which the new host opens itself.
    Implement(Fresh),
}

/// A plan's fresh session, as a host across a socket opens it.
#[derive(Serialize, Deserialize)]
pub(super) struct Fresh {
    cwd: PathBuf,
    space: SpaceId,
    target: PlanTarget,
    header: String,
    content: String,
    max_permission_mode: Option<PermissionMode>,
}

/// The run carries nothing of its source's input beyond the plan: the implementing input has
/// no attachments, and the new session's own settings pick its reasoning.
impl From<HostPlanHandoff> for Fresh {
    fn from(handoff: HostPlanHandoff) -> Self {
        let PlanImplementation {
            target,
            content,
            header,
        } = handoff.plan;
        Self {
            cwd: handoff.cwd,
            space: handoff.space,
            target,
            header,
            content,
            max_permission_mode: handoff.max_permission_mode,
        }
    }
}

/// Opens on the plan in Build, as a native client's Clear and implement does.
impl From<Fresh> for HostPlanHandoff {
    fn from(fresh: Fresh) -> Self {
        let Fresh {
            cwd,
            space,
            target,
            header,
            content,
            max_permission_mode,
        } = fresh;
        let input = AgentInput {
            message: format!("{header}\n\n{content}"),
            paste_ranges: Vec::new(),
            message_id: None,
            mode: AgentMode::Build,
            plan: Some(target.clone()),
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: None,
            resume: false,
        };
        Self {
            input,
            plan: PlanImplementation {
                target,
                content,
                header,
            },
            cwd,
            space,
            max_permission_mode,
        }
    }
}

/// Hands each fork and plan a session host's session starts to Serve, never to the host itself,
/// which runs one session only.
pub(super) struct ServeForks {
    dir: PathBuf,
}

impl ServeForks {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl ForkHost for ServeForks {
    fn run(&self, fork: ForkedSession) -> Resolving<SessionId> {
        let ForkedSession { session, lease, .. } = fork;
        drop(lease);
        let id = session.id;
        let dir = self.dir.clone();
        Box::pin(async move {
            smol::unblock(move || to_serve(&dir, Handoff::Fork(id)))
                .await
                .map_err(|error| {
                    format!(
                        "Saved the fork as session {id}, but {error:#}. Start its host to open it."
                    )
                })
        })
    }

    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
        let fresh = Fresh::from(handoff);
        let dir = self.dir.clone();
        Box::pin(async move {
            let session = smol::unblock(move || to_serve(&dir, Handoff::Implement(fresh)))
                .await
                .map_err(|error| format!("{error:#}"))?;
            Ok(HostImplemented {
                session,
                warning: None,
            })
        })
    }
}

/// Asks the running Serve to start `handoff` in a new host, and answers the session it opened.
fn to_serve(dir: &Path, handoff: Handoff) -> Result<SessionId> {
    let generation = fs::read_to_string(dir.join(SERVE_FILE)).wrap_err(NO_HOST)?;
    let (status, _) = ask(dir, generation.trim(), Request::Handoff(handoff)).wrap_err(NO_HOST)?;
    status.session.ok_or_eyre(NO_SESSION)
}

/// Opens the fresh plan session Serve handed this host. The host refuses it once it runs a
/// session, as it refuses any second one.
pub(super) fn open_fresh(host: &AcpHost, handoff: Handoff) -> Result<()> {
    let Handoff::Implement(fresh) = handoff else {
        bail!(NOT_FRESH);
    };
    smol::block_on(host.fork_runner().implement(fresh.into()))
        .map(drop)
        .map_err(Report::msg)
}

impl Holders {
    /// Takes the new sessions running hosts hand off, each into a host this Serve starts, on a
    /// socket the hosts find through [`SERVE_FILE`].
    pub(super) fn take_handoffs(&self) -> Result<()> {
        let file = self.dir.join(SERVE_FILE);
        if let Ok(previous) = fs::read_to_string(&file) {
            transport::remove(&self.dir, previous.trim());
        }
        let generation = transport::new_generation();
        let listener = transport::listen(&self.dir, &generation)?;
        atomic_write_permissions(&file, generation.as_bytes(), PRIVATE_FILE)?;
        let holders = self.clone();
        thread::Builder::new()
            .name("session-handoffs".into())
            .spawn(move || holders.serve_handoffs(&listener, &generation))?;
        Ok(())
    }

    fn serve_handoffs(&self, listener: &UnixListener, generation: &str) {
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(error) => {
                    tracing::warn!(%error, "Could not accept a session handoff");
                    continue;
                }
            };
            let holders = self.clone();
            let generation = generation.to_owned();
            thread::spawn(move || holders.answer_handoff(&stream, &generation));
        }
    }

    fn answer_handoff(&self, stream: &UnixStream, generation: &str) {
        let Ok(request) = wire::accept(stream, generation) else {
            return;
        };
        let started = match request {
            Request::Handoff(handoff) => self.start_handoff(handoff),
            _ => Err(Report::msg(NOT_A_HANDOFF)),
        };
        if let Err(error) = &started {
            tracing::warn!(error = %format!("{error:#}"), "Could not start a handed-off session");
        }
        let _ = wire::reply(stream, started.map_err(|error| format!("{error:#}")));
    }

    fn start_handoff(&self, handoff: Handoff) -> Result<Status> {
        let _admission = self.admission()?;
        match handoff {
            Handoff::Fork(session) => {
                let _guard = operation(&self.dir, session)?;
                let generation = self.start(session)?;
                Ok(ask(&self.dir, &generation, Request::Status)?.0)
            }
            Handoff::Implement(fresh) => {
                let generation = transport::launch(&self.dir)?;
                let (status, _) = ask(
                    &self.dir,
                    &generation,
                    Request::Handoff(Handoff::Implement(fresh)),
                )?;
                self.follow(generation);
                Ok(status)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_acp::native::HostPlanHandoff;
    use caudra_agent::AgentMode;
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::PermissionMode;

    use super::{Fresh, Handoff};

    const CWD: &str = "/work/project";
    const PLAN: &str = "/state/plans/plan.md";
    const HEADER: &str = "Implement the plan at /state/plans/plan.md";
    const CONTENT: &str = "1. Do the thing";

    #[test]
    fn a_handed_off_plan_opens_on_the_same_run() {
        let space = SpaceId::generate();
        let fresh = Fresh {
            cwd: PathBuf::from(CWD),
            space,
            target: PlanTarget::Local(PathBuf::from(PLAN)),
            header: HEADER.to_owned(),
            content: CONTENT.to_owned(),
            max_permission_mode: Some(PermissionMode::Ask),
        };
        let sent = serde_json::to_vec(&Handoff::Implement(fresh)).unwrap();
        let Handoff::Implement(received) = serde_json::from_slice(&sent).unwrap() else {
            unreachable!();
        };
        let handoff = HostPlanHandoff::from(received);
        let target = PlanTarget::Local(PathBuf::from(PLAN));
        assert_eq!(handoff.input.message, format!("{HEADER}\n\n{CONTENT}"));
        assert!(matches!(handoff.input.mode, AgentMode::Build));
        assert_eq!(handoff.input.plan.as_ref(), Some(&target));
        assert_eq!(handoff.plan.target, target);
        assert_eq!(handoff.cwd, PathBuf::from(CWD));
        assert_eq!(handoff.space, space);
        assert_eq!(handoff.max_permission_mode, Some(PermissionMode::Ask));
    }
}
