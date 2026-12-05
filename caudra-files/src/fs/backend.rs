//! The paths the workbench names files by.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkbenchPath(pub PathBuf);

impl WorkbenchPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn display(&self) -> String {
        self.0.display().to_string()
    }

    pub fn file_name(&self) -> String {
        self.0
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    pub fn parent(&self) -> Option<Self> {
        self.0.parent().map(|path| Self(path.to_path_buf()))
    }

    pub fn join(&self, name: &str) -> Self {
        Self(self.0.join(name))
    }

    pub fn starts_with(&self, parent: &Self) -> bool {
        self.0.starts_with(&parent.0)
    }

    pub fn ends_with(&self, suffix: impl AsRef<Path>) -> bool {
        self.0.ends_with(suffix)
    }

    pub fn display_relative(&self, root: &Self) -> String {
        self.0
            .strip_prefix(&root.0)
            .unwrap_or(&self.0)
            .display()
            .to_string()
    }
}

impl From<PathBuf> for WorkbenchPath {
    fn from(path: PathBuf) -> Self {
        Self(path)
    }
}

impl PartialEq<PathBuf> for WorkbenchPath {
    fn eq(&self, other: &PathBuf) -> bool {
        &self.0 == other
    }
}

impl PartialEq<WorkbenchPath> for PathBuf {
    fn eq(&self, other: &WorkbenchPath) -> bool {
        other == self
    }
}
