//! The MCP servers of a directory, which the tabs working there and, for
//! the process's own directory, the process share: started for the first of
//! them and shut down once the last lets go, so a server one project
//! configured never acts in another. Agents of different spaces share none,
//! since a server could carry what one holds into the other.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use caudra_agent::{McpConfigErrors, McpHandle, mcp};
use caudra_config::spaces::SpaceContext;
use caudra_storage::id::SpaceId;

pub(super) struct RootMcp {
    pub(super) handle: Option<McpHandle>,
    pub(super) space: SpaceContext,
    errors: Mutex<McpConfigErrors>,
}

impl RootMcp {
    pub(super) fn new(
        handle: Option<McpHandle>,
        errors: McpConfigErrors,
        space: &SpaceContext,
    ) -> Self {
        Self {
            handle,
            space: space.clone(),
            errors: Mutex::new(errors),
        }
    }

    pub(super) fn start(root: &Path, space: &SpaceContext) -> Self {
        let (handle, errors) = smol::block_on(mcp::start(root, space));
        Self::new(handle, errors, space)
    }

    /// What the directory's MCP config last failed to load with.
    pub(super) fn errors(&self) -> McpConfigErrors {
        self.errors
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(super) fn set_errors(&self, errors: McpConfigErrors) {
        *self
            .errors
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = errors;
    }

    /// Ends the servers' process groups at once, ahead of an exit that may
    /// not wait for them to shut down.
    pub(super) fn kill_process_groups(&self) {
        if let Some(handle) = &self.handle {
            mcp::kill_process_groups(&handle.reader().load().pids);
        }
    }

    pub(super) fn shutdown(&self) {
        if let Some(handle) = &self.handle {
            smol::block_on(handle.shutdown());
        }
    }
}

impl Drop for RootMcp {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            smol::spawn(async move { handle.shutdown().await }).detach();
        }
    }
}

/// Each root's servers for the agents of one space, while a tab holds them.
#[derive(Default)]
pub(super) struct RootMcps(Mutex<HashMap<(PathBuf, SpaceId), Weak<RootMcp>>>);

impl RootMcps {
    /// The servers `root` configures and `space` allows, which `start` starts
    /// unless a tab of that space there already holds them.
    pub(super) fn acquire(
        &self,
        root: &Path,
        space: &SpaceContext,
        start: impl FnOnce(&Path, &SpaceContext) -> RootMcp,
    ) -> Arc<RootMcp> {
        let place = (root.to_path_buf(), space.held().space());
        let mut roots = self.0.lock().unwrap_or_else(|error| error.into_inner());
        roots.retain(|_, held| held.strong_count() > 0);
        if let Some(held) = roots.get(&place).and_then(Weak::upgrade) {
            return held;
        }
        let started = Arc::new(start(root, &space.without_session()));
        roots.insert(place, Arc::downgrade(&started));
        started
    }

    /// The servers running for `root`, one set for each space with tabs there.
    pub(super) fn of(&self, root: &Path) -> Vec<Arc<RootMcp>> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|((held, _), _)| held == root)
            .filter_map(|(_, servers)| servers.upgrade())
            .collect()
    }

    /// Hands the next tabs of its space in `root` `servers`, which replace
    /// the ones there.
    pub(super) fn replace(&self, root: &Path, servers: &Arc<RootMcp>) {
        let place = (root.to_path_buf(), servers.space.held().space());
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(place, Arc::downgrade(servers));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_agent::McpConfigErrors;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use tempfile::tempdir;

    use super::{RootMcp, RootMcps};

    const ROOT: &str = "/root";
    const OTHER: &str = "/other";
    const SPACE: &str = "Client";
    const ACTOR: &str = "test";

    fn idle(root: &Path, space: &SpaceContext) -> RootMcp {
        RootMcp::new(None, McpConfigErrors::new(root.to_path_buf()), space)
    }

    #[test]
    fn tabs_in_one_root_share_its_servers_until_the_last_lets_go() {
        let roots = RootMcps::default();
        let space = SpaceContext::detached();

        let first = roots.acquire(Path::new(ROOT), &space, idle);
        let second = roots.acquire(Path::new(ROOT), &space, |_, _| unreachable!());
        let elsewhere = roots.acquire(Path::new(OTHER), &space, idle);

        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &elsewhere));
        let held = Arc::downgrade(&first);
        drop((first, second));
        assert!(held.upgrade().is_none());
        let mut started = false;
        roots.acquire(Path::new(ROOT), &space, |root, space| {
            started = true;
            idle(root, space)
        });
        assert!(started);
    }

    #[test]
    fn tabs_of_two_spaces_in_one_root_share_no_servers() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let other = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let other = SessionDatabase::open_state(&state)
            .unwrap()
            .spaces()
            .create(other, ACTOR)
            .unwrap()
            .id;
        let [general, other] =
            [GENERAL, other].map(|space| SpaceContext::enter(&state, None, space).unwrap());
        let roots = RootMcps::default();

        let first = roots.acquire(Path::new(ROOT), &general, idle);
        let second = roots.acquire(Path::new(ROOT), &other, idle);

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.space.held().space(), other.held().space());
        assert_eq!(roots.of(Path::new(ROOT)).len(), 2);
        assert!(roots.of(Path::new(OTHER)).is_empty());
    }
}
