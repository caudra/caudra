//! Viewed marks the hub keeps for a service that keeps none itself: one
//! owner-only file per connection, each mark holding the revision the file
//! had when it was marked, so a later change shows the mark as dismissed.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::integrations::{ViewedRecord, delete_viewed, load_viewed, save_viewed};
use caudra_storage::{StateDir, StorageError};

use crate::IntegrationError;
use crate::change_requests::{ChangeRequests, ViewedFiles};
use crate::connection::Connection;
use crate::model::{ChangeRequestRef, MAX_VIEWED_PATHS, ViewedFile, ViewedState};

/// The change requests one connection keeps marks for, the most recently
/// marked ones.
pub(crate) const MAX_KEPT_CHANGE_REQUESTS: usize = 200;
pub(crate) const TOO_MANY_MARKS: &str =
    "At most 1000 files of one change request can be marked viewed";
const UNREADABLE: &str = "The viewed files could not be read";
const UNSAVED: &str = "The viewed files could not be saved";

type Marks = BTreeMap<String, Option<String>>;
type Locks<K> = Mutex<HashMap<K, Arc<Mutex<()>>>>;

/// A change request as one viewer of one connection sees it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct MarksKey {
    connection: String,
    repo: String,
    number: u64,
    viewer: String,
}

pub(crate) struct ViewedStore {
    state_dir: StateDir,
    /// Held across a whole write, reading the service included, so two
    /// writes to one change request never interleave.
    change_requests: Locks<MarksKey>,
    /// Held while a connection's file is read and written back.
    files: Locks<String>,
}

impl ViewedStore {
    pub(crate) fn new(state_dir: StateDir) -> Self {
        Self {
            state_dir,
            change_requests: Mutex::default(),
            files: Mutex::default(),
        }
    }

    /// Drops a connection's marks. A file that stays behind is only logged,
    /// since the connection is gone either way.
    pub(crate) fn forget(&self, connection: &str) {
        let lock = lock_for(&self.files, connection.to_owned());
        let _held = held(&lock);
        if let Err(error) = delete_viewed(&self.state_dir, connection) {
            tracing::warn!(%error, %connection, "{UNSAVED}");
        }
    }

    fn marks(&self, key: &MarksKey) -> Result<Marks, IntegrationError> {
        let lock = lock_for(&self.files, key.connection.clone());
        let _held = held(&lock);
        Ok(load_viewed(&self.state_dir, &key.connection)
            .map_err(unreadable)?
            .into_iter()
            .find(|record| matches(record, key))
            .map(|record| record.files)
            .unwrap_or_default())
    }

    /// Applies `edit` to the change request's marks and makes it the most
    /// recently marked, dropping the least recent past the cap.
    fn update(
        &self,
        key: &MarksKey,
        edit: impl FnOnce(&mut Marks) -> Result<(), IntegrationError>,
    ) -> Result<(), IntegrationError> {
        let lock = lock_for(&self.files, key.connection.clone());
        let _held = held(&lock);
        let mut records = load_viewed(&self.state_dir, &key.connection).map_err(unreadable)?;
        let mut record = match records.iter().position(|record| matches(record, key)) {
            Some(position) => records.remove(position),
            None => ViewedRecord {
                repo: key.repo.clone(),
                number: key.number,
                viewer: key.viewer.clone(),
                files: Marks::new(),
            },
        };
        edit(&mut record.files)?;
        if !record.files.is_empty() {
            records.push(record);
        }
        let excess = records.len().saturating_sub(MAX_KEPT_CHANGE_REQUESTS);
        records.drain(..excess);
        save_viewed(&self.state_dir, &key.connection, &records).map_err(unsaved)
    }
}

/// The store as a [`ViewedFiles`] for one viewer of one service, reading
/// each file's current revision from the service's change requests.
pub(crate) struct KeptViewedFiles<'a> {
    pub store: &'a ViewedStore,
    pub change_requests: &'a dyn ChangeRequests,
    pub viewer: &'a str,
}

impl KeptViewedFiles<'_> {
    fn key(&self, connection: &Connection, change: &ChangeRequestRef) -> MarksKey {
        MarksKey {
            connection: connection.id().to_owned(),
            repo: change.repo.as_str().to_owned(),
            number: change.number,
            viewer: self.viewer.to_owned(),
        }
    }
}

