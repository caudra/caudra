//! A real hook runtime in a temporary directory, for tests beyond the runtime's own: a saved
//! session, the specs a test registers, and a fake clock. Its peers are a [`FakeMessaging`], and a
//! [`FakePeer`] makes the messages it offers the observer.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caudra_config::{FeatureFlags, HooksConfig};
use caudra_hooks::event::{SessionStatus, SessionView, WorkView};
use caudra_hooks::request::{HookRequest, HookResponse};
use caudra_hooks::snapshot::{ArmOrigin, HookSnapshot, HookState};
use caudra_hooks::spec::HookSpec;
use caudra_hooks::untrusted::Untrusted;
use caudra_providers::history::expand_message;
use caudra_providers::{Message, PeerAudience};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use serde_json::json;
use tempfile::TempDir;

use super::clock::{Clock, FakeClock};
use super::entry::Frontend;
use super::handle::HookHandle;
use super::manager::{HookRuntime, RuntimeDeps};
use super::messaging::{Messaging, MessagingFuture, ReleaseError};
use crate::StoredSession;
use crate::peers::{
    HistoryVersion, MessageKey, ObservedMessage, ObservedSender, PeerSession, STATUS_QUEUED,
    SendFailure, SendFailureKind, SendOrigin, SendReceipt, StoredDelivery, WorkCursor, WorkItem,
};
use crate::test_gate::{Gates, Held};

pub const DESCRIPTION: &str = "Exercises the runtime";
const START_MS: i64 = 1_790_000_000_000;
const MILLIS_PER_SECOND: i64 = 1_000;
const MODEL: &str = "test/model";
const STATE_DIR: &str = "state";
const PROJECT_DIR: &str = "project";
const TITLE: &str = "Hook fixture";
const MODE: &str = "build";
const SPAWNS: &str = "the fixture's runtime must spawn";
const ARMS: &str = "the fixture's runtime must arm a registered spec";
const UNREGISTERED: &str = "the test must register a spec under the name it arms";
const EVENTS_CLOSED: &str = "the runtime's events must stay open while a test waits on them";
const PEER_TOKEN: &str = "0123456789abcdef0123456789abcdef";
const PEER_TITLE: &str = "Lead";
const PEER_MODE: &str = "build";
const PEER_PERMISSION: &str = "ask";
const DELIVERY_SHAPE: &str = "a fake delivery must read as the peers runtime stores one";
pub const RELEASE_REFUSED: &str = "the session is closed";
const NO_PUBLISHER: &str = "the fake session published no work";

static BOOT_GATES: Gates = Gates::new();

/// Holds the next boot of the session's hook runtime before it arms anything, until
/// dropped. Runtimes of other sessions boot as usual.
pub struct BootHold(Held);

impl BootHold {
    pub fn of(session_id: SessionId) -> Self {
        Self(BOOT_GATES.hold(session_id))
    }

    /// Whether the held runtime reached its boot within `timeout`.
    pub fn entered(&self, timeout: Duration) -> bool {
        self.0.entered(timeout)
    }
}

/// Waits while a [`BootHold`] holds the boot of `session_id`'s runtime.
pub(super) async fn held_boot(session_id: SessionId) {
    BOOT_GATES.pass(session_id).await;
}

/// What the runtime asked of its session's peers, in the order it asked.
#[derive(Debug, Clone, PartialEq)]
pub enum MessagingCall {
    Send {
        origin: SendOrigin,
        target: String,
        text: String,
        reply_to: Option<MessageKey>,
        request_id: String,
    },
    Settle {
        key: MessageKey,
        hook: String,
    },
    GiveBack(MessageKey),
    Release(String),
    HistoryVersion,
    WorkCursor,
    PublishedWorkSince {
        after: WorkCursor,
        limit: usize,
    },
}

/// How a [`FakeMessaging`] answers. A receipt's message id is the request id it answers.
#[derive(Debug, Clone)]
pub struct Answers {
    /// The status of every send's receipt.
    pub status: &'static str,
    /// Fails every send instead.
    pub failure: Option<(SendFailureKind, &'static str)>,
    pub settles: bool,
    /// Refuses the releases it gets once it closes, as a session that closes with releases in
    /// flight does.
    pub refuses: bool,
    /// Holds each settle, and with it the runtime's actor, until the test sends on the gate.
    pub gate: Option<flume::Receiver<()>>,
}

impl Default for Answers {
    fn default() -> Self {
        Self {
            status: STATUS_QUEUED,
            failure: None,
            settles: true,
            refuses: false,
            gate: None,
        }
    }
}

/// A session's peers that record every call the runtime makes and answer as [`Answers`] say,
/// and the work queries from the history of the session that published the work. It closes when
/// the runtime drops it.
pub struct FakeMessaging {
    calls: flume::Sender<MessagingCall>,
    answers: Answers,
    publisher: Option<PeerSession>,
    _open: flume::Sender<()>,
    closed: flume::Receiver<()>,
}

impl FakeMessaging {
    /// The fake, and the calls the runtime makes to it, in order. Its work queries fail.
    pub fn new(answers: Answers) -> (Arc<Self>, flume::Receiver<MessagingCall>) {
        Self::answering(answers, None)
    }

