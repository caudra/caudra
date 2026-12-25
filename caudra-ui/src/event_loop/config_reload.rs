//! Applies configuration files edited while Caudra runs. What the host
//! enforces follows the files at once; what the model is shown changes at its
//! next free moment, and until then reaches it as a reminder.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::command::{CustomCommand, discover_commands};
use caudra_agent::config_watch::{ConfigSource, ConfigWatcher, WatchRoots, source_files};
use caudra_agent::decisions::follow::{self, EndpointsListener, rebuilt_decisions};
use caudra_agent::decisions::{Decisions, PERMISSION_QUESTION_FILE, resolve_active_decisions};
use caudra_agent::library::{self, LibraryListener};
use caudra_agent::mcp::config::try_load_config;
use caudra_agent::mcp::start_with_config;
use caudra_agent::prompt::profile::{PROFILE_EXTENSION, PromptProfileCatalog};
use caudra_agent::session::control::SessionCommand;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::tools::native::skill;
use caudra_agent::{McpConfigErrors, McpHandle};
use caudra_config::config_file::{global_config_path, project_config_path};
use caudra_config::decisions::DecisionsConfig;
use caudra_config::own_writes::{self, fingerprint};
use caudra_config::providers::ProvidersConfig;
use caudra_config::settings::{ApplyTiming, NOW_KEYS, apply_timing};
use caudra_config::websearch::WebsearchConfig;
use caudra_config::{Config, PermissionsConfig, fail_closed_permissions, try_load_permissions};
use caudra_workcell::WebsearchControl;
use toml::Table;
use tracing::{debug, info, warn};

use super::replies::flash_refusal;
use super::root_mcp::RootMcp;
use super::{EventLoop, SessionRuntime, canonical_cwd, same_directory};
use crate::agent::Settings;
use crate::app::decisions::switched;

const SEPARATOR: &str = " · ";
const LIST_SEPARATOR: &str = ", ";
const RELOADED: &str = "Reloaded";
const SETTINGS_FILE: &str = "caudra.toml";
pub(super) const PERMISSIONS_FILE: &str = "permissions.toml";
const PROVIDERS_FILE: &str = "providers.toml";
const MCP_FILE: &str = "mcp.toml";
const SKILLS_LABEL: &str = "skills";
const PROMPT_PROFILES_LABEL: &str = "system prompts";
const COMMANDS_LABEL: &str = "commands";
const SETTINGS_KEPT: &str = "keeping the last valid settings";
const PROVIDERS_KEPT: &str = "keeping the last valid providers";
const MCP_KEPT: &str = "keeping the running servers";
const PROFILES_KEPT: &str = "a session using one keeps the version it loaded";
pub(super) const PERMISSIONS_FAILED_CLOSED: &str =
    "every tool call is denied until the file loads again";
const PERMISSIONS_REVIEW: &str = "project rules wait for review in /permissions";
const MCP_ERROR_PREFIX: &str = "MCP config error: ";
const DECISION_ENGINE: &str = "decision engine";
const DECISION_ENGINE_KEPT: &str = "keeping the running decision engine";
const DECISIONS_TURNED_OFF: &str =
    "the active decision endpoint is gone from providers.toml, so decisions are off";
const KEY_PATH_SEPARATOR: char = '.';
const INIT_LUA_CHANGED: &str = "init.lua changed; /reload runs it again";
const GLOBAL_ENV_CHANGED: &str = "the global .env changed: {env:NAME} references in config files and websearch backend variables follow it, but shell commands and other keys read from the environment keep their startup values until Caudra restarts";
const PROJECT_ENV_CHANGED: &str = "the project .env changed; restart Caudra to apply it";
/// Sources read from files, as opposed to directories, so their bytes tell
/// an edit from a save that changed nothing.
const FILE_SOURCES: [ConfigSource; 7] = [
    ConfigSource::Settings,
    ConfigSource::Permissions,
    ConfigSource::Mcp,
    ConfigSource::Providers,
    ConfigSource::DecisionQuestions,
    ConfigSource::GlobalEnv,
    ConfigSource::ProjectEnv,
];
/// What a directory only tabs work in reads of its own, merged over the
/// global files of the same source.
const TAB_ROOT_SOURCES: [ConfigSource; 3] = [
    ConfigSource::Permissions,
    ConfigSource::Commands,
    ConfigSource::Mcp,
];

/// Re-reads the settings layers in a directory, merging the `init.lua` layers
/// recorded at startup rather than running the scripts again.
pub type SettingsReloader = Arc<dyn Fn(&Path) -> Result<Config, String> + Send + Sync>;

/// How a source's files changed since it was last applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Someone other than Caudra edited them, so the user hears about it.
    Edited,
    /// Caudra wrote them itself, so they apply without a word.
    Own,
}

/// What each watched file held when it was last applied: its content
/// fingerprint, or `None` while it does not exist.
struct Fingerprints(HashMap<PathBuf, Option<u64>>);

/// One file as it reads now.
struct Reading {
    print: Option<u64>,
    own: bool,
}

impl Reading {
    fn of(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => Self {
                print: Some(fingerprint(&bytes)),
                own: own_writes::is_own(path, &bytes),
            },
            Err(_) => Self {
                print: None,
                own: false,
            },
        }
    }
}

impl Fingerprints {
    fn read(roots: &WatchRoots) -> Self {
        Self(
            FILE_SOURCES
                .iter()
                .flat_map(|source| source_files(*source, roots))
                .map(|path| {
                    let print = Reading::of(&path).print;
                    (path, print)
                })
                .collect(),
        )
    }

    /// The sources in `sources` whose files changed, and how. A directory
    /// source always counts as edited. Every file is read once, so a file that
    /// several sources share, such as the global `.env`, counts for each.
    fn triage(
        &mut self,
        sources: &BTreeSet<ConfigSource>,
        roots: &WatchRoots,
    ) -> BTreeMap<ConfigSource, Change> {
        let mut readings: HashMap<PathBuf, Reading> = HashMap::new();
        let mut changes = BTreeMap::new();
        for &source in sources {
            let files = source_files(source, roots);
            if files.is_empty() {
                changes.insert(source, Change::Edited);
                continue;
            }
            let mut change = None;
            for path in files {
                let reading = readings
                    .entry(path.clone())
                    .or_insert_with(|| Reading::of(&path));
                if self.0.get(&path) == Some(&reading.print) {
                    continue;
                }
                change = Some(match change {
                    Some(Change::Edited) => Change::Edited,
                    _ if reading.own => Change::Own,
                    _ => Change::Edited,
                });
            }
            if let Some(change) = change {
                changes.insert(source, change);
            }
        }
        self.0.extend(
            readings
                .into_iter()
                .map(|(path, reading)| (path, reading.print)),
        );
        changes
    }
}

/// Both `caudra.toml` files as last applied, so a reload can name the tables
/// an edit touched without showing a value.
struct SettingsTables {
    global: Table,
    project: Table,
}

impl SettingsTables {
    /// A file that is missing or does not parse reads as empty; the settings
    /// reload reports why.
    fn read(roots: &WatchRoots) -> Self {
        let table = |path: Option<PathBuf>| {
            path.and_then(|path| fs::read_to_string(path).ok())
                .and_then(|text| text.parse::<Table>().ok())
                .unwrap_or_default()
        };
        Self {
            global: table(roots.global.as_deref().map(global_config_path)),
            project: table(roots.project.first().map(|cwd| project_config_path(cwd))),
        }
    }

    /// The top-level keys whose values differ in either file, with each of
    /// [`NOW_KEYS`] named as `table.key` apart from the rest of its table.
    fn changed_keys(&self, after: &Self) -> BTreeMap<String, bool> {
        let mut changed = BTreeMap::new();
        let mut compare = |before: &Table, after: &Table| {
            for key in before.keys().chain(after.keys()) {
                let (mut old, mut new) = (before.get(key).cloned(), after.get(key).cloned());
                for (table, now_key) in NOW_KEYS.iter().filter(|(table, _)| table == key) {
                    let take = |value: &mut Option<toml::Value>| {
                        let (parents, leaf) = now_key
                            .rsplit_once(KEY_PATH_SEPARATOR)
                            .map_or((None, *now_key), |(parents, leaf)| (Some(parents), leaf));
                        let mut table = value.as_mut().and_then(toml::Value::as_table_mut)?;
                        for parent in parents
                            .into_iter()
                            .flat_map(|path| path.split(KEY_PATH_SEPARATOR))
                        {
                            table = table.get_mut(parent).and_then(toml::Value::as_table_mut)?;
                        }
                        table.remove(leaf)
                    };
                    if take(&mut old) != take(&mut new) {
                        changed.insert(format!("{table}.{now_key}"), false);
                    }
                }
                if old != new {
                    let table = old.or(new).is_some_and(|value| value.is_table());
                    changed.insert(key.clone(), table);
                }
            }
        };
        compare(&self.global, &after.global);
        compare(&self.project, &after.project);
        changed
    }
}

