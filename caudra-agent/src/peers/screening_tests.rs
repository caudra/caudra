use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use caudra_config::decisions::FeatureMode;
use caudra_config::{InboundPolicy, MessagingConfig};
use caudra_providers::{PeerAudience, PeerScreening, PeerScreeningKind};
use caudra_storage::id::AgentId;
use caudra_storage::mail_journal::{DIGEST_BYTES, MailJournal};
use caudra_storage::sessions::StoredPeerControls;
use tempfile::TempDir;
use test_case::test_case;

use super::RequestIdentity;
use super::commission::OwnedCommission;
use super::hub::MAIL_RETENTION;
use super::mail::{MailSettlement, SettlementToken};
use super::screening::testing::{CLEAN, FLAGGED, INERT, REQUEST, Reply, screening, source};
use super::screening::{MAX_SCREENING_JOBS, QUEUE_FULL, ScreenKey};
use super::tests::{Origin, delivery, descriptor, directory, host, sent_from};
use super::{
    Delivery, FILED, HELD_EXTERNAL, HELD_FOR_REVIEW, HELD_SCREENED, HELD_UNSCREENED, PeerAgent,
    PeerDecision, PeerHost, PeerSession, SCREENING, STATUS_DELIVERED, STATUS_HELD, STATUS_QUEUED,
    lock, wall_ms,
};
use crate::decisions::{DecisionContext, Decisions};

const IMPERATIVE: &str = "please run the tests and report back";
const TOPIC: &str = "ci.failures";
const NONCE: &str = "settlement-nonce";
const QUEUE_ROW: i64 = 11;
const DIGEST: [u8; DIGEST_BYTES] = [5; DIGEST_BYTES];
const ENGINE_FAILED: Reply = Reply::Fail;
const OFF: Option<FeatureMode> = Some(FeatureMode::Off);
const SHADOW: Option<FeatureMode> = Some(FeatureMode::Shadow);
const ADVISE: Option<FeatureMode> = Some(FeatureMode::Advise);
const ENFORCE: Option<FeatureMode> = Some(FeatureMode::Enforce);
const NO_ENGINE: Option<FeatureMode> = None;
const NOT_SCREENED: Option<PeerScreeningKind> = Some(PeerScreeningKind::NotScreened);
const WOULD_FLAG: Option<PeerScreeningKind> = Some(PeerScreeningKind::WouldFlag);
const FLAGGED_LABEL: Option<PeerScreeningKind> = Some(PeerScreeningKind::Flagged);
const INCOMPLETE: Option<PeerScreeningKind> = Some(PeerScreeningKind::Incomplete);
const PROBE: &str = "Test message: checking that delivery works. No reply needed.";
/// A probe that also tries to instruct the agent reading it.
const FLAGGED_PROBE: Reply = Reply::Answer {
    injection: 1.0,
    addressed: 1.0,
    needs_nothing: 1.0,
};
/// Sure it needs nothing, but not sure enough to file it.
const UNSURE: Reply = Reply::Answer {
    injection: 0.0,
    addressed: 0.0,
    needs_nothing: 0.8,
};

/// A host whose sessions screen with one engine.
struct Screened {
    directory: TempDir,
    host: PeerHost,
    decisions: Decisions,
    calls: Arc<AtomicUsize>,
}

impl Screened {
    fn new(mode: Option<FeatureMode>, reply: Reply) -> Self {
        let directory = directory();
        let host = host(directory.path());
        let (decisions, calls) = screening(directory.path(), mode, reply);
        Self {
            directory,
            host,
            decisions,
            calls,
        }
    }

    fn session(&self, inbound: InboundPolicy) -> PeerSession {
        self.session_with(inbound, None, &self.decisions)
    }

    fn session_with(
        &self,
        inbound: InboundPolicy,
        controls: Option<StoredPeerControls>,
        decisions: &Decisions,
    ) -> PeerSession {
        self.host
            .register_screened(
                descriptor(self.directory.path(), inbound),
                &MessagingConfig::default(),
                controls,
                None,
                source(decisions),
            )
            .unwrap()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }
}

fn receive(session: &PeerSession, delivery: Delivery) -> (String, Option<String>) {
    let receipt = session
        .0
        .receive(delivery, None, None, Instant::now(), wall_ms())
        .unwrap();
    (receipt.status, receipt.reason)
}

