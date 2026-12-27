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
    HistoryChannel, MessageAudience, MessageLog, MessageLogError, MessageRecipient, StoredMessage,
    WorkFilter, WorkGroup, WorkItem,
};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::{
    GENERAL, PATH_SEPARATOR, SpaceError, SpaceTree, scoped, split_scoped,
};

use super::super::commission::agent_address;
use super::super::history::{HistoryWriter, MessageHistory};
use super::super::mail::{
    Answered, CommandAnswer, LogChannel, LogEntry, MailActor, MailCommand, SenderNode,
};
use super::super::script::{check_label, parse_label, script_session};
use super::super::topics::pattern_matches;
use super::super::{
    Delivery, HANDLE_PREFIX, NOT_RECORDED, PeerInfo, PublishReceipt, Route, Sender, WireMode,
    check_text, handle_address, lock, message_name, parse_handle, split_agent, token, wall_ms,
};
use super::ledger::{Destination, Publisher};
use super::requests::{self, Admitted, KeyedRequest, Plan, Settled};
use super::{MailRouter, MailStore, QueueRefusal, RouterState, root};

pub const NO_HUB_HISTORY: &str =
    "This hub keeps no message history, so it takes no mail from outside a session";
pub const NOT_BOUND_HOLDER: &str = "the session the app was bound to no longer holds";
pub const SAVED_NAME_TAKEN: &str =
    "Another session now holds the messaging name this session saved:";
pub const SESSION_UNREACHABLE: &str = "No live session has this id and it saved no messaging name, so nothing can receive the message";
/// Why an agent's session gets no answer to a command that reads or changes
/// what other spaces have.
pub const OWNER_ONLY: &str = "Run this command in your own terminal, outside a session.";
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

/// Whom a sender outside every session writes to.
struct Named {
    /// The name, after its space when the hub's owner gave one.
    written: String,
    handle: String,
    agent: Option<AgentId>,
}

impl Named {
    /// Reads `name` or `name#agt_id`, and after `Space/` only from the
    /// hub's `owner`.
    fn parse(address: &str, owner: bool) -> Result<Self, String> {
        let name = address.strip_prefix(HANDLE_PREFIX).unwrap_or(address);
        let (space, name) = name
            .rsplit_once(PATH_SEPARATOR)
            .filter(|_| owner)
            .map_or((None, name), |(space, name)| (Some(space), name));
        let (name, agent) = split_agent(name).map_err(|error| error.to_string())?;
        let handle = parse_handle(name)?;
        Ok(Self {
            written: space.map_or_else(
                || handle.clone(),
                |space| format!("{space}{PATH_SEPARATOR}{handle}"),
            ),
            handle,
            agent,
        })
    }

    fn address(&self, name: &str) -> String {
        match &self.agent {
            Some(agent) => agent_address(name, agent),
            None => handle_address(name),
        }
    }
}