/// When each changed key applies, by [`apply_timing`]. `None` when no key changed, as for an
/// edit to a comment.
fn settings_note(changed: &BTreeMap<String, bool>) -> Option<String> {
    let label = |key: &str, table: bool| {
        if table {
            format!("[{key}]")
        } else {
            key.to_owned()
        }
    };
    let mut buckets: [Vec<String>; ApplyTiming::ALL.len()] = Default::default();
    for (key, &table) in changed {
        let (top, rest) = key.split_once(KEY_PATH_SEPARATOR).unwrap_or((key, ""));
        buckets[apply_timing(top, rest) as usize].push(label(key, table));
    }
    let parts: Vec<String> = ApplyTiming::ALL
        .into_iter()
        .zip(buckets)
        .filter(|(_, keys)| !keys.is_empty())
        .map(|(timing, keys)| format!("{} {}", keys.join(LIST_SEPARATOR), timing.suffix()))
        .collect();
    (!parts.is_empty()).then(|| parts.join(LIST_SEPARATOR))
}

/// The settings `current` runs with, the defaults while none is installed.
fn running_decisions(current: Option<&Decisions>) -> DecisionsConfig {
    current.map_or_else(DecisionsConfig::default, |decisions| {
        decisions.config().clone()
    })
}

/// Each profile that failed to load, as `{name}.md: {reason}`. `None` once
/// every one loads.
fn profile_problem(catalog: &PromptProfileCatalog) -> Option<String> {
    let broken: Vec<String> = catalog
        .invalid()
        .map(|(name, reason)| format!("{name}.{PROFILE_EXTENSION}: {reason}"))
        .collect();
    (!broken.is_empty()).then(|| broken.join(LIST_SEPARATOR))
}

/// The watch on the files configuration is read from, how they read when
/// last applied, and how to read the settings again.
pub(super) struct ConfigReload {
    reloader: SettingsReloader,
    changed_tx: flume::Sender<ConfigChange>,
    changed_rx: flume::Receiver<ConfigChange>,
    watcher: Option<ConfigWatcher>,
    process_root: PathBuf,
    roots: WatchRoots,
    /// The project files of each other directory a local tab works in.
    tab_roots: HashMap<PathBuf, TabRootWatch>,
    fingerprints: Fingerprints,
    tables: SettingsTables,
    /// Hears the library writes this process makes itself, ahead of the watch.
    _library: LibraryListener,
    /// Hears what the hub lends this process change, which no file records.
    _endpoints: EndpointsListener,
}

/// Sources that changed, under the process's own directory or, with `root`,
/// under a directory only tabs work in.
pub(super) struct ConfigChange {
    pub(super) root: Option<PathBuf>,
    pub(super) sources: BTreeSet<ConfigSource>,
}

struct TabRootWatch {
    _watcher: Option<ConfigWatcher>,
    roots: WatchRoots,
}

impl ConfigReload {
    pub(super) fn new(reloader: SettingsReloader, cwd: &Path) -> Self {
        let (changed_tx, changed_rx) = flume::unbounded();
        let roots = WatchRoots::discover(cwd);
        let watcher = watch(roots.clone(), None, &changed_tx);
        Self {
            reloader,
            _library: follow_library(&changed_tx),
            _endpoints: follow_endpoints(&changed_tx),
            changed_tx,
            changed_rx,
            watcher,
            process_root: cwd.to_path_buf(),
            tab_roots: HashMap::new(),
            fingerprints: Fingerprints::read(&roots),
            tables: SettingsTables::read(&roots),
            roots,
        }
    }

    pub(super) fn changes(&self) -> &flume::Receiver<ConfigChange> {
        &self.changed_rx
    }

    /// Watches the project in `cwd` instead of the one before, taking its
    /// files as they read now.
    pub(super) fn rewatch(&mut self, cwd: &Path) {
        self.watcher = None;
        self.roots = WatchRoots::discover(cwd);
        self.watcher = watch(self.roots.clone(), None, &self.changed_tx);
        self.process_root = cwd.to_path_buf();
        self.tab_roots.remove(cwd);
        self.fingerprints
            .0
            .extend(Fingerprints::read(&self.roots).0);
        self.tables = SettingsTables::read(&self.roots);
    }

    /// Watches the project files of every directory in `roots` besides the
    /// process's own, and stops watching the ones no tab works in any more.
    pub(super) fn watch_tab_roots(&mut self, mut roots: BTreeSet<PathBuf>) {
        roots.remove(&self.process_root);
        self.tab_roots.retain(|root, _| roots.contains(root));
        for root in roots {
            if self.tab_roots.contains_key(&root) {
                continue;
            }
            let watched = WatchRoots::project_only(&root);
            self.fingerprints.0.extend(Fingerprints::read(&watched).0);
            let watcher = watch(watched.clone(), Some(root.clone()), &self.changed_tx);
            self.tab_roots.insert(
                root,
                TabRootWatch {
                    _watcher: watcher,
                    roots: watched,
                },
            );
        }
    }

    /// The sources whose files under the process's own directory changed, and
    /// among them those whose global files did, which every directory a tab
    /// works in reads as well.
    fn triage(
        &mut self,
        sources: &BTreeSet<ConfigSource>,
    ) -> (BTreeMap<ConfigSource, Change>, BTreeSet<ConfigSource>) {
        let global = WatchRoots {
            project: Vec::new(),
            ..self.roots.clone()
        };
        let global_changes = self.fingerprints.triage(sources, &global);
        let mut changes = self.fingerprints.triage(sources, &self.roots);
        for (&source, &change) in &global_changes {
            changes
                .entry(source)
                .and_modify(|merged| {
                    if change == Change::Edited {
                        *merged = change;
                    }
                })
                .or_insert(change);
        }
        let shared = global_changes
            .into_keys()
            .filter(|source| TAB_ROOT_SOURCES.contains(source))
            .collect();
        (changes, shared)
    }

    /// The top-level `caudra.toml` keys that changed since the settings were
    /// last applied, which they now are.
    fn settings_changes(&mut self) -> BTreeMap<String, bool> {
        let after = SettingsTables::read(&self.roots);
        let changed = self.tables.changed_keys(&after);
        self.tables = after;
        changed
    }
}

fn watch(
    roots: WatchRoots,
    root: Option<PathBuf>,
    changed: &flume::Sender<ConfigChange>,
) -> Option<ConfigWatcher> {
    let changed = changed.clone();
    ConfigWatcher::spawn(roots, move |sources| {
        let _ = changed.send(ConfigChange {
            root: root.clone(),
            sources,
        });
    })
    .map_err(|error| warn!(%error, "config files are not watched; /reload applies edits"))
    .ok()
}

/// Hands the process's own library writes to the reload as changes to its own directory.
fn follow_library(changed: &flume::Sender<ConfigChange>) -> LibraryListener {
    let changed = changed.clone();
    library::listen(move |sources| {
        let _ = changed.send(ConfigChange {
            root: None,
            sources: sources.clone(),
        });
    })
}

/// Hands each change of the endpoints the hub lends this process to the reload as a change
/// to its own directory.
fn follow_endpoints(changed: &flume::Sender<ConfigChange>) -> EndpointsListener {
    let changed = changed.clone();
    follow::listen(move || {
        let _ = changed.send(ConfigChange {
            root: None,
            sources: BTreeSet::from([ConfigSource::Endpoints]),
        });
    })
}

/// The global `.env` changed, which `{env:NAME}` references in `[websearch]` and the variables
/// it leaves unset both follow. Settings that do not load keep what is in force; the
/// `caudra.toml` reload reports why.
fn websearch_env_changed(
    control: Option<&WebsearchControl>,
    reloader: &SettingsReloader,
    cwd: Option<&Path>,
    report: &mut Report,
) {
    let (Some(control), Some(cwd)) = (control, cwd) else {
        return;
    };
    if let Ok(config) = reloader(cwd) {
        apply_websearch(control, &config.websearch, report);
    }
}

/// `[websearch]` as it reads now. A reading that leaves every setting alone says nothing, and
/// keeps searches prepared before it valid.
fn apply_websearch(control: &WebsearchControl, config: &WebsearchConfig, report: &mut Report) {
    let applied = control.apply(config);
    if applied.changed {
        report.problems.extend(applied.warnings());
        report.note(applied.summary());
    }
}

/// What one reload did, as the single line the user is shown.
#[derive(Default)]
struct Report {
    problems: Vec<String>,
    reloaded: Vec<&'static str>,
    notes: Vec<String>,
}

impl Report {
    fn note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// Takes `part` in, dropping what it says went well when Caudra made
    /// the change itself. Problems are always kept.
    fn merge(&mut self, part: Self, change: Change) {
        self.problems.extend(part.problems);
        if change == Change::Edited {
            self.reloaded.extend(part.reloaded);
            for note in part.notes {
                self.note(note);
            }
        }
    }

    fn render(&self) -> Option<String> {
        let mut parts = self.problems.clone();
        if !self.reloaded.is_empty() {
            parts.push(format!("{RELOADED} {}", self.reloaded.join(LIST_SEPARATOR)));
        }
        parts.extend(self.notes.iter().cloned());
        (!parts.is_empty()).then(|| parts.join(SEPARATOR))
    }
}

