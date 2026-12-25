//! Mail from outside every session: a script through `caudra message`, or a
//! machine through an ingress token. The hub builds the sender itself,
//! records the message in its own history, and routes it like any other;
//! nothing a client sends names who it is beyond its label.

use std::sync::Arc;

use caudra_config::MessagingConfig;
use caudra_providers::PeerAudience;
use caudra_storage::StateDir;
use caudra_storage::id::{AgentId, MailTokenId, PeerName, SessionId, SpaceId, canonical_slug};
use caudra_storage::messages::{
    HistoryChannel, MessageLog, MessageLogError, MessageRecipient, WorkItem,
};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::{GENERAL, scoped, split_scoped};

use super::super::history::{HistoryWriter, MessageHistory};
use super::super::mail::{
    Answered, CommandAnswer, LogChannel, LogEntry, MailActor, MailCommand, SenderNode,
};
use super::super::script::{check_label, parse_label, script_session};
use super::super::topics::pattern_matches;
use super::super::{
    Delivery, HANDLE_PREFIX, NOT_RECORDED, PeerInfo, PublishReceipt, RecipientReceipt, Route,
    STATUS_REFUSED, Sender, UNKNOWN_HANDLE, WireMode, check_text, handle_address, lock,
    message_name, parse_handle_address, token, wall_ms,
};
use super::ledger::{Destination, Publisher};
use super::requests::{self, Admitted, KeyedRequest, Plan, Settled};
use super::{MailRouter, MailStore, RouterState, root};

pub const NO_HUB_HISTORY: &str =
    "This hub keeps no message history, so it takes no mail from outside a session";
pub const NOT_BOUND_HOLDER: &str = "the session the app was bound to no longer holds";
pub const SAVED_NAME_TAKEN: &str =
    "Another session now holds the messaging name this session saved:";
pub const SESSION_UNREACHABLE: &str = "No live session has this id and it saved no messaging name, so nothing can receive the message";
/// The most messages or work items one command answers with.
pub const MAX_COMMAND_ROWS: usize = 500;

/// The message history and consumer groups of the hub's own database.
pub struct HubHistory {
    pub(super) history: MessageHistory,
    pub(super) max_fanout: usize,
    /// Invalidates unsubmitted previews when this hub restarts. Accepted
    /// requests replay from the durable ledger instead.
    pub(super) preview_secret: String,
    /// Declared after `history`, so the queue closes before the join.
    _writer: HistoryWriter,
}

impl HubHistory {
    pub fn open(state: &StateDir, messaging: &MessagingConfig) -> Result<Self, String> {
        let (history, writer) = MessageHistory::open(state, messaging)?;
        Ok(Self {
            history,
            max_fanout: messaging.max_fanout,
            preview_secret: token()?,
            _writer: writer,
        })
    }

    /// A history whose writer is gone, so it records nothing.
    #[cfg(all(test, unix))]
    pub(crate) fn stopped() -> Self {
        let (history, writer) = MessageHistory::stopped();
        Self {
            history,
            max_fanout: MessagingConfig::default().max_fanout,
            preview_secret: String::new(),
            _writer: writer,
        }
    }
}

/// Who sent a message from outside every session, as the hub attests it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSender {
    pub viewer: Option<SpaceId>,
    /// The name it sends under, such as `caudra message --from`.
    pub label: String,
    /// The ingress token it posted with.
    pub token: Option<MailTokenId>,
    /// The machine it sent from: the hub's own for ingress.
    pub node: SenderNode,
    /// Held for review even under the recipient's inbound policy `accept`.
    pub hold: bool,
    /// An app's handler, the only sender whose label may start with
    /// [`APP_LABEL_PREFIX`](super::super::script::APP_LABEL_PREFIX).
    pub app: bool,
    /// The message needs nothing from its readers, so it starts no turn.
    pub quiet: bool,
}