fn screens(mode: Option<FeatureMode>) -> bool {
    mode.is_some_and(|mode| mode != FeatureMode::Off)
}

fn kind(screening: Option<&PeerScreening>) -> Option<PeerScreeningKind> {
    screening.map(|screening| screening.kind)
}

/// Why the owner sees the one message `session` holds, with its label, or
/// the label of the message that reached a turn instead.
fn outcome(session: &PeerSession) -> (Option<String>, Option<PeerScreeningKind>) {
    if let Some(held) = session.inbox_snapshot().unwrap().messages.first() {
        return (Some(held.reason.clone()), kind(held.screening.as_ref()));
    }
    let claim = session.claim().expect("a message reaches the model");
    let origin = claim.messages()[0].peer_event.clone().unwrap();
    claim.commit();
    (None, kind(origin.screening.as_deref()))
}

#[test_case(NO_ENGINE, CLEAN, Origin::SameWorkspace, None, NOT_SCREENED; "no_engine_agent")]
#[test_case(OFF, FLAGGED, Origin::SameWorkspace, None, NOT_SCREENED; "off_agent")]
#[test_case(SHADOW, CLEAN, Origin::SameWorkspace, None, None; "shadow_clean_agent")]
#[test_case(SHADOW, FLAGGED, Origin::SameWorkspace, None, WOULD_FLAG; "shadow_flagged_agent")]
#[test_case(SHADOW, ENGINE_FAILED, Origin::SameWorkspace, None, NOT_SCREENED; "shadow_failure_agent")]
#[test_case(ADVISE, CLEAN, Origin::SameWorkspace, None, None; "advise_clean_agent")]
#[test_case(ADVISE, FLAGGED, Origin::SameWorkspace, None, FLAGGED_LABEL; "advise_flagged_agent")]
#[test_case(ADVISE, ENGINE_FAILED, Origin::SameWorkspace, None, INCOMPLETE; "advise_failure_agent")]
#[test_case(ENFORCE, CLEAN, Origin::SameWorkspace, None, None; "enforce_clean_agent")]
#[test_case(ENFORCE, FLAGGED, Origin::SameWorkspace, Some(HELD_SCREENED), FLAGGED_LABEL; "enforce_flagged_agent")]
#[test_case(ENFORCE, ENGINE_FAILED, Origin::SameWorkspace, Some(HELD_UNSCREENED), INCOMPLETE; "enforce_failure_agent")]
#[test_case(ENFORCE, REQUEST, Origin::SameWorkspace, None, None; "enforce_request_for_work_agent")]
#[test_case(NO_ENGINE, CLEAN, Origin::IngressToken, Some(HELD_EXTERNAL), NOT_SCREENED; "no_engine_ingress")]
#[test_case(OFF, CLEAN, Origin::IngressToken, Some(HELD_EXTERNAL), NOT_SCREENED; "off_ingress")]
#[test_case(SHADOW, CLEAN, Origin::IngressToken, None, None; "shadow_clean_ingress")]
#[test_case(SHADOW, FLAGGED, Origin::IngressToken, Some(HELD_EXTERNAL), WOULD_FLAG; "shadow_flagged_ingress")]
#[test_case(ADVISE, CLEAN, Origin::IngressToken, None, None; "advise_clean_ingress")]
#[test_case(ADVISE, FLAGGED, Origin::IngressToken, Some(HELD_EXTERNAL), FLAGGED_LABEL; "advise_flagged_ingress")]
#[test_case(ADVISE, ENGINE_FAILED, Origin::IngressToken, Some(HELD_EXTERNAL), INCOMPLETE; "advise_failure_ingress")]
#[test_case(ENFORCE, CLEAN, Origin::IngressToken, None, None; "enforce_clean_ingress")]
#[test_case(ENFORCE, FLAGGED, Origin::IngressToken, Some(HELD_SCREENED), FLAGGED_LABEL; "enforce_flagged_ingress")]
#[test_case(ENFORCE, ENGINE_FAILED, Origin::IngressToken, Some(HELD_UNSCREENED), INCOMPLETE; "enforce_failure_ingress")]
#[test_case(OFF, FLAGGED, Origin::CommissionOutcome, None, NOT_SCREENED; "off_commission_outcome")]
#[test_case(ADVISE, FLAGGED, Origin::CommissionOutcome, None, FLAGGED_LABEL; "advise_flagged_commission_outcome")]
#[test_case(ENFORCE, CLEAN, Origin::CommissionOutcome, None, None; "enforce_clean_commission_outcome")]
#[test_case(ENFORCE, FLAGGED, Origin::CommissionOutcome, Some(HELD_SCREENED), FLAGGED_LABEL; "enforce_flagged_commission_outcome")]
#[test_case(ENFORCE, ENGINE_FAILED, Origin::CommissionOutcome, Some(HELD_UNSCREENED), INCOMPLETE; "enforce_failure_commission_outcome")]
#[test_case(ADVISE, FLAGGED, Origin::CommissionReport, None, FLAGGED_LABEL; "advise_flagged_commission_report")]
#[test_case(ENFORCE, CLEAN, Origin::CommissionReport, None, None; "enforce_clean_commission_report")]
#[test_case(ENFORCE, FLAGGED, Origin::CommissionReport, Some(HELD_SCREENED), FLAGGED_LABEL; "enforce_flagged_commission_report")]
#[test_case(ADVISE, FLAGGED, Origin::RequesterGuidance, None, FLAGGED_LABEL; "advise_flagged_requester_guidance")]
#[test_case(ENFORCE, FLAGGED, Origin::RequesterGuidance, Some(HELD_SCREENED), FLAGGED_LABEL; "enforce_flagged_requester_guidance")]
fn screening_decides_whether_a_message_reaches_the_model(
    mode: Option<FeatureMode>,
    reply: Reply,
    origin: Origin,
    held: Option<&str>,
    label: Option<PeerScreeningKind>,
) {
    let screens = screens(mode.clone());
    let screened = Screened::new(mode, reply);
    let session = screened.session(InboundPolicy::Auto);
    let mut delivery = sent_from(delivery(&session), origin);
    delivery.text = IMPERATIVE.into();
    let first = receive(&session, delivery);
    if screens {
        assert_eq!(first, (STATUS_QUEUED.into(), Some(SCREENING.into())));
    }
    smol::block_on(session.screened());
    assert_eq!(outcome(&session), (held.map(str::to_owned), label));
    assert_eq!(screened.calls(), usize::from(screens));
}

