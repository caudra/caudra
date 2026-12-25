use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    Error as AcpError, ListSessionsRequest, ListSessionsResponse, NewSessionRequest, SessionId,
    SessionInfo,
};
use caudra_providers::Model;
use caudra_providers::provider::BoxFuture;
use caudra_storage::id::{SessionRef, SpaceId};
use caudra_storage::sessions::{PermissionMode, StoredMode};

use crate::asks::ClientProfile;
use crate::claims::resolved_holder;
use crate::errors::{being_removed, internal, invalid_params, invalid_request, not_served};
use crate::holder::Holder;
use crate::lifecycle::{
    StartContext, entered, requested_mode, requested_model, requested_space, require_credentials,
};
use crate::listing::{INVALID_CURSOR, RELATIVE_CWD, archived_only, listed_title, name_space};
use crate::methods;
use crate::policy::{NEW_SESSIONS_OFF, capped_mode};
use crate::server::{Server, SessionSlot};
use crate::session::SessionState;
use crate::tabs::TabChannel;

/// A validated request to open a native session. The front end opens a tab running `session`
/// in `space` on `model`, and applies the permission cap before running it.
pub struct NewSession {
    pub session: SessionRef,
    pub request: NewSessionRequest,
    pub space: SpaceId,
    pub model: Model,
    /// The mode the client asked for; `None` leaves the front end's default.
    pub mode: Option<StoredMode>,
    pub max_permission_mode: Option<PermissionMode>,
}

impl NewSession {
    pub fn permission_mode(&self, current: PermissionMode) -> PermissionMode {
        self.max_permission_mode
            .as_ref()
            .map_or(current.clone(), |cap| capped_mode(current, cap))
    }
}

/// The model the owner's new sessions open on, unless the client asks for another.
pub type OwnerModel = Arc<dyn Fn() -> BoxFuture<'static, Result<Model, String>> + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum NewSessionError {
    #[error("{0}")]
    Failed(String),
}

impl NewSessionError {
    pub(crate) fn into_acp(self) -> AcpError {
        match self {
            Self::Failed(error) => internal(&error),
        }
    }
}

pub(crate) enum SessionOwnership {
    Spawned,
    Holder(Holder),
    /// Every session is a tab's, which clients see only while it is published, and a client's
    /// new session or fork opens as a tab through the channel.
    Tabs(Option<TabChannel>),
}

pub(crate) const TABS_OPEN_NO_AGENTS: &str = "A terminal's tabs host opens no agent";

impl Server {
    /// Refuses an agent open on a host serving a terminal's tabs: an agent
    /// runs in a session the host spawns itself.
    pub(crate) fn opens_agents(&self) -> Result<(), AcpError> {
        match self.ownership {
            SessionOwnership::Spawned => Ok(()),
            SessionOwnership::Holder(_) => Err(not_served()),
            SessionOwnership::Tabs(_) => Err(invalid_request(TABS_OPEN_NO_AGENTS)),
        }
    }

    pub(crate) fn require_served(&self, session: &SessionId) -> Result<(), AcpError> {
        if let SessionOwnership::Holder(holder) = &self.ownership {
            return holder.permits(session);
        }
        if self.serves_tabs()
            && !matches!(self.sessions.get(session), Some(SessionSlot::Active(state))
                if self.serves(state))
        {
            return Err(not_served());
        }
        Ok(())
    }

    /// Whether the host shows `state` to its clients: every session it spawned, and a tab's
    /// while published, unless a link's controller hid it.
    pub(crate) fn serves(&self, state: &SessionState) -> bool {
        !state.private
            && match self.ownership {
                SessionOwnership::Spawned | SessionOwnership::Holder(_) => true,
                SessionOwnership::Tabs(_) => state.published,
            }
    }

    /// The sessions the host shows, as the connection asking, whose client is `client`, is
    /// offered them, each named as its clients were last told.
    pub(crate) fn list_served(
        &self,
        request: &ListSessionsRequest,
        client: &ClientProfile,
    ) -> Result<ListSessionsResponse, AcpError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(invalid_params(RELATIVE_CWD));
        }
        if request.cursor.is_some() {
            return Err(invalid_params(INVALID_CURSOR));
        }
        let space = requested_space(request.meta.as_ref())?;
        if archived_only(request.meta.as_ref())? {
            return Ok(ListSessionsResponse::new(Vec::new()));
        }
        let mut sessions: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(id, slot)| {
                let SessionSlot::Active(state) = slot else {
                    return None;
                };
                if !self.serves(state) || request.cwd.as_ref().is_some_and(|cwd| *cwd != state.cwd)
                {
                    return None;
                }
                let view = state.space.shown();
                if space.is_some_and(|space| !view.tree().within(space).contains(&view.space())) {
                    return None;
                }
                let told = state.outbound.told_info().unwrap_or_default();
                let mut meta = methods::session_meta(state, None, client);
                name_space(&mut meta, view.tree(), Some(view.space()));
                Some(
                    SessionInfo::new(id.clone(), state.cwd.clone())
                        .title(listed_title(told.title.value().map_or("", String::as_str)))
                        .updated_at(told.updated_at.take())
                        .meta(meta),
                )
            })
            .collect();
        sessions.sort_by(|left, right| left.session_id.0.cmp(&right.session_id.0));
        Ok(ListSessionsResponse::new(sessions))
    }
}

/// Admits a client's new session for the front end to open as a tab: refused where the client's
/// policy or a removal says no, or with no front end to open it, and opened on the model the
/// client asked for, else on the front end's.
pub(crate) async fn admit_new(
    mut ctx: StartContext,
    session: SessionRef,
    request: NewSessionRequest,
    model: Option<OwnerModel>,
) -> Result<NewSession, AcpError> {
    let policy = ctx.policy.clone();
    let claimed = ctx.claimed.clone();
    let request = smol::unblock(move || {
        if let Some(policy) = &policy {
            policy.admit_new(&request.cwd)?;
        }
        if let Some(claimed) = resolved_holder(&claimed, &request.cwd) {
            return Err(being_removed(claimed.root()));
        }
        Ok(request)
    })
    .await?;
    let owner_model = model.ok_or_else(|| invalid_request(NEW_SESSIONS_OFF))?;
    ctx.default_model = owner_model().await.map_err(|error| internal(&error))?;
    let (state, id, cwd) = (ctx.storage.clone(), session.id(), request.cwd.clone());
    let asked = requested_space(request.meta.as_ref())?;
    let space = smol::unblock(move || entered(&state, id, asked, &cwd)).await?;
    let policy = ctx.params.model_policy.within(&space);
    let model = requested_model(&policy, &ctx.default_model, request.meta.as_ref())?;
    let mode = requested_mode(request.meta.as_ref())?;
    require_credentials(&ctx, &model).await?;
    Ok(NewSession {
        session,
        request,
        space: space.held().space(),
        model,
        mode,
        max_permission_mode: ctx
            .policy
            .as_ref()
            .map(|policy| policy.max_permission_mode.clone()),
    })
}