    /// A fake whose work queries `publisher` answers, as the session that published the work.
    pub fn publishing(publisher: PeerSession) -> (Arc<Self>, flume::Receiver<MessagingCall>) {
        Self::answering(Answers::default(), Some(publisher))
    }

    fn answering(
        answers: Answers,
        publisher: Option<PeerSession>,
    ) -> (Arc<Self>, flume::Receiver<MessagingCall>) {
        let (calls, made) = flume::unbounded();
        let (_open, closed) = flume::bounded(0);
        let messaging = Self {
            calls,
            answers,
            publisher,
            _open,
            closed,
        };
        (Arc::new(messaging), made)
    }

    fn publisher(&self) -> Result<PeerSession, String> {
        self.publisher
            .clone()
            .ok_or_else(|| NO_PUBLISHER.to_owned())
    }

    fn answer<T: Send + 'static>(&self, receipt: T) -> MessagingFuture<Result<T, SendFailure>> {
        let answer = match &self.answers.failure {
            Some((kind, reason)) => Err(SendFailure::new(kind.clone(), *reason)),
            None => Ok(receipt),
        };
        Box::pin(async move { answer })
    }
}

impl Messaging for FakeMessaging {
    fn send(
        &self,
        origin: SendOrigin,
        target: String,
        text: String,
        reply_to: Option<MessageKey>,
        request_id: String,
    ) -> MessagingFuture<Result<SendReceipt, SendFailure>> {
        let receipt = SendReceipt {
            status: self.answers.status.to_owned(),
            message_id: request_id.clone(),
            reason: None,
        };
        let _ = self.calls.send(MessagingCall::Send {
            origin,
            target,
            text,
            reply_to,
            request_id,
        });
        self.answer(receipt)
    }

    fn settle(&self, key: &MessageKey, hook: &str) -> bool {
        let _ = self.calls.send(MessagingCall::Settle {
            key: key.clone(),
            hook: hook.to_owned(),
        });
        if let Some(gate) = &self.answers.gate {
            let _ = gate.recv();
        }
        self.answers.settles
    }

    fn give_back(&self, key: &MessageKey) -> bool {
        let _ = self.calls.send(MessagingCall::GiveBack(key.clone()));
        true
    }

    fn offer_again(&self) {}

    fn release(&self, delivery: &str) -> MessagingFuture<Result<(), ReleaseError>> {
        let _ = self.calls.send(MessagingCall::Release(delivery.to_owned()));
        let (refuses, closed) = (self.answers.refuses, self.closed.clone());
        Box::pin(async move {
            if !refuses {
                return Ok(());
            }
            let _ = closed.recv_async().await;
            Err(ReleaseError::Refused(RELEASE_REFUSED.to_owned()))
        })
    }

    fn history_version(&self) -> MessagingFuture<Result<HistoryVersion, String>> {
        let _ = self.calls.send(MessagingCall::HistoryVersion);
        let publisher = self.publisher();
        Box::pin(async move { publisher?.history_version().await })
    }

    fn work_cursor(&self) -> MessagingFuture<Result<WorkCursor, String>> {
        let _ = self.calls.send(MessagingCall::WorkCursor);
        let publisher = self.publisher();
        Box::pin(async move { publisher?.work_cursor().await })
    }

    fn published_work_since(
        &self,
        after: WorkCursor,
        limit: usize,
    ) -> MessagingFuture<Result<Vec<(WorkCursor, WorkItem)>, String>> {
        let _ = self
            .calls
            .send(MessagingCall::PublishedWorkSince { after, limit });
        let publisher = self.publisher();
        Box::pin(async move { publisher?.published_work_since(after, limit).await })
    }
}

/// Another session messaging the fixture's: its messages as the fixture's session offers them
/// to an observer.
pub struct FakePeer {
    session: SessionId,
}