impl ViewedFiles for KeptViewedFiles<'_> {
    fn viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<ViewedFile>, IntegrationError> {
        let files = self.change_requests.files(connection, change)?.items;
        let marks = self.store.marks(&self.key(connection, change))?;
        Ok(files
            .into_iter()
            .map(|file| ViewedFile {
                state: match marks.get(&file.path) {
                    None => ViewedState::Unviewed,
                    Some(revision) if *revision == file.revision => ViewedState::Viewed,
                    Some(_) => ViewedState::Dismissed,
                },
                path: file.path,
            })
            .collect())
    }

    /// Marks each path at the revision the service names now. Marks on
    /// files the change request no longer changes are dropped.
    fn set_viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        paths: &[String],
        viewed: bool,
    ) -> Result<(), IntegrationError> {
        let key = self.key(connection, change);
        let lock = lock_for(&self.store.change_requests, key.clone());
        let _held = held(&lock);
        if !viewed {
            return self.store.update(&key, |marks| {
                for path in paths {
                    marks.remove(path);
                }
                Ok(())
            });
        }
        let files = self.change_requests.files(connection, change)?;
        let revisions: HashMap<String, Option<String>> = files
            .items
            .into_iter()
            .map(|file| (file.path, file.revision))
            .collect();
        self.store.update(&key, |marks| {
            for path in paths {
                marks.insert(path.clone(), revisions.get(path).cloned().flatten());
            }
            if !files.truncated {
                marks.retain(|path, _| revisions.contains_key(path));
            }
            if marks.len() > MAX_VIEWED_PATHS {
                return Err(IntegrationError::Invalid(TOO_MANY_MARKS.to_owned()));
            }
            Ok(())
        })
    }
}

fn matches(record: &ViewedRecord, key: &MarksKey) -> bool {
    record.number == key.number && record.repo == key.repo && record.viewer == key.viewer
}

fn lock_for<K: Eq + Hash>(locks: &Locks<K>, key: K) -> Arc<Mutex<()>> {
    Arc::clone(
        locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key)
            .or_default(),
    )
}

