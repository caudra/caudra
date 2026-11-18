//! Mail from outside every session: a script through `caudra message`, or a
//! machine through an ingress token. The hub builds the sender itself,
//! records the message in its own history, and routes it like any other;
//! nothing a client sends names who it is beyond its label.

use std::sync::Arc;

use caudra_config::MessagingConfig;
use caudra_providers::PeerAudience;
use caudra_storage::StateDir;
use caudra_storage::id::{AgentId, MailTokenId};
use caudra_storage::messages::{HistoryChannel, MessageLog, MessageLogError, MessageRecipient};
use caudra_storage::sessions::PermissionMode;

use super::super::history::{HistoryWriter, MessageHistory};
use super::super::mail::{CommandAnswer, LogChannel, LogEntry, MailCommand, SenderNode};
use super::super::script::{parse_label, script_session};
use super::super::topics::pattern_matches;
use super::super::{
    Delivery, HANDLE_PREFIX, NOT_RECORDED, PeerInfo, PublishReceipt, RecipientReceipt, Route,
    SendReceipt, Sender, WireMode, audience_members, check_publication, check_text, handle_address,
    lock, message_name, parse_handle_address, recipient_room, token, wall_ms,
};
use super::{MailRouter, MailStore, RouterState, root};

pub const NO_HUB_HISTORY: &str =
    "This hub keeps no message history, so it takes no mail from outside a session";
/// The most messages or work items one command answers with.
pub const MAX_COMMAND_ROWS: usize = 500;

/// The message history and consumer groups of the hub's own database.
pub struct HubHistory {
    history: MessageHistory,
    max_fanout: usize,
    /// Declared after `history`, so the queue closes before the join.
    _writer: HistoryWriter,
}

impl HubHistory {
    pub fn open(state: &StateDir, messaging: &MessagingConfig) -> Result<Self, String> {
        let (history, writer) = MessageHistory::open(state, messaging)?;
        Ok(Self {
            history,
            max_fanout: messaging.max_fanout,
            _writer: writer,
        })
    }
}

/// Who sent a message from outside every session, as the hub attests it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSender {
    /// The name it sends under, such as `caudra message --from`.
    pub label: String,
    /// The ingress token it posted with.
    pub token: Option<MailTokenId>,
    /// The machine it sent from: the hub's own for ingress.
    pub node: SenderNode,
    /// Held for review even under the recipient's inbound policy `accept`.
    pub hold: bool,
}

impl<S: MailStore> MailRouter<S> {
    /// Sends `text` from `sender` to the session holding `alias`, or queues
    /// it until one does. Only the hub calls this, for its own ingress and
    /// commands; a node's sends stay on the attested path.
    pub async fn admit_external(
        &self,
        sender: &ExternalSender,
        alias: &str,
        text: &str,
    ) -> Result<PublishReceipt, String> {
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
        let delivery = external_delivery(sender, PeerAudience::Direct, text)?;
        self.refresh_detached();
        let router = &self.0;
        let holder = lock(&router.state).alias_holder(&handle);
        let recipient = MessageRecipient {
            session: holder.as_ref().map_or_else(
                || handle_address(&handle),
                |peer| peer.session_id.to_string(),
            ),
            name: holder.as_ref().map(|peer| peer.name.clone()),
            handle: Some(handle.clone()),
        };
        history
            .history
            .record(delivery.history_entry(), vec![recipient.clone()])
            .await
            .map_err(|error| format!("{NOT_RECORDED}: {error}"))?;
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let admission = {
            let now = (router.options.clock)();
            let stamp = root(&delivery);
            lock(&router.state).route(&target, delivery, stamp, now, &router.options)
        };
        let sent = Arc::clone(router).settle(admission).await;
        history.history.receipt(
            sender_route,
            message_id.clone(),
            recipient.session,
            sent.status.clone(),
            sent.reason.clone(),
        );
        Ok(PublishReceipt {
            message_id,
            audience: PeerAudience::Direct,
            recipients: vec![recipient_receipt(
                recipient.name.unwrap_or_else(|| handle_address(&handle)),
                Some(handle),
                sent,
            )],
            skipped: 0,
            queued: Vec::new(),
        })
    }

    /// Publishes `text` from `sender` on `topic` to every listed session
    /// subscribed to it, up to the history's fan-out, and queues work for
    /// the consumer groups it feeds.
    pub async fn publish_external(
        &self,
        sender: &ExternalSender,
        topic: &str,
        text: &str,
    ) -> Result<PublishReceipt, String> {
        let audience = PeerAudience::Topic {
            topic: topic.to_owned(),
        };
        self.fan_out_external(sender, audience, text).await
    }

