//! Edits to the global `caudra.toml` made from inside Caudra: read with the revision they commit
//! against, checked to still load, and written atomically, so a concurrent edit is never lost.

use std::fmt::{self, Debug, Display, Formatter};
use std::path::{Path, PathBuf};

use caudra_storage::private_file::FileRevision;
use thiserror::Error;
use toml_edit::{DocumentMut, Item, TomlError, Value};

use crate::atomic_file::{self, AtomicFileError, Locking};
use crate::config_file::{self, CONFIG_FORMAT};
use crate::config_version::CONFIG_VERSION_KEY;
use crate::migration::{self, ConfigFormat, MigrationError};

#[derive(Debug, Error)]
pub enum GlobalFileError {
    #[error(transparent)]
    File(#[from] AtomicFileError),
    #[error("the change would leave {} invalid: {message}", path.display())]
    Invalid { path: PathBuf, message: String },
    /// Says only where the file goes wrong, since the problem itself can quote what it holds.
    #[error("{} does not load, so it cannot be edited here{}", path.display(), located(*at))]
    Unparseable { path: PathBuf, at: Option<Position> },
    #[error(transparent)]
    Format(#[from] MigrationError),
}

/// Where a file that does not load goes wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: Option<usize>,
}

impl Position {
    /// The line and column of the byte `offset` into `text`.
    pub(crate) fn of(text: &str, offset: usize) -> Self {
        let before = &text[..text.floor_char_boundary(offset)];
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        Self {
            line: before.matches('\n').count() + 1,
            column: Some(before[line_start..].chars().count() + 1),
        }
    }

    pub(crate) const fn line(line: usize) -> Self {
        Self { line, column: None }
    }
}

impl Display for Position {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}", self.line)?;
        match self.column {
            Some(column) => write!(formatter, ", column {column}"),
            None => Ok(()),
        }
    }
}

fn located(at: Option<Position>) -> String {
    at.map(|at| format!(" (at {at})")).unwrap_or_default()
}

/// Why a text does not load as a global config: a message that can quote the text, and where.
pub(crate) struct Problem {
    pub(crate) message: String,
    pub(crate) at: Option<Position>,
}

/// The global `caudra.toml` as written, `{env:NAME}` and `{file:PATH}` references unexpanded.
/// A missing file is an empty one. A debug print shows no part of the document, which can hold
/// credentials.
#[derive(Clone)]
pub(crate) struct GlobalDocument {
    pub(crate) path: PathBuf,
    pub(crate) revision: FileRevision,
    pub(crate) document: DocumentMut,
}

impl Debug for GlobalDocument {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GlobalDocument")
            .field("path", &self.path)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl GlobalDocument {
    pub(crate) fn load(path: &Path) -> Result<Self, GlobalFileError> {
        let bytes = atomic_file::read(path)?;
        let unparseable = |at: Option<Position>| GlobalFileError::Unparseable {
            path: path.to_path_buf(),
            at,
        };
        let revision = atomic_file::revision_of(bytes.as_deref());
        let text = bytes
            .map(String::from_utf8)
            .transpose()
            .map_err(|_| unparseable(None))?
            .unwrap_or_default();
        let document = validated(path, &text).map_err(|problem| unparseable(problem.at))?;
        Ok(Self {
            path: path.to_path_buf(),
            revision,
            document,
        })
    }

    /// Writes `document` only while the file still holds what [`Self::load`] read, only
    /// when it loads as a valid global config, and never over a file still waiting for its
    /// format upgrade. A new file, or one that was empty, starts with the current `version`.
    pub(crate) fn commit(&self, document: &DocumentMut) -> Result<Self, GlobalFileError> {
        self.commit_with(document, Locking::BestEffort)
    }

    /// [`Self::commit`], with what it does where the file system takes no lock.
    pub(crate) fn commit_with(
        &self,
        document: &DocumentMut,
        locking: Locking,
    ) -> Result<Self, GlobalFileError> {
        self.commit_in(document, &CONFIG_FORMAT, locking)
    }

    fn commit_in(
        &self,
        document: &DocumentMut,
        format: &ConfigFormat,
        locking: Locking,
    ) -> Result<Self, GlobalFileError> {
        migration::ensure_current(&self.document, format)?;
        let mut document = document.clone();
        if self.document.as_table().is_empty()
            && !document.as_table().is_empty()
            && !document.contains_key(CONFIG_VERSION_KEY)
        {
            document.insert(
                CONFIG_VERSION_KEY,
                Item::Value(Value::from(i64::from(format.latest))),
            );
            document.sort_values_by(|key, _, other, _| {
                (key.get() != CONFIG_VERSION_KEY).cmp(&(other.get() != CONFIG_VERSION_KEY))
            });
        }
        let text = document.to_string();
        let document =
            validated(&self.path, &text).map_err(|problem| GlobalFileError::Invalid {
                path: self.path.clone(),
                message: problem.message,
            })?;
        let revision = atomic_file::commit(&self.path, &self.revision, text.as_bytes(), locking)?;
        Ok(Self {
            path: self.path.clone(),
            revision,
            document,
        })
    }
}

/// `text` as an editable document, once it loads as a valid global config. The document stays
/// as written; only the check reads it upgraded.
fn validated(path: &Path, text: &str) -> Result<DocumentMut, Problem> {
    let loaded =
        migration::upgrade_text(text.to_owned(), &CONFIG_FORMAT).map_err(|error| Problem {
            at: match &error {
                MigrationError::Parse { source, .. } => {
                    source.span().map(|span| Position::of(text, span.start))
                }
                _ => None,
            },
            message: error.to_string(),
        })?;
    config_file::check_global(path, &loaded.text)?;
    text.parse().map_err(|error: TomlError| Problem {
        at: error.span().map(|span| Position::of(text, span.start)),
        message: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use toml_edit::DocumentMut;

    use super::{GlobalDocument, GlobalFileError};
    use crate::atomic_file::Locking;
    use crate::config_file::CONFIG_FILE;
    use crate::migration::tests_support::BEHIND;
    use crate::migration::{ConfigFormat, MigrationError};

    /// A format at the version the test files declare.
    const CURRENT: ConfigFormat = ConfigFormat {
        latest: 1,
        steps: &[],
        ..BEHIND
    };

    const ON_DISK: &str = "version = 1\nalways_yolo = false\n";
    const EDITED: &str = "version = 1\nalways_yolo = true\n";

    #[test]
    fn a_commit_over_a_file_behind_its_format_is_refused() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(&path, ON_DISK).unwrap();
        let loaded = GlobalDocument::load(&path).unwrap();
        let edited: DocumentMut = EDITED.parse().unwrap();

        let error = loaded
            .commit_in(&edited, &BEHIND, Locking::BestEffort)
            .unwrap_err();

        assert!(
            matches!(
                error,
                GlobalFileError::Format(MigrationError::Pending { .. })
            ),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), ON_DISK);
        loaded
            .commit_in(&edited, &CURRENT, Locking::BestEffort)
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), EDITED);
    }
}
