//! The hub's side of a `native` channel a linked process opens to attach to
//! a session (R-4BTRANSPORT). Only a process sharing the server's state opens
//! one: a remote node's link carries mail alone. The hub joins a session its
//! own host shows, and relays any other, header and bytes unchanged, to the
//! process that announced it, whose node admits it again under its own
//! policy. A session no process announced, as a private one never is, is
//! refused before any node hears of it. A `mail` channel goes to the hub's
//! mail router instead.

use std::pin::pin;
use std::sync::Arc;

use caudra_link::control::{Control, Message, SPACES_FEATURE};
use caudra_link::identity::Locator;
use caudra_link::{Acting, ChannelKind, CloseCode, Link, LinkError, OpenHeader, Responder};
use caudra_storage::id::SessionId;
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, copy, split};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::channels::{NativeHost, SessionSource, native_target, serve_native};
use super::mail::MAX_MAIL_CHANNELS_PER_LINK;
use super::spaces::MachineGate;
use super::{HubLink, LinkHub, NodeKind, blocking};
use crate::access::{Action, Refusal, Requester, Resource, Scope, Target, authorize};
use crate::node::Node;

/// Admits only `native`, `mail`, `memory`, `library`, `projects` and
/// `firewall` channels from a linked process. [`LinkHub`] then checks who
/// opened a native one and its address, the grant a mail or memory one
/// needs, and that it manages the node that opened a library, projects or
/// firewall one.
pub(super) fn admit_kind(header: &OpenHeader) -> Result<(), LinkError> {
    if [
        ChannelKind::Native,
        ChannelKind::Mail,
        ChannelKind::Memory,
        ChannelKind::Library,
        ChannelKind::Projects,
        ChannelKind::Firewall,
        ChannelKind::ComputerRevocations,
    ]
    .iter()
    .any(|kind| header.kind == kind.as_str())
    {
        Ok(())
    } else {
        Err(LinkError::Closed(CloseCode::PolicyDenied))
    }
}

impl LinkHub {
    /// Serves native channels to the sessions `sessions` shows from `node`,
    /// the server's own host, under the hub's own key.
    pub(crate) fn host_natively(&self, node: Arc<dyn Node>, sessions: Arc<dyn SessionSource>) {
        let host = NativeHost {
            node,
            sessions,
            node_key: self.acceptor.identity().node_id(),
        };
        if self.own.set(host).is_err() {
            tracing::warn!("the server's own host was handed to its link hub twice");
        }
    }

    /// Serves each channel process `instance` of node `id` opens on `link`
    /// until the link ends, refusing all but `mail` when `mail_only` or from
    /// a process not sharing the server's state. Every channel ends with it.
    pub(super) async fn open_channels(
        self: &Arc<Self>,
        id: &str,
        kind: NodeKind,
        instance: &Locator,
        link: &HubLink,
        mail_only: bool,
    ) {
        let takes_spaces = matches!(
            link.link.ready().await,
            Ok(negotiated) if negotiated.selected.features.contains(SPACES_FEATURE)
        );
        let mut channels = JoinSet::new();
        let mail_slots = Arc::new(Semaphore::new(MAX_MAIL_CHANNELS_PER_LINK));
        let revocations = Arc::new(Semaphore::new(1));
        loop {
            let opened = tokio::select! {
                opened = link.link.accept() => opened,
                _ = channels.join_next(), if !channels.is_empty() => continue,
            };
            let Ok((header, responder)) = opened else {
                return;
            };
            if header.kind == ChannelKind::Mail.as_str() {
                channels.spawn(Arc::clone(self).open_mail(
                    id.to_owned(),
                    kind,
                    instance.clone(),
                    responder,
                    link.link.control(),
                    Arc::clone(&mail_slots),
                ));
                continue;
            }
            if header.kind == ChannelKind::Memory.as_str() {
                channels.spawn(Arc::clone(self).open_memory(
                    id.to_owned(),
                    kind,
                    responder,
                    link.link.control(),
                ));
                continue;
            }
            if header.kind == ChannelKind::Library.as_str() {
                channels.spawn(Arc::clone(self).open_library(
                    id.to_owned(),
                    kind,
                    responder,
                    link.link.control(),
                ));
                continue;
            }
            if header.kind == ChannelKind::Projects.as_str() {
                channels.spawn(Arc::clone(self).open_projects(
                    id.to_owned(),
                    kind,
                    takes_spaces,
                    responder,
                    link.link.control(),
                ));
                continue;
            }
            if header.kind == ChannelKind::Firewall.as_str() {
                #[cfg(caudra_computers)]
                channels.spawn(Arc::clone(self).open_firewall(
                    id.to_owned(),
                    kind,
                    responder,
                    link.link.control(),
                ));
                #[cfg(not(caudra_computers))]
                let _ = responder.refuse(CloseCode::PolicyDenied);
                continue;
            }
            if header.kind == ChannelKind::ComputerRevocations.as_str() {
                if !mail_only
                    && kind == NodeKind::Remote
                    && header.controller == id
                    && let Ok(host) = id.parse()
                    && let Ok(slot) = Arc::clone(&revocations).try_acquire_owned()
                {
                    channels.spawn(Arc::clone(self).receive_revocations(host, responder, slot));
                } else {
                    let _ = responder.refuse(CloseCode::PolicyDenied);
                }
                continue;
            }
            if mail_only || kind != NodeKind::Local {
                tracing::debug!(node = %id, kind = header.kind, "refused a channel from a link that carries only mail");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                continue;
            }
            channels.spawn(Arc::clone(self).open_channel(
                id.to_owned(),
                instance.clone(),
                header,
                responder,
                link.link.control(),
            ));
        }
    }

