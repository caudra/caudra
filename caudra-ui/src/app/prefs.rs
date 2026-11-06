//! The global preferences the screen reads and writes: the model per mode, the
//! recent and favorite models, the level chosen per model, the view, the
//! theme, the workbench layout per project, the image model, the decision
//! endpoint, and where the changelog starts. Each state dir gets one copy in
//! memory, loaded the first time anything asks for it, which is at startup.
//! Reads come from that copy, and writes reach disk on one writer thread in
//! the order they were made, so a stalled state database never holds up the
//! screen and a later choice never loses to an earlier one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use caudra_agent::decisions::DecisionsError;
use caudra_providers::model_registry;
use caudra_storage::decisions::persist_active_decision_endpoint;
use caudra_storage::images::{persist_selected_image_model, read_selected_image_model};
use caudra_storage::model::{self, ModelChoices};
use caudra_storage::sessions::StoredMode;
use caudra_storage::theme::persist_theme_name;
use caudra_storage::thinking::{self, RememberedLevels, StoredThinking};
use caudra_storage::view::{self, ViewMode};
use caudra_storage::{StateDir, StorageError, changelog, workbench};
use caudra_workbench::Layout as WorkbenchLayout;
use flume::{Receiver, Sender};
use tracing::warn;

use crate::{theme, update};

const WRITER_THREAD: &str = "prefs-writer";
const FAVORITE_SAVE_ERR: &str = "Could not save favorite models";
const IMAGE_MODEL_SAVE_ERR: &str = "Could not save the image model: ";

type Write = Box<dyn FnOnce() + Send>;

enum Job {
    Write(Write),
    Flush(Sender<()>),
}

