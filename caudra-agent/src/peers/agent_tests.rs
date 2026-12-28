use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use caudra_config::spaces::SpaceContext;
use caudra_config::{InboundPolicy, MessagingConfig};
use caudra_providers::{HistoryItem, PeerAudience, expand_message};
use caudra_storage::id::{AgentId, SessionId};
use caudra_storage::mail_journal::{DIGEST_BYTES, JournalStatus, MailJournal};
use caudra_storage::sessions::PermissionMode;
use tempfile::TempDir;
use test_case::test_case;

use super::hub::MAIL_RETENTION;
use super::mail::{MailSettlement, SettlementToken};
use super::tests::{descriptor, directory};
use super::{
    Delivery, IDENTITY_REUSED, INVALID_AGENT, INVALID_HANDLE, PeerAgent, PeerDecision,
    PeerDescriptor, PeerHost, PeerSession, REJECTED, Route, STATUS_HELD, STATUS_QUEUED,
    STATUS_REFUSED, Sender, WireMode, lock, parse_handle_address, token, wall_ms,
};

const TEXT: &str = "Run the nightly suite and report what failed";
const MESSAGE_ID: &str = "pmsg_brisk-calm-otter";
const SENDER_NAME: &str = "deployer";
const NONCE: &str = "settlement-nonce";
const QUEUE_ROW: i64 = 7;
const DIGEST: [u8; DIGEST_BYTES] = [3; DIGEST_BYTES];
const OTHER_DIGEST: [u8; DIGEST_BYTES] = [4; DIGEST_BYTES];
const PLAIN_HANDLE: &str = "peer_ci-watcher";
const PLAIN_ADDRESS: &str = "@peer_ci-watcher";
const BARE_ADDRESS: &str = "@ci-watcher";
const QUALIFIED_HANDLE: &str = "peer_ci-watcher#agt_01h455vb4pex5vsknk084sn02q";
const QUALIFIED_ADDRESS: &str = "@peer_ci-watcher#agt_01h455vb4pex5vsknk084sn02q";
const EMPTY_AGENT: &str = "@peer_ci-watcher#agt_";
const UPPERCASE_AGENT: &str = "@peer_ci-watcher#agt_01H455VB4PEX5VSKNK084SN02Q";
const SESSION_FOR_AGENT: &str = "@peer_ci-watcher#ses_01h455vb4pex5vsknk084sn02q";
const MALFORMED_NAME: &str = "@CI_Watcher#agt_01h455vb4pex5vsknk084sn02q";

/// One agent's receiving side, restarted over the same state as a crashed
/// process would be.
struct Receiver {
    directory: TempDir,
    agent: AgentId,
    sender: Route,
    session: SessionId,
    inbound: InboundPolicy,
    /// When the sender sent the mail, which its hub keeps with it.
    issued_ms: u64,
}

impl Receiver {
    fn new(inbound: InboundPolicy) -> Self {
        Self {
            directory: directory(),
            agent: AgentId::generate(),
            sender: Route {
                host: token().unwrap(),
                session: SessionId::generate(),
                generation: token().unwrap(),
            },
            session: SessionId::generate(),
            inbound,
            issued_ms: wall_ms(),
        }
    }

    /// A fresh process holding the agent's conversation, after
    /// [`PeerSession::restore_admitted`].
    fn start(&self) -> (PeerHost, PeerSession) {
        self.start_under(self.inbound.clone())
    }

    fn start_under(&self, inbound: InboundPolicy) -> (PeerHost, PeerSession) {
        let host = PeerHost::unlinked_in(
            self.directory.path().to_owned(),
            Arc::new(AtomicUsize::new(0)),
        )
        .unwrap();
        let session = host
            .register_in(
                self.descriptor(inbound),
                &MessagingConfig::default(),
                None,
                Some(&PeerAgent {
                    id: self.agent,
                    alias: None,
                    inbound: None,
                }),
                None,
                SpaceContext::detached(),
            )
            .unwrap();
        smol::block_on(session.restore_admitted()).unwrap();
        (host, session)
    }

    fn descriptor(&self, inbound: InboundPolicy) -> PeerDescriptor {
        PeerDescriptor {
            session_id: self.session,
            ..descriptor(self.directory.path(), inbound)
        }
    }