    /// Serves a native channel process `instance` opened, as the hub acting
    /// for that process, whatever the process said it acts for.
    async fn open_channel(
        self: Arc<Self>,
        id: String,
        instance: Locator,
        header: OpenHeader,
        responder: Responder,
        control: Control,
    ) {
        let header = header.on_behalf_of(Some(Acting::Local {
            instance: instance.clone(),
        }));
        let Some(address) = header.session.as_deref() else {
            return self.serve_directory(&id, &instance, responder).await;
        };
        let target = native_target(address);
        let own = self
            .own
            .get()
            .filter(|own| target.is_some_and(|(node, _)| node == own.node_key));
        let runs_here = match (own, target) {
            (Some(own), Some((_, session))) => shows(own, session).await,
            _ => false,
        };
        let holder = target
            .filter(|_| !runs_here)
            .and_then(|(node, session)| self.holder(&node.to_string(), session));
        let requester = Requester::Local;
        match (holder, own) {
            (Some(Ok((holder, gate))), _) => match gate.ready().await {
                Ok(()) => relay(header, responder, control, holder, gate.lost()).await,
                Err(_) => {
                    let _ = responder.refuse(CloseCode::PolicyDenied);
                }
            },
            (Some(Err(refusal)), _) => {
                let _ = responder.refuse(refusal.close_code());
            }
            (None, Some(own)) => {
                let own_id = own.node_key.to_string();
                let target = Target {
                    id: &own_id,
                    scopes: &Scope::all(),
                };
                match authorize(requester, target, Resource::Native, Action::Change) {
                    Ok(()) => {
                        serve_native(header, responder, own.clone(), control, None, None).await
                    }
                    Err(refusal) => {
                        let _ = responder.refuse(refusal.close_code());
                    }
                }
            }
            (None, None) => {
                tracing::debug!(node = %id, "refused a native channel to a session no process shows");
                let _ = responder.refuse(CloseCode::PolicyDenied);
            }
        }
    }

    /// The link of the process of node `node` that announced `session`, and
    /// the gate to it, while it is linked, once the hub lets a process of
    /// this machine attach to the node's sessions.
    fn holder(
        &self,
        node: &str,
        session: SessionId,
    ) -> Option<Result<(Link, MachineGate), Refusal>> {
        let linked = self.linked();
        let holding = linked.get(node)?;
        let link = holding.holder(session)?.link.link.clone();
        let target = Target {
            id: node,
            scopes: &holding.scopes,
        };
        let gate = self.gate(holding);
        Some(
            authorize(Requester::Local, target, Resource::Native, Action::Change)
                .map(|()| (link, gate)),
        )
    }
}

/// Whether the server's own `host` runs `session`, so holds its lease. A process sharing the
/// server's key that let the session go, as moving it to the server does, still announces it
/// until its next inventory, and would refuse a channel relayed to it.
async fn shows(host: &NativeHost, session: SessionId) -> bool {
    let sessions = Arc::clone(&host.sessions);
    blocking(move || sessions.sessions().iter().any(|shown| shown.id == session))
        .await
        .unwrap_or(false)
}

/// Opens `header` on `holder` as the opener sent it, then copies what each
/// side sends to the other unchanged, closing each side once the other has
/// said all it will, until both have. A side that fails, the holder's link
/// ending, a relay dropped as the opener's link ends, or `revoked`
/// resolving with why, ends both, each told why on its link's `control`.
/// The opener is refused with why when `revoked` resolves before the holder
/// answered.
pub(super) async fn relay(
    header: OpenHeader,
    responder: Responder,
    control: Control,
    holder: Link,
    revoked: impl Future<Output = CloseCode>,
) {
    let mut revoked = pin!(revoked);
    let opened = tokio::select! {
        biased;
        code = &mut revoked => Err(code),
        opened = holder.open(header) => opened.map_err(|error| {
            tracing::debug!(%error, "the holder refused a relayed channel");
            error.close_code()
        }),
    };
    let relayed = match opened {
        Ok(relayed) => relayed,
        Err(code) => {
            let _ = responder.refuse(code);
            return;
        }
    };
    let Ok(opened) = responder.accept().await else {
        return;
    };
    let mut ends = Ends {
        ends: [(control, opened.id()), (holder.control(), relayed.id())],
        code: Some(CloseCode::LinkLost),
    };
    let (from_opener, mut to_opener) = split(opened);
    let (from_holder, mut to_holder) = split(relayed);
    let upstream = async {
        copy(from_opener, &mut to_holder).await?;
        to_holder.close().await
    };
    let downstream = async {
        copy(from_holder, &mut to_opener).await?;
        to_opener.close().await
    };
    ends.code = tokio::select! {
        relayed = future::try_zip(upstream, downstream) => relayed
            .map_err(|error| {
                tracing::debug!(%error, "a relayed channel failed");
                error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<LinkError>())
                    .map_or(CloseCode::LinkLost, LinkError::close_code)
            })
            .err(),
        code = revoked => Some(code),
    };
}

/// Both channels of a relay, by the control of each one's link, told with
/// `code` that the relay ended unless both sides closed.
struct Ends {
    ends: [(Control, u32); 2],
    code: Option<CloseCode>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        let Some(code) = &self.code else {
            return;
        };
        for (control, channel) in &self.ends {
            let _ = control.send(Message::ChannelClosed {
                channel: channel.to_string(),
                code: code.clone(),
            });
        }
    }
}
