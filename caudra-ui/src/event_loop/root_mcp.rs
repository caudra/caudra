//! The MCP servers of a directory other than the process's, which the tabs
//! working there share: started for the first of them and shut down once the
//! last lets go, so a server one project configured never acts in another.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use caudra_agent::{McpConfigErrors, McpHandle, mcp};

pub(super) struct RootMcp {
    pub(super) handle: Option<McpHandle>,
    pub(super) errors: McpConfigErrors,
}

impl RootMcp {
    pub(super) fn start(root: &Path) -> Self {
        let (handle, errors) = smol::block_on(mcp::start(root));
        Self { handle, errors }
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

/// Each root's servers, while a tab holds them.
#[derive(Default)]
pub(super) struct RootMcps(Mutex<HashMap<PathBuf, Weak<RootMcp>>>);

impl RootMcps {
    /// The servers `root` configures, which `start` starts unless a tab
    /// there already holds them.
    pub(super) fn acquire(
        &self,
        root: &Path,
        start: impl FnOnce(&Path) -> RootMcp,
    ) -> Arc<RootMcp> {
        let mut roots = self.0.lock().unwrap_or_else(|error| error.into_inner());
        roots.retain(|_, held| held.strong_count() > 0);
        if let Some(held) = roots.get(root).and_then(Weak::upgrade) {
            return held;
        }
        let started = Arc::new(start(root));
        roots.insert(root.to_path_buf(), Arc::downgrade(&started));
        started
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_agent::McpConfigErrors;

    use super::{RootMcp, RootMcps};

    const ROOT: &str = "/root";
    const OTHER: &str = "/other";

    fn idle(root: &Path) -> RootMcp {
        RootMcp {
            handle: None,
            errors: McpConfigErrors::new(root.to_path_buf()),
        }
    }

    #[test]
    fn tabs_in_one_root_share_its_servers_until_the_last_lets_go() {
        let roots = RootMcps::default();

        let first = roots.acquire(Path::new(ROOT), idle);
        let second = roots.acquire(Path::new(ROOT), |_| unreachable!());
        let elsewhere = roots.acquire(Path::new(OTHER), idle);

        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &elsewhere));
        let held = Arc::downgrade(&first);
        drop((first, second));
        assert!(held.upgrade().is_none());
        let mut started = false;
        roots.acquire(Path::new(ROOT), |root| {
            started = true;
            idle(root)
        });
        assert!(started);
    }
}