    fn delivery(&self, session: &PeerSession) -> Delivery {
        Delivery {
            message_id: MESSAGE_ID.into(),
            issued_ms: self.issued_ms,
            target: session.0.route.target(),
            text: TEXT.into(),
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Direct,
            sender: Sender {
                route: self.sender.clone(),
                name: SENDER_NAME.into(),
                handle: None,
                canonical_cwd: self.directory.path().canonicalize().ok(),
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: false,
                hook: None,
                node: None,
                ingress_token: None,
                viewer: None,
                external_hold: false,
            },
            cause: None,
            chain: None,
            commission: None,
            thread: None,
            quiet: false,
        }
    }

    fn settlement(&self, digest: [u8; DIGEST_BYTES]) -> MailSettlement {
        MailSettlement {
            token: SettlementToken {
                row: QUEUE_ROW,
                agent: self.agent,
                nonce: NONCE.into(),
            },
            sender_route: self.sender.target(),
            message_id: MESSAGE_ID.into(),
            digest,
        }
    }

    /// Hands `session` the hub-queued mail, as its hub delivers it again
    /// until the agent settles it.
    fn deliver(
        &self,
        host: &PeerHost,
        session: &PeerSession,
        digest: [u8; DIGEST_BYTES],
    ) -> (String, Option<String>) {
        let receipt = host
            .0
            .accept(
                self.delivery(session),
                Some(self.issued_ms + MAIL_RETENTION.as_millis() as u64),
                Some(self.settlement(digest)),
            )
            .unwrap();
        (receipt.status, receipt.reason)
    }

    fn journal(&self) -> MailJournal {
        MailJournal::open(&PeerHost::test_state(self.directory.path())).unwrap()
    }

    fn kept(&self) -> usize {
        self.journal().held(&self.agent).unwrap().len()
    }

    fn journal_owes(&self) -> usize {
        self.journal().owed(&self.agent).unwrap().len()
    }

    fn status(&self) -> Option<JournalStatus> {
        self.journal()
            .lookup(&self.agent, &self.sender.target(), MESSAGE_ID)
            .unwrap()
            .map(|record| record.status)
    }

    /// Waits until the host's settlements say `done`, which each kept
    /// envelope and each owed settlement wakes.
    fn until(&self, host: &PeerHost, done: impl Fn() -> bool) {
        smol::block_on(async {
            loop {
                let changed = host.0.settlements.changed.listen();
                if done() {
                    return;
                }
                changed.await;
            }
        });
    }

    /// Takes the admitted mail into a turn whose save journals it, as the
    /// session writer's save does, and answers that save's history.
    fn save_turn(&self, session: &PeerSession) -> Vec<HistoryItem> {
        let claim = session.claim().unwrap();
        let saved = expand_message(&claim.messages()[0], None);
        claim.stage();
        let mut journal = self.journal();
        for entry in session.journal(&saved) {
            journal.record(&entry).unwrap();
        }
        saved
    }
}

fn inbox_len(session: &PeerSession) -> usize {
    lock(&session.0.state).inbox.len()
}

#[test]
fn mail_admitted_before_a_crash_is_admitted_again_and_taken_once() {
    let receiver = Receiver::new(InboundPolicy::Auto);
    let (host, session) = receiver.start();
    assert_eq!(receiver.deliver(&host, &session, DIGEST).0, STATUS_QUEUED);
    receiver.until(&host, || receiver.kept() == 1);
    drop((session, host));

    let (host, session) = receiver.start();
    assert_eq!(inbox_len(&session), 1);
    assert_eq!(receiver.deliver(&host, &session, DIGEST).0, STATUS_QUEUED);
    assert_eq!(inbox_len(&session), 1);
    let claim = session.claim().unwrap();
    assert_eq!(claim.messages().len(), 1);
}

#[test_case(DIGEST, STATUS_QUEUED, None; "same_mail_settled_again")]
#[test_case(OTHER_DIGEST, STATUS_REFUSED, Some(IDENTITY_REUSED); "reused_identity_refused")]
fn mail_saved_before_a_crash_is_answered_from_the_journal(
    digest: [u8; DIGEST_BYTES],
    status: &str,
    reason: Option<&str>,
) {
    let receiver = Receiver::new(InboundPolicy::Auto);
    let (host, session) = receiver.start();
    receiver.deliver(&host, &session, DIGEST);
    receiver.until(&host, || receiver.kept() == 1);
    receiver.save_turn(&session);
    drop((session, host));

    let (host, session) = receiver.start();
    assert_eq!(receiver.kept(), 0);
    assert_eq!(inbox_len(&session), 0);
    assert_eq!(host.0.settlements.owed(receiver.agent), 1);
    assert_eq!(
        receiver.deliver(&host, &session, digest),
        (status.to_owned(), reason.map(str::to_owned))
    );
    assert_eq!(inbox_len(&session), 0);
    assert_eq!(receiver.status(), Some(JournalStatus::Delivered));
    receiver.until(&host, || host.0.settlements.owed(receiver.agent) == 1);
    assert_eq!(receiver.journal_owes(), 1);
}