/// Which session an external message to a messaging name may reach.
#[derive(Clone, Copy)]
enum Bound<'a> {
    /// The session holding the name, or the name's queue.
    Any,
    /// Only the session of this id while it holds the name; no queue keeps it.
    Live(&'a str),
    /// Only this session: live under the name, else from the queue of the
    /// name it held last.
    Saved(SessionId),
}

impl<S: MailStore> MailRouter<S> {
    /// Sends `text` from `sender` to the session holding `alias`, or queues
    /// it until one does. With `bound`, only the session of that id while it
    /// holds `alias` gets it, and no queue keeps it. Only the hub calls this,
    /// for its own ingress and commands; a node's sends stay on the attested
    /// path. Under a retry `key` the sender used before, it answers what the
    /// first send got.
    pub async fn admit_external(
        &self,
        sender: &ExternalSender,
        alias: &str,
        bound: Option<&str>,
        text: &str,
        key: Option<String>,
    ) -> Result<Answered<PublishReceipt>, String> {
        let bound = bound.map_or(Bound::Any, Bound::Live);
        self.admit_bound(sender, alias, bound, text, key).await
    }

    async fn admit_bound(
        &self,
        sender: &ExternalSender,
        alias: &str,
        bound: Bound<'_>,
        text: &str,
        key: Option<String>,
    ) -> Result<Answered<PublishReceipt>, String> {
        let history = self.history()?;
        let (bare, agent) = match alias.split_once('#') {
            Some((alias, agent)) => (
                alias,
                Some(
                    agent
                        .parse::<AgentId>()
                        .map_err(|error| error.to_string())?,
                ),
            ),
            None => (alias, None),
        };
        let handle = parse_handle_address(bare)?;
        let target = match agent {
            Some(agent) => format!("{}#{agent}", handle_address(&handle)),
            None => handle_address(&handle),
        };
        check_text(text)?;
        let mut delivery = external_delivery(sender, PeerAudience::Direct, text)?;
        let refused = |reason: &str| {
            if reason != UNKNOWN_HANDLE || matches!(bound, Bound::Live(_)) {
                return Err(reason.to_owned());
            }
            Ok(Answered::fresh(PublishReceipt {
                message_id: delivery.message_id.clone(),
                audience: PeerAudience::Direct,
                recipients: vec![RecipientReceipt {
                    title: target.clone(),
                    target: String::new(),
                    handle: None,
                    status: STATUS_REFUSED.into(),
                    reason: Some(reason.into()),
                }],
                skipped: 0,
                queued: Vec::new(),
            }))
        };
        self.refresh_detached();
        let alias_key = {
            let mut state = lock(&self.0.state);
            if let Err(reason) = state.authorize(&target, &delivery) {
                return refused(reason);
            }
            state
                .alias_for(sender.viewer, &handle, agent)
                .map_err(str::to_owned)?
        };
        let router = &self.0;
        let now = (router.options.clock)();
        let request = key
            .map(|key| {
                let principal = sender.key_principal(&sender.label);
                KeyedRequest::new(principal, key, &target, &delivery)
            })
            .transpose()
            .map_err(|refusal| refusal.reason().to_owned())?;
        if let Some(request) = &request {
            let admitted = history
                .history
                .query({
                    let (request, run) = (request.clone(), Arc::clone(&router.options.run));
                    move |log| requests::reserve(log, &request, &run, now)
                })
                .await
                .map_err(|error| format!("{NOT_RECORDED}: {error}"))?
                .map_err(|refusal| refusal.reason().to_owned())?;
            if let Admitted::Earlier(earlier) = admitted {
                let earlier = match self.resend(request, *earlier, sender.viewer).await {
                    Ok(earlier) => earlier,
                    Err(reason) => return refused(reason),
                };
                return Ok(Answered {
                    answer: untargeted(earlier.publish_receipt()),
                    replay: Some(earlier.sender_route()),
                });
            }
        }
        self.refresh_detached();
        let (holder, frozen, node) = {
            let mut state = lock(&router.state);
            state.redact_sender(&mut delivery, split_scoped(&alias_key).0);
            let holder = state.alias_holder(&alias_key);
            let node = match (bound, &holder) {
                (Bound::Live(_) | Bound::Saved(_), Some(peer)) => {
                    state.recipient_node(&peer.target, sender.viewer)
                }
                _ => state.recipient_node(&target, sender.viewer),
            };
            (holder, state.qualified(&target, sender.viewer), node)
        };
        let route = match (bound, &holder) {
            (Bound::Any, _) | (Bound::Saved(_), None) => target.clone(),
            (Bound::Live(bound), Some(peer)) if peer.session_id.to_string() == bound => {
                peer.target.clone()
            }
            (Bound::Saved(session), Some(peer)) if peer.session_id == session => {
                peer.target.clone()
            }
            (Bound::Saved(_), Some(_)) => {
                return Err(format!("{SAVED_NAME_TAKEN} {}", handle_address(&handle)));
            }
            _ => return Err(format!("{NOT_BOUND_HOLDER} {}", handle_address(&handle))),
        };
        let saved = match bound {
            Bound::Saved(session) => Some(session),
            Bound::Any | Bound::Live(_) => None,
        };
        let local = sender
            .viewer
            .is_none_or(|space| space == split_scoped(&alias_key).0);
        let destination = Destination {
            target: target.clone(),
            session: holder.as_ref().map_or_else(
                || handle_address(&handle),
                |peer| peer.session_id.to_string(),
            ),
            title: holder
                .as_ref()
                .filter(|_| local)
                .map_or_else(|| target.clone(), |peer| peer.name.clone()),
            handle: local.then(|| handle.clone()),
            node: None,
        };
        let recipient = MessageRecipient {
            session: destination.session.clone(),
            name: holder
                .as_ref()
                .filter(|_| local)
                .map(|peer| peer.name.clone()),
            handle: destination.handle.clone(),
            space: None,
        };
        let stamp = root(&delivery);
        let entry = delivery.history_entry(now);
        let recorded = match &request {
            Some(request) => {
                let plan = Plan {
                    issued_ms: now,
                    stamp: stamp.clone(),
                    delivery: delivery.clone(),
                    destinations: vec![Destination {
                        target: frozen,
                        ..destination.clone()
                    }],
                    skipped: 0,
                    author: None,
                };
                let (request, run) = (request.clone(), Arc::clone(&router.options.run));
                history
                    .history
                    .query(move |log| {
                        requests::record_frozen(
                            log,
                            &request,
                            &run,
                            &entry,
                            &plan,
                            |log, freeze| {
                                log.record_routed_fan_out(
                                    &entry,
                                    None,
                                    [(&recipient, node.as_deref())],
                                    usize::MAX,
                                    0,
                                    Some(freeze),
                                    None,
                                )
                                .map(|recorded| recorded.seq)
                            },
                        )
                    })
                    .await
            }
            None => history.record_direct(entry, recipient, node).await.map(Ok),
        };
        recorded
            .map_err(|error| format!("{NOT_RECORDED}: {error}"))?
            .map_err(|refusal| refusal.reason().to_owned())?;
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let admission =
            lock(&router.state).route_for(&route, delivery, stamp, now, &router.options, saved);
        let sent = Arc::clone(router).settle(admission).await;
        history.history.receipt(
            sender_route,
            message_id.clone(),
            destination.session.clone(),
            sent.status.clone(),
            sent.reason.clone(),
        );
        if let Some(request) = request {
            let settled = Settled {
                run: Some(router.options.run.to_string()),
                outcomes: vec![(sent.status.clone(), sent.reason.clone())],
                queued: Vec::new(),
            };
            history
                .history
                .report(move |log| requests::settle(log, &request, settled));
        }
        Ok(Answered::fresh(untargeted(PublishReceipt {
            message_id,
            audience: PeerAudience::Direct,
            recipients: vec![destination.receipt(sent.status, sent.reason)],
            skipped: 0,
            queued: Vec::new(),
        })))
    }