fn held(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unreadable(error: StorageError) -> IntegrationError {
    tracing::warn!(%error, "{UNREADABLE}");
    IntegrationError::Failed(UNREADABLE.to_owned())
}

fn unsaved(error: StorageError) -> IntegrationError {
    tracing::warn!(%error, "{UNSAVED}");
    IntegrationError::Failed(UNSAVED.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    use caudra_storage::StateDir;
    use tempfile::TempDir;

    use super::{KeptViewedFiles, MAX_KEPT_CHANGE_REQUESTS, TOO_MANY_MARKS, ViewedStore};
    use crate::IntegrationError;
    use crate::change_requests::{ChangeRequests, ViewedFiles};
    use crate::connection::Connection;
    use crate::model::{
        ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangedFile, ChangedFiles, Check,
        FileRevisions, FileStatus, ListQuery, MAX_VIEWED_PATHS, Page, RepoRef, Repository, Thread,
        ViewedState,
    };
    use crate::testing::{Fake, connection};

    const HOST: &str = "gitlab.example.com";
    const REPO: &str = "group/project";
    const VIEWER: &str = "ada";
    const OTHER_VIEWER: &str = "grace";
    const PATH: &str = "src/main.rs";
    const OTHER_PATH: &str = "src/lib.rs";
    const FIRST: &str = "blob1";
    const SECOND: &str = "blob2";
    const NUMBER: u64 = 7;
    const WRITERS: usize = 8;
    const UNUSED: &str = "Only files are read";

    /// A service whose change requests change the files it is told to.
    #[derive(Default)]
    struct Files(Mutex<Vec<ChangedFile>>);

    impl Files {
        fn set(&self, files: &[(&str, &str)]) {
            *self.0.lock().unwrap() = files
                .iter()
                .map(|(path, revision)| ChangedFile {
                    path: (*path).to_owned(),
                    previous_path: None,
                    status: FileStatus::Modified,
                    additions: 1,
                    deletions: 0,
                    binary: false,
                    revision: Some((*revision).to_owned()),
                })
                .collect();
        }
    }

    fn unused<T>() -> Result<T, IntegrationError> {
        Err(IntegrationError::Unsupported(UNUSED.to_owned()))
    }

    impl ChangeRequests for Files {
        fn repository(&self, _: &Connection, _: &RepoRef) -> Result<Repository, IntegrationError> {
            unused()
        }

        fn list(
            &self,
            _: &Connection,
            _: &RepoRef,
            _: &ListQuery,
        ) -> Result<Page<ChangeRequest>, IntegrationError> {
            unused()
        }

        fn get(
            &self,
            _: &Connection,
            _: &ChangeRequestRef,
        ) -> Result<ChangeRequestDetail, IntegrationError> {
            unused()
        }

        fn checks(
            &self,
            _: &Connection,
            _: &ChangeRequestRef,
        ) -> Result<Vec<Check>, IntegrationError> {
            unused()
        }

        fn files(
            &self,
            _: &Connection,
            _: &ChangeRequestRef,
        ) -> Result<ChangedFiles, IntegrationError> {
            Ok(ChangedFiles {
                items: self.0.lock().unwrap().clone(),
                truncated: false,
            })
        }

        fn file_revisions(
            &self,
            _: &Connection,
            _: &ChangeRequestRef,
            _: &str,
        ) -> Result<FileRevisions, IntegrationError> {
            unused()
        }

        fn threads(
            &self,
            _: &Connection,
            _: &ChangeRequestRef,
        ) -> Result<Vec<Thread>, IntegrationError> {
            unused()
        }
    }

    struct Setup {
        _temp: TempDir,
        store: ViewedStore,
        files: Files,
        connection: Connection,
    }

    impl Setup {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let store = ViewedStore::new(StateDir::from_path(temp.path().to_path_buf()));
            Self {
                _temp: temp,
                store,
                files: Files::default(),
                connection: connection(&Arc::new(Fake::default()), HOST),
            }
        }

        fn kept<'a>(&'a self, viewer: &'a str) -> KeptViewedFiles<'a> {
            KeptViewedFiles {
                store: &self.store,
                change_requests: &self.files,
                viewer,
            }
        }

        fn mark(&self, number: u64, paths: &[&str], viewed: bool) -> Result<(), IntegrationError> {
            let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
            self.kept(VIEWER)
                .set_viewed(&self.connection, &change(number), &paths, viewed)
        }

        fn state(&self, viewer: &str, number: u64, path: &str) -> ViewedState {
            self.kept(viewer)
                .viewed(&self.connection, &change(number))
                .unwrap()
                .into_iter()
                .find(|file| file.path == path)
                .unwrap()
                .state
        }
    }

    fn change(number: u64) -> ChangeRequestRef {
        ChangeRequestRef {
            repo: RepoRef::parse(REPO).unwrap(),
            number,
        }
    }

    #[test]
    fn a_mark_is_dismissed_once_its_file_changes() {
        let setup = Setup::new();
        setup.files.set(&[(PATH, FIRST), (OTHER_PATH, FIRST)]);

        setup.mark(NUMBER, &[PATH], true).unwrap();
        let marked = setup.state(VIEWER, NUMBER, PATH);
        setup.files.set(&[(PATH, SECOND), (OTHER_PATH, FIRST)]);

        assert_eq!(marked, ViewedState::Viewed);
        assert_eq!(setup.state(VIEWER, NUMBER, PATH), ViewedState::Dismissed);
        assert_eq!(
            setup.state(VIEWER, NUMBER, OTHER_PATH),
            ViewedState::Unviewed
        );
        assert_eq!(
            setup.state(OTHER_VIEWER, NUMBER, PATH),
            ViewedState::Unviewed
        );
    }

    #[test]
    fn unmarking_forgets_the_mark() {
        let setup = Setup::new();
        setup.files.set(&[(PATH, FIRST)]);
        setup.mark(NUMBER, &[PATH], true).unwrap();

        setup.mark(NUMBER, &[PATH], false).unwrap();

        assert_eq!(setup.state(VIEWER, NUMBER, PATH), ViewedState::Unviewed);
    }

    #[test]
    fn only_the_most_recently_marked_change_requests_are_kept() {
        let setup = Setup::new();
        setup.files.set(&[(PATH, FIRST)]);
        let last = MAX_KEPT_CHANGE_REQUESTS as u64 + 1;

        for number in 1..=last {
            setup.mark(number, &[PATH], true).unwrap();
        }

        assert_eq!(setup.state(VIEWER, 1, PATH), ViewedState::Unviewed);
        assert_eq!(setup.state(VIEWER, 2, PATH), ViewedState::Viewed);
        assert_eq!(setup.state(VIEWER, last, PATH), ViewedState::Viewed);
    }

    #[test]
    fn a_change_request_keeps_no_more_than_its_cap_of_marks() {
        let setup = Setup::new();
        let paths: Vec<String> = (0..=MAX_VIEWED_PATHS)
            .map(|index| format!("f{index}"))
            .collect();
        let files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), FIRST)).collect();
        setup.files.set(&files);
        let (within, past) = files.split_at(MAX_VIEWED_PATHS);
        let within: Vec<&str> = within.iter().map(|(path, _)| *path).collect();

        setup.mark(NUMBER, &within, true).unwrap();
        let refused = setup.mark(NUMBER, &[past[0].0], true);

        assert!(
            matches!(refused, Err(IntegrationError::Invalid(message)) if message == TOO_MANY_MARKS)
        );
        assert_eq!(
            setup.state(VIEWER, NUMBER, past[0].0),
            ViewedState::Unviewed
        );
    }

    #[test]
    fn writes_to_one_change_request_never_lose_each_other() {
        let setup = Setup::new();
        let paths: Vec<String> = (0..WRITERS).map(|index| format!("f{index}")).collect();
        let files: Vec<(&str, &str)> = paths.iter().map(|path| (path.as_str(), FIRST)).collect();
        setup.files.set(&files);
        let start = Barrier::new(WRITERS);

        thread::scope(|scope| {
            for path in &paths {
                let (setup, start) = (&setup, &start);
                scope.spawn(move || {
                    start.wait();
                    setup.mark(NUMBER, &[path], true).unwrap();
                });
            }
        });

        for path in &paths {
            assert_eq!(setup.state(VIEWER, NUMBER, path), ViewedState::Viewed);
        }
    }
}
