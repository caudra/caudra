//! Owner posts enter here, never through an endpoint's Send or Publish frame.
//! A preview is an approval of one concrete fan-out, not of a selector that
//! could resolve to different machines by the time the owner presses Send.

use std::sync::Arc;

use caudra_providers::PeerAudience;
use caudra_storage::id::AgentId;
use caudra_storage::messages::{MessageLog, MessageLogError, OWNER_SESSION, check_request_key};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, scoped, split_scoped};
use futures_lite::future;
use serde::{Deserialize, Serialize};

use super::super::mail::{MailError, MailFrame};
use super::super::script::script_session;
use super::super::{
    Delivery, INVALID_TEXT, OWNER_HOST, PublishReceipt, Route, STATUS_CONSUMED, STATUS_DELIVERED,
    STATUS_REFUSED, STATUS_UNAVAILABLE, SendReceipt, Sender, UNKNOWN_REPLY, WireMode, check_text,
    digest, lock, parse_topic, pattern_matches, recipient_room, token,
};
use super::command::untargeted;
use super::ledger::{Destination, TOPIC_ARCHIVED, TOPIC_CONFLICT, audience, outcomes, sent};
use super::requests::{self, Admitted, KeyedRequest, Plan, Settled};
use super::{
    HUB_STORE, MailConnection, MailRouter, MailStore, MailTask, RouterState, hex_encode,
    instance_id, root,
};