    /// Publishes `text` from `sender` on `topic` to every listed session and
    /// persistent agent subscribed to it, up to the history's fan-out, and
    /// queues work for the consumer groups it feeds.
    pub async fn publish_external(
        &self,
        sender: &ExternalSender,
        topic: &str,
        text: &str,
        key: Option<String>,
    ) -> Result<Answered<PublishReceipt>, String> {
        let audience = PeerAudience::Topic {
            topic: topic.to_owned(),
        };
        self.fan_out_external(sender, audience, text, key).await
    }

    /// Sends `text` from `sender` to every listed session and subscribed
    /// persistent agent `audience` reaches, up to the history's fan-out, and
    /// queues work for the consumer groups a topic feeds.
    async fn fan_out_external(
        &self,
        sender: &ExternalSender,
        audience: PeerAudience,
        text: &str,
        key: Option<String>,
    ) -> Result<Answered<PublishReceipt>, String> {
        self.history()?;
        let delivery = external_delivery(sender, audience, text)?;
        let principal = sender.key_principal(&delivery.sender.name);
        let answered = self
            .fan_out(delivery, Publisher::External { principal }, key)
            .await
            .map_err(|refusal| refusal.reason)?;
        Ok(Answered {
            answer: untargeted(answered.answer),
            replay: answered.replay,
        })
    }

