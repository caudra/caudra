//! Drawings for the `drawing` module: Excalidraw `.excalidraw` scenes, read as a compact list and
//! edited the way the editor at the pinned version would edit them, from the shorthand element
//! skeletons `convertToExcalidrawElements` takes.

mod binding;
mod deck;
pub mod describe;
pub mod diff;
pub mod edit;
mod element;
mod geometry;
mod index;
mod linear;
mod lint;
pub mod measure;
mod outline;
pub mod output;
pub mod scene;
mod skeleton;
pub mod skill;
mod slides;
mod text;
mod wrap;

use std::io::{self, Read};
use std::path::Path;

use caudra_files::fs::confined;
use thiserror::Error;

pub use describe::{Description, Filter, Summary};
pub use edit::{Camera, Change, create};
pub use lint::Deck;
pub use output::{DrawingAction, DrawingOutput};
pub use scene::Scene;
pub use skeleton::Unbound;

pub const EXCALIDRAW_EXTENSION: &str = "excalidraw";
/// The largest drawing file a call reads or writes: the workbench's bound for drawings, so a
/// drawing the agent can edit is one the web workbench can read and save too.
pub const MAX_FILE_BYTES: u64 = confined::MAX_DRAWING_BYTES;
/// The most elements a drawing may hold.
pub const MAX_ELEMENTS: usize = 20_000;
/// The most skeletons one `add` or `create` takes.
pub const MAX_SKELETONS: usize = 2_000;
/// The longest text one element may be given.
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

#[derive(Debug, Error, PartialEq)]
pub enum DrawingError {
    #[error("the drawing is {size} bytes, over the {MAX_FILE_BYTES}-byte limit")]
    TooLarge { size: u64 },
    #[error("the drawing would hold {count} elements, over the {MAX_ELEMENTS}-element limit")]
    TooManyElements { count: usize },
    #[error("one call takes at most {MAX_SKELETONS} elements; this one has {count}")]
    TooManySkeletons { count: usize },
    #[error("a text is {size} bytes, over the {MAX_TEXT_BYTES}-byte limit")]
    TextTooLong { size: usize },
    #[error("not an Excalidraw drawing: {0}")]
    Invalid(String),
    #[error("this drawing can be read but not written: {0}")]
    ReadOnly(String),
    #[error("{0}")]
    Skeleton(String),
    #[error("{0}")]
    Props(String),
    #[error("the drawing has no element with id {0:?}")]
    UnknownId(String),
    #[error("the drawing already has an element with id {0:?}")]
    DuplicateId(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("the text metrics tables are unreadable: {0}")]
    Metrics(String),
    #[error("{0} is not an .excalidraw drawing")]
    NotExcalidraw(String),
    #[error("{0} does not exist; create it with drawing.create")]
    Missing(String),
    #[error("{0} already exists; change it with drawing.add, drawing.update or drawing.delete")]
    Exists(String),
    #[error("{0} is not a regular file")]
    NotAFile(String),
    #[error(
        "the file changed while this call ran, so the call wrote nothing. Read it again with drawing.read, then retry"
    )]
    Stale,
    #[error("{0}")]
    Path(String),
    #[error("{0}")]
    Io(String),
}

impl From<io::Error> for DrawingError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The bytes of the drawing at the absolute canonical `path`, opened once without following a
/// link or waiting for a FIFO's writer, and read no further than one byte past
/// [`MAX_FILE_BYTES`], so a file that grows while it is read is refused too.
pub fn read_drawing(path: &Path) -> Result<Vec<u8>, DrawingError> {
    let shown = || path.display().to_string();
    let file = confined::open_no_follow(path).map_err(|error| match error {
        confined::Error::Io(error) if error.kind() == io::ErrorKind::NotFound => {
            DrawingError::Missing(shown())
        }
        confined::Error::Io(error) => DrawingError::Io(error.to_string()),
        _ => DrawingError::NotAFile(shown()),
    })?;
    let size = file.metadata()?.len();
    within_bound(size)?;
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    within_bound(bytes.len() as u64)?;
    Ok(bytes)
}

/// Refuses a path that names no `.excalidraw` file.
pub fn require_excalidraw(path: &Path) -> Result<(), DrawingError> {
    match path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(EXCALIDRAW_EXTENSION))
    {
        true => Ok(()),
        false => Err(DrawingError::NotExcalidraw(path.display().to_string())),
    }
}

/// Refuses drawing bytes past [`MAX_FILE_BYTES`], which no call could read back once saved.
pub fn within_bound(size: u64) -> Result<(), DrawingError> {
    match size > MAX_FILE_BYTES {
        true => Err(DrawingError::TooLarge { size }),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use caudra_files::fs::confined;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{DrawingError, MAX_FILE_BYTES, read_drawing, within_bound};

    /// The cases the web gate opens too, `bytes` the size of each file it pads.
    const LIMIT_CASES: &str = include_str!("testdata/drawing-limits.json");
    const PAST_BYTES: &str = "bytes";
    const DRAWING: &str = "flow.excalidraw";

    #[test]
    fn byte_bound_matches_the_web_gate() {
        let cases: Vec<Value> = serde_json::from_str(LIMIT_CASES).unwrap();
        let sized: Vec<(u64, &str)> = cases
            .iter()
            .filter_map(|case| Some((case["bytes"].as_u64()?, case["expect"].as_str()?)))
            .collect();
        assert!(sized.iter().any(|&(_, expect)| expect == PAST_BYTES));
        for (bytes, expect) in sized {
            assert_eq!(
                within_bound(bytes).is_ok(),
                expect != PAST_BYTES,
                "{bytes} bytes {expect}"
            );
        }
    }

    #[test_case(confined::MAX_FILE_BYTES + 1 => matches Ok(_); "past_the_bound_of_other_files")]
    #[test_case(MAX_FILE_BYTES => matches Ok(_); "at_its_bound")]
    #[test_case(MAX_FILE_BYTES + 1 => matches Err(DrawingError::TooLarge { .. }); "past_its_bound")]
    fn read_drawing_reads_within_its_bound(size: u64) -> Result<usize, DrawingError> {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(DRAWING);
        File::create(&path).unwrap().set_len(size).unwrap();
        read_drawing(&path).map(|bytes| bytes.len())
    }
}
