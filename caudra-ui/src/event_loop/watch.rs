//! A commission's live view in a tab of its own: the assignee's session opened read-only through
//! the hub under a header naming where it runs, and steering the commission from it as its owner
//! on the hub's machine or as the session that requested it.

use std::sync::Arc;

use caudra_agent::peers::PeerSession;
use caudra_storage::id::{CommissionId, SessionId};
use caudra_storage::messages::Commission;
use futures_lite::future::Boxed;
use tracing::{info, warn};

use super::EventLoop;
use super::attach::TabStart;
use crate::agent::FollowedPeer;
use crate::components::commission_watch::{
    CANCELLED, CommissionWatch, GUIDED, NO_STEERING, NOT_WATCHING, STEERING_FAILED, Steer,
    SteerRoute, UNAVAILABLE, UNKNOWN_MACHINE, Unavailable, WatchRequest, assignee_name, place,
    steer_route,
};
use crate::components::{DisplayMessage, DisplayRole};
use crate::event_loop::SessionAddress;

/// A commission as its owner reads it on the hub: with its assignee's name and, for an attempt
/// on the hub's own machine, that machine's name.
pub struct OwnerCommission {
    pub commission: Commission,
    pub assignee_alias: Option<String>,
    pub machine: Option<String>,
}

/// Why the owner's desk did not answer.
#[derive(Debug)]
pub enum DeskError {
    /// No server runs on this machine, so no hub here keeps commissions.
    NotTheHub,
    Refused(String),
}

/// The commissions of the hub this machine's server runs, which the TUI reads and steers as
/// their owner.
pub trait CommissionDesk: Send + Sync {
    /// Whether this machine's server is a hub, so its user owns the commissions it keeps.
    fn on_hub(&self) -> bool;
    fn show(&self, id: CommissionId) -> Boxed<Result<OwnerCommission, DeskError>>;
    fn guide(
        &self,
        id: CommissionId,
        text: String,
        interrupt: bool,
    ) -> Boxed<Result<(), DeskError>>;
    fn cancel(&self, id: CommissionId, reason: String) -> Boxed<Result<(), DeskError>>;
}

impl From<DeskError> for String {
    fn from(error: DeskError) -> Self {
        match error {
            DeskError::NotTheHub => NO_STEERING.to_owned(),
            DeskError::Refused(reason) => reason,
        }
    }
}

/// Where a commission's live view opens, or why it cannot, for the tab that asked.
pub(super) struct Placed {
    asker: SessionId,
    commission: CommissionId,
    placed: Result<(SessionAddress, CommissionWatch), String>,
}

/// What became of a steer from the tab watching a commission.
pub(super) struct Steered {
    tab: SessionId,
    done: Result<&'static str, String>,
}

/// What the owner's hub, else the requester's session, says of the commission now, else what
/// the card saw, with the assignee's name and its machine's where the hub says them.
async fn resolve(
    desk: Option<Arc<dyn CommissionDesk>>,
    requester: Option<PeerSession>,
    request: WatchRequest,
) -> Result<(Commission, Option<String>, Option<String>), String> {
    let WatchRequest {
        commission: id,
        seen,
        assignee,
    } = request;
    let read = match (desk.filter(|desk| desk.on_hub()), requester) {
        (Some(desk), _) => desk
            .show(id)
            .await
            .map(|owned| {
                (
                    owned.commission,
                    owned.assignee_alias.or(assignee.clone()),
                    owned.machine,
                )
            })
            .map_err(String::from),
        (None, Some(requester)) => requester
            .commission(id)
            .await
            .map(|commission| (commission, assignee.clone(), None)),
        (None, None) => Err(Unavailable::NoLink.reason().to_owned()),
    };
    match (read, seen) {
        (Ok(read), _) => Ok(read),
        (Err(error), Some(seen)) => {
            warn!(commission = %id, %error, "the commission's latest state is unreadable; watching what its card saw");
            Ok((*seen, assignee, None))
        }
        (Err(error), None) => Err(error),
    }
}

/// The requester's own messaging session behind the tab with `session`, which a live session in
/// this process holds.
fn requester_of(event_loop: &EventLoop<'_>, session: SessionId) -> Option<PeerSession> {
    let index = event_loop.position(session)?;
    match event_loop.sessions[index].handles.followed_peer()? {
        FollowedPeer::Live(live) => Some(live),
        FollowedPeer::Copied(_) => None,
    }
}

