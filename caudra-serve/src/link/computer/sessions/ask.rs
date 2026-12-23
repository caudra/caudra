//! Turns that start from inside a computer. The guest only asks: the hub checks that the owner
//! lets this computer start sessions, then runs the turn as if the owner had started it. Calls
//! that need permission wait for the owner on the hub, never for the one who asked.

use std::sync::Arc;

use caudra_agent::computer::Access;
use caudra_link::control::{read_json, write_json};
use caudra_link::{Channel, ChannelKind, CloseCode, LinkError, Responder, Result};
use caudra_storage::id::SessionId;
use futures_lite::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, split};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::live::{Asked, Choice, TurnKey, TurnStatus, TurnView};
use super::turn::{DELIVER, MAX_PROMPT_FRAME};
use super::{ComputerPermit, EXCHANGE, LinkHub, MAX_FRAME};
use crate::computers::ComputerService;

pub(super) const MAX_ASKS: usize = 4;
const MAX_ASK_FRAME: usize = MAX_PROMPT_FRAME + MAX_FRAME;
const MAX_REPLY_FRAME: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Place {
    /// A new session in this folder of the workspace.
    Directory(String),
    Session(SessionId),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestAsk {
    place: Place,
    /// The first model the owner chose when absent.
    model: Option<String>,
    access: Access,
    prompt: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Refused { message: String },
    Turn { view: TurnView },
}

impl LinkHub {
    /// Answers what the computer behind `permit` asks for, until its link ends.
    pub(in crate::link::computer) async fn answer_asks(
        self: &Arc<Self>,
        service: Option<&Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
    ) -> Result<()> {
        let link = &permit.connection()?.link;
        let mut asks = JoinSet::new();
        loop {
            let (header, responder) = tokio::select! {
                biased;
                _ = asks.join_next(), if !asks.is_empty() => continue,
                opened = link.accept() => opened?,
            };
            if asks.len() >= MAX_ASKS || header.kind != ChannelKind::ComputerSession.as_str() {
                let _ = responder.refuse(CloseCode::PolicyDenied);
                continue;
            }
            let hub = Arc::clone(self);
            let service = service.cloned();
            let permit = Arc::clone(permit);
            asks.spawn(async move { hub.answer_ask(service, &permit, responder).await });
        }
    }

    async fn answer_ask(
        self: Arc<Self>,
        service: Option<Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
        responder: Responder,
    ) {
        let Ok(mut channel) = responder.accept().await else {
            return;
        };
        match self.run_ask(service, permit, &mut channel).await {
            Ok(()) => {
                let _ = channel.close().await;
            }
            Err(error) => {
                let _ = channel.abort(error.close_code());
            }
        }
    }

    async fn run_ask(
        self: &Arc<Self>,
        service: Option<Arc<ComputerService>>,
        permit: &Arc<ComputerPermit>,
        channel: &mut Channel,
    ) -> Result<()> {
        let GuestAsk {
            place,
            model,
            access,
            prompt,
        } = timeout(EXCHANGE, read_json(channel, MAX_ASK_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let (session, directory) = match place {
            Place::Directory(directory) => (SessionId::generate(), Some(directory)),
            Place::Session(session) => (session, None),
        };
        let binding = permit.binding();
        let key = TurnKey {
            host: binding.host,
            id: binding.computer,
            session,
        };
        let asked = Asked {
            key,
            directory,
            choice: Choice::Guest { model },
            retention: None,
            access,
            servers: Vec::new(),
            prompt,
        };
        let live = match self.start_turn(service, permit, asked).await {
            Ok(live) => live,
            Err(refusal) => {
                let message = refusal.to_string();
                return reply(channel, &Reply::Refused { message }).await;
            }
        };
        let (mut reader, mut writer) = split(channel);
        let told = async {
            let (mut after, mut seen) = (0, 0);
            loop {
                let view = live.watch(key, seen, after).await;
                (after, seen) = (view.next, view.revision);
                let ended = view.status != TurnStatus::Running;
                reply(&mut writer, &Reply::Turn { view }).await?;
                if ended {
                    return Ok(());
                }
            }
        };
        let left = async {
            let _ = reader.read(&mut [0]).await;
            Err(LinkError::Closed(CloseCode::Normal))
        };
        let result = tokio::select! {
            biased;
            told = told => told,
            left = left => left,
        };
        if result.is_err() {
            live.cancel();
        }
        result
    }
}

async fn reply(writer: &mut (impl AsyncWrite + Unpin), reply: &Reply) -> Result<()> {
    timeout(DELIVER, write_json(writer, reply, MAX_REPLY_FRAME))
        .await
        .map_err(|_| LinkError::Timeout)?
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::link) mod client {
    use std::collections::BTreeSet;
    use std::env;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};

    use caudra_agent::computer::{Access, TurnEnd, TurnEvent};
    use caudra_link::LinkError;
    use caudra_link::control::{read_json, write_json};
    use caudra_storage::id::SessionId;
    use caudra_terminal_host::alert::printable_text;
    use thiserror::Error;
    use tokio::net::UnixStream;
    use tokio::runtime::Builder;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    use super::{GuestAsk, MAX_ASK_FRAME, MAX_REPLY_FRAME, Place, Reply};
    use crate::link::computer::sessions::guest::{ASK_SOCKET, MANAGED_STATE, WORKSPACE};
    use crate::link::computer::sessions::live::{TurnStatus, TurnView};
    use crate::link::computer::sessions::turn::Refused;

    /// What a person inside a computer asks its agent to do.
    pub struct ComputerAsk {
        /// The session to continue, or a new one in `directory`.
        pub session: Option<SessionId>,
        /// The current directory when absent.
        pub directory: Option<PathBuf>,
        pub model: Option<String>,
        /// Whether the agent may ask the owner for calls that do more than read.
        pub changes: bool,
        pub prompt: String,
    }

    #[derive(Debug, Error)]
    pub enum AskError {
        #[error(
            "Caudra on your hub is not connected to this computer. This command works inside a computer that runs Caudra."
        )]
        Unlinked,
        #[error("Choose a folder inside {0}. Sessions can only work there.")]
        Outside(String),
        #[error("The connection to your hub ended before the answer was complete.")]
        Lost(#[from] LinkError),
        #[error("{0}")]
        Refused(String),
        #[error(transparent)]
        Io(#[from] io::Error),
    }

    /// Runs `ask` and prints the answer as it arrives. Returns whether the turn finished.
    pub fn ask_from_computer(ask: ComputerAsk) -> Result<bool, AskError> {
        let home = env::home_dir().ok_or(AskError::Unlinked)?;
        let place = match ask.session {
            Some(session) => Place::Session(session),
            None => {
                let directory = ask.directory.map_or_else(env::current_dir, Ok)?;
                Place::Directory(relative(&home, &directory)?)
            }
        };
        let ask = GuestAsk {
            place,
            model: ask.model,
            access: if ask.changes {
                Access::Ask
            } else {
                Access::ReadOnly
            },
            prompt: ask.prompt,
        };
        let socket = home.join(MANAGED_STATE).join(ASK_SOCKET);
        Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(converse(
                &socket,
                &ask,
                &mut io::stdout(),
                &mut io::stderr(),
            ))
    }

    fn relative(home: &Path, directory: &Path) -> Result<String, AskError> {
        let root = home.join(WORKSPACE);
        let outside = || AskError::Outside(root.display().to_string());
        let inside = directory.canonicalize()?;
        let inside = inside
            .strip_prefix(root.canonicalize().map_err(|_| outside())?)
            .map_err(|_| outside())?;
        match inside.to_str().ok_or_else(outside)? {
            "" => Ok(".".into()),
            inside => Ok(inside.into()),
        }
    }

    async fn converse(
        socket: &Path,
        ask: &GuestAsk,
        out: &mut impl Write,
        notes: &mut impl Write,
    ) -> Result<bool, AskError> {
        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|_| AskError::Unlinked)?
            .compat();
        write_json(&mut stream, ask, MAX_ASK_FRAME).await?;
        let mut screen = Screen {
            out,
            notes,
            waiting: BTreeSet::new(),
            open_line: false,
        };
        loop {
            match read_json(&mut stream, MAX_REPLY_FRAME).await? {
                Reply::Refused { message } => {
                    return Err(AskError::Refused(printable_text(&message)));
                }
                Reply::Turn { view } => {
                    if let Some(finished) = screen.show(&view)? {
                        return Ok(finished);
                    }
                }
            }
        }
    }

    struct Screen<'a, Out, Notes> {
        out: &'a mut Out,
        notes: &'a mut Notes,
        /// The calls it already said wait for the owner.
        waiting: BTreeSet<String>,
        open_line: bool,
    }

    impl<Out: Write, Notes: Write> Screen<'_, Out, Notes> {
        fn show(&mut self, view: &TurnView) -> io::Result<Option<bool>> {
            for event in &view.events {
                match event {
                    TurnEvent::Text { text } => {
                        let text = plain(text);
                        self.out.write_all(text.as_bytes())?;
                        self.out.flush()?;
                        if let Some(last) = text.chars().last() {
                            self.open_line = last != '\n';
                        }
                    }
                    TurnEvent::ToolStarted { name, .. } => self.note(&format!("Running {name}"))?,
                    TurnEvent::ToolFinished {
                        name, failed: true, ..
                    } => self.note(&format!("{name} failed"))?,
                    TurnEvent::Compacting => {
                        self.note("Summarizing the conversation so it fits the model")?;
                    }
                    TurnEvent::Truncated => {
                        self.note("Part of the answer was too long to show here")?;
                    }
                    TurnEvent::ToolFinished { .. }
                    | TurnEvent::Asked { .. }
                    | TurnEvent::Settled { .. } => (),
                }
            }
            for ask in &view.asks {
                if self.waiting.insert(ask.id.clone()) {
                    self.note(&format!(
                        "Waiting for you to allow {} on your hub",
                        ask.tool
                    ))?;
                }
            }
            let problem = match &view.status {
                TurnStatus::Running => return Ok(None),
                TurnStatus::Ended { end, .. } => match end {
                    TurnEnd::EndTurn => None,
                    TurnEnd::MaxTokens => Some("The answer reached the model's output limit"),
                    TurnEnd::MaxTurns => Some("The turn reached its limit of model requests"),
                    TurnEnd::Cancelled => Some("The turn was stopped"),
                    TurnEnd::Refusal => Some("The model refused to answer"),
                    TurnEnd::Failed { message } => Some(message.as_str()),
                },
                TurnStatus::Refused { reason } => Some(match reason {
                    Refused::Busy => "This computer is already running as many turns as it can",
                    Refused::Workspace => "That folder is not in this computer's workspace",
                    Refused::Mismatch => "This computer has no such session",
                    Refused::Exists
                    | Refused::Prompt
                    | Refused::Servers
                    | Refused::Cancelled
                    | Refused::Unavailable => "The turn could not start",
                }),
                TurnStatus::FundingChanged => {
                    Some("The turn stopped because this computer's model settings changed")
                }
                TurnStatus::Interrupted => Some("The connection to your hub was interrupted"),
            };
            if let Some(problem) = problem {
                self.note(problem)?;
            }
            if !matches!(view.status, TurnStatus::Refused { .. }) {
                self.note(&format!("To continue, use --session {}", view.turn.session))?;
            }
            Ok(Some(problem.is_none()))
        }

        fn note(&mut self, text: &str) -> io::Result<()> {
            if self.open_line {
                self.out.write_all(b"\n")?;
                self.out.flush()?;
                self.open_line = false;
            }
            writeln!(self.notes, "{}", plain(text))
        }
    }

    /// What a model wrote, without the control characters a terminal acts on.
    fn plain(text: &str) -> String {
        text.chars()
            .filter(|&c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect()
    }

    #[cfg(test)]
    pub(in crate::link::computer::sessions) mod tests {
        use std::fs;
        use std::os::unix::fs::symlink;
        use std::path::Path;

        use super::{Access, AskError, GuestAsk, Place, SessionId, WORKSPACE, converse, relative};
        use crate::test_server::private_dir;

        /// Asks over `socket` as the command does, and returns whether the turn finished with
        /// what it printed.
        pub(in crate::link::computer::sessions) async fn ask(
            socket: &Path,
            session: Option<SessionId>,
            model: Option<&str>,
            prompt: &str,
        ) -> Result<(bool, String, String), AskError> {
            let ask = GuestAsk {
                place: session.map_or_else(|| Place::Directory(".".into()), Place::Session),
                model: model.map(Into::into),
                access: Access::ReadOnly,
                prompt: prompt.into(),
            };
            let (mut out, mut notes) = (Vec::new(), Vec::new());
            let finished = converse(socket, &ask, &mut out, &mut notes).await?;
            let text = |bytes| String::from_utf8(bytes).unwrap();
            Ok((finished, text(out), text(notes)))
        }

        #[test]
        fn a_folder_is_named_from_the_workspace_and_never_outside_it() {
            let home = private_dir();
            let home = home.path().canonicalize().unwrap();
            let root = home.join(WORKSPACE);
            let nested = root.join("repo/src");
            fs::create_dir_all(&nested).unwrap();
            symlink(&home, root.join("out")).unwrap();
            assert_eq!(relative(&home, &root).unwrap(), ".");
            assert_eq!(relative(&home, &nested).unwrap(), "repo/src");
            for outside in [home.clone(), root.join("out")] {
                assert!(matches!(
                    relative(&home, &outside),
                    Err(AskError::Outside(_))
                ));
            }
        }
    }
}

#[cfg(test)]
mod recorded {
    use super::{GuestAsk, Reply};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn asks_stay_as_recorded() {
        assert_recorded::<GuestAsk>("ask::GuestAsk");
        assert_recorded::<Reply>("ask::Reply");
    }
}