const OWNER_NAME: &str = "Hub owner";
const PREVIEW_MS: u64 = 5 * 60 * 1_000;
const INVALID_AUDIENCE: &str = "invalid_audience";
pub(super) const STALE_PREVIEW: &str = "preview_changed";
const UNKNOWN_RECIPIENT: &str = "unknown_recipient";
pub(super) const UNKNOWN_SPACE: &str = "unknown_space";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPost {
    pub kind: String,
    pub target: String,
    pub text: String,
    pub key: String,
    pub confirmation: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OwnerPreview {
    pub confirmation: String,
    pub topic: Option<String>,
    pub recipients: Vec<OwnerRecipient>,
    pub groups: Vec<String>,
    pub skipped: usize,
    pub max_fanout: usize,
    pub paused: bool,
}

#[derive(Debug, Serialize)]
pub struct OwnerRecipient {
    pub name: String,
    pub node: String,
    pub target: String,
    pub patterns: Vec<String>,
    pub may_wake: bool,
}

struct Resolved {
    preview: OwnerPreview,
    destinations: Vec<Destination>,
}

impl OwnerPost {
    fn audience(&self) -> Result<PeerAudience, String> {
        check_text(&self.text)?;
        if self.text.trim().is_empty() {
            return Err(INVALID_TEXT.into());
        }
        check_request_key(&self.key).map_err(|error| error.to_string())?;
        match self.kind.as_str() {
            "direct" if !self.target.is_empty() => Ok(PeerAudience::Direct),
            "topic" => Ok(PeerAudience::Topic {
                topic: {
                    parse_topic(split_scoped(&self.target).1)?;
                    self.target.clone()
                },
            }),
            "broadcast" if self.target.is_empty() => Ok(PeerAudience::Broadcast),
            _ => Err(INVALID_AUDIENCE.into()),
        }
    }

    fn delivery(&self, audience: PeerAudience, now: u64) -> Result<Delivery, String> {
        Ok(Delivery {
            message_id: token()?,
            issued_ms: now,
            target: String::new(),
            sender: Sender {
                route: Route {
                    host: OWNER_HOST.into(),
                    session: script_session(OWNER_SESSION),
                    generation: token()?,
                },
                name: OWNER_NAME.into(),
                handle: None,
                canonical_cwd: None,
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: true,
                hook: None,
                node: None,
                ingress_token: None,
                viewer: None,
                external_hold: false,
            },
            text: self.text.clone(),
            reply_to: None,
            reply_sender: None,
            audience,
            cause: None,
            chain: None,
            commission: None,
            thread: None,
            quiet: false,
        })
    }
}

impl<S: MailStore> RouterState<S> {
    fn owner_targets(
        &mut self,
        audience_kind: &PeerAudience,
        target: &str,
        room: usize,
    ) -> Result<(Vec<Destination>, Vec<OwnerRecipient>, usize), String> {
        let (peers, subscribers) = self
            .reachable(None, GENERAL, audience_kind)
            .map_err(|error| error.reason)?;
        let plain = match audience_kind {
            PeerAudience::Topic { topic } => PeerAudience::Topic {
                topic: split_scoped(topic).1.to_owned(),
            },
            other => other.clone(),
        };
        let (mut chosen, skipped) = if audience_kind.is_direct() {
            let destination = if let Ok(agent) = target.parse::<AgentId>()
                && target == agent.to_string()
            {
                let subscriber = subscribers
                    .iter()
                    .find(|row| row.agent == agent)
                    .ok_or(UNKNOWN_RECIPIENT)?;
                Destination::durable(subscriber.clone())
            } else {
                let peer = peers
                    .iter()
                    .find(|peer| {
                        Route::parse(&peer.target).is_ok_and(|route| instance_id(&route) == target)
                    })
                    .ok_or(UNKNOWN_RECIPIENT)?;
                Destination::live(peer.clone())
            };
            (vec![destination], 0)
        } else {
            audience(peers, subscribers.clone(), &plain, room, None, None)
        };
        let mut recipients = Vec::with_capacity(chosen.len());
        for destination in &mut chosen {
            let (node, target, patterns, may_wake) =
                if let Ok(route) = Route::parse(&destination.target) {
                    let (node, peer) = self
                        .endpoints
                        .values()
                        .find_map(|linked| {
                            linked
                                .roster
                                .iter()
                                .find(|peer| peer.target == destination.target)
                                .map(|peer| (&linked.node.id, peer))
                        })
                        .ok_or(UNKNOWN_RECIPIENT)?;
                    destination.session = instance_id(&route);
                    destination.node = Some(node.clone());
                    (
                        node.clone(),
                        destination.session.clone(),
                        &peer.topics,
                        false,
                    )
                } else {
                    let subscriber = subscribers
                        .iter()
                        .find(|row| {
                            let alias = split_scoped(&row.alias).1;
                            Destination::durable_target(alias, row.agent) == destination.target
                        })
                        .ok_or(UNKNOWN_RECIPIENT)?;
                    let agent = self
                        .store
                        .agent(&subscriber.agent)
                        .map_err(|_| HUB_STORE)?
                        .ok_or(UNKNOWN_RECIPIENT)?;
                    (
                        agent.node,
                        agent.id.to_string(),
                        &subscriber.subscriptions.topics,
                        true,
                    )
                };
            let patterns = patterns
                .iter()
                .filter(|pattern| {
                    audience_kind
                        .topic()
                        .is_some_and(|topic| pattern_matches(pattern, split_scoped(topic).1))
                })
                .cloned()
                .collect();
            let space = destination.space.unwrap_or(GENERAL);
            recipients.push(OwnerRecipient {
                name: scoped(space, &destination.title),
                node,
                target,
                patterns,
                may_wake,
            });
        }
        Ok((chosen, recipients, skipped))
    }
}

impl<S: MailStore> MailRouter<S> {
    /// Whom `post` is for. In a space that a topic is shared with, the name of
    /// the topic means the shared one.
    fn owner_audience(&self, post: &OwnerPost) -> Result<PeerAudience, String> {
        let mut audience = post.audience()?;
        if let PeerAudience::Topic { topic } = &mut audience {
            let tree = lock(&self.0.state).tree()?;
            let (space, name) = split_scoped(topic);
            if space == ALL_SPACES || tree.get(space).is_none() {
                return Err(UNKNOWN_SPACE.into());
            }
            *topic = tree.topic(space, name);
        }
        Ok(audience)
    }

    async fn resolve_owner(
        &self,
        post: &OwnerPost,
        audience: &PeerAudience,
        issued: u64,
    ) -> Result<Resolved, String> {
        let ledger = self.history()?;
        let groups = if let Some(topic) = audience.topic() {
            let topic = topic.to_owned();
            ledger
                .history
                .query(move |log| {
                    if log.topic_archived(&topic)? {
                        return Ok(None);
                    }
                    log.groups_matching(&topic).map(Some)
                })
                .await?
                .ok_or(TOPIC_ARCHIVED)?
        } else {
            Vec::new()
        };
        let room = recipient_room(groups.len(), ledger.max_fanout)?;
        let state = &mut *lock(&self.0.state);
        let (destinations, recipients, skipped) =
            state.owner_targets(audience, &post.target, room)?;
        let mut preview = OwnerPreview {
            confirmation: String::new(),
            topic: audience.topic().map(str::to_owned),
            recipients,
            groups,
            skipped,
            max_fanout: ledger.max_fanout,
            paused: state.paused,
        };
        // Seal a fixed-size digest. Neither the per-run secret nor the raw
        // routing identities are part of the browser's preview.
        let fingerprint = digest(&(
            &post.kind,
            &post.target,
            &post.text,
            &post.key,
            issued,
            &destinations,
            &preview,
        ))?;
        let seal = digest(&(&ledger.preview_secret, fingerprint))?;
        preview.confirmation = format!("{issued}.{}", hex_encode(&seal));
        Ok(Resolved {
            preview,
            destinations,
        })
    }

    pub async fn preview_owner(&self, post: &OwnerPost) -> Result<OwnerPreview, String> {
        let audience = self.owner_audience(post)?;
        self.refresh_detached();
        let resolved = self
            .resolve_owner(post, &audience, (self.0.options.clock)())
            .await?;
        Ok(resolved.preview)
    }

    /// Once the ledger freezes the plan, finish settling it even if the
    /// browser closes or retries before the forwarded copies answer.
    pub async fn send_owner(&self, post: OwnerPost) -> Result<PublishReceipt, String> {
        let router = self.clone();
        let (tx, rx) = flume::bounded(1);
        smol::spawn(async move {
            let _ = tx.send(router.post_owner(post).await);
        })
        .detach();
        rx.recv_async().await.map_err(|_| HUB_STORE.to_owned())?
    }

    async fn post_owner(&self, post: OwnerPost) -> Result<PublishReceipt, String> {
        let ledger = self.history()?;
        let now = (self.0.options.clock)();
        let mut delivery = post.delivery(self.owner_audience(&post)?, now)?;
        delivery.sender.node = Some(self.hub().clone());
        let request = KeyedRequest::new(
            OWNER_SESSION.into(),
            post.key.clone(),
            &post.target,
            &delivery,
        )
        .map_err(|error| error.reason().to_owned())?;
        let run = Arc::clone(&self.0.options.run);
        let admitted = ledger
            .history
            .query({
                let (request, run) = (request.clone(), Arc::clone(&run));
                move |log| requests::reserve(log, &request, &run, now)
            })
            .await?
            .map_err(|error| error.reason().to_owned())?;
        if let Admitted::Earlier(earlier) = admitted {
            return Ok(untargeted(earlier.publish_receipt()));
        }
        let result = self.post_confirmed(post, delivery, &request).await;
        if result.is_err() {
            ledger
                .history
                .report(move |log| requests::abandon(log, &request));
        }
        result
    }

    async fn post_confirmed(
        &self,
        post: OwnerPost,
        delivery: Delivery,
        request: &KeyedRequest,
    ) -> Result<PublishReceipt, String> {
        let ledger = self.history()?;
        let now = (self.0.options.clock)();
        let confirmation = post.confirmation.as_deref().ok_or(STALE_PREVIEW)?;
        let issued = confirmation
            .split_once('.')
            .and_then(|(time, _)| time.parse::<u64>().ok())
            .filter(|time| *time <= now && now - *time <= PREVIEW_MS)
            .ok_or(STALE_PREVIEW)?;
        self.refresh_detached();
        let Resolved {
            preview,
            destinations,
        } = self
            .resolve_owner(&post, &delivery.audience, issued)
            .await?;
        if digest(&preview.confirmation)? != digest(&confirmation)? {
            return Err(STALE_PREVIEW.into());
        }
        let skipped = preview.skipped;
        let recipients = destinations
            .iter()
            .zip(preview.recipients)
            .map(|(destination, preview)| (destination.recipient(), preview.node))
            .collect::<Vec<_>>();
        // Keep the attested machine for each recipient, independently of
        // mutable delivery status or later roster claims about the route.
        let witnesses = recipients
            .iter()
            .map(|(recipient, node)| (&recipient.session, node))
            .collect::<Vec<_>>();
        let principal = serde_json::to_string(&witnesses).map_err(|_| HUB_STORE)?;
        let plan = Plan {
            issued_ms: now,
            stamp: root(&delivery),
            delivery,
            destinations,
            skipped,
            author: None,
        };
        let queued = ledger
            .history
            .query({
                let mut entry = plan.delivery.history_entry(now);
                // The owner writes from the space they write to, whose agents
                // then read whom the message is from.
                entry.sender.space = match plan.delivery.audience.topic() {
                    Some(key) => Some(split_scoped(key).0),
                    None => plan.destinations.first().and_then(|first| first.space),
                };
                let run = Arc::clone(&self.0.options.run);
                let request = request.clone();
                let plan = plan.clone();
                let max_work = ledger.max_fanout.saturating_sub(recipients.len());
                move |log| {
                    let result = requests::record_frozen(
                        log,
                        &request,
                        &run,
                        &entry,
                        &plan,
                        |log, freeze| {
                            log.record_routed_fan_out(
                                &entry,
                                Some(&principal),
                                recipients
                                    .iter()
                                    .map(|(recipient, node)| (recipient, Some(node.as_str()))),
                                max_work,
                                skipped,
                                Some(freeze),
                                Some(&preview.groups),
                            )
                        },
                    );
                    Ok(match result {
                        Ok(Ok(recorded)) => Ok(recorded.work),
                        Ok(Err(refusal)) => Err(refusal.reason()),
                        Err(MessageLogError::TopicArchived) => Err(TOPIC_ARCHIVED),
                        Err(MessageLogError::TopicConflict) => Err(TOPIC_CONFLICT),
                        Err(error) => return Err(error),
                    })
                }
            })
            .await??;
        let receipts = self
            .send_publication(
                &plan.delivery,
                plan.stamp.clone(),
                None,
                &plan.destinations,
                vec![None; plan.destinations.len()],
                now,
            )
            .await;
        let settled = Settled {
            run: Some(self.0.options.run.to_string()),
            outcomes: outcomes(&receipts),
            queued,
        };
        let receipt = requests::publish_receipt(&plan, &settled);
        let request = request.clone();
        ledger
            .history
            .report(move |log| requests::settle(log, &request, settled));
        Ok(untargeted(receipt))
    }
}

pub(super) fn owner_target(target: &str) -> bool {
    Route::parse(target).is_ok_and(|route| route.host == OWNER_HOST)
}

pub(super) struct OwnerParticipant {
    instance: String,
    node: String,
    durable: Option<String>,
}

impl<S: MailStore> RouterState<S> {
    pub(super) fn owner_participant(
        &mut self,
        endpoint: u64,
        route: &Route,
    ) -> Option<OwnerParticipant> {
        let linked = self.endpoints.get(&endpoint)?;
        let node = linked.node.id.clone();
        let target = route.target();
        let peer = linked.roster.iter().find(|peer| peer.target == target)?;
        let durable = peer.alias_key().and_then(|handle| {
            let pin = self.store.pin(&handle).ok()??;
            let (holder, held_route) = self.holder(&pin)?;
            (holder.endpoint == endpoint && held_route == target)
                .then(|| Destination::durable_target(split_scoped(&handle).1, pin.agent))
        });
        Some(OwnerParticipant {
            instance: instance_id(route),
            node,
            durable,
        })
    }
}

impl OwnerParticipant {
    /// A public history read (or another node re-advertising the same
    /// session) does not entitle anyone to write to the owner.
    pub(super) fn recipient(
        &self,
        log: &MessageLog,
        route: &str,
        message: &str,
        delivered: bool,
    ) -> Result<Option<String>, MessageLogError> {
        let Some(position) = log.thread_of(route, message)? else {
            return Ok(None);
        };
        if position.root.seq != position.seq
            || position.root.message.sender.session != OWNER_SESSION
        {
            return Ok(None);
        }
        let Some(witnesses) = position
            .root_principal
            .as_deref()
            .and_then(|json| serde_json::from_str::<Vec<(String, String)>>(json).ok())
        else {
            return Ok(None);
        };
        let rows = log.deliveries(&[position.seq])?;
        Ok(witnesses.into_iter().find_map(|(session, node)| {
            let addressed = node == self.node
                && (session == self.instance || Some(&session) == self.durable.as_ref());
            (addressed
                && rows.iter().any(|row| {
                    row.recipient_session == session
                        && (!delivered
                            || matches!(row.status.as_str(), STATUS_DELIVERED | STATUS_CONSUMED))
                }))
            .then_some(session)
        }))
    }
}

impl<S: MailStore> MailConnection<S> {
    /// A return address is good only for a direct, qualified reply. Neither
    /// scripts nor a caller who spells the storage sentinel can address it.
    pub(super) fn reply_owner(
        &self,
        id: u64,
        target: String,
        mut delivery: Delivery,
        key: Option<String>,
    ) -> Result<MailTask, MailError> {
        let router = &self.router.0;
        let now = (router.options.clock)();
        let mut state = lock(&router.state);
        state.helloed(self.endpoint)?;
        let outbound = state.endpoints[&self.endpoint].outbound.clone();
        let message = delivery.message_id.clone();
        let refused = |status: &str, reason: &str| {
            Ok(sent(
                outbound.clone(),
                id,
                SendReceipt::new(status, &message, Some(reason)),
            ))
        };
        let Some(parent) = delivery.reply_to.clone() else {
            return refused(STATUS_REFUSED, UNKNOWN_REPLY);
        };
        if !owner_target(&target)
            || !delivery.audience.is_direct()
            || delivery.target != target
            || delivery.reply_sender.as_ref() != Some(&target)
            || delivery.sender.hook.is_some()
        {
            return refused(STATUS_REFUSED, UNKNOWN_REPLY);
        }
        let listed = match state.attest(self.endpoint, &mut delivery, now, &router.options) {
            Ok(peer) => peer,
            Err((status, reason)) => return refused(status, reason),
        };
        let Some(participant) = state.owner_participant(self.endpoint, &delivery.sender.route)
        else {
            return refused(STATUS_REFUSED, UNKNOWN_REPLY);
        };
        let stamp = match state
            .place(self.endpoint, &listed, &delivery)
            .and_then(|stamp| {
                state.check_send(None, OWNER_SESSION, &stamp, now, &router.options)?;
                Ok(stamp)
            }) {
            Ok(stamp) => stamp,
            Err(error) => {
                return Ok(Arc::clone(router).answer(
                    id,
                    error.answer(&message, OWNER_SESSION),
                    outbound,
                ));
            }
        };
        let request = match key
            .map(|key| state.keyed(self.endpoint, &target, &mut delivery, key))
            .transpose()
        {
            Ok(request) => request,
            Err((status, reason)) => return refused(status, reason),
        };
        delivery.sender.handle = state
            .owns(self.endpoint, &listed)
            .then_some(listed.handle)
            .flatten();
        delivery.sender.name = listed.name;
        drop(state);
        let Ok(ledger) = router.ledger() else {
            return refused(STATUS_UNAVAILABLE, HUB_STORE);
        };
        let mut entry = delivery.history_entry(now);
        entry.sender.session = participant.instance.clone();
        let hub = router.hub.id.clone();
        let run = Arc::clone(&router.options.run);
        let result = future::block_on(ledger.history.query(move |log| {
            if participant
                .recipient(log, &target, &parent, true)?
                .is_none()
            {
                return Ok(Err((STATUS_REFUSED, UNKNOWN_REPLY)));
            }
            // Do not turn another send into an owner DM by reusing its ID.
            if let Some(seq) = log.recorded(&entry.sender.route, &entry.message_id)?
                && !log
                    .deliveries(&[seq])?
                    .iter()
                    .any(|row| row.recipient_session == OWNER_SESSION)
            {
                return Ok(Err((STATUS_REFUSED, UNKNOWN_REPLY)));
            }
            let destination = Destination {
                target: OWNER_SESSION.into(),
                session: OWNER_SESSION.into(),
                title: OWNER_NAME.into(),
                handle: None,
                node: None,
                space: entry.sender.space,
            };
            let recipient = destination.recipient();
            let recipients = [(&recipient, Some(hub.as_str()))];
            if let Some(request) = request {
                match requests::reserve(log, &request, &run, now)? {
                    Ok(Admitted::Earlier(earlier)) => {
                        return Ok(Ok((earlier.send_receipt(), Some(earlier.sender_route()))));
                    }
                    Ok(Admitted::Fresh) => (),
                    Err(error) => return Ok(Err((error.status(), error.reason()))),
                }
                let plan = Plan {
                    issued_ms: now,
                    stamp,
                    delivery,
                    destinations: vec![destination],
                    skipped: 0,
                    author: None,
                };
                if let Err(error) =
                    requests::record_frozen(log, &request, &run, &entry, &plan, |log, freeze| {
                        log.record_routed_fan_out(
                            &entry,
                            None,
                            recipients,
                            0,
                            0,
                            Some(freeze),
                            None,
                        )
                    })?
                {
                    return Ok(Err((error.status(), error.reason())));
                }
                requests::settle(
                    log,
                    &request,
                    Settled {
                        run: Some(run.to_string()),
                        outcomes: vec![(STATUS_DELIVERED.into(), None)],
                        queued: Vec::new(),
                    },
                )?;
            } else {
                log.record_routed_fan_out(&entry, None, recipients, 0, 0, None, None)?;
            }
            log.record_receipt(
                &entry.sender.route,
                &entry.message_id,
                OWNER_SESSION,
                STATUS_DELIVERED,
                None,
                now,
            )?;
            Ok(Ok((
                SendReceipt::new(STATUS_DELIVERED, &entry.message_id, None),
                None,
            )))
        }));
        match result {
            Ok(Ok((receipt, replay))) => Ok(Box::pin(async move {
                let _ = outbound
                    .send_async(MailFrame::Sent {
                        id,
                        receipt,
                        replay,
                    })
                    .await;
            })),
            Ok(Err((status, reason))) => refused(status, reason),
            Err(_) => refused(STATUS_UNAVAILABLE, HUB_STORE),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_storage::StateDir;
    use caudra_storage::messages::{ActivityFilter, MessageLog};
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{OWNER_NAME, OwnerPost, STALE_PREVIEW, instance_id};
    use crate::peers::hub::{HubHistory, MailRouter, MemoryMailStore, RouterOptions, attach_local};
    use crate::peers::mail::SenderNode;
    use crate::peers::tests::descriptor;
    use crate::peers::{PeerHost, RequestIdentity, STATUS_DELIVERED, STATUS_QUEUED, UNKNOWN_REPLY};

    const NODE: &str = "north";
    const BODY: &str = "What is the current status?";
    const REPLY: &str = "All checks passed";
    const TOPIC: &str = "build.release";

    fn setup(path: &Path) -> (MailRouter<MemoryMailStore>, PeerHost) {
        let history = HubHistory::open(
            &StateDir::from_path(path.to_owned()),
            &MessagingConfig::default(),
        )
        .unwrap();
        let router = MailRouter::with_history(
            MemoryMailStore::default(),
            SenderNode {
                id: NODE.into(),
                label: NODE.into(),
            },
            RouterOptions::default(),
            history,
        );
        let host = PeerHost::unlinked_in(path.to_owned(), Arc::default()).unwrap();
        attach_local(&router, &host).unwrap();
        (router, host)
    }

    fn post(kind: &str, target: &str) -> OwnerPost {
        OwnerPost {
            kind: kind.into(),
            target: target.into(),
            key: "owner-test".into(),
            text: BODY.into(),
            confirmation: None,
        }
    }

    #[test_case("broadcast", ""; "broadcast")]
    #[test_case("topic", TOPIC; "topic")]
    fn preview_binds_content_and_run(kind: &str, target: &str) {
        smol::block_on(async {
            let directory = tempdir().unwrap();
            let (router, _host) = setup(directory.path());
            let mut post = post(kind, target);
            let preview = router.preview_owner(&post).await.unwrap();
            post.confirmation = Some(preview.confirmation);
            post.text = REPLY.into();
            assert_eq!(
                router.send_owner(post.clone()).await.unwrap_err(),
                STALE_PREVIEW
            );
            post.text = BODY.into();
            let other = tempdir().unwrap();
            let (other_router, _other_host) = setup(other.path());
            assert_eq!(
                other_router.send_owner(post).await.unwrap_err(),
                STALE_PREVIEW
            );
        });
    }

    #[test]
    fn a_new_subscriber_invalidates_a_preview_instead_of_extending_it() {
        smol::block_on(async {
            let directory = tempdir().unwrap();
            let (router, host) = setup(directory.path());
            let session = host
                .register(descriptor(directory.path(), InboundPolicy::Accept))
                .unwrap();
            let mut post = post("topic", TOPIC);
            let preview = router.preview_owner(&post).await.unwrap();
            assert!(preview.recipients.is_empty());
            post.confirmation = Some(preview.confirmation);
            session
                .set_subscriptions(vec![TOPIC.into()], false)
                .unwrap();
            assert_eq!(
                router.send_owner(post.clone()).await.unwrap_err(),
                STALE_PREVIEW
            );
            let updated = router.preview_owner(&post).await.unwrap();
            assert_eq!(updated.recipients[0].patterns, [TOPIC]);
            post.confirmation = Some(updated.confirmation);
            let receipt = router.send_owner(post).await.unwrap();
            assert_eq!(receipt.recipients[0].status, STATUS_QUEUED, "{receipt:?}");
            assert_eq!(session.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn confirmed_direct_delivers_once_and_private_reply_requires_its_parent() {
        smol::block_on(async {
            let directory = tempdir().unwrap();
            let (router, host) = setup(directory.path());
            let session = host
                .register(descriptor(directory.path(), InboundPolicy::Accept))
                .unwrap();
            let mut post = post("direct", &instance_id(&session.0.route));
            let preview = router.preview_owner(&post).await.unwrap();
            assert_eq!(preview.recipients[0].node, NODE);
            assert!(
                !serde_json::to_string(&preview)
                    .unwrap()
                    .contains(&session.0.route.host)
            );
            post.confirmation = Some(preview.confirmation);
            let receipt = router.send_owner(post.clone()).await.unwrap();
            assert!(receipt.recipients[0].target.is_empty());
            assert_eq!(receipt.recipients[0].status, STATUS_QUEUED, "{receipt:?}");
            assert_eq!(router.send_owner(post).await.unwrap(), receipt);
            let claim = session.claim().unwrap();
            assert_eq!(claim.messages().len(), 1);
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(origin.sender_name, OWNER_NAME);
            assert!(!origin.external);
            claim.commit();
            let key = || RequestIdentity::Key("owner-reply".into());
            let target = &origin.reply_target;
            assert_eq!(
                session
                    .send_named(target, REPLY, None, false, key())
                    .await
                    .unwrap_err(),
                UNKNOWN_REPLY
            );
            let answered = session
                .send_named(target, REPLY, Some(&origin.message_id), false, key())
                .await
                .unwrap();
            assert_eq!(answered.status, STATUS_DELIVERED, "{answered:?}");
            let log = MessageLog::open_existing(&StateDir::from_path(directory.path().to_owned()))
                .unwrap();
            let page = log
                .activity(&ActivityFilter {
                    mailbox: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(page.items.len(), 2);
            for item in page.items {
                let trace = log.trace(item.seq).unwrap().unwrap();
                assert_eq!(trace.deliveries[0].recipient_node.as_deref(), Some(NODE));
            }
        });
    }
}
