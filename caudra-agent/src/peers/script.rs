//! Who a message from outside every session, such as a script or a CI job,
//! comes from. The hub sends it for the client, which binds no socket, so
//! nothing can reply to it.

use caudra_storage::id::SessionId;
use sha2::{Digest, Sha256};

use super::{MAX_LABEL_BYTES, deceptive};

const SESSION_DOMAIN: &[u8] = b"caudra script sender\0";
const SESSION_BYTES: usize = 16;
pub const DEFAULT_LABEL: &str = "script";
pub const INVALID_LABEL: &str =
    "A sender label needs 1 to 256 bytes of text without control or invisible characters";
/// How the label of mail an app's handler sends starts, which no script or ingress token takes.
pub const APP_LABEL_PREFIX: &str = "app:";
pub const RESERVED_LABEL: &str =
    "A sender label may not start with `app:`, which marks mail an app sent";

/// Every message under one label shares a session, which groups its direct
/// messages into one conversation and its arrivals under one rate limit.
pub(super) fn script_session(label: &str) -> SessionId {
    let digest = Sha256::new()
        .chain_update(SESSION_DOMAIN)
        .chain_update(label)
        .finalize();
    let mut bytes = [0; SESSION_BYTES];
    bytes.copy_from_slice(&digest[..SESSION_BYTES]);
    SessionId::from_bytes(bytes)
}

/// Validates the name a script or an ingress token sends under, as `--from` spells it. A label
/// that starts with `app:`, in any case, is an app's and refused.
pub fn parse_label(label: &str) -> Result<String, String> {
    let reserved = label
        .trim_start()
        .get(..APP_LABEL_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(APP_LABEL_PREFIX));
    if reserved {
        return Err(RESERVED_LABEL.into());
    }
    check_label(label)
}

