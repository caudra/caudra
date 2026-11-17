//! The hub's side of a `native` channel a linked process opens to attach to
//! a session (R-4BTRANSPORT). Only a process whose node holds the `tui`
//! grant opens one. The hub joins a session its own host shows, and relays
//! any other, header and bytes unchanged, to the process that announced it,
//! whose node admits it again under its own policy. A session no process
//! announced, as a private one never is, is refused before any node hears
//! of it. A `mail` channel goes to the hub's mail router instead.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use caudra_link::control::{Control, Message};
use caudra_link::identity::Locator;
use caudra_link::{ChannelKind, CloseCode, Link, LinkError, OpenHeader, Responder};
use caudra_storage::id::SessionId;
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, copy, split};
use tokio::task::JoinSet;

use super::channels::{NativeHost, SessionSource, native_target, serve_native};
use super::registry::{TUI_GRANT, node_id};
use super::{HubLink, LinkHub, NodeKind, blocking};
use crate::node::Node;

/// Admits only `native` and `mail` channels from a linked process.
/// [`LinkHub`] then checks the grant and the address of a native one, and the
/// service a mail one needs.
pub(super) fn admit_kind(header: &OpenHeader) -> Result<(), LinkError> {
    if [ChannelKind::Native, ChannelKind::Mail]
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
            node_key: node_id(self.acceptor.identity()),
        };
        if self.own.set(host).is_err() {
            tracing::warn!("the server's own host was handed to its link hub twice");
        }
    }

    /// Serves each channel process `instance` of node `id` opens on `link`
    /// until the link ends, refusing all but `mail` when `mail_only`. Every
    /// channel ends with it.
    pub(super) async fn open_channels(
        self: &Arc<Self>,
        id: &str,
        kind: NodeKind,
        instance: &Locator,
        link: &HubLink,
        mail_only: bool,
    ) {
        let mut channels = JoinSet::new();
        let mail = Arc::new(AtomicBool::new(false));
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
                    Arc::clone(&mail),
                ));
                continue;
            }
            if mail_only {
                tracing::debug!(node = %id, kind = header.kind, "refused a channel from a link that carries only mail");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                continue;
            }
            channels.spawn(Arc::clone(self).open_channel(
                id.to_owned(),
                kind,
                instance.clone(),
                header,
                responder,
                link.link.control(),
            ));
        }
    }

    async fn open_channel(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        instance: Locator,
        header: OpenHeader,
        responder: Responder,
        control: Control,
    ) {
        if !self.grants_tui(&id, kind).await {
            tracing::debug!(node = %id, "refused a native channel from a node without the tui grant");
            let _ = responder.refuse(CloseCode::PolicyDenied);
            return;
        }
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
            .and_then(|(node, session)| self.holder(node, session));
        match (holder, own) {
            (Some(holder), _) => relay(header, responder, control, holder).await,
            (None, Some(own)) => {
                serve_native(header, responder, own.clone(), control, None, None).await
            }
            (None, None) => {
                tracing::debug!(node = %id, "refused a native channel to a session no process shows");
                let _ = responder.refuse(CloseCode::PolicyDenied);
            }
        }
    }

    /// Whether the process of node `id` may open sessions through the hub:
    /// one sharing the server's state may, and a paired node with the `tui`
    /// grant.
    async fn grants_tui(&self, id: &str, kind: NodeKind) -> bool {
        if kind == NodeKind::Local {
            return true;
        }
        let (pairing, id) = (Arc::clone(&self.pairing), id.to_owned());
        matches!(
            blocking(move || pairing.registry.grants(&id, TUI_GRANT)).await,
            Ok(Ok(true))
        )
    }

    /// The link of the process of node `node` that announced `session`,
    /// while it is linked.
    fn holder(&self, node: &str, session: SessionId) -> Option<Link> {
        self.linked()
            .get(node)?
            .holder(session)
            .map(|attached| attached.link.link.clone())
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
/// ending, or a relay dropped as the opener's link ends, ends both, each
/// told why on its link's `control`.
async fn relay(header: OpenHeader, responder: Responder, control: Control, holder: Link) {
    let relayed = match holder.open(header).await {
        Ok(relayed) => relayed,
        Err(error) => {
            tracing::debug!(%error, "the holder refused a relayed native channel");
            let _ = responder.refuse(error.close_code());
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
    ends.code = future::try_zip(upstream, downstream)
        .await
        .map_err(|error| {
            tracing::debug!(%error, "a relayed native channel failed");
            error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<LinkError>())
                .map_or(CloseCode::LinkLost, LinkError::close_code)
        })
        .err();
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