impl Job {
    fn run(self) {
        match self {
            Self::Write(write) => write(),
            Self::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

struct Cached {
    models: ModelChoices,
    recents: Vec<String>,
    favorites: Vec<String>,
    levels: RememberedLevels,
    view: ViewMode,
    image_model: Option<String>,
    changelog_since: Option<String>,
    /// Only the layouts stored since startup; every other one is still on disk.
    workbench_layouts: HashMap<PathBuf, WorkbenchLayout>,
}

impl Cached {
    fn load(dir: &StateDir) -> Self {
        Self {
            models: ModelChoices::load(dir),
            recents: model::read_recents(dir),
            favorites: model::read_favorites(dir),
            levels: RememberedLevels::load(dir),
            view: view::read(dir).unwrap_or_default(),
            image_model: read_selected_image_model(dir),
            changelog_since: changelog_since(dir),
            workbench_layouts: HashMap::new(),
        }
    }
}

pub(crate) struct Prefs {
    dir: StateDir,
    cached: Mutex<Cached>,
    failures: (Sender<String>, Receiver<String>),
}

impl Prefs {
    /// The copy every app over `dir` in this process shares, so a pick in one
    /// tab is what the next tab reads.
    pub(crate) fn shared(dir: &StateDir) -> Arc<Self> {
        static SHARED: OnceLock<Mutex<HashMap<PathBuf, Arc<Prefs>>>> = OnceLock::new();
        let mut shared = lock(SHARED.get_or_init(Mutex::default));
        Arc::clone(
            shared
                .entry(dir.persistent_path().to_path_buf())
                .or_insert_with(|| {
                    Arc::new(Self {
                        dir: dir.clone(),
                        cached: Mutex::new(Cached::load(dir)),
                        failures: flume::unbounded(),
                    })
                }),
        )
    }

    fn cached(&self) -> MutexGuard<'_, Cached> {
        lock(&self.cached)
    }

    /// Hands `write` to the writer behind every write made before it.
    fn submit(&self, write: impl FnOnce(&StateDir) -> Result<(), String> + Send + 'static) {
        let dir = self.dir.clone();
        let failures = self.failures.0.clone();
        send(Job::Write(Box::new(move || {
            if let Err(message) = write(&dir) {
                let _ = failures.send(message);
            }
        })));
    }

    pub(crate) fn remembered_model(&self, mode: StoredMode) -> Option<String> {
        self.cached().models.resolve(mode)
    }

    pub(crate) fn select_model(&self, mode: StoredMode, spec: &str) {
        self.cached().models.choose(mode, spec);
        let spec = spec.to_owned();
        self.submit(move |dir| {
            model::persist_model(dir, mode, &spec);
            Ok(())
        });
    }

    pub(crate) fn select_model_for_every_mode(&self, spec: &str) {
        self.cached().models.choose_for_every_mode(spec);
        let spec = spec.to_owned();
        self.submit(move |dir| {
            model::persist_model_for_every_mode(dir, &spec);
            Ok(())
        });
    }

    pub(crate) fn recents(&self) -> Vec<String> {
        self.cached().recents.clone()
    }

    /// Answers the list with `spec` first, as the picker shows it now.
    pub(crate) fn push_recent(&self, spec: &str) -> Vec<String> {
        let recents = {
            let mut cached = self.cached();
            model::add_recent(&mut cached.recents, spec);
            cached.recents.clone()
        };
        let spec = spec.to_owned();
        self.submit(move |dir| {
            model::push_recent(dir, &spec);
            Ok(())
        });
        recents
    }

    pub(crate) fn favorites(&self) -> Vec<String> {
        self.cached().favorites.clone()
    }

    /// Marks `spec` as a favorite, or unmarks it, and answers the list. The
    /// agent reads it from the registry on its next turn, so that moves now;
    /// a write that fails comes back through [`Self::take_failure`].
    pub(crate) fn toggle_favorite(&self, spec: &str) -> Vec<String> {
        let (favorite, favorites) = {
            let mut cached = self.cached();
            let favorite = !cached.favorites.iter().any(|marked| marked == spec);
            model::mark_favorite_in(&mut cached.favorites, spec, favorite);
            (favorite, cached.favorites.clone())
        };
        model_registry::adopt_favorites(favorites.clone());
        let spec = spec.to_owned();
        self.submit(move |dir| {
            model::set_favorite(dir, &spec, favorite)
                .map(drop)
                .map_err(|error| format!("{FAVORITE_SAVE_ERR}: {error}"))
        });
        favorites
    }

    pub(crate) fn thinking(&self, model_spec: &str) -> Option<StoredThinking> {
        self.cached().levels.get(model_spec)
    }

    pub(crate) fn remember_thinking(&self, model_spec: &str, level: StoredThinking) {
        self.cached().levels.insert(model_spec, level.clone());
        let model_spec = model_spec.to_owned();
        self.submit(move |dir| {
            thinking::persist(dir, &model_spec, &level);
            Ok(())
        });
    }

    pub(crate) fn view(&self) -> ViewMode {
        self.cached().view
    }

    pub(crate) fn select_view(&self, mode: ViewMode) {
        self.cached().view = mode;
        self.submit(move |dir| {
            view::persist(dir, mode);
            Ok(())
        });
    }

    /// The theme is already on screen, so this only names it for later reads
    /// and the next start.
    pub(crate) fn select_theme(&self, name: &str) {
        theme::set_current_name(name);
        let name = name.to_owned();
        self.submit(move |dir| {
            persist_theme_name(dir, &name);
            Ok(())
        });
    }

    /// Reads from disk only for a project no layout was stored for since
    /// startup.
    pub(crate) fn workbench_layout(&self, cwd: &Path) -> WorkbenchLayout {
        let stored = self.cached().workbench_layouts.get(cwd).cloned();
        stored.unwrap_or_else(|| workbench::read(&self.dir, cwd).unwrap_or_default())
    }

    pub(crate) fn store_workbench_layout(&self, cwd: PathBuf, layout: WorkbenchLayout) {
        self.cached()
            .workbench_layouts
            .insert(cwd.clone(), layout.clone());
        self.submit(move |dir| {
            workbench::persist(dir, &cwd, &layout);
            Ok(())
        });
    }

    pub(crate) fn image_model(&self) -> Option<String> {
        self.cached().image_model.clone()
    }

    /// `None` hands the choice back to `[images] model`.
    pub(crate) fn select_image_model(&self, spec: Option<String>) {
        self.cached().image_model.clone_from(&spec);
        self.submit(move |dir| {
            persist_selected_image_model(dir, spec.as_deref()).map_err(|error| {
                warn!(%error, "image model switch failed");
                format!("{IMAGE_MODEL_SAVE_ERR}{error}")
            })
        });
    }

    /// The engine already runs on `name`, so this only remembers it for the
    /// sessions that start next. `None` turns decisions off.
    pub(crate) fn select_decision_endpoint(&self, name: Option<&str>) {
        let name = name.map(str::to_owned);
        self.submit(move |dir| {
            persist_active_decision_endpoint(dir, name.as_deref())
                .map_err(|error| DecisionsError::ActiveRow(error).to_string())
        });
    }

    /// The release the notes since the last run start after, while this is
    /// the release the mark was last advanced to.
    pub(crate) fn changelog_since(&self) -> Option<String> {
        self.cached().changelog_since.clone()
    }

    /// Records the release this start runs, as [`changelog::on_start`] does,
    /// and keeps where its notes start.
    pub(crate) fn start_changelog(
        &self,
        open_now: bool,
    ) -> Result<Option<Option<String>>, StorageError> {
        let claimed = changelog::on_start(&self.dir, update::CURRENT, open_now)?;
        self.cached().changelog_since = changelog_since(&self.dir);
        Ok(claimed)
    }

    pub(crate) fn acknowledge_changelog(&self) {
        self.submit(|dir| {
            changelog::acknowledge(dir);
            Ok(())
        });
    }

    /// What the user has to hear about a write that did not stick.
    pub(crate) fn take_failure(&self) -> Option<String> {
        self.failures.1.try_recv().ok()
    }
}

fn changelog_since(dir: &StateDir) -> Option<String> {
    changelog::read(dir)
        .filter(|mark| mark.seen == update::CURRENT)
        .and_then(|mark| mark.since)
}

/// Answers once every write made before it reached disk.
pub(crate) fn flushed() -> Receiver<()> {
    let (ack, flushed) = flume::bounded(1);
    send(Job::Flush(ack));
    flushed
}

/// Runs `job` on the writer, or here when the writer could not start or died.
fn send(job: Job) {
    static WRITER: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (jobs, queue) = flume::unbounded::<Job>();
        thread::Builder::new()
            .name(WRITER_THREAD.into())
            .spawn(move || queue.iter().for_each(Job::run))
            .inspect_err(|error| warn!(%error, "preferences are written on the UI thread"))
            .ok()
            .map(|_| jobs)
    });
    match writer {
        Some(jobs) => {
            if let Err(rejected) = jobs.send(job) {
                rejected.into_inner().run();
            }
        }
        None => job.run(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use caudra_config::decisions::{DecisionEndpointDef, DecisionProtocol};
    use caudra_config::providers::ProvidersConfig;
    use caudra_lua::BuiltinAction;
    use caudra_storage::decisions::read_active_decision_endpoint;
    use caudra_storage::state;
    use caudra_storage::theme::read_theme_name;
    use crossterm::event::KeyCode;
    use test_case::test_case;

    use super::*;
    use crate::app::App;
    use crate::app::tests::{DECISIONS_TEST_BASE_URL, private_tempdir, tempdir_app};
    use crate::components::changelog_modal::fixture as changelog_fixture;
    use crate::components::key;

    const MODEL: &str = "anthropic/claude-opus-5";
    const FIRST_MODEL: &str = "anthropic/claude-sonnet-5";
    const BLOCKED_ROOT: &str = "not-a-directory";
    const EARLIER_WON: &str = "a later choice must never lose to an earlier one";
    const SET_STALLED: &str = "a preference must not wait on the state database";
    const NOT_STORED: &str = "the preference never reached disk";
    const SET_DEADLINE: Duration = Duration::from_secs(5);
    const IMAGE_MODEL: &str = "bfl/flux-2-pro";
    const ENDPOINT: &str = "tunnel";
    const DECISION_MODEL: &str = "test-decision-model";
    const WORKBENCH_FILE: &str = "opened.md";

    fn unprepared(_: &mut App) {}

    fn toggle_view(app: &mut App) {
        app.run_builtin(BuiltinAction::ViewToggle);
    }

    fn view_stored(app: &App) -> bool {
        view::read(&app.storage) == Some(app.view)
    }

    fn open_workbench(app: &mut App) {
        app.toggle_workbench();
    }

    fn open_workbench_tab(app: &mut App) {
        let file = PathBuf::from(&app.state.session.cwd).join(WORKBENCH_FILE);
        fs::write(&file, []).unwrap();
        app.workbench.open_host_file(&file, None, false);
        let _ = app.tick_workbench();
    }

    fn workbench_layout_stored(app: &App) -> bool {
        let cwd = PathBuf::from(&app.state.session.cwd);
        workbench::read::<WorkbenchLayout>(&app.storage, &cwd)
            .is_some_and(|layout| layout == app.workbench.layout())
    }

    fn pick_theme(app: &mut App) {
        app.theme_picker.open();
        app.theme_picker.handle_key(key(KeyCode::Enter));
    }

    fn theme_stored(app: &App) -> bool {
        read_theme_name(&app.storage).is_some()
    }

    fn pick_image_model(app: &mut App) {
        app.select_image_model(Some(IMAGE_MODEL.parse().unwrap()));
    }

    fn image_model_stored(app: &App) -> bool {
        read_selected_image_model(&app.storage).as_deref() == Some(IMAGE_MODEL)
    }

    fn decision_providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        providers.decisions.insert(
            ENDPOINT.into(),
            DecisionEndpointDef {
                protocol: DecisionProtocol::OpenAI,
                base_url: DECISIONS_TEST_BASE_URL.into(),
                model: Some(DECISION_MODEL.into()),
                api_key_env: None,
                allow_http: None,
            },
        );
        providers
    }

    fn switch_decisions(app: &mut App) {
        app.switch_decision_endpoint(Some(ENDPOINT), decision_providers)
            .unwrap();
    }

    fn decision_endpoint_stored(app: &App) -> bool {
        read_active_decision_endpoint(&app.storage).as_deref() == Some(ENDPOINT)
    }

    /// Leaves the notes of this release owed, as an update does.
    fn owe_changelog(app: &mut App) {
        changelog::on_start(&app.storage, changelog_fixture::MIDDLE, false).unwrap();
        changelog::on_start(&app.storage, update::CURRENT, false).unwrap();
    }

    fn open_changelog(app: &mut App) {
        app.execute_changelog("");
    }

    fn changelog_settled(app: &App) -> bool {
        changelog::read(&app.storage).is_some_and(|mark| !mark.pending)
    }

    /// The model pick's probe for every other preference: the holder outlasts
    /// every busy timeout the setter would wait out on the screen's thread,
    /// and lets go only once it returned or the deadline passed.
    #[test_case(unprepared, toggle_view, view_stored ; "view")]
    #[test_case(open_workbench, open_workbench_tab, workbench_layout_stored ; "workbench_layout")]
    #[test_case(unprepared, pick_theme, theme_stored ; "theme")]
    #[test_case(unprepared, pick_image_model, image_model_stored ; "image_model")]
    #[test_case(unprepared, switch_decisions, decision_endpoint_stored ; "decision_endpoint")]
    #[test_case(owe_changelog, open_changelog, changelog_settled ; "changelog")]
    fn a_preference_never_waits_on_the_state_database(
        prepare: fn(&mut App),
        set: fn(&mut App),
        stored: fn(&App) -> bool,
    ) {
        let (_tmp, dir, _writer, mut app) = tempdir_app();
        prepare(&mut app);
        let holder = state::hold_alone(&dir).unwrap();
        let (set_done, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(SET_DEADLINE).is_err();
            drop(holder);
            stalled
        });

        set(&mut app);
        let _ = set_done.send(());

        assert!(!watchdog.join().unwrap(), "{SET_STALLED}");
        flushed().recv().unwrap();
        assert!(stored(&app), "{NOT_STORED}");
    }