    /// Runs `command` from a client outside every session on the machine
    /// `node`, which the transport attests.
    pub async fn command(&self, node: SenderNode, command: MailCommand) -> CommandAnswer {
        self.run(node, command)
            .await
            .unwrap_or_else(CommandAnswer::refused)
    }

    async fn run(&self, node: SenderNode, command: MailCommand) -> Result<CommandAnswer, String> {
        self.refresh_detached();
        let (viewer, command) = match command {
            MailCommand::As { actor, request } => {
                let viewer = match actor {
                    MailActor::Owner => None,
                    MailActor::Session { session, space } => Some(
                        lock(&self.0.state)
                            .space_of(session, space)
                            .ok_or(SESSION_UNREACHABLE)?,
                    ),
                };
                (viewer, *request)
            }
            command => (Some(GENERAL), command),
        };
        if viewer.is_some()
            && !matches!(
                command,
                MailCommand::Send { .. }
                    | MailCommand::SendToSession { .. }
                    | MailCommand::Publish { .. }
                    | MailCommand::Broadcast { .. }
                    | MailCommand::Status
            )
            && lock(&self.0.state).tree()?.is_divided()
        {
            return Err("Run this command in your own terminal, outside a session.".into());
        }
        let script = |label: String, quiet: bool| ExternalSender {
            viewer,
            label,
            token: None,
            node: node.clone(),
            hold: false,
            app: false,
            quiet,
        };
        let now = (self.0.options.clock)();
        Ok(match command {
            MailCommand::As { .. } => return Err(SESSION_UNREACHABLE.into()),
            MailCommand::Send {
                from,
                to,
                text,
                key,
                quiet,
            } => receipt(
                self.admit_external(&script(from, quiet), &to, None, &text, key)
                    .await?,
            ),
            MailCommand::SendToSession {
                from,
                session,
                saved_name,
                text,
                key,
                quiet,
            } => {
                let (target, live) =
                    lock(&self.0.state).session_target(session, viewer, saved_name.as_deref())?;
                let id = session.to_string();
                let bound = if live {
                    Bound::Live(&id)
                } else {
                    Bound::Saved(session)
                };
                receipt(
                    self.admit_bound(&script(from, quiet), &target, bound, &text, key)
                        .await?,
                )
            }
            MailCommand::Publish {
                from,
                topic,
                text,
                key,
                quiet,
            } => receipt(
                self.publish_external(&script(from, quiet), &topic, &text, key)
                    .await?,
            ),
            MailCommand::Broadcast {
                from,
                text,
                key,
                quiet,
            } => receipt(
                self.fan_out_external(&script(from, quiet), PeerAudience::Broadcast, &text, key)
                    .await?,
            ),
            MailCommand::Log { channel, limit } => CommandAnswer::Log {
                entries: self.query(move |log| read_log(log, channel, limit)).await?,
            },
            MailCommand::Groups => CommandAnswer::Groups {
                groups: self.query(|log| log.groups()).await?,
            },
            MailCommand::Group { name } => CommandAnswer::Group {
                group: self.query(move |log| log.group(&name)).await?,
            },
            MailCommand::CreateGroup {
                name,
                patterns,
                policy,
            } => CommandAnswer::Group {
                group: self
                    .query(move |log| log.create_group(&name, &patterns, &policy, now))
                    .await?,
            },
            MailCommand::ChangeGroup { name, change } => CommandAnswer::Group {
                group: self
                    .query(move |log| log.change_group(&name, &change, now))
                    .await?,
            },
            MailCommand::DeleteGroup { name } => {
                self.query(move |log| log.delete_group(&name)).await?;
                CommandAnswer::Deleted
            }
            MailCommand::Work {
                filter,
                before,
                limit,
            } => CommandAnswer::Work {
                items: self
                    .query(move |log| {
                        if let Some(group) = &filter.group {
                            log.group(group)?;
                        }
                        let before = before
                            .map(|name| log.work_item(&name).map(|item| item.id))
                            .transpose()?;
                        log.work(&filter, before, rows(limit))
                    })
                    .await?,
            },
            MailCommand::WorkDetail { work } => CommandAnswer::WorkDetail {
                detail: self.query(move |log| log.work_detail(&work)).await?,
            },
            MailCommand::RetryWork { work } => {
                self.managed(move |log| log.retry_work(&work, now)).await?
            }
            MailCommand::HoldWork { work } => {
                self.managed(move |log| log.hold_work(&work, now)).await?
            }
            MailCommand::CancelWork { work } => {
                self.managed(move |log| log.cancel_work(&work, now)).await?
            }
            MailCommand::Status => CommandAnswer::Status {
                status: Box::new(self.status_in(Some(&node.id), viewer)),
            },
        })
    }

