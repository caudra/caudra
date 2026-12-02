//! A change summary for files whose diff reads poorly as lines, such as drawings and workbooks.
//! The host supplies the summary, since the workbench knows no file formats. A diff tab of such a
//! file opens on the summary, and the raw diff is one key away.

use std::sync::Arc;

use caudra_files::scm::repo::BlobSides;

use super::diff::DiffRow;
use crate::editor::DiffKind;

pub const SUMMARIZING: &str = "Summarizing the changes…";
const UNSUMMARIZED: &str = "No summary: ";
pub(crate) const BUSY: &str =
    "other summaries are still being worked out. Open the diff again once they finish";

/// Tells what changed in a file of a kind the host knows.
pub trait MediaSummary: Send + Sync {
    /// Whether a diff of `path` gets a summary.
    fn summarizes(&self, path: &str) -> bool;

    /// What changed from `old` to `new`, either `None` where the file is absent, as lines under a
    /// heading. May take seconds.
    fn summarize(
        &self,
        path: &str,
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<String, String>;
}

/// A summary still to work out: who tells it, and the two sides.
pub(crate) struct MediaJob {
    pub summary: Arc<dyn MediaSummary>,
    pub sides: BlobSides,
}

impl MediaJob {
    /// How many bytes the two sides hold.
    pub(crate) fn bytes(&self) -> usize {
        let (old, new) = &self.sides;
        [old, new].into_iter().flatten().map(Vec::len).sum()
    }

    /// The summary of `path` as diff rows, its heading a header, or the one row saying why there
    /// is none.
    pub(crate) fn rows(&self, path: &str) -> Vec<DiffRow> {
        let (old, new) = &self.sides;
        match self.summary.summarize(path, old.as_deref(), new.as_deref()) {
            Ok(text) => text
                .lines()
                .enumerate()
                .map(|(index, line)| row(line.to_owned(), index == 0))
                .collect(),
            Err(error) => vec![row(format!("{UNSUMMARIZED}{error}"), true)],
        }
    }
}

/// The row a summary shows until it is worked out.
pub(crate) fn pending() -> Vec<DiffRow> {
    vec![row(SUMMARIZING.to_owned(), true)]
}

/// The row a summary shows when it was not queued because others held too many bytes.
pub(crate) fn busy() -> Vec<DiffRow> {
    vec![row(format!("{UNSUMMARIZED}{BUSY}"), true)]
}

fn row(text: String, heading: bool) -> DiffRow {
    DiffRow {
        text,
        kind: match heading {
            true => DiffKind::Header,
            false => DiffKind::Context,
        },
        ..DiffRow::default()
    }
}
