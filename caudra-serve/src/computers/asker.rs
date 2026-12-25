//! Who sends a `computer` call, and which of this machine's computers it reaches: every one for
//! the user, and for an agent the ones its space sees.

use std::sync::Arc;

use caudra_computer::registry::{Computers, RegistryError};
use caudra_config::limits::Refusal;
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::computers::ComputerStoreError;
use caudra_storage::id::ComputerId;
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use http::StatusCode;

use super::{ComputerRefusal, ComputerService};
use crate::terminal::{Inside, TerminalId, TerminalRefusal, Terminals};

pub(super) const READ_SHARE: &str =
    "this space may only read this computer, so it cannot use or change it";

pub(super) struct Asker {
    pub user: bool,
    pub session: Option<String>,
    pub space: SpaceContext,
}

impl Asker {
    pub fn the_user() -> Self {
        Self {
            user: true,
            session: None,
            space: SpaceContext::detached(),
        }
    }

    /// What the caller's space sees now, `None` for the user, who sees everything.
    fn view(&self) -> Result<Option<Arc<SpaceView>>, Refusal> {
        (!self.user).then(|| self.space.current()).transpose()
    }

    /// Whether there may be computers the caller must not hear of.
    pub fn walled(&self) -> Result<bool, Refusal> {
        Ok(self.view()?.is_some_and(|view| view.tree().is_divided()))
    }

    /// What the caller may do with computer `id` now, `None` when it does not see it. Ask only
    /// after the computer was read: one that another space makes in between counts as General's.
    pub fn access(&self, id: ComputerId) -> Result<Option<Access>, Refusal> {
        Ok(match self.view()? {
            Some(view) => view.access(ItemKind::Computer, &id.to_string()),
            None => Some(Access::Home),
        })
    }

    /// [`Self::access`] to computer `id` of a linked machine, which keeps it `outside` General or
    /// not. An agent sees none whose space this machine has not heard of.
    pub fn linked_access(&self, id: ComputerId, outside: bool) -> Result<Option<Access>, Refusal> {
        let unheard = outside
            && self.view()?.is_some_and(|view| {
                view.tree().home(ItemKind::Computer, &id.to_string()) == GENERAL
            });
        if unheard {
            return Ok(None);
        }
        self.access(id)
    }

    /// Whether the caller has any [`Self::access`] to computer `id`, `false` when nobody can tell.
    pub fn sees(&self, id: ComputerId) -> bool {
        self.access(id).is_ok_and(|access| access.is_some())
    }

    /// The ID of computer `name`, once the caller may do with it what it `needs`. A computer it
    /// does not see is refused like one that does not exist.
    pub async fn admit(
        &self,
        computers: &Computers,
        name: &str,
        needs: Access,
    ) -> Result<ComputerId, ComputerRefusal> {
        let unknown = || RegistryError::from(ComputerStoreError::Unknown(name.to_owned()));
        let id = computers.id_of(name).await?.ok_or_else(unknown)?;
        let access = self.access(id)?.ok_or_else(unknown)?;
        if access > needs {
            return Err(ComputerRefusal::Request {
                status: StatusCode::FORBIDDEN,
                message: READ_SHARE.to_owned(),
            });
        }
        Ok(id)
    }

    /// The computer terminal `id` runs in. Once there are spaces to keep apart, an agent hears of
    /// a terminal outside the computers it sees that there is none. The same goes for one whose
    /// computer was removed, as nothing records the space of that computer anymore.
    pub async fn inside(
        &self,
        service: &ComputerService,
        terminals: &Terminals,
        id: TerminalId,
    ) -> Result<Inside, ComputerRefusal> {
        let placed = terminals.placed(id).map(|placed| placed.computer);
        if !self.walled()? {
            return Ok(placed?);
        }
        if let Ok(computer) = placed
            && self.access(computer.id)?.is_some()
            && service.computers().await?.id_of(&computer.name).await? == Some(computer.id)
        {
            return Ok(computer);
        }
        Err(TerminalRefusal::Unknown(id).into())
    }
}