    /// Runs a person's change of one work item, which the inbox may list.
    async fn managed(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<WorkItem, MessageLogError> + Send + 'static,
    ) -> Result<CommandAnswer, String> {
        let item = self.query(job).await?;
        self.0.inbox_changed();
        Ok(CommandAnswer::WorkItem { item })
    }

    pub(super) fn history(&self) -> Result<&HubHistory, String> {
        self.0.history.as_ref().ok_or_else(|| NO_HUB_HISTORY.into())
    }

    async fn query<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
    ) -> Result<T, String> {
        self.history()?.history.query(job).await
    }

    /// Reads the rosters of this process's instances, draining what came
    /// back in the background, so the directory is current.
    pub(super) fn refresh_detached(&self) {
        for drain in self.refresh() {
            smol::spawn(drain).detach();
        }
    }
}

impl<S: MailStore> RouterState<S> {
    /// The listed session holding `alias`, if one is live.
    fn alias_holder(&self, alias: &str) -> Option<PeerInfo> {
        let owner = self.owners.get(alias)?;
        self.endpoints
            .get(&owner.endpoint)?
            .roster
            .iter()
            .find(|peer| {
                peer.session_id == owner.session && peer.alias_key().as_deref() == Some(alias)
            })
            .cloned()
    }

    fn session_target(
        &mut self,
        session: SessionId,
        viewer: Option<SpaceId>,
        saved: Option<&str>,
    ) -> Result<(String, bool), String> {
        let live = self
            .owners
            .iter()
            .filter(|(_, owner)| owner.session == session)
            .map(|(alias, _)| alias)
            .find(|alias| self.alias_holder(alias).is_some())
            .cloned();
        let (space, name) = match &live {
            Some(alias) => split_scoped(alias),
            None => (
                self.space_of(session, viewer.unwrap_or(GENERAL))
                    .ok_or(SESSION_UNREACHABLE)?,
                saved.ok_or(SESSION_UNREACHABLE)?,
            ),
        };
        if viewer.is_some_and(|viewer| viewer != space) {
            return Err(SESSION_UNREACHABLE.into());
        }
        let target = if viewer.is_none() && self.tree()?.is_divided() {
            let pin = self
                .store
                .pin(&scoped(space, name))?
                .ok_or(SESSION_UNREACHABLE)?;
            Destination::durable_target(name, pin.agent)
        } else {
            handle_address(name)
        };
        Ok((target, live.is_some()))
    }
}