impl EventLoop<'_> {
    /// Opens the live view of the commission `request` names, off the loop: reads where its
    /// latest attempt runs, checks the hubs list that session, then opens it read-only. The tab
    /// at `index` hears why it cannot open.
    pub(super) fn watch_commission(&mut self, index: usize, request: WatchRequest) {
        let asker = self.sessions[index].id();
        let commission = request.commission;
        if self.ctx.attachments.attacher.is_none() {
            let text = format!(
                "{UNAVAILABLE} for {commission}: {}",
                Unavailable::NoLink.reason()
            );
            return self.unwatchable(asker, &text);
        }
        let desk = self.ctx.attachments.desk.clone();
        let requester = requester_of(self, asker);
        let lister = self.ctx.attachments.lister.clone();
        let placed_tx = self.ctx.attachments.placed_tx.clone();
        info!(%commission, "opening a commission's live view");
        smol::spawn(async move {
            let placed = async {
                let (read, alias, machine) = resolve(desk, requester, request).await?;
                let directory = match lister {
                    Some(lister) => lister()
                        .await
                        .inspect_err(|error| warn!(%error, "the hubs listed nothing to watch; attaching without a listing"))
                        .ok(),
                    None => None,
                };
                let (address, listed) = place(&read, directory.as_ref())
                    .map_err(|why| why.reason().to_owned())?;
                let watch = CommissionWatch {
                    commission: read.id,
                    assignee: assignee_name(&read, alias.as_deref()),
                    machine: machine
                        .or(listed)
                        .unwrap_or_else(|| UNKNOWN_MACHINE.to_owned()),
                    opener: asker,
                };
                Ok((address, watch))
            }
            .await;
            let _ = placed_tx.send(Placed {
                asker,
                commission,
                placed,
            });
        })
        .detach();
    }

    /// Opens the read-only tab a placed live view names, or says on the tab that asked why not.
    pub(super) fn land_placed(
        &mut self,
        Placed {
            asker,
            commission,
            placed,
        }: Placed,
    ) {
        match placed {
            Ok((address, watch)) => {
                let index = self.position(asker).unwrap_or(self.focused);
                self.open_remote(index, address, TabStart::watching(watch));
            }
            Err(reason) => {
                warn!(%commission, %reason, "a commission's live view did not open");
                self.unwatchable(asker, &format!("{UNAVAILABLE} for {commission}: {reason}"));
            }
        }
    }

    /// Says on the tab with session `asker`, else the focused one, why a live view did not open.
    pub(super) fn unwatchable(&mut self, asker: SessionId, text: &str) {
        let index = self.position(asker).unwrap_or(self.focused);
        let app = &mut self.sessions[index].app;
        app.main_chat()
            .push(DisplayMessage::new(DisplayRole::Notice, text.to_owned()));
        app.flash(text.to_owned());
    }

    /// Steers the commission the tab at `index` watches, off the loop: as its owner when this
    /// machine's server is the hub, else as the session that opened the view when it requested
    /// the commission. The hub refuses whatever the route may not do.
    pub(super) fn steer_commission(&mut self, index: usize, steer: Steer) {
        let Some(watch) = self.sessions[index].app.commission_watch.clone() else {
            return self.sessions[index].app.flash(NOT_WATCHING.into());
        };
        let desk = self.ctx.attachments.desk.clone();
        let requester = requester_of(self, watch.opener);
        let tab = self.sessions[index].id();
        let steered_tx = self.ctx.attachments.steered_tx.clone();
        let id = watch.commission;
        smol::spawn(async move {
            let on_hub = desk.as_ref().is_some_and(|desk| desk.on_hub());
            let done = match (steer_route(on_hub, requester.is_some()), desk, requester) {
                (Err(why), ..) => Err(why.to_owned()),
                (Ok(SteerRoute::Owner), Some(desk), _) => match steer {
                    Steer::Guide { text, interrupt } => {
                        desk.guide(id, text, interrupt).await.map(|()| GUIDED)
                    }
                    Steer::Cancel { reason } => desk.cancel(id, reason).await.map(|()| CANCELLED),
                }
                .map_err(String::from),
                (Ok(SteerRoute::Requester), _, Some(requester)) => match steer {
                    Steer::Guide { text, interrupt } => requester
                        .guide_commission(id, &text, interrupt)
                        .await
                        .map(|_| GUIDED),
                    Steer::Cancel { reason } => requester
                        .cancel_commission(id, &reason)
                        .await
                        .map(|_| CANCELLED),
                },
                (Ok(_), ..) => Err(NO_STEERING.to_owned()),
            };
            info!(commission = %id, on_hub, ok = done.is_ok(), "steered a watched commission");
            let _ = steered_tx.send(Steered { tab, done });
        })
        .detach();
    }

    pub(super) fn land_steered(&mut self, Steered { tab, done }: Steered) {
        let Some(index) = self.position(tab) else {
            return;
        };
        self.sessions[index].app.flash(match done {
            Ok(said) => said.to_owned(),
            Err(error) => format!("{STEERING_FAILED}: {error}"),
        });
    }
}
