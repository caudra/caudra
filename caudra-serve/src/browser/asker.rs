//! Who asks for a browser, and which ones their space reaches. A project's own profile goes with
//! the project. A named profile has a space of its own, and whoever reaches it from a project may
//! do no more with it than with the project. Their tabs load only websites their space allows.

use std::path::Path;
use std::sync::Arc;

use caudra_agent::projects;
use caudra_browser::agent::{AgentRequest, Caller};
use caudra_browser::policy::{Paused, RequestPolicy, Verdict};
use caudra_browser::profile;
use caudra_config::limits::LimitPart;
use caudra_config::spaces::SpaceContext;
use caudra_storage::StateDir;
use caudra_storage::spaces::{Access, ItemKind};
use serde_json::{Value, json};
use url::Url;

use super::NOT_A_PROJECT;
use super::service::{CAPTURES_FIELD, NO_SUCH_PROFILE};
use crate::projects::project_id;

pub(super) const READ_SHARE: &str =
    "this space may only read this browser, so it cannot use or change it";
const SESSION_FIELD: &str = "session";

/// Lets a tab load what the space allows at that moment.
struct Websites(SpaceContext);

impl RequestPolicy for Websites {
    fn decide(&self, request: &Paused<'_>) -> Verdict {
        let refused = match Url::parse(request.url) {
            Ok(url) => self
                .0
                .check_url(&url)
                .err()
                .map(|refusal| refusal.to_string()),
            Err(error) => Some(error.to_string()),
        };
        refused.map_or(Verdict::Allow, |reason| Verdict::Block(reason.into()))
    }
}

pub(super) struct Asker {
    pub(super) project: String,
    session: Option<String>,
    space: SpaceContext,
    /// What the space may do in the project.
    access: Access,
}

impl Asker {
    /// The asker behind a call of `session` from `directory`. A project their space does not see
    /// is no project to them. Blocks.
    pub(super) fn at(
        state: &StateDir,
        directory: &Path,
        session: Option<String>,
        space: SpaceContext,
    ) -> Result<Self, String> {
        let project = project_id(directory).ok_or(NOT_A_PROJECT)?;
        let access = projects::folder_access(state, directory, &space)
            .map_err(|error| error.to_string())?
            .ok_or(NOT_A_PROJECT)?;
        Ok(Self {
            project,
            session,
            space,
            access,
        })
    }

    /// The asker as the browser knows them. Their tabs have a policy only while the space limits
    /// websites, since each request waits for it.
    pub(super) fn caller(&self) -> Caller<'_> {
        let limited = self
            .space
            .current()
            .map_or(true, |view| view.limits().limits_part(LimitPart::Website));
        Caller {
            session: self.session.as_deref(),
            policy: limited
                .then(|| Arc::new(Websites(self.space.clone())) as Arc<dyn RequestPolicy>),
        }
    }

    /// What the asker may do with profile `name` now. Ask only after the profile was read: one
    /// that goes to another space in between counts as General's.
    fn access(&self, name: &str) -> Option<Access> {
        if name == profile::auto_name(&self.project) {
            return Some(self.access);
        }
        let view = self.space.current().ok()?;
        let access = view.access(ItemKind::BrowserProfile, name)?;
        Some(access.max(self.access))
    }

    /// Whether the asker sees profile `name`.
    pub(super) fn sees(&self, name: &str) -> bool {
        self.access(name).is_some()
    }

    /// Refuses `request` in profile `name` when the asker does not see it, or may only read there
    /// and `request` does more.
    pub(super) fn check(&self, name: &str, request: &AgentRequest) -> Result<(), &'static str> {
        let reads = request.is_read_only() || matches!(request, AgentRequest::ForgetWait { .. });
        match self.access(name).ok_or(NO_SUCH_PROFILE)? {
            Access::Read if !reads => Err(READ_SHARE),
            _ => Ok(()),
        }
    }

    /// Leaves every session but the asker's own out of `answer` once spaces are in use: another
    /// one in the same browser may work in a space this one does not see.
    pub(super) fn mask(&self, answer: &mut Value) {
        let divided = self
            .space
            .current()
            .map_or(true, |view| view.tree().is_divided());
        if !divided {
            return;
        }
        let own = json!(self.session);
        let hide = |told: &mut Value| {
            if let Some(session) = told.get_mut(SESSION_FIELD)
                && *session != own
            {
                *session = Value::Null;
            }
        };
        hide(answer);
        if let Some(captures) = answer.get_mut(CAPTURES_FIELD).and_then(Value::as_array_mut) {
            captures.iter_mut().for_each(hide);
        }
    }
}
