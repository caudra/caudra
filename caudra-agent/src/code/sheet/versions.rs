//! The version of each workbook an agent last saw: what its next `sheet` call merges against, and
//! what the turn-start check compares the file with.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::media::MediaHash;

#[derive(Clone, Default)]
pub struct SheetVersions(Arc<Mutex<BTreeMap<PathBuf, MediaHash>>>);

impl SheetVersions {
    pub fn seen(&self, path: &Path) -> Option<MediaHash> {
        self.lock().get(path).cloned()
    }

    pub fn see(&self, path: &Path, version: MediaHash) {
        self.lock().insert(path.to_path_buf(), version);
    }

    /// Every workbook seen, with its version.
    pub fn all(&self) -> Vec<(PathBuf, MediaHash)> {
        self.lock()
            .iter()
            .map(|(path, version)| (path.clone(), version.clone()))
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<PathBuf, MediaHash>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