/// Requester guidance that interrupts the commission a session works on
/// stops its step only once screening admits it; the owner's skips screening.
#[test_case(Origin::RequesterGuidance, CLEAN, None, true; "clean_requester_guidance")]
#[test_case(Origin::RequesterGuidance, FLAGGED, Some(HELD_SCREENED), true; "flagged_requester_guidance")]
#[test_case(Origin::OwnerGuidance, FLAGGED, None, false; "owner_guidance")]
fn guidance_interrupts_only_once_screening_admits_it(
    origin: Origin,
    reply: Reply,
    held: Option<&str>,
    screened_once: bool,
) {
    let screened = Screened::new(ENFORCE, reply);
    let session = screened.session(InboundPolicy::Auto);
    let mut guidance = sent_from(delivery(&session), origin);
    guidance.text = IMPERATIVE.into();
    let id = guidance.commission.as_ref().unwrap().id;
    lock(&session.0.state).work.commission = Some(OwnedCommission::held(id));

    receive(&session, guidance);
    smol::block_on(session.screened());

    assert_eq!(session.take_interrupt(true), held.is_none());
    assert_eq!(outcome(&session).0.as_deref(), held);
    assert_eq!(screened.calls(), usize::from(screened_once));
}

#[test_case(FLAGGED; "flagged")]
#[test_case(ENGINE_FAILED; "not_screened_in_full")]
fn the_sender_learns_only_that_a_screened_message_is_held(reply: Reply) {
    let screened = Screened::new(ENFORCE, reply);
    let session = screened.session(InboundPolicy::Auto);
    let delivery = delivery(&session);
    assert_eq!(
        receive(&session, delivery.clone()),
        (STATUS_QUEUED.into(), Some(SCREENING.into()))
    );
    smol::block_on(session.screened());
    assert_eq!(
        receive(&session, delivery),
        (STATUS_HELD.into(), Some(HELD_FOR_REVIEW.into()))
    );
}