impl Default for FakePeer {
    fn default() -> Self {
        Self {
            session: SessionId::generate(),
        }
    }
}

impl FakePeer {
    /// Its direct message number `number` from `sender`, queued for the model unless `held`.
    pub fn message(
        &self,
        number: usize,
        sender: ObservedSender,
        text: &str,
        held: bool,
    ) -> ObservedMessage {
        let message_id = format!("{number:032x}");
        let delivery = json!({ "delivery": {
            "message_id": message_id,
            "issued_ms": 0,
            "target": self.route(),
            "sender": {
                "route": { "host": PEER_TOKEN, "session": self.session, "generation": PEER_TOKEN },
                "name": PEER_TITLE,
                "canonical_cwd": null,
                "mode": PEER_MODE,
                "permission_mode": PEER_PERMISSION,
            },
            "text": text,
            "reply_to": null,
        }});
        ObservedMessage {
            key: MessageKey {
                sender_route: self.route(),
                message_id,
            },
            audience: PeerAudience::Direct,
            sender,
            title: PEER_TITLE.to_owned(),
            cwd: None,
            text: text.to_owned(),
            reply_to: None,
            thread: None,
            held,
            catch_up: false,
            delivery: serde_json::from_value::<StoredDelivery>(delivery).expect(DELIVERY_SHAPE),
            commission: None,
        }
    }

    fn route(&self) -> String {
        format!("p1:{PEER_TOKEN}:{}:{PEER_TOKEN}", self.session)
    }
}

/// The delivery a release of `message` hands back, as the runtime stores it.
pub fn delivery(message: &ObservedMessage) -> String {
    serde_json::to_string(&message.delivery).expect(DELIVERY_SHAPE)
}

/// Saves `messages` into `session_id`, as the session does once a run took them, which takes
/// the deliveries they became out of the outbox in the same transaction.
pub fn save_messages(state_dir: &StateDir, session_id: SessionId, messages: &[Message]) {
    let mut session = StoredSession::load(session_id, state_dir).unwrap();
    let mut parent = session.messages().last().map(|item| item.id);
    for message in messages {
        for item in expand_message(message, parent) {
            parent = Some(item.id);
            session.push_message(item);
        }
    }
    session.save(state_dir).unwrap();
}

pub struct HookFixture {
    temp: TempDir,
    state_dir: StateDir,
    session: StoredSession,
    clock: Arc<FakeClock>,
    specs: Mutex<BTreeMap<String, HookSpec>>,
}

/// A saved session that registered nothing yet.
impl Default for HookFixture {
    fn default() -> Self {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join(PROJECT_DIR);
        fs::create_dir(&project).unwrap();
        let state_dir = StateDir::from_path(temp.path().join(STATE_DIR));
        let mut session = StoredSession::new(MODEL, &project.to_string_lossy());
        session.save(&state_dir).unwrap();
        Self {
            temp,
            state_dir,
            session,
            clock: FakeClock::new(START_MS),
            specs: Mutex::default(),
        }
    }
}

impl HookFixture {
    pub fn session_id(&self) -> SessionId {
        self.session.id
    }

    pub fn state_dir(&self) -> &StateDir {
        &self.state_dir
    }

    /// [`save_messages`] into the fixture's session.
    pub fn save_messages(&self, messages: &[Message]) {
        save_messages(&self.state_dir, self.session.id, messages);
    }

    /// The clock of every runtime the fixture spawns.
    pub fn clock(&self) -> &FakeClock {
        &self.clock
    }

    /// The session's working directory.
    pub fn project(&self) -> PathBuf {
        self.temp.path().join(PROJECT_DIR)
    }

    /// Registers, under `name`, a handler whose header names `name` and [`DESCRIPTION`] with
    /// `fields`, followed by `body` from line 2, and returns its spec.
    pub fn script(&self, name: &str, fields: &str, body: &str) -> HookSpec {
        self.register(
            name,
            HookSpec::source(format!(
                "export const meta = {{ name: \"{name}\", description: \"{DESCRIPTION}\", {fields} }};\n{body}"
            )),
        )
    }

    /// Registers `spec` under `name`, which [`Self::spawn`] and [`Self::arm`] arm.
    pub fn register(&self, name: &str, spec: HookSpec) -> HookSpec {
        self.specs
            .lock()
            .unwrap()
            .insert(name.to_owned(), spec.clone());
        spec
    }