/// Validates the name any sender from outside every session sends under, an app's among them.
pub(super) fn check_label(label: &str) -> Result<String, String> {
    if label.is_empty()
        || label.len() > MAX_LABEL_BYTES
        || label
            .chars()
            .any(|character| character.is_control() || deceptive(character))
    {
        Err(INVALID_LABEL.into())
    } else {
        Ok(label.to_owned())
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_storage::StateDir;
    use caudra_storage::sessions::StoredPeerControls;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{INVALID_LABEL, MAX_LABEL_BYTES, RESERVED_LABEL, check_label, parse_label};
    use crate::peers::hub::{
        HubHistory, MailRouter, MemoryMailStore, QUEUED_AT_HUB, RouterOptions, attach_local,
    };
    use crate::peers::mail::{CommandAnswer, MailCommand, SenderNode};
    use crate::peers::tests::{descriptor, directory};
    use crate::peers::{
        DUPLICATE, FILED, HELD_EXTERNAL, HELD_POLICY, INVALID_HANDLE, PeerHost, PeerSession,
        PublishReceipt, REFUSED_POLICY, STATUS_DELIVERED, TEST_HISTORY_DIRECTORY, UNKNOWN_HANDLE,
    };

    const TEXT: &str = "Nightly build 1042 failed in the parser tests";
    const APP_LABEL: &str = "app:watch_pr";
    const OTHER_TEXT: &str = "Nightly build 1043 passed";
    const THIRD_TEXT: &str = "Nightly build 1044 is running";
    const TOPIC: &str = "ci.failures";
    const PATTERN: &str = "ci.*";
    const HANDLE: &str = "peer_ci-watcher";
    const ADDRESSED_HANDLE: &str = "@ci-watcher";
    const MISSING_HANDLE: &str = "peer_nobody-here";
    const MALFORMED_HANDLE: &str = "CI_Watcher";
    const LABEL: &str = "nightly-ci";
    const OTHER_LABEL: &str = "release bot";
    const QUEUED: &str = "queued";
    const HELD: &str = "held";
    const REFUSED: &str = "refused";
    const LOW_RATE: usize = 2;
    const LOW_FANOUT: usize = 1;
    const HUB_NODE: &str = "script-hub";
    const NOT_A_RECEIPT: &str = "the hub answered a send with something else";

    pub(in crate::peers) type ScriptHub = MailRouter<MemoryMailStore>;

    /// A hub recording into the history the hosts started in `directory`
    /// share, as `messaging` configures it.
    pub(in crate::peers) fn script_hub(directory: &Path, messaging: &MessagingConfig) -> ScriptHub {
        let state = StateDir::from_path(directory.join(TEST_HISTORY_DIRECTORY));
        MailRouter::with_history(
            MemoryMailStore::default(),
            SenderNode {
                id: HUB_NODE.into(),
                label: HUB_NODE.into(),
            },
            RouterOptions::default(),
            HubHistory::open(&state, messaging).unwrap(),
        )
    }

    /// A host in `directory` that takes its mail from `hub`.
    pub(in crate::peers) fn hosted(directory: &Path, hub: &ScriptHub) -> PeerHost {
        let host = PeerHost::unlinked_in(directory.to_owned(), Arc::default()).unwrap();
        attach_local(hub, &host).unwrap();
        host
    }

    /// Runs `command` as `caudra message` on the hub's own machine would.
    pub(in crate::peers) async fn script(
        hub: &ScriptHub,
        command: MailCommand,
    ) -> Result<PublishReceipt, String> {
        match hub.command(hub.hub().clone(), command).await {
            CommandAnswer::Receipt { receipt, .. } => Ok(receipt),
            CommandAnswer::Refused { reason } => Err(reason),
            answer => panic!("{NOT_A_RECEIPT}: {answer:?}"),
        }
    }

    pub(in crate::peers) fn script_send(label: &str, to: &str, text: &str) -> MailCommand {
        MailCommand::Send {
            from: label.into(),
            to: to.into(),
            text: text.into(),
            key: None,
            quiet: false,
        }
    }

    pub(in crate::peers) fn script_publish(label: &str, topic: &str, text: &str) -> MailCommand {
        MailCommand::Publish {
            from: label.into(),
            topic: topic.into(),
            text: text.into(),
            key: None,
            quiet: false,
        }
    }

    fn fixture(messaging: &MessagingConfig) -> (TempDir, ScriptHub, PeerHost) {
        let directory = directory();
        let hub = script_hub(directory.path(), messaging);
        let host = hosted(directory.path(), &hub);
        (directory, hub, host)
    }

    fn session(
        host: &PeerHost,
        cwd: &Path,
        inbound: InboundPolicy,
        messaging: &MessagingConfig,
        controls: StoredPeerControls,
    ) -> PeerSession {
        let session = host
            .register_with_controls(descriptor(cwd, inbound), messaging, Some(controls))
            .unwrap();
        session.claim_handle().unwrap();
        session
    }

    fn subscriber(host: &PeerHost, cwd: &Path) -> PeerSession {
        let controls = StoredPeerControls {
            topics: vec![PATTERN.into()],
            ..StoredPeerControls::default()
        };
        session(
            host,
            cwd,
            InboundPolicy::Accept,
            &MessagingConfig::default(),
            controls,
        )
    }

    fn named(
        host: &PeerHost,
        cwd: &Path,
        inbound: InboundPolicy,
        messaging: &MessagingConfig,
    ) -> PeerSession {
        let controls = StoredPeerControls {
            handle: Some(HANDLE.into()),
            ..StoredPeerControls::default()
        };
        session(host, cwd, inbound, messaging, controls)
    }

    /// One run of a script under `label`, as a fresh process sends it.
    async fn send_as(hub: &ScriptHub, label: &str, text: &str) -> (String, Option<String>) {
        let receipt = script(hub, script_send(label, HANDLE, text)).await.unwrap();
        let recipient = receipt.recipients.into_iter().next().unwrap();
        (recipient.status, recipient.reason)
    }

    #[test]
    fn publications_reach_subscribed_sessions_up_to_max_fanout() {
        smol::block_on(async {
            let messaging = MessagingConfig {
                max_fanout: LOW_FANOUT,
                ..MessagingConfig::default()
            };
            let (directory, hub, host) = fixture(&messaging);
            let subscribers = [
                subscriber(&host, directory.path()),
                subscriber(&host, directory.path()),
            ];
            let unsubscribed = session(
                &host,
                directory.path(),
                InboundPolicy::Accept,
                &MessagingConfig::default(),
                StoredPeerControls::default(),
            );
            let receipt = script(&hub, script_publish(LABEL, TOPIC, TEXT))
                .await
                .unwrap();
            assert_eq!(receipt.recipients.len(), LOW_FANOUT);
            assert_eq!(receipt.recipients[0].status, QUEUED);
            assert!(receipt.recipients[0].target.is_empty());
            assert_eq!(receipt.skipped, subscribers.len() - LOW_FANOUT);
            let reached = subscribers.iter().filter(|session| session.has_pending());
            assert_eq!(reached.count(), LOW_FANOUT);
            assert!(!unsubscribed.has_pending());
        });
    }

    #[test]
    fn a_publication_reaching_no_one_is_caught_up_as_a_script_message() {
        smol::block_on(async {
            let (directory, hub, host) = fixture(&MessagingConfig::default());
            let receipt = script(&hub, script_publish(LABEL, TOPIC, TEXT))
                .await
                .unwrap();
            assert!(receipt.recipients.is_empty());
            let late = subscriber(&host, directory.path());
            late.catch_up().await.unwrap();
            assert!(!late.has_pending());
            let claim = late.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert!(origin.external);
            assert_eq!(origin.message_id, receipt.message_id);
            assert_eq!(origin.sender_name, LABEL);
            assert!(origin.reply_target.is_empty());
            claim.commit();
        });
    }

    #[test_case(HANDLE, None; "bare_name")]
    #[test_case(ADDRESSED_HANDLE, None; "addressed_name")]
    #[test_case(MISSING_HANDLE, Some(UNKNOWN_HANDLE); "unknown_name")]
    fn direct_messages_reach_the_session_holding_a_name(name: &str, refusal: Option<&str>) {
        smol::block_on(async {
            let (directory, hub, host) = fixture(&MessagingConfig::default());
            let receiver = named(
                &host,
                directory.path(),
                InboundPolicy::Accept,
                &MessagingConfig::default(),
            );
            let receipt = script(&hub, script_send(LABEL, name, TEXT)).await.unwrap();
            let recipient = &receipt.recipients[0];
            if let Some(refusal) = refusal {
                assert_eq!(
                    (recipient.status.as_str(), recipient.reason.as_deref()),
                    (REFUSED, Some(refusal))
                );
                assert!(!receiver.has_pending());
                return;
            }
            assert!(receipt.audience.is_direct());
            assert_eq!(recipient.handle.as_deref(), Some(HANDLE));
            assert_eq!(recipient.status, QUEUED);
            let claim = receiver.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert!(origin.external);
            assert!(origin.reply_target.is_empty());
            assert_eq!(origin.sender_name, LABEL);
            claim.commit();
        });
    }

    #[test]
    fn a_malformed_name_is_refused_before_anything_is_sent() {
        smol::block_on(async {
            let (_directory, hub, _host) = fixture(&MessagingConfig::default());
            let sent = script(&hub, script_send(LABEL, MALFORMED_HANDLE, TEXT)).await;
            assert_eq!(sent.unwrap_err(), INVALID_HANDLE);
        });
    }

    #[test_case(InboundPolicy::Auto, HELD, Some(HELD_EXTERNAL); "auto_holds")]
    #[test_case(InboundPolicy::Accept, QUEUED, None; "accept_queues")]
    #[test_case(InboundPolicy::Hold, HELD, Some(HELD_POLICY); "hold_holds")]
    #[test_case(InboundPolicy::Refuse, REFUSED, Some(REFUSED_POLICY); "refuse_refuses")]
    fn script_messages_never_join_a_cohort(
        inbound: InboundPolicy,
        status: &str,
        reason: Option<&str>,
    ) {
        smol::block_on(async {
            let (directory, hub, host) = fixture(&MessagingConfig::default());
            let receiver = named(
                &host,
                directory.path(),
                inbound,
                &MessagingConfig::default(),
            );
            let outcome = send_as(&hub, LABEL, TEXT).await;
            assert_eq!(outcome, (status.to_owned(), reason.map(str::to_owned)));
            let held = receiver.inbox_snapshot().unwrap().messages;
            assert_eq!(held.len(), usize::from(status == HELD));
            assert!(
                held.iter()
                    .all(|message| message.external && message.reply_target.is_empty())
            );
        });
    }

    #[test_case(InboundPolicy::Accept, STATUS_DELIVERED, Some(FILED); "accept_files_it")]
    #[test_case(InboundPolicy::Auto, HELD, Some(HELD_EXTERNAL); "auto_still_holds_it")]
    fn a_quiet_script_message_starts_no_turn(
        inbound: InboundPolicy,
        status: &str,
        reason: Option<&str>,
    ) {
        smol::block_on(async {
            let (directory, hub, host) = fixture(&MessagingConfig::default());
            let receiver = named(
                &host,
                directory.path(),
                inbound,
                &MessagingConfig::default(),
            );
            let quiet = MailCommand::Send {
                from: LABEL.into(),
                to: HANDLE.into(),
                text: TEXT.into(),
                key: None,
                quiet: true,
            };
            let receipt = script(&hub, quiet).await.unwrap();
            let recipient = &receipt.recipients[0];
            assert_eq!(
                (recipient.status.as_str(), recipient.reason.as_deref()),
                (status, reason)
            );
            assert!(receiver.claim_wake().is_none());
            assert_eq!(
                receiver.inbox_snapshot().unwrap().messages.len(),
                usize::from(status == HELD)
            );
        });
    }

    #[test]
    fn one_label_shares_duplicate_suppression_and_rate_limits_across_runs() {
        smol::block_on(async {
            let (directory, hub, host) = fixture(&MessagingConfig::default());
            let messaging = MessagingConfig {
                sender_per_minute: LOW_RATE,
                ..MessagingConfig::default()
            };
            let _receiver = named(&host, directory.path(), InboundPolicy::Accept, &messaging);
            for (label, text, status, reason) in [
                (LABEL, TEXT, QUEUED, None),
                (LABEL, TEXT, REFUSED, Some(DUPLICATE)),
                (LABEL, OTHER_TEXT, QUEUED, None),
                (LABEL, THIRD_TEXT, QUEUED, Some(QUEUED_AT_HUB)),
                (OTHER_LABEL, THIRD_TEXT, QUEUED, None),
            ] {
                assert_eq!(
                    send_as(&hub, label, text).await,
                    (status.to_owned(), reason.map(str::to_owned)),
                    "{label}: {text}"
                );
            }
        });
    }

    #[test_case(LABEL, true; "plain_label")]
    #[test_case(OTHER_LABEL, true; "spaced_label")]
    #[test_case("", false; "empty_label")]
    #[test_case("ci\u{1b}[31m", false; "terminal_escape")]
    #[test_case("ci\u{202e}bot", false; "bidirectional_override")]
    fn labels_reject_control_and_invisible_characters(label: &str, valid: bool) {
        let expected = if valid {
            Ok(label.to_owned())
        } else {
            Err(INVALID_LABEL.to_owned())
        };
        assert_eq!(parse_label(label), expected);
    }

    #[test]
    fn labels_are_bounded() {
        assert!(parse_label(&"a".repeat(MAX_LABEL_BYTES)).is_ok());
        assert_eq!(
            parse_label(&"a".repeat(MAX_LABEL_BYTES + 1)).unwrap_err(),
            INVALID_LABEL
        );
    }

    #[test_case(APP_LABEL ; "an_app_label")]
    #[test_case("APP:watch_pr" ; "upper_case")]
    #[test_case(" app:watch_pr" ; "after_a_space")]
    fn an_app_label_is_reserved_for_apps(label: &str) {
        assert_eq!(parse_label(label), Err(RESERVED_LABEL.to_owned()));
        assert_eq!(check_label(label), Ok(label.to_owned()));
    }

    #[test]
    fn a_script_cannot_send_as_an_app() {
        smol::block_on(async {
            let (_directory, hub, _host) = fixture(&MessagingConfig::default());

            let refused = script(&hub, script_send(APP_LABEL, HANDLE, TEXT)).await;

            assert_eq!(refused.unwrap_err(), RESERVED_LABEL);
        });
    }
}
