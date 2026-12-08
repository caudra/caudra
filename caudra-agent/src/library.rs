//! A session's library: the skills, system prompt profiles and custom commands
//! it reads from the user's config directory and from the copies a hub
//! assigned this node. Every session a process hosts follows edits there
//! without a restart: one [`LibraryWatch`] per process sees the files change,
//! and [`notify_library_changed`] reports a write the process made itself at
//! once, without waiting for the watch to settle. A host [`listen`]s, and
//! brings each session it runs up to date through [`Library::reload`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use caudra_config::SkillPacks;
use caudra_storage::hub_managed::default_hub_managed_dir;
use caudra_storage::paths;
use notify::Error as WatchError;
use tracing::info;

use crate::AgentConfig;
use crate::command::{CustomCommand, discover_commands_in, global_command_dirs};
use crate::config_watch::{ConfigSource, ConfigWatcher, LIBRARY_SOURCES, WatchRoots};
use crate::headless::{Live, SessionShares};
use crate::mcp::McpHandle;
use crate::prompt::profile::{PROFILE_DIR, PromptProfileCatalog};
use crate::session::control::SessionSettings;
use crate::tools::ToolRegistry;
use crate::tools::native::skill;
use crate::{pstack, skill_pack};

type Listener = Arc<dyn Fn(&BTreeSet<ConfigSource>) + Send + Sync>;

static LISTENERS: LazyLock<Mutex<BTreeMap<u64, Listener>>> = LazyLock::new(Mutex::default);
static NEXT_LISTENER: AtomicU64 = AtomicU64::new(0);

/// Where the library is read from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryRoots {
    /// The global config directory.
    pub config: Option<PathBuf>,
    /// Where the compatibility skill and command directories live.
    pub home: Option<PathBuf>,
    /// What a hub assigned this node.
    pub hub: Option<PathBuf>,
}

impl LibraryRoots {
    /// Where this process's user keeps the library.
    pub fn discover() -> Self {
        Self {
            config: paths::config_dir().ok(),
            home: paths::home(),
            hub: default_hub_managed_dir(),
        }
    }

    /// The user's skill tier group, the Caudra directory first: the first
    /// that exists is the only one read.
    pub fn skill_dirs(&self) -> Vec<PathBuf> {
        paths::user_config_dir(self.config.as_deref(), skill::SKILLS_SUBDIR)
            .into_iter()
            .chain(self.home.iter().flat_map(|home| {
                skill::GLOBAL_SKILL_DIRS
                    .iter()
                    .map(|relative| home.join(relative))
            }))
            .collect()
    }

    /// The user's command tier group, the Caudra directory first.
    pub fn command_dirs(&self) -> Vec<PathBuf> {
        global_command_dirs(self.config.as_deref(), self.home.as_deref())
    }

    /// Where the user's own system prompt profiles live.
    pub fn profile_dir(&self) -> Option<PathBuf> {
        paths::user_config_dir(self.config.as_deref(), PROFILE_DIR)
    }

    fn watch_roots(&self) -> WatchRoots {
        WatchRoots {
            global: self.config.clone(),
            home: self.home.clone(),
            project: Vec::new(),
            hub_managed: self.hub.clone(),
        }
    }
}

/// What Caudra ships rather than reads from the user's directories, by name,
/// as this process offers it now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltinNames {
    /// The builtin skills, the skill packs that are on among them.
    pub skills: Vec<String>,
    pub profiles: Vec<String>,
    /// The `/<pack>:<skill>` commands of the packs that are on.
    pub commands: Vec<String>,
}

impl BuiltinNames {
    pub fn offered() -> Self {
        let packs = skill_pack::installed_packs();
        Self {
            skills: skill::builtin_skill_names(),
            profiles: pstack::profiles(packs.pstack)
                .iter()
                .map(|profile| profile.name().to_owned())
                .collect(),
            commands: skill_pack::all_commands(&packs)
                .iter()
                .map(CustomCommand::display_name)
                .collect(),
        }
    }
}

/// How one session reads its library.
#[derive(Debug, Clone, Default)]
pub struct Library {
    pub roots: LibraryRoots,
    /// Whether the session offers custom commands, which `--no-commands`
    /// turns off.
    pub commands: bool,
}

impl Library {
    /// `pstack` is `builtin_skills.pstack` from the session's config.
    pub fn prompt_profiles(&self, pstack: bool) -> PromptProfileCatalog {
        PromptProfileCatalog::discover_with_hub(
            self.roots.config.as_deref(),
            self.roots.hub.as_deref(),
            pstack,
        )
    }

    /// `packs` is `builtin_skills.packs()` from the session's config.
    pub fn commands(&self, cwd: &Path, packs: &SkillPacks) -> Vec<CustomCommand> {
        if !self.commands {
            return Vec::new();
        }
        discover_commands_in(cwd, packs, &self.roots)
    }

    /// Brings `session` up to date with what `changed` touches: its skill
    /// tool reads the disk again at its next use, and its next turn takes the
    /// profiles as they read now, keeping one it runs on that is gone or
    /// broken. Answers the new catalog when the profiles changed, for the host
    /// to resolve later selections from. Commands are the host's to offer.
    pub fn reload(
        &self,
        changed: &BTreeSet<ConfigSource>,
        session: LiveSession<'_>,
    ) -> Option<Arc<PromptProfileCatalog>> {
        if changed.contains(&ConfigSource::Skills) {
            skill::refresh(session.registry);
        }
        if !changed.contains(&ConfigSource::PromptProfiles) {
            return None;
        }
        let catalog = Arc::new(self.prompt_profiles(session.config.builtin_skills.pstack));
        session.shares.publish_settings(SessionSettings {
            config: session.config.clone(),
            prompt_profiles: Arc::clone(&catalog),
            mcp: session.mcp.current(),
        });
        Some(catalog)
    }
}

