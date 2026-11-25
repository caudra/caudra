//! Drawings for the `drawing` module: Excalidraw `.excalidraw` scenes, read as a compact list and
//! edited the way the editor at the pinned version would edit them, from the shorthand element
//! skeletons `convertToExcalidrawElements` takes.

mod binding;
pub mod describe;
pub mod edit;
mod element;
mod geometry;
mod index;
mod linear;
pub mod measure;
mod outline;
pub mod scene;
mod skeleton;
mod text;
mod wrap;

use std::fs;
use std::io;
use std::path::Path;

use caudra_files::fs::confined;
use thiserror::Error;

pub use describe::{Description, Filter, Summary};
pub use edit::{Camera, Change, create};
pub use scene::Scene;

pub const EXCALIDRAW_EXTENSION: &str = "excalidraw";
/// The largest drawing file a call reads or writes: the workbench's file bound, so a drawing the
/// agent can edit is one the web workbench can read and save too.
pub const MAX_FILE_BYTES: u64 = confined::MAX_FILE_BYTES;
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
    #[error("{0}")]
    Io(String),
}

impl From<io::Error> for DrawingError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The drawing file's text, once it is within [`MAX_FILE_BYTES`].
pub fn read_drawing(path: &Path) -> Result<String, DrawingError> {
    within_bound(fs::metadata(path)?.len())?;
    Ok(fs::read_to_string(path)?)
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