impl EventLoop<'_> {
    pub(super) fn apply_config_change(&mut self, change: ConfigChange) {
        match change.root {
            Some(root) => self.apply_root_config_changes(&root, &change.sources),
            None => self.apply_config_changes(change.sources),
        }
    }

    pub(super) fn apply_config_changes(&mut self, sources: BTreeSet<ConfigSource>) {
        let (changes, shared) = self.config_reload.triage(&sources);
        if changes.is_empty() {
            debug!(?sources, "config files unchanged");
            return;
        }
        let mut report = Report::default();
        let cwd = self.config_reload.process_root.clone();
        let mut publish = false;
        for (&source, &change) in &changes {
            let mut part = Report::default();
            publish |= self.apply_source(source, Some(&cwd), &mut part);
            report.merge(part, change);
        }
        if publish {
            self.publish_settings();
        }
        info!(
            changes = ?changes,
            problems = report.problems.len(),
            "applied configuration changes"
        );
        if let Some(message) = report.render() {
            self.focused_app().flash(message);
        }
        self.apply_shared_changes(&shared);
    }

    /// Reads the global files in `shared` again for the tabs in every other
    /// directory, whose own files merge over them. The process's report already
    /// named the change, so those tabs hear only of problems.
    fn apply_shared_changes(&mut self, shared: &BTreeSet<ConfigSource>) {
        if shared.is_empty() {
            return;
        }
        let changes = shared.iter().map(|&source| (source, Change::Own)).collect();
        let roots: Vec<PathBuf> = self.config_reload.tab_roots.keys().cloned().collect();
        for root in roots {
            self.apply_tab_root_changes(&root, &changes);
        }
    }

    /// Reads the settings again although no watched file changed: a file a `{file:…}` reference
    /// reads, such as a remembered secret's, now holds something else. Caudra changed it, so
    /// only problems are shown.
    pub(super) fn reread_settings(&mut self) {
        let cwd = env::current_dir().ok();
        let mut part = Report::default();
        if self.reload_settings(cwd.as_deref(), &mut part) {
            self.publish_settings();
        }
        let mut report = Report::default();
        report.merge(part, Change::Own);
        info!(
            problems = report.problems.len(),
            "read settings again for a referenced file"
        );
        if let Some(message) = report.render() {
            self.focused_app().flash(message);
        }
    }

    /// Applies one changed source, and says whether sessions need the
    /// settings published again.
    fn apply_source(
        &mut self,
        source: ConfigSource,
        cwd: Option<&Path>,
        report: &mut Report,
    ) -> bool {
        match source {
            ConfigSource::Settings => return self.reload_settings(cwd, report),
            ConfigSource::PromptProfiles => {
                self.reload_prompt_profiles(report);
                report.reloaded.push(PROMPT_PROFILES_LABEL);
                return true;
            }
            ConfigSource::Mcp => return self.reload_mcp(cwd, report),
            ConfigSource::Permissions => {
                if let Some(cwd) = cwd {
                    self.reload_permissions(cwd, report);
                }
            }
            ConfigSource::Commands => {
                if let Some(cwd) = cwd {
                    self.reload_commands(cwd);
                    report.reloaded.push(COMMANDS_LABEL);
                }
            }
            ConfigSource::Providers => {
                if self.check_providers(report)
                    && let Some(decisions) = self.reload_decision_endpoint(report)
                    && decisions.endpoint().is_none()
                {
                    report.note(DECISIONS_TURNED_OFF);
                }
            }
            ConfigSource::Endpoints => {
                if let Some(decisions) = self.reload_decision_endpoint(report) {
                    report.note(switched(&decisions));
                }
            }
            ConfigSource::DecisionQuestions => {
                let current = self.ctx.permissions.decisions();
                let config = running_decisions(current.as_ref());
                if self
                    .rebuild_decisions(current, config, true, report)
                    .is_some()
                {
                    report.reloaded.push(PERMISSION_QUESTION_FILE);
                }
            }
            ConfigSource::Skills => {
                skill::refresh(ToolRegistry::global());
                report.reloaded.push(SKILLS_LABEL);
            }
            ConfigSource::InitLua => report.note(INIT_LUA_CHANGED),
            ConfigSource::GlobalEnv => {
                report.note(GLOBAL_ENV_CHANGED);
                websearch_env_changed(
                    self.ctx.websearch.as_ref(),
                    &self.config_reload.reloader,
                    cwd,
                    report,
                );
            }
            ConfigSource::ProjectEnv => report.note(PROJECT_ENV_CHANGED),
        }
        false
    }

    /// Records the config files that failed to load when the TUI started,
    /// so the status bar shows them from the first frame.
    pub(super) fn check_config_files(&mut self, cwd: &Path) {
        let _ = self.checked_permissions(cwd);
        let mcp_config_errors = self.ctx.mcp.errors();
        if !mcp_config_errors.is_empty() {
            self.ctx
                .config_problems
                .set(MCP_FILE, mcp_config_errors.to_string(), MCP_KEPT);
        }
        self.check_providers(&mut Report::default());
        self.check_prompt_profiles(&mut Report::default());
    }

    /// Records the profiles that failed to load, which a session keeps using
    /// as it loaded them, so the status bar shows them until they load again.
    fn check_prompt_profiles(&mut self, report: &mut Report) {
        match profile_problem(&self.ctx.prompt_profiles) {
            Some(error) => {
                report.problems.push(format!("{error}; {PROFILES_KEPT}"));
                self.ctx
                    .config_problems
                    .set(PROMPT_PROFILES_LABEL, error, PROFILES_KEPT);
            }
            None => self.ctx.config_problems.clear(PROMPT_PROFILES_LABEL),
        }
    }

    /// The permissions in `cwd`, recording a file that fails to load so the
    /// status bar shows it until it loads again. The caller denies every tool
    /// call meanwhile, so a broken edit never leaves a looser policy in force.
    pub(super) fn checked_permissions(&mut self, cwd: &Path) -> Result<PermissionsConfig, String> {
        let loaded = try_load_permissions(cwd);
        match &loaded {
            Ok(_) => self.ctx.config_problems.clear(PERMISSIONS_FILE),
            Err(error) => {
                warn!(%error, "permissions failed closed");
                self.ctx.config_problems.set(
                    PERMISSIONS_FILE,
                    error.clone(),
                    PERMISSIONS_FAILED_CLOSED,
                );
            }
        }
        loaded
    }

    /// Whether `providers.toml` loads.
    fn check_providers(&mut self, report: &mut Report) -> bool {
        match ProvidersConfig::check() {
            Ok(()) => {
                self.ctx.config_problems.clear(PROVIDERS_FILE);
                report.reloaded.push(PROVIDERS_FILE);
                true
            }
            Err(error) => {
                report.problems.push(format!("{error}; {PROVIDERS_KEPT}"));
                self.ctx
                    .config_problems
                    .set(PROVIDERS_FILE, error, PROVIDERS_KEPT);
                false
            }
        }
    }

    /// The active endpoint as it resolves now, the hub's as it lends it. A table that is
    /// gone turns decisions off, as at startup; one that does not resolve keeps the running
    /// engine. The engine every session switched to, if they switched.
    fn reload_decision_endpoint(&mut self, report: &mut Report) -> Option<Decisions> {
        let current = self.ctx.permissions.decisions();
        let running = running_decisions(current.as_ref());
        match resolve_active_decisions(&running, &self.ctx.storage, ProvidersConfig::load) {
            Ok(config) => self.rebuild_decisions(current, config, false, report),
            Err(error) => {
                warn!(%error, "active decision endpoint does not resolve");
                report
                    .problems
                    .push(format!("{error}; {DECISION_ENGINE_KEPT}"));
                None
            }
        }
    }

    /// Every session screens with an engine built from `config`, unless the running one
    /// already is, with the key it reads now, and nothing asks to `reread` its files. The
    /// engine built, if one was; a failure keeps the running engine.
    fn rebuild_decisions(
        &mut self,
        current: Option<Decisions>,
        config: DecisionsConfig,
        reread: bool,
        report: &mut Report,
    ) -> Option<Decisions> {
        match rebuilt_decisions(current.as_ref(), config, reread, &self.ctx.storage)? {
            Ok(decisions) => {
                self.ctx.config_problems.clear(DECISION_ENGINE);
                self.install_decisions(&decisions);
                info!(
                    endpoint = decisions.endpoint().map(|endpoint| endpoint.name.as_str()),
                    reread, "decision engine rebuilt"
                );
                Some(decisions)
            }
            Err(error) => {
                warn!(%error, "decision engine rebuild failed");
                report
                    .problems
                    .push(format!("{error}; {DECISION_ENGINE_KEPT}"));
                self.ctx.config_problems.set(
                    DECISION_ENGINE,
                    error.to_string(),
                    DECISION_ENGINE_KEPT,
                );
                None
            }
        }
    }

    /// `ui.show_decisions` as saved, in every session.
    fn apply_show_decisions(&mut self, shown: bool) {
        if self.ctx.ui_config.show_decisions == shown {
            return;
        }
        self.ctx.ui_config.show_decisions = shown;
        for runtime in &mut self.sessions {
            runtime.app.set_show_decisions(shown);
        }
    }

    /// Whether settings were read; an invalid file keeps the ones in force.
    fn reload_settings(&mut self, cwd: Option<&Path>, report: &mut Report) -> bool {
        let Some(cwd) = cwd else {
            return false;
        };
        match (self.config_reload.reloader)(cwd) {
            Ok(config) => {
                self.ctx.config_problems.clear(SETTINGS_FILE);
                let packs_switched =
                    self.ctx.config.builtin_skills.packs() != config.agent.builtin_skills.packs();
                let skills_switched = self.ctx.config.builtin_skills != config.agent.builtin_skills;
                self.ctx.config = config.agent;
                for runtime in &mut self.sessions {
                    runtime.app.settings.task_model_choice = self.ctx.config.task_model_choice;
                }
                if packs_switched {
                    self.apply_skill_packs(cwd, report);
                } else if skills_switched {
                    skill::refresh(ToolRegistry::global());
                }
                for runtime in self
                    .sessions
                    .iter()
                    .filter(|runtime| runtime.app.runtime_in_process)
                {
                    runtime
                        .app
                        .state
                        .autopilot
                        .set_limits(config.autopilot.clone());
                }
                self.ctx.autopilot = config.autopilot;
                let current = self.ctx.permissions.decisions();
                let endpoint = current
                    .as_ref()
                    .and_then(|decisions| decisions.endpoint().cloned());
                self.rebuild_decisions(
                    current,
                    config.decisions.with_endpoint(endpoint),
                    false,
                    report,
                );
                self.apply_show_decisions(config.ui.show_decisions);
                let changed = self.config_reload.settings_changes();
                // Read even when the table is unchanged, since a variable it leaves to the
                // environment may have moved.
                if let Some(control) = &self.ctx.websearch {
                    apply_websearch(control, &config.websearch, report);
                }
                if let Some(note) = settings_note(&changed) {
                    report.reloaded.push(SETTINGS_FILE);
                    report.note(note);
                }
                true
            }
            Err(error) => {
                warn!(%error, "settings reload failed");
                report.problems.push(format!("{error}; {SETTINGS_KEPT}"));
                self.ctx
                    .config_problems
                    .set(SETTINGS_FILE, error, SETTINGS_KEPT);
                false
            }
        }
    }

    /// A skill pack turned on or off: the skills and pstack's bundled hooks the reloader
    /// installed or removed, which each hook runtime lists at its next scan, the
    /// `pstack-*` profiles, and the `/<pack>:` commands of every tab.
    fn apply_skill_packs(&mut self, cwd: &Path, report: &mut Report) {
        skill::refresh(ToolRegistry::global());
        self.reload_prompt_profiles(report);
        self.reload_commands(cwd);
        let packs = self.ctx.config.builtin_skills.packs();
        for runtime in &mut self.sessions {
            runtime.app.set_skill_packs(packs.clone());
        }
    }

    /// A session keeps a profile that is gone from disk, or broken, as it was
    /// loaded. Every tab takes the rest, so an agent it spawns later builds
    /// from what is on disk now.
    fn reload_prompt_profiles(&mut self, report: &mut Report) {
        let catalog = Arc::new(PromptProfileCatalog::discover_user(
            self.ctx.config.builtin_skills.pstack,
        ));
        catalog.refresh(&mut self.ctx.default_prompt_profile);
        for runtime in &mut self.sessions {
            runtime.app.adopt_prompt_profiles(&catalog);
        }
        self.ctx.prompt_profiles = catalog;
        self.check_prompt_profiles(report);
    }

    fn publish_settings(&mut self) {
        for index in 0..self.sessions.len() {
            let settings = Box::new(Settings {
                config: self.ctx.config.clone(),
                prompt_profiles: Arc::clone(&self.ctx.prompt_profiles),
                mcp: self.sessions[index].mcp.handle.clone(),
            });
            self.apply_own_then(
                index,
                |reply| SessionCommand::ReloadSettings { settings, reply },
                flash_refusal,
            );
        }
    }

    /// Project allows that changed wait for review, which the status bar
    /// offers rather than opening a dialog mid-task.
    fn reload_permissions(&mut self, cwd: &Path, report: &mut Report) {
        let permissions = match self.checked_permissions(cwd) {
            Ok(permissions) => {
                report.reloaded.push(PERMISSIONS_FILE);
                permissions
            }
            Err(error) => {
                report
                    .problems
                    .push(format!("{error}; {PERMISSIONS_FAILED_CLOSED}"));
                fail_closed_permissions()
            }
        };
        self.ctx
            .permissions
            .set_project_with_config(cwd, permissions.clone());
        self.reload_tab_permissions(cwd, permissions);
        if self.ctx.permissions.needs_project_permission_config_trust() {
            report.note(PERMISSIONS_REVIEW);
        }
    }

    /// [`Self::reload_permissions`] for a directory only tabs work in, whose
    /// failure the tabs there report rather than the status bar.
    fn reload_root_permissions(&mut self, root: &Path, report: &mut Report) {
        let permissions = match try_load_permissions(root) {
            Ok(permissions) => {
                report.reloaded.push(PERMISSIONS_FILE);
                permissions
            }
            Err(error) => {
                warn!(%error, root = %root.display(), "permissions failed closed");
                report
                    .problems
                    .push(format!("{error}; {PERMISSIONS_FAILED_CLOSED}"));
                fail_closed_permissions()
            }
        };
        self.reload_tab_permissions(root, permissions);
        if self.sessions_in(root).any(|runtime| {
            runtime
                .app
                .permissions
                .needs_project_permission_config_trust()
        }) {
            report.note(PERMISSIONS_REVIEW);
        }
    }

    fn reload_tab_permissions(&mut self, root: &Path, permissions: PermissionsConfig) {
        for runtime in self.sessions_in(root) {
            runtime.app.reload_permissions(root, permissions.clone());
        }
    }

    /// The tabs working in `root`, which take its project files.
    fn sessions_in<'a>(
        &'a mut self,
        root: &'a Path,
    ) -> impl Iterator<Item = &'a mut SessionRuntime> {
        self.sessions
            .iter_mut()
            .filter(move |runtime| same_directory(Path::new(&runtime.app.state.session.cwd), root))
    }

    fn reload_commands(&mut self, cwd: &Path) {
        self.ctx.custom_commands = self.reload_tab_commands(cwd);
    }

    fn reload_tab_commands(&mut self, root: &Path) -> Arc<[CustomCommand]> {
        let commands: Arc<[CustomCommand]> = if self.ctx.no_commands {
            Arc::from([])
        } else {
            Arc::from(discover_commands(
                root,
                &self.ctx.config.builtin_skills.packs(),
            ))
        };
        for runtime in self.sessions_in(root) {
            runtime.app.reload_commands(Arc::clone(&commands));
        }
        commands
    }

    /// An invalid file keeps every server running as it was. When startup
    /// found no servers, the first valid file with one starts a manager, and
    /// whether the sessions need the settings published again to adopt it.
    fn reload_mcp(&mut self, cwd: Option<&Path>, report: &mut Report) -> bool {
        let Some(cwd) = cwd else {
            return false;
        };
        match self.reload_servers(cwd, report) {
            Err(errors) => {
                self.ctx
                    .config_problems
                    .set(MCP_FILE, errors.to_string(), MCP_KEPT);
                false
            }
            Ok(started) => {
                self.ctx.config_problems.clear(MCP_FILE);
                started
            }
        }
    }

    /// [`Self::reload_mcp`] for a directory only tabs work in.
    fn reload_root_mcp(&mut self, root: &Path, report: &mut Report) -> bool {
        self.reload_servers(root, report).unwrap_or(false)
    }

    /// Reloads the servers of `root` from its `mcp.toml`, one set for each
    /// space with tabs there, and says whether it started any where there were
    /// none before.
    fn reload_servers(
        &mut self,
        root: &Path,
        report: &mut Report,
    ) -> Result<bool, McpConfigErrors> {
        let sets = canonical_cwd(root)
            .map(|root| self.ctx.root_mcps.of(&root))
            .unwrap_or_default();
        let configs = sets
            .iter()
            .map(|servers| try_load_config(root, &servers.space))
            .collect::<Result<Vec<_>, _>>();
        let configs = match configs {
            Ok(configs) => configs,
            Err(errors) => {
                warn!(%errors, root = %root.display(), "mcp config reload failed");
                report
                    .problems
                    .push(format!("{MCP_ERROR_PREFIX}{errors}; {MCP_KEPT}"));
                for servers in &sets {
                    self.show_mcp_errors(servers, errors.clone());
                }
                return Err(errors);
            }
        };
        let (mut reloaded, mut started) = (false, false);
        for (servers, config) in sets.iter().zip(configs) {
            self.show_mcp_errors(servers, McpConfigErrors::new(root.to_path_buf()));
            if let Some(handle) = &servers.handle {
                handle.reload(config);
                reloaded = true;
            } else if let Some(handle) = start_with_config(config, &servers.space) {
                self.adopt_servers(root, servers, handle);
                started = true;
            }
        }
        if reloaded || started {
            report.reloaded.push(MCP_FILE);
        }
        Ok(started)
    }

    /// Puts the ones running on `servers`, which had none, on `handle`'s.
    fn adopt_servers(&mut self, root: &Path, servers: &Arc<RootMcp>, handle: McpHandle) {
        let reader = handle.reader();
        let started = Arc::new(RootMcp::new(Some(handle), servers.errors(), &servers.space));
        if let Ok(root) = canonical_cwd(root) {
            self.ctx.root_mcps.replace(&root, &started);
        }
        for runtime in self.sessions_on(servers) {
            runtime.app.adopt_mcp_reader(reader.clone());
            runtime.mcp = Arc::clone(&started);
        }
        if Arc::ptr_eq(&self.ctx.mcp, servers) {
            self.ctx.mcp = started;
        }
    }

    /// The tabs on `servers`, which one directory's `mcp.toml` drives.
    fn sessions_on<'a>(
        &'a mut self,
        servers: &'a Arc<RootMcp>,
    ) -> impl Iterator<Item = &'a mut SessionRuntime> {
        self.sessions
            .iter_mut()
            .filter(move |runtime| Arc::ptr_eq(&runtime.mcp, servers))
    }

    fn show_mcp_errors(&mut self, servers: &Arc<RootMcp>, errors: McpConfigErrors) {
        for runtime in self.sessions_on(servers) {
            runtime.app.set_mcp_config_errors(errors.clone());
        }
        servers.set_errors(errors);
    }

    /// Applies the changes under `root`, a directory only tabs work in, to
    /// those tabs alone. Its global files are the process watch's to apply.
    fn apply_root_config_changes(&mut self, root: &Path, sources: &BTreeSet<ConfigSource>) {
        let reload = &mut self.config_reload;
        let Some(watch) = reload.tab_roots.get(root) else {
            return;
        };
        let changes = reload.fingerprints.triage(sources, &watch.roots);
        if changes.is_empty() {
            debug!(?sources, root = %root.display(), "config files unchanged");
            return;
        }
        self.apply_tab_root_changes(root, &changes);
    }

    /// Applies `changes` to the tabs working in `root`, a directory only tabs
    /// work in, and tells those tabs what the reload did.
    fn apply_tab_root_changes(&mut self, root: &Path, changes: &BTreeMap<ConfigSource, Change>) {
        let mut report = Report::default();
        let mut publish = false;
        for (&source, &change) in changes {
            let mut part = Report::default();
            match source {
                ConfigSource::Permissions => self.reload_root_permissions(root, &mut part),
                ConfigSource::Commands => {
                    self.reload_tab_commands(root);
                    part.reloaded.push(COMMANDS_LABEL);
                }
                ConfigSource::Mcp => publish |= self.reload_root_mcp(root, &mut part),
                ConfigSource::ProjectEnv => part.note(PROJECT_ENV_CHANGED),
                _ => {}
            }
            report.merge(part, change);
        }
        if publish {
            self.publish_settings();
        }
        info!(
            root = %root.display(),
            changes = ?changes,
            problems = report.problems.len(),
            "applied configuration changes in a tab's directory"
        );
        if let Some(message) = report.render() {
            for runtime in self.sessions_in(root) {
                runtime.app.flash(message.clone());
            }
        }
    }

    /// Keeps a watch on the directory of every local tab.
    pub(super) fn sync_config_watches(&mut self) {
        let roots = self
            .sessions
            .iter()
            .map(|runtime| runtime.app.local_directory())
            .collect();
        self.config_reload.watch_tab_roots(roots);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use caudra_agent::code::drawing::skill::slide_decks_skill;
    use caudra_agent::config_watch::{ConfigSource, LIBRARY_SOURCES, WatchRoots};
    use caudra_agent::decisions::follow;
    use caudra_agent::library;
    use caudra_agent::prompt::profile::{PROFILE_DIR, PROFILE_EXTENSION, PromptProfileCatalog};
    use caudra_agent::session::turn::ModelSlot;
    use caudra_agent::tools::ToolRegistry;
    use caudra_agent::tools::native::skill::{self, install_builtin_skill, remove_builtin_skill};
    use caudra_agent::{AgentConfig, PromptAdmission};
    use caudra_config::CacheWarmingMode;
    use caudra_config::files::PERMISSIONS;
    use caudra_config::own_writes;
    use caudra_config::websearch::{
        SearxngSettings, SecretValue, WebsearchBackendName, WebsearchConfig,
    };
    use caudra_config::{Effect, PROJECT_DIR, RawConfig};
    use caudra_providers::provider::{BoxFuture, CacheWarm, Provider};
    use caudra_providers::provider_accounts::hub::install_hub_leases;
    use caudra_providers::{
        AgentError, CacheKey, ContentBlock, Message, Model, ModelInfo, ProviderEvent,
        RequestOptions, Role, StopReason, StreamResponse,
    };
    use caudra_storage::active_endpoint::EndpointSelection;
    use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
    use caudra_workcell::{WebsearchControl, WorkcellHost};
    use ratatui::DefaultTerminal;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::tests::{
        idle_runtime_configured, idle_runtime_with_context, quiet_event_loop, undrawn_terminal,
    };
    use super::{
        ApplyTiming, Change, ConfigChange, ConfigReload, EventLoop, Fingerprints, LIST_SEPARATOR,
        RELOADED, Report, SEPARATOR, SETTINGS_FILE, SettingsReloader, SettingsTables, TabRootWatch,
        apply_websearch, canonical_cwd, follow_endpoints, follow_library, profile_problem,
        settings_note, websearch_env_changed,
    };
    use crate::AppSession;
    use crate::app::decisions::tests::{LENDER, LENT_ENDPOINT, LendingHub, MODEL};
    use crate::components::{register_native_tools, test_model};

    const WEBSEARCH_TABLE: &str = "websearch";
    const NOW_SUFFIX: &str = ApplyTiming::Now.suffix();
    const LIVE_SUFFIX: &str = ApplyTiming::NextTurn.suffix();
    const RELOAD_SUFFIX: &str = ApplyTiming::Reload.suffix();
    const RESTART_SUFFIX: &str = ApplyTiming::Restart.suffix();
    const PROBLEM: &str = "providers.toml: expected `=`";
    const FIRST: &str = "skills";
    const SECOND: &str = "commands";
    const NOTE: &str = "init.lua changed";
    const SETTINGS: &str = "[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"dark\"\n";
    const COMMENTED: &str = "# tuned\n[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"dark\"\n";
    const AGENT_EDITED: &str = "[agent]\nmax_output_lines = 20\n\n[ui]\ntheme = \"dark\"\n";
    const UI_AND_FLAG_EDITED: &str =
        "always_yolo = true\n[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"light\"\n";
    const SHOW_DECISIONS_EDITED: &str =
        "[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"dark\"\nshow_decisions = false\n";
    const UI_AND_SHOW_DECISIONS_EDITED: &str =
        "[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"light\"\nshow_decisions = false\n";
    const PSTACK_OFF: &str = "[plugins.skill]\npstack = false\n";
    const PSTACK_ON: &str = "[plugins.skill]\npstack = true\n";
    const PSTACK_ON_DOCS_OFF: &str = "[plugins.skill]\npstack = true\ndocs = false\n";
    const PSTACK_KEY: &str = "plugins.skill.pstack";
    const MATTPOCOCK_ON: &str = "[plugins.skill]\npstack = false\nmattpocock = true\n";
    const MATTPOCOCK_KEY: &str = "plugins.skill.mattpocock";
    const EMIL_ON: &str = "[plugins.skill]\npstack = false\nemil = true\n";
    const EMIL_KEY: &str = "plugins.skill.emil";
    const KNOWLEDGE_WORK_ON: &str = "[plugins.skill]\npstack = false\nknowledge_work = true\n";
    const KNOWLEDGE_WORK_KEY: &str = "plugins.skill.knowledge_work";
    const PLUGINS_TABLE: &str = "plugins";
    const DECISIONS_ADDED: &str = "[agent]\nmax_output_lines = 10\n\n[ui]\ntheme = \"dark\"\n\n[decisions.features]\nmemory_search = \"enforce\"\n";
    const LOADING_PROFILE: (&str, &str) = ("review", "Review carefully.");
    const EMPTY_PROFILE: (&str, &str) = ("blank", "");
    const UNCLOSED_PROFILE: (&str, &str) = ("draft", "---\nlayout: custom\nReview.");
    const EMPTY_FILE: &str = "blank.md";
    const UNCLOSED_FILE: &str = "draft.md";
    const DELIVERY_DEADLINE: Duration = Duration::from_secs(10);
    const DENIED_SCOPE: &str = "touch reload-routing-probe";
    const DENYING_POLICY: &str =
        "version = 2\n\n[shell]\ndeny = [\"touch reload-routing-probe\"]\n";
    const GLOBAL_POLICY: &str = "version = 2\n";
    const PROMPT: &str = "Warm the cache.";
    const ANSWER: &str = "Warmed.";
    const LIBRARY_UNHEARD: &str = "a library notice never reached the process's reload";
    const ENDPOINTS_UNHEARD: &str = "an endpoints notice never reached the process's reload";
    const LENT_NOT_TAKEN: &str = "the tab must screen with the endpoint the hub lends now";
    const SWITCH_REPEATED: &str = "a notice that changed nothing must say nothing";
    const WARMER_UNREACHED: &str =
        "the tab's next turn must warm as the reloaded settings say, never as it opened";

    fn roots(global: &Path) -> WatchRoots {
        WatchRoots {
            global: Some(global.to_path_buf()),
            ..WatchRoots::default()
        }
    }

    fn settings_file(dir: &TempDir) -> PathBuf {
        dir.path().join(SETTINGS_FILE)
    }

    /// A reload of `process_root` whose own files go unwatched, so only the
    /// tabs' directories report.
    pub(in crate::event_loop) fn tab_roots_only(process_root: &Path) -> ConfigReload {
        unwatched(process_root, WatchRoots::default())
    }

    /// A reload of `process_root` that has read the files under `roots` and
    /// watches none of them, so a test hands it the changes.
    fn unwatched(process_root: &Path, roots: WatchRoots) -> ConfigReload {
        let (changed_tx, changed_rx) = flume::unbounded();
        let reloader: SettingsReloader = Arc::new(|_| Err(String::new()));
        ConfigReload {
            reloader,
            _library: follow_library(&changed_tx),
            _endpoints: follow_endpoints(&changed_tx),
            changed_tx,
            changed_rx,
            watcher: None,
            process_root: process_root.to_path_buf(),
            tab_roots: Default::default(),
            fingerprints: Fingerprints::read(&roots),
            tables: SettingsTables::read(&roots),
            roots,
        }
    }

    /// A library write this process made reloads the library at once, as a change to the
    /// process's own directory.
    #[test]
    fn a_library_notice_reaches_the_reload() {
        let process = TempDir::new().unwrap();
        let reload = tab_roots_only(process.path());

        library::notify_library_changed();

        let change = reload.changes().try_recv().expect(LIBRARY_UNHEARD);
        assert!(change.root.is_none(), "{LIBRARY_UNHEARD}");
        assert_eq!(
            change.sources,
            LIBRARY_SOURCES.iter().copied().collect::<BTreeSet<_>>()
        );
    }

    /// A TUI that started before the hub lent the endpoint chosen for decisions takes it once
    /// the lending reaches the process, says so once, and keeps it on a notice that changed
    /// nothing.
    #[test]
    fn a_lent_endpoint_chosen_before_it_arrived_is_taken_once_lent() {
        let mut terminal = undrawn_terminal();
        let (tab, ctx) = idle_runtime_with_context();
        let chosen = EndpointSelection::Hub {
            hub: LENDER.to_owned(),
            name: LENT_ENDPOINT.to_owned(),
        };
        ACTIVE_DECISION_ENDPOINT
            .persist_selection(&ctx.storage, Some(&chosen))
            .unwrap();
        let reload = tab_roots_only(&ctx.permissions.project_cwd());
        let mut event_loop = quiet_event_loop(&mut terminal, vec![tab], ctx, reload);
        let notice = |event_loop: &mut EventLoop<'_>| {
            follow::notify_endpoints_changed();
            let change = event_loop
                .config_reload
                .changes()
                .try_recv()
                .expect(ENDPOINTS_UNHEARD);
            event_loop.apply_config_change(change);
        };

        install_hub_leases(Arc::new(LendingHub));
        notice(&mut event_loop);
        let flashed = event_loop.sessions[0]
            .app
            .status_bar
            .flash_text()
            .map(str::to_owned);
        event_loop.sessions[0].app.status_bar.clear_flash();
        notice(&mut event_loop);
        let reflashed = event_loop.sessions[0].app.status_bar.flash_text().is_some();
        let in_tab = event_loop.sessions[0].app.active_decision_endpoint();
        cancel_tabs(&mut event_loop);

        assert_eq!(
            in_tab.map(|endpoint| endpoint.name).as_deref(),
            Some(LENT_ENDPOINT),
            "{LENT_NOT_TAKEN}"
        );
        assert_eq!(
            flashed.as_deref(),
            Some(format!("Decisions: {LENT_ENDPOINT} · {MODEL}").as_str())
        );
        assert!(!reflashed, "{SWITCH_REPEATED}");
    }

    #[test]
    fn an_edit_in_a_tabs_directory_reports_that_directory_while_a_tab_works_there() {
        let process = TempDir::new().unwrap();
        let tab = TempDir::new().unwrap();
        let project = tab.path().join(PROJECT_DIR);
        fs::create_dir(&project).unwrap();
        let mut reload = tab_roots_only(process.path());

        reload.watch_tab_roots(BTreeSet::from([
            process.path().to_path_buf(),
            tab.path().to_path_buf(),
        ]));
        fs::write(project.join(PERMISSIONS.name), "").unwrap();
        let change = reload.changes().recv_timeout(DELIVERY_DEADLINE).unwrap();

        assert_eq!(change.root.as_deref(), Some(tab.path()));
        assert_eq!(change.sources, BTreeSet::from([ConfigSource::Permissions]));
        assert_eq!(
            reload.tab_roots.keys().collect::<Vec<_>>(),
            [&tab.path().to_path_buf()]
        );
        reload.watch_tab_roots(BTreeSet::from([process.path().to_path_buf()]));
        assert!(reload.tab_roots.is_empty());
    }

    /// A tab in `process`, the process's directory, then one in `other`, which
    /// only tabs work in, under a reload that takes `global` for the global
    /// directory.
    fn tabs_in_two_roots<'t>(
        terminal: &'t mut DefaultTerminal,
        global: &Path,
        process: &Path,
        other: &Path,
    ) -> EventLoop<'t> {
        let (first_tab, ctx) = idle_runtime_with_context();
        let model = first_tab.app.state.session.model.clone();
        first_tab.handles.cancel();
        ctx.permissions.set_project(process);
        let [process_tab, other_tab] = [process, other].map(|root| {
            let session = AppSession::new(&model, &root.to_string_lossy());
            ctx.spawn_fresh_runtime(&session, None).unwrap()
        });
        let process_root = ctx.permissions.project_cwd();
        let mut reload = unwatched(
            &process_root,
            WatchRoots {
                global: Some(global.to_path_buf()),
                ..WatchRoots::project_only(&process_root)
            },
        );
        let other_root = canonical_cwd(other).unwrap();
        let watched = WatchRoots::project_only(&other_root);
        reload.fingerprints.0.extend(Fingerprints::read(&watched).0);
        reload.tab_roots.insert(
            other_root,
            TabRootWatch {
                _watcher: None,
                roots: watched,
            },
        );
        quiet_event_loop(terminal, vec![process_tab, other_tab], ctx, reload)
    }

    fn write_denying_policy(root: &Path) {
        let project = root.join(PROJECT_DIR);
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join(PERMISSIONS.name), DENYING_POLICY).unwrap();
    }

    /// Whether each tab, in order, denies the call the denying policy names.
    fn denying_tabs(event_loop: &EventLoop<'_>) -> Vec<bool> {
        event_loop
            .sessions
            .iter()
            .map(|runtime| {
                runtime
                    .app
                    .permissions
                    .active_policy()
                    .iter()
                    .any(|active| {
                        active.rule.effect == Effect::Deny
                            && active.rule.scope.as_deref() == Some(DENIED_SCOPE)
                    })
            })
            .collect()
    }

    fn cancel_tabs(event_loop: &mut EventLoop<'_>) {
        for runtime in event_loop.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }

    #[test_case(true, &[false, true] ; "an_edit_where_only_tabs_work")]
    #[test_case(false, &[true, false] ; "an_edit_in_the_process_directory")]
    fn a_project_permissions_edit_reaches_only_the_tabs_in_its_directory(
        in_other: bool,
        expected: &[bool],
    ) {
        let [global, process, other] = [(); 3].map(|()| TempDir::new().unwrap());
        let mut terminal = undrawn_terminal();
        let mut event_loop =
            tabs_in_two_roots(&mut terminal, global.path(), process.path(), other.path());
        let (edited, root) = if in_other {
            let other_root = canonical_cwd(other.path()).unwrap();
            (other.path(), Some(other_root))
        } else {
            (process.path(), None)
        };

        write_denying_policy(edited);
        event_loop.apply_config_change(ConfigChange {
            root,
            sources: BTreeSet::from([ConfigSource::Permissions]),
        });

        assert_eq!(denying_tabs(&event_loop), expected);
        cancel_tabs(&mut event_loop);
    }

    /// Every directory's permissions merge its own file over the global one,
    /// so a global edit reads the file of each directory a tab works in again.
    /// One edited where only tabs work, whose change was not reported yet,
    /// shows that the tabs there took the global edit.
    #[test]
    fn a_global_permissions_edit_reaches_the_tabs_in_every_directory() {
        let [global, process, other] = [(); 3].map(|()| TempDir::new().unwrap());
        let mut terminal = undrawn_terminal();
        let mut event_loop =
            tabs_in_two_roots(&mut terminal, global.path(), process.path(), other.path());
        write_denying_policy(other.path());

        fs::write(global.path().join(PERMISSIONS.name), GLOBAL_POLICY).unwrap();
        event_loop.apply_config_change(ConfigChange {
            root: None,
            sources: BTreeSet::from([ConfigSource::Permissions]),
        });

        assert_eq!(denying_tabs(&event_loop), [false, true]);
        cancel_tabs(&mut event_loop);
    }

    /// Answers every request at once, then says whether the run asked it for a warm it would
    /// send rather than for the lifetime of one it would only simulate.
    struct WarmProbe(flume::Sender<bool>);

    impl Provider for WarmProbe {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a Value,
            _event_tx: &'a flume::Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async {
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
            })
        }

        fn cache_warmer(
            &self,
            _model: &Model,
            _messages: &[Message],
            _system: &str,
            _tools: &Value,
            _opts: &RequestOptions,
            _cache_key: Option<&CacheKey>,
        ) -> Option<Box<dyn CacheWarm>> {
            let _ = self.0.send(true);
            None
        }

        fn cache_warm_ttl(
            &self,
            _model: &Model,
            _opts: &RequestOptions,
            _cache_key: Option<&CacheKey>,
        ) -> Option<Duration> {
            let _ = self.0.send(false);
            None
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Settings that keep `agent` but warm the cache as `mode` says.
    fn warming(agent: AgentConfig, mode: CacheWarmingMode) -> SettingsReloader {
        Arc::new(move |_| {
            let mut config = RawConfig::default()
                .into_config(false)
                .map_err(|error| error.to_string())?;
            config.agent = AgentConfig {
                cache_warming: mode,
                ..agent.clone()
            };
            Ok(config)
        })
    }

    /// A tab's session opens with warming off. The settings saved while it runs reach the
    /// warmer of the runtime on the host, so its next turn sends warms only once they turn it on.
    #[test_case(CacheWarmingMode::Idle, true ; "turned_on")]
    #[test_case(CacheWarmingMode::Off, false ; "left_off")]
    fn a_tabs_settings_change_reaches_its_runtime_warmer(mode: CacheWarmingMode, sends: bool) {
        let global = TempDir::new().unwrap();
        let mut terminal = undrawn_terminal();
        let (first_tab, ctx) =
            idle_runtime_configured(|ctx| ctx.config.cache_warming = CacheWarmingMode::Off);
        let session = AppSession::clone(&first_tab.app.state.session);
        first_tab.handles.cancel();
        let (asked, asks) = flume::unbounded();
        ctx.model_slot.store(Arc::new(ModelSlot {
            model: test_model(),
            provider: Arc::new(WarmProbe(asked)),
            home: None,
        }));
        let tab = ctx.spawn_fresh_runtime(&session, None).unwrap();
        let mut reload = unwatched(&ctx.permissions.project_cwd(), roots(global.path()));
        reload.reloader = warming(ctx.config.clone(), mode);
        let mut event_loop = quiet_event_loop(&mut terminal, vec![tab], ctx, reload);

        fs::write(global.path().join(SETTINGS_FILE), SETTINGS).unwrap();
        event_loop.apply_config_change(ConfigChange {
            root: None,
            sources: BTreeSet::from([ConfigSource::Settings]),
        });
        let started = event_loop.submit_text(0, PROMPT.into(), PromptAdmission::Queue);
        let warm_sent = asks.recv_timeout(DELIVERY_DEADLINE);
        cancel_tabs(&mut event_loop);

        assert!(started.is_ok(), "{started:?}");
        assert_eq!(warm_sent, Ok(sends), "{WARMER_UNREACHED}");
    }

    fn switch_slide_decks(on: bool) {
        let skill = slide_decks_skill();
        if on {
            install_builtin_skill(skill);
        } else {
            remove_builtin_skill(&skill.name);
        }
    }

    /// Settings that keep `agent` but switch the `slide-decks` skill, installing or removing it
    /// as the binary's reloader does.
    fn switching_slide_decks(agent: AgentConfig, on: bool) -> SettingsReloader {
        Arc::new(move |_| {
            let mut config = RawConfig::default()
                .into_config(false)
                .map_err(|error| error.to_string())?;
            config.agent = agent.clone();
            config.agent.builtin_skills.slide_decks = on;
            switch_slide_decks(on);
            Ok(config)
        })
    }

    /// The skill catalog a tab already read lists a builtin skill once its switch turns it on,
    /// and drops it once the switch turns it off.
    #[test_case(true, false ; "turned_off")]
    #[test_case(false, true ; "turned_on")]
    fn a_builtin_skill_switch_reaches_a_catalog_already_read(before: bool, after: bool) {
        register_native_tools();
        let name = slide_decks_skill().name;
        let listed = || {
            skill::inventory(ToolRegistry::global())
                .iter()
                .any(|entry| entry.name == name)
        };
        switch_slide_decks(before);
        let global = TempDir::new().unwrap();
        let mut terminal = undrawn_terminal();
        let (tab, ctx) =
            idle_runtime_configured(|ctx| ctx.config.builtin_skills.slide_decks = before);
        assert_eq!(listed(), before);
        let mut reload = unwatched(&ctx.permissions.project_cwd(), roots(global.path()));
        reload.reloader = switching_slide_decks(ctx.config.clone(), after);
        let mut event_loop = quiet_event_loop(&mut terminal, vec![tab], ctx, reload);

        fs::write(global.path().join(SETTINGS_FILE), SETTINGS).unwrap();
        event_loop.apply_config_change(ConfigChange {
            root: None,
            sources: BTreeSet::from([ConfigSource::Settings]),
        });
        cancel_tabs(&mut event_loop);

        assert_eq!(listed(), after);
    }

    #[test]
    fn nothing_to_say_renders_nothing() {
        assert!(Report::default().render().is_none());
    }

    #[test]
    fn problems_lead_then_what_reloaded_then_notes() {
        let report = Report {
            problems: vec![PROBLEM.to_owned()],
            reloaded: vec![FIRST, SECOND],
            notes: vec![NOTE.to_owned()],
        };

        assert_eq!(
            report.render().unwrap(),
            format!(
                "{PROBLEM}{SEPARATOR}{RELOADED} {FIRST}{LIST_SEPARATOR}{SECOND}{SEPARATOR}{NOTE}"
            )
        );
    }

    #[test_case(Change::Edited, true ; "an_edit_is_announced")]
    #[test_case(Change::Own, false ; "caudras_own_write_is_quiet")]
    fn a_merged_part_keeps_its_problems(change: Change, announced: bool) {
        let mut report = Report::default();
        report.merge(
            Report {
                problems: vec![PROBLEM.to_owned()],
                reloaded: vec![FIRST],
                notes: vec![NOTE.to_owned()],
            },
            change,
        );

        assert_eq!(report.problems, [PROBLEM]);
        assert_eq!(!report.reloaded.is_empty(), announced);
        assert_eq!(!report.notes.is_empty(), announced);
    }

    #[test]
    fn a_save_that_changed_nothing_is_not_a_change() {
        let dir = TempDir::new().unwrap();
        fs::write(settings_file(&dir), SETTINGS).unwrap();
        let roots = roots(dir.path());
        let mut prints = Fingerprints::read(&roots);
        fs::write(settings_file(&dir), SETTINGS).unwrap();

        assert!(
            prints
                .triage(&BTreeSet::from([ConfigSource::Settings]), &roots)
                .is_empty()
        );
    }

    #[test_case(false, Change::Edited ; "an_edit_by_someone_else")]
    #[test_case(true, Change::Own ; "a_write_caudra_made")]
    fn a_changed_file_is_triaged_by_who_wrote_it(own: bool, expected: Change) {
        let dir = TempDir::new().unwrap();
        fs::write(settings_file(&dir), SETTINGS).unwrap();
        let roots = roots(dir.path());
        let mut prints = Fingerprints::read(&roots);
        fs::write(settings_file(&dir), AGENT_EDITED).unwrap();
        if own {
            own_writes::record(&settings_file(&dir), AGENT_EDITED.as_bytes());
        }
        let sources = BTreeSet::from([ConfigSource::Settings]);

        assert_eq!(
            prints.triage(&sources, &roots),
            BTreeMap::from([(ConfigSource::Settings, expected)])
        );
        assert!(prints.triage(&sources, &roots).is_empty());
    }

    #[test]
    fn a_directory_source_always_counts_as_edited() {
        let dir = TempDir::new().unwrap();
        let roots = roots(dir.path());
        let mut prints = Fingerprints::read(&roots);

        assert_eq!(
            prints.triage(&BTreeSet::from([ConfigSource::Skills]), &roots),
            BTreeMap::from([(ConfigSource::Skills, Change::Edited)])
        );
    }

    #[test_case(COMMENTED, &[] ; "a_comment")]
    #[test_case(AGENT_EDITED, &[("agent", true)] ; "the_agent_table")]
    #[test_case(UI_AND_FLAG_EDITED, &[("always_yolo", false), ("ui", true)] ; "a_table_and_a_key")]
    #[test_case(SHOW_DECISIONS_EDITED, &[("ui.show_decisions", false)] ; "a_key_that_applies_at_once")]
    #[test_case(UI_AND_SHOW_DECISIONS_EDITED, &[("ui", true), ("ui.show_decisions", false)] ; "that_key_beside_the_rest_of_its_table")]
    #[test_case(DECISIONS_ADDED, &[("decisions", true)] ; "the_decisions_table")]
    fn only_keys_whose_values_changed_count(edited: &str, expected: &[(&str, bool)]) {
        let dir = TempDir::new().unwrap();
        fs::write(settings_file(&dir), SETTINGS).unwrap();
        let roots = roots(dir.path());
        let before = SettingsTables::read(&roots);
        fs::write(settings_file(&dir), edited).unwrap();

        let changed = before.changed_keys(&SettingsTables::read(&roots));

        let expected: BTreeMap<String, bool> = expected
            .iter()
            .map(|(key, table)| ((*key).to_owned(), *table))
            .collect();
        assert_eq!(changed, expected);
    }

    #[test_case(PSTACK_OFF, PSTACK_ON, &[(PSTACK_KEY, false)] ; "the_pstack_switch_alone")]
    #[test_case(PSTACK_OFF, MATTPOCOCK_ON, &[(MATTPOCOCK_KEY, false)] ; "the_mattpocock_switch_alone")]
    #[test_case(PSTACK_OFF, EMIL_ON, &[(EMIL_KEY, false)] ; "the_emil_switch_alone")]
    #[test_case(PSTACK_OFF, KNOWLEDGE_WORK_ON, &[(KNOWLEDGE_WORK_KEY, false)] ; "the_knowledge_work_switch_alone")]
    #[test_case(PSTACK_OFF, PSTACK_ON_DOCS_OFF, &[(PLUGINS_TABLE, true), (PSTACK_KEY, false)] ; "the_switch_beside_another_skill_flag")]
    #[test_case(PSTACK_ON, PSTACK_ON_DOCS_OFF, &[(PLUGINS_TABLE, true)] ; "another_skill_flag_alone")]
    fn a_nested_key_that_applies_at_once_is_named_by_its_path(
        before: &str,
        after: &str,
        expected: &[(&str, bool)],
    ) {
        let dir = TempDir::new().unwrap();
        fs::write(settings_file(&dir), before).unwrap();
        let roots = roots(dir.path());
        let tables = SettingsTables::read(&roots);
        fs::write(settings_file(&dir), after).unwrap();

        let changed = tables.changed_keys(&SettingsTables::read(&roots));

        let expected: BTreeMap<String, bool> = expected
            .iter()
            .map(|(key, table)| ((*key).to_owned(), *table))
            .collect();
        assert_eq!(changed, expected);
        assert_eq!(
            settings_note(&changed)
                .is_some_and(|note| note.contains(&format!("{PSTACK_KEY} {NOW_SUFFIX}"))),
            expected.contains_key(PSTACK_KEY)
        );
    }

    #[test]
    fn the_note_says_when_each_changed_key_applies() {
        let changed = BTreeMap::from([
            ("agent".to_owned(), true),
            ("always_yolo".to_owned(), false),
            ("autopilot".to_owned(), true),
            ("experimental".to_owned(), true),
            ("ui".to_owned(), true),
        ]);

        assert_eq!(
            settings_note(&changed).unwrap(),
            format!(
                "[agent]{LIST_SEPARATOR}[autopilot] {LIVE_SUFFIX}{LIST_SEPARATOR}always_yolo{LIST_SEPARATOR}[ui] {RELOAD_SUFFIX}{LIST_SEPARATOR}[experimental] {RESTART_SUFFIX}"
            )
        );
    }

    #[test]
    fn decision_settings_apply_at_once_and_the_rest_of_ui_waits() {
        let changed = BTreeMap::from([
            ("agent".to_owned(), true),
            ("decisions".to_owned(), true),
            ("ui".to_owned(), true),
            ("ui.show_decisions".to_owned(), false),
        ]);

        assert_eq!(
            settings_note(&changed).unwrap(),
            format!(
                "[decisions]{LIST_SEPARATOR}ui.show_decisions {NOW_SUFFIX}{LIST_SEPARATOR}[agent] {LIVE_SUFFIX}{LIST_SEPARATOR}[ui] {RELOAD_SUFFIX}"
            )
        );
    }

    #[test]
    fn web_settings_apply_at_once() {
        let changed = BTreeMap::from([("ui".to_owned(), true), ("web".to_owned(), true)]);

        assert_eq!(
            settings_note(&changed).unwrap(),
            format!("[web] {NOW_SUFFIX}{LIST_SEPARATOR}[ui] {RELOAD_SUFFIX}")
        );
    }

    #[test]
    fn websearch_settings_apply_at_once() {
        let changed = BTreeMap::from([
            ("agent".to_owned(), true),
            (WEBSEARCH_TABLE.to_owned(), true),
        ]);

        assert_eq!(
            settings_note(&changed).unwrap(),
            format!("[{WEBSEARCH_TABLE}] {NOW_SUFFIX}{LIST_SEPARATOR}[agent] {LIVE_SUFFIX}")
        );
    }

    const SEARXNG_URL_VARIABLE: &str = "SEARXNG_URL";
    const SEARXNG_URL: &str = "http://100.64.0.2:8788";
    const USES_SEARXNG: &str = "websearch uses searxng";

    fn searxng_only(url: Option<&str>) -> WebsearchConfig {
        WebsearchConfig {
            backends: Some(vec![WebsearchBackendName::Searxng]),
            searxng: SearxngSettings {
                url: url.map(SecretValue::new),
                ..SearxngSettings::default()
            },
            ..WebsearchConfig::default()
        }
    }

    fn local_websearch(root: &TempDir) -> (WorkcellHost, Arc<Mutex<Option<String>>>) {
        let host = WorkcellHost::new(root.path()).expect("workcell host");
        (host, Arc::new(Mutex::new(None)))
    }

    /// `SEARXNG_URL` as the global `.env` holds it, shared with the test that edits it.
    fn reading(host: &WorkcellHost, url: &Arc<Mutex<Option<String>>>) -> WebsearchControl {
        let url = Arc::clone(url);
        host.websearch().with_environment(move |name| {
            (name == SEARXNG_URL_VARIABLE)
                .then(|| url.lock().expect("url").clone())
                .flatten()
        })
    }

    fn settings_with(websearch: WebsearchConfig) -> SettingsReloader {
        Arc::new(move |_| {
            let mut config = RawConfig::default()
                .into_config(false)
                .map_err(|error| error.to_string())?;
            config.websearch = websearch.clone();
            Ok(config)
        })
    }

    #[test]
    fn a_saved_websearch_table_applies_at_once_and_a_repeat_says_nothing() {
        let root = TempDir::new().unwrap();
        let (host, url) = local_websearch(&root);
        let control = reading(&host, &url);
        let config = searxng_only(Some(SEARXNG_URL));

        let mut saved = Report::default();
        apply_websearch(&control, &config, &mut saved);
        let mut repeated = Report::default();
        apply_websearch(&control, &config, &mut repeated);

        assert_eq!(saved.notes, [USES_SEARXNG]);
        assert!(saved.problems.is_empty());
        assert!(repeated.notes.is_empty());
        assert!(repeated.problems.is_empty());
    }

    #[test]
    fn an_edited_global_env_variable_applies_without_a_save() {
        let root = TempDir::new().unwrap();
        let (host, url) = local_websearch(&root);
        let control = reading(&host, &url);
        let reloader = settings_with(searxng_only(None));

        let mut startup = Report::default();
        websearch_env_changed(Some(&control), &reloader, Some(root.path()), &mut startup);
        *url.lock().unwrap() = Some(SEARXNG_URL.to_owned());
        let mut edited = Report::default();
        websearch_env_changed(Some(&control), &reloader, Some(root.path()), &mut edited);

        assert!(!startup.problems.is_empty());
        assert!(startup.notes.iter().all(|note| note != USES_SEARXNG));
        assert_eq!(edited.notes, [USES_SEARXNG]);
        assert!(edited.problems.is_empty());
        assert!(
            startup
                .problems
                .iter()
                .chain(&edited.notes)
                .all(|line| !line.contains(SEARXNG_URL))
        );
    }

    #[test]
    fn nothing_changed_needs_no_note() {
        assert!(settings_note(&BTreeMap::new()).is_none());
    }

    fn saved_profiles(saved: &[(&str, &str)]) -> PromptProfileCatalog {
        let dir = TempDir::new().unwrap();
        let profiles = dir.path().join(PROFILE_DIR);
        fs::create_dir(&profiles).unwrap();
        for (name, text) in saved {
            fs::write(profiles.join(format!("{name}.{PROFILE_EXTENSION}")), text).unwrap();
        }
        PromptProfileCatalog::discover_with(Some(dir.path()), false)
    }

    #[test_case(&[LOADING_PROFILE], &[] ; "every_profile_loads")]
    #[test_case(&[UNCLOSED_PROFILE, LOADING_PROFILE, EMPTY_PROFILE], &[EMPTY_FILE, UNCLOSED_FILE] ; "each_broken_file_is_named")]
    fn the_problem_names_each_profile_that_failed_to_load(saved: &[(&str, &str)], named: &[&str]) {
        let problem = profile_problem(&saved_profiles(saved));

        assert_eq!(problem.is_some(), !named.is_empty());
        let files: Vec<&str> = problem
            .iter()
            .flat_map(|problem| problem.split(LIST_SEPARATOR))
            .filter_map(|part| part.split_once(": ").map(|(file, _)| file))
            .collect();
        assert_eq!(files, named);
    }
}