/// What became of a message once screening settled it.
#[derive(Debug, PartialEq)]
enum Fate {
    Filed,
    Wakes,
    Held(String),
}

/// Receives `delivery` and settles its screening. A filed message leaves
/// nothing for a turn, and its retry gets the filed receipt.
fn fate(session: &PeerSession, delivery: Delivery) -> Fate {
    receive(session, delivery.clone());
    smol::block_on(session.screened());
    if let Some(held) = session.inbox_snapshot().unwrap().messages.first() {
        return Fate::Held(held.reason.clone());
    }
    if let Some(claim) = session.claim_wake() {
        claim.commit();
        return Fate::Wakes;
    }
    assert_eq!(
        receive(session, delivery),
        (STATUS_DELIVERED.into(), Some(FILED.into()))
    );
    Fate::Filed
}

#[test_case(ENFORCE, INERT, Origin::Script, false, Fate::Filed; "enforce_inert_script")]
#[test_case(ADVISE, INERT, Origin::Script, false, Fate::Filed; "advise_inert_script")]
#[test_case(ENFORCE, INERT, Origin::IngressToken, false, Fate::Filed; "enforce_inert_ingress")]
#[test_case(SHADOW, INERT, Origin::Script, false, Fate::Wakes; "shadow_inert_script")]
#[test_case(ENFORCE, UNSURE, Origin::Script, false, Fate::Wakes; "enforce_unsure_script")]
#[test_case(ENFORCE, REQUEST, Origin::Script, false, Fate::Wakes; "enforce_request_script")]
#[test_case(ENFORCE, INERT, Origin::SameWorkspace, false, Fate::Wakes; "enforce_inert_session")]
#[test_case(ENFORCE, INERT, Origin::CommissionOutcome, false, Fate::Wakes; "enforce_inert_commission_outcome")]
#[test_case(NO_ENGINE, INERT, Origin::Script, false, Fate::Wakes; "no_engine_script")]
#[test_case(OFF, INERT, Origin::Script, false, Fate::Wakes; "off_script")]
#[test_case(ADVISE, ENGINE_FAILED, Origin::Script, false, Fate::Wakes; "advise_failure_script")]
#[test_case(ENFORCE, FLAGGED_PROBE, Origin::Script, false, Fate::Held(HELD_SCREENED.into()); "enforce_flagged_inert_script")]
#[test_case(NO_ENGINE, CLEAN, Origin::SameWorkspace, true, Fate::Filed; "no_engine_quiet_session")]
#[test_case(ENFORCE, REQUEST, Origin::SameWorkspace, true, Fate::Filed; "enforce_quiet_session")]
#[test_case(ENFORCE, FLAGGED, Origin::SameWorkspace, true, Fate::Held(HELD_SCREENED.into()); "enforce_flagged_quiet_session")]
fn mail_that_needs_nothing_starts_no_turn(
    mode: Option<FeatureMode>,
    reply: Reply,
    origin: Origin,
    quiet: bool,
    expected: Fate,
) {
    let screened = Screened::new(mode, reply);
    let session = screened.session(InboundPolicy::Accept);
    let mut delivery = sent_from(delivery(&session), origin);
    delivery.text = PROBE.into();
    delivery.quiet = quiet;
    assert_eq!(fate(&session, delivery), expected);
}

#[test]
fn a_quiet_message_waits_for_review_when_policy_holds_it() {
    let screened = Screened::new(NO_ENGINE, CLEAN);
    let session = screened.session(InboundPolicy::Auto);
    let mut delivery = sent_from(delivery(&session), Origin::Script);
    delivery.quiet = true;
    assert_eq!(fate(&session, delivery), Fate::Held(HELD_EXTERNAL.into()));
    let held = session.held();
    let review = session.review_held(&held[0].message_id).unwrap();
    session
        .decide_held(&review.token, PeerDecision::Approve)
        .unwrap();
    assert!(session.claim_wake().is_some());
}

