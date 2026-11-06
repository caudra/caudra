//! The global preferences a model pick reads and writes: the model per mode,
//! the recent and favorite models, and the level chosen per model. Each state
//! dir gets one copy in memory, loaded the first time anything asks for it,
//! which is at startup. Reads come from that copy, and writes reach disk on one
//! writer thread in the order they were made, so a stalled state database never
//! holds up the screen and a later choice never loses to an earlier one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use caudra_providers::model_registry;
use caudra_storage::StateDir;
use caudra_storage::model::{self, ModelChoices};
use caudra_storage::sessions::StoredMode;
use caudra_storage::thinking::{self, RememberedLevels, StoredThinking};
use flume::{Receiver, Sender};
use tracing::warn;

const WRITER_THREAD: &str = "prefs-writer";
const FAVORITE_SAVE_ERR: &str = "Could not save favorite models";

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
}

impl Cached {
    fn load(dir: &StateDir) -> Self {
        Self {
            models: ModelChoices::load(dir),
            recents: model::read_recents(dir),
            favorites: model::read_favorites(dir),
            levels: RememberedLevels::load(dir),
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

    /// What the user has to hear about a write that did not stick.
    pub(crate) fn take_failure(&self) -> Option<String> {
        self.failures.1.try_recv().ok()
    }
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

    use caudra_storage::state;

    use super::*;
    use crate::app::tests::private_tempdir;

    const MODEL: &str = "anthropic/claude-opus-5";
    const FIRST_MODEL: &str = "anthropic/claude-sonnet-5";
    const BLOCKED_ROOT: &str = "not-a-directory";
    const EARLIER_WON: &str = "a later choice must never lose to an earlier one";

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