#[test]
fn a_checkpointed_save_owes_the_hub_its_settlement() {
    let receiver = Receiver::new(InboundPolicy::Auto);
    let (host, session) = receiver.start();
    receiver.deliver(&host, &session, DIGEST);
    receiver.until(&host, || receiver.kept() == 1);
    let saved = receiver.save_turn(&session);
    assert_eq!(host.0.settlements.owed(receiver.agent), 0);
    session.checkpoint(&saved, &session.journal(&saved));
    assert_eq!(inbox_len(&session), 0);
    assert_eq!(host.0.settlements.owed(receiver.agent), 1);
    assert_eq!(receiver.journal_owes(), 1);
}

#[test_case(PeerDecision::Approve; "approved")]
#[test_case(PeerDecision::Reject; "rejected")]
fn held_mail_survives_a_restart_and_is_decided_after_it(decision: PeerDecision) {
    let receiver = Receiver::new(InboundPolicy::Hold);
    let (host, session) = receiver.start();
    assert_eq!(receiver.deliver(&host, &session, DIGEST).0, STATUS_HELD);
    receiver.until(&host, || receiver.kept() == 1);
    drop((session, host));

    let (host, session) = receiver.start();
    assert_eq!(session.held_count(), 1);
    let message_id = session.inbox_snapshot().unwrap().messages[0]
        .message_id
        .clone();
    let review = session.review_held(&message_id).unwrap();
    let rejected = decision == PeerDecision::Reject;
    session.decide_held(&review.token, decision).unwrap();
    assert_eq!(session.held_count(), 0);
    if rejected {
        receiver.until(&host, || host.0.settlements.owed(receiver.agent) == 1);
        assert_eq!(receiver.status(), Some(JournalStatus::Refused));
        assert_eq!(receiver.kept(), 0);
        assert_eq!(
            receiver.deliver(&host, &session, DIGEST),
            (STATUS_REFUSED.to_owned(), Some(REJECTED.to_owned()))
        );
    } else {
        assert_eq!(session.claim().unwrap().messages().len(), 1);
        assert_eq!(receiver.kept(), 1);
    }
}

#[test_case(InboundPolicy::Auto, 0; "admitted_under_a_looser_policy")]
#[test_case(InboundPolicy::Hold, 1; "held_again_under_the_same_policy")]
fn kept_mail_is_admitted_again_under_the_policy_in_force(after: InboundPolicy, held: usize) {
    let receiver = Receiver::new(InboundPolicy::Hold);
    let (host, session) = receiver.start();
    receiver.deliver(&host, &session, DIGEST);
    receiver.until(&host, || receiver.kept() == 1);
    drop((session, host));

    let (_host, session) = receiver.start_under(after);
    assert_eq!(session.held_count(), held);
    assert_eq!(inbox_len(&session), 1);
}

#[test_case(PLAIN_ADDRESS, PLAIN_HANDLE; "plain_name")]
#[test_case(PLAIN_HANDLE, PLAIN_HANDLE; "name_without_its_at")]
#[test_case(BARE_ADDRESS, PLAIN_HANDLE; "name_without_its_prefix")]
#[test_case(QUALIFIED_ADDRESS, QUALIFIED_HANDLE; "name_qualified_by_its_agent")]
fn a_messaging_address_parses_to_its_canonical_spelling(address: &str, parsed: &str) {
    assert_eq!(parse_handle_address(address), Ok(parsed.to_owned()));
}

#[test_case(EMPTY_AGENT, INVALID_AGENT; "empty_agent_id")]
#[test_case(UPPERCASE_AGENT, INVALID_AGENT; "uppercase_agent_id")]
#[test_case(SESSION_FOR_AGENT, INVALID_AGENT; "id_of_another_kind")]
#[test_case(MALFORMED_NAME, INVALID_HANDLE; "malformed_name")]
fn a_malformed_qualified_address_is_refused(address: &str, error: &str) {
    assert_eq!(parse_handle_address(address), Err(error.to_owned()));
}

#[test]
fn an_agent_session_reports_its_agent() {
    let receiver = Receiver::new(InboundPolicy::Auto);
    let (_host, session) = receiver.start();
    assert_eq!(
        session.inbox_snapshot().unwrap().agent,
        Some(receiver.agent)
    );
}
