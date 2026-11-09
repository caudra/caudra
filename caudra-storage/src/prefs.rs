//! The selection every front end of a state dir shares: the model per mode, the recent models
//! and the level chosen per model. Each state dir gets one copy in memory per process, loaded
//! the first time anything asks for it. Reads come from that copy, and writes reach disk on one
//! writer thread in the order they were made, so a stalled state database never holds up a
//! pick and a later choice never loses to an earlier one.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use flume::{Receiver, Sender};
use tracing::warn;

use crate::StateDir;
use crate::model::{self, ModelChoices};
use crate::sessions::StoredMode;
use crate::thinking::{self, RememberedLevels, StoredThinking};

const WRITER_THREAD: &str = "prefs-writer";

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

struct Selection {
    models: ModelChoices,
    recents: Vec<String>,
    levels: RememberedLevels,
}

pub struct SelectionPrefs {
    dir: StateDir,
    cached: Mutex<Selection>,
}

impl SelectionPrefs {
    /// The copy every front end over `dir` in this process shares, so a pick in one is what
    /// the next reads.
    pub fn shared(dir: &StateDir) -> Arc<Self> {
        static SHARED: OnceLock<Mutex<HashMap<PathBuf, Arc<SelectionPrefs>>>> = OnceLock::new();
        let mut shared = lock(SHARED.get_or_init(Mutex::default));
        Arc::clone(
            shared
                .entry(dir.persistent_path().to_path_buf())
                .or_insert_with(|| {
                    Arc::new(Self {
                        dir: dir.clone(),
                        cached: Mutex::new(Selection {
                            models: ModelChoices::load(dir),
                            recents: model::read_recents(dir),
                            levels: RememberedLevels::load(dir),
                        }),
                    })
                }),
        )
    }

    fn cached(&self) -> MutexGuard<'_, Selection> {
        lock(&self.cached)
    }

    fn submit(&self, write: impl FnOnce(&StateDir) + Send + 'static) {
        let dir = self.dir.clone();
        submit(move || write(&dir));
    }

    pub fn remembered_model(&self, mode: StoredMode) -> Option<String> {
        self.cached().models.resolve(mode)
    }

    pub fn select_model(&self, mode: StoredMode, spec: &str) {
        self.cached().models.choose(mode, spec);
        let spec = spec.to_owned();
        self.submit(move |dir| model::persist_model(dir, mode, &spec));
    }

    pub fn select_model_for_every_mode(&self, spec: &str) {
        self.cached().models.choose_for_every_mode(spec);
        let spec = spec.to_owned();
        self.submit(move |dir| model::persist_model_for_every_mode(dir, &spec));
    }

    pub fn recents(&self) -> Vec<String> {
        self.cached().recents.clone()
    }

    /// Answers the list with `spec` first, as a picker shows it now.
    pub fn push_recent(&self, spec: &str) -> Vec<String> {
        let recents = {
            let mut cached = self.cached();
            model::add_recent(&mut cached.recents, spec);
            cached.recents.clone()
        };
        let spec = spec.to_owned();
        self.submit(move |dir| {
            model::push_recent(dir, &spec);
        });
        recents
    }

    pub fn thinking(&self, model_spec: &str) -> Option<StoredThinking> {
        self.cached().levels.get(model_spec)
    }

    pub fn remember_thinking(&self, model_spec: &str, level: StoredThinking) {
        self.cached().levels.insert(model_spec, level.clone());
        let model_spec = model_spec.to_owned();
        self.submit(move |dir| thinking::persist(dir, &model_spec, &level));
    }
}

/// Hands `write` to the writer behind every write made before it, or runs it here when the
/// writer could not start or died.
pub fn submit(write: impl FnOnce() + Send + 'static) {
    send(Job::Write(Box::new(write)));
}

/// Answers once every write made before it reached disk.
pub fn flushed() -> Receiver<()> {
    let (ack, flushed) = flume::bounded(1);
    send(Job::Flush(ack));
    flushed
}

fn send(job: Job) {
    static WRITER: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (jobs, queue) = flume::unbounded::<Job>();
        thread::Builder::new()
            .name(WRITER_THREAD.into())
            .spawn(move || queue.iter().for_each(Job::run))
            .inspect_err(|error| warn!(%error, "preferences are written on the caller's thread"))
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