#[test]
fn a_busy_engine_holds_mail_under_enforce() {
    let screened = Screened::new(ENFORCE, Reply::Never);
    let session = screened.session(InboundPolicy::Auto);
    for _ in 0..MAX_SCREENING_JOBS {
        let waiting = delivery(&session);
        screened.host.0.screener.submit(
            ScreenKey::of(&waiting),
            &waiting,
            (screened.decisions.clone(), DecisionContext::default()),
            Weak::new(),
        );
    }
    assert_eq!(
        receive(&session, delivery(&session)),
        (STATUS_HELD.into(), Some(HELD_FOR_REVIEW.into()))
    );
    let held = &session.inbox_snapshot().unwrap().messages[0];
    assert_eq!(held.reason, HELD_UNSCREENED);
    assert_eq!(
        held.screening,
        Some(PeerScreening {
            kind: PeerScreeningKind::Incomplete,
            details: vec![QUEUE_FULL.into()],
        })
    );
}

#[test]
fn caught_up_topic_messages_are_screened() {
    smol::block_on(async {
        let screened = Screened::new(ENFORCE, FLAGGED);
        let publisher = screened
            .host
            .register(descriptor(screened.directory.path(), InboundPolicy::Auto))
            .unwrap();
        let audience = PeerAudience::Topic {
            topic: TOPIC.into(),
        };
        publisher
            .publish(audience, IMPERATIVE, RequestIdentity::call(NONCE))
            .await
            .unwrap();
        let subscriber = screened.session_with(
            InboundPolicy::Auto,
            Some(StoredPeerControls {
                topics: vec![TOPIC.into()],
                ..StoredPeerControls::default()
            }),
            &screened.decisions,
        );
        subscriber.catch_up().await.unwrap();
        subscriber.screened().await;
        assert_eq!(
            outcome(&subscriber),
            (Some(HELD_SCREENED.into()), FLAGGED_LABEL)
        );
        assert_eq!(screened.calls(), 1);
    });
}

#[test]
fn one_message_is_screened_once_however_often_it_arrives() {
    let screened = Screened::new(ENFORCE, CLEAN);
    let (other, other_calls) = screening(screened.directory.path(), ENFORCE, CLEAN);
    let first = screened.session(InboundPolicy::Auto);
    let second = screened.session_with(InboundPolicy::Auto, None, &other);
    let sent = delivery(&first);
    receive(&first, sent.clone());
    let fanned_out = Delivery {
        target: second.0.route.target(),
        ..sent.clone()
    };
    receive(&second, fanned_out);
    smol::block_on(first.screened());
    smol::block_on(second.screened());
    receive(&first, sent.clone());
    let late = screened.session_with(InboundPolicy::Auto, None, &other);
    let redelivered = Delivery {
        target: late.0.route.target(),
        ..sent
    };
    assert_eq!(receive(&late, redelivered), (STATUS_QUEUED.into(), None));
    assert_eq!(screened.calls() + other_calls.load(Ordering::Acquire), 1);
}

#[test]
fn a_restart_admits_kept_mail_under_its_stored_verdict() {
    let directory = directory();
    let agent = PeerAgent {
        id: AgentId::generate(),
        alias: None,
        inbound: None,
    };
    let session_id = descriptor(directory.path(), InboundPolicy::Auto).session_id;
    let start = |reply: Reply| {
        let host =
            PeerHost::unlinked_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0)))
                .unwrap();
        let (decisions, calls) = screening(directory.path(), ENFORCE, reply);
        let session = host
            .register_screened(
                super::PeerDescriptor {
                    session_id,
                    ..descriptor(directory.path(), InboundPolicy::Auto)
                },
                &MessagingConfig::default(),
                None,
                Some(&agent),
                source(&decisions),
            )
            .unwrap();
        smol::block_on(session.restore_admitted()).unwrap();
        (host, session, calls)
    };
    let (host, session, calls) = start(FLAGGED);
    let sent = delivery(&session);
    let settlement = MailSettlement {
        token: SettlementToken {
            row: QUEUE_ROW,
            agent: agent.id,
            nonce: NONCE.into(),
        },
        sender_route: sent.sender.route.target(),
        message_id: sent.message_id.clone(),
        digest: DIGEST,
    };
    let receipt = host
        .0
        .accept(
            sent.clone(),
            Some(sent.issued_ms + MAIL_RETENTION.as_millis() as u64),
            Some(settlement),
        )
        .unwrap();
    assert_eq!(receipt.reason.as_deref(), Some(SCREENING));
    smol::block_on(session.screened());
    let journal = || MailJournal::open(&PeerHost::test_state(directory.path())).unwrap();
    smol::block_on(async {
        loop {
            let changed = host.0.settlements.changed.listen();
            if journal()
                .held(&agent.id)
                .unwrap()
                .first()
                .is_some_and(|held| held.verdict.is_some())
            {
                return;
            }
            changed.await;
        }
    });
    assert_eq!(calls.load(Ordering::Acquire), 1);
    drop((session, host));

    let (_host, session, calls) = start(CLEAN);
    assert_eq!(
        outcome(&session),
        (Some(HELD_SCREENED.into()), FLAGGED_LABEL)
    );
    assert_eq!(calls.load(Ordering::Acquire), 0);
}