    /// Sends `text` from `sender` to every listed session `audience`
    /// reaches, up to the history's fan-out, and queues work for the
    /// consumer groups a topic feeds.
    async fn fan_out_external(
        &self,
        sender: &ExternalSender,
        audience: PeerAudience,
        text: &str,
    ) -> Result<PublishReceipt, String> {
        let history = self.history()?;
        check_publication(&audience, text)?;
        let groups = history
            .history
            .group_destinations(&audience)
            .await
            .map_err(|error| format!("{NOT_RECORDED}: {error}"))?;
        let room = recipient_room(groups, history.max_fanout)?;
        self.refresh_detached();
        let router = &self.0;
        let listed = lock(&router.state).listed();
        let (selected, skipped) = audience_members(listed, &audience, room);
        let template = external_delivery(sender, audience, text)?;
        let recipients = selected
            .iter()
            .map(|peer| MessageRecipient {
                session: peer.session_id.to_string(),
                name: Some(peer.name.clone()),
                handle: peer.handle.clone(),
            })
            .collect();
        let queued = history
            .history
            .record_publication(
                template.history_entry(),
                recipients,
                history.max_fanout.saturating_sub(selected.len()),
            )
            .await
            .and_then(|recorded| recorded.map_err(|refusal| refusal.to_string()))
            .map_err(|error| format!("{NOT_RECORDED}: {error}"))?;
        let admissions: Vec<_> = {
            let now = (router.options.clock)();
            let stamp = root(&template);
            let mut state = lock(&router.state);
            selected
                .iter()
                .map(|peer| {
                    state.route(
                        &peer.target,
                        template.clone(),
                        stamp.clone(),
                        now,
                        &router.options,
                    )
                })
                .collect()
        };
        let sender_route = template.sender.route.target();
        let mut receipts = Vec::with_capacity(selected.len());
        for (peer, admission) in selected.into_iter().zip(admissions) {
            let sent = Arc::clone(router).settle(admission).await;
            history.history.receipt(
                sender_route.clone(),
                template.message_id.clone(),
                peer.session_id.to_string(),
                sent.status.clone(),
                sent.reason.clone(),
            );
            receipts.push(recipient_receipt(peer.name, peer.handle, sent));
        }
        Ok(PublishReceipt {
            message_id: template.message_id,
            audience: template.audience,
            recipients: receipts,
            skipped,
            queued,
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
        let script = |label: String| ExternalSender {
            label,
            token: None,
            node: node.clone(),
            hold: false,
        };
        let now = (self.0.options.clock)();
        Ok(match command {
            MailCommand::Send { from, to, text } => CommandAnswer::Receipt {
                receipt: self.admit_external(&script(from), &to, &text).await?,
            },
            MailCommand::Publish { from, topic, text } => CommandAnswer::Receipt {
                receipt: self.publish_external(&script(from), &topic, &text).await?,
            },
            MailCommand::Broadcast { from, text } => CommandAnswer::Receipt {
                receipt: self
                    .fan_out_external(&script(from), PeerAudience::Broadcast, &text)
                    .await?,
            },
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
            MailCommand::RetryWork { work } => CommandAnswer::WorkItem {
                item: self.query(move |log| log.retry_work(&work, now)).await?,
            },
            MailCommand::HoldWork { work } => CommandAnswer::WorkItem {
                item: self.query(move |log| log.hold_work(&work, now)).await?,
            },
            MailCommand::CancelWork { work } => CommandAnswer::WorkItem {
                item: self.query(move |log| log.cancel_work(&work, now)).await?,
            },
        })
    }

    fn history(&self) -> Result<&HubHistory, String> {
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
    fn refresh_detached(&self) {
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
            .find(|peer| self.owns(owner.endpoint, peer))
            .filter(|peer| peer.session_id == owner.session)
            .cloned()
    }
}

fn rows(limit: u32) -> usize {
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
                .filter(|topic| pattern_matches(&pattern, topic))
                .collect(),
        ),
        LogChannel::With { handle } => HistoryChannel::Named(
            handle
                .strip_prefix(HANDLE_PREFIX)
                .unwrap_or(&handle)
                .to_owned(),
        ),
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

fn recipient_receipt(title: String, handle: Option<String>, sent: SendReceipt) -> RecipientReceipt {
    RecipientReceipt {
        target: String::new(),
        title,
        handle,
        status: sent.status,
        reason: sent.reason,
    }
}

/// A delivery from `sender` on a fresh route nothing listens on, under the
/// session its label names, so nothing can reply to it.
fn external_delivery(
    sender: &ExternalSender,
    audience: PeerAudience,
    text: &str,
) -> Result<Delivery, String> {
    let label = parse_label(&sender.label)?;
    Ok(Delivery {
        message_id: message_name()?,
        issued_ms: wall_ms(),
        target: String::new(),
        sender: Sender {
            route: Route {
                host: token()?,
                session: script_session(&label),
                generation: token()?,
            },
            name: label,
            handle: None,
            canonical_cwd: None,
            mode: WireMode::Build,
            permission_mode: PermissionMode::Ask,
            external: true,
            automation: None,
            node: Some(sender.node.clone()),
            ingress_token: sender.token.map(|token| token.to_string()),
            external_hold: sender.hold,
        },
        text: text.to_owned(),
        reply_to: None,
        reply_sender: None,
        audience,
        cause: None,
        chain: None,
    })
}