    /// The writes queue behind a holder, so they reach disk only after the
    /// holder lets go, all at once and still in the order they were made.
    #[test]
    fn a_later_choice_never_loses_to_an_earlier_one() {
        let tmp = private_tempdir();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let prefs = Prefs::shared(&dir);
        let holder = state::hold_alone(&dir).unwrap();

        prefs.remember_thinking(MODEL, StoredThinking::Adaptive);
        prefs.remember_thinking(MODEL, StoredThinking::Off);
        prefs.select_model(StoredMode::Build, FIRST_MODEL);
        prefs.select_model(StoredMode::Build, MODEL);
        prefs.toggle_favorite(MODEL);
        prefs.toggle_favorite(MODEL);
        drop(holder);
        flushed().recv().unwrap();

        assert_eq!(
            thinking::read(&dir, MODEL),
            Some(StoredThinking::Off),
            "{EARLIER_WON}"
        );
        assert_eq!(
            model::read_model(&dir, StoredMode::Build).as_deref(),
            Some(MODEL),
            "{EARLIER_WON}"
        );
        assert!(model::read_favorites(&dir).is_empty(), "{EARLIER_WON}");
    }

    #[test]
    fn a_favorite_that_did_not_stick_is_told() {
        let tmp = private_tempdir();
        let blocked = tmp.path().join(BLOCKED_ROOT);
        fs::write(&blocked, []).unwrap();
        let prefs = Prefs::shared(&StateDir::from_path(blocked));

        prefs.toggle_favorite(MODEL);
        flushed().recv().unwrap();

        assert!(
            prefs
                .take_failure()
                .is_some_and(|failure| failure.starts_with(FAVORITE_SAVE_ERR))
        );
    }
}