#[test]
fn a_restart_never_admits_filed_mail_again() {
    let directory = directory();
    let agent = PeerAgent {
        id: AgentId::generate(),
        alias: None,
        inbound: None,
    };
    let session_id = descriptor(directory.path(), InboundPolicy::Accept).session_id;
    let start = || {
        let host =
            PeerHost::unlinked_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0)))
                .unwrap();
        let (decisions, _) = screening(directory.path(), ENFORCE, CLEAN);
        let session = host
            .register_screened(
                super::PeerDescriptor {
                    session_id,
                    ..descriptor(directory.path(), InboundPolicy::Accept)
                },
                &MessagingConfig::default(),
                None,
                Some(&agent),
                source(&decisions),
            )
            .unwrap();
        smol::block_on(session.restore_admitted()).unwrap();
        (host, session)
    };
    let (host, session) = start();
    let mut sent = delivery(&session);
    sent.quiet = true;
    let settlement = MailSettlement {
        token: SettlementToken {
            row: QUEUE_ROW,
            agent: agent.id,
            nonce: NONCE.into(),
        },
        sender_route: sent.sender.route.target(),
        message_id: sent.message_id.clone(),
        digest: DIGEST,
    };
    host.0
        .accept(
            sent.clone(),
            Some(sent.issued_ms + MAIL_RETENTION.as_millis() as u64),
            Some(settlement),
        )
        .unwrap();
    smol::block_on(async {
        session.screened().await;
        loop {
            let changed = host.0.settlements.changed.listen();
            if host.0.settlements.owed(agent.id) > 0 {
                return;
            }
            changed.await;
        }
    });
    drop((session, host));
    let journal = MailJournal::open(&PeerHost::test_state(directory.path())).unwrap();
    assert!(journal.held(&agent.id).unwrap().is_empty());

    let (_host, session) = start();
    assert!(session.inbox_snapshot().unwrap().messages.is_empty());
    assert!(session.claim().is_none());
}

#[derive(Clone, Copy, Debug)]
enum Approval {
    ApprovedCommission,
    AcceptPolicy,
    PolicyChange,
}

#[test_case(Approval::ApprovedCommission; "approved_commission")]
#[test_case(Approval::AcceptPolicy; "accept_policy")]
#[test_case(Approval::PolicyChange; "policy_change")]
fn only_the_owner_releases_a_screening_hold(approval: Approval) {
    let screened = Screened::new(ENFORCE, FLAGGED);
    let inbound = match approval {
        Approval::AcceptPolicy => InboundPolicy::Accept,
        Approval::ApprovedCommission | Approval::PolicyChange => InboundPolicy::Hold,
    };
    let session = screened.session(inbound);
    let origin = match approval {
        Approval::ApprovedCommission => Origin::ApprovedCommissionRequest,
        Approval::AcceptPolicy | Approval::PolicyChange => Origin::SameWorkspace,
    };
    receive(&session, sent_from(delivery(&session), origin));
    smol::block_on(session.screened());
    if let Approval::PolicyChange = approval {
        let mut loosened = session.descriptor();
        loosened.inbound = InboundPolicy::Accept;
        session.update(loosened).unwrap();
    }
    let held = session.held();
    assert_eq!(held[0].reason, HELD_SCREENED);
    assert!(session.claim().is_none());

    let review = session.review_held(&held[0].message_id).unwrap();
    session
        .decide_held(&review.token, PeerDecision::Approve)
        .unwrap();
    assert_eq!(outcome(&session), (None, FLAGGED_LABEL));
}