/// Where a message from outside every session goes, and how the history and
/// the receipt name its recipient.
struct Placed {
    route: String,
    destination: Destination,
    recipient: MessageRecipient,
    node: Option<String>,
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
        let router = &self.0;
        let owner = sender.viewer.is_none();
        let named = Named::parse(alias, owner)?;
        check_text(text)?;
        let mut delivery = external_delivery(sender, PeerAudience::Direct, text)?;
        let answer = |mut receipt: PublishReceipt, destinations: &[Destination]| {
            if owner {
                let tree = lock(&router.state).tree().unwrap_or_default();
                show_recipients(&tree, &mut receipt, destinations);
            }
            // A repeat may answer for what the owner sent to another space.
            for (recipient, destination) in receipt.recipients.iter_mut().zip(destinations) {
                let space = destination.space.unwrap_or(GENERAL);
                if sender.viewer.is_some_and(|viewer| viewer != space) {
                    recipient.title = handle_address(&named.handle);
                }
            }
            untargeted(receipt)
        };
        let now = (router.options.clock)();
        let request = key
            .map(|key| {
                let principal = sender.key_principal(&delivery.sender.name);
                KeyedRequest::new(principal, key, &named.address(&named.written), &delivery)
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
                let earlier = self.resend(request, *earlier, sender.viewer).await;
                return Ok(Answered {
                    answer: answer(earlier.publish_receipt(), &earlier.plan.destinations),
                    replay: Some(earlier.sender_route()),
                });
            }
        }
        self.refresh_detached();
        let placed = lock(&router.state).place_external(&mut delivery, &named, bound);
        let Placed {
            route,
            destination,
            recipient,
            node,
        } = match placed {
            Ok(placed) => placed,
            Err(refusal) => {
                if let Some(request) = request {
                    history
                        .history
                        .report(move |log| requests::abandon(log, &request));
                }
                return Err(refusal.publish_refusal().reason);
            }
        };
        let saved = match bound {
            Bound::Saved(session) => Some(session),
            Bound::Any | Bound::Live(_) => None,
        };
        let stamp = root(&delivery);
        let entry = delivery.history_entry(now);
        let recorded = match &request {
            Some(request) => {
                let plan = Plan {
                    issued_ms: now,
                    stamp: stamp.clone(),
                    delivery: delivery.clone(),
                    destinations: vec![destination.clone()],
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
        let receipt = PublishReceipt {
            message_id,
            audience: PeerAudience::Direct,
            recipients: vec![destination.receipt(sent.status, sent.reason)],
            skipped: 0,
            queued: Vec::new(),
        };
        Ok(Answered::fresh(answer(receipt, &[destination])))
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
        let own = node.id == self.0.hub.id;
        let (tree, viewer, command) = {
            let mut state = lock(&self.0.state);
            let tree = state.tree()?;
            let (viewer, command) = match command {
                MailCommand::As {
                    actor: MailActor::Owner,
                    request,
                } => (None, *request),
                MailCommand::As {
                    actor: MailActor::Session { session, space },
                    request,
                } => {
                    let space = state
                        .assigned(&tree, own, session, space)?
                        .ok_or(SESSION_UNREACHABLE)?;
                    (Some(space), *request)
                }
                command => (Some(GENERAL), command),
            };
            (tree, viewer, command)
        };
        if viewer.is_some()
            && tree.is_divided()
            && !matches!(
                command,
                MailCommand::Send { .. }
                    | MailCommand::SendToSession { .. }
                    | MailCommand::Publish { .. }
                    | MailCommand::Broadcast { .. }
                    | MailCommand::Status
            )
        {
            return Err(OWNER_ONLY.into());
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
        let group = |mut group: WorkGroup| {
            group.name = tree.name(&group.name);
            CommandAnswer::Group { group }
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
                let (target, live) = lock(&self.0.state).session_target(
                    own,
                    session,
                    viewer,
                    saved_name.as_deref(),
                )?;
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
            MailCommand::Log { channel, limit } => {
                let channel = keyed(&tree, channel).map_err(|error| error.to_string())?;
                let tree = Arc::clone(&tree);
                CommandAnswer::Log {
                    entries: self
                        .query(move |log| read_log(log, &tree, channel, limit))
                        .await?,
                }
            }
            MailCommand::Groups => {
                let mut groups = self.query(|log| log.groups()).await?;
                for group in &mut groups {
                    group.name = tree.name(&group.name);
                }
                CommandAnswer::Groups { groups }
            }
            MailCommand::Group { name } => group(
                self.on_group(&tree, &name, |log, key| log.group(key))
                    .await?,
            ),
            MailCommand::CreateGroup {
                name,
                patterns,
                policy,
            } => group(
                self.on_group(&tree, &name, move |log, key| {
                    log.create_group(key, &patterns, &policy, now)
                })
                .await?,
            ),
            MailCommand::ChangeGroup { name, change } => group(
                self.on_group(&tree, &name, move |log, key| {
                    log.change_group(key, &change, now)
                })
                .await?,
            ),
            MailCommand::DeleteGroup { name } => {
                self.on_group(&tree, &name, |log, key| log.delete_group(key))
                    .await?;
                CommandAnswer::Deleted
            }
            MailCommand::Work {
                filter,
                before,
                limit,
            } => {
                let list = move |log: &mut MessageLog, filter: &WorkFilter| {
                    let before = before
                        .map(|name| log.work_item(&name).map(|item| item.id))
                        .transpose()?;
                    log.work(None, filter, before, rows(limit))
                };
                let mut items = match filter.group.clone() {
                    Some(group) => {
                        self.on_group(&tree, &group, move |log, key| {
                            log.group(key)?;
                            let group = Some(key.to_owned());
                            list(log, &WorkFilter { group, ..filter })
                        })
                        .await?
                    }
                    None => self.query(move |log| list(log, &filter)).await?,
                };
                for item in &mut items {
                    show_item(&tree, item);
                }
                CommandAnswer::Work { items }
            }
            MailCommand::WorkDetail { work } => {
                let mut detail = self.query(move |log| log.work_detail(&work)).await?;
                show_item(&tree, &mut detail.item);
                CommandAnswer::WorkDetail { detail }
            }
            MailCommand::RetryWork { work } => {
                self.managed(&tree, move |log| log.retry_work(&work, now))
                    .await?
            }
            MailCommand::HoldWork { work } => {
                self.managed(&tree, move |log| log.hold_work(&work, now))
                    .await?
            }
            MailCommand::CancelWork { work } => {
                self.managed(&tree, move |log| log.cancel_work(&work, now))
                    .await?
            }
            MailCommand::Status => CommandAnswer::Status {
                status: Box::new(self.status_in(Some(&node.id), viewer)),
            },
        })
    }

    /// Runs a person's change of one work item, which the inbox may list.
    async fn managed(
        &self,
        tree: &SpaceTree,
        job: impl FnOnce(&mut MessageLog) -> Result<WorkItem, MessageLogError> + Send + 'static,
    ) -> Result<CommandAnswer, String> {
        let mut item = self.query(job).await?;
        show_item(tree, &mut item);
        self.0.inbox_changed();
        Ok(CommandAnswer::WorkItem { item })
    }

    /// Runs `job` on the key of the consumer group a person calls `name`,
    /// as they call one of another space `Space/name`.
    async fn on_group<T: Send + 'static>(
        &self,
        tree: &SpaceTree,
        name: &str,
        job: impl FnOnce(&mut MessageLog, &str) -> Result<T, MessageLogError> + Send + 'static,
    ) -> Result<T, String> {
        let key = tree.key(name).map_err(|error| error.to_string())?;
        self.query({
            let key = key.clone();
            move |log| job(log, &key)
        })
        .await
        .map_err(|error| error.replace(&key, name))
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

    /// Where `delivery` goes to reach `named` under `bound`. The hub's owner
    /// sends from the space of whoever they name. A name the sender may not
    /// reach is placed as one nobody holds.
    fn place_external(
        &mut self,
        delivery: &mut Delivery,
        named: &Named,
        bound: Bound<'_>,
    ) -> Result<Placed, QueueRefusal> {
        let viewer = match delivery.sender.viewer {
            Some(space) => space,
            None => self.owner_space(named)?,
        };
        delivery.sender.viewer = Some(viewer);
        let handle = handle_address(&named.handle);
        let target = named.address(&named.handle);
        let key = self
            .alias_for(Some(viewer), &named.handle, named.agent)
            .map_err(QueueRefusal::Store)?;
        let home = split_scoped(&key).0;
        let reached = home == viewer || self.authorize(&target, delivery).is_ok();
        let holder = self.alias_holder(&key).filter(|_| reached);
        let route = match (bound, &holder) {
            (Bound::Any, _) | (Bound::Saved(_), None) => target.clone(),
            (Bound::Live(bound), Some(peer)) if peer.session_id.to_string() == bound => {
                peer.target.clone()
            }
            (Bound::Saved(session), Some(peer)) if peer.session_id == session => {
                peer.target.clone()
            }
            (Bound::Saved(_), Some(_)) => {
                return Err(QueueRefusal::Refused(format!(
                    "{SAVED_NAME_TAKEN} {handle}"
                )));
            }
            _ => {
                return Err(QueueRefusal::Refused(format!(
                    "{NOT_BOUND_HOLDER} {handle}"
                )));
            }
        };
        let node = reached
            .then(|| self.recipient_node(&route, Some(viewer)))
            .flatten();
        let space = if reached { home } else { viewer };
        let recipient = MessageRecipient {
            session: holder
                .as_ref()
                .map_or_else(|| handle.clone(), |peer| peer.session_id.to_string()),
            name: holder.as_ref().map(|peer| peer.name.clone()),
            handle: Some(named.handle.clone()),
            space: Some(space),
        };
        let destination = Destination {
            target: self.qualified(&target, Some(viewer)),
            session: recipient.session.clone(),
            title: holder.map_or(handle, |peer| peer.name),
            handle: recipient.handle.clone(),
            node: None,
            space: (space != GENERAL).then_some(space),
        };
        Ok(Placed {
            route,
            destination,
            recipient,
            node,
        })
    }

    /// The space of whom the hub's owner means by `named`.
    fn owner_space(&mut self, named: &Named) -> Result<SpaceId, QueueRefusal> {
        let key = if named.agent.is_none()
            && let Some(spaces) = self.store.spaces()
        {
            spaces.owner_alias(&named.written, false)?
        } else {
            self.alias_for(None, &named.handle, named.agent)
                .map_err(QueueRefusal::Store)?
        };
        Ok(split_scoped(&key).0)
    }

    fn session_target(
        &mut self,
        own: bool,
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
                self.closed_space(own, session, viewer)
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

/// `channel` with the key the history keeps for what a person named. After
/// `General/` it names that space too, since a bare name means every space.
fn keyed(tree: &SpaceTree, channel: LogChannel) -> Result<LogChannel, SpaceError> {
    let key = |written: &str, spelled: fn(&str) -> String| -> Result<String, SpaceError> {
        let key = tree.key(written)?;
        let (space, name) = split_scoped(&key);
        let name = spelled(name);
        Ok(if written.contains(PATH_SEPARATOR) {
            format!("{space}{PATH_SEPARATOR}{name}")
        } else {
            name
        })
    };
    Ok(match channel {
        LogChannel::Topics { pattern } => LogChannel::Topics {
            pattern: key(&pattern, str::to_owned)?,
        },
        LogChannel::With { handle } => LogChannel::With {
            handle: key(
                handle.strip_prefix(HANDLE_PREFIX).unwrap_or(&handle),
                canonical_slug::<PeerName>,
            )?,
        },
        channel => channel,
    })
}

/// The newest messages on `channel`, each with its deliveries, every name of
/// another space than General after its space. A pattern or a name without a
/// space selects from all of them.
fn read_log(
    log: &mut MessageLog,
    tree: &SpaceTree,
    channel: LogChannel,
    limit: u32,
) -> Result<Vec<LogEntry>, MessageLogError> {
    let channel = match channel {
        LogChannel::All => HistoryChannel::All,
        LogChannel::Broadcast => HistoryChannel::Broadcast,
        LogChannel::Topics { pattern } => {
            let everywhere = !pattern.contains(PATH_SEPARATOR);
            let (space, pattern) = split_scoped(&pattern);
            HistoryChannel::Topics(
                log.directory()?
                    .into_iter()
                    .map(|summary| summary.topic)
                    .filter(|topic| {
                        let (home, name) = split_scoped(topic);
                        (everywhere || space == home) && pattern_matches(pattern, name)
                    })
                    .collect(),
            )
        }
        LogChannel::With { handle } => HistoryChannel::Named(handle),
    };
    let messages = log.history(&channel, None, rows(limit))?;
    let seqs: Vec<i64> = messages.iter().map(|message| message.seq).collect();
    let mut deliveries = log.deliveries(&seqs)?;
    for delivery in &mut deliveries {
        show_handle(tree, delivery.space, &mut delivery.recipient_handle);
    }
    Ok(messages
        .into_iter()
        .map(|mut message| {
            show_message(tree, &mut message);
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

pub(super) fn show_item(tree: &SpaceTree, item: &mut WorkItem) {
    item.group = tree.name(&item.group);
    show_message(tree, &mut item.message);
}

fn show_message(tree: &SpaceTree, stored: &mut StoredMessage) {
    let message = &mut stored.message;
    if let MessageAudience::Topic(topic) = &mut message.audience {
        *topic = tree.name(topic);
    }
    show_handle(tree, message.sender.space, &mut message.sender.handle);
}

/// Writes the space each recipient of `receipt` is in before its messaging
/// name, for the hub's owner.
pub(super) fn show_recipients(
    tree: &SpaceTree,
    receipt: &mut PublishReceipt,
    destinations: &[Destination],
) {
    for (recipient, destination) in receipt.recipients.iter_mut().zip(destinations) {
        show_handle(tree, destination.space, &mut recipient.handle);
    }
}

fn show_handle(tree: &SpaceTree, space: Option<SpaceId>, handle: &mut Option<String>) {
    if let (Some(space), Some(handle)) = (space, handle) {
        *handle = tree.name(&scoped(space, handle));
    }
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
