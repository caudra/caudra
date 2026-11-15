use std::{io, path::PathBuf};

use thiserror::Error;
use workcell_code_intel::IndexError;

#[derive(Debug, Error)]
pub enum IntelError {
    #[error("cannot index `{path}`: {source}")]
    Root {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("code intelligence already serves {limit} projects, all of them in use")]
    TooManyRoots { limit: usize },
    #[error("could not start the code intelligence worker: {0}")]
    Spawn(#[source] io::Error),
    #[error("`{path}` is not a relative path inside the project")]
    Path { path: String },
    #[error("code intelligence did not answer in time")]
    Timeout,
    #[error("code intelligence for this project has stopped")]
    Stopped,
    #[error(transparent)]
    Index(#[from] IndexError),
}