    /// Another saved session in the same state directory.
    pub fn other_session(&self) -> SessionId {
        let mut other = StoredSession::new(MODEL, &self.project().to_string_lossy());
        other.save(&self.state_dir).unwrap();
        other.id
    }

    pub fn deps(&self, session_id: SessionId) -> RuntimeDeps {
        RuntimeDeps {
            state_dir: self.state_dir.clone(),
            session_id,
            cwd: self.project(),
            features: FeatureFlags::all(),
            frontend: Frontend::Tui,
            config: HooksConfig::default(),
            controls: None,
            facts: SessionView {
                id: session_id.to_string(),
                title: Untrusted::text(TITLE),
                name: None,
                mode: MODE.into(),
                status: SessionStatus::Idle,
                status_since: START_MS / MILLIS_PER_SECOND,
                goal: None,
                autopilot: None,
                cost: None,
                groups: Vec::new(),
                work: WorkView::default(),
            },
            clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
            rules: None,
        }
    }

    /// A booted runtime for the fixture's session that armed the registered `names`.
    pub async fn spawn(&self, names: &[&str]) -> HookRuntime {
        self.spawn_session(self.session.id, names).await
    }

    /// A booted runtime for `session_id` that armed the registered `names`.
    pub async fn spawn_session(&self, session_id: SessionId, names: &[&str]) -> HookRuntime {
        let runtime = HookRuntime::spawn(self.deps(session_id))
            .await
            .expect(SPAWNS);
        runtime.handle().booted().await;
        for name in names {
            self.arm(&runtime.handle(), name).await;
        }
        runtime
    }

    /// Arms the spec registered as `name` through `handle`, as a hooks request does.
    pub async fn arm(&self, handle: &HookHandle, name: &str) -> HookSnapshot {
        let spec = self
            .specs
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .expect(UNREGISTERED);
        let request = HookRequest::Arm {
            name: name.to_owned(),
            spec: Some(Box::new(spec)),
            args: None,
            origin: ArmOrigin::Manual,
        };
        match handle.request(request).await.expect(ARMS) {
            HookResponse::Hook(snapshot) => *snapshot,
            other => panic!("{ARMS}: {other:?}"),
        }
    }
}

/// Waits, without sleeping, until the mirror satisfies `ready`: the mirror changes before the
/// event that announces it.
pub async fn until(handle: &HookHandle, ready: impl Fn(&HookState) -> bool) {
    let events = handle.events();
    while !ready(&handle.state()) {
        events.recv_async().await.expect(EVENTS_CLOSED);
    }
}

#[cfg(test)]
mod tests {
    use caudra_hooks::snapshot::FiringStatus;
    use gix::ObjectId;
    use gix::actor::SignatureRef;

    use super::{HookFixture, fs, until};

    const NAME: &str = "git-probe";
    const TRIGGERS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const BODY: &str = r#"
        const comparison = await git_compare("main");
        if (comparison !== null && comparison.behind === 0) { skip("current"); }
        throw new Error("wrong repository");
    "#;
    const CURRENT: &str = "current";
    const AUTHOR: &str = "Hook test";
    const EMAIL: &str = "hook@example.com";
    const TIME: &str = "1700000000 +0000";
    const INITIAL: &str = "initial";

    #[test]
    fn git_probe_uses_session_repository_without_an_action() {
        crate::engine::run_in_process();
        smol::block_on(async {
            let fixture = HookFixture::default();
            let repo = gix::init(fixture.project()).unwrap();
            let signature = SignatureRef {
                name: AUTHOR.into(),
                email: EMAIL.into(),
                time: TIME,
            };
            let tree = repo
                .write_object(gix::objs::Tree::empty())
                .unwrap()
                .detach();
            repo.commit_as(
                signature,
                signature,
                "refs/heads/main",
                INITIAL,
                tree,
                Vec::<ObjectId>::new(),
            )
            .unwrap();
            fs::write(repo.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
            fixture.script(NAME, TRIGGERS, BODY);
            let runtime = fixture.spawn(&[NAME]).await;
            until(&runtime.handle(), |state| {
                state.recent.iter().any(|firing| {
                    matches!(firing.status, FiringStatus::Skipped | FiringStatus::Failed)
                })
            })
            .await;
            let state = runtime.handle().state();
            assert_eq!(state.recent.len(), 1);
            assert_eq!(state.recent[0].status, FiringStatus::Skipped);
            assert_eq!(state.recent[0].reason.as_deref(), Some(CURRENT));
            assert_eq!(state.recent[0].action_count, 0);
            runtime.shutdown().await;
        });
    }
}