pub(super) fn rows(limit: u32) -> usize {
    (limit as usize).min(MAX_COMMAND_ROWS)
}

fn read_log(
    log: &mut MessageLog,
    channel: LogChannel,
    limit: u32,
) -> Result<Vec<LogEntry>, MessageLogError> {
    let channel = match channel {
        LogChannel::All => HistoryChannel::All,
        LogChannel::Broadcast => HistoryChannel::Broadcast,
        LogChannel::Topics { pattern } => HistoryChannel::Topics(
            log.directory()?
                .into_iter()
                .map(|summary| summary.topic)
                .filter(|topic| pattern_matches(&pattern, split_scoped(topic).1))
                .collect(),
        ),
        LogChannel::With { handle } => HistoryChannel::Named(canonical_slug::<PeerName>(
            handle.strip_prefix(HANDLE_PREFIX).unwrap_or(&handle),
        )),
    };
    let messages = log.history(&channel, None, rows(limit))?;
    let seqs: Vec<i64> = messages.iter().map(|message| message.seq).collect();
    let mut deliveries = log.deliveries(&seqs)?;
    Ok(messages
        .into_iter()
        .map(|message| {
            let (own, rest) = deliveries
                .drain(..)
                .partition(|delivery| delivery.seq == message.seq);
            deliveries = rest;
            LogEntry {
                message,
                deliveries: own,
            }
        })
        .collect())
}

fn receipt(answered: Answered<PublishReceipt>) -> CommandAnswer {
    CommandAnswer::Receipt {
        receipt: answered.answer,
        replay: answered.replay.is_some(),
    }
}

/// `receipt` without the addresses a sender outside every session cannot
/// reach anyone at.
pub(super) fn untargeted(mut receipt: PublishReceipt) -> PublishReceipt {
    for recipient in &mut receipt.recipients {
        recipient.target.clear();
    }
    receipt
}

/// A delivery from `sender` on a fresh route nothing listens on, under the
/// session its label names, so nothing can reply to it.
fn external_delivery(
    sender: &ExternalSender,
    audience: PeerAudience,
    text: &str,
) -> Result<Delivery, String> {
    let label = match sender.app {
        true => check_label(&sender.label)?,
        false => parse_label(&sender.label)?,
    };
    Ok(Delivery {
        message_id: message_name()?,
        issued_ms: wall_ms(),
        target: String::new(),
        sender: Sender {
            route: Route {
                host: token()?,
                session: match sender.viewer {
                    Some(space) if space != GENERAL => script_session(&format!("{space}/{label}")),
                    _ => script_session(&label),
                },
                generation: token()?,
            },
            name: label,
            handle: None,
            canonical_cwd: None,
            mode: WireMode::Build,
            permission_mode: PermissionMode::Ask,
            external: true,
            hook: None,
            node: Some(sender.node.clone()),
            ingress_token: sender.token.map(|token| token.to_string()),
            viewer: sender.viewer,
            external_hold: sender.hold,
        },
        text: text.to_owned(),
        reply_to: None,
        reply_sender: None,
        audience,
        cause: None,
        chain: None,
        commission: None,
        thread: None,
        quiet: sender.quiet,
    })
}