/// What a host holds of one session it runs, which [`Library::reload`] brings
/// up to date.
pub struct LiveSession<'a> {
    pub registry: &'a ToolRegistry,
    /// What the session runs with, which it is handed again beside the
    /// profiles.
    pub config: &'a AgentConfig,
    pub shares: &'a SessionShares,
    pub mcp: &'a Live<McpHandle>,
}

/// Stops the listener [`listen`] added once dropped.
#[must_use = "dropping the listener stops it"]
pub struct LibraryListener(u64);

impl Drop for LibraryListener {
    fn drop(&mut self) {
        listeners().remove(&self.0);
    }
}

/// Runs `on_change` with the library sources that changed, on the thread
/// that reports them, until the returned listener drops.
pub fn listen(
    on_change: impl Fn(&BTreeSet<ConfigSource>) + Send + Sync + 'static,
) -> LibraryListener {
    let id = NEXT_LISTENER.fetch_add(1, Ordering::Relaxed);
    listeners().insert(id, Arc::new(on_change));
    LibraryListener(id)
}

/// Tells every listener the whole library changed, before this returns: for a
/// write this process made itself, which the watch reports only once it
/// settled.
pub fn notify_library_changed() {
    announce(&LIBRARY_SOURCES.iter().copied().collect());
}

fn announce(changed: &BTreeSet<ConfigSource>) {
    let listening: Vec<Listener> = listeners().values().cloned().collect();
    info!(?changed, listeners = listening.len(), "library changed");
    for listener in listening {
        listener(changed);
    }
}

fn listeners() -> MutexGuard<'static, BTreeMap<u64, Listener>> {
    LISTENERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The one watch a process keeps on its library, which tells every listener
/// what changed. Dropping it stops the watch.
pub struct LibraryWatch {
    _watcher: ConfigWatcher,
}

impl LibraryWatch {
    pub fn spawn(roots: &LibraryRoots) -> Result<Self, WatchError> {
        ConfigWatcher::spawn(roots.watch_roots(), |changed| {
            let library: BTreeSet<ConfigSource> = changed
                .into_iter()
                .filter(|source| LIBRARY_SOURCES.contains(source))
                .collect();
            if !library.is_empty() {
                announce(&library);
            }
        })
        .map(|watcher| Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::time::Duration;

    use caudra_storage::hub_managed::{COMMANDS_DIR, MANIFEST_FILE};
    use tempfile::TempDir;

    use super::{LIBRARY_SOURCES, LibraryRoots, LibraryWatch, listen, notify_library_changed};
    use crate::config_watch::ConfigSource;

    /// Bounds a failure rather than pacing a success: a working watch answers
    /// within its debounce window.
    const DELIVERY_DEADLINE: Duration = Duration::from_secs(10);
    const HUB: &str = "hub-managed";
    const CONFIG: &str = "config";
    const SETTINGS_FILE: &str = "caudra.toml";
    const CONTENT: &str = "{}";
    const NOT_DELIVERED: &str = "a library change never reached the listener";
    const STILL_LISTENING: &str = "a dropped listener still heard a change";
    const WRONG_SOURCES: &str = "the listener heard the wrong sources";

    fn every_source() -> BTreeSet<ConfigSource> {
        LIBRARY_SOURCES.iter().copied().collect()
    }

    #[test]
    fn a_notice_reaches_each_listener_until_it_drops() {
        let (heard, changes) = flume::unbounded();
        let listener = listen(move |changed| {
            let _ = heard.send(changed.clone());
        });

        notify_library_changed();
        assert_eq!(changes.try_recv().expect(NOT_DELIVERED), every_source());

        drop(listener);
        notify_library_changed();
        assert!(changes.try_recv().is_err(), "{STILL_LISTENING}");
    }

    /// A settings edit in the same tree is no library change, so what the
    /// listener first hears comes from the hub's root.
    #[test]
    fn the_watch_reports_only_library_changes() {
        let dir = TempDir::new().unwrap();
        let config = dir.path().join(CONFIG);
        fs::create_dir(&config).unwrap();
        let hub = dir.path().join(HUB);
        let roots = LibraryRoots {
            config: Some(config.clone()),
            home: None,
            hub: Some(hub.clone()),
        };
        let (heard, changes) = flume::unbounded();
        let _listener = listen(move |changed| {
            let _ = heard.send(changed.clone());
        });
        let _watch = LibraryWatch::spawn(&roots).unwrap();

        fs::write(config.join(SETTINGS_FILE), CONTENT).unwrap();
        fs::create_dir(hub.join(COMMANDS_DIR)).unwrap();
        fs::write(hub.join(MANIFEST_FILE), CONTENT).unwrap();

        let changed = changes
            .recv_timeout(DELIVERY_DEADLINE)
            .expect(NOT_DELIVERED);
        assert!(changed.contains(&ConfigSource::Commands), "{WRONG_SOURCES}");
        assert!(
            changed
                .iter()
                .all(|source| LIBRARY_SOURCES.contains(source)),
            "{WRONG_SOURCES}"
        );
    }
}
